#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use rusty_modbus_core::rtu::assembler::{Assembler, AssemblerState, Counters, Outcome};
use rusty_modbus_core::rtu::{Timing, check_frame};
use rusty_modbus_core::time::{Duration, Instant};
use rusty_modbus_types::MAX_RTU_ADU_SIZE;

const HEADER_SIZE: usize = 10;
const EVENT_SIZE: usize = 4;
const MAX_EVENTS: usize = 512;

fn add(base: u64, delta: u64) -> u64 {
    base.saturating_add(delta)
}

fn byte_timestamp(mode: u8, auxiliary: u8, latest: u64, t1_5: u64, t3_5: u64) -> u64 {
    match mode % 10 {
        0 => latest,
        1 => add(latest, 1),
        2 => add(latest, t1_5),
        3 => add(latest, t1_5 + 1),
        4 => add(latest, t3_5 - 1),
        5 => add(latest, t3_5),
        6 => add(latest, t3_5 + 1),
        7 => latest.saturating_sub(u64::from(auxiliary) + 1),
        8 => u64::MAX - u64::from(auxiliary),
        9 => u64::from(auxiliary),
        _ => unreachable!(),
    }
}

fn deadline_timestamp(mode: u8, auxiliary: u8, deadline: Instant, latest: u64) -> u64 {
    match mode % 7 {
        0 => deadline.as_nanos().saturating_sub(1),
        1 => deadline.as_nanos(),
        2 => deadline.as_nanos().saturating_add(1),
        3 => latest.saturating_sub(u64::from(auxiliary) + 1),
        4 => latest,
        5 => u64::MAX - u64::from(auxiliary),
        6 => u64::from(auxiliary),
        _ => unreachable!(),
    }
}

/// A frame must be the bytes since the last boundary, with the right CRC.
fn inspect_outcome(outcome: Outcome<'_>, candidate: &[u8], expected: &mut Counters) {
    if let Outcome::Frame(frame) = outcome {
        assert_eq!(Ok(frame), check_frame(candidate));
        expected.valid_frames += 1;
    }
}

fn assert_state_bounds(assembler: &Assembler, candidate: &[u8]) {
    assert_eq!(assembler.candidate_len(), candidate.len());
    match assembler.state() {
        AssemblerState::Idle => {
            assert!(candidate.is_empty());
            assert_eq!(assembler.next_deadline(), None);
        }
        AssemblerState::Collecting => {
            assert!((1..=MAX_RTU_ADU_SIZE).contains(&candidate.len()));
            assert!(assembler.next_deadline().is_some());
        }
        AssemblerState::Quarantined => {
            assert!(candidate.is_empty());
            assert!(assembler.next_deadline().is_some());
        }
    }
}

fuzz_target!(|input: &[u8]| {
    if input.len() < HEADER_SIZE {
        return;
    }

    let t1_5 = u64::from(input[0]) + 1;
    let t3_5 = t1_5 + u64::from(input[1]) + 1;
    let mut latest = u64::from_le_bytes(input[2..HEADER_SIZE].try_into().unwrap());
    let timing = Timing::new(Duration::from_nanos(t1_5), Duration::from_nanos(t3_5)).unwrap();
    let mut assembler = Assembler::new(timing);
    assert_eq!(
        assembler.on_deadline(Instant::from_nanos(latest)),
        Outcome::Progress
    );
    let mut candidate = Vec::new();
    let mut old_deadline = None;
    let mut expected = Counters {
        early_deadlines: 1,
        ..Counters::default()
    };

    for event in input[HEADER_SIZE..]
        .chunks_exact(EVENT_SIZE)
        .take(MAX_EVENTS)
    {
        let state = assembler.state();
        let deadline = assembler.next_deadline();
        let operation = event[0] % 3;
        if operation == 0 {
            let timestamp = byte_timestamp(event[1], event[3], latest, t1_5, t3_5);
            let outcome = assembler.on_byte(Instant::from_nanos(timestamp), event[2]);
            inspect_outcome(outcome, &candidate, &mut expected);
            let extended = state == AssemblerState::Collecting && outcome == Outcome::Progress;

            if !extended {
                candidate.clear();
            }
            if assembler.state() == AssemblerState::Collecting {
                candidate.push(event[2]);
            }
            expected.bytes_observed += 1;
            expected.timestamp_regressions += u32::from(timestamp < latest);
            latest = latest.max(timestamp);
        } else {
            // Operation 2 is a timer that was set before the deadline moved.
            let selected = if operation == 1 {
                deadline
            } else {
                old_deadline.or(deadline)
            };
            if let Some(selected) = selected {
                let timestamp = deadline_timestamp(event[1], event[3], selected, latest);
                expected.timestamp_regressions += u32::from(timestamp < latest);
                latest = latest.max(timestamp);
                let due = deadline.is_some_and(|due| due.as_nanos() <= latest);
                let outcome = assembler.on_deadline(Instant::from_nanos(timestamp));
                inspect_outcome(outcome, &candidate, &mut expected);

                if due {
                    assert_ne!(outcome, Outcome::Progress);
                    assert_eq!(assembler.state(), AssemblerState::Idle);
                    candidate.clear();
                } else {
                    assert_eq!(outcome, Outcome::Progress);
                    assert_eq!(assembler.state(), state);
                    assert_eq!(assembler.next_deadline(), deadline);
                    expected.early_deadlines += 1;
                }
            }
        }

        if deadline.is_some() && deadline != assembler.next_deadline() {
            old_deadline = deadline;
        }
        assert_state_bounds(&assembler, &candidate);
    }

    let counters = assembler.take_counters();
    assert_eq!(counters.bytes_observed, expected.bytes_observed);
    assert_eq!(counters.valid_frames, expected.valid_frames);
    assert_eq!(counters.early_deadlines, expected.early_deadlines);
    assert_eq!(
        counters.timestamp_regressions,
        expected.timestamp_regressions
    );
    assert_eq!(assembler.take_counters(), Counters::default());
});
