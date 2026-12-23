//! What both simulations use: random numbers, requests with their answers, and the part of
//! the rules that does not depend on the line or connection.
//!
//! A simulation has three parts that each do random things: callers, a host and a device. A
//! model follows them and says after every step what the client has to do next. It is
//! written from the notes, and shares no code with the client. The framing and the check of
//! an answer are the ones of the crate, which have tests of their own.
//!
//! The seeds are fixed. To run with others for a while:
//!
//! ```text
//! MODBUS_SIM_SEED=7 MODBUS_SIM_SECONDS=60 cargo test -p rusty-modbus-core \
//!     --release --test client -- sim_ --nocapture
//! ```

use std::collections::BTreeMap;
use std::env;
use std::time::Instant as Clock;

use rusty_modbus_core::client::{CloseReason, Reason, Repeat, Request, RequestId, Retries};
use rusty_modbus_core::rtu::{LengthRule, PendingRequest};
use rusty_modbus_core::time::{Duration, Instant};
use rusty_modbus_types::ExceptionCode;

use crate::common::{End, Event, fields};

/// The simulations count time in steps of one nanosecond, and use few of them. Many things
/// then happen at the same moment.
pub const fn at(time: u64) -> Instant {
    Instant::from_nanos(time)
}

pub const fn lasting(time: u64) -> Duration {
    Duration::from_nanos(time)
}

/// Splitmix64, by Sebastiano Vigna.
pub struct Rng(u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    /// A number from 0 to `end`, without `end`.
    pub fn below(&mut self, end: u64) -> u64 {
        self.next() % end
    }

    pub fn percent(&mut self, chance: u64) -> bool {
        self.below(100) < chance
    }

    pub fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize]
    }
}

/// How often things happened.
#[derive(Default)]
pub struct Counts(BTreeMap<String, u64>);

impl Counts {
    pub fn add(&mut self, what: &str) {
        self.add_many(what, 1);
    }

    pub fn add_many(&mut self, what: &str, count: u64) {
        match self.0.get_mut(what) {
            Some(sum) => *sum += count,
            None => {
                self.0.insert(what.to_owned(), count);
            }
        }
    }

    pub fn get(&self, what: &str) -> u64 {
        self.0.get(what).copied().unwrap_or(0)
    }
}

/// Runs a simulation with many seeds, and says which seed failed.
pub fn simulate(name: &str, runs: u64, mut run: impl FnMut(&mut Rng, &mut Counts)) -> Counts {
    struct Seed(u64);
    impl Drop for Seed {
        fn drop(&mut self) {
            if std::thread::panicking() {
                println!("failed with MODBUS_SIM_SEED={}", self.0);
            }
        }
    }

    let number = |name| {
        env::var(name)
            .ok()
            .map(|value| value.parse::<u64>().unwrap())
    };
    let first = number("MODBUS_SIM_SEED").unwrap_or(1);
    let seconds = number("MODBUS_SIM_SECONDS");
    let start = Clock::now();
    let mut counts = Counts::default();
    for seed in first.. {
        let is_over = match seconds {
            Some(seconds) => start.elapsed().as_secs() >= seconds,
            None => seed - first == runs,
        };
        if is_over {
            break;
        }
        let guard = Seed(seed);
        run(
            &mut Rng(seed.wrapping_mul(0xA076_1D64_78BD_642F)),
            &mut counts,
        );
        counts.add("runs");
        drop(guard);
    }
    println!("{name}, {:?}", start.elapsed());
    for (what, count) in &counts.0 {
        println!("  {what}: {count}");
    }
    counts
}

/// After which failures the caller lets a request be sent again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Repeats {
    Never,
    AfterBusy,
    AfterAnyLoss,
}

/// A request that a caller wants to make, and what the device says to it.
#[derive(Debug, Clone)]
pub struct Plan {
    pub unit_id: u8,
    pub pdu: Vec<u8>,
    pub answer: Vec<u8>,
    pub answer_length: Option<LengthRule>,
    pub answer_timeout: Option<u64>,
    repeat: Repeat,
    is_read: bool,
}

impl Plan {
    /// Every request has a `tag`, and so has its answer if the function leaves room for it.
    /// An answer that goes to the wrong request is then seen.
    pub fn random(rng: &mut Rng, tag: u16) -> Self {
        let [high, low] = tag.to_be_bytes();
        let registers = rng.below(3) as u8 + 1;
        let values = |count: u8| [high, low].repeat(usize::from(count));
        let with = |start: &[u8], rest: Vec<u8>| [start, &rest].concat();
        let echo = |pdu: Vec<u8>| (pdu.clone(), pdu);
        let mut unit_id = rng.below(3) as u8 + 1;
        let mut answer_length = None;
        let mut is_read = true;
        let kind = rng.below(14);
        let (pdu, answer) = match kind {
            0..=3 => (
                vec![0x03, high, low, 0, registers],
                with(&[0x03, 2 * registers], values(registers)),
            ),
            4 => (
                vec![0x01, high, low, 0, 8 + registers],
                vec![0x01, 2, low, high & !(0xFF << registers)],
            ),
            5 => (vec![0x07], vec![0x07, low]),
            6 => (
                vec![0x18, high, low],
                with(
                    &[0x18, 0, 2 + 2 * registers, 0, registers],
                    values(registers),
                ),
            ),
            _ => {
                is_read = false;
                match kind {
                    7 | 8 => echo(vec![0x06, high, low, low, high]),
                    9 => (
                        with(
                            &[0x10, high, low, 0, registers, 2 * registers],
                            values(registers),
                        ),
                        vec![0x10, high, low, 0, registers],
                    ),
                    10 => (
                        vec![0x17, high, low, 0, registers, 0, 0, 0, 1, 2, high, low],
                        with(&[0x17, 2 * registers], values(registers)),
                    ),
                    11 => echo(vec![0x08, 0, 0, high, low]),
                    12 => {
                        answer_length = Some(LengthRule::CountU8 { at: 0 });
                        (
                            vec![0x41, high, low],
                            with(&[0x41, 2 * registers], values(registers)),
                        )
                    }
                    _ => {
                        answer_length = Some(LengthRule::Fixed(3));
                        (vec![0x2B, 0x0D, high, low], vec![0x2B, 0x0D, high, low])
                    }
                }
            }
        };
        if matches!(kind, 7..=9 | 11) && rng.percent(15) {
            unit_id = 0;
        }
        let is_custom = kind >= 12;
        let repeat = match rng.below(10) {
            0 | 1 => Repeat::Never,
            2 | 3 if is_read || is_custom => Repeat::AsRead,
            _ => Repeat::ByFunction,
        };
        Self {
            unit_id,
            pdu,
            answer,
            answer_length,
            answer_timeout: rng.percent(30).then(|| rng.below(60)),
            repeat,
            is_read,
        }
    }

    fn new(pdu: Vec<u8>, answer: Vec<u8>, is_read: bool) -> Self {
        Self {
            unit_id: 1,
            pdu,
            answer,
            answer_length: None,
            answer_timeout: None,
            repeat: Repeat::ByFunction,
            is_read,
        }
    }

    /// What silences a device, and gets no answer.
    pub fn listen_only() -> Self {
        Self::new(vec![0x08, 0, 4, 0, 0], Vec::new(), false)
    }

    /// Requests whose answers differ in nothing but the value.
    pub fn read_one(tag: u16) -> Self {
        let [high, low] = tag.to_be_bytes();
        let pdu = vec![0x03, high, low, 0, 1];
        Self::new(pdu, vec![0x03, 2, high, low], true)
    }

    pub fn request(&self) -> Request<'_> {
        let mut request = Request::new(self.unit_id, &self.pdu);
        request.answer_timeout = self.answer_timeout.map(lasting);
        request.repeat = self.repeat;
        request.answer_length = self.answer_length;
        request
    }

    pub fn pending(&self) -> PendingRequest<'_> {
        let mut pending = PendingRequest::new(self.unit_id, &self.pdu);
        pending.answer_length = self.answer_length;
        pending
    }

    fn repeats(&self) -> Repeats {
        match self.repeat {
            Repeat::Never => Repeats::Never,
            Repeat::AsRead => Repeats::AfterAnyLoss,
            Repeat::ByFunction if self.is_read => Repeats::AfterAnyLoss,
            Repeat::ByFunction => Repeats::AfterBusy,
        }
    }

    /// What a frame from the right unit means for this request.
    pub fn judge(&self, pdu: &[u8]) -> Result<(), Reason> {
        self.pending()
            .check_answer(pdu)
            .map_err(Reason::WrongAnswer)?;
        if pdu[0] & 0x80 != 0 {
            assert_eq!(pdu.len(), 2);
            return Err(Reason::Exception(ExceptionCode::from_raw(pdu[1])));
        }
        if pdu[0] == 0x01 {
            let bits = self.pdu[4] % 8;
            let (mask, actual) = (u8::MAX << bits, pdu[pdu.len() - 1]);
            if bits != 0 && actual & mask != 0 {
                return Err(Reason::UnusedBits { mask, actual });
            }
        }
        Ok(())
    }

    /// An answer that a working device would not give, and that nobody can take for the
    /// right one.
    pub fn wrong_answer(&self, rng: &mut Rng) -> Vec<u8> {
        let mut answer = self.answer.clone();
        match answer[0] {
            // An exception without its code, or with more than that.
            _ if rng.percent(20) => {
                answer = vec![self.pdu[0] | 0x80];
                if rng.percent(50) {
                    answer.extend([6, 9]);
                }
            }
            // Another count, or bits that are not used.
            0x03 if rng.percent(50) => {
                answer[1] += 2;
                answer.extend([0, 0]);
            }
            0x01 if rng.percent(50) => answer[3] |= 0x80,
            // Another value in a field that repeats the request.
            0x06 | 0x08 | 0x10 if rng.percent(50) => answer[4] ^= 1,
            // Another length than the caller states.
            0x41 | 0x2B if rng.percent(50) => _ = answer.pop(),
            // Another function.
            _ => answer = vec![0x04, 2, 0, 0],
        }
        answer
    }

    pub fn exception(&self, rng: &mut Rng) -> Vec<u8> {
        vec![self.pdu[0] | 0x80, rng.pick(&[6, 6, 6, 1, 2, 4, 5, 0x0B])]
    }
}

/// What a request does, as far as the model knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Waiting {
        since: u64,
    },
    Sending,
    Sent {
        deadline: u64,
    },
    /// It is done, or its caller has given up.
    Over,
}

/// A request that the client has taken.
#[derive(Debug)]
pub struct Job {
    pub id: RequestId,
    pub plan: Plan,
    pub expects_answer: bool,
    pub timeout: u64,
    pub state: State,
    attempts: u32,
    /// How the last attempt ended.
    last: Option<Reason>,
}

/// All requests, and what the host still has to hear about them.
#[derive(Default)]
pub struct Jobs {
    pub all: Vec<Job>,
    retries: Option<Retries>,
    expected: Vec<Event>,
}

impl Jobs {
    pub fn new(retries: Retries) -> Self {
        Self {
            retries: Some(retries),
            ..Self::default()
        }
    }

    pub fn submit(&mut self, now: u64, id: RequestId, plan: Plan, expects: bool, timeout: u64) {
        self.all.push(Job {
            id,
            timeout: plan.answer_timeout.unwrap_or(timeout),
            plan,
            expects_answer: expects,
            state: State::Waiting { since: now },
            attempts: 0,
            last: None,
        });
    }

    pub fn start(&mut self, job: usize) {
        let job = &mut self.all[job];
        // A write goes out again only if the device said that it has not done it.
        let is_repeat = job.attempts > 0;
        if is_repeat && job.plan.repeats() != Repeats::AfterAnyLoss {
            let busy = Reason::Exception(ExceptionCode::ServerDeviceBusy);
            assert_eq!(job.last, Some(busy), "sent twice: {job:?}");
        }
        job.attempts += 1;
        job.state = State::Sending;
    }

    /// The attempt has ended. The request is sent again, or done.
    pub fn end(&mut self, now: u64, job: usize, result: Result<(), Reason>) {
        let Retries { max, delay } = self.retries.unwrap();
        let job = &mut self.all[job];
        self.expected
            .push(Event::AttemptEnded(job.id, job.attempts, result));
        job.last = result.err();
        let is_allowed = result.is_err_and(|reason| match reason {
            Reason::Exception(ExceptionCode::ServerDeviceBusy) => {
                job.plan.repeats() != Repeats::Never
            }
            Reason::NoAnswer
            | Reason::WrongCrc { .. }
            | Reason::NoLength(_)
            | Reason::Discarded(_) => job.plan.repeats() == Repeats::AfterAnyLoss,
            _ => false,
        });
        if is_allowed && job.attempts <= max {
            let since = now + delay.as_nanos();
            job.state = State::Waiting { since };
        } else {
            job.state = State::Over;
            let result = result.map_err(|reason| (reason, job.attempts));
            self.expected.push(Event::Done(job.id, result));
        }
    }

    /// The request is over without another attempt.
    pub fn end_unsent(&mut self, job: usize, reason: Reason) {
        let job = &mut self.all[job];
        job.state = State::Over;
        let reason = job.last.unwrap_or(reason);
        self.expected
            .push(Event::Done(job.id, Err((reason, job.attempts))));
    }

    pub fn give_up(&mut self, job: usize) {
        let job = &mut self.all[job];
        let cancelled = Reason::Cancelled;
        if matches!(job.state, State::Sending | State::Sent { .. }) {
            let end = Event::AttemptEnded(job.id, job.attempts, Err(cancelled));
            self.expected.push(end);
        }
        job.state = State::Over;
        self.expected
            .push(Event::Done(job.id, Err((cancelled, job.attempts))));
    }

    pub fn close(&mut self, now: u64, reason: CloseReason) {
        self.retries.as_mut().unwrap().max = 0;
        for index in 0..self.all.len() {
            match self.all[index].state {
                State::Waiting { .. } => self.end_unsent(index, Reason::Closed(reason)),
                State::Sending | State::Sent { .. } => {
                    self.end(now, index, Err(Reason::Closed(reason)));
                }
                State::Over => {}
            }
        }
    }

    /// The client reported this, which has to be the next thing about its request.
    #[track_caller]
    pub fn reported(&mut self, event: &Event, counts: &mut Counts) {
        let id = |event: &Event| match event {
            Event::AttemptEnded(id, ..) | Event::Done(id, _) => *id,
            other => panic!("{other:?}"),
        };
        let next = self.expected.iter().position(|next| id(next) == id(event));
        let next = next.unwrap_or_else(|| panic!("{event:?} was not expected"));
        assert_eq!(*event, self.expected.remove(next));
        if let Event::Done(_, result) = event {
            counts.add(&match result {
                Ok(()) => "result: done".to_owned(),
                Err((reason, attempts)) => {
                    let name = format!("{reason:?}");
                    let name = name.split([' ', '(', '{']).next().unwrap();
                    let sent = if *attempts == 0 { ", unsent" } else { "" };
                    format!("result: {name}{sent}")
                }
            });
        }
    }

    /// Nothing is left to report.
    #[track_caller]
    pub fn assert_all_reported(&self) {
        assert_eq!(self.expected, []);
    }

    /// The requests that wait, with the time from which on they do.
    pub fn waiting(&self) -> impl Iterator<Item = (usize, u64)> {
        let jobs = self.all.iter().enumerate();
        jobs.filter_map(|(index, job)| match job.state {
            State::Waiting { since } => Some((index, since)),
            _ => None,
        })
    }

    pub fn is_over(&self) -> bool {
        self.all.iter().all(|job| job.state == State::Over)
    }

    pub fn find(&self, id: RequestId) -> usize {
        // The newest one, because its place and number tell it from the others.
        self.all.iter().rposition(|job| job.id == id).unwrap()
    }
}

/// The end of a request as the tests compare it.
pub fn done(id: RequestId, result: Result<(), rusty_modbus_core::client::Error>) -> Event {
    let end: End = fields(result);
    Event::Done(id, end)
}
