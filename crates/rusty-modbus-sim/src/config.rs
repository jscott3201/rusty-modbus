//! The configuration of a simulator, in JSON or in Rust.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use rusty_modbus_server::UnservedUnit;
use rusty_modbus_types::UnitId;
use serde::{Deserialize, Serialize};

use crate::fault::{AfterRestart, Fault, is_zero, millis};
use crate::object;

/// A simulated device: its address, its units and its restarts.
///
/// Times are counted from [`ModbusSimulator::start`](crate::ModbusSimulator::start).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimConfig {
    /// The address to listen on. Port 0, the default, takes a free port of 127.0.0.1.
    #[serde(default = "any_local_port")]
    pub listen_addr: SocketAddr,
    /// The unit that is the device itself. It also answers unit ids 0 and 255. Without one,
    /// these are unknown ids like any other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<UnitId>,
    /// What a request for an unknown unit gets. In JSON this is `ignore`,
    /// `path_unavailable` or `target_failed_to_respond`.
    #[serde(default, with = "unserved")]
    pub unserved: UnservedUnit,
    /// The units.
    #[serde(deserialize_with = "object::list")]
    pub units: Vec<UnitConfig>,
    /// The restarts of the whole device.
    #[serde(
        default,
        deserialize_with = "object::list",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub restarts: Vec<DeviceRestart>,
}

impl SimConfig {
    /// A device with one unit, which is the device itself, on a free port of 127.0.0.1.
    #[must_use]
    pub fn device(unit: UnitConfig) -> Self {
        Self {
            device: Some(unit.id),
            ..Self::default().with(unit)
        }
    }

    /// Adds a unit.
    #[must_use]
    pub fn with(mut self, unit: UnitConfig) -> Self {
        self.units.push(unit);
        self
    }
}

impl Default for SimConfig {
    /// A free port of 127.0.0.1, and no units yet.
    fn default() -> Self {
        Self {
            listen_addr: any_local_port(),
            device: None,
            unserved: UnservedUnit::default(),
            units: Vec::new(),
            restarts: Vec::new(),
        }
    }
}

fn any_local_port() -> SocketAddr {
    (Ipv4Addr::LOCALHOST, 0).into()
}

/// A time in which the whole device is off.
///
/// At the start, all connections close at once. New ones are refused until the end. The
/// device keeps its port in that time. This is not how a device looks that has lost its power:
/// see [`ModbusSimulator::restart`](crate::ModbusSimulator::restart).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceRestart {
    /// When the device goes down. In JSON this is `start_ms`, 0 by default.
    #[serde(
        rename = "start_ms",
        default,
        with = "millis",
        skip_serializing_if = "is_zero"
    )]
    pub start: Duration,
    /// When it is back. In JSON this is `end_ms`.
    #[serde(rename = "end_ms", with = "millis")]
    pub end: Duration,
    /// What happens to the registers of all units.
    #[serde(default)]
    pub registers: AfterRestart,
    /// A text for people. The simulator ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One unit: its id, the texts that describe it, its registers and its faults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnitConfig {
    /// The unit id, 1 to 247, or 255.
    pub id: UnitId,
    /// The vendor name in the device identification (0x2B, type 0x0E). Up to 244 bytes fit in
    /// an answer, also for the next two.
    #[serde(default = "default_vendor")]
    pub vendor_name: String,
    /// The product code in the device identification.
    #[serde(default = "default_product")]
    pub product_code: String,
    /// The revision in the device identification.
    #[serde(default = "default_revision")]
    pub revision: String,
    /// The registers and bits with their initial values. All other addresses hold 0.
    #[serde(default, deserialize_with = "object::one")]
    pub registers: RegisterConfig,
    /// How the unit misbehaves, and when.
    #[serde(
        default,
        deserialize_with = "object::list",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub faults: Vec<Fault>,
    /// A text for people. The simulator ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl UnitConfig {
    /// A unit with the default texts, in which every register is 0.
    #[must_use]
    pub fn new(id: UnitId) -> Self {
        Self {
            id,
            vendor_name: default_vendor(),
            product_code: default_product(),
            revision: default_revision(),
            registers: RegisterConfig::default(),
            faults: Vec::new(),
            note: None,
        }
    }
}

fn default_vendor() -> String {
    String::from("rusty-modbus-sim")
}
fn default_product() -> String {
    String::from("SIM")
}
fn default_revision() -> String {
    String::from(env!("CARGO_PKG_VERSION"))
}

/// The blocks of the four data tables.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterConfig {
    /// Holding register blocks.
    #[serde(
        default,
        deserialize_with = "object::list",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub holding: Vec<RegisterBlock>,
    /// Input register blocks.
    #[serde(
        default,
        deserialize_with = "object::list",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub input: Vec<RegisterBlock>,
    /// Coil blocks.
    #[serde(
        default,
        deserialize_with = "object::list",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub coils: Vec<CoilBlock>,
    /// Discrete input blocks.
    #[serde(
        default,
        deserialize_with = "object::list",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub discrete_inputs: Vec<CoilBlock>,
}

/// A contiguous block of registers with initial values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterBlock {
    /// Starting address.
    pub address: u16,
    /// Number of registers in this block.
    pub count: u16,
    /// Initial values (padded with 0 if shorter than count).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initial: Vec<u16>,
    /// Where the block has values of 2 or 4 registers. Only [`FaultKind::WordOrder`] uses
    /// this.
    ///
    /// [`FaultKind::WordOrder`]: crate::FaultKind::WordOrder
    #[serde(
        default,
        deserialize_with = "object::list",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub values: Vec<WideValues>,
    /// Requested update mode. Only [`UpdateMode::Static`] is currently accepted.
    #[serde(default)]
    pub mode: UpdateMode,
    /// Reserved lower bound. Static blocks must use 0.
    #[serde(default)]
    pub min: u16,
    /// Reserved upper bound. Static blocks must use 65535.
    #[serde(default = "default_max_u16")]
    pub max: u16,
    /// A text for people. The simulator ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl RegisterBlock {
    /// A static block of `count` registers. Those without an initial value are 0.
    #[must_use]
    pub fn new(address: u16, count: u16, initial: impl Into<Vec<u16>>) -> Self {
        Self {
            address,
            count,
            initial: initial.into(),
            values: Vec::new(),
            mode: UpdateMode::Static,
            min: 0,
            max: u16::MAX,
            note: None,
        }
    }
}

fn default_max_u16() -> u16 {
    u16::MAX
}

/// Values of several registers, one after the other in their block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WideValues {
    /// The address of the first register of the first value.
    pub address: u16,
    /// The number of registers of each value, 2 or 4.
    pub registers: u8,
    /// The number of values. Default: 1.
    #[serde(default = "one")]
    pub count: u16,
    /// A text for people. The simulator ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl WideValues {
    /// One value of 2 or 4 registers.
    #[must_use]
    pub const fn new(address: u16, registers: u8) -> Self {
        Self {
            address,
            registers,
            count: 1,
            note: None,
        }
    }
}

fn one() -> u16 {
    1
}

/// A contiguous block of coils/discrete inputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoilBlock {
    /// Starting address.
    pub address: u16,
    /// Number of coils.
    pub count: u16,
    /// Initial values (padded with `false` if shorter).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initial: Vec<bool>,
    /// A text for people. The simulator ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl CoilBlock {
    /// A block of `count` bits. Those without an initial value are off.
    #[must_use]
    pub fn new(address: u16, count: u16, initial: impl Into<Vec<bool>>) -> Self {
        Self {
            address,
            count,
            initial: initial.into(),
            note: None,
        }
    }
}

/// How register values update between reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateMode {
    /// Values do not update automatically.
    #[default]
    Static,
    /// Reserved for future randomized updates; rejected by current validation.
    Random,
    /// Reserved for future incrementing updates; rejected by current validation.
    Increment,
}

/// The saved form of [`UnservedUnit`], which belongs to the server and has none.
mod unserved {
    use rusty_modbus_server::UnservedUnit;
    use serde::{Deserialize, Deserializer, Serialize, Serializer, ser};

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Form {
        Ignore,
        PathUnavailable,
        TargetFailedToRespond,
    }

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "Serde passes a reference"
    )]
    pub(super) fn serialize<S: Serializer>(
        unserved: &UnservedUnit,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match unserved {
            UnservedUnit::Ignore => Form::Ignore,
            UnservedUnit::PathUnavailable => Form::PathUnavailable,
            UnservedUnit::TargetFailedToRespond => Form::TargetFailedToRespond,
            other => {
                let message = format!("{other:?} has no name in the configuration");
                return Err(ser::Error::custom(message));
            }
        }
        .serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<UnservedUnit, D::Error> {
        Ok(match Form::deserialize(deserializer)? {
            Form::Ignore => UnservedUnit::Ignore,
            Form::PathUnavailable => UnservedUnit::PathUnavailable,
            Form::TargetFailedToRespond => UnservedUnit::TargetFailedToRespond,
        })
    }
}
