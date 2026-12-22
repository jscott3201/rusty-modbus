//! Public-contract tests for timestamp-driven RTU frame assembly.
//!
//! These tests supply synthetic per-byte timestamps directly. They do not use
//! `SerialTransport` and provide no evidence about serial-driver timestamp
//! quality or operating-system read boundaries.

use rusty_modbus_core::crc::crc16;
use rusty_modbus_core::rtu::assembler::{
    Assembler, AssemblerState, DiscardReason, Outcome, Recovery,
};
use rusty_modbus_core::rtu::{Timing, check_frame};
use rusty_modbus_core::time::{Duration, Instant};
use rusty_modbus_types::MAX_RTU_ADU_SIZE;

const T1_5: u64 = 10;
const T3_5: u64 = 20;

fn assembler() -> Assembler {
    let timing = Timing::new(Duration::from_nanos(T1_5), Duration::from_nanos(T3_5));
    Assembler::new(timing.unwrap())
}

fn at(nanos: u64) -> Instant {
    Instant::from_nanos(nanos)
}

fn valid_adu(data: &[u8]) -> Vec<u8> {
    let mut adu = data.to_vec();
    adu.extend_from_slice(&crc16(data).to_le_bytes());
    adu
}

/// Passes in `bytes`, 1 ns apart, and returns the time of the last one.
fn feed(assembler: &mut Assembler, bytes: &[u8], start: u64) -> u64 {
    for (now, byte) in (start..).zip(bytes) {
        assert_eq!(assembler.on_byte(at(now), *byte), Outcome::Progress);
    }
    start + bytes.len() as u64 - 1
}

#[test]
fn t3_5_boundary_emits_complete_adu_and_retains_new_byte() {
    let adu = valid_adu(&[1, 3, 0, 0, 0, 1]);
    let next = valid_adu(&[2, 6, 0, 7, 0, 9]);
    let mut assembler = assembler();
    let last = feed(&mut assembler, &adu, 0);
    let boundary = assembler.next_deadline().unwrap();
    assert_eq!(boundary, at(last + T3_5));

    assert_eq!(
        assembler.on_byte(boundary, next[0]),
        Outcome::Frame(check_frame(&adu).unwrap())
    );
    assert_eq!(assembler.state(), AssemblerState::Collecting);

    // A timer set for the frame before must not end the new one.
    assert_eq!(assembler.on_deadline(boundary), Outcome::Progress);
    let last = feed(&mut assembler, &next[1..], last + T3_5 + 1);
    assert_eq!(
        assembler.on_deadline(at(last + T3_5)),
        Outcome::Frame(check_frame(&next).unwrap())
    );
}

#[test]
fn t1_5_boundary_is_inclusive_and_later_byte_quarantines() {
    let adu = valid_adu(&[1, 3]);
    let mut slow = assembler();
    for (now, byte) in [0, 10, 20, 30].into_iter().zip(&adu) {
        assert_eq!(slow.on_byte(at(now), *byte), Outcome::Progress);
    }
    assert_eq!(
        slow.on_deadline(at(50)),
        Outcome::Frame(check_frame(&adu).unwrap())
    );

    let mut broken = assembler();
    assert_eq!(broken.on_byte(at(0), 1), Outcome::Progress);
    assert_eq!(broken.on_byte(at(10), 3), Outcome::Progress);
    assert_eq!(
        broken.on_byte(at(21), 0),
        Outcome::Discarded(DiscardReason::InterCharacterGap)
    );
    assert_eq!(broken.state(), AssemblerState::Quarantined);
    assert_eq!(broken.next_deadline(), Some(at(41)));
}

#[test]
fn quarantine_tracks_latest_noise_before_recovery() {
    let adu = valid_adu(&[1, 3]);
    let mut assembler = assembler();
    let _ = assembler.on_byte(at(0), 1);
    let _ = assembler.on_byte(at(11), 2);
    assert_eq!(assembler.next_deadline(), Some(at(31)));
    assert_eq!(assembler.on_byte(at(26), 3), Outcome::Progress);

    assert_eq!(assembler.on_deadline(at(31)), Outcome::Progress);
    assert_eq!(assembler.state(), AssemblerState::Quarantined);
    assert_eq!(
        assembler.on_byte(at(46), adu[0]),
        Outcome::Recovered(Recovery::CandidateStarted)
    );
    assert_eq!(assembler.take_counters().quarantine_recoveries, 1);

    feed(&mut assembler, &adu[1..], 47);
    assert_eq!(
        assembler.on_deadline(at(69)),
        Outcome::Frame(check_frame(&adu).unwrap())
    );
}

#[test]
fn complete_candidate_crc_does_not_scan_valid_prefixes() {
    let mut bytes = valid_adu(&[1, 3]);
    assert!(check_frame(&bytes).is_ok());
    bytes.push(0xAA);
    assert!(check_frame(&bytes).is_err());
    let mut assembler = assembler();
    feed(&mut assembler, &bytes, 0);
    let deadline = assembler.next_deadline().unwrap();

    assert_eq!(
        assembler.on_deadline(deadline),
        Outcome::Discarded(DiscardReason::CrcMismatch)
    );
}

#[test]
fn overlength_enters_quarantine_without_retaining_violating_byte() {
    let mut assembler = assembler();
    let last = feed(&mut assembler, &[0x55; MAX_RTU_ADU_SIZE], 0);

    assert_eq!(
        assembler.on_byte(at(last + 1), 0x55),
        Outcome::Discarded(DiscardReason::Overlength)
    );
    assert_eq!(assembler.state(), AssemblerState::Quarantined);
    assert_eq!(assembler.next_deadline(), Some(at(276)));
    assert_eq!(assembler.take_counters().bytes_observed, 257);
}

#[test]
fn early_and_regressing_events_preserve_active_candidate() {
    let adu = valid_adu(&[1, 0]);
    let mut assembler = assembler();
    let last = feed(&mut assembler, &adu, 100);
    let deadline = assembler.next_deadline().unwrap();

    assert_eq!(
        assembler.on_deadline(at(last + T3_5 - 1)),
        Outcome::Progress
    );
    assert_eq!(assembler.on_deadline(at(0)), Outcome::Progress);
    assert_eq!(assembler.next_deadline(), Some(deadline));

    assert_eq!(
        assembler.on_deadline(deadline),
        Outcome::Frame(check_frame(&adu).unwrap())
    );
    let counters = assembler.take_counters();
    assert_eq!(counters.early_deadlines, 2);
    assert_eq!(counters.timestamp_regressions, 0);
}

#[test]
fn a_byte_with_an_earlier_time_counts_as_arriving_with_the_last_one() {
    let adu = valid_adu(&[1, 0]);
    let mut assembler = assembler();
    let last = feed(&mut assembler, &adu[..3], 100);

    assert_eq!(assembler.on_byte(at(0), adu[3]), Outcome::Progress);
    let deadline = at(last + T3_5);
    assert_eq!(assembler.next_deadline(), Some(deadline));
    assert_eq!(
        assembler.on_deadline(deadline),
        Outcome::Frame(check_frame(&adu).unwrap())
    );
    assert_eq!(assembler.take_counters().timestamp_regressions, 1);
}
