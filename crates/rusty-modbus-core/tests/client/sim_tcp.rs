//! A simulated host and a simulated device on Modbus/TCP.

use std::collections::VecDeque;

use rusty_modbus_core::client::tcp::{Action, Config, TcpClient, UnitZero};
use rusty_modbus_core::client::{CloseReason, Reason, Retries, SubmitError};
use rusty_modbus_core::mbap::{Found, encode, find_frame};

use crate::common::Event;
use crate::sim::{Counts, Job, Jobs, Plan, Rng, State, at, done, lasting, simulate};

fn adu(transaction_id: u16, unit_id: u8, pdu: &[u8]) -> Vec<u8> {
    let mut output = [0; 260];
    let len = encode(transaction_id, unit_id, pdu, &mut output).unwrap();
    output[..len].to_vec()
}

/// How the host will end the sending of a frame.
#[derive(Clone, Copy)]
enum SendEnd {
    Sent(u64),
    Failed(u64),
    /// The host never says.
    Stalled,
}

/// What the model knows of the frame that is being sent.
struct Sending {
    deadline: u64,
    end: SendEnd,
    job: usize,
}

struct Settings {
    limit: usize,
    pause: u64,
    turn_timeout: u64,
    send_timeout: u64,
    answer_timeout: u64,
    unit_zero: UnitZero,
    strict: bool,
}

struct World<const N: usize> {
    client: TcpClient<N>,
    settings: Settings,
    now: u64,

    // The model.
    jobs: Jobs,
    /// The transaction number of the last attempt of each request, until its answer comes.
    numbers: Vec<Option<u16>>,
    sending: Option<Sending>,
    free_at: u64,
    closed: Option<CloseReason>,
    /// The client has to say that it closes.
    must_close: bool,
    unknown_answers: u32,

    // The connection, and what the host has received.
    wire: VecDeque<(u64, Vec<u8>)>,
    input: Vec<u8>,
}

impl<const N: usize> World<N> {
    fn new(rng: &mut Rng) -> Self {
        let settings = Settings {
            limit: rng.pick(&[1, 1, 2, N, usize::MAX]),
            pause: rng.pick(&[0, 0, 3, 20, 90]),
            turn_timeout: rng.pick(&[10, 40, 80, 300]),
            send_timeout: rng.pick(&[5, 20, 50]),
            answer_timeout: rng.pick(&[20, 50, 100]),
            unit_zero: rng.pick(&[UnitZero::Broadcast, UnitZero::Device]),
            strict: rng.percent(20),
        };
        let retries = Retries {
            max: rng.pick(&[0, 1, 2, 5]),
            delay: lasting(rng.pick(&[0, 0, 7, 40])),
        };
        let mut config = Config::new(lasting(0));
        config.limit = settings.limit;
        config.pause = lasting(settings.pause);
        config.turn_timeout = lasting(settings.turn_timeout);
        config.send_timeout = lasting(settings.send_timeout);
        config.answer_timeout = lasting(settings.answer_timeout);
        config.retries = retries;
        config.unit_zero = settings.unit_zero;
        config.strict = settings.strict;
        Self {
            client: TcpClient::new(config),
            settings,
            now: 0,
            jobs: Jobs::new(retries),
            numbers: Vec::new(),
            sending: None,
            free_at: 0,
            closed: None,
            must_close: false,
            unknown_answers: 0,
            wire: VecDeque::new(),
            input: Vec::new(),
        }
    }

    // What the model says.

    fn limit(&self) -> usize {
        self.settings.limit.clamp(1, N)
    }

    fn turn_timeout(&self) -> u64 {
        if self.limit() == 1 {
            self.settings.turn_timeout.max(self.settings.pause)
        } else {
            self.settings.turn_timeout
        }
    }

    fn pause(&mut self) {
        if self.limit() == 1 {
            self.free_at = self.free_at.max(self.now + self.settings.pause);
        }
    }

    fn close(&mut self, reason: CloseReason) {
        self.closed = Some(reason);
        self.must_close = true;
        self.sending = None;
        self.jobs.close(self.now, reason);
    }

    /// The request that has to go out now.
    fn next_to_send(&self) -> Option<usize> {
        if self.closed.is_some() || self.sending.is_some() || self.free_at > self.now {
            return None;
        }
        let waiting = self.jobs.waiting();
        let in_time = waiting
            .filter(|(_, since)| *since <= self.now && self.free_at <= since + self.turn_timeout());
        in_time
            .min_by_key(|(job, since)| (*since, *job))
            .map(|(job, _)| job)
    }

    /// When something ends or starts by itself.
    fn next_deadline(&self) -> Option<u64> {
        let first = self.next_to_send();
        let waiting = self.jobs.waiting().filter(|(job, _)| Some(*job) != first);
        let turns = waiting.map(|(_, since)| {
            let limit = since + self.turn_timeout();
            let turn = since.max(self.free_at);
            if self.sending.is_none() && turn > self.now && turn < limit {
                turn
            } else {
                limit
            }
        });
        let answers = self.jobs.all.iter().filter_map(|job| match job.state {
            State::Sent { deadline } => Some(deadline),
            _ => None,
        });
        let sending = self.sending.as_ref().map(|sending| sending.deadline);
        turns.chain(answers).chain(sending).min()
    }

    fn places_taken(&self) -> usize {
        let jobs = self.jobs.all.iter().enumerate();
        jobs.filter(|(index, job)| {
            // A frame whose caller gave up is still sent, and keeps its place.
            let is_sending = self
                .sending
                .as_ref()
                .is_some_and(|sending| sending.job == *index);
            job.state != State::Over || is_sending && !self.is_answered(*index)
        })
        .count()
    }

    /// Whether the answer came before the end of sending.
    fn is_answered(&self, job: usize) -> bool {
        self.numbers[job].is_none()
    }

    fn model_deadline(&mut self) {
        if self
            .sending
            .as_ref()
            .is_some_and(|sending| sending.deadline <= self.now)
        {
            self.model_send_failed(Reason::SendTimeout);
            return;
        }
        let mut is_late = false;
        for index in 0..self.jobs.all.len() {
            if matches!(self.jobs.all[index].state, State::Sent { deadline } if deadline <= self.now)
            {
                self.jobs.end(self.now, index, Err(Reason::NoAnswer));
                is_late = true;
            }
        }
        if is_late {
            self.pause();
            if self.settings.strict {
                self.close(CloseReason::NoAnswer);
                return;
            }
        }
        let first = self.next_to_send();
        let over: Vec<_> = self
            .jobs
            .waiting()
            .filter(|(job, since)| Some(*job) != first && since + self.turn_timeout() <= self.now)
            .collect();
        for (job, _) in over {
            self.jobs.end_unsent(job, Reason::NotSent);
        }
    }

    fn model_sent(&mut self) {
        let Some(Sending { job: index, .. }) = self.sending.take() else {
            return;
        };
        self.free_at = self.free_at.max(self.now);
        let is_answered = self.is_answered(index);
        let job = &mut self.jobs.all[index];
        if job.state == State::Sending && !is_answered {
            if job.expects_answer {
                let deadline = self.now + job.timeout;
                job.state = State::Sent { deadline };
                return;
            }
            self.jobs.end(self.now, index, Ok(()));
        }
        self.pause();
    }

    fn model_send_failed(&mut self, reason: Reason) {
        let Some(Sending { job, .. }) = self.sending.take() else {
            return;
        };
        if self.jobs.all[job].state == State::Sending {
            self.jobs.end(self.now, job, Err(reason));
        }
        self.close(CloseReason::SendingStopped);
    }

    /// Says what the frame is worth. Returns the request that it answers.
    fn model_frame(&mut self, number: u16, unit_id: u8, pdu: &[u8]) -> Option<usize> {
        let job = self.jobs.all.iter().enumerate().find(|(index, job)| {
            matches!(job.state, State::Sending | State::Sent { .. })
                && job.expects_answer
                && self.numbers[*index] == Some(number)
        });
        let Some((index, job)) = job else {
            self.unknown_answers += 1;
            return None;
        };
        let expected = job.plan.unit_id;
        let result = if unit_id == expected {
            job.plan.judge(pdu)
        } else {
            Err(Reason::WrongUnit {
                expected,
                actual: unit_id,
            })
        };
        self.jobs.end(self.now, index, result);
        // The end of sending is no longer about this request.
        self.numbers[index] = None;
        self.pause();
        let is_wrong = matches!(
            result,
            Err(Reason::WrongUnit { .. } | Reason::WrongAnswer(_))
        );
        if is_wrong && self.settings.strict {
            self.close(CloseReason::WrongAnswer);
        }
        result.is_ok().then_some(index)
    }

    // What the host does. After each call to the client, the model does the same.

    fn submit(&mut self, rng: &mut Rng, counts: &mut Counts) {
        let tag = self.jobs.all.len() as u16;
        let plan = if rng.percent(3) {
            Plan::listen_only()
        } else {
            Plan::random(rng, tag)
        };
        let is_broadcast = plan.unit_id == 0 && self.settings.unit_zero == UnitZero::Broadcast;
        let has_place = self.client.has_place();
        let submitted = self.client.submit(at(self.now), &plan.request());
        assert_eq!(submitted.is_ok(), has_place);
        if self.closed.is_some() {
            assert_eq!(submitted, Err(SubmitError::Closed));
        } else if self.places_taken() >= self.limit() {
            assert_eq!(submitted, Err(SubmitError::Full));
            counts.add("refused: full");
        } else {
            let id = submitted.unwrap();
            let expects = !is_broadcast && plan.pdu != Plan::listen_only().pdu;
            let is_used = |job: &Job| job.id.place() == id.place();
            let is_free = |job: &Job| job.state == State::Over;
            assert!(self.jobs.all.iter().filter(|job| is_used(job)).all(is_free));
            counts.add("requests");
            self.jobs
                .submit(self.now, id, plan, expects, self.settings.answer_timeout);
            self.numbers.push(None);
        }
    }

    fn cancel(&mut self, job: usize, counts: &mut Counts) {
        self.client.cancel(at(self.now), self.jobs.all[job].id);
        let state = self.jobs.all[job].state;
        if state != State::Over {
            self.jobs.give_up(job);
            counts.add("callers that gave up");
        }
        if matches!(state, State::Sent { .. }) {
            self.pause();
        }
    }

    /// Passes in all that has arrived.
    fn read(&mut self, counts: &mut Counts) {
        while self.wire.front().is_some_and(|(time, _)| *time <= self.now) {
            self.input.extend(self.wire.pop_front().unwrap().1);
        }
        loop {
            let input = std::mem::take(&mut self.input);
            let received = self.client.on_bytes(at(self.now), &input);
            if self.closed.is_some() {
                assert_eq!((received.used, received.answer), (input.len(), None));
                return;
            }
            let (used, answered) = match find_frame(&input) {
                Ok(Found::Incomplete { .. }) => (0, None),
                Ok(Found::Frame(frame)) => {
                    counts.add("frames received");
                    let number = frame.header.transaction_id.get();
                    let job = self.model_frame(number, frame.header.unit_id, frame.pdu);
                    (frame.header.adu_length(), job)
                }
                Err(error) => {
                    self.close(CloseReason::Header(error));
                    (input.len(), None)
                }
            };
            assert_eq!(received.used, used);
            let answer = received.answer.map(|answer| {
                assert_eq!(input[answer.start..used], *answer.pdu);
                (answer.request, answer.pdu)
            });
            // This is the answer that the device has made for this request, and no other.
            let expected = answered.map(|index| {
                let job = &self.jobs.all[index];
                (job.id, &job.plan.answer[..])
            });
            assert_eq!(answer, expected);
            self.input = input[used..].to_vec();
            if used == 0 {
                return;
            }
        }
    }

    fn report_sending(&mut self) {
        match self.sending.as_ref().map(|sending| sending.end) {
            Some(SendEnd::Sent(time)) if time <= self.now => {
                self.client.on_sent(at(self.now));
                self.model_sent();
            }
            Some(SendEnd::Failed(time)) if time <= self.now => {
                self.client.on_send_failed(at(self.now));
                self.model_send_failed(Reason::SendFailed);
            }
            _ => {}
        }
    }

    /// Does all that is due, as a host does when it wakes.
    fn wake(&mut self, rng: &mut Rng, counts: &mut Counts) {
        // An answer can be read before the end of sending is reported.
        if rng.percent(50) {
            self.report_sending();
            self.read(counts);
        } else {
            self.read(counts);
            self.act(rng, counts);
            self.report_sending();
        }
        self.client.on_deadline(at(self.now));
        self.model_deadline();
        let next = self.client.next_deadline();
        assert!(
            next.is_none_or(|next| next > at(self.now)),
            "{next:?} {}",
            self.now
        );
        self.act(rng, counts);
    }

    /// Does what the client says until it has nothing more.
    fn act(&mut self, rng: &mut Rng, counts: &mut Counts) {
        loop {
            match self.client.poll_action() {
                Action::Idle => break,
                Action::Close(reason) => {
                    assert!(self.must_close);
                    self.must_close = false;
                    assert_eq!(self.closed, Some(reason));
                    let name = format!("{reason:?}");
                    let name = name.split('(').next().unwrap();
                    counts.add(&format!("close: {name}"));
                }
                Action::AttemptEnded {
                    transaction_id,
                    end,
                } => {
                    let job = &self.jobs.all[self.jobs.find(end.request)];
                    assert_eq!(transaction_id != 0, job.expects_answer);
                    let event = Event::AttemptEnded(end.request, end.attempt, end.result);
                    self.jobs.reported(&event, counts);
                }
                Action::Done { request, result } => {
                    self.jobs.reported(&done(request, result), counts);
                }
                Action::Send(frame) => {
                    let mut output = [0; 260];
                    let sent = frame.write_to(&mut output).to_vec();
                    let number = frame.transaction_id;
                    let index = self.jobs.find(frame.request);
                    assert_eq!(self.next_to_send(), Some(index));
                    let plan = self.jobs.all[index].plan.clone();
                    assert_eq!(sent, adu(number, plan.unit_id, &plan.pdu));
                    let is_used = |(other, job): (usize, &Job)| {
                        job.state != State::Over && self.numbers[other] == Some(number)
                    };
                    let expects_answer = self.jobs.all[index].expects_answer;
                    assert_eq!(number != 0, expects_answer);
                    let is_free = !self.jobs.all.iter().enumerate().any(is_used);
                    assert!(is_free || !expects_answer);

                    counts.add("frames sent");
                    self.jobs.start(index);
                    self.numbers[index] = Some(number);
                    let took = rng.below(6);
                    let end = match rng.below(100) {
                        0 => SendEnd::Failed(self.now + took),
                        1 => SendEnd::Stalled,
                        2..=6 => SendEnd::Sent(self.now + rng.below(60)),
                        _ => SendEnd::Sent(self.now + took),
                    };
                    self.sending = Some(Sending {
                        deadline: self.now + self.settings.send_timeout,
                        end,
                        job: index,
                    });
                    let is_broadcast = !expects_answer && plan.unit_id == 0;
                    if expects_answer || (is_broadcast && rng.percent(20)) {
                        self.device(rng, counts, number, &plan);
                    }
                }
            }
        }
        self.jobs.assert_all_reported();
        assert!(!self.must_close);
        assert_eq!(self.next_to_send(), None, "a request should have gone out");
        assert_eq!(self.client.next_deadline(), self.next_deadline().map(at));
        assert_eq!(self.client.is_open(), self.closed.is_none());
        assert_eq!(
            self.client.take_counters().unknown_answers,
            self.unknown_answers
        );
        self.unknown_answers = 0;
    }

    /// The device receives a request, and does something with it.
    fn device(&mut self, rng: &mut Rng, counts: &mut Counts, number: u16, plan: &Plan) {
        let delay = if rng.percent(85) {
            rng.below(20)
        } else {
            rng.below(250)
        };
        let mut unit_id = plan.unit_id;
        let mut copies = 1;
        let mut number = number;
        let (what, answer) = match rng.below(40) {
            0..=2 => return counts.add("device: no answer"),
            3..=6 => ("an exception", plan.exception(rng)),
            7 | 8 => ("a wrong answer", plan.wrong_answer(rng)),
            9 => {
                unit_id ^= 4;
                ("another unit", plan.answer.clone())
            }
            10 | 11 => {
                copies = 2;
                ("two answers", plan.answer.clone())
            }
            12 => {
                number += 30_000;
                ("another number", plan.answer.clone())
            }
            13 if rng.percent(30) => {
                let start = self.wire.back().map_or(0, |(time, _)| *time);
                let header = vec![0, 1, 0, rng.pick(&[0, 1]), 0, rng.pick(&[0, 1, 255]), 1, 3];
                self.wire.push_back((start.max(self.now + delay), header));
                return counts.add("device: a bad header");
            }
            _ => ("the answer", plan.answer.clone()),
        };
        counts.add(&format!("device: {what}"));
        for _ in 0..copies {
            // A device answers in any order. The connection keeps the order in which it
            // sends, so a frame goes between others, but not into one.
            let mut frame = &adu(number, unit_id, &answer)[..];
            let last = self.wire.back().map_or(0, |(time, _)| *time);
            let mut time = (self.now + delay).max(last);
            while !frame.is_empty() {
                let len = if rng.percent(60) {
                    frame.len()
                } else {
                    rng.below(9) as usize + 1
                };
                let (part, rest) = frame.split_at(len.min(frame.len()));
                self.wire.push_back((time, part.to_vec()));
                time += rng.pick(&[0, 1, 5]);
                frame = rest;
            }
        }
    }

    /// When something happens next, if nobody does anything.
    fn next_event(&self) -> Option<u64> {
        let sending = self.sending.as_ref().and_then(|sending| match sending.end {
            SendEnd::Sent(time) | SendEnd::Failed(time) => Some(time),
            SendEnd::Stalled => None,
        });
        let arrival = self.wire.front().map(|(time, _)| *time);
        let deadline = self.client.next_deadline().map(|time| time.as_nanos());
        [sending, arrival, deadline].into_iter().flatten().min()
    }

    fn step(&mut self, rng: &mut Rng, counts: &mut Counts) {
        match rng.below(100) {
            0..=34 => self.submit(rng, counts),
            35..=42 if !self.jobs.all.is_empty() => {
                // Mostly one of the last, which may not be over yet.
                let back = rng.below(8).min(self.jobs.all.len() as u64 - 1) as usize;
                let job = self.jobs.all.len() - 1 - back;
                self.cancel(job, counts);
            }
            43 if rng.percent(20) => {
                self.read(counts);
                self.client.on_closed(at(self.now));
                if self.closed.is_none() {
                    self.close(CloseReason::Ended);
                    counts.add("connections that ended");
                }
                self.must_close = false;
            }
            44..=47 => {
                // Calls that do not fit, at a time that has passed.
                let past = at(self.now / 2);
                if self.sending.is_none() {
                    self.client.on_sent(past);
                    self.client.on_send_failed(past);
                }
                if self
                    .client
                    .next_deadline()
                    .is_none_or(|next| next > at(self.now))
                {
                    self.client.on_deadline(past);
                }
            }
            _ => {
                let next = self.next_event().unwrap_or(self.now + 10).max(self.now);
                self.now = match rng.below(10) {
                    // A host that is late, or that wakes too early.
                    0 => next + rng.below(30),
                    1 => self.now + (next - self.now) / 2,
                    _ => next,
                };
                self.wake(rng, counts);
                return;
            }
        }
        self.act(rng, counts);
    }
}

fn run<const N: usize>(rng: &mut Rng, counts: &mut Counts) {
    let mut world = World::<N>::new(rng);
    let steps = 20 + rng.below(200);
    for _ in 0..steps {
        world.step(rng, counts);
        if world.closed.is_some() && rng.percent(20) {
            break;
        }
    }
    // Nobody asks for anything more. Every request ends within its limits.
    while let Some(next) = world.next_event() {
        world.now = next.max(world.now);
        world.wake(rng, counts);
    }
    counts.add_many("steps", steps);
    assert!(world.jobs.is_over());
    assert_eq!(world.client.next_deadline(), None);
}

#[test]
fn sim_tcp() {
    let counts = simulate("Modbus/TCP", 6_000, |rng, counts| match rng.below(4) {
        0 => run::<1>(rng, counts),
        1 => run::<2>(rng, counts),
        2 => run::<4>(rng, counts),
        _ => run::<16>(rng, counts),
    });
    // The simulation reaches every kind of result.
    for what in [
        "result: done",
        "result: NotSent, unsent",
        "result: SendFailed",
        "result: SendTimeout",
        "result: NoAnswer",
        "result: Exception",
        "result: WrongUnit",
        "result: WrongAnswer",
        "result: UnusedBits",
        "result: Closed",
        "result: Closed, unsent",
        "result: Cancelled",
        "result: Cancelled, unsent",
        "close: SendingStopped",
        "close: Header",
        "close: NoAnswer",
        "close: WrongAnswer",
        "connections that ended",
        "refused: full",
    ] {
        assert!(counts.get(what) > 0, "{what}");
    }
}
