//! The rules for Modbus/TCP.

use std::collections::HashSet;

use rusty_modbus_core::client::tcp::{Action, Config, TcpClient, UnitZero};
use rusty_modbus_core::client::{CloseReason, Reason, Repeat, Request, RequestId, SubmitError};
use rusty_modbus_core::mbap::{HeaderError, encode};
use rusty_modbus_core::rtu::AnswerError;
use rusty_modbus_core::time::{Duration, Instant};

use crate::common::{
    BUSY, CUSTOM, End, Event, FUNCTIONS, READ, READ_TWO, WRITE, exception,
    exceptions_of_a_wrong_size, failed, fields, ms, repeat, retries, time, value,
};

/// Waits 500 ms for a turn, 300 ms for the end of sending, and 1 s for an answer.
fn config() -> Config {
    let mut config = Config::new(time(1_000));
    config.turn_timeout = time(500);
    config.send_timeout = time(300);
    config
}

fn with(mut config: Config, change: impl FnOnce(&mut Config)) -> Config {
    change(&mut config);
    config
}

fn adu(transaction_id: u16, unit_id: u8, pdu: &[u8]) -> Vec<u8> {
    let mut output = [0; 260];
    let len = encode(transaction_id, unit_id, pdu, &mut output).unwrap();
    output[..len].to_vec()
}

struct Host<const N: usize>(TcpClient<N>);

impl<const N: usize> Host<N> {
    fn new(config: Config) -> Self {
        Self(TcpClient::new(config))
    }

    /// Runs `poll_action` until it is idle.
    fn events(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            events.push(match self.0.poll_action() {
                Action::Send(frame) => {
                    let mut output = [0; 260];
                    let adu = frame.write_to(&mut output).to_vec();
                    assert_eq!(adu[..2], frame.transaction_id.to_be_bytes());
                    assert_eq!((adu[6], &adu[7..]), (frame.unit_id, frame.pdu));
                    Event::Send(frame.request, adu)
                }
                Action::AttemptEnded { end, .. } => {
                    Event::AttemptEnded(end.request, end.attempt, end.result)
                }
                Action::Done { request, result } => Event::Done(request, fields(result)),
                Action::Close(reason) => Event::Close(reason),
                Action::Idle => return events,
            });
        }
    }

    fn submit(&mut self, now: Instant, pdu: &[u8]) -> RequestId {
        self.0.submit(now, &Request::new(1, pdu)).unwrap()
    }

    /// The transaction number of the only thing to do, which is to send this request.
    fn take_send(&mut self, request: RequestId) -> u16 {
        match &self.events()[..] {
            [Event::Send(sent, adu)] if *sent == request => u16::from_be_bytes([adu[0], adu[1]]),
            other => panic!("{other:?}"),
        }
    }

    /// Submits a request and sends all of it.
    fn send(&mut self, now: Instant, pdu: &[u8]) -> (RequestId, u16) {
        let request = self.submit(now, pdu);
        let transaction_id = self.take_send(request);
        self.0.on_sent(now);
        (request, transaction_id)
    }

    /// Passes in one frame. Returns the request if this is its answer.
    fn receive(
        &mut self,
        now: Instant,
        transaction_id: u16,
        unit_id: u8,
        pdu: &[u8],
    ) -> Option<RequestId> {
        let input = adu(transaction_id, unit_id, pdu);
        let received = self.0.on_bytes(now, &input);
        assert_eq!(received.used, input.len());
        received.answer.map(|answer| {
            assert_eq!((answer.pdu, answer.start), (pdu, 7));
            answer.request
        })
    }

    /// Calls `on_deadline` at the next deadline, which has to be this one.
    fn wait_until(&mut self, deadline: Instant) {
        assert_eq!(self.0.next_deadline(), Some(deadline));
        self.0.on_deadline(deadline);
        assert!(self.0.next_deadline().is_none_or(|next| next > deadline));
    }

    /// The results of the requests that are done, which has to be all there is to do.
    #[track_caller]
    fn assert_done(&mut self, results: &[(RequestId, End)]) {
        let mut events = self.events();
        events.retain(|event| !matches!(event, Event::AttemptEnded(..)));
        let expected: Vec<_> = results
            .iter()
            .map(|(id, end)| Event::Done(*id, *end))
            .collect();
        assert_eq!(events, expected);
    }
}

#[test]
fn answers_reach_their_requests_in_any_order() {
    let mut host = Host::<4>::new(config());
    let sent: Vec<_> = (0..4).map(|_| host.send(ms(0), READ)).collect();
    assert_eq!(
        sent.iter().map(|sent| sent.1).collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    for index in [2, 0, 3, 1] {
        let (request, transaction_id) = sent[index];
        let answer = host.receive(ms(5), transaction_id, 1, &value(transaction_id as u8));
        assert_eq!(answer, Some(request));
        host.assert_done(&[(request, Ok(()))]);
    }
    assert_eq!(host.0.next_deadline(), None);
}

#[test]
fn an_attempt_says_how_it_went() {
    let mut host = Host::<2>::new(with(config(), |config| {
        config.retries = retries(1, 0);
    }));
    let request = host.submit(ms(1), READ);
    let transaction_id = host.take_send(request);
    host.0.on_sent(ms(3));
    host.receive(ms(8), transaction_id, 1, BUSY);
    let Action::AttemptEnded {
        transaction_id: 1,
        end,
    } = host.0.poll_action()
    else {
        panic!();
    };
    assert_eq!((end.request, end.attempt), (request, 1));
    assert_eq!(
        (end.started, end.sent, end.ended),
        (ms(1), Some(ms(3)), ms(8))
    );
    assert_eq!(end.result, Err(exception(6)));

    assert_eq!(host.take_send(request), 2);
    host.receive(ms(9), 2, 1, &value(0));
    let Action::AttemptEnded {
        transaction_id: 2,
        end,
    } = host.0.poll_action()
    else {
        panic!();
    };
    assert_eq!((end.started, end.sent, end.ended), (ms(8), None, ms(9)));
    assert_eq!((end.attempt, end.result), (2, Ok(())));
}

#[test]
fn the_end_of_an_attempt_has_the_number_of_that_attempt() {
    let mut host = Host::<4>::new(config());
    let sent: Vec<_> = (0..4).map(|_| host.send(ms(0), READ)).collect();
    for index in [2, 0, 3, 1] {
        let (request, number) = sent[index];
        host.receive(ms(5), number, 1, &value(0));
        let Action::AttemptEnded {
            transaction_id,
            end,
        } = host.0.poll_action()
        else {
            panic!();
        };
        assert_eq!((end.request, transaction_id), (request, number));
        host.assert_done(&[(request, Ok(()))]);
    }
}

#[test]
fn an_attempt_that_is_given_up_or_closed_says_when_it_was_sent_and_ended() {
    type End = fn(&mut Host<1>, RequestId);
    let ends: [(End, Reason); 2] = [
        (|host, id| host.0.cancel(ms(5), id), Reason::Cancelled),
        (
            |host, _| host.0.on_closed(ms(5)),
            Reason::Closed(CloseReason::Ended),
        ),
    ];
    for (finish, reason) in ends {
        for sent in [None, Some(ms(3))] {
            let mut host = Host::<1>::new(config());
            let request = host.submit(ms(1), READ);
            host.take_send(request);
            if let Some(sent) = sent {
                host.0.on_sent(sent);
            }
            finish(&mut host, request);
            // The attempt was over before this.
            host.0.on_sent(ms(7));
            host.0.on_deadline(ms(8));
            let Action::AttemptEnded { end, .. } = host.0.poll_action() else {
                panic!();
            };
            assert_eq!((end.started, end.sent, end.ended), (ms(1), sent, ms(5)));
            assert_eq!((end.attempt, end.result), (1, Err(reason)));
            host.assert_done(&[(request, failed(reason, 1))]);
        }
    }
}

#[test]
fn input_can_be_split_anywhere_or_hold_several_frames() {
    let mut host = Host::<2>::new(config());
    let (first, _) = host.send(ms(0), READ);
    let (second, _) = host.send(ms(0), READ);
    let input = [adu(2, 1, &value(2)), adu(1, 1, &value(1))].concat();
    for len in 0..11 {
        let received = host.0.on_bytes(ms(1), &input[..len]);
        assert_eq!((received.used, received.answer), (0, None), "{len}");
    }
    let received = host.0.on_bytes(ms(1), &input);
    let answer = received.answer.unwrap();
    assert_eq!((received.used, answer.request), (11, second));
    assert_eq!(&input[answer.start..received.used], &value(2));
    let received = host.0.on_bytes(ms(1), &input[11..]);
    assert_eq!(
        (received.used, received.answer.unwrap().request),
        (11, first)
    );
    assert_eq!(host.0.on_bytes(ms(1), &[]).used, 0);
}

#[test]
fn every_function_goes_out_and_its_answer_comes_back() {
    let mut host = Host::<1>::new(config());
    let custom: (&[u8], &[u8], bool) = (&[0x64, 1], &[0x64, 9, 9, 9], false);
    let transport: (&[u8], &[u8], bool) = (&[0x2B, 0x0D, 1], &[0x2B, 0x0D, 7], false);
    for (request, answer, _) in FUNCTIONS.iter().chain([&custom, &transport]) {
        let (id, transaction_id) = host.send(ms(0), request);
        assert_eq!(
            host.receive(ms(0), transaction_id, 1, answer),
            Some(id),
            "{request:X?}"
        );
        host.assert_done(&[(id, Ok(()))]);
    }
    let longest = [0x64; 253];
    let request = host.submit(ms(0), &longest);
    let events = host.events();
    assert_eq!(events, [Event::Send(request, adu(23, 1, &longest))]);
}

// Time limits.

#[test]
fn a_request_whose_turn_does_not_come_in_time_is_not_sent() {
    let mut host = Host::<3>::new(with(config(), |config| {
        config.send_timeout = time(5_000);
    }));
    let first = host.submit(ms(0), READ);
    host.take_send(first);
    let second = host.submit(ms(100), WRITE);
    let third = host.submit(ms(200), READ);
    assert_eq!(host.events(), []);
    host.0.on_deadline(ms(599));
    host.assert_done(&[]);
    host.wait_until(ms(600));
    assert_eq!(
        host.events(),
        [Event::Done(second, failed(Reason::NotSent, 0))]
    );
    // The other one still has time, and goes out when the first is sent.
    host.0.on_sent(ms(699));
    host.take_send(third);
}

#[test]
fn a_request_whose_turn_came_in_time_goes_out_also_if_the_host_looks_later() {
    let mut host = Host::<2>::new(config());
    let request = host.submit(ms(0), READ);
    host.0.on_deadline(ms(9_000));
    host.take_send(request);

    // The turn of the next one came at its limit.
    let second = host.submit(ms(9_000), READ);
    host.0.on_sent(ms(9_500));
    host.0.on_deadline(ms(9_700));
    host.take_send(second);

    // This one was one step too late.
    let third = host.0.submit(ms(9_700), &Request::new(1, READ));
    assert_eq!(third, Err(SubmitError::Full));
    host.receive(ms(9_700), 1, 1, &value(0));
    host.assert_done(&[(request, Ok(()))]);
    let third = host.submit(ms(9_700), READ);
    host.0
        .on_sent(Instant::from_nanos(ms(10_200).as_nanos() + 1));
    host.wait_until(ms(10_200));
    host.assert_done(&[(third, failed(Reason::NotSent, 0))]);
}

#[test]
fn a_frame_that_takes_too_long_to_send_closes_the_connection() {
    let mut host = Host::<2>::new(with(config(), |config| {
        config.retries = retries(3, 0);
    }));
    let request = host.submit(ms(0), READ);
    host.take_send(request);
    host.wait_until(ms(300));
    assert_eq!(
        host.events(),
        [
            Event::Close(CloseReason::SendingStopped),
            Event::AttemptEnded(request, 1, Err(Reason::SendTimeout)),
            Event::Done(request, failed(Reason::SendTimeout, 1)),
        ]
    );
}

#[test]
fn the_time_for_an_answer_starts_when_sending_ends() {
    let mut host = Host::<2>::new(config());
    let request = host.submit(ms(0), READ);
    host.take_send(request);
    host.0.on_sent(ms(250));
    let mut own = Request::new(1, READ);
    own.answer_timeout = Some(time(40));
    let own = host.0.submit(ms(250), &own).unwrap();
    host.take_send(own);
    host.0.on_sent(ms(260));
    host.wait_until(ms(300));
    host.assert_done(&[(own, failed(Reason::NoAnswer, 1))]);
    host.wait_until(ms(1_250));
    host.assert_done(&[(request, failed(Reason::NoAnswer, 1))]);
    assert_eq!(host.0.next_deadline(), None);
}

#[test]
fn an_answer_that_the_host_holds_wins_over_the_deadline() {
    let mut host = Host::<1>::new(config());
    let (request, transaction_id) = host.send(ms(0), READ);
    assert_eq!(
        host.receive(ms(7_000), transaction_id, 1, &value(1)),
        Some(request)
    );
    host.0.on_deadline(ms(7_000));
    host.assert_done(&[(request, Ok(()))]);
}

#[test]
fn nothing_changes_before_a_deadline() {
    let mut host = Host::<2>::new(config());
    host.0.on_deadline(ms(5));
    assert_eq!((host.0.next_deadline(), host.events()), (None, vec![]));
    host.send(ms(10), READ);
    host.0.on_deadline(ms(1_009));
    assert_eq!(host.events(), []);
    host.wait_until(ms(1_010));
}

#[test]
fn a_time_that_goes_back_counts_as_the_last_one() {
    let mut host = Host::<2>::new(config());
    let request = host.submit(ms(100), READ);
    let transaction_id = host.take_send(request);
    host.0.on_sent(ms(50));
    assert_eq!(host.0.next_deadline(), Some(ms(1_100)));
    host.0.on_deadline(ms(20));
    host.receive(ms(30), transaction_id, 1, &value(1));
    let Action::AttemptEnded { end, .. } = host.0.poll_action() else {
        panic!();
    };
    assert_eq!((end.sent, end.ended), (Some(ms(100)), ms(100)));
    host.events();

    // A deadline call has a time too, also if nothing is due.
    host.0.on_deadline(ms(500));
    host.send(ms(400), READ);
    assert_eq!(host.0.next_deadline(), Some(ms(1_500)));
}

#[test]
fn times_stop_at_the_last_moment() {
    let last = Instant::from_nanos(u64::MAX);
    let mut host = Host::<2>::new(with(
        Config::new(Duration::from_nanos(u64::MAX)),
        |config| {
            config.limit = 1;
            config.pause = Duration::from_nanos(u64::MAX);
        },
    ));
    let start = Instant::from_nanos(u64::MAX - 5);
    let (request, transaction_id) = host.send(start, READ);
    assert_eq!(host.0.next_deadline(), Some(last));
    host.receive(start, transaction_id, 1, &value(1));
    host.assert_done(&[(request, Ok(()))]);
    let second = host.submit(start, READ);
    assert_eq!(
        (host.events(), host.0.next_deadline()),
        (vec![], Some(last))
    );
    host.0.on_deadline(last);
    host.take_send(second);
    host.0.on_sent(last);
    host.0.on_deadline(last);
    host.assert_done(&[(second, failed(Reason::NoAnswer, 1))]);
}

// What may be sent again.

/// How often sending began, if every attempt ends in the same way.
fn attempts(request: &Request<'_>, mut fail: impl FnMut(&mut Host<2>, u16)) -> u32 {
    let mut host = Host::<2>::new(with(config(), |config| {
        config.retries = retries(2, 0);
    }));
    let id = host.0.submit(ms(0), request).unwrap();
    let mut transaction_id = host.take_send(id);
    loop {
        fail(&mut host, transaction_id);
        for event in host.events() {
            match event {
                Event::Send(sent, adu) => {
                    assert_eq!(sent, id);
                    let next = u16::from_be_bytes([adu[0], adu[1]]);
                    assert_eq!(next, transaction_id + 1);
                    transaction_id = next;
                }
                Event::Done(done, result) => {
                    assert_eq!(done, id);
                    assert_eq!(host.0.next_deadline(), None);
                    return result.unwrap_err().1;
                }
                _ => {}
            }
        }
    }
}

#[test]
fn only_what_the_table_allows_is_sent_again() {
    let custom: (&[u8], &[u8], bool) = (&[0x64], &[0x64], false);
    let other_type: (&[u8], &[u8], bool) = (&[0x2B, 0x0D], &[0x2B, 0x0D], false);
    for (pdu, answer, is_read) in FUNCTIONS.iter().chain([&custom, &other_type]) {
        for choice in [Repeat::ByFunction, Repeat::Never, Repeat::AsRead] {
            let request = repeat(choice, 1, pdu);
            let is_custom = matches!(pdu, [0x64] | [0x2B, 0x0D]);
            if choice == Repeat::AsRead && !is_read && !is_custom {
                let error = SubmitError::NotARead {
                    function_code: pdu[0],
                };
                let result = TcpClient::<1>::new(config()).submit(ms(0), &request);
                assert_eq!(result, Err(error));
                continue;
            }
            let after_busy = if choice == Repeat::Never { 1 } else { 3 };
            let after_loss = match choice {
                Repeat::ByFunction if *is_read => 3,
                Repeat::AsRead => 3,
                _ => 1,
            };

            for code in 1..=0x0B {
                let count = attempts(&request, |host, id| {
                    host.0.on_sent(ms(0));
                    host.receive(ms(0), id, 1, &[pdu[0] | 0x80, code]);
                });
                assert_eq!(
                    count,
                    if code == 6 { after_busy } else { 1 },
                    "{pdu:X?} {code}"
                );
            }
            let count = attempts(&request, |host, _| {
                host.0.on_sent(ms(0));
                host.0.on_deadline(host.0.next_deadline().unwrap());
            });
            assert_eq!(count, after_loss, "{pdu:X?} {choice:?}");
            assert_eq!(request.is_read(), after_loss > 1, "{pdu:X?} {choice:?}");

            let others: [fn(&mut Host<2>, u16, &[u8]); 7] = [
                |host, id, answer| {
                    host.0.on_sent(ms(0));
                    assert_eq!(host.receive(ms(0), id, 2, answer), None);
                },
                |host, id, _| {
                    host.0.on_sent(ms(0));
                    assert_eq!(host.receive(ms(0), id, 1, &[0x63]), None);
                },
                |host, _, _| {
                    host.0.on_sent(ms(0));
                    host.0.on_closed(ms(0));
                },
                |host, _, _| host.0.on_send_failed(ms(0)),
                |host, _, _| host.0.on_deadline(ms(300)),
                |host, _, _| host.0.on_closed(ms(0)),
                |host, _, _| assert_eq!(host.0.on_bytes(ms(0), &[1; 20]).used, 20),
            ];
            for (index, fail) in others.iter().enumerate() {
                let count = attempts(&request, |host, id| fail(host, id, answer));
                assert_eq!(count, 1, "{pdu:X?} {index}");
            }
        }
    }
}

#[test]
fn nothing_is_sent_again_unless_the_caller_asks_for_it() {
    let mut host = Host::<1>::new(config());
    let (request, transaction_id) = host.send(ms(0), READ);
    host.receive(ms(0), transaction_id, 1, BUSY);
    host.assert_done(&[(request, failed(exception(6), 1))]);
}

#[test]
fn a_repeat_waits_for_the_delay_and_has_all_limits_again() {
    let mut host = Host::<1>::new(with(config(), |config| {
        config.retries = retries(2, 70);
    }));
    let (request, _) = host.send(ms(0), READ);
    host.wait_until(ms(1_000));
    assert_eq!(
        host.events(),
        [Event::AttemptEnded(request, 1, Err(Reason::NoAnswer))]
    );
    // Its place stays taken during the delay.
    let full = host.0.submit(ms(1_010), &Request::new(1, READ));
    assert_eq!(full, Err(SubmitError::Full));
    host.wait_until(ms(1_070));
    assert_eq!(host.take_send(request), 2);
    host.0.on_sent(ms(1_360));
    host.wait_until(ms(2_360));
    host.wait_until(ms(2_430));
    host.events();
    host.wait_until(ms(2_730));
    // The last attempt ended in another way than those before.
    let events = host.events();
    assert_eq!(
        events[1..],
        [
            Event::AttemptEnded(request, 3, Err(Reason::SendTimeout)),
            Event::Done(request, failed(Reason::SendTimeout, 3)),
        ]
    );
}

#[test]
fn a_repeat_that_is_not_sent_ends_with_the_error_before_it() {
    let mut host = Host::<2>::new(with(config(), |config| {
        config.retries = retries(1, 0);
        config.send_timeout = time(9_000);
    }));
    let (request, transaction_id) = host.send(ms(0), READ);
    let slow = host.submit(ms(0), READ);
    host.take_send(slow);
    host.receive(ms(100), transaction_id, 1, BUSY);
    host.wait_until(ms(600));
    host.assert_done(&[(request, failed(exception(6), 1))]);

    // The same if the connection closes first.
    let (mut host, last) = (
        Host::<1>::new(with(config(), |config| {
            config.retries = retries(1, 50);
        })),
        1_000,
    );
    let (request, _) = host.send(ms(0), READ);
    host.wait_until(ms(last));
    host.0.on_closed(ms(last));
    host.assert_done(&[(request, failed(Reason::NoAnswer, 1))]);
}

#[test]
fn requests_go_out_in_the_order_in_which_they_can() {
    let mut host = Host::<4>::new(with(config(), |config| {
        config.retries = retries(1, 50);
    }));
    let first = host.submit(ms(0), READ);
    let id = host.take_send(first);
    let (second, third) = (host.submit(ms(1), READ), host.submit(ms(1), READ));
    host.receive(ms(2), id, 1, BUSY);
    host.events();
    let fourth = host.submit(ms(52), READ);
    host.0.on_sent(ms(60));
    for request in [second, third, first, fourth] {
        host.take_send(request);
        host.0.on_sent(ms(60));
    }
}

#[test]
fn two_requests_whose_turn_comes_together_leave_no_deadline_in_the_past() {
    let mut host = Host::<2>::new(with(config(), |config| {
        config.retries = retries(1, 50);
    }));
    let requests = [host.send(ms(0), READ), host.send(ms(0), READ)];
    for (_, transaction_id) in requests {
        host.receive(ms(10), transaction_id, 1, BUSY);
    }
    host.events();
    // The second one waits for the end of sending the first, for 500 ms at most.
    host.wait_until(ms(60));
    assert_eq!(host.0.next_deadline(), Some(ms(560)));
}

// Answers.

#[test]
fn an_error_has_the_expected_and_the_received_value() {
    let count = AnswerError::Count {
        expected: 2,
        actual: 4,
    };
    let function = AnswerError::Function {
        expected: 3,
        actual: 4,
    };
    let cases: [(u8, &[u8], Reason); 6] = [
        (
            9,
            &value(0),
            Reason::WrongUnit {
                expected: 1,
                actual: 9,
            },
        ),
        (
            0,
            &value(0),
            Reason::WrongUnit {
                expected: 1,
                actual: 0,
            },
        ),
        (1, &[0x03, 4, 0, 0, 0, 0], Reason::WrongAnswer(count)),
        (1, &[0x04, 2, 0, 0], Reason::WrongAnswer(function)),
        (1, &[0x83, 2], exception(2)),
        (1, &[0x83, 0x55], exception(0x55)),
    ];
    for (unit_id, pdu, reason) in cases {
        let mut host = Host::<1>::new(config());
        let (request, transaction_id) = host.send(ms(0), READ);
        assert_eq!(host.receive(ms(0), transaction_id, unit_id, pdu), None);
        host.assert_done(&[(request, failed(reason, 1))]);
        assert!(host.0.is_open());
    }
}

#[test]
fn an_exception_has_a_code_and_nothing_else() {
    let functions = FUNCTIONS.iter().map(|(pdu, ..)| *pdu);
    for pdu in functions.chain(CUSTOM.iter().map(|(pdu, ..)| *pdu)) {
        for (answer, reason) in exceptions_of_a_wrong_size(pdu) {
            let mut host = Host::<1>::new(with(config(), |config| {
                config.retries = retries(5, 0);
            }));
            let (request, transaction_id) = host.send(ms(0), pdu);
            let answered = host.receive(ms(1), transaction_id, 1, &answer);
            assert_eq!(answered, None, "{answer:02X?}");
            host.assert_done(&[(request, failed(reason, 1))]);
        }
    }
}

#[test]
fn a_length_that_the_caller_states_counts_on_tcp_too() {
    for (pdu, rule, answer) in CUSTOM {
        let short = &answer[..answer.len() - 1];
        for (answer_length, answer, is_right) in [
            (None, short, true),
            (Some(*rule), short, false),
            (Some(*rule), *answer, true),
        ] {
            let mut host = Host::<1>::new(config());
            let mut request = Request::new(1, pdu);
            request.answer_length = answer_length;
            let id = host.0.submit(ms(0), &request).unwrap();
            let transaction_id = host.take_send(id);
            let answered = host.receive(ms(1), transaction_id, 1, answer);
            assert_eq!(answered, is_right.then_some(id), "{answer:02X?}");
        }
    }
}

#[test]
fn unused_bits_fail_the_request_but_not_the_connection() {
    // The number of bits, the last byte of the answer, and the bits that must be 0.
    let cases = [
        (1, 0x02, Some(0xFE)),
        (3, 0x07, None),
        (3, 0x08, Some(0xF8)),
        (7, 0x80, Some(0x80)),
        (8, 0xFF, None),
        (9, 0x03, Some(0xFE)),
        (16, 0xFF, None),
    ];
    for function in [0x01, 0x02] {
        for (bits, last, mask) in cases {
            let mut host = Host::<1>::new(with(config(), |config| {
                config.strict = true;
            }));
            let (request, id) = host.send(ms(0), &[function, 0, 0, 0, bits]);
            let bytes = bits.div_ceil(8);
            let mut answer = vec![function, bytes];
            answer.extend((1..bytes).map(|_| 0xFF));
            answer.push(last);
            let result = host.receive(ms(0), id, 1, &answer);
            assert_eq!(result.is_some(), mask.is_none(), "{bits}");
            let end = mask.map_or(Ok(()), |mask| {
                failed(Reason::UnusedBits { mask, actual: last }, 1)
            });
            host.assert_done(&[(request, end)]);
            assert!(host.0.is_open());
        }
    }
}

// Faults.

#[test]
fn an_unknown_number_is_dropped_and_counted_and_changes_nothing() {
    for strict in [false, true] {
        let mut host = Host::<2>::new(with(config(), |config| {
            config.strict = strict;
        }));
        let (request, transaction_id) = host.send(ms(0), READ);
        assert_eq!(host.receive(ms(1), 77, 1, &value(1)), None);
        assert_eq!(host.receive(ms(1), 0, 1, &[0x99]), None);
        assert_eq!(
            host.receive(ms(1), transaction_id, 1, &value(1)),
            Some(request)
        );
        // The same answer again.
        assert_eq!(host.receive(ms(1), transaction_id, 1, &value(1)), None);
        host.assert_done(&[(request, Ok(()))]);
        assert_eq!(host.0.take_counters().unknown_answers, 3);
        assert_eq!(host.0.take_counters().unknown_answers, 0);
        assert!(host.0.is_open());
    }
}

#[test]
fn the_host_learns_the_number_and_the_unit_of_an_unknown_answer() {
    let mut host = Host::<2>::new(config());
    let (_, transaction_id) = host.send(ms(0), READ);
    let broadcast = host.0.submit(ms(0), &Request::new(0, WRITE)).unwrap();
    let broadcast = host.take_send(broadcast);
    host.0.on_sent(ms(0));
    host.events();

    for (number, unit_id) in [(broadcast, 0), (77, 3)] {
        let input = adu(number, unit_id, WRITE);
        let unknown = host.0.on_bytes(ms(1), &input).unknown.unwrap();
        assert_eq!((unknown.transaction_id, unknown.unit_id), (number, unit_id));
    }
    // The answer to a request, right or wrong, is not unknown.
    let answer = adu(transaction_id, 1, &value(1));
    assert_eq!(host.0.on_bytes(ms(1), &answer).unknown, None);
    host.events();
    let (_, transaction_id) = host.send(ms(2), READ);
    let wrong = adu(transaction_id, 9, &value(1));
    assert_eq!(host.0.on_bytes(ms(2), &wrong).unknown, None);
    assert_eq!(host.0.on_bytes(ms(2), &answer[..9]).unknown, None);
}

#[test]
fn a_client_has_a_place_when_it_would_take_a_request() {
    let mut host = Host::<2>::new(with(config(), |config| {
        config.limit = 1;
    }));
    assert!(host.0.has_place());
    let given_up = host.submit(ms(0), READ);
    assert!(!host.0.has_place());
    let transaction_id = host.take_send(given_up);
    host.0.cancel(ms(1), given_up);
    host.events();
    // Its frame is still being sent.
    assert!(!host.0.has_place());
    host.0.on_sent(ms(2));
    assert!(host.0.has_place());
    host.receive(ms(3), transaction_id, 1, &value(1));

    let (_, transaction_id) = host.send(ms(4), READ);
    host.receive(ms(5), transaction_id, 1, &value(1));
    // The host does not have the result yet.
    assert!(!host.0.has_place());
    host.events();
    assert!(host.0.has_place());
    host.0.on_closed(ms(6));
    assert!(!host.0.has_place());
}

/// Whether the error says that the request may be sent again.
fn repeatable(host: &mut Host<1>) -> bool {
    loop {
        match host.0.poll_action() {
            Action::Done { result, .. } => return result.unwrap_err().repeatable,
            Action::Idle => panic!("the request is not done"),
            _ => {}
        }
    }
}

#[test]
fn an_error_says_whether_the_request_may_be_sent_again() {
    // Without a retry left, as here, it is not sent again.
    for (pdu, answer, expected) in [
        (READ, None, true),
        (WRITE, None, false),
        (READ, Some(BUSY), true),
        (WRITE, Some(&[0x86, 6][..]), true),
        (READ, Some(&[0x83, 2]), false),
        (READ, Some(&[0x04, 2, 0, 1]), false),
    ] {
        let mut host = Host::<1>::new(config());
        let (_, transaction_id) = host.send(ms(0), pdu);
        match answer {
            Some(answer) => _ = host.receive(ms(1), transaction_id, 1, answer),
            None => host.wait_until(ms(1_000)),
        }
        assert_eq!(repeatable(&mut host), expected, "{pdu:X?} {answer:X?}");
    }

    let with_retry = || {
        let mut host = Host::<1>::new(with(config(), |config| {
            config.retries = retries(1, 50);
        }));
        let (request, transaction_id) = host.send(ms(0), READ);
        host.receive(ms(1), transaction_id, 1, BUSY);
        host.events();
        (host, request)
    };
    // The connection ends during the delay. The error is that of the attempt.
    let (mut host, _) = with_retry();
    host.0.on_closed(ms(2));
    assert!(repeatable(&mut host));
    // The caller gives up then, or the repeat fails for another reason.
    let (mut host, request) = with_retry();
    host.0.cancel(ms(2), request);
    assert!(!repeatable(&mut host));
    let (mut host, request) = with_retry();
    host.wait_until(ms(51));
    host.take_send(request);
    host.0.on_closed(ms(52));
    assert!(!repeatable(&mut host));

    // The next request in the place starts anew.
    let mut host = Host::<1>::new(config());
    host.send(ms(0), READ);
    host.wait_until(ms(1_000));
    assert!(repeatable(&mut host));
    host.submit(ms(1_000), READ);
    host.0.on_closed(ms(1_001));
    assert!(!repeatable(&mut host));
}

/// What one fault does while one request waits for its answer, one is being sent, and one
/// waits for its turn.
#[test]
fn each_fault_has_its_result_and_closes_or_not() {
    type Fault = fn(&mut Host<4>);
    let faults: [(Fault, bool, bool, Reason, Option<CloseReason>); 7] = [
        (
            |host| assert_eq!(host.receive(ms(10), 1, 1, READ_TWO), None),
            false,
            true,
            Reason::WrongAnswer(AnswerError::Count {
                expected: 2,
                actual: 0,
            }),
            Some(CloseReason::WrongAnswer),
        ),
        (
            |host| assert_eq!(host.receive(ms(10), 1, 2, &value(0)), None),
            false,
            true,
            Reason::WrongUnit {
                expected: 1,
                actual: 2,
            },
            Some(CloseReason::WrongAnswer),
        ),
        (
            |host| host.0.on_deadline(ms(100)),
            false,
            true,
            Reason::NoAnswer,
            Some(CloseReason::NoAnswer),
        ),
        (
            |host| host.0.on_send_failed(ms(10)),
            true,
            true,
            Reason::Closed(CloseReason::SendingStopped),
            Some(CloseReason::SendingStopped),
        ),
        (
            |host| host.0.on_deadline(ms(300)),
            true,
            true,
            Reason::NoAnswer,
            Some(CloseReason::SendingStopped),
        ),
        (
            |host| assert_eq!(host.0.on_bytes(ms(10), &[0, 1, 0, 9, 0, 3, 1, 1]).used, 8),
            true,
            true,
            Reason::Closed(CloseReason::Header(HeaderError::InvalidProtocolId(9))),
            Some(CloseReason::Header(HeaderError::InvalidProtocolId(9))),
        ),
        (
            |host| host.0.on_closed(ms(10)),
            true,
            true,
            Reason::Closed(CloseReason::Ended),
            None,
        ),
    ];
    for (index, (fault, lax_closes, strict_closes, reason, close)) in faults.into_iter().enumerate()
    {
        for (strict, closes) in [(false, lax_closes), (true, strict_closes)] {
            // The send limit counts from 0, and the answer limit of the first one too.
            let mut host = Host::<4>::new(with(config(), |config| {
                config.strict = strict;
            }));
            let mut request = Request::new(1, READ);
            let is_send_timeout = index == 4;
            request.answer_timeout = Some(time(if is_send_timeout { 5_000 } else { 100 }));
            let answered = host.0.submit(ms(0), &request).unwrap();
            host.take_send(answered);
            host.0.on_sent(ms(0));
            let sending = host.submit(ms(0), WRITE);
            host.take_send(sending);
            let waiting = host.submit(ms(0), READ);
            fault(&mut host);

            assert_eq!(host.0.is_open(), !closes, "{index} {strict}");
            let mut events = host.events();
            events.retain(|event| !matches!(event, Event::AttemptEnded(..)));
            if !closes {
                assert_eq!(events, [Event::Done(answered, failed(reason, 1))]);
                continue;
            }
            let close_reason = close.unwrap_or(CloseReason::Ended);
            if close.is_some() {
                assert_eq!(
                    events.remove(0),
                    Event::Close(close_reason),
                    "{index} {strict}"
                );
            }
            let closed = Reason::Closed(close_reason);
            let first = if is_send_timeout { closed } else { reason };
            let second = match index {
                3 => Reason::SendFailed,
                4 => Reason::SendTimeout,
                _ => closed,
            };
            assert_eq!(
                events,
                [
                    Event::Done(answered, failed(first, 1)),
                    Event::Done(sending, failed(second, 1)),
                    // It was not started.
                    Event::Done(waiting, failed(closed, 0)),
                ],
                "{index} {strict}"
            );
            assert_eq!(host.0.next_deadline(), None);
        }
    }
}

#[test]
fn a_closed_client_does_nothing_more() {
    let mut host = Host::<2>::new(config());
    let request = host.submit(ms(0), READ);
    host.take_send(request);
    host.0.on_send_failed(ms(1));
    assert_eq!(host.events().len(), 3);
    host.0.on_send_failed(ms(1));
    host.0.on_sent(ms(1));
    host.0.on_closed(ms(1));
    host.0.on_closed(ms(1));
    host.0.on_deadline(ms(9_000));
    host.0.cancel(ms(9_000), request);
    assert_eq!(host.receive(ms(1), 1, 1, &value(0)), None);
    assert_eq!(host.0.on_bytes(ms(1), &[0; 3]).used, 3);
    let result = host.0.submit(ms(1), &Request::new(1, READ));
    assert_eq!(result, Err(SubmitError::Closed));
    assert_eq!((host.events(), host.0.next_deadline()), (vec![], None));
    assert!(!host.0.is_open());
}

// The caller gives up.

#[test]
fn a_request_that_was_not_sent_is_just_removed() {
    let mut host = Host::<2>::new(config());
    let first = host.submit(ms(0), READ);
    host.0.cancel(ms(0), first);
    assert_eq!(
        host.events(),
        [Event::Done(first, failed(Reason::Cancelled, 0))]
    );

    // The same in the delay before a repeat.
    let mut host = Host::<2>::new(with(config(), |config| {
        config.retries = retries(1, 50);
    }));
    let (request, transaction_id) = host.send(ms(0), READ);
    host.receive(ms(0), transaction_id, 1, BUSY);
    host.0.cancel(ms(10), request);
    host.assert_done(&[(request, failed(Reason::Cancelled, 1))]);
    assert_eq!(host.0.next_deadline(), None);
}

#[test]
fn a_frame_whose_caller_gives_up_is_sent_to_its_end() {
    let mut host = Host::<2>::new(with(config(), |config| {
        config.retries = retries(1, 0);
    }));
    let request = host.submit(ms(0), READ);
    let transaction_id = host.take_send(request);
    let next = host.submit(ms(0), READ);
    host.0.cancel(ms(1), request);
    // The caller has its result at once, but the place stays taken.
    assert_eq!(
        host.events(),
        [
            Event::AttemptEnded(request, 1, Err(Reason::Cancelled)),
            Event::Done(request, failed(Reason::Cancelled, 1)),
        ]
    );
    host.0.cancel(ms(1), request);
    assert_eq!(host.events(), []);
    let full = host.0.submit(ms(1), &Request::new(1, READ));
    assert_eq!(full, Err(SubmitError::Full));
    assert_eq!(host.0.next_deadline(), Some(ms(300)));
    host.0.on_sent(ms(2));
    host.take_send(next);
    host.submit(ms(2), READ);
    // Its answer is dropped.
    assert_eq!(host.receive(ms(3), transaction_id, 1, BUSY), None);
    assert_eq!(host.0.take_counters().unknown_answers, 1);
    assert_eq!(host.events(), []);
}

#[test]
fn a_request_that_was_sent_leaves_its_place_when_the_caller_gives_up() {
    let mut host = Host::<1>::new(config());
    let (request, transaction_id) = host.send(ms(0), READ);
    host.0.cancel(ms(1), request);
    host.0.cancel(ms(1), request);
    host.assert_done(&[(request, failed(Reason::Cancelled, 1))]);
    assert_eq!(host.0.next_deadline(), None);
    let (next, _) = host.send(ms(1), READ);
    assert_eq!(host.receive(ms(2), transaction_id, 1, &value(1)), None);
    // A request that is done, and another one in its place.
    host.0.cancel(ms(3), request);
    host.assert_done(&[]);
    assert_eq!(host.receive(ms(4), 2, 1, &value(1)), Some(next));
    // The caller was too late.
    host.0.cancel(ms(5), next);
    host.assert_done(&[(next, Ok(()))]);
}

#[test]
fn a_send_that_fails_after_the_caller_gave_up_closes_all_the_same() {
    for by_deadline in [false, true] {
        let mut host = Host::<1>::new(config());
        let request = host.submit(ms(0), READ);
        host.take_send(request);
        host.0.cancel(ms(1), request);
        if by_deadline {
            host.wait_until(ms(300));
        } else {
            host.0.on_send_failed(ms(2));
        }
        let mut events = host.events();
        assert_eq!(events.remove(0), Event::Close(CloseReason::SendingStopped));
        assert_eq!(
            events[1..],
            [Event::Done(request, failed(Reason::Cancelled, 1))]
        );
    }
}

// An answer before the end of sending.

#[test]
fn an_answer_can_come_before_the_end_of_sending_is_reported() {
    let mut host = Host::<2>::new(config());
    let request = host.submit(ms(0), READ);
    let transaction_id = host.take_send(request);
    assert_eq!(
        host.receive(ms(1), transaction_id, 1, &value(1)),
        Some(request)
    );
    host.assert_done(&[(request, Ok(()))]);

    // Others use both places before the report, and it is not about them.
    let (second, third) = (host.submit(ms(2), READ), host.submit(ms(2), READ));
    assert_eq!(second.place(), request.place());
    assert_eq!(host.events(), []);
    assert_eq!(host.0.next_deadline(), Some(ms(300)));
    host.0.on_sent(ms(3));
    host.take_send(second);
    host.0.on_sent(ms(4));
    host.take_send(third);
}

#[test]
fn a_send_that_fails_after_its_answer_does_not_change_the_result() {
    let mut host = Host::<2>::new(config());
    let request = host.submit(ms(0), READ);
    let transaction_id = host.take_send(request);
    host.receive(ms(1), transaction_id, 1, &value(1));
    host.0.on_send_failed(ms(2));
    host.assert_done_after_close(request);
}

impl Host<2> {
    #[track_caller]
    fn assert_done_after_close(&mut self, request: RequestId) {
        let mut events = self.events();
        events.retain(|event| !matches!(event, Event::AttemptEnded(..)));
        let close = Event::Close(CloseReason::SendingStopped);
        assert_eq!(events, [close, Event::Done(request, Ok(()))]);
    }
}

#[test]
fn a_repeat_after_an_early_answer_waits_for_the_end_of_sending() {
    let mut host = Host::<1>::new(with(config(), |config| {
        config.retries = retries(1, 0);
    }));
    let request = host.submit(ms(0), READ);
    let first = host.take_send(request);
    host.receive(ms(1), first, 1, BUSY);
    assert_eq!(host.events().len(), 1);
    host.0.on_sent(ms(5));
    let second = host.take_send(request);
    assert_eq!(second, first + 1);
    assert_eq!(host.receive(ms(6), first, 1, &value(1)), None);
    assert_eq!(host.receive(ms(6), second, 1, &value(2)), Some(request));
}

// Limits and pauses.

#[test]
fn the_limit_can_be_below_the_number_of_places() {
    for (limit, places) in [(0, 1), (1, 1), (2, 2), (3, 3), (4, 3), (usize::MAX, 3)] {
        let mut host = Host::<3>::new(with(config(), |config| {
            config.limit = limit;
        }));
        for _ in 0..places {
            host.send(ms(0), READ);
        }
        let full = host.0.submit(ms(0), &Request::new(1, READ));
        assert_eq!(full, Err(SubmitError::Full), "{limit}");
        assert_eq!(host.receive(ms(0), 1, 1, &value(1)).unwrap().place(), 0);
        // The place is free once the host has the result.
        let full = host.0.submit(ms(0), &Request::new(1, READ));
        assert_eq!(full, Err(SubmitError::Full), "{limit}");
        host.events();
        host.submit(ms(0), READ);
    }
}

#[test]
fn the_pause_is_kept_after_each_request_if_there_is_one_at_a_time() {
    let paused = with(config(), |config| {
        config.limit = 1;
        config.pause = time(80);
    });
    let ends: [fn(&mut Host<2>, RequestId); 5] = [
        |host, _| assert!(host.receive(ms(20), 1, 1, &value(1)).is_some()),
        |host, _| assert!(host.receive(ms(20), 1, 1, &[0x83, 2]).is_none()),
        |host, _| assert!(host.receive(ms(20), 1, 7, &value(1)).is_none()),
        |host, id| host.0.cancel(ms(20), id),
        |host, _| host.0.on_deadline(ms(20)),
    ];
    for (index, end) in ends.iter().enumerate() {
        let mut host = Host::<2>::new(with(paused, |config| {
            config.answer_timeout = time(20);
        }));
        let (request, _) = host.send(ms(0), READ);
        end(&mut host, request);
        host.events();
        let next = host.submit(ms(21), READ);
        assert_eq!(host.events(), [], "{index}");
        host.wait_until(ms(100));
        host.take_send(next);
    }

    // After a broadcast, and after an answer that came before the end of sending, it
    // counts from the end of sending.
    for (unit_id, is_early) in [(0, false), (1, true)] {
        let mut host = Host::<2>::new(paused);
        host.0.submit(ms(0), &Request::new(unit_id, WRITE)).unwrap();
        host.events();
        if is_early {
            host.receive(ms(5), 1, 1, WRITE);
        }
        host.0.on_sent(ms(20));
        host.events();
        let next = host.submit(ms(21), READ);
        host.wait_until(ms(100));
        host.take_send(next);
    }

    // With more than one at a time there is no pause.
    let mut host = Host::<2>::new(with(paused, |config| {
        config.limit = 2;
    }));
    host.send(ms(0), READ);
    host.receive(ms(0), 1, 1, &value(1));
    host.events();
    host.send(ms(0), READ);
    host.send(ms(0), READ);
}

#[test]
fn a_request_can_wait_for_a_pause_that_is_longer_than_its_limit() {
    let mut host = Host::<1>::new(with(config(), |config| {
        config.pause = time(2_000);
    }));
    let (_, transaction_id) = host.send(ms(0), READ);
    host.receive(ms(0), transaction_id, 1, &value(1));
    host.events();
    let next = host.submit(ms(0), READ);
    host.wait_until(ms(2_000));
    host.take_send(next);
}

// Transaction numbers.

#[test]
fn numbers_in_use_are_skipped_over_a_full_cycle() {
    let mut host = Host::<5>::new(Config::new(Duration::from_nanos(u64::MAX)));
    // Four requests that nobody answers, with numbers that follow each other.
    let stuck: Vec<_> = (0..4).map(|_| host.send(ms(0), READ)).collect();
    let mut seen: HashSet<_> = stuck.iter().map(|(_, id)| *id).collect();
    assert_eq!(seen, HashSet::from([1, 2, 3, 4]));
    let mut last = 4;
    for _ in 5..=u16::MAX {
        let (request, transaction_id) = host.send(ms(0), READ);
        assert_eq!(transaction_id, last + 1);
        assert!(seen.insert(transaction_id));
        last = transaction_id;
        host.receive(ms(0), transaction_id, 1, &value(1));
        host.assert_done(&[(request, Ok(()))]);
    }
    assert_eq!((last, seen.len()), (u16::MAX, usize::from(u16::MAX)));
    // 0 is not used, and 1 to 4 are taken.
    let (request, transaction_id) = host.send(ms(0), READ);
    assert_eq!(transaction_id, 5);
    assert_eq!(host.receive(ms(0), 5, 1, &value(5)), Some(request));
    for (request, transaction_id) in stuck {
        let answered = host.receive(ms(0), transaction_id, 1, &value(1));
        assert_eq!(answered, Some(request));
    }
}

#[test]
fn only_requests_that_get_no_answer_have_number_0() {
    const LISTEN_ONLY: &[u8] = &[0x08, 0, 4, 0, 0];
    let mut host = Host::<3>::new(config());
    let (first, _) = host.send(ms(0), READ);
    for (unit_id, pdu) in [(0, WRITE), (0, WRITE), (1, LISTEN_ONLY)] {
        let request = host.0.submit(ms(0), &Request::new(unit_id, pdu)).unwrap();
        assert_eq!(host.take_send(request), 0);
        host.0.on_sent(ms(0));
        host.assert_done(&[(request, Ok(()))]);
        // Whoever waits, this is not for them.
        assert_eq!(host.receive(ms(0), 0, unit_id, pdu), None);
    }
    assert_eq!(host.receive(ms(1), 1, 1, &value(1)), Some(first));
    host.assert_done(&[(first, Ok(()))]);
    // The numbers of the others go on where they were.
    let (_, number) = host.send(ms(1), READ);
    assert_eq!(number, 2);
}

// Requests.

#[test]
fn unit_0_is_a_broadcast_or_the_device_itself() {
    for (pdu, answer, _) in FUNCTIONS {
        let request = Request::new(0, pdu);
        let can = matches!(pdu[0], 0x05 | 0x06 | 0x08 | 0x0F | 0x10 | 0x15 | 0x16);
        let mut host = Host::<1>::new(config());
        match host.0.submit(ms(0), &request) {
            Ok(id) => {
                assert!(can, "{pdu:X?}");
                let transaction_id = host.take_send(id);
                // It is done once it is sent, and nothing is its answer.
                assert_eq!(host.receive(ms(1), transaction_id, 0, answer), None);
                host.0.on_sent(ms(2));
                host.assert_done(&[(id, Ok(()))]);
                assert_eq!(host.0.next_deadline(), None);
            }
            Err(error) => {
                assert!(!can, "{pdu:X?}");
                let function_code = pdu[0];
                assert_eq!(error, SubmitError::NoBroadcast { function_code });
            }
        }

        let mut host = Host::<1>::new(with(config(), |config| {
            config.unit_zero = UnitZero::Device;
        }));
        let id = host.0.submit(ms(0), &request).unwrap();
        let transaction_id = host.take_send(id);
        host.0.on_sent(ms(1));
        assert_eq!(
            host.receive(ms(2), transaction_id, 0, answer),
            Some(id),
            "{pdu:X?}"
        );
    }
}

#[test]
fn listen_only_mode_gets_no_answer() {
    let mut host = Host::<1>::new(config());
    let (request, _) = host.send(ms(0), &[0x08, 0, 4, 0, 0]);
    host.assert_done(&[(request, Ok(()))]);
}

#[test]
fn a_request_that_cannot_be_sent_is_refused() {
    let mut host = Host::<1>::new(config());
    let mut submit = |unit_id, pdu: &[u8]| host.0.submit(ms(0), &Request::new(unit_id, pdu));
    assert_eq!(submit(1, &[]), Err(SubmitError::EmptyPdu));
    assert_eq!(
        submit(1, &[3; 254]),
        Err(SubmitError::PduTooLong { length: 254 })
    );
    assert_eq!(submit(1, &[0x83, 1]), Err(SubmitError::FunctionCode(0x83)));
    assert_eq!(submit(1, &[0, 1]), Err(SubmitError::FunctionCode(0)));
    let error = SubmitError::NoBroadcast {
        function_code: 0x64,
    };
    assert_eq!(submit(0, &[0x64]), Err(error));
    // Any other unit is allowed on TCP.
    assert!(submit(255, READ).is_ok());
}

// Calls at a wrong time.

#[test]
fn a_call_that_does_not_fit_changes_nothing() {
    let mut host = Host::<2>::new(with(config(), |config| {
        config.limit = 1;
        config.pause = time(50);
    }));
    host.0.on_sent(ms(1));
    host.0.on_send_failed(ms(1));
    let request = host.submit(ms(1), READ);
    host.0.on_sent(ms(1));
    let transaction_id = host.take_send(request);
    host.0.on_sent(ms(2));
    host.0.on_sent(ms(900));
    host.0.on_send_failed(ms(900));
    assert_eq!(host.0.next_deadline(), Some(ms(1_002)));
    assert_eq!(
        host.receive(ms(900), transaction_id, 1, &value(1)),
        Some(request)
    );
    host.assert_done(&[(request, Ok(()))]);
}

#[test]
fn a_place_has_about_300_bytes() {
    let one = size_of::<TcpClient<1>>();
    let sixteen = size_of::<TcpClient<16>>();
    let place = (sixteen - one) / 15;
    println!("a place {place}, 1 place {one}, 16 places {sixteen}");
    assert!((300..=360).contains(&place), "{place}");
    assert!(one <= place + 192, "{one}");
    assert!(sixteen <= 6_000, "{sixteen}");
}
