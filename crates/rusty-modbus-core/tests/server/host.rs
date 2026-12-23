//! A host that takes the steps itself, because its store is asynchronous.

use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use rusty_modbus_core::server::{
    Access, CommEventCounter, CommEventLog, Destination, DeviceIdentification, Done, Request,
    accept,
};
use rusty_modbus_types::{ExceptionCode, MAX_PDU_SIZE};

use crate::support::{Device, UNIT_ID, ask, fields, file_request, group, read_write, write};

/// Gives way once, as a store does that waits for something.
#[derive(Default)]
struct Yield {
    polled: bool,
}

impl Future for Yield {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
        if self.polled {
            return Poll::Ready(());
        }
        self.polled = true;
        Poll::Pending
    }
}

/// Waits for the store. The access is held during that, and with it a part of the answer.
async fn perform(device: &Mutex<Device>, access: Access<'_>) -> Result<Done, ExceptionCode> {
    Yield::default().await;
    access.run(&mut *device.lock().unwrap())
}

/// What the task of a connection does with a request. It owns the request, the buffer and
/// its share of the store.
async fn serve_later(
    device: std::sync::Arc<Mutex<Device>>,
    pdu: Vec<u8>,
    destination: Destination,
) -> Option<Vec<u8>> {
    let identification = DeviceIdentification::new("Acme", "P-7", "1.2");
    let mut buffer = [0xEE; MAX_PDU_SIZE];
    let reply = match accept(&pdu, destination, &mut buffer) {
        Ok(mut request) => {
            while let Some(access) = request.next_access() {
                let result = perform(&device, access).await;
                request.complete(result);
            }
            request.answer(Some(&identification))
        }
        Err(reply) => reply,
    };
    reply.map(|reply| buffer[..reply.len].to_vec())
}

/// Runs a future that a multi-threaded runtime could spawn, and counts how often it waits.
fn run<F: Future + Send + 'static>(future: F) -> (F::Output, usize) {
    let mut future = pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    let mut waits = 0;
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return (output, waits),
            Poll::Pending => waits += 1,
        }
    }
}

fn device() -> Device {
    let mut device = Device {
        queue: vec![1, 2],
        events: vec![3],
        server_id: vec![4],
        ..Device::default()
    };
    device.files.insert(1, (0..10).collect());
    device.holding_registers[..4].copy_from_slice(&[5, 6, 7, 8]);
    device.coils[..3].fill(true);
    device
}

#[test]
fn an_asynchronous_host_gives_the_same_answers() {
    let records = [group(6, 1, 0, 1), vec![0, 9]].concat();
    // Each request, and how many accesses it has.
    for (pdu, accesses) in [
        (fields(0x01, &[0, 9]), 1),
        (fields(0x02, &[0, 9]), 1),
        (fields(0x03, &[0, 9]), 1),
        (fields(0x04, &[0, 9]), 1),
        (fields(0x05, &[0, 0]), 1),
        (fields(0x06, &[0, 9]), 1),
        (vec![0x07], 1),
        (fields(0x08, &[0x00, 9]), 1),
        (fields(0x08, &[0x04, 0]), 1),
        (fields(0x08, &[0x0B, 0]), 1),
        (fields(0x08, &[0x0C, 0]), 1),
        (vec![0x0B], 1),
        (vec![0x0C], 1),
        (write(0x0F, 0, 9, 2), 1),
        (write(0x10, 0, 2, 4), 1),
        (vec![0x11], 1),
        (file_request(0x14, &vec![group(6, 1, 0, 2); 3]), 3),
        (file_request(0x15, &vec![records; 4]), 4),
        (fields(0x16, &[0, 0, 9]), 1),
        (read_write([0, 9], [0, 1], 2), 1),
        (fields(0x18, &[0]), 1),
        (vec![0x2B, 0x0E, 1, 0], 0),
        (vec![0x41, 9], 1),
        // Refused.
        (vec![0x00], 0),
        (fields(0x03, &[0, 126]), 0),
        (fields(0x03, &[0xFFFF, 2]), 0),
    ] {
        for destination in [Destination::Unit(UNIT_ID), Destination::Broadcast] {
            let mut synchronous = device();
            let identification = DeviceIdentification::new("Acme", "P-7", "1.2");
            let expected = ask(&mut synchronous, &pdu, destination, Some(&identification));

            let shared = std::sync::Arc::new(Mutex::new(device()));
            let (answer, waits) = run(serve_later(shared.clone(), pdu.clone(), destination));
            assert_eq!(answer, expected, "{pdu:x?}");
            let asynchronous = shared.lock().unwrap();
            assert_eq!(asynchronous.calls, synchronous.calls);
            assert_eq!(
                asynchronous.holding_registers,
                synchronous.holding_registers
            );
            assert_eq!(asynchronous.coils, synchronous.coils);
            assert_eq!(asynchronous.files, synchronous.files);
            assert_eq!(waits, synchronous.calls.len());
            if destination != Destination::Broadcast {
                assert_eq!(waits, accesses, "{pdu:x?}");
            }
        }
    }
}

/// What `answer` writes for a host that treats the accesses of `pdu` with `steps`.
fn after(pdu: &[u8], steps: impl FnOnce(&mut Request<'_>)) -> Vec<u8> {
    let mut buffer = [0xEE; MAX_PDU_SIZE];
    let mut request = accept(pdu, Destination::Unit(UNIT_ID), &mut buffer).unwrap();
    steps(&mut request);
    let len = request.answer(None).unwrap().len;
    buffer[..len].to_vec()
}

#[test]
fn a_host_that_leaves_out_a_step_gets_a_failure() {
    let write = fields(0x06, &[0, 9]);
    let read = file_request(0x14, &[group(6, 1, 0, 1), group(6, 1, 0, 1)]);

    // No access at all, no result, and only the first of two groups.
    assert_eq!(after(&write, |_| ()), [0x86, 0x04]);
    assert_eq!(
        after(&write, |request| assert!(request.next_access().is_some())),
        [0x86, 0x04]
    );
    let first_group = after(&read, |request| {
        assert!(request.next_access().is_some());
        // The next one is not given out before the result of this one.
        assert!(request.next_access().is_none());
        request.complete(Ok(Done::Completed));
        assert!(request.next_access().is_some());
    });
    assert_eq!(first_group, [0x94, 0x04]);

    // A result without an access counts for nothing.
    let too_early = after(&write, |request| request.complete(Ok(Done::Completed)));
    assert_eq!(too_early, [0x86, 0x04]);
    let too_late = after(&write, |request| {
        assert!(request.next_access().is_some());
        request.complete(Ok(Done::Completed));
        request.complete(Err(ExceptionCode::ServerDeviceBusy));
        assert!(request.next_access().is_none());
    });
    assert_eq!(too_late, write);
}

/// What to report for an access. An asynchronous store matches the accesses like this, and
/// without an arm for others, so it cannot miss a new one.
fn result_for(access: &Access<'_>) -> Done {
    match access {
        Access::ReadBits { .. }
        | Access::ReadRegisters { .. }
        | Access::WriteBits { .. }
        | Access::WriteRegisters { .. }
        | Access::MaskWriteRegister { .. }
        | Access::ReadWriteRegisters { .. }
        | Access::ReadFileRecord { .. }
        | Access::WriteFileRecord { .. } => Done::Completed,
        Access::ReadExceptionStatus => Done::ExceptionStatus(1),
        Access::CommEventCounter => Done::CommEventCounter(CommEventCounter::default()),
        Access::CommEventLog { .. } => Done::CommEventLog(CommEventLog::default()),
        Access::Diagnostics { .. } | Access::ServerId { .. } | Access::CustomFunction { .. } => {
            Done::Length(0)
        }
        Access::ReadFifoQueue { .. } => Done::RegisterCount(0),
    }
}

#[test]
fn a_result_must_belong_to_its_access() {
    let results = [
        Done::Completed,
        Done::Length(0),
        Done::RegisterCount(0),
        Done::ExceptionStatus(1),
        Done::CommEventCounter(CommEventCounter::default()),
        Done::CommEventLog(CommEventLog::default()),
        Done::NoAnswer,
    ];
    let records = [group(6, 1, 0, 1), vec![0, 9]].concat();
    for pdu in [
        fields(0x01, &[0, 9]),
        fields(0x02, &[0, 9]),
        fields(0x03, &[0, 9]),
        fields(0x04, &[0, 9]),
        fields(0x05, &[0, 0]),
        fields(0x06, &[0, 9]),
        vec![0x07],
        vec![0x0B],
        vec![0x0C],
        write(0x0F, 0, 9, 2),
        write(0x10, 0, 2, 4),
        vec![0x11],
        file_request(0x14, &[group(6, 1, 0, 2)]),
        file_request(0x15, &[records]),
        fields(0x16, &[0, 0, 9]),
        read_write([0, 9], [0, 1], 2),
        fields(0x18, &[0]),
        vec![0x41, 9],
    ] {
        for result in results {
            let mut right = None;
            let answer = after(&pdu, |request| {
                right = request.next_access().as_ref().map(result_for);
                request.complete(Ok(result));
            });
            let failed = answer == [pdu[0] | 0x80, 0x04];
            assert_eq!(failed, right != Some(result), "{pdu:x?} {result:?}");
        }
    }

    // 0x08 also takes `NoAnswer`, and nothing else.
    for result in results {
        let mut buffer = [0xEE; MAX_PDU_SIZE];
        let pdu = fields(0x08, &[0x0B, 0]);
        let mut request = accept(&pdu, Destination::Unit(UNIT_ID), &mut buffer).unwrap();
        assert!(request.next_access().is_some());
        request.complete(Ok(result));
        let exception = request.answer(None).map(|reply| reply.exception);
        let expected = match result {
            Done::Length(_) => Some(None),
            Done::NoAnswer => None,
            _ => Some(Some(ExceptionCode::ServerDeviceFailure)),
        };
        assert_eq!(exception, expected, "{result:?}");
    }
}

/// The result of every group counts, and not only that of the last one.
#[test]
fn a_wrong_result_for_the_first_group_ends_the_request() {
    let records = [group(6, 1, 0, 1), vec![0, 9]].concat();
    for pdu in [
        file_request(0x14, &[group(6, 1, 0, 1), group(6, 1, 0, 1)]),
        file_request(0x15, &[records.clone(), records]),
    ] {
        for result in [Done::Length(2), Done::RegisterCount(1), Done::NoAnswer] {
            let answer = after(&pdu, |request| {
                assert!(request.next_access().is_some());
                request.complete(Ok(result));
                assert!(request.next_access().is_none());
            });
            assert_eq!(answer, [pdu[0] | 0x80, 0x04]);
        }
    }
}

/// `accept` writes the exception itself, so a host cannot answer a broadcast by mistake.
#[test]
fn a_refused_request_is_already_answered() {
    for (pdu, code) in [
        (vec![0x00], ExceptionCode::IllegalFunction),
        (fields(0x03, &[0, 126]), ExceptionCode::IllegalDataValue),
        (fields(0x10, &[0, 1]), ExceptionCode::IllegalDataValue),
        (
            fields(0x01, &[0xFFFF, 2]),
            ExceptionCode::IllegalDataAddress,
        ),
    ] {
        let mut buffer = [0xEE; MAX_PDU_SIZE];
        let reply = accept(&pdu, Destination::Unit(UNIT_ID), &mut buffer).unwrap_err();
        let reply = reply.expect("this device has to answer");
        assert_eq!((reply.len, reply.exception), (2, Some(code)));
        assert_eq!(buffer[..3], [pdu[0] | 0x80, code.code(), 0xEE]);

        let mut buffer = [0xEE; MAX_PDU_SIZE];
        let reply = accept(&pdu, Destination::Broadcast, &mut buffer).unwrap_err();
        assert_eq!(reply, None);
        assert_eq!(buffer, [0xEE; MAX_PDU_SIZE]);
    }
}

/// A broadcast stays without an answer, even if the host leaves out its access.
#[test]
fn a_broadcast_without_its_access_is_not_answered() {
    for pdu in [fields(0x06, &[0, 9]), fields(0x03, &[0, 9])] {
        let mut buffer = [0xEE; MAX_PDU_SIZE];
        let request = accept(&pdu, Destination::Broadcast, &mut buffer).unwrap();
        assert_eq!(request.answer(None), None);
        assert_eq!(buffer, [0xEE; MAX_PDU_SIZE]);
    }
}

/// A small chip has room for one PDU in the answer, and not for a second one on the stack.
#[test]
fn no_type_holds_a_pdu() {
    let word = size_of::<usize>();
    assert!(size_of::<Request<'_>>() <= 16 * word);
    assert!(size_of::<DeviceIdentification<'_>>() <= 16 * word);
    assert!(size_of::<Access<'_>>() <= 8 * word);
    assert!(size_of::<Result<Done, ExceptionCode>>() <= 4 * word);
}
