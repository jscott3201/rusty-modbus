//! What a client sees when a unit misbehaves, and when it begins and ends.

mod common;

use std::time::Duration;

use common::{LIMIT, LONG, ONE, TWO, Wire, client, exception, ms, timed, timed_out};
use rusty_modbus_client::ModbusClient;
use rusty_modbus_server::StoreError;
use rusty_modbus_sim::config::{RegisterBlock, UnitConfig, WideValues};
use rusty_modbus_sim::{
    AfterRestart, ConfigError, ConfigProblem, Fault, ModbusSimulator, SimConfig, SimError,
    SimulatedUnit,
};
use rusty_modbus_types::{ExceptionCode, FunctionCode, UnitId};
use tokio::time::sleep;

const READ: &[u8] = &[0x03, 0, 0, 0, 1];
const READ_IDENTIFICATION: &[u8] = &[0x2B, 0x0E, 0x01, 0x00];

/// Unit 1 is the device itself, and its first holding registers are 1, 2, 3, 4. Unit 2 has
/// 11, 12, 13, 14 there.
fn two_units() -> SimConfig {
    let unit = |id, initial: [u16; 4]| {
        let mut unit = UnitConfig::new(id);
        unit.registers.holding = vec![RegisterBlock::new(0, 200, initial)];
        unit
    };
    SimConfig::device(unit(ONE, [1, 2, 3, 4])).with(unit(TWO, [11, 12, 13, 14]))
}

async fn start(config: SimConfig) -> ModbusSimulator {
    let mut simulator = ModbusSimulator::from_config(config).unwrap();
    simulator.start().await.unwrap();
    simulator
}

async fn first_register(client: &ModbusClient, unit: UnitId) -> u16 {
    client.read_holding_registers(unit, 0, 1).await.unwrap()[0]
}

async fn is_silent(client: &ModbusClient, unit: UnitId) -> bool {
    match client.read_holding_registers(unit, 0, 1).await {
        Ok(_) => false,
        result => timed_out(result),
    }
}

/// The time at which a test looks at the simulator, counted from its start.
async fn at(simulator: &ModbusSimulator, time: Duration) {
    sleep(time.checked_sub(simulator.elapsed().unwrap()).unwrap()).await;
}

#[tokio::test(start_paused = true)]
async fn a_silent_unit_answers_nothing_and_the_others_go_on() {
    let simulator = start(two_units()).await;
    let client = client(&simulator);
    let two = simulator.unit(TWO).unwrap();
    assert_eq!(first_register(&client, TWO).await, 11);

    let silence = two.add_fault(Fault::silence()).unwrap();
    let (time, silent) = timed(is_silent(&client, TWO)).await;
    assert!(silent);
    assert_eq!(time, LIMIT);
    let (time, value) = timed(first_register(&client, ONE)).await;
    assert_eq!((time, value), (Duration::ZERO, 1));

    // The same connection works again, without a new one.
    assert!(two.remove_fault(silence));
    assert!(!two.remove_fault(silence));
    assert_eq!(first_register(&client, TWO).await, 11);
}

#[tokio::test(start_paused = true)]
async fn silence_drops_every_request_and_answers_none_later() {
    let simulator = start(two_units()).await;
    let two = simulator.unit(TWO).unwrap();
    let mut wire = Wire::new(&simulator);

    two.add_fault(Fault::silence()).unwrap();
    // The last two never reach a store: one has no such function, and one a wrong count.
    let requests = [READ, READ_IDENTIFICATION, &[0x07], &[0x03, 0, 0, 0, 0]];
    for (id, request) in (1..).zip(requests) {
        wire.send(id, TWO, request).await;
    }
    // Unit 1 answers behind them, so the simulator has seen all of them.
    wire.send(9, ONE, READ).await;
    assert_eq!(wire.receive().await, Some((9, vec![0x03, 2, 0, 1])));

    two.clear_faults();
    assert_eq!(wire.receive().await, None);
    for request in requests {
        assert!(wire.ask(TWO, request).await.is_some(), "{request:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_delay_holds_up_the_other_units_of_its_connection_only() {
    let simulator = start(two_units()).await;
    let (one, other) = (client(&simulator), client(&simulator));
    let two = simulator.unit(TWO).unwrap();
    two.add_fault(Fault::delay(ms(300))).unwrap();

    let read = |client| timed(first_register(client, TWO));
    assert_eq!(read(&one).await, (ms(300), 11));

    let ((slow, _), (behind, _), (elsewhere, _)) = tokio::join!(
        biased;
        timed(first_register(&one, TWO)),
        timed(first_register(&one, ONE)),
        timed(first_register(&other, ONE)),
    );
    assert_eq!((slow, behind, elsewhere), (ms(300), ms(300), ms(0)));

    // Delays of one connection add up.
    let ((first, _), (second, _)) = tokio::join!(biased; read(&one), read(&one));
    assert_eq!((first, second), (ms(300), ms(600)));
}

#[tokio::test(start_paused = true)]
async fn a_seed_repeats_the_random_delays() {
    async fn delays(seed: u64, dropped: bool) -> Vec<Duration> {
        let simulator = start(two_units()).await;
        let one = simulator.unit(ONE).unwrap();
        one.add_fault(Fault::random_delay(ms(100), ms(110), seed))
            .unwrap();
        // A request that is dropped takes none of them.
        one.add_fault(Fault::silence().on_function(FunctionCode::ReadCoils))
            .unwrap();
        let client = client(&simulator);
        let mut delays = Vec::new();
        for index in 0..100 {
            if index == 50 && dropped {
                assert!(timed_out(client.read_coils(ONE, 0, 1).await));
            }
            delays.push(timed(first_register(&client, ONE)).await.0);
        }
        delays
    }

    let first = delays(7, true).await;
    // SplitMix64 with this seed, so that another version of the simulator repeats it too.
    assert_eq!(first[..5], [102, 100, 100, 100, 107].map(ms));
    assert_eq!(delays(7, false).await, first);
    assert_ne!(delays(8, false).await, first);
    // Both ends belong to the range.
    assert_eq!(first.iter().min(), Some(&ms(100)));
    assert_eq!(first.iter().max(), Some(&ms(110)));
    assert!(
        first
            .iter()
            .all(|delay| delay.subsec_nanos() % 1_000_000 == 0)
    );
}

#[tokio::test(start_paused = true)]
async fn an_exception_has_any_code_and_leaves_the_registers_alone() {
    let simulator = start(two_units()).await;
    let client = client(&simulator);
    let two = simulator.unit(TWO).unwrap();
    for code in [1, 2, 3, 4, 5, 6, 8, 0x0A, 0x0B, 0x80].map(ExceptionCode::from_raw) {
        let fault = two.add_fault(Fault::exception(code)).unwrap();
        let result = client.write_single_register(TWO, 0, 99).await;
        assert_eq!(exception(result), code);
        assert_eq!(two.holding_register(0).unwrap(), 11);
        two.remove_fault(fault);
    }
    client.write_single_register(TWO, 0, 99).await.unwrap();
    assert_eq!(two.holding_register(0).unwrap(), 99);

    // It is also the answer to a request that never reaches a store.
    two.add_fault(Fault::exception(ExceptionCode::ServerDeviceBusy))
        .unwrap();
    let mut wire = Wire::new(&simulator);
    for request in [READ_IDENTIFICATION, &[0x07], &[0x03, 0, 0, 0, 0]] {
        let answer = wire.ask(TWO, request).await;
        assert_eq!(answer, Some(vec![request[0] | 0x80, 6]));
    }
}

#[tokio::test(start_paused = true)]
async fn an_exception_can_come_late() {
    let simulator = start(two_units()).await;
    let client = client(&simulator);
    let two = simulator.unit(TWO).unwrap();
    two.add_fault(Fault::delay(ms(250))).unwrap();
    two.add_fault(Fault::exception(ExceptionCode::Acknowledge))
        .unwrap();
    let (time, result) = timed(client.read_holding_registers(TWO, 0, 1)).await;
    assert_eq!(time, ms(250));
    assert_eq!(exception(result), ExceptionCode::Acknowledge);
}

#[tokio::test(start_paused = true)]
async fn a_trigger_is_a_function_an_address_or_both() {
    use FunctionCode::{ReadHoldingRegisters, WriteSingleRegister};
    let simulator = start(two_units()).await;
    let client = client(&simulator);
    let two = simulator.unit(TWO).unwrap();
    let busy = || Fault::exception(ExceptionCode::ServerDeviceBusy);

    two.add_fault(busy().on_function(ReadHoldingRegisters))
        .unwrap();
    let read = client.read_holding_registers(TWO, 0, 1).await;
    assert_eq!(exception(read), ExceptionCode::ServerDeviceBusy);
    client.read_input_registers(TWO, 0, 1).await.unwrap();
    client.write_single_register(TWO, 0, 11).await.unwrap();
    two.clear_faults();

    two.add_fault(busy().on_address(40)).unwrap();
    client.read_holding_registers(TWO, 0, 40).await.unwrap();
    client.read_holding_registers(TWO, 41, 5).await.unwrap();
    for (address, count) in [(0, 41), (40, 1), (30, 20)] {
        let read = client.read_holding_registers(TWO, address, count).await;
        assert_eq!(exception(read), ExceptionCode::ServerDeviceBusy);
    }
    // Either range of 0x17 is enough.
    for (read, write, matches) in [(38, 50, true), (50, 38, true), (41, 41, false)] {
        let result = client
            .read_write_multiple_registers(TWO, read, 3, write, &[1, 2, 3])
            .await;
        if matches {
            assert_eq!(exception(result), ExceptionCode::ServerDeviceBusy);
        } else {
            result.unwrap();
        }
    }
    two.clear_faults();

    two.add_fault(busy().on_function(WriteSingleRegister).on_address(3))
        .unwrap();
    client.read_holding_registers(TWO, 3, 1).await.unwrap();
    client.write_single_register(TWO, 2, 0).await.unwrap();
    let write = client.write_single_register(TWO, 3, 0).await;
    assert_eq!(exception(write), ExceptionCode::ServerDeviceBusy);
}

#[tokio::test(start_paused = true)]
async fn a_fault_acts_from_its_start_until_its_end() {
    let mut config = two_units();
    config.units[1].faults = vec![
        Fault::silence().starting_at(ms(1000)).ending_at(ms(2000)),
        Fault::exception(ExceptionCode::ServerDeviceFailure).starting_at(ms(2000)),
    ];
    let simulator = start(config).await;
    let mut wire = Wire::new(&simulator);
    let nanosecond = Duration::from_nanos(1);
    let answer = Some(vec![0x03, 2, 0, 11]);

    // The Tokio clock counts whole milliseconds, so this is the last one before the start.
    at(&simulator, ms(999)).await;
    assert_eq!(wire.ask(TWO, READ).await, answer);
    at(&simulator, ms(1000)).await;
    wire.send(2, TWO, READ).await;
    wire.send(3, ONE, READ).await;
    assert_eq!(wire.receive().await, Some((3, vec![0x03, 2, 0, 1])));
    at(&simulator, ms(1999)).await;
    wire.send(4, TWO, READ).await;
    wire.send(5, ONE, READ).await;
    assert_eq!(wire.receive().await, Some((5, vec![0x03, 2, 0, 1])));
    at(&simulator, ms(2000)).await;
    assert_eq!(wire.ask(TWO, READ).await, Some(vec![0x83, 4]));
    assert!(simulator.elapsed().unwrap() < ms(2000) + nanosecond);
    assert_eq!(simulator.unit(TWO).unwrap().faults().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_delayed_request_ends_as_it_began() {
    let simulator = start(two_units()).await;
    let client = client(&simulator);
    let two = simulator.unit(TWO).unwrap();
    let delay = two.add_fault(Fault::delay(ms(500))).unwrap();

    let change = async {
        sleep(ms(100)).await;
        two.remove_fault(delay);
        two.set_holding_register(0, 99).unwrap();
        two.add_fault(Fault::silence()).unwrap();
    };
    let ((time, value), ()) = tokio::join!(biased; timed(first_register(&client, TWO)), change);
    assert_eq!((time, value), (ms(500), 11));

    assert!(is_silent(&client, TWO).await);
    two.clear_faults();
    assert_eq!(first_register(&client, TWO).await, 99);
}

#[tokio::test(start_paused = true)]
async fn a_restart_loses_the_answers_that_a_delay_holds_back() {
    const WRITE: &[u8] = &[0x06, 0, 0, 0, 99];
    let mut config = two_units();
    config.units[1].faults = vec![Fault::delay(ms(500))];
    let simulator = start(config).await;
    let two = simulator.unit(TWO).unwrap();
    let mut wire = Wire::new(&simulator);
    let (one, answer) = (Some((2, vec![0x03, 2, 0, 1])), Some((1, WRITE.to_vec())));

    // The write has run. Unit 1 answers behind it, so nothing comes in between.
    let restart = |down, registers| move || two.restart(down, registers).unwrap();
    let cleared = || {
        two.restart(LONG, AfterRestart::Keep).unwrap();
        // This ends the restart, but the answer is lost all the same.
        two.clear_faults();
        two.add_fault(Fault::delay(ms(500))).unwrap();
    };
    let changes: [(&dyn Fn(), u16); 4] = [
        (&restart(ms(1), AfterRestart::Keep), 99),
        (&restart(ms(1000), AfterRestart::Keep), 99),
        (&restart(ms(1), AfterRestart::Initial), 11),
        (&cleared, 99),
    ];
    for (index, (change, value)) in changes.into_iter().enumerate() {
        two.set_holding_register(0, 7).unwrap();
        wire.send(1, TWO, WRITE).await;
        wire.send(2, ONE, READ).await;
        sleep(ms(100)).await;
        change();
        let (time, next) = timed(wire.receive()).await;
        assert_eq!((time, &next), (ms(400), &one), "change {index}");
        assert_eq!(two.holding_register(0).unwrap(), value, "change {index}");
        sleep(ms(600)).await;
        wire.send(1, TWO, WRITE).await;
        assert_eq!(wire.receive().await, answer, "change {index}");
    }
}

#[tokio::test(start_paused = true)]
async fn only_a_restart_while_an_answer_waits_loses_it() {
    // The request arrives at 1000, and its answer is due at 1500.
    for (begin, end, is_answered) in [
        (999, 1000, true),
        (1001, 1002, false),
        (1499, 1500, false),
        // The unit is off at that moment.
        (1500, 1501, false),
        (1501, 1502, true),
    ] {
        let mut config = two_units();
        config.units[1].faults = vec![
            Fault::delay(ms(500)),
            Fault::restart(ms(begin), ms(end), AfterRestart::Keep),
        ];
        let simulator = start(config).await;
        let mut wire = Wire::new(&simulator);
        at(&simulator, ms(1000)).await;
        let (time, answer) = timed(wire.ask(TWO, READ)).await;
        assert_eq!(answer.is_some(), is_answered, "restart at {begin}");
        assert!(!is_answered || time == ms(500), "{time:?}");
    }
}

/// Unit 1 with a value of two registers at 10 and at 12, one of four at 20, and 1, 2 at 30,
/// which is no value. The input registers have a value at 10 and one at the end.
fn with_values(faults: Vec<Fault>) -> SimConfig {
    let mut unit = UnitConfig::new(ONE);
    let mut pairs = WideValues::new(10, 2);
    pairs.count = 2;
    let mut holding = RegisterBlock::new(10, 4, [0x0102, 0x0304, 0x0506, 0x0708]);
    holding.values = vec![pairs];
    let mut long = RegisterBlock::new(20, 4, [0x0102, 0x0304, 0x0506, 0x0708]);
    long.values = vec![WideValues::new(20, 4)];
    unit.registers.holding = vec![holding, long, RegisterBlock::new(30, 2, [1, 2])];
    let mut input = RegisterBlock::new(10, 2, [0x0102, 0x0304]);
    input.values = vec![WideValues::new(10, 2)];
    // A value can have the last address.
    let mut last = RegisterBlock::new(u16::MAX - 1, 2, [0x0102, 0x0304]);
    last.values = vec![WideValues::new(u16::MAX - 1, 2)];
    unit.registers.input = vec![input, last];
    unit.faults = faults;
    SimConfig::device(unit)
}

/// The values of [`with_values`], and the two registers that are none.
async fn values(client: &ModbusClient) -> [Vec<u16>; 5] {
    [
        client.read_holding_registers(ONE, 10, 4).await.unwrap(),
        client.read_holding_registers(ONE, 20, 4).await.unwrap(),
        client.read_holding_registers(ONE, 30, 2).await.unwrap(),
        client.read_input_registers(ONE, 10, 2).await.unwrap(),
        client.read_input_registers(ONE, 65534, 2).await.unwrap(),
    ]
}

fn in_order() -> [Vec<u16>; 5] {
    [
        vec![0x0102, 0x0304, 0x0506, 0x0708],
        vec![0x0102, 0x0304, 0x0506, 0x0708],
        vec![1, 2],
        vec![0x0102, 0x0304],
        vec![0x0102, 0x0304],
    ]
}

fn words_swapped() -> [Vec<u16>; 5] {
    [
        vec![0x0304, 0x0102, 0x0708, 0x0506],
        vec![0x0708, 0x0506, 0x0304, 0x0102],
        vec![1, 2],
        vec![0x0304, 0x0102],
        vec![0x0304, 0x0102],
    ]
}

fn words_and_bytes_swapped() -> [Vec<u16>; 5] {
    [
        vec![0x0403, 0x0201, 0x0807, 0x0605],
        vec![0x0807, 0x0605, 0x0403, 0x0201],
        vec![1, 2],
        vec![0x0403, 0x0201],
        vec![0x0403, 0x0201],
    ]
}

#[tokio::test(start_paused = true)]
async fn the_word_order_changes_the_values_and_nothing_else() {
    let simulator = start(with_values(vec![])).await;
    let client = client(&simulator);
    let one = simulator.unit(ONE).unwrap();
    assert_eq!(values(&client).await, in_order());

    let words = one.add_fault(Fault::word_order()).unwrap();
    assert_eq!(values(&client).await, words_swapped());
    one.remove_fault(words);
    assert_eq!(values(&client).await, in_order());

    let bytes = one.add_fault(Fault::word_and_byte_order()).unwrap();
    assert_eq!(values(&client).await, words_and_bytes_swapped());

    // The value that a client writes is in the order that the unit has at that time.
    client
        .write_multiple_registers(ONE, 10, &[0xDDCC, 0xBBAA])
        .await
        .unwrap();
    one.remove_fault(bytes);
    let written = client.read_holding_registers(ONE, 10, 2).await.unwrap();
    assert_eq!(written, [0xAABB, 0xCCDD]);
}

#[tokio::test(start_paused = true)]
async fn the_word_order_changes_at_the_configured_time() {
    let simulator = start(with_values(vec![
        Fault::word_order()
            .starting_at(ms(1000))
            .ending_at(ms(2000)),
        Fault::word_and_byte_order().starting_at(ms(2000)),
    ]))
    .await;
    let client = client(&simulator);
    at(&simulator, ms(999)).await;
    assert_eq!(values(&client).await, in_order());
    at(&simulator, ms(1000)).await;
    assert_eq!(values(&client).await, words_swapped());
    at(&simulator, ms(1999)).await;
    assert_eq!(values(&client).await, words_swapped());
    at(&simulator, ms(2000)).await;
    assert_eq!(values(&client).await, words_and_bytes_swapped());
}

/// This needs no paused clock, because it does not depend on any time. Each request reads 62
/// values, so there is much that could be half done.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_request_sees_half_of_a_new_word_order() {
    const COUNT: u16 = 124;
    let mut unit = UnitConfig::new(ONE);
    let mut block = RegisterBlock::new(0, COUNT, (0..COUNT).collect::<Vec<_>>());
    block.values = vec![WideValues {
        count: COUNT / 2,
        ..WideValues::new(0, 2)
    }];
    unit.registers.holding = vec![block];
    let simulator = start(SimConfig::device(unit)).await;
    let client = client(&simulator);

    let one = simulator.unit(ONE).unwrap().clone();
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let switch = std::thread::spawn(move || {
        while stopped.try_recv() == Err(std::sync::mpsc::TryRecvError::Empty) {
            let id = one.add_fault(Fault::word_order()).unwrap();
            one.remove_fault(id);
        }
    });
    let orders: [Vec<u16>; 2] = [(0..COUNT).collect(), (0..COUNT).map(|it| it ^ 1).collect()];
    let mut seen = [0; 2];
    while seen.contains(&0) || seen.iter().sum::<u32>() < 500 {
        let registers = client.read_holding_registers(ONE, 0, COUNT).await.unwrap();
        let order = orders.iter().position(|order| *order == registers);
        seen[order.unwrap_or_else(|| panic!("half of an order: {registers:?}"))] += 1;
    }
    drop(stop);
    switch.join().unwrap();
}

#[tokio::test(start_paused = true)]
async fn several_registers_are_set_as_a_whole_or_not_at_all() {
    let simulator = start(with_values(vec![])).await;
    let client = client(&simulator);
    let one = simulator.unit(ONE).unwrap();
    one.set_holding_registers(10, &[0xAABB, 0xCCDD]).unwrap();
    one.set_input_registers(u16::MAX - 1, &[7, 8]).unwrap();
    let holding = client.read_holding_registers(ONE, 9, 4).await.unwrap();
    assert_eq!(holding, [0, 0xAABB, 0xCCDD, 0x0506]);
    let input = client.read_input_registers(ONE, 65533, 3).await.unwrap();
    assert_eq!(input, [0, 7, 8]);

    let set = [
        SimulatedUnit::set_holding_registers,
        SimulatedUnit::set_input_registers,
    ];
    for set in set {
        let result = set(one, u16::MAX - 1, &[1, 2, 3]);
        assert!(matches!(
            result,
            Err(SimError::Store(StoreError::RangeOutOfRange { .. }))
        ));
    }
    let holding = client.read_holding_registers(ONE, 65534, 2).await.unwrap();
    let input = client.read_input_registers(ONE, 65534, 2).await.unwrap();
    assert_eq!((holding, input), (vec![0, 0], vec![7, 8]));

    // They are in the word order of the moment, and change with it.
    let words = one.add_fault(Fault::word_order()).unwrap();
    one.set_holding_registers(10, &[1, 2]).unwrap();
    let holding = client.read_holding_registers(ONE, 10, 2).await.unwrap();
    assert_eq!(holding, [1, 2]);
    one.remove_fault(words);
    let holding = client.read_holding_registers(ONE, 10, 2).await.unwrap();
    assert_eq!(holding, [2, 1]);
}

/// Like [`no_request_sees_half_of_a_new_word_order`], for a value that a test sets.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_request_sees_half_of_several_registers() {
    const COUNT: u16 = 125;
    let simulator = start(two_units()).await;
    let client = client(&simulator);
    let one = simulator.unit(ONE).unwrap().clone();
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let set = std::thread::spawn(move || {
        for round in (0..1000).cycle() {
            if stopped.try_recv() != Err(std::sync::mpsc::TryRecvError::Empty) {
                break;
            }
            one.set_input_registers(0, &[round; COUNT as usize])
                .unwrap();
        }
    });
    for _ in 0..500 {
        let registers = client.read_input_registers(ONE, 0, COUNT).await.unwrap();
        let first = registers[0];
        assert!(registers.iter().all(|it| *it == first), "{registers:?}");
    }
    drop(stop);
    set.join().unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_restarted_unit_is_silent_and_then_has_its_registers() {
    let simulator = start(two_units()).await;
    let client = client(&simulator);
    let two = simulator.unit(TWO).unwrap();
    for (after, value) in [(AfterRestart::Keep, 99), (AfterRestart::Initial, 11)] {
        client.write_single_register(TWO, 0, 99).await.unwrap();
        two.set_coil(5, true).unwrap();
        two.set_input_register(6, 7).unwrap();
        two.set_discrete_input(8, true).unwrap();

        two.restart(LIMIT + ms(1), after).unwrap();
        assert!(is_silent(&client, TWO).await);
        assert_eq!(first_register(&client, ONE).await, 1);
        sleep(ms(1)).await;
        assert_eq!(first_register(&client, TWO).await, value);
        let kept = after == AfterRestart::Keep;
        assert_eq!(client.read_coils(TWO, 5, 1).await.unwrap(), [kept]);
        let input = client.read_input_registers(TWO, 6, 1).await.unwrap();
        assert_eq!(input, [if kept { 7 } else { 0 }]);
        assert_eq!(
            client.read_discrete_inputs(TWO, 8, 1).await.unwrap(),
            [kept]
        );
    }
}

#[tokio::test(start_paused = true)]
async fn requests_of_a_restart_get_no_answer_later() {
    let mut config = two_units();
    config.units[1].faults = vec![
        Fault::restart(ms(1000), ms(2000), AfterRestart::Initial),
        // This goes on afterwards, and does not contradict the restart.
        Fault::exception(ExceptionCode::ServerDeviceBusy).on_address(1),
    ];
    let simulator = start(config).await;
    let two = simulator.unit(TWO).unwrap();
    let mut wire = Wire::new(&simulator);
    two.set_holding_register(0, 99).unwrap();

    at(&simulator, ms(999)).await;
    assert_eq!(wire.ask(TWO, READ).await, Some(vec![0x03, 2, 0, 99]));
    at(&simulator, ms(1000)).await;
    wire.send(2, TWO, READ).await;
    wire.send(3, TWO, &[0x03, 0, 1, 0, 1]).await;
    wire.send(4, ONE, READ).await;
    assert_eq!(wire.receive().await, Some((4, vec![0x03, 2, 0, 1])));
    // The test can change the registers of a unit that is off.
    two.set_holding_register(2, 98).unwrap();

    at(&simulator, ms(2000)).await;
    let answer = wire.ask(TWO, &[0x03, 0, 0, 0, 1]).await;
    assert_eq!(answer, Some(vec![0x03, 2, 0, 11]));
    let answer = wire.ask(TWO, &[0x03, 0, 2, 0, 1]).await;
    assert_eq!(answer, Some(vec![0x03, 2, 0, 98]));
    let answer = wire.ask(TWO, &[0x03, 0, 1, 0, 1]).await;
    assert_eq!(answer, Some(vec![0x83, 6]));
    assert_eq!(wire.receive().await, None);
}

#[tokio::test(start_paused = true)]
async fn initial_values_come_back_in_the_new_word_order() {
    let simulator = start(with_values(vec![])).await;
    let client = client(&simulator);
    let one = simulator.unit(ONE).unwrap();
    let words = one.add_fault(Fault::word_order()).unwrap();
    one.set_holding_register(10, 0xFFFF).unwrap();
    one.restart(ms(100), AfterRestart::Initial).unwrap();
    sleep(ms(100)).await;
    assert_eq!(values(&client).await, words_swapped());

    one.restart(ms(100), AfterRestart::Keep).unwrap();
    sleep(ms(100)).await;
    assert_eq!(values(&client).await, words_swapped());
    one.remove_fault(words);
    assert_eq!(values(&client).await, in_order());
}

#[tokio::test(start_paused = true)]
async fn clearing_the_faults_ends_a_restart() {
    let simulator = start(two_units()).await;
    let two = simulator.unit(TWO).unwrap();
    two.restart(LONG, AfterRestart::Keep).unwrap();
    two.clear_faults();
    assert!(two.faults().is_empty());
    assert_eq!(first_register(&client(&simulator), TWO).await, 11);
}

/// The place and the problem that a change is refused with.
fn refused<T: std::fmt::Debug>(result: Result<T, SimError>) -> (String, ConfigProblem) {
    match result {
        Err(SimError::Config(ConfigError { place, problem })) => (place, problem),
        other => panic!("expected a configuration error, and got {other:?}"),
    }
}

fn contradiction(with: &str) -> ConfigProblem {
    let with = with.to_owned();
    ConfigProblem::Contradiction { with }
}

#[tokio::test(start_paused = true)]
async fn a_change_that_contradicts_a_fault_is_refused() {
    let mut config = two_units();
    config.units[1].faults = vec![
        Fault::silence().starting_at(ms(1000)).ending_at(ms(2000)),
        Fault::restart(ms(5000), ms(6000), AfterRestart::Keep),
    ];
    let simulator = start(config).await;
    let two: &SimulatedUnit = simulator.unit(TWO).unwrap();
    let busy = || Fault::exception(ExceptionCode::ServerDeviceBusy);
    let place = |number| format!("unit 2, fault {number}");

    let configured = contradiction("units[1].faults[0]");
    assert_eq!(refused(two.add_fault(busy())), (place(2), configured));
    two.add_fault(busy().ending_at(ms(1000))).unwrap();
    let added = contradiction("unit 2, fault 2");
    let refusal = Fault::exception(ExceptionCode::Acknowledge).ending_at(ms(1));
    assert_eq!(refused(two.add_fault(refusal)), (place(3), added));
    // The next restart comes too early for this one.
    let configured = contradiction("units[1].faults[1]");
    let restart = two.restart(ms(5001), AfterRestart::Keep);
    assert_eq!(refused(restart), (place(3), configured));
    two.restart(ms(100), AfterRestart::Keep).unwrap();

    // Nothing of what was refused is there.
    assert_eq!(two.faults().len(), 4);
    at(&simulator, ms(2000)).await;
    assert_eq!(two.faults().len(), 1);
    // The silence has ended, and with it the contradiction.
    two.add_fault(busy()).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_change_keeps_the_rules_of_the_configuration() {
    let simulator = start(two_units()).await;
    let two = simulator.unit(TWO).unwrap();
    at(&simulator, ms(1000)).await;
    for (fault, problem) in [
        (
            Fault::silence().ending_at(ms(1000)),
            ConfigProblem::AlreadyOver,
        ),
        (
            Fault::silence().starting_at(ms(3000)).ending_at(ms(2000)),
            ConfigProblem::EndBeforeStart,
        ),
        (Fault::word_order(), ConfigProblem::NoValues),
        (
            Fault::random_delay(ms(2), ms(1), 0),
            ConfigProblem::DelayRange,
        ),
    ] {
        let place = String::from("unit 2, fault 0");
        assert_eq!(refused(two.add_fault(fault)), (place, problem));
    }
    assert!(two.faults().is_empty());
}
