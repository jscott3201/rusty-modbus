//! The timed assembler: it finds the end of a frame by the silence after it.
//!
//! It is for a host that sees when each byte arrives, such as firmware that reads
//! a UART. An operating system delivers bytes in groups, and the times of its
//! reads say nothing about the silence on the line, so a hosted serial port must
//! not use it.

use core::fmt;

use rusty_modbus_types::MAX_RTU_ADU_SIZE;

use super::{AduError, Frame, Timing, check_frame};
use crate::time::Instant;

/// Why received bytes were thrown away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiscardReason {
    /// A byte came after more than t1.5 and less than t3.5.
    InterCharacterGap,
    /// A 257th byte came with no silence of t3.5 before it.
    Overlength,
    /// The frame ended with fewer than 4 bytes.
    TooShort,
    /// The CRC is wrong.
    CrcMismatch,
}

/// What the assembler is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AssemblerState {
    /// The line is quiet.
    Idle,
    /// Bytes are collected as one frame.
    Collecting,
    /// Bytes are ignored until the line has been silent for t3.5.
    Quarantined,
}

/// What ended the time in which bytes were ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Recovery {
    /// The deadline passed. The assembler is idle.
    Idle,
    /// A byte came after t3.5 or more. It is the first of a new frame.
    CandidateStarted,
}

/// What one byte or deadline led to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "a frame that is not taken from the outcome is lost"]
pub enum Outcome<'a> {
    /// Nothing that the host must act on.
    Progress,
    /// A whole frame with the right CRC. It borrows from the assembler.
    Frame(Frame<'a>),
    /// The bytes collected so far were thrown away.
    Discarded(DiscardReason),
    /// The line was silent for t3.5 after bytes were thrown away.
    Recovered(Recovery),
}

/// Counts since the host last took them. Each stops at [`u32::MAX`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Counters {
    /// Bytes passed in.
    pub bytes_observed: u32,
    /// Frames handed out.
    pub valid_frames: u32,
    /// Frames broken by a silence of more than t1.5 and less than t3.5.
    pub inter_character_discards: u32,
    /// Frames of more than 256 bytes.
    pub overlength_discards: u32,
    /// Frames of fewer than 4 bytes.
    pub too_short_discards: u32,
    /// Frames with a wrong CRC.
    pub crc_mismatch_discards: u32,
    /// Deadline calls with no deadline due.
    pub early_deadlines: u32,
    /// Bytes with a time earlier than the last one.
    pub timestamp_regressions: u32,
    /// Times that the line was silent for t3.5 after bytes were thrown away.
    pub quarantine_recoveries: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    Collecting { len: usize, last_byte: Instant },
    Quarantined { last_byte: Instant },
}

/// Collects bytes into frames by their arrival times.
///
/// - A silence of up to t1.5 is part of a frame. One of t3.5 or more ends it.
/// - A byte in between breaks the frame. A 257th byte does too. The assembler then
///   ignores bytes until the line has been silent for t3.5.
/// - Silence alone breaks nothing, so there is a deadline for t3.5 only.
///
/// A frame is checked for its length and CRC, not for what its PDU means.
///
/// When the deadline comes, read the clock, pass in all bytes that are waiting, then
/// call [`on_deadline`](Self::on_deadline) with that reading. In any other order, a
/// byte that came in time can be taken for one that came after the frame.
///
/// A byte with a time earlier than the last one counts as arriving at the last one.
///
/// ```
/// use core::num::NonZeroU32;
///
/// use rusty_modbus_core::rtu::assembler::{Assembler, Outcome};
/// use rusty_modbus_core::rtu::{CharacterBits, Timing};
/// use rusty_modbus_core::time::Instant;
///
/// let baud = NonZeroU32::new(115_200).unwrap();
/// let mut assembler = Assembler::new(Timing::for_line(baud, CharacterBits::Eleven));
///
/// let mut now = 0;
/// for byte in [0x01, 0x03, 0x00, 0x00, 0x00, 0x0A, 0xC5, 0xCD] {
///     assert_eq!(assembler.on_byte(Instant::from_nanos(now), byte), Outcome::Progress);
///     now += 95_000;
/// }
///
/// let deadline = assembler.next_deadline().unwrap();
/// let Outcome::Frame(frame) = assembler.on_deadline(deadline) else {
///     panic!("the frame is complete");
/// };
/// assert_eq!(frame.unit_id, 1);
/// assert_eq!(frame.pdu, [0x03, 0x00, 0x00, 0x00, 0x0A]);
/// ```
pub struct Assembler {
    timing: Timing,
    state: State,
    last_now: Instant,
    counters: Counters,
    /// The first byte of the frame being collected. It may arrive in the call that
    /// hands out the frame before it, while `buffer` is still borrowed, so it is
    /// copied there with the second byte.
    first_byte: u8,
    buffer: [u8; MAX_RTU_ADU_SIZE],
}

impl fmt::Debug for Assembler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Assembler")
            .field("timing", &self.timing)
            .field("state", &self.state)
            .field("last_now", &self.last_now)
            .field("counters", &self.counters)
            .finish_non_exhaustive()
    }
}

impl Assembler {
    /// An idle assembler for a line with this timing.
    #[must_use]
    pub const fn new(timing: Timing) -> Self {
        Self {
            timing,
            state: State::Idle,
            last_now: Instant::from_nanos(0),
            counters: Counters {
                bytes_observed: 0,
                valid_frames: 0,
                inter_character_discards: 0,
                overlength_discards: 0,
                too_short_discards: 0,
                crc_mismatch_discards: 0,
                early_deadlines: 0,
                timestamp_regressions: 0,
                quarantine_recoveries: 0,
            },
            first_byte: 0,
            buffer: [0; MAX_RTU_ADU_SIZE],
        }
    }

    /// What the assembler is doing.
    #[must_use]
    pub const fn state(&self) -> AssemblerState {
        match self.state {
            State::Idle => AssemblerState::Idle,
            State::Collecting { .. } => AssemblerState::Collecting,
            State::Quarantined { .. } => AssemblerState::Quarantined,
        }
    }

    /// When to call [`on_deadline`](Self::on_deadline): t3.5 after the last byte.
    ///
    /// Each byte moves it. There is none while the assembler is idle.
    #[must_use]
    pub const fn next_deadline(&self) -> Option<Instant> {
        match self.state {
            State::Idle => None,
            State::Collecting { last_byte, .. } | State::Quarantined { last_byte } => {
                Some(last_byte.saturating_add(self.timing.t3_5()))
            }
        }
    }

    /// Takes the counts and sets them to zero.
    #[must_use]
    pub fn take_counters(&mut self) -> Counters {
        core::mem::take(&mut self.counters)
    }

    /// Takes a byte that arrived at `now`.
    ///
    /// A byte that comes t3.5 or more after the last one ends the frame before it,
    /// which is the outcome, and starts the next frame.
    pub fn on_byte(&mut self, now: Instant, byte: u8) -> Outcome<'_> {
        count(&mut self.counters.bytes_observed);
        if now < self.last_now {
            count(&mut self.counters.timestamp_regressions);
        }
        let now = now.max(self.last_now);
        self.last_now = now;

        match self.state {
            State::Idle => {
                self.start_candidate(now, byte);
                Outcome::Progress
            }
            State::Collecting { len, last_byte } => {
                let gap = now.saturating_duration_since(last_byte);
                if gap >= self.timing.t3_5() {
                    self.start_candidate(now, byte);
                    return self.finish_candidate(len);
                }
                if gap > self.timing.t1_5() {
                    self.state = State::Quarantined { last_byte: now };
                    count(&mut self.counters.inter_character_discards);
                    return Outcome::Discarded(DiscardReason::InterCharacterGap);
                }
                let Some(free) = self.buffer.get_mut(len) else {
                    self.state = State::Quarantined { last_byte: now };
                    count(&mut self.counters.overlength_discards);
                    return Outcome::Discarded(DiscardReason::Overlength);
                };

                *free = byte;
                self.buffer[0] = self.first_byte;
                self.state = State::Collecting {
                    len: len + 1,
                    last_byte: now,
                };
                Outcome::Progress
            }
            State::Quarantined { last_byte } => {
                if now.saturating_duration_since(last_byte) >= self.timing.t3_5() {
                    self.start_candidate(now, byte);
                    count(&mut self.counters.quarantine_recoveries);
                    Outcome::Recovered(Recovery::CandidateStarted)
                } else {
                    self.state = State::Quarantined { last_byte: now };
                    Outcome::Progress
                }
            }
        }
    }

    /// Ends the frame if [`next_deadline`](Self::next_deadline) is not after `now`.
    ///
    /// A call with no deadline due is counted and does nothing else, so a timer that
    /// was set before the last byte came may still fire. Its `now` is forgotten, so a
    /// byte that arrived before it may still be passed in.
    pub fn on_deadline(&mut self, now: Instant) -> Outcome<'_> {
        let now = now.max(self.last_now);
        if self.next_deadline().is_none_or(|deadline| now < deadline) {
            count(&mut self.counters.early_deadlines);
            return Outcome::Progress;
        }
        self.last_now = now;

        match core::mem::replace(&mut self.state, State::Idle) {
            State::Idle => Outcome::Progress,
            State::Collecting { len, .. } => self.finish_candidate(len),
            State::Quarantined { .. } => {
                count(&mut self.counters.quarantine_recoveries);
                Outcome::Recovered(Recovery::Idle)
            }
        }
    }

    fn start_candidate(&mut self, now: Instant, byte: u8) {
        self.first_byte = byte;
        self.state = State::Collecting {
            len: 1,
            last_byte: now,
        };
    }

    /// Checks the first `len` bytes of the buffer, which are a whole frame.
    fn finish_candidate(&mut self, len: usize) -> Outcome<'_> {
        // `len` is never above the size of the buffer. A plain index would still leave
        // a call to the panic handler in firmware.
        match check_frame(self.buffer.get(..len).unwrap_or_default()) {
            Ok(frame) => {
                count(&mut self.counters.valid_frames);
                Outcome::Frame(frame)
            }
            Err(AduError::CrcMismatch { .. }) => {
                count(&mut self.counters.crc_mismatch_discards);
                Outcome::Discarded(DiscardReason::CrcMismatch)
            }
            // `TooLong` cannot be: the buffer has the size of the longest frame.
            Err(AduError::TooShort { .. } | AduError::TooLong { .. }) => {
                count(&mut self.counters.too_short_discards);
                Outcome::Discarded(DiscardReason::TooShort)
            }
        }
    }
}

fn count(counter: &mut u32) {
    *counter = counter.saturating_add(1);
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;
    use core::mem::size_of;

    use super::*;
    use crate::crc::crc16;
    use crate::time::Duration;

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

    /// The number of bytes collected for the frame that is arriving.
    fn candidate_len(assembler: &Assembler) -> usize {
        match assembler.state {
            State::Collecting { len, .. } => len,
            State::Idle | State::Quarantined { .. } => 0,
        }
    }

    /// Passes in `bytes`, `gap` apart, and returns the time of the last one.
    fn feed_candidate(assembler: &mut Assembler, bytes: &[u8], start: u64, gap: u64) -> u64 {
        let mut now = start;
        for (index, byte) in bytes.iter().copied().enumerate() {
            if index != 0 {
                now += gap;
            }
            assert_eq!(assembler.on_byte(at(now), byte), Outcome::Progress);
        }
        now
    }

    fn finish_at_deadline(assembler: &mut Assembler) -> Outcome<'_> {
        let deadline = assembler.next_deadline().unwrap();
        assembler.on_deadline(deadline)
    }

    #[track_caller]
    fn assert_frame(outcome: Outcome<'_>, adu: &[u8]) {
        assert_eq!(outcome, Outcome::Frame(check_frame(adu).unwrap()));
    }

    #[test]
    fn valid_candidate_is_emitted_only_at_t3_5_deadline() {
        let adu = valid_adu(&[1, 3, 0, 0, 0, 1]);
        let mut assembler = assembler();
        feed_candidate(&mut assembler, &adu, 0, 1);

        assert_frame(finish_at_deadline(&mut assembler), &adu);
        assert_eq!(assembler.state(), AssemblerState::Idle);
        assert_eq!(assembler.next_deadline(), None);
        assert_eq!(assembler.take_counters().valid_frames, 1);
    }

    #[test]
    fn exactly_t1_5_is_valid_but_just_over_enters_quarantine() {
        let mut at_boundary = assembler();
        assert_eq!(at_boundary.on_byte(at(0), 1), Outcome::Progress);
        assert_eq!(at_boundary.on_byte(at(T1_5), 3), Outcome::Progress);
        assert_eq!(candidate_len(&at_boundary), 2);

        let mut over_boundary = assembler();
        assert_eq!(over_boundary.on_byte(at(0), 1), Outcome::Progress);
        assert_eq!(
            over_boundary.on_byte(at(T1_5 + 1), 3),
            Outcome::Discarded(DiscardReason::InterCharacterGap)
        );
        assert_eq!(over_boundary.state(), AssemblerState::Quarantined);
        assert_eq!(candidate_len(&over_boundary), 0);
        assert_eq!(over_boundary.take_counters().inter_character_discards, 1);
    }

    #[test]
    fn a_gap_just_under_t3_5_still_breaks_the_frame() {
        let mut assembler = assembler();
        let last = feed_candidate(&mut assembler, &valid_adu(&[1, 3]), 0, 1);

        assert_eq!(
            assembler.on_byte(at(last + T3_5 - 1), 0xAA),
            Outcome::Discarded(DiscardReason::InterCharacterGap)
        );
    }

    #[test]
    fn byte_at_t3_5_closes_previous_candidate_and_starts_another() {
        let adu = valid_adu(&[1, 3]);
        let mut assembler = assembler();
        let last = feed_candidate(&mut assembler, &adu, 0, 1);
        let old_deadline = assembler.next_deadline().unwrap();
        assert_eq!(old_deadline, at(last + T3_5));

        assert_frame(assembler.on_byte(old_deadline, 0xAA), &adu);
        assert_eq!(assembler.state(), AssemblerState::Collecting);
        assert_eq!(candidate_len(&assembler), 1);
        assert_eq!(assembler.next_deadline(), Some(at(last + 2 * T3_5)));

        // The timer for the frame before fires now. It must not touch the new one.
        assert_eq!(assembler.on_deadline(old_deadline), Outcome::Progress);
        assert_eq!(candidate_len(&assembler), 1);
        assert_eq!(assembler.take_counters().early_deadlines, 1);
    }

    #[test]
    fn byte_after_t3_5_also_closes_and_restarts() {
        let adu = valid_adu(&[1, 6]);
        let mut assembler = assembler();
        let last = feed_candidate(&mut assembler, &adu, 100, 1);

        assert_frame(assembler.on_byte(at(last + T3_5 + 1), 0x55), &adu);
        assert_eq!(candidate_len(&assembler), 1);
    }

    #[test]
    fn the_byte_that_closes_a_frame_is_the_first_of_the_next() {
        let first = valid_adu(&[1, 3, 0, 0, 0, 1]);
        let second = valid_adu(&[2, 6, 0, 7, 0, 9]);
        let mut assembler = assembler();
        let last = feed_candidate(&mut assembler, &first, 0, 1);

        assert_frame(assembler.on_byte(at(last + T3_5), second[0]), &first);
        feed_candidate(&mut assembler, &second[1..], last + T3_5 + 1, 1);
        assert_frame(finish_at_deadline(&mut assembler), &second);
    }

    #[test]
    fn short_and_bad_crc_candidates_have_distinct_discards() {
        let mut short = assembler();
        feed_candidate(&mut short, &[1, 3, 0], 0, 1);
        assert_eq!(
            finish_at_deadline(&mut short),
            Outcome::Discarded(DiscardReason::TooShort)
        );

        let mut bad_crc = assembler();
        feed_candidate(&mut bad_crc, &[1, 3, 0, 0], 0, 1);
        assert_eq!(
            finish_at_deadline(&mut bad_crc),
            Outcome::Discarded(DiscardReason::CrcMismatch)
        );
        assert_eq!(short.take_counters().too_short_discards, 1);
        assert_eq!(bad_crc.take_counters().crc_mismatch_discards, 1);
    }

    #[test]
    fn crc_valid_prefix_does_not_create_a_hidden_boundary() {
        let mut candidate = valid_adu(&[1, 3]);
        assert!(check_frame(&candidate).is_ok());
        candidate.push(0xAA);
        assert!(check_frame(&candidate).is_err());
        let mut assembler = assembler();
        feed_candidate(&mut assembler, &candidate, 0, 1);

        assert_eq!(
            finish_at_deadline(&mut assembler),
            Outcome::Discarded(DiscardReason::CrcMismatch)
        );
    }

    #[test]
    fn maximum_candidate_is_fixed_and_257th_byte_quarantines() {
        let mut assembler = assembler();
        let last = feed_candidate(&mut assembler, &[0xAA; MAX_RTU_ADU_SIZE], 0, 1);
        assert_eq!(candidate_len(&assembler), MAX_RTU_ADU_SIZE);

        assert_eq!(
            assembler.on_byte(at(last + 1), 0xAA),
            Outcome::Discarded(DiscardReason::Overlength)
        );
        assert_eq!(assembler.state(), AssemblerState::Quarantined);
        let counters = assembler.take_counters();
        assert_eq!(counters.bytes_observed, 257);
        assert_eq!(counters.overlength_discards, 1);
    }

    #[test]
    fn full_256_byte_valid_adu_is_emitted_from_inline_storage() {
        let mut data = vec![0x55; MAX_RTU_ADU_SIZE - 2];
        data[0] = 1;
        data[1] = 3;
        let adu = valid_adu(&data);
        assert_eq!(adu.len(), MAX_RTU_ADU_SIZE);
        let mut assembler = assembler();
        feed_candidate(&mut assembler, &adu, 0, 1);

        assert_frame(finish_at_deadline(&mut assembler), &adu);
        assert!(size_of::<Assembler>() < 512);
    }

    #[test]
    fn quarantine_noise_extends_recovery_boundary() {
        let mut assembler = assembler();
        let _ = assembler.on_byte(at(0), 1);
        let _ = assembler.on_byte(at(T1_5 + 1), 2);
        let first_recovery = assembler.next_deadline().unwrap();
        let noise_at = T1_5 + 2;
        assert_eq!(assembler.on_byte(at(noise_at), 3), Outcome::Progress);
        assert_eq!(assembler.next_deadline(), Some(at(noise_at + T3_5)));

        assert_eq!(assembler.on_deadline(first_recovery), Outcome::Progress);
        assert_eq!(assembler.state(), AssemblerState::Quarantined);
        assert_eq!(
            assembler.on_byte(at(noise_at + T3_5), 4),
            Outcome::Recovered(Recovery::CandidateStarted)
        );
        assert_eq!(assembler.state(), AssemblerState::Collecting);
        assert_eq!(candidate_len(&assembler), 1);
    }

    // The times in the next three tests are written out, so that they do not follow
    // the code: t1.5 is 10 and t3.5 is 20.

    #[test]
    fn a_byte_after_t1_5_does_not_end_the_quarantine() {
        let mut assembler = assembler();
        assert_eq!(assembler.on_byte(at(0), 1), Outcome::Progress);
        assert_eq!(
            assembler.on_byte(at(11), 2),
            Outcome::Discarded(DiscardReason::InterCharacterGap)
        );

        assert_eq!(assembler.on_byte(at(26), 3), Outcome::Progress);
        assert_eq!(assembler.state(), AssemblerState::Quarantined);
        assert_eq!(assembler.next_deadline(), Some(at(46)));
        assert_eq!(assembler.take_counters().quarantine_recoveries, 0);

        assert_eq!(
            assembler.on_byte(at(46), 4),
            Outcome::Recovered(Recovery::CandidateStarted)
        );
        assert_eq!(assembler.take_counters().quarantine_recoveries, 1);
    }

    #[test]
    fn a_quarantine_lasts_from_the_byte_that_broke_the_frame() {
        let mut assembler = assembler();
        let _ = assembler.on_byte(at(0), 1);
        let _ = assembler.on_byte(at(11), 2);

        assert_eq!(assembler.next_deadline(), Some(at(31)));
        assert_eq!(assembler.on_deadline(at(30)), Outcome::Progress);
        assert_eq!(
            assembler.on_deadline(at(31)),
            Outcome::Recovered(Recovery::Idle)
        );
    }

    #[test]
    fn a_quarantine_lasts_from_the_257th_byte() {
        let mut assembler = assembler();
        let last = feed_candidate(&mut assembler, &[0xAA; 256], 0, 1);
        assert_eq!(last, 255);

        assert_eq!(
            assembler.on_byte(at(256), 0xAA),
            Outcome::Discarded(DiscardReason::Overlength)
        );
        assert_eq!(assembler.next_deadline(), Some(at(276)));
    }

    #[test]
    fn active_quarantine_deadline_recovers_to_idle() {
        let mut assembler = assembler();
        let _ = assembler.on_byte(at(0), 1);
        let _ = assembler.on_byte(at(T1_5 + 1), 2);

        assert_eq!(
            finish_at_deadline(&mut assembler),
            Outcome::Recovered(Recovery::Idle)
        );
        assert_eq!(assembler.state(), AssemblerState::Idle);
        assert_eq!(assembler.take_counters().quarantine_recoveries, 1);
    }

    #[test]
    fn early_deadline_preserves_candidate_until_t3_5() {
        let adu = valid_adu(&[1, 3]);
        let mut assembler = assembler();
        let last = feed_candidate(&mut assembler, &adu, 0, 1);
        let deadline = assembler.next_deadline();

        assert_eq!(
            assembler.on_deadline(at(last + T3_5 - 1)),
            Outcome::Progress
        );
        assert_eq!(candidate_len(&assembler), adu.len());
        assert_eq!(assembler.next_deadline(), deadline);
        assert_frame(finish_at_deadline(&mut assembler), &adu);
        assert_eq!(assembler.take_counters().early_deadlines, 1);
    }

    #[test]
    fn a_deadline_call_while_idle_changes_nothing() {
        let mut assembler = assembler();

        assert_eq!(assembler.on_deadline(at(5)), Outcome::Progress);
        assert_eq!(assembler.state(), AssemblerState::Idle);
        assert_eq!(assembler.next_deadline(), None);
        assert_eq!(assembler.take_counters().early_deadlines, 1);
    }

    #[test]
    fn a_time_earlier_than_the_last_counts_as_the_last() {
        let adu = valid_adu(&[1, 3, 0]);
        let mut assembler = assembler();
        feed_candidate(&mut assembler, &adu[..4], 100, 1);

        // The last byte carries a time before that of the byte before it.
        assert_eq!(assembler.on_byte(at(0), adu[4]), Outcome::Progress);
        assert_eq!(candidate_len(&assembler), 5);
        assert_eq!(assembler.next_deadline(), Some(at(103 + T3_5)));
        assert_eq!(assembler.on_deadline(at(0)), Outcome::Progress);

        assert_frame(finish_at_deadline(&mut assembler), &adu);
        let counters = assembler.take_counters();
        assert_eq!(counters.bytes_observed, 5);
        assert_eq!(counters.early_deadlines, 1);
        assert_eq!(counters.timestamp_regressions, 1);
    }

    #[test]
    fn an_early_deadline_call_does_not_set_the_last_time() {
        let adu = valid_adu(&[1, 3, 0]);
        let mut assembler = assembler();
        feed_candidate(&mut assembler, &adu[..4], 100, 5);

        // The host reads its clock at 126 and only then finds the byte from 120.
        assert_eq!(assembler.on_deadline(at(126)), Outcome::Progress);
        assert_eq!(assembler.on_byte(at(120), adu[4]), Outcome::Progress);
        assert_eq!(assembler.next_deadline(), Some(at(140)));
        assert_frame(assembler.on_deadline(at(140)), &adu);

        let counters = assembler.take_counters();
        assert_eq!(counters.early_deadlines, 1);
        assert_eq!(counters.timestamp_regressions, 0);
        assert_eq!(counters.valid_frames, 1);
    }

    #[test]
    fn a_deadline_call_that_ends_a_frame_sets_the_last_time() {
        let mut assembler = assembler();
        feed_candidate(&mut assembler, &valid_adu(&[1, 3]), 0, 1);
        assert!(matches!(assembler.on_deadline(at(50)), Outcome::Frame(_)));

        assert_eq!(assembler.on_byte(at(40), 1), Outcome::Progress);
        assert_eq!(assembler.next_deadline(), Some(at(70)));
        assert_eq!(assembler.take_counters().timestamp_regressions, 1);
    }

    #[test]
    fn a_deadline_past_the_end_of_time_is_the_last_moment() {
        let adu = valid_adu(&[1, 3]);
        let mut assembler = assembler();
        feed_candidate(&mut assembler, &adu, u64::MAX - 3, 1);

        assert_eq!(assembler.next_deadline(), Some(at(u64::MAX)));
        assert_frame(assembler.on_deadline(at(u64::MAX)), &adu);
    }

    #[test]
    fn exact_boundary_deadline_and_byte_orders_reach_same_assembly_state() {
        let adu = valid_adu(&[1, 3]);
        let mut byte_first = assembler();
        let last = feed_candidate(&mut byte_first, &adu, 0, 1);
        let boundary = at(last + T3_5);
        assert_frame(byte_first.on_byte(boundary, 0xAA), &adu);
        assert_eq!(byte_first.on_deadline(boundary), Outcome::Progress);

        let mut deadline_first = assembler();
        feed_candidate(&mut deadline_first, &adu, 0, 1);
        assert_frame(deadline_first.on_deadline(boundary), &adu);
        assert_eq!(deadline_first.on_byte(boundary, 0xAA), Outcome::Progress);

        assert_eq!(byte_first.state, deadline_first.state);
        assert_eq!(byte_first.first_byte, deadline_first.first_byte);
        assert_eq!(byte_first.next_deadline(), deadline_first.next_deadline());
    }

    #[test]
    fn counters_saturate_and_start_again_once_taken() {
        let mut assembler = assembler();
        assembler.counters.bytes_observed = u32::MAX;
        assembler.counters.timestamp_regressions = u32::MAX;
        let _ = assembler.on_byte(at(1), 1);
        let _ = assembler.on_byte(at(0), 2);

        let counters = assembler.take_counters();
        assert_eq!(counters.bytes_observed, u32::MAX);
        assert_eq!(counters.timestamp_regressions, u32::MAX);

        assert_eq!(assembler.take_counters(), Counters::default());
        let _ = assembler.on_byte(at(2), 3);
        assert_eq!(assembler.take_counters().bytes_observed, 1);
    }

    #[test]
    fn crc_valid_adu_does_not_require_known_function_semantics() {
        let adu = valid_adu(&[247, 0x00]);
        let mut assembler = assembler();
        feed_candidate(&mut assembler, &adu, 0, 1);

        assert_frame(finish_at_deadline(&mut assembler), &adu);
    }
}
