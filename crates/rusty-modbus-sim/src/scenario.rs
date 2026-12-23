//! Ready-made units for common kinds of equipment.
//!
//! Each function takes the unit id, so a device can have several of a kind:
//!
//! ```
//! use rusty_modbus_sim::{SimConfig, hvac_controller, power_meter};
//! use rusty_modbus_types::UnitId;
//!
//! let config = SimConfig::device(hvac_controller(UnitId(1)))
//!     .with(power_meter(UnitId(2)))
//!     .with(power_meter(UnitId(3)));
//! ```

use rusty_modbus_types::UnitId;

use crate::config::{CoilBlock, RegisterBlock, RegisterConfig, UnitConfig};

/// HVAC controller — typical BAS field device.
///
/// Holding registers: setpoints, PID parameters.
/// Input registers: temperature, humidity, pressure sensors.
/// Coils: fan on/off, damper open/close, valve enable.
#[must_use]
pub fn hvac_controller(id: UnitId) -> UnitConfig {
    UnitConfig {
        vendor_name: String::from("Acme Controls"),
        product_code: String::from("ACM-HVAC-100"),
        revision: String::from("2.1.0"),
        registers: RegisterConfig {
            holding: vec![RegisterBlock::new(
                0,
                10,
                [
                    720, // Setpoint: 72.0°F (×10)
                    680, // Heating setpoint
                    760, // Cooling setpoint
                    50,  // Fan speed %
                    100, // PID P gain (×10)
                    20,  // PID I gain (×10)
                    5,   // PID D gain (×10)
                ],
            )],
            input: vec![RegisterBlock::new(0, 8, [721, 450, 1013])],
            coils: vec![CoilBlock::new(0, 8, [true, false, true])],
            discrete_inputs: vec![],
        },
        ..UnitConfig::new(id)
    }
}

/// Power meter — energy monitoring device.
///
/// Input registers: voltage, current, power, energy counters.
#[must_use]
pub fn power_meter(id: UnitId) -> UnitConfig {
    UnitConfig {
        vendor_name: String::from("PowerCo"),
        product_code: String::from("PM-3000"),
        revision: String::from("1.0.0"),
        registers: RegisterConfig {
            input: vec![RegisterBlock::new(
                0,
                10,
                [
                    2400, // Voltage L1 (×10 = 240.0V)
                    2390, // Voltage L2
                    2410, // Voltage L3
                    150,  // Current L1 (×10 = 15.0A)
                    148,  // Current L2
                    152,  // Current L3
                    3600, // Active power (W)
                    100,  // Power factor (×100 = 1.00)
                ],
            )],
            ..RegisterConfig::default()
        },
        ..UnitConfig::new(id)
    }
}

/// Variable frequency drive.
///
/// Holding registers: speed setpoint, accel/decel times.
/// Input registers: actual speed, motor current, bus voltage.
#[must_use]
pub fn vfd_drive(id: UnitId) -> UnitConfig {
    UnitConfig {
        vendor_name: String::from("DriveTech"),
        product_code: String::from("VFD-500"),
        revision: String::from("3.2.1"),
        registers: RegisterConfig {
            holding: vec![RegisterBlock::new(
                0,
                6,
                [
                    1500, // Speed setpoint (RPM)
                    10,   // Accel time (seconds)
                    10,   // Decel time (seconds)
                    0,    // Run command (0=stop, 1=run)
                ],
            )],
            input: vec![RegisterBlock::new(0, 4, [0, 0, 480, 25])],
            coils: vec![CoilBlock::new(0, 4, [])],
            discrete_inputs: vec![CoilBlock::new(0, 4, [true])],
        },
        ..UnitConfig::new(id)
    }
}

/// Generic I/O module — simple 16 coils + 16 registers.
#[must_use]
pub fn generic_io(id: UnitId) -> UnitConfig {
    UnitConfig {
        vendor_name: String::from("Generic"),
        product_code: String::from("IO-16"),
        revision: String::from("1.0.0"),
        registers: RegisterConfig {
            holding: vec![RegisterBlock::new(0, 16, [])],
            input: vec![RegisterBlock::new(0, 16, [])],
            coils: vec![CoilBlock::new(0, 16, [])],
            discrete_inputs: vec![CoilBlock::new(0, 16, [])],
        },
        ..UnitConfig::new(id)
    }
}
