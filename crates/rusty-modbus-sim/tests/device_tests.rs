//! The whole device: its units, its restart, and what stays when it stops.

mod common;

use std::io::ErrorKind;
use std::time::Duration;

use futures_util::FutureExt;

use common::{ONE, TWO, Wire, client, client_config, exception, ms, timed_out};
use rusty_modbus_client::ModbusClient;
use rusty_modbus_server::{ConnectionRefused, UnservedUnit};
use rusty_modbus_sim::config::{DeviceRestart, RegisterBlock, UnitConfig};
use rusty_modbus_sim::{
    AfterRestart, ConfigProblem, Fault, ModbusSimulator, SimConfig, SimError, generic_io,
};
use rusty_modbus_types::{ExceptionCode, UnitId};
use tokio::io::AsyncReadExt;
use tokio::time::{Instant, sleep};

const READ: &[u8] = &[0x03, 0, 0, 0, 1];
const DEVICE: UnitId = UnitId(255);

/// Units 1 and 2, whose first holding register is 1 and 2. Neither is the device itself.
fn two_units() -> SimConfig {
    let unit = |id: UnitId| {
        let mut unit = UnitConfig::new(id);
        unit.registers.holding = vec![RegisterBlock::new(0, 1, [id.0.into()])];
        unit
    };
    SimConfig::default().with(unit(ONE)).with(unit(TWO))
}

async fn start(config: SimConfig) -> ModbusSimulator {
    let mut simulator = ModbusSimulator::from_config(config).unwrap();
    simulator.start().await.unwrap();
    simulator
}

fn restart(start: u64, end: u64, registers: AfterRestart) -> DeviceRestart {
    DeviceRestart {
        start: ms(start),
        end: ms(end),
        registers,
        note: None,
    }
}

fn is_refused(simulator: &ModbusSimulator) -> bool {
    match simulator.connect_in_memory() {
        Ok(_) => false,
        Err(SimError::Refused(ConnectionRefused::NotAccepting)) => true,
        Err(other) => panic!("another error: {other}"),
    }
}

/// The client keeps its side open, so the simulator waits for more requests until its limit.
/// The client does not have to wait that long.
#[tokio::test(start_paused = true)]
async fn a_client_in_memory_sees_the_end_before_the_simulator_has_stopped() {
    let mut simulator = start(two_units()).await;
    let mut client = simulator.connect_in_memory().unwrap();
    sleep(ms(1)).await;

    let begin = Instant::now();
    let ((), seen) = tokio::join!(simulator.stop(), async {
        assert_eq!(client.read(&mut [0]).await.unwrap(), 0);
        begin.elapsed()
    });

    assert_eq!(seen, Duration::ZERO);
    assert!(begin.elapsed() >= ms(10));
}

#[tokio::test(start_paused = true)]
async fn an_unknown_unit_gets_what_the_configuration_says() {
    for (unserved, code) in [
        (UnservedUnit::Ignore, None),
        (
            UnservedUnit::PathUnavailable,
            Some(ExceptionCode::GatewayPathUnavailable),
        ),
        (
            UnservedUnit::TargetFailedToRespond,
            Some(ExceptionCode::GatewayTargetDeviceFailedToRespond),
        ),
    ] {
        let mut config = two_units();
        config.unserved = unserved;
        let simulator = start(config).await;
        let client = client(&simulator);
        // No unit is the device itself, so 255 is unknown too.
        for unit in [UnitId(3), DEVICE] {
            let result = client.read_holding_registers(unit, 0, 1).await;
            match code {
                Some(code) => assert_eq!(exception(result), code),
                None => assert!(timed_out(result)),
            }
        }
        let values = client.read_holding_registers(TWO, 0, 1).await;
        assert_eq!(values.unwrap(), [2]);
    }
}

#[tokio::test(start_paused = true)]
async fn the_device_itself_answers_ids_0_and_255_too() {
    let mut config = two_units();
    config.device = Some(TWO);
    let simulator = start(config).await;
    let mut wire = Wire::new(&simulator);
    for (id, value) in [(0, 2), (1, 1), (2, 2), (255, 2)] {
        let answer = wire.ask(UnitId(id), READ).await;
        assert_eq!(answer, Some(vec![0x03, 2, 0, value]), "unit {id}");
    }
    assert_eq!(wire.ask(UnitId(3), READ).await, None);

    // A fault of that unit counts for all of its ids.
    let device = simulator.unit(TWO).unwrap();
    device.add_fault(Fault::silence()).unwrap();
    for id in [0, 2, 255] {
        assert_eq!(wire.ask(UnitId(id), READ).await, None, "unit {id}");
    }
    assert!(matches!(
        simulator.unit(DEVICE),
        Err(SimError::UnknownUnit(DEVICE))
    ));
}

#[tokio::test(start_paused = true)]
async fn each_unit_has_its_own_identification() {
    let mut config = two_units();
    config.units[1].vendor_name = String::from("Another vendor");
    let simulator = start(config).await;
    let mut wire = Wire::new(&simulator);
    for (unit, name) in [(ONE, "rusty-modbus-sim"), (TWO, "Another vendor")] {
        let answer = wire.ask(unit, &[0x2B, 0x0E, 0x01, 0x00]).await.unwrap();
        // The first object is the vendor name.
        let (head, rest) = answer.split_at(9);
        assert_eq!(head[7..], [0, u8::try_from(name.len()).unwrap()]);
        assert!(rest.starts_with(name.as_bytes()));
    }
}

#[tokio::test(start_paused = true)]
async fn a_restart_drops_all_connections_at_once_and_refuses_new_ones() {
    let simulator = start(two_units()).await;
    let (mut idle, mut waiting) = (Wire::new(&simulator), Wire::new(&simulator));
    let two = simulator.unit(TWO).unwrap();
    two.add_fault(Fault::delay(ms(500))).unwrap();
    waiting.send(1, TWO, READ).await;
    waiting.send(2, ONE, READ).await;
    sleep(ms(100)).await;

    let before = Instant::now();
    simulator
        .restart(ms(1000), AfterRestart::Keep)
        .await
        .unwrap();
    // It does not wait for the delayed request, and that one gets no answer.
    assert!(waiting.has_ended().await);
    assert!(idle.has_ended().await);
    assert_eq!(before.elapsed(), Duration::ZERO);

    assert!(is_refused(&simulator));
    sleep(ms(999)).await;
    assert!(is_refused(&simulator));
    sleep(ms(1)).await;
    let mut wire = Wire::new(&simulator);
    assert_eq!(wire.ask(ONE, READ).await, Some(vec![0x03, 2, 0, 1]));
    // The faults go on.
    let before = Instant::now();
    assert_eq!(wire.ask(TWO, READ).await, Some(vec![0x03, 2, 0, 2]));
    assert_eq!(before.elapsed(), ms(500));
}

#[tokio::test(start_paused = true)]
async fn a_client_sees_the_restart_and_connects_again() {
    let simulator = start(two_units()).await;
    let old = client(&simulator);
    old.read_holding_registers(ONE, 0, 1).await.unwrap();
    simulator
        .restart(ms(1000), AfterRestart::Keep)
        .await
        .unwrap();
    assert!(old.read_holding_registers(ONE, 0, 1).await.is_err());
    assert!(!old.is_connected());
    sleep(ms(1000)).await;
    let values = client(&simulator).read_holding_registers(ONE, 0, 1).await;
    assert_eq!(values.unwrap(), [1]);
}

#[tokio::test(start_paused = true)]
async fn a_restart_of_the_device_keeps_or_resets_the_registers_of_all_units() {
    let simulator = start(two_units()).await;
    for (after, expected) in [
        (AfterRestart::Keep, [77, 77]),
        (AfterRestart::Initial, [1, 2]),
    ] {
        for unit in simulator.units() {
            unit.set_holding_register(0, 77).unwrap();
        }
        simulator.restart(ms(10), after).await.unwrap();
        sleep(ms(10)).await;
        let client = client(&simulator);
        for (unit, value) in [ONE, TWO].into_iter().zip(expected) {
            let values = client.read_holding_registers(unit, 0, 1).await;
            assert_eq!(values.unwrap(), [value]);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn configured_restarts_come_at_their_time() {
    let mut config = two_units();
    config.restarts = vec![
        restart(3000, 4000, AfterRestart::Initial),
        restart(0, 500, AfterRestart::Keep),
        restart(1000, 2000, AfterRestart::Keep),
    ];
    let simulator = start(config).await;
    let one = simulator.unit(ONE).unwrap();
    one.set_holding_register(0, 99).unwrap();
    // The first one begins with the simulator.
    assert!(is_refused(&simulator));
    for (down, back, value) in [(0, 500, 99), (1000, 2000, 99), (3000, 4000, 1)] {
        sleep(ms(back - 1) - simulator.elapsed().unwrap()).await;
        assert!(is_refused(&simulator), "down since {down}");
        sleep(ms(1)).await;
        let mut wire = Wire::new(&simulator);
        let answer = wire.ask(ONE, READ).await;
        assert_eq!(answer, Some(vec![0x03, 2, 0, value]), "back since {back}");
        if back < 4000 {
            // This waits for the next one, which ends the connection.
            assert!(wire.has_ended().await);
        }
    }
    assert_eq!(simulator.elapsed(), Some(ms(4000)));
}

#[tokio::test(start_paused = true)]
async fn two_restarts_at_the_same_time_are_refused() {
    let mut config = two_units();
    config.restarts = vec![restart(5000, 6000, AfterRestart::Keep)];
    let simulator = start(config).await;
    let contradiction = |result: Result<(), SimError>| match result {
        Err(SimError::Config(error)) => {
            assert_eq!(error.place, "restart");
            let ConfigProblem::Contradiction { with } = error.problem else {
                panic!("another problem: {}", error.problem);
            };
            with
        }
        other => panic!("expected a configuration error, and got {other:?}"),
    };
    let restart = |down| simulator.restart(ms(down), AfterRestart::Keep);
    assert_eq!(contradiction(restart(5001).await), "restarts[0]");
    // That one did nothing.
    assert!(!is_refused(&simulator));
    restart(5000).await.unwrap();
    assert_eq!(contradiction(restart(1).await), "the restart before");
    sleep(ms(6000)).await;
    restart(1).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_stop_keeps_the_data_and_takes_the_changes_of_the_faults_back() {
    let mut config = two_units();
    let configured = Fault::delay(ms(100));
    config.units[1].faults = vec![configured.clone()];
    config.restarts = vec![restart(1000, 2000, AfterRestart::Initial)];
    let mut simulator = start(config).await;
    let two = simulator.unit(TWO).unwrap().clone();
    let numbers = || -> Vec<_> { two.faults().into_iter().map(|(_, fault)| fault).collect() };
    two.set_holding_register(0, 99).unwrap();
    two.clear_faults();
    two.add_fault(Fault::silence()).unwrap();
    let mut open = Wire::new(&simulator);

    simulator.stop().await;
    assert!(open.has_ended().await);
    assert_eq!(numbers(), [configured]);
    assert_eq!(simulator.elapsed(), None);
    assert!(matches!(
        simulator.connect_in_memory(),
        Err(SimError::NotRunning)
    ));
    let restart = simulator.restart(ms(1), AfterRestart::Keep).await;
    assert!(matches!(restart, Err(SimError::NotRunning)));
    let restart = two.restart(ms(1), AfterRestart::Keep);
    assert!(matches!(restart, Err(SimError::NotRunning)));

    // The time begins again, and the restart of the first time does not come.
    sleep(ms(700)).await;
    simulator.start().await.unwrap();
    assert!(simulator.start().await.is_err());
    let mut wire = Wire::new(&simulator);
    sleep(ms(900)).await;
    assert_eq!(wire.ask(TWO, READ).await, Some(vec![0x03, 2, 0, 99]));
    assert_eq!(simulator.elapsed(), Some(ms(1000)));
}

#[tokio::test(start_paused = true)]
async fn a_restart_just_before_a_stop_has_its_effect() {
    let mut simulator = start(two_units()).await;
    let [one, two] = [0, 1].map(|index| simulator.units()[index].clone());
    for unit in [&one, &two] {
        unit.set_holding_register(0, 99).unwrap();
    }
    one.restart(ms(100), AfterRestart::Initial).unwrap();
    two.restart(ms(100), AfterRestart::Keep).unwrap();
    simulator.stop().await;
    let registers = || [&one, &two].map(|unit| unit.holding_register(0).unwrap());
    assert_eq!(registers(), [1, 99]);

    // The caller of this one does not wait for it, but the stop does.
    simulator.start().await.unwrap();
    one.set_holding_register(0, 99).unwrap();
    let restart = simulator.restart(ms(100), AfterRestart::Initial);
    assert!(restart.now_or_never().is_none());
    simulator.stop().await;
    assert_eq!(registers(), [1, 2]);
    one.set_holding_register(0, 99).unwrap();
    sleep(ms(200)).await;
    assert_eq!(registers(), [99, 2]);
}

/// This one needs a port that is taken, so it uses real TCP.
#[tokio::test]
async fn a_start_that_fails_changes_nothing() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut config = two_units();
    config.listen_addr = taken.local_addr().unwrap();
    config.units[0].faults = vec![Fault::restart(ms(0), ms(1), AfterRestart::Initial)];
    let mut simulator = ModbusSimulator::from_config(config).unwrap();
    let one = simulator.unit(ONE).unwrap().clone();
    one.set_holding_register(0, 99).unwrap();
    assert!(matches!(simulator.start().await, Err(SimError::Server(_))));
    assert_eq!(simulator.elapsed(), None);
    assert_eq!(one.holding_register(0).unwrap(), 99);
}

#[tokio::test(start_paused = true)]
async fn a_restart_of_the_device_goes_on_if_its_caller_does_not_wait() {
    let simulator = start(two_units()).await;
    let one = simulator.unit(ONE).unwrap();
    one.set_holding_register(0, 99).unwrap();
    let mut open = Wire::new(&simulator);

    let restart = simulator.restart(ms(1000), AfterRestart::Initial);
    assert!(restart.now_or_never().is_none());

    assert!(open.has_ended().await);
    assert_eq!(simulator.elapsed(), Some(ms(0)));
    assert_eq!(one.holding_register(0).unwrap(), 1);
    sleep(ms(999)).await;
    assert!(is_refused(&simulator));
    sleep(ms(1)).await;
    assert!(!is_refused(&simulator));
}

/// The bytes of the write are there when the restart begins. The connection ends after that,
/// so the unit may still run the write, and the registers have to be reset later.
#[tokio::test(start_paused = true)]
async fn no_write_from_before_a_restart_changes_the_initial_values() {
    let simulator = start(two_units()).await;
    let one = simulator.unit(ONE).unwrap();
    let mut wire = Wire::new(&simulator);
    assert!(wire.ask(ONE, READ).await.is_some());

    let (restart, ()) = tokio::join!(
        biased;
        simulator.restart(ms(10), AfterRestart::Initial),
        wire.send(1, ONE, &[0x06, 0, 0, 0, 99]),
    );

    restart.unwrap();
    assert_eq!(one.holding_register(0).unwrap(), 1);
}

/// Here the end of the connections takes 300 ms, as for a store that does not yield. The
/// runtime takes one step of a task at a time, so the clock can move on during the restart.
#[test]
fn the_time_until_the_connections_have_ended_counts_as_down() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .event_interval(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let simulator = start(two_units()).await;
        let mut wire = Wire::new(&simulator);
        assert!(wire.ask(ONE, READ).await.is_some());

        let begin = Instant::now();
        let restart = simulator.restart(ms(1000), AfterRestart::Initial);
        let slow = async {
            while !is_refused(&simulator) {
                tokio::task::yield_now().await;
            }
            tokio::time::advance(ms(300)).await;
        };
        let (restart, ()) = tokio::join!(biased; restart, slow);
        restart.unwrap();
        assert_eq!(begin.elapsed(), ms(300));

        sleep(ms(699)).await;
        assert!(is_refused(&simulator));
        sleep(ms(1)).await;
        assert!(!is_refused(&simulator));
    });
}

#[tokio::test(start_paused = true)]
async fn a_configured_restart_that_begins_late_ends_in_time() {
    for registers in [AfterRestart::Keep, AfterRestart::Initial] {
        let mut config = two_units();
        config.restarts = vec![restart(1000, 2000, registers)];
        let simulator = start(config).await;
        let mut open = Wire::new(&simulator);

        // The clock jumps past the start, as when the process gets no processor time.
        tokio::time::advance(ms(1500)).await;
        assert!(open.has_ended().await);
        assert_eq!(simulator.elapsed(), Some(ms(1500)));
        sleep(ms(499)).await;
        assert!(is_refused(&simulator));
        sleep(ms(1)).await;
        assert!(!is_refused(&simulator));
    }
}

#[tokio::test(start_paused = true)]
async fn the_example_with_faults_does_what_its_notes_say() {
    let json = include_str!("../examples/faults.json");
    let mut simulator = ModbusSimulator::from_json(json).unwrap();
    simulator.start().await.unwrap();
    let until = async |time| sleep(ms(time) - simulator.elapsed().unwrap()).await;
    let read = [0x04, 0, 0, 0, 4];
    let floats = |bytes: [[u8; 4]; 2]| Some([&[0x04, 8][..], &bytes.concat()].concat());
    let in_order = floats([230.0_f32, 12.5].map(f32::to_be_bytes));
    let [[a, b, c, d], [e, f, g, h]] = [230.0_f32, 12.5].map(f32::to_be_bytes);
    let swapped = floats([[c, d, a, b], [g, h, e, f]]);

    let mut wire = Wire::new(&simulator);
    let answer = wire.ask(ONE, &[0x03, 0, 98, 0, 3]).await;
    assert_eq!(answer, Some(vec![0x83, 2]));
    assert_eq!(wire.ask(UnitId(3), READ).await, Some(vec![0x83, 0x0B]));
    let before = Instant::now();
    assert_eq!(wire.ask(TWO, &read).await, in_order);
    assert!((ms(20)..=ms(80)).contains(&before.elapsed()));

    for (time, expected) in [
        (10_000, None),
        (15_000, Some(&in_order)),
        (20_000, Some(&swapped)),
        (30_000, None),
        (32_000, Some(&swapped)),
    ] {
        until(time).await;
        wire.send(1, TWO, &read).await;
        wire.send(2, ONE, READ).await;
        if let Some(expected) = expected {
            assert_eq!(wire.receive().await.map(|(_, pdu)| pdu), *expected);
        }
        assert_eq!(wire.receive().await, Some((2, vec![0x03, 2, 0, 100])));
    }

    // The gateway starts again.
    assert!(wire.has_ended().await);
    assert_eq!(simulator.elapsed(), Some(ms(60_000)));
    assert!(is_refused(&simulator));
    until(65_000).await;
    assert_eq!(
        Wire::new(&simulator).ask(ONE, READ).await,
        Some(vec![0x03, 2, 0, 100])
    );
}

/// This one uses real TCP and real time.
#[tokio::test]
async fn a_restart_keeps_the_port() {
    let mut simulator = ModbusSimulator::from_config(SimConfig::device(generic_io(ONE))).unwrap();
    let address = simulator.start().await.unwrap();
    let client = ModbusClient::connect(address, client_config())
        .await
        .unwrap();
    client.read_holding_registers(ONE, 0, 1).await.unwrap();

    let down = ms(300);
    let begin = Instant::now();
    simulator.restart(down, AfterRestart::Keep).await.unwrap();
    assert!(client.read_holding_registers(ONE, 0, 1).await.is_err());

    // Nobody else can have the port, and no request is answered until the end.
    let mut tries = 0;
    loop {
        let other = std::net::TcpListener::bind(address);
        assert_eq!(other.unwrap_err().kind(), ErrorKind::AddrInUse);
        let answered = match ModbusClient::connect(address, client_config()).await {
            Ok(client) => client.read_holding_registers(ONE, 0, 1).await.is_ok(),
            Err(_) => false,
        };
        tries += 1;
        if answered {
            break;
        }
        assert!(begin.elapsed() < common::LIMIT, "the device is not back");
    }
    assert!(begin.elapsed() >= down);
    assert!(tries > 1);
    assert_eq!(simulator.local_addr(), address);
}
