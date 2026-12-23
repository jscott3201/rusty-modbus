//! Simulator conformance tests.
//!
//! Verifies that pre-built device profiles produce valid Modbus servers
//! and that all data table operations work through the simulator.

use std::time::Duration;

use rusty_modbus_client::{ClientConfig, ModbusClient};
use rusty_modbus_sim::{
    ConfigProblem, ModbusSimulator, SimConfig, SimError, UnitConfig, generic_io, hvac_controller,
    power_meter, vfd_drive,
};
use rusty_modbus_types::UnitId;

async fn start(unit: UnitConfig) -> (ModbusSimulator, ModbusClient) {
    let mut sim = ModbusSimulator::from_config(SimConfig::device(unit)).unwrap();
    let addr = sim.start().await.unwrap();
    let client = ModbusClient::connect(addr, config()).await.unwrap();
    (sim, client)
}

fn config() -> ClientConfig {
    ClientConfig {
        timeout: Duration::from_secs(2),
        ..ClientConfig::default()
    }
}

// ── Pre-built profiles start and respond ──────────────────────────

#[tokio::test]
async fn generic_io_profile_responds() {
    let (mut sim, client) = start(generic_io(UnitId(1))).await;

    // generic_io: 16 holding regs initialized to 0
    let regs = client
        .read_holding_registers(UnitId(1), 0, 16)
        .await
        .unwrap();
    assert_eq!(regs.len(), 16);
    assert!(regs.iter().all(|&r| r == 0));

    sim.stop().await;
}

#[tokio::test]
async fn hvac_controller_profile_has_setpoints() {
    let (mut sim, client) = start(hvac_controller(UnitId(1))).await;

    // hvac_controller: holding[0]=720 (setpoint 72.0°F)
    let regs = client
        .read_holding_registers(UnitId(1), 0, 3)
        .await
        .unwrap();
    assert_eq!(regs[0], 720); // setpoint
    assert_eq!(regs[1], 680); // heating setpoint
    assert_eq!(regs[2], 760); // cooling setpoint

    sim.stop().await;
}

#[tokio::test]
async fn power_meter_profile_has_input_registers() {
    let (mut sim, client) = start(power_meter(UnitId(2))).await;

    // power_meter: input[0]=2400 (240.0V)
    let regs = client.read_input_registers(UnitId(2), 0, 3).await.unwrap();
    assert_eq!(regs[0], 2400); // voltage L1
    assert_eq!(regs[1], 2390); // voltage L2
    assert_eq!(regs[2], 2410); // voltage L3

    sim.stop().await;
}

#[tokio::test]
async fn vfd_drive_profile_has_all_tables() {
    let (mut sim, client) = start(vfd_drive(UnitId(3))).await;

    // vfd_drive: holding: speed setpoint=1500
    let regs = client
        .read_holding_registers(UnitId(3), 0, 1)
        .await
        .unwrap();
    assert_eq!(regs[0], 1500);

    // Coils
    let coils = client.read_coils(UnitId(3), 0, 4).await.unwrap();
    assert_eq!(coils, vec![false, false, false, false]);

    // Discrete inputs
    let di = client.read_discrete_inputs(UnitId(3), 0, 4).await.unwrap();
    assert!(di[0]); // first DI is true per profile

    sim.stop().await;
}

// ── Runtime register updates ──────────────────────────────────────

#[tokio::test]
async fn simulator_runtime_update() {
    let (mut sim, client) = start(generic_io(UnitId(1))).await;

    // Update at runtime
    let unit = sim.unit(UnitId(1)).unwrap();
    unit.set_holding_register(0, 0xBEEF).unwrap();
    unit.set_input_register(0, 0xCAFE).unwrap();
    unit.set_coil(0, true).unwrap();

    let regs = client
        .read_holding_registers(UnitId(1), 0, 1)
        .await
        .unwrap();
    assert_eq!(regs, vec![0xBEEF]);

    let iregs = client.read_input_registers(UnitId(1), 0, 1).await.unwrap();
    assert_eq!(iregs, vec![0xCAFE]);

    let coils = client.read_coils(UnitId(1), 0, 1).await.unwrap();
    assert_eq!(coils, vec![true]);

    sim.stop().await;
}

// ── Write through simulator ───────────────────────────────────────

#[tokio::test]
async fn simulator_write_and_read_back() {
    let (mut sim, client) = start(generic_io(UnitId(1))).await;

    // Write via client, read back
    client
        .write_single_register(UnitId(1), 5, 42)
        .await
        .unwrap();
    let regs = client
        .read_holding_registers(UnitId(1), 5, 1)
        .await
        .unwrap();
    assert_eq!(regs, vec![42]);

    client.write_single_coil(UnitId(1), 3, true).await.unwrap();
    let coils = client.read_coils(UnitId(1), 3, 1).await.unwrap();
    assert_eq!(coils, vec![true]);

    sim.stop().await;
}

#[test]
fn simulator_rejects_unknown_configuration_fields() {
    let error = ModbusSimulator::from_json(
        r#"{ "units": [{ "id": 1, "registers": { "holding": [
            { "address": 0, "count": 1, "typo": true }
        ] } }] }"#,
    )
    .unwrap_err();

    assert!(
        matches!(&error, SimError::ConfigParse(message) if message.contains("unknown field `typo`")),
        "{error}"
    );
}

#[test]
fn simulator_rejects_unimplemented_dynamic_behavior() {
    for mode in ["random", "increment"] {
        let json = format!(
            r#"{{ "units": [{{ "id": 1, "registers": {{ "holding": [
                {{ "address": 0, "count": 1, "mode": "{mode}" }}
            ] }} }}] }}"#
        );
        let error = ModbusSimulator::from_json(&json).unwrap_err();
        assert!(
            matches!(&error, SimError::Config(error) if error.problem == ConfigProblem::UnsupportedMode),
            "{error}"
        );
    }
}
