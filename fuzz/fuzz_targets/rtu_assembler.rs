#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use rusty_modbus_core::rtu::assembler::{
    Assembler, AssemblerState, Counters, DiscardReason, Outcome, Recovery,
};
use rusty_modbus_core::rtu::{AduError, Timing, check_frame};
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

fn deadline_timestamp(mode: u8, auxiliary: u8, deadline: u64, latest: u64) -> u64 {
    match mode % 7 {
        0 => deadline.saturating_sub(1),
        1 => deadline,
        2 => deadline.saturating_add(1),
        3 => latest.saturating_sub(u64::from(auxiliary) + 1),
        4 => latest,
        5 => u64::MAX - u64::from(auxiliary),
        6 => u64::from(auxiliary),
        _ => unreachable!(),
    }
}

/// The rules of ADR 0002 and ADR 0012 on their own times and bytes. It must never ask
/// the assembler for its state, or a fault there would be a fault here as well.
struct Model {
    t1_5: u64,
    t3_5: u64,
    state: AssemblerState,
    /// The latest time that counted. A deadline call with nothing due does not.
    last_time: u64,
    last_byte: u64,
    candidate: Vec<u8>,
    /// The candidate that ended last.
    closed: Vec<u8>,
    counters: Counters,
}

impl Model {
    fn new(t1_5: u64, t3_5: u64) -> Self {
        Self {
            t1_5,
            t3_5,
            state: AssemblerState::Idle,
            last_time: 0,
            last_byte: 0,
            candidate: Vec::new(),
            closed: Vec::new(),
            counters: Counters::default(),
        }
    }

    fn next_deadline(&self) -> Option<u64> {
        (self.state != AssemblerState::Idle).then(|| add(self.last_byte, self.t3_5))
    }

    fn on_byte(&mut self, now: u64, byte: u8) -> Outcome<'_> {
        self.counters.bytes_observed += 1;
        self.counters.timestamp_regressions += u32::from(now < self.last_time);
        self.last_time = self.last_time.max(now);
        let silence = self.last_time - self.last_byte;
        self.last_byte = self.last_time;

        match self.state {
            AssemblerState::Idle => {
                self.start(byte);
                Outcome::Progress
            }
            AssemblerState::Collecting if silence >= self.t3_5 => {
                self.closed = std::mem::take(&mut self.candidate);
                self.start(byte);
                self.judge_closed()
            }
            AssemblerState::Collecting if silence > self.t1_5 => {
                self.counters.inter_character_discards += 1;
                self.discard(DiscardReason::InterCharacterGap)
            }
            AssemblerState::Collecting if self.candidate.len() == MAX_RTU_ADU_SIZE => {
                self.counters.overlength_discards += 1;
                self.discard(DiscardReason::Overlength)
            }
            AssemblerState::Collecting => {
                self.candidate.push(byte);
                Outcome::Progress
            }
            AssemblerState::Quarantined if silence >= self.t3_5 => {
                self.counters.quarantine_recoveries += 1;
                self.start(byte);
                Outcome::Recovered(Recovery::CandidateStarted)
            }
            AssemblerState::Quarantined => Outcome::Progress,
        }
    }

    fn on_deadline(&mut self, now: u64) -> Outcome<'_> {
        let now = now.max(self.last_time);
        if self.next_deadline().is_none_or(|deadline| now < deadline) {
            self.counters.early_deadlines += 1;
            return Outcome::Progress;
        }
        self.last_time = now;

        if std::mem::replace(&mut self.state, AssemblerState::Idle) == AssemblerState::Quarantined {
            self.counters.quarantine_recoveries += 1;
            return Outcome::Recovered(Recovery::Idle);
        }
        self.closed = std::mem::take(&mut self.candidate);
        self.judge_closed()
    }

    fn start(&mut self, byte: u8) {
        self.state = AssemblerState::Collecting;
        self.candidate = vec![byte];
    }

    fn discard(&mut self, reason: DiscardReason) -> Outcome<'_> {
        self.state = AssemblerState::Quarantined;
        self.candidate.clear();
        Outcome::Discarded(reason)
    }

    fn judge_closed(&mut self) -> Outcome<'_> {
        match check_frame(&self.closed) {
            Ok(frame) => {
                self.counters.valid_frames += 1;
                Outcome::Frame(frame)
            }
            Err(AduError::CrcMismatch { .. }) => {
                self.counters.crc_mismatch_discards += 1;
                Outcome::Discarded(DiscardReason::CrcMismatch)
            }
            Err(_) => {
                self.counters.too_short_discards += 1;
                Outcome::Discarded(DiscardReason::TooShort)
            }
        }
    }
}

fuzz_target!(|input: &[u8]| {
    if input.len() < HEADER_SIZE {
        return;
    }

    let t1_5 = u64::from(input[0]) + 1;
    let t3_5 = t1_5 + u64::from(input[1]) + 1;
    let start = u64::from_le_bytes(input[2..HEADER_SIZE].try_into().unwrap());
    let timing = Timing::new(Duration::from_nanos(t1_5), Duration::from_nanos(t3_5)).unwrap();
    let mut assembler = Assembler::new(timing);
    let mut model = Model::new(t1_5, t3_5);
    let mut old_deadline = None;

    for event in input[HEADER_SIZE..]
        .chunks_exact(EVENT_SIZE)
        .take(MAX_EVENTS)
    {
        let latest = model.last_time.max(start);
        let deadline = model.next_deadline();
        let operation = event[0] % 3;
        if operation == 0 {
            let now = byte_timestamp(event[1], event[3], latest, t1_5, t3_5);
            assert_eq!(
                assembler.on_byte(Instant::from_nanos(now), event[2]),
                model.on_byte(now, event[2])
            );
        } else {
            // Operation 2 is a timer that was set before the deadline moved.
            let selected = if operation == 1 {
                deadline
            } else {
                old_deadline.or(deadline)
            };
            let now = deadline_timestamp(event[1], event[3], selected.unwrap_or(latest), latest);
            assert_eq!(
                assembler.on_deadline(Instant::from_nanos(now)),
                model.on_deadline(now)
            );
        }

        if deadline.is_some() && deadline != model.next_deadline() {
            old_deadline = deadline;
        }
        assert_eq!(assembler.state(), model.state);
        assert_eq!(
            assembler.next_deadline().map(Instant::as_nanos),
            model.next_deadline()
        );
    }

    assert_eq!(assembler.take_counters(), model.counters);
    assert_eq!(assembler.take_counters(), Counters::default());
});
