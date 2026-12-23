//! A host that takes the steps itself, because its store is asynchronous.

use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use rusty_modbus_core::server::{
    Access, Destination, DeviceIdentification, Done, Request, Store, accept, refuse,
};
use rusty_modbus_types::{ExceptionCode, MAX_PDU_SIZE};

use crate::support::{
    Device, UNIT_ID, ask, code_of, fields, file_request, group, read_write, write,
};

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

/// The access is held while the store waits, and with it a part of the answer.
async fn perform(device: &Mutex<Device>, access: Access<'_>) -> Result<Done, ExceptionCode> {
    Yield::default().await;
    let device = &mut *device.lock().unwrap();
    match access {
        Access::ReadBits {
            table,
            address,
            values,
        } => device
            .read_bits(table, address, values)
            .map(|()| Done::Completed),
        Access::ReadRegisters {
            table,
            address,
            values,
        } => device
            .read_registers(table, address, values)
            .map(|()| Done::Completed),
        Access::WriteBits {
            table,
            address,
            values,
        } => device
            .write_bits(table, address, values)
            .map(|()| Done::Completed),
        Access::WriteRegisters {
            table,
            address,
            values,
        } => device
            .write_registers(table, address, values)
            .map(|()| Done::Completed),
        Access::MaskWriteRegister {
            address,
            and_mask,
            or_mask,
        } => device
            .mask_write_register(address, and_mask, or_mask)
            .map(|()| Done::Completed),
        Access::ReadWriteRegisters {
            read_address,
            read,
            write_address,
            write,
        } => device
            .read_write_registers(read_address, read, write_address, write)
            .map(|()| Done::Completed),
        Access::ReadExceptionStatus => device.read_exception_status().map(Done::ExceptionStatus),
        Access::Diagnostics {
            sub_function,
            data,
            answer,
        } => device
            .diagnostics(sub_function, data, answer)
            .map(|len| len.map_or(Done::NoAnswer, Done::Length)),
        Access::CommEventCounter => device.comm_event_counter().map(Done::CommEventCounter),
        Access::CommEventLog { events } => device.comm_event_log(events).map(Done::CommEventLog),
        Access::ServerId { answer } => device.server_id(answer).map(Done::Length),
        Access::ReadFileRecord {
            file,
            record,
            values,
        } => device
            .read_file_record(file, record, values)
            .map(|()| Done::Completed),
        Access::WriteFileRecord {
            file,
            record,
            values,
        } => device
            .write_file_record(file, record, values)
            .map(|()| Done::Completed),
        Access::ReadFifoQueue { address, values } => {
            device.read_fifo_queue(address, values).map(Done::Length)
        }
        Access::CustomFunction {
            unit_id,
            function_code,
            data,
            answer,
        } => device
            .custom_function(unit_id, function_code, data, answer)
            .map(Done::Length),
    }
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
        Err(code) => refuse(&pdu, destination, code, &mut buffer),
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

#[test]
fn a_result_must_belong_to_its_access() {
    let device = &mut device();
    let log = device.comm_event_log(&mut []).unwrap();
    let counter = device.comm_event_counter().unwrap();
    let results = [
        Done::Completed,
        Done::Length(0),
        Done::ExceptionStatus(1),
        Done::CommEventCounter(counter),
        Done::CommEventLog(log),
        Done::NoAnswer,
    ];
    let records = [group(6, 1, 0, 1), vec![0, 9]].concat();
    for (pdu, right) in [
        (fields(0x01, &[0, 9]), Done::Completed),
        (fields(0x02, &[0, 9]), Done::Completed),
        (fields(0x03, &[0, 9]), Done::Completed),
        (fields(0x04, &[0, 9]), Done::Completed),
        (fields(0x05, &[0, 0]), Done::Completed),
        (fields(0x06, &[0, 9]), Done::Completed),
        (vec![0x07], Done::ExceptionStatus(1)),
        (vec![0x0B], Done::CommEventCounter(counter)),
        (vec![0x0C], Done::CommEventLog(log)),
        (write(0x0F, 0, 9, 2), Done::Completed),
        (write(0x10, 0, 2, 4), Done::Completed),
        (vec![0x11], Done::Length(0)),
        (file_request(0x14, &[group(6, 1, 0, 2)]), Done::Completed),
        (file_request(0x15, &[records]), Done::Completed),
        (fields(0x16, &[0, 0, 9]), Done::Completed),
        (read_write([0, 9], [0, 1], 2), Done::Completed),
        (fields(0x18, &[0]), Done::Length(0)),
        (vec![0x41, 9], Done::Length(0)),
    ] {
        assert_eq!(code_of(device, &pdu) & 0xFE, 0, "the request is good");
        for result in results {
            let answer = after(&pdu, |request| {
                assert!(request.next_access().is_some());
                request.complete(Ok(result));
            });
            let failed = answer == [pdu[0] | 0x80, 0x04];
            assert_eq!(failed, result != right, "{pdu:x?} {result:?}");
        }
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
