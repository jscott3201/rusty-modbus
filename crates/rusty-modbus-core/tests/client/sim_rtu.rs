//! A simulated host and simulated devices on an RTU line.
//!
//! The devices keep to what the notes ask of them: what one says to a request starts before
//! the quiet time after it is over, and has no gap as long as the quiet time. Then no value
//! may reach another request. An [`Unruly`] device does not keep to it.

use std::collections::VecDeque;

use rusty_modbus_core::client::rtu::{Action, Config, Counters, Line, RtuClient};
use rusty_modbus_core::client::{CloseReason, Reason, Retries, SubmitError};
use rusty_modbus_core::rtu::assembler::{Assembler, DiscardReason, Outcome};
use rusty_modbus_core::rtu::{AduError, Frame, Timing, check_frame, encode, response_length};

use crate::common::Event;
use crate::sim::{Counts, Jobs, Plan, Rng, State, at, done, lasting, simulate};

fn adu(unit_id: u8, pdu: &[u8]) -> Vec<u8> {
    let mut output = [0; 256];
    let len = encode(unit_id, pdu, &mut output).unwrap();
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

/// Who has the line, in the words of the notes.
#[derive(Clone, Copy)]
enum Holder {
    Nobody,
    /// A request that is being sent.
    Sending {
        job: usize,
        deadline: u64,
        end: SendEnd,
    },
    /// A request that can still be answered, also if its caller gave up.
    Asked {
        job: usize,
        deadline: u64,
    },
}

/// What a device does that no client can notice. A value can then reach another request.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unruly {
    /// It answers after the quiet time.
    TooLate,
    /// It answers twice, and the line is free between the two.
    Twice,
}

struct Settings {
    /// t3.5, the quiet time and the turnaround time, or nothing for RTU over TCP.
    serial: Option<(u64, u64, u64)>,
    /// The host hears single bytes, and uses the timed assembler.
    is_timed: bool,
    pause: u64,
    send_timeout: u64,
    answer_timeout: u64,
    unruly: Option<Unruly>,
}

struct World {
    client: RtuClient,
    settings: Settings,
    now: u64,

    // The model.
    jobs: Jobs,
    holder: Holder,
    last_byte: Option<u64>,
    /// There was a fault, or something that nobody asked for, since the last request.
    needs_quiet: bool,
    not_before: u64,
    closed: Option<CloseReason>,
    must_close: bool,
    must_stop: bool,
    counters: Counters,

    // The line: single bytes, and the request that they are about.
    wire: VecDeque<(u64, u8, Option<usize>)>,
    /// The whole frames that the devices have sent.
    said: Vec<Vec<u8>>,
    input: Vec<u8>,
    /// How many bytes at the front of `input` came before the last request. A host that is
    /// late can find that a time is over and the line is free at the same moment.
    old: usize,
    assembler: Assembler,
}

impl World {
    fn new(rng: &mut Rng) -> Self {
        let silence = rng.pick(&[4, 8]);
        let serial = (
            silence,
            rng.pick(&[0, 2, 20, 50]),
            rng.pick(&[0, 10, 30, 400]),
        );
        let is_serial = rng.percent(75);
        let settings = Settings {
            serial: is_serial.then_some(serial),
            is_timed: is_serial && rng.percent(40),
            pause: rng.pick(&[0, 0, 5, 60, 500]),
            send_timeout: rng.pick(&[15, 40]),
            answer_timeout: rng.pick(&[60, 100]),
            unruly: match rng.below(20) {
                0 | 1 => Some(Unruly::TooLate),
                2 | 3 => Some(Unruly::Twice),
                _ => None,
            },
        };
        let retries = Retries {
            max: rng.pick(&[0, 1, 2, 5]),
            delay: lasting(rng.pick(&[0, 0, 7, 90])),
        };
        let mut config = Config::over_tcp(lasting(settings.answer_timeout));
        if let Some((silence, quiet, turnaround)) = settings.serial {
            config.line = Line::Serial {
                silence: lasting(silence),
                quiet: lasting(quiet),
                turnaround: lasting(turnaround),
            };
        }
        config.pause = lasting(settings.pause);
        config.send_timeout = lasting(settings.send_timeout);
        config.retries = retries;
        Self {
            client: RtuClient::new(config),
            settings,
            now: 0,
            jobs: Jobs::new(retries),
            holder: Holder::Nobody,
            last_byte: None,
            needs_quiet: false,
            not_before: 0,
            closed: None,
            must_close: false,
            must_stop: false,
            counters: Counters::default(),
            wire: VecDeque::new(),
            said: Vec::new(),
            input: Vec::new(),
            old: 0,
            assembler: Assembler::new(Timing::new(lasting(1), lasting(silence)).unwrap()),
        }
    }

    // What the model says.

    fn silence(&self) -> u64 {
        self.settings.serial.map_or(0, |(silence, ..)| silence)
    }

    fn quiet(&self) -> u64 {
        self.settings
            .serial
            .map_or(0, |(silence, quiet, _)| quiet.max(silence))
    }

    fn turnaround(&self) -> u64 {
        self.settings
            .serial
            .map_or(0, |(.., turnaround)| turnaround)
    }

    /// When the next request can go out, if nobody has the line.
    fn free_at(&self) -> Option<u64> {
        let gap = if self.needs_quiet {
            self.quiet()
        } else {
            self.silence()
        };
        let silent_at = self.last_byte.map_or(0, |last| last + gap);
        matches!(self.holder, Holder::Nobody).then(|| silent_at.max(self.not_before))
    }

    fn limit(&self, job: usize) -> u64 {
        let wait = (self.jobs.all[job].timeout + self.quiet())
            .max(self.turnaround())
            .max(self.settings.pause);
        match self.jobs.all[job].state {
            State::Waiting { since } => since + wait,
            _ => panic!(),
        }
    }

    /// The request that has to go out now.
    fn next_to_send(&self) -> Option<usize> {
        let (job, since) = self.jobs.waiting().next()?;
        let free_at = self.free_at()?;
        let is_now = since.max(free_at) <= self.now && free_at <= self.limit(job);
        is_now.then_some(job)
    }

    fn next_deadline(&self) -> Option<u64> {
        let line = match self.holder {
            Holder::Nobody => None,
            Holder::Sending { deadline, .. } | Holder::Asked { deadline, .. } => Some(deadline),
        };
        let first = self.next_to_send();
        let waiting = self
            .jobs
            .waiting()
            .next()
            .filter(|(job, _)| Some(*job) != first);
        let turn = waiting.map(|(job, since)| {
            let turn = self.free_at().map_or(u64::MAX, |free| free.max(since));
            turn.min(self.limit(job))
        });
        line.into_iter().chain(turn).min()
    }

    fn wait_until(&mut self, time: u64) {
        self.not_before = self.not_before.max(time);
    }

    fn close(&mut self, reason: CloseReason) {
        self.closed = Some(reason);
        self.must_close = true;
        self.holder = Holder::Nobody;
        self.jobs.close(self.now, reason);
    }

    /// Something is wrong on the line. The real answer can come until `deadline`.
    fn fault(&mut self, deadline: u64, reason: CloseReason) {
        self.holder = Holder::Nobody;
        self.needs_quiet = true;
        self.wait_until(deadline + self.quiet());
        if self.settings.serial.is_none() {
            self.close(reason);
        }
    }

    /// The request that has the line fails, or was given up before.
    fn fail(&mut self, reason: Reason, close: CloseReason) {
        let Holder::Asked { job, deadline } = self.holder else {
            return;
        };
        if self.jobs.all[job].state != State::Over {
            self.jobs.end(self.now, job, Err(reason));
        }
        self.wait_until(self.now + self.settings.pause);
        self.fault(deadline, close);
    }

    fn unasked(&mut self) {
        self.counters.unasked += 1;
        self.fault(0, CloseReason::UnaskedBytes);
    }

    /// A good frame came while a request has the line. Returns the request if it is
    /// answered.
    fn model_frame(&mut self, unit_id: u8, pdu: &[u8]) -> Option<usize> {
        let Holder::Asked { job, .. } = self.holder else {
            return None;
        };
        let plan = &self.jobs.all[job].plan;
        if unit_id != plan.unit_id {
            self.counters.other_units += 1;
            return None;
        }
        let is_wanted = self.jobs.all[job].state != State::Over;
        let result = if is_wanted {
            plan.judge(pdu)
        } else {
            // The function and the length are right. Some answers have a count of their own. A
            // damaged one can have the right CRC by chance, and a length that is not its own.
            let has_its_length = match *pdu {
                [0x80..=0xFF, ..] => pdu.len() == 2,
                [0x18, high, low, ref values @ ..] => {
                    values.len() == usize::from(u16::from_be_bytes([high, low]))
                }
                [0x41, count, ref values @ ..] => values.len() == usize::from(count),
                _ => pdu.len() == plan.answer.len(),
            };
            if pdu[0] & 0x7F != plan.pdu[0] || !has_its_length {
                self.fail(Reason::Cancelled, CloseReason::WrongAnswer);
                return None;
            }
            self.counters.unwanted_answers += 1;
            Ok(())
        };
        if let Err(reason @ Reason::WrongAnswer(_)) = result {
            self.fail(reason, CloseReason::WrongAnswer);
            return None;
        }
        self.holder = Holder::Nobody;
        self.wait_until(self.now + self.settings.pause);
        if !is_wanted {
            return None;
        }
        self.jobs.end(self.now, job, result);
        result.is_ok().then_some(job)
    }

    /// Reads the bytes at the front of the input. Returns how many are used, and the
    /// request that is answered.
    fn model_bytes(&mut self) -> (usize, Option<usize>) {
        let all = self.input.len();
        if all == 0 {
            return (0, None);
        }
        let job = match self.holder {
            Holder::Nobody => {
                self.unasked();
                return (all, None);
            }
            Holder::Sending { .. } => return (std::mem::take(&mut self.old), None),
            Holder::Asked { job, .. } => job,
        };
        if self.old > 0 {
            return (std::mem::take(&mut self.old), None);
        }
        let pending = self.jobs.all[job].plan.pending();
        let len = match response_length(&self.input, Some(&pending)) {
            Ok(Some(len)) if len <= all => len,
            Ok(_) => return (0, None),
            Err(error) => {
                self.fail(Reason::NoLength(error), CloseReason::BadFrame);
                return (all, None);
            }
        };
        let adu = self.input[..len].to_vec();
        match check_frame(&adu) {
            Ok(frame) => {
                let answered = self.model_frame(frame.unit_id, frame.pdu);
                if matches!(self.holder, Holder::Asked { .. }) {
                    return (len, None);
                }
                if all > len && self.closed.is_none() {
                    self.unasked();
                }
                (all, answered)
            }
            Err(AduError::CrcMismatch { expected, actual }) => {
                let reason = Reason::WrongCrc { expected, actual };
                self.fail(reason, CloseReason::BadFrame);
                (all, None)
            }
            Err(error) => panic!("{error}"),
        }
    }

    fn model_deadline(&mut self) {
        match self.holder {
            Holder::Sending { deadline, .. } if deadline <= self.now => {
                self.model_send_failed(Reason::SendTimeout);
                self.must_stop = self.closed.is_none();
            }
            Holder::Asked { deadline, .. } if deadline <= self.now => {
                self.fail(Reason::NoAnswer, CloseReason::NoAnswer);
            }
            _ => {}
        }
        let waiting = self.jobs.waiting().next();
        if let Some((job, _)) = waiting {
            let limit = self.limit(job);
            if limit <= self.now && self.free_at().is_none_or(|free| free > limit) {
                self.jobs.end_unsent(job, Reason::NotSent);
            }
        }
    }

    fn model_sent(&mut self) {
        let Holder::Sending { job: index, .. } = self.holder else {
            return;
        };
        self.last_byte = self.last_byte.max(Some(self.now));
        let job = &mut self.jobs.all[index];
        let deadline = self.now + job.timeout;
        if job.expects_answer {
            if job.state == State::Sending {
                job.state = State::Sent { deadline };
            }
            self.holder = Holder::Asked {
                job: index,
                deadline,
            };
            return;
        }
        if job.state == State::Sending {
            self.jobs.end(self.now, index, Ok(()));
        }
        self.holder = Holder::Nobody;
        self.wait_until(self.now + self.turnaround().max(self.settings.pause));
    }

    fn model_send_failed(&mut self, reason: Reason) {
        let Holder::Sending { job, .. } = self.holder else {
            return;
        };
        let deadline = if self.jobs.all[job].expects_answer {
            self.now + self.jobs.all[job].timeout
        } else {
            self.wait_until(self.now + self.turnaround());
            self.now
        };
        self.wait_until(self.now + self.settings.pause);
        if self.jobs.all[job].state != State::Over {
            self.jobs.end(self.now, job, Err(reason));
        }
        self.fault(deadline, CloseReason::SendingStopped);
    }

    // What the host does. After each call to the client, the model does the same.

    fn submit(&mut self, rng: &mut Rng, counts: &mut Counts) {
        let tag = self.jobs.all.len() as u16;
        let plan = if rng.percent(3) {
            Plan::listen_only()
        } else if self.settings.unruly.is_some() && rng.percent(70) {
            Plan::read_one(tag)
        } else {
            Plan::random(rng, tag)
        };
        let has_place = self.client.has_place();
        let submitted = self.client.submit(at(self.now), &plan.request());
        assert_eq!(submitted.is_ok(), has_place);
        let is_taken = self.jobs.all.iter().enumerate().any(|(index, job)| {
            let is_sending = matches!(self.holder, Holder::Sending { job, .. } if job == index);
            is_sending || job.state != State::Over
        });
        if self.closed.is_some() {
            assert_eq!(submitted, Err(SubmitError::Closed));
        } else if is_taken {
            assert_eq!(submitted, Err(SubmitError::Full));
            counts.add("refused: full");
        } else {
            let expects = plan.unit_id != 0 && plan.pdu != Plan::listen_only().pdu;
            counts.add("requests");
            let timeout = self.settings.answer_timeout;
            self.jobs
                .submit(self.now, submitted.unwrap(), plan, expects, timeout);
        }
    }

    fn cancel(&mut self, job: usize, counts: &mut Counts) {
        self.client.cancel(at(self.now), self.jobs.all[job].id);
        if self.jobs.all[job].state != State::Over {
            self.jobs.give_up(job);
            counts.add("callers that gave up");
        }
    }

    /// Checks that this answer is the one that the device has made for this request.
    fn check_answer(&self, answer: Option<&[u8]>, answered: Option<usize>, counts: &mut Counts) {
        let Some(index) = answered else {
            assert_eq!(answer, None);
            return;
        };
        let plan = &self.jobs.all[index].plan;
        let is_right = answer == Some(&plan.answer[..]);
        if !is_right && !self.said.contains(&adu(plan.unit_id, answer.unwrap())) {
            // No client can see this. It happens to one damaged frame in 65,536.
            counts.add("damaged frames whose CRC is right by chance");
            return;
        }
        match self.settings.unruly {
            Some(Unruly::TooLate) if !is_right => {
                counts.add("values of another request, from a device that was too late");
            }
            Some(Unruly::Twice) if !is_right => {
                counts.add("values of another request, from a device that answered twice");
            }
            _ => assert!(is_right, "{answer:X?} for {:X?}", self.jobs.all[index]),
        }
    }

    /// Passes in all that has arrived, in groups as an operating system delivers it.
    fn read_bytes(&mut self, counts: &mut Counts) {
        let held = self.input.len();
        while self
            .wire
            .front()
            .is_some_and(|(time, ..)| *time <= self.now)
        {
            self.input.push(self.wire.pop_front().unwrap().1);
        }
        if self.input.len() > held && self.closed.is_none() {
            self.last_byte = Some(self.now);
        }
        loop {
            let input = self.input.clone();
            let received = self.client.on_bytes(at(self.now), &input);
            if self.closed.is_some() {
                assert_eq!((received.used, received.answer), (input.len(), None));
                self.input.clear();
                return;
            }
            let (used, answered) = self.model_bytes();
            assert_eq!(received.used, used);
            let answer = received.answer.map(|answer| {
                assert_eq!(answer.request, self.jobs.all[answered.unwrap()].id);
                assert_eq!(answer.start, 1);
                answer.pdu
            });
            self.check_answer(answer, answered, counts);
            self.input.drain(..used);
            if used == 0 {
                return;
            }
        }
    }

    /// Takes single bytes with their times out of a queue, as the main loop of firmware
    /// does. The end of sending is in the same queue.
    fn read_timed(&mut self, counts: &mut Counts) {
        let now = self.now;
        loop {
            let byte = self.wire.front().map(|(time, ..)| *time);
            let end = self.assembler.next_deadline().map(|time| time.as_nanos());
            let sent = self.send_end();
            let times = [byte, end, sent].into_iter().flatten();
            let Some(time) = times.min().filter(|time| *time <= now) else {
                break;
            };
            self.now = time;
            if sent == Some(time) {
                self.report_sending();
                continue;
            }
            let is_byte = byte == Some(time);
            let outcome = if is_byte {
                let (_, byte, _) = self.wire.pop_front().unwrap();
                self.assembler.on_byte(at(time), byte)
            } else {
                self.assembler.on_deadline(at(time))
            };
            match outcome {
                Outcome::Frame(frame) => {
                    let pdu = frame.pdu.to_vec();
                    let unit_id = frame.unit_id;
                    let id = self
                        .client
                        .on_frame(at(time), &Frame { unit_id, pdu: &pdu });
                    self.hear(time.saturating_sub(self.silence()));
                    let answered = self.model_frame(unit_id, &pdu);
                    assert_eq!(id, answered.map(|index| self.jobs.all[index].id));
                    self.check_answer(id.map(|_| &pdu[..]), answered, counts);
                }
                Outcome::Discarded(reason) => {
                    self.client.on_discarded(at(time), reason);
                    self.model_discarded(reason);
                }
                Outcome::Progress | Outcome::Recovered(_) => {}
            }
            if is_byte {
                self.client.on_activity(at(time));
                if self.last_byte < Some(time) {
                    self.hear(time);
                }
            }
        }
        self.now = now;
    }

    fn hear(&mut self, last_byte: u64) {
        if self.closed.is_some() {
            return;
        }
        self.last_byte = self.last_byte.max(Some(last_byte));
        if matches!(self.holder, Holder::Nobody) {
            self.unasked();
        }
    }

    fn model_discarded(&mut self, reason: DiscardReason) {
        let is_after_silence =
            matches!(reason, DiscardReason::TooShort | DiscardReason::CrcMismatch);
        let silent_for = if is_after_silence { self.silence() } else { 0 };
        self.hear(self.now.saturating_sub(silent_for));
        self.fail(Reason::Discarded(reason), CloseReason::BadFrame);
    }

    /// When the host will report the end of sending.
    fn send_end(&self) -> Option<u64> {
        match self.holder {
            Holder::Sending {
                end: SendEnd::Sent(time) | SendEnd::Failed(time),
                ..
            } => Some(time),
            _ => None,
        }
    }

    fn report_sending(&mut self) {
        if self.send_end().is_none_or(|time| time > self.now) {
            return;
        }
        if matches!(
            self.holder,
            Holder::Sending {
                end: SendEnd::Sent(_),
                ..
            }
        ) {
            self.client.on_sent(at(self.now));
            self.model_sent();
        } else {
            self.client.on_send_failed(at(self.now));
            self.model_send_failed(Reason::SendFailed);
        }
    }

    /// Does all that is due, as a host does when it wakes.
    fn wake(&mut self, rng: &mut Rng, counts: &mut Counts) {
        if self.settings.is_timed {
            self.read_timed(counts);
        } else {
            if rng.percent(50) {
                self.read_bytes(counts);
                self.act(rng, counts);
            }
            self.report_sending();
            self.read_bytes(counts);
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
        // Over TCP, a request does not wait for the answer to one that was given up.
        let is_ready = self.jobs.waiting().any(|(_, since)| since <= self.now);
        if self.settings.serial.is_none() && is_ready && matches!(self.holder, Holder::Asked { .. })
        {
            self.close(CloseReason::AnswerOutstanding);
        }
        loop {
            match self.client.poll_action() {
                Action::Idle => break,
                Action::StopSending => assert!(std::mem::take(&mut self.must_stop)),
                Action::Close(reason) => {
                    assert!(std::mem::take(&mut self.must_close));
                    assert_eq!(self.closed, Some(reason));
                    counts.add(&format!("close: {reason:?}"));
                }
                Action::AttemptEnded(end) => {
                    let event = Event::AttemptEnded(end.request, end.attempt, end.result);
                    self.jobs.reported(&event, counts);
                }
                Action::Done { request, result } => {
                    self.jobs.reported(&done(request, result), counts);
                }
                Action::Send(frame) => {
                    let mut output = [0; 256];
                    let sent = frame.write_to(&mut output).to_vec();
                    let index = self.jobs.find(frame.request);
                    self.start(rng, counts, index, &sent);
                }
            }
        }
        self.jobs.assert_all_reported();
        assert!(!self.must_close && !self.must_stop);
        assert_eq!(self.next_to_send(), None, "a request should have gone out");
        assert_eq!(self.client.next_deadline(), self.next_deadline().map(at));
        assert_eq!(self.client.is_open(), self.closed.is_none());
        assert_eq!(
            self.client.take_counters(),
            std::mem::take(&mut self.counters)
        );
    }

    /// The client sends this frame.
    fn start(&mut self, rng: &mut Rng, counts: &mut Counts, index: usize, sent: &[u8]) {
        assert_eq!(self.next_to_send(), Some(index));
        let plan = self.jobs.all[index].plan.clone();
        assert_eq!(sent, adu(plan.unit_id, &plan.pdu));
        // The line is free: nothing that a device says to an earlier request still comes.
        let mut left = self.wire.iter().filter_map(|(.., job)| *job);
        if self.settings.unruly.is_none() {
            assert_eq!(left.next(), None);
        } else if left.next().is_some() {
            counts.add("requests before the last bytes about another one");
        }
        self.old = self.input.len();
        if self.old > 0 {
            counts.add("requests with old bytes in the buffer");
        }

        counts.add("frames sent");
        self.jobs.start(index);
        self.needs_quiet = false;
        let took = sent.len() as u64;
        let deadline = self.now + self.settings.send_timeout;
        let (end, answered_from) = match rng.below(100) {
            0 | 1 => {
                let time = self.now + rng.below(took);
                (SendEnd::Failed(time), time)
            }
            2 => (SendEnd::Stalled, deadline),
            _ => {
                let time = self.now + took;
                (SendEnd::Sent(time), time)
            }
        };
        self.holder = Holder::Sending {
            job: index,
            deadline,
            end,
        };
        if self.jobs.all[index].expects_answer {
            self.device(rng, counts, index, &plan, answered_from);
        }
    }

    /// Puts bytes on the line, the first at `start`.
    fn put(&mut self, rng: &mut Rng, start: u64, bytes: &[u8], about: Option<usize>, gap: u64) {
        if check_frame(bytes).is_ok() && about.is_some() {
            self.said.push(bytes.to_vec());
        }
        let mut time = start;
        for (index, byte) in bytes.iter().enumerate() {
            if index > 0 && gap > 0 {
                time += if rng.percent(3) {
                    rng.below(gap)
                } else {
                    rng.below(gap.min(2))
                };
            }
            // Bytes that arrive at the same moment stay in order.
            let place = self.wire.partition_point(|(other, ..)| *other <= time);
            self.wire.insert(place, (time, *byte, about));
        }
        // Noise inside a frame is another byte than the one that comes next. Otherwise it could
        // end the frame in its place, and the line would be free too early.
        let mut next = None;
        for (_, byte, about) in self.wire.iter_mut().rev() {
            if about.is_some() {
                next = Some(*byte);
            } else if next == Some(*byte) {
                *byte = *byte % 255 + 1;
            }
        }
    }

    /// The time of the last byte about a request.
    fn last_about(&self, index: usize) -> Option<u64> {
        let about = self.wire.iter().filter(|(.., job)| *job == Some(index));
        about.map(|(time, ..)| *time).max()
    }

    /// The device receives a request, whose last byte leaves at `from`, and does something.
    fn device(&mut self, rng: &mut Rng, counts: &mut Counts, index: usize, plan: &Plan, from: u64) {
        // Before the quiet time is over. The host may count from later, but not from
        // earlier.
        let end = from + self.jobs.all[index].timeout + self.quiet();
        let is_too_late = self.settings.unruly == Some(Unruly::TooLate);
        let start = if rng.percent(85) {
            (from + rng.below(20)).min(end - 1)
        } else if is_too_late {
            end + rng.below(150)
        } else {
            end - 1
        };
        let gap = self.quiet();
        let other = || adu(plan.unit_id ^ 4, &plan.answer);
        let answer = adu(plan.unit_id, &plan.answer);
        let put_again = |world: &mut Self, rng: &mut Rng, bytes: &[u8]| {
            let after = world.last_about(index).unwrap();
            let start = after.max(end.saturating_sub(1).min(after + rng.below(80)));
            world.put(rng, start, bytes, Some(index), gap);
        };
        // One that answers twice does so more often.
        let kinds = if self.settings.unruly == Some(Unruly::Twice) {
            60
        } else {
            40
        };
        let what = match rng.below(kinds) {
            0..=2 => "no answer",
            3..=6 => {
                let exception = adu(plan.unit_id, &plan.exception(rng));
                self.put(rng, start, &exception, Some(index), gap);
                "an exception"
            }
            7 | 8 => {
                let wrong = adu(plan.unit_id, &plan.wrong_answer(rng));
                self.put(rng, start, &wrong, Some(index), gap);
                // With its function and length, it counts as the answer to a request that
                // was given up. A device gives only one of those.
                let is_like_it = wrong[1] == answer[1] && wrong.len() == answer.len();
                if rng.percent(50) && !is_too_late && !is_like_it {
                    put_again(self, rng, &answer);
                }
                "a wrong answer"
            }
            9 | 10 => {
                self.put(rng, start, &other(), Some(index), gap);
                if rng.percent(50) && !is_too_late {
                    put_again(self, rng, &answer);
                }
                "another unit"
            }
            11 | 12 | 40.. => {
                self.put(rng, start, &answer, Some(index), gap);
                let after = self.last_about(index).unwrap();
                let next = if self.settings.unruly == Some(Unruly::Twice) {
                    after + rng.below(100)
                } else {
                    // The second one comes before the line has been silent.
                    after + rng.below(self.silence().max(1))
                };
                self.put(rng, next, &answer, Some(index), gap);
                "two answers"
            }
            13 | 14 => {
                let mut damaged = answer.clone();
                let at = rng.below(damaged.len() as u64) as usize;
                damaged[at] ^= 1 << rng.below(8);
                self.put(rng, start, &damaged, Some(index), gap);
                if rng.percent(50) && !is_too_late {
                    put_again(self, rng, &answer);
                }
                "a damaged answer"
            }
            15 => {
                let len = rng.below(answer.len() as u64) as usize;
                self.put(rng, start, &answer[..len], Some(index), gap);
                self.said.retain(|frame| *frame != answer[..len]);
                "a part of the answer"
            }
            _ => {
                self.put(rng, start, &answer, Some(index), gap);
                "the answer"
            }
        };
        counts.add(&format!("device: {what}"));
    }

    /// When something happens next, if nobody does anything.
    fn next_event(&self) -> Option<u64> {
        let arrival = self.wire.front().map(|(time, ..)| *time);
        let silence = self.assembler.next_deadline().map(|time| time.as_nanos());
        let deadline = self.client.next_deadline().map(|time| time.as_nanos());
        let times = [self.send_end(), arrival, silence, deadline];
        times.into_iter().flatten().min()
    }

    fn step(&mut self, rng: &mut Rng, counts: &mut Counts) {
        match rng.below(100) {
            0..=34 => self.submit(rng, counts),
            35..=40 if !self.jobs.all.is_empty() => {
                let back = rng.below(3).min(self.jobs.all.len() as u64 - 1) as usize;
                self.cancel(self.jobs.all.len() - 1 - back, counts);
            }
            41 if rng.percent(10) => {
                self.client.on_closed(at(self.now));
                if self.closed.is_none() {
                    self.close(CloseReason::Ended);
                    counts.add("connections that ended");
                }
                self.must_close = false;
            }
            42 if self.settings.serial.is_some() || rng.percent(20) => {
                // No 0: after a frame that is one byte short, it makes a longer one whose CRC
                // is right.
                let noise: Vec<u8> = (0..=rng.below(9))
                    .map(|_| rng.below(255) as u8 + 1)
                    .collect();
                let start = self.now + rng.below(40);
                self.put(rng, start, &noise, None, 2);
                counts.add("device: noise");
            }
            43..=46 => {
                // Calls that do not fit, at a time that has passed.
                let past = at(self.now / 2);
                if !matches!(self.holder, Holder::Sending { .. }) {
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
                if let Some(last_byte) = self.last_byte {
                    self.client.on_activity(at(last_byte));
                    self.client.on_activity(at(last_byte / 2));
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

#[test]
fn sim_rtu() {
    let counts = simulate("RTU", 6_000, |rng, counts| {
        let mut world = World::new(rng);
        let steps = 20 + rng.below(300);
        for _ in 0..steps {
            world.step(rng, counts);
            if world.closed.is_some() && rng.percent(20) {
                break;
            }
        }
        // Nobody asks for anything more. The request ends within its limits.
        while let Some(next) = world.next_event() {
            world.now = next.max(world.now);
            world.wake(rng, counts);
        }
        counts.add_many("steps", steps);
        assert!(world.jobs.is_over());
        assert_eq!(world.client.next_deadline(), None);
    });
    // The simulation reaches every kind of result.
    for what in [
        "result: done",
        "result: NotSent, unsent",
        "result: SendFailed",
        "result: SendTimeout",
        "result: NoAnswer",
        "result: Exception",
        "result: WrongAnswer",
        "result: WrongCrc",
        "result: NoLength",
        "result: Discarded",
        "result: UnusedBits",
        "result: Closed",
        "result: Closed, unsent",
        "result: Cancelled",
        "result: Cancelled, unsent",
        "close: SendingStopped",
        "close: NoAnswer",
        "close: WrongAnswer",
        "close: BadFrame",
        "close: UnaskedBytes",
        "close: AnswerOutstanding",
        "connections that ended",
        "values of another request, from a device that was too late",
        "values of another request, from a device that answered twice",
    ] {
        assert!(counts.get(what) > 0, "{what}");
    }
}
