//! One request after another on an RTU line.
//!
//! These are the tests of the hosted RTU transports, made for the core. They have the same
//! names there. What only a host does is not here: how bytes leave a port, wakers, and what
//! a task reads in one turn.

use rusty_modbus_core::client::rtu::Line;
use rusty_modbus_core::client::{CloseReason, Reason, Request, SubmitError};
use rusty_modbus_core::rtu::{AnswerError, LengthError, LengthRule};

use crate::common::{BUSY, READ, WRITE, exception, failed, ms, time, value};
use crate::rtu::{Host, QUIET, SILENCE, TIMEOUT, adu, over_tcp, serial, with};

const ECHO: &[u8] = &[0x08, 0, 0, 1, 2, 3];
const LISTEN_ONLY: &[u8] = &[0x08, 0, 4, 0, 0];

/// Frames that cannot be the answer to [`READ`], and the error that each gives.
fn bad_frames() -> [(Vec<u8>, Reason); 8] {
    let mut wrong_crc = adu(1, &value(5));
    let actual = u16::from_le_bytes([wrong_crc[5], wrong_crc[6] ^ 1]);
    let expected = u16::from_le_bytes([wrong_crc[5], wrong_crc[6]]);
    wrong_crc[6] ^= 1;
    let unknown = |function_code| Reason::NoLength(LengthError::Unknown { function_code });
    let function = |actual| {
        Reason::WrongAnswer(AnswerError::Function {
            expected: 3,
            actual,
        })
    };
    [
        (wrong_crc, Reason::WrongCrc { expected, actual }),
        (adu(1, &[0x41, 1, 2]), unknown(0x41)),
        (adu(1, &[0x08, 0, 0, 1, 2]), unknown(0x08)),
        (
            vec![1, 0x14, 252],
            Reason::NoLength(LengthError::TooLong { length: 254 }),
        ),
        // It cannot be passed over, because nothing says where it ends.
        (adu(2, &[0x41, 1, 2]), unknown(0x41)),
        // These are good frames from the right unit.
        (
            adu(1, &[0x03, 4, 0, 5, 0, 6]),
            Reason::WrongAnswer(AnswerError::Count {
                expected: 2,
                actual: 4,
            }),
        ),
        (adu(1, &[0x04, 2, 0, 5]), function(0x04)),
        (adu(1, &[0x84, 2]), function(0x84)),
    ]
}

/// Sends a request and answers it.
#[track_caller]
fn assert_works(host: &mut Host, now: u64) {
    let sent = host.time_to_send(ms(now));
    host.0.on_sent(sent);
    assert!(host.receive(sent, &adu(1, &value(5))).is_some());
    assert_eq!(host.events().len(), 2);
}

#[test]
fn an_answer_split_anywhere_is_one_answer() {
    for config in [serial(), over_tcp()] {
        let answer = adu(1, &value(5));
        for at in 1..answer.len() {
            let mut host = Host::new(config);
            let request = host.send(ms(0), READ);
            assert_eq!(host.0.on_bytes(ms(1), &answer[..at]).used, 0);
            assert_eq!(host.receive(ms(500), &answer), Some(request));
        }

        // One byte at a time.
        let answer = adu(1, ECHO);
        let mut host = Host::new(config);
        let request = host.send(ms(0), ECHO);
        for len in 0..answer.len() {
            assert_eq!(host.0.on_bytes(ms(len as u64), &answer[..len]).used, 0);
        }
        assert_eq!(host.receive(ms(20), &answer), Some(request));
    }
}

// Serial.

#[test]
fn a_bad_frame_on_serial_costs_as_much_time_as_a_lost_one() {
    for (bad, reason) in bad_frames() {
        // More bytes with the frame, or after it. They could pass for an answer.
        for together in [true, false] {
            let mut host = Host::new(serial());
            let request = host.send(ms(0), READ);
            let more = adu(1, &value(6));
            let mut input = bad.clone();
            if together {
                input.extend(&more);
            }
            assert_eq!(host.receive(ms(10), &input), None);
            host.assert_done(&[(request, failed(reason, 1))]);
            if !together {
                assert_eq!(host.receive(ms(10), &more), None);
            }
            assert_eq!(host.time_to_send(ms(20)), ms(TIMEOUT + QUIET));
        }
    }
}

#[test]
fn the_real_answer_after_a_bad_frame_starts_the_quiet_time_again() {
    // Late in the time for the answer, and in the quiet time after that.
    for (late, silent_since) in [(990, 1_000), (1_050, 1_050)] {
        let mut host = Host::new(serial());
        host.send(ms(0), READ);
        host.receive(ms(1), &bad_frames()[0].0);
        host.events();
        assert_eq!(host.receive(ms(late), &adu(1, &value(6))), None);
        assert_eq!(host.time_to_send(ms(late + 1)), ms(silent_since + QUIET));
    }
}

#[test]
fn a_request_without_its_answer_fails_when_its_time_ends() {
    let mut host = Host::new(serial());
    let request = host.send(ms(0), READ);
    host.wait_until(ms(TIMEOUT));
    host.assert_done(&[(request, failed(Reason::NoAnswer, 1))]);
}

#[test]
fn the_quiet_time_counts_from_a_late_answer() {
    // To the end of the time for it, or to the last byte of the answer.
    for (late, expected) in [(None, 200), (Some(1), 201), (Some(199), 399)] {
        let mut host = Host::new(serial());
        host.send(ms(0), READ);
        host.wait_until(ms(TIMEOUT));
        host.events();
        let next = host.submit(ms(TIMEOUT), READ);
        if let Some(late) = late {
            let received = host.receive(ms(TIMEOUT + late), &adu(1, &value(6)));
            assert_eq!(received, None);
        }
        assert_eq!(host.events(), []);
        host.wait_until(ms(TIMEOUT + expected));
        host.take_send(next);
    }
}

#[test]
fn the_quiet_time_counts_from_bytes_that_are_read_after_the_time_has_ended() {
    let [wrong_crc, .., wrong_function] = bad_frames();
    let late = TIMEOUT + 100;
    for arrived in [
        &adu(1, &value(6))[..3],
        &adu(2, &value(6)),
        &wrong_crc.0,
        &wrong_function.0,
    ] {
        let mut host = Host::new(serial());
        host.send(ms(0), READ);
        assert_eq!(host.0.on_bytes(ms(late), arrived).answer, None);
        host.0.on_deadline(ms(late));
        assert_eq!(host.events().len(), 2);
        assert_eq!(host.time_to_send(ms(late)), ms(late + QUIET));
    }
}

#[test]
fn a_request_waits_until_the_one_before_it_is_over() {
    // The caller gives up the first request early. Its answer comes in time, or not.
    for (answered, expected) in [(true, 700 + SILENCE), (false, TIMEOUT + QUIET)] {
        let mut host = Host::new(serial());
        let first = host.send(ms(0), READ);
        host.0.cancel(ms(300), first);
        host.events();
        let second = host.submit(ms(300), READ);
        assert_eq!(host.events(), []);
        if answered {
            assert_eq!(host.receive(ms(700), &adu(1, &value(6))), None);
        } else {
            host.wait_until(ms(TIMEOUT));
        }
        assert_eq!(host.events(), []);
        host.wait_until(ms(expected));
        host.take_send(second);
        host.0.on_sent(ms(expected));
        assert_eq!(
            host.receive(ms(expected + 9), &adu(1, &value(5))),
            Some(second)
        );
    }
}

#[test]
fn unasked_bytes_on_serial_start_the_quiet_time() {
    for before in ["nothing", "an answer", "a broadcast"] {
        let mut host = Host::new(serial());
        match before {
            "an answer" => {
                host.send(ms(0), READ);
                host.receive(ms(0), &adu(1, &value(5))).unwrap();
            }
            "a broadcast" => {
                host.send_with(ms(0), &Request::new(0, WRITE));
            }
            _ => {}
        }
        host.events();
        assert_eq!(host.receive(ms(40), &adu(1, &value(6))), None);
        assert_eq!(host.time_to_send(ms(90)), ms(40 + QUIET), "{before}");
        assert_eq!(host.0.take_counters().unasked, 1);
    }
}

#[test]
fn a_request_that_was_given_up_before_it_was_sent_changes_nothing() {
    let mut host = Host::new(serial());
    host.send(ms(0), READ);
    host.wait_until(ms(TIMEOUT));
    host.events();
    let given_up = host.submit(ms(TIMEOUT), READ);
    host.0.cancel(ms(TIMEOUT + 150), given_up);
    host.assert_done(&[(given_up, failed(Reason::Cancelled, 0))]);
    assert_eq!(host.time_to_send(ms(TIMEOUT + 150)), ms(TIMEOUT + QUIET));
}

#[test]
fn a_request_that_the_line_keeps_back_fails_unsent_and_does_not_start_the_count_again() {
    let mut host = Host::new(serial());
    let request = host.submit(ms(0), READ);
    for now in (0..=1_100).step_by(100) {
        host.receive(ms(now), &[0xFF]);
        assert_eq!(host.events(), []);
    }
    host.wait_until(ms(TIMEOUT + QUIET));
    host.assert_done(&[(request, failed(Reason::NotSent, 0))]);
    assert_eq!(host.time_to_send(ms(1_250)), ms(1_100 + QUIET));
}

#[test]
fn a_request_can_go_out_at_the_very_end_of_its_limit() {
    // The request before this one is given up as soon as it is sent.
    let mut host = Host::new(serial());
    let first = host.send(ms(0), READ);
    host.0.cancel(ms(0), first);
    host.events();
    assert_eq!(host.time_to_send(ms(0)), ms(TIMEOUT + QUIET));
}

#[test]
fn the_next_request_on_serial_waits_for_the_turnaround_time() {
    // The silence between two frames holds too. The last one is longer than the time for an
    // answer and the quiet time.
    for (turnaround, expected) in [(100, 100), (0, 35), (700, 700), (1_500, 1_500)] {
        let line = Line::Serial {
            silence: time(SILENCE),
            quiet: time(QUIET),
            turnaround: time(turnaround),
        };
        for (unit_id, pdu) in [(0, WRITE), (1, LISTEN_ONLY)] {
            let mut host = Host::new(with(serial(), |config| config.line = line));
            let request = host.send_with(ms(0), &Request::new(unit_id, pdu));
            host.assert_done(&[(request, Ok(()))]);
            assert_eq!(host.time_to_send(ms(0)), ms(expected));
            host.0.on_sent(ms(expected));
            host.receive(ms(expected), &adu(1, &value(5))).unwrap();
            host.events();
            let after_an_answer = host.time_to_send(ms(expected));
            assert_eq!(after_an_answer, ms(expected + SILENCE));
        }

        // Noise does not make that time shorter.
        let mut host = Host::new(with(serial(), |config| config.line = line));
        host.send_with(ms(0), &Request::new(0, WRITE));
        host.receive(ms(0), &[0xFF]);
        host.events();
        assert_eq!(host.time_to_send(ms(0)), ms(turnaround.max(QUIET)));
    }
}

// RTU over TCP.

#[test]
fn a_bad_frame_on_tcp_closes_the_connection() {
    for (bad, reason) in bad_frames() {
        let mut host = Host::new(over_tcp());
        let request = host.send(ms(0), READ);
        let input = [bad, adu(1, &value(6))].concat();
        assert_eq!(host.receive(ms(1), &input), None);
        let close = match reason {
            Reason::WrongAnswer(_) => CloseReason::WrongAnswer,
            _ => CloseReason::BadFrame,
        };
        host.assert_closes(close, &[(request, (reason, 1))]);
    }
}

#[test]
fn no_answer_on_tcp_closes_the_connection() {
    let mut host = Host::new(over_tcp());
    let request = host.send(ms(0), READ);
    // A part of the answer is not enough.
    assert_eq!(host.0.on_bytes(ms(1), &adu(1, &value(6))[..3]).used, 0);
    host.wait_until(ms(TIMEOUT));
    host.assert_closes(CloseReason::NoAnswer, &[(request, (Reason::NoAnswer, 1))]);
}

#[test]
fn a_request_on_tcp_closes_the_connection_if_another_one_still_waits() {
    let answer = adu(1, &value(6));
    for arrived in [&[][..], &answer[..3], &adu(2, &value(6))] {
        let mut host = Host::new(over_tcp());
        let request = host.send(ms(0), READ);
        host.0.cancel(ms(1), request);
        host.events();
        assert_eq!(host.0.on_bytes(ms(2), arrived).answer, None);
        let next = host.submit(ms(3), READ);
        let close = CloseReason::AnswerOutstanding;
        host.assert_closes(close, &[(next, (Reason::Closed(close), 0))]);
    }
}

#[test]
fn a_request_on_tcp_goes_out_if_the_whole_answer_to_the_last_one_is_there() {
    let mut host = Host::new(over_tcp());
    let request = host.send(ms(0), READ);
    host.0.cancel(ms(1), request);
    host.events();
    host.receive(ms(2), &adu(1, &value(6)));
    let next = host.send(ms(2), READ);
    assert_eq!(host.receive(ms(3), &adu(1, &value(5))), Some(next));
}

#[test]
fn a_request_on_tcp_closes_the_connection_if_two_answers_are_there() {
    let mut host = Host::new(over_tcp());
    let request = host.send(ms(0), READ);
    let received = host.receive(ms(2), &adu(1, &value(6)).repeat(2));
    assert_eq!(received, Some(request));
    let events = host.events();
    assert_eq!(events.len(), 3, "{events:?}");
    assert!(!host.0.is_open());
}

// Both.

#[test]
fn bytes_from_before_the_request_are_no_part_of_its_answer() {
    // A whole answer, the start of one, and noise.
    let answer = adu(1, &value(6));
    for before in [&answer[..], &answer[..3], &[0xFF; 300]] {
        let mut host = Host::new(serial());
        assert_eq!(host.receive(ms(0), before), None);
        assert_works(&mut host, 0);

        let mut host = Host::new(over_tcp());
        assert_eq!(host.receive(ms(0), before), None);
        host.assert_closes(CloseReason::UnaskedBytes, &[]);
    }
}

#[test]
fn bytes_left_from_an_earlier_answer_are_no_part_of_the_next() {
    let leftover = [adu(1, &value(5)), adu(1, &value(6))].concat();
    let mut host = Host::new(serial());
    let request = host.send(ms(0), READ);
    let received = host.0.on_bytes(ms(1), &leftover);
    assert_eq!(received.used, leftover.len());
    assert_eq!(received.answer.unwrap().request, request);
    assert_eq!(received.answer.unwrap().pdu, value(5));
    host.events();
    assert_eq!(host.time_to_send(ms(1)), ms(1 + QUIET));
}

#[test]
fn an_answer_from_another_unit_is_passed_over() {
    for config in [serial(), over_tcp()] {
        for other in [0, 2, 248, 255] {
            let mut host = Host::new(config);
            let request = host.send(ms(0), READ);
            let input = [
                adu(other, &value(9)),
                adu(other, &[0x83, 2]),
                adu(1, &value(5)),
            ];
            assert_eq!(host.receive(ms(500), &input.concat()), Some(request));
            assert_eq!(host.0.take_counters().other_units, 2);
        }
        // The time for the answer goes on.
        let mut host = Host::new(config);
        host.send(ms(0), READ);
        host.receive(ms(500), &adu(2, &value(9)));
        assert_eq!(host.0.next_deadline(), Some(ms(TIMEOUT)));
    }
}

#[test]
fn an_answer_can_have_the_length_of_its_request_or_a_stated_one() {
    let rule = Some(LengthRule::CountU8 { at: 1 });
    let interface = Some(LengthRule::Fixed(3));
    for config in [serial(), over_tcp()] {
        for (pdu, answer_length, answer) in [
            (ECHO, None, ECHO),
            // No coil has this value. The device has taken it all the same.
            (&[0x05, 0, 0, 0x55, 0], None, &[0x05, 0, 0, 0x55, 0]),
            (&[0x41, 7], rule, &[0x41, 9, 2, 1, 2][..]),
            (&[0x2B, 0x0D], interface, &[0x2B, 0x0D, 1, 2]),
        ] {
            let mut request = Request::new(1, pdu);
            request.answer_length = answer_length;
            let mut host = Host::new(config);
            let id = host.send_with(ms(0), &request);
            assert_eq!(host.receive(ms(1), &adu(1, answer)), Some(id));
            host.events();
            assert_works(&mut host, 1);

            let mut host = Host::new(config);
            let id = host.send_with(ms(0), &request);
            assert_eq!(host.receive(ms(1), &adu(1, &[pdu[0] | 0x80, 1])), None);
            host.assert_done(&[(id, failed(exception(1), 1))]);
            assert_works(&mut host, 1);

            // One that was given up frees the line in the same way.
            let mut host = Host::new(config);
            let id = host.send_with(ms(0), &request);
            host.0.cancel(ms(1), id);
            assert_eq!(host.receive(ms(1), &adu(1, answer)), None);
            host.events();
            assert_eq!(host.0.take_counters().unwanted_answers, 1);
            assert_works(&mut host, 1);
        }
    }
}

#[test]
fn a_request_whose_answer_has_no_length_is_not_sent() {
    for config in [serial(), over_tcp()] {
        for pdu in [&[0x41, 7][..], &[0x09], &[0x2B, 0x0D], &[0x08, 0, 5, 0, 0]] {
            let mut host = Host::new(config);
            let error = LengthError::Unknown {
                function_code: pdu[0],
            };
            let refused = host.0.submit(ms(0), &Request::new(1, pdu));
            assert_eq!(refused, Err(SubmitError::AnswerLength(error)));
            assert_eq!(host.events(), []);
            assert_works(&mut host, 0);
        }
    }
}

#[test]
fn a_request_waits_for_silence_after_the_last_byte_in_or_out() {
    let mut host = Host::new(serial());
    assert_eq!(host.time_to_send(ms(0)), ms(0), "the line was silent");
    host.0.on_sent(ms(80));
    // An answer from another unit is no fault.
    host.receive(ms(500), &adu(2, &value(9)));
    host.receive(ms(500), &adu(1, &value(5))).unwrap();
    host.events();
    assert_eq!(host.time_to_send(ms(500)), ms(500 + SILENCE));
    host.0.on_sent(ms(600));
    host.receive(ms(600), &adu(1, &value(5))).unwrap();
    host.events();
    assert_eq!(host.time_to_send(ms(600 + SILENCE)), ms(600 + SILENCE));
}

#[test]
fn an_idle_line_keeps_no_bytes() {
    let mut host = Host::new(serial());
    for now in 0..1_000 {
        assert_eq!(host.0.on_bytes(ms(now), &[0xFF; 100]).used, 100);
    }
    assert_works(&mut host, 1_000);
}

#[test]
fn a_request_that_was_given_up_gets_no_answer_out_of_a_long_input() {
    let mut host = Host::new(serial());
    let request = host.send(ms(0), READ);
    host.0.cancel(ms(0), request);
    host.events();
    assert_eq!(host.receive(ms(1), &adu(1, &value(6)).repeat(9_000)), None);
    assert_works(&mut host, 1);
}

#[test]
fn an_answer_that_is_there_when_its_time_ends_counts() {
    for config in [serial(), over_tcp()] {
        for answer in [&value(5)[..], BUSY] {
            let mut host = Host::new(config);
            let request = host.send(ms(0), READ);
            let received = host.receive(ms(2 * TIMEOUT), &adu(1, answer));
            assert_eq!(received.is_some(), answer != BUSY);
            host.0.on_deadline(ms(2 * TIMEOUT));
            let result = if answer == BUSY {
                failed(exception(6), 1)
            } else {
                Ok(())
            };
            host.assert_done(&[(request, result)]);
            assert!(host.0.is_open());
        }
    }
}

#[test]
fn sending_over_tcp_does_not_wait() {
    let mut host = Host::new(over_tcp());
    // After nothing, after an answer, and after a request without an answer.
    for (unit_id, pdu) in [(1, READ), (0, WRITE), (1, READ)] {
        host.send_with(ms(7), &Request::new(unit_id, pdu));
        if unit_id == 1 {
            host.receive(ms(7), &adu(1, &value(5))).unwrap();
        }
        host.events();
    }
}
