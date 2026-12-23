//! The data of a simulator, as a client sees it.

mod common;

use common::{ONE, TWO, client, client_config, ms, timed_out};
use rusty_modbus_client::ModbusClient;
use rusty_modbus_sim::config::RegisterBlock;
use rusty_modbus_sim::{
    AfterRestart, ModbusSimulator, SimConfig, SimError, generic_io, hvac_controller, power_meter,
    vfd_drive,
};
use rusty_modbus_types::UnitId;

const THREE: UnitId = UnitId(3);

async fn start(config: SimConfig) -> ModbusSimulator {
    let mut simulator = ModbusSimulator::from_config(config).unwrap();
    simulator.start().await.unwrap();
    simulator
}

#[tokio::test(start_paused = true)]
async fn a_client_reads_and_writes_all_tables() {
    let simulator = start(SimConfig::device(generic_io(ONE))).await;
    let client = client(&simulator);
    let one = simulator.unit(ONE).unwrap();
    let holding = client.read_holding_registers(ONE, 0, 4).await.unwrap();
    assert_eq!(holding, [0, 0, 0, 0]);

    client
        .write_multiple_registers(ONE, 0, &[0xAA, 0xBB, 0xCC])
        .await
        .unwrap();
    let holding = client.read_holding_registers(ONE, 0, 3).await.unwrap();
    assert_eq!(holding, [0xAA, 0xBB, 0xCC]);
    assert_eq!(one.holding_register(1).unwrap(), 0xBB);

    client.write_single_coil(ONE, 3, true).await.unwrap();
    assert_eq!(client.read_coils(ONE, 2, 2).await.unwrap(), [false, true]);
    assert!(one.coil(3).unwrap());
}

#[tokio::test(start_paused = true)]
async fn a_test_changes_the_data_while_it_runs() {
    let simulator = start(SimConfig::device(generic_io(ONE))).await;
    let client = client(&simulator);
    let one = simulator.unit(ONE).unwrap();
    one.set_holding_register(5, 0x1234).unwrap();
    one.set_input_register(6, 0x5555).unwrap();
    one.set_coil(7, true).unwrap();
    one.set_discrete_input(8, true).unwrap();

    let holding = client.read_holding_registers(ONE, 5, 2).await.unwrap();
    assert_eq!(holding, [0x1234, 0]);
    let input = client.read_input_registers(ONE, 5, 2).await.unwrap();
    assert_eq!(input, [0, 0x5555]);
    assert_eq!(client.read_coils(ONE, 7, 2).await.unwrap(), [true, false]);
    let discrete = client.read_discrete_inputs(ONE, 7, 2).await.unwrap();
    assert_eq!(discrete, [false, true]);
}

#[tokio::test(start_paused = true)]
async fn initial_values_come_from_json_and_the_rest_is_0() {
    let json = r#"{
        "device": 1,
        "units": [{
            "id": 1,
            "registers": {
                "holding": [{ "address": 10, "count": 3, "initial": [4660] }],
                "input": [{ "address": 65535, "count": 1, "initial": [48879] }],
                "coils": [{ "address": 20, "count": 3, "initial": [true] }],
                "discrete_inputs": [{ "address": 30, "count": 2, "initial": [false, true] }]
            }
        }]
    }"#;
    let mut simulator = ModbusSimulator::from_json(json).unwrap();
    simulator.start().await.unwrap();
    let client = client(&simulator);
    let holding = client.read_holding_registers(ONE, 10, 3).await.unwrap();
    assert_eq!(holding, [4660, 0, 0]);
    let input = client.read_input_registers(ONE, u16::MAX, 1).await.unwrap();
    assert_eq!(input, [48879]);
    let coils = client.read_coils(ONE, 20, 3).await.unwrap();
    assert_eq!(coils, [true, false, false]);
    let discrete = client.read_discrete_inputs(ONE, 30, 2).await.unwrap();
    assert_eq!(discrete, [false, true]);
}

#[tokio::test(start_paused = true)]
async fn the_ready_made_units_can_be_combined() {
    let config = SimConfig::device(hvac_controller(ONE))
        .with(power_meter(TWO))
        .with(vfd_drive(THREE));
    let simulator = start(config).await;
    let client = client(&simulator);
    // A setpoint of 72.0 °F, 240.0 V, and a setpoint of 1500 rpm.
    let setpoint = client.read_holding_registers(ONE, 0, 1).await.unwrap();
    assert_eq!(setpoint, [720]);
    let voltage = client.read_input_registers(TWO, 0, 1).await.unwrap();
    assert_eq!(voltage, [2400]);
    let speed = client.read_holding_registers(THREE, 0, 1).await.unwrap();
    assert_eq!(speed, [1500]);
    let coils = client.read_coils(ONE, 0, 3).await.unwrap();
    assert_eq!(coils, [true, false, true]);
    assert!(timed_out(client.read_coils(UnitId(4), 0, 1).await));
}

#[tokio::test(start_paused = true)]
async fn the_last_address_can_have_a_block() {
    let mut unit = generic_io(ONE);
    unit.registers.holding = vec![RegisterBlock::new(u16::MAX, 1, [0xBEEF])];
    let simulator = start(SimConfig::device(unit)).await;
    let client = client(&simulator);
    let last = client.read_holding_registers(ONE, u16::MAX, 1).await;
    assert_eq!(last.unwrap(), [0xBEEF]);
}

#[tokio::test(start_paused = true)]
async fn an_address_that_is_taken_leaves_the_simulator_stopped() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut config = SimConfig::device(generic_io(ONE));
    config.listen_addr = taken.local_addr().unwrap();
    let mut simulator = ModbusSimulator::from_config(config).unwrap();
    assert!(matches!(simulator.start().await, Err(SimError::Server(_))));
    assert_eq!(simulator.elapsed(), None);
    let restart = simulator
        .unit(ONE)
        .unwrap()
        .restart(ms(1), AfterRestart::Keep);
    assert!(matches!(restart, Err(SimError::NotRunning)));
    drop(taken);
    simulator.start().await.unwrap();
    assert_eq!(simulator.elapsed(), Some(ms(0)));
}

/// This one uses real TCP and real time.
#[tokio::test]
async fn a_client_connects_over_tcp() {
    let mut simulator = ModbusSimulator::from_config(SimConfig::device(generic_io(ONE))).unwrap();
    let address = simulator.start().await.unwrap();
    let client = ModbusClient::connect(address, client_config())
        .await
        .unwrap();
    client.write_single_register(ONE, 1, 7).await.unwrap();
    // By default the client asks the device itself, with unit id 255.
    let unit = client_config().unit_id;
    let values = client.read_holding_registers(unit, 0, 2).await.unwrap();
    assert_eq!(values, [0, 7]);
    simulator.stop().await;
}
