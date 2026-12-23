//! The units that a server serves behind one address.

use std::collections::BTreeMap;
use std::sync::Arc;

use rusty_modbus_types::{ExceptionCode, UnitId};

use crate::config::DeviceIdentification;

/// One unit: its data, and the texts that describe it.
#[derive(Debug)]
pub struct Unit<S> {
    /// The data of the unit.
    pub store: Arc<S>,
    /// The answer to Read Device Identification (0x2B, type 0x0E).
    pub device_id: DeviceIdentification,
}

impl<S> Unit<S> {
    /// A unit with these data and texts.
    pub fn new(store: Arc<S>, device_id: DeviceIdentification) -> Self {
        Self { store, device_id }
    }
}

impl<S> From<Arc<S>> for Unit<S> {
    /// A unit with the default identification, which names this library.
    fn from(store: Arc<S>) -> Self {
        Self::new(store, DeviceIdentification::default())
    }
}

/// The units that a server serves behind one address, on TCP or TLS.
///
/// | Unit id of a request | What the server does |
/// |---|---|
/// | One that it serves | Runs and answers it |
/// | 0 or 255, if a unit is the device itself | That unit runs and answers it |
/// | Any other | Nothing, or what [`on_unserved`](Self::on_unserved) says |
///
/// The device itself is the one that has the address. A client that talks to no unit behind
/// it uses unit id 255 or 0 (messaging guide V1.0b, §4.4.1.2). A request to unit 0 is not
/// a broadcast here, so it is answered.
///
/// All units have the same type of store. A server that needs different ones has an enum
/// that implements [`AsyncStore`](crate::AsyncStore).
///
/// ```
/// use std::sync::Arc;
///
/// use rusty_modbus_server::{
///     DeviceIdentification, InMemoryStore, StoreConfig, Unit, Units, UnservedUnit,
/// };
/// use rusty_modbus_types::UnitId;
///
/// let store = || Arc::new(InMemoryStore::new(StoreConfig::default()));
///
/// // Two meters behind a device that has data of its own.
/// let mut meter = DeviceIdentification::default();
/// meter.product_code = String::from("METER");
/// let units = Units::device(UnitId(1), store())
///     .with(UnitId(10), Unit::new(store(), meter.clone()))
///     .with(UnitId(11), Unit::new(store(), meter))
///     .on_unserved(UnservedUnit::TargetFailedToRespond);
///
/// assert_eq!(units.get(UnitId(10)).unwrap().device_id.product_code, "METER");
/// assert!(units.get(UnitId(255)).is_some());
/// assert!(units.get(UnitId(12)).is_none());
/// ```
///
/// A single unit needs none of this. A server takes its store, and it is then unit 1 and
/// the device itself.
#[derive(Debug)]
pub struct Units<S> {
    served: BTreeMap<UnitId, Unit<S>>,
    /// The id of the unit that is the device itself. `served` has it.
    device: Option<UnitId>,
    pub(crate) unserved: UnservedUnit,
}

impl<S> Units<S> {
    /// No units yet, and none of them is the device itself. Unit ids 0 and 255 are then
    /// like any other.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            served: BTreeMap::new(),
            device: None,
            unserved: UnservedUnit::Ignore,
        }
    }

    /// One unit, which is also the device itself.
    #[must_use]
    pub fn device(id: UnitId, unit: impl Into<Unit<S>>) -> Self {
        Self {
            device: Some(id),
            ..Self::new().with(id, unit)
        }
    }

    /// Adds a unit, or replaces the one with this id.
    #[must_use]
    pub fn with(mut self, id: UnitId, unit: impl Into<Unit<S>>) -> Self {
        self.served.insert(id, unit.into());
        self
    }

    /// Sets what happens to a request for a unit that is not served.
    #[must_use]
    pub const fn on_unserved(mut self, unserved: UnservedUnit) -> Self {
        self.unserved = unserved;
        self
    }

    /// The unit that answers requests with this unit id.
    #[must_use]
    pub fn get(&self, id: UnitId) -> Option<&Unit<S>> {
        self.served.get(&id).or_else(|| match id.0 {
            0 | 255 => self.served.get(&self.device?),
            _ => None,
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.served.is_empty()
    }
}

impl<S> Default for Units<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S> From<Arc<S>> for Units<S> {
    /// Unit 1, which is also the device itself, with the default identification.
    fn from(store: Arc<S>) -> Self {
        Self::device(UnitId(1), store)
    }
}

/// What a server does with a request for a unit that it does not serve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum UnservedUnit {
    /// Nothing. The client waits until its own time limit.
    #[default]
    Ignore,
    /// Answers with exception 0A, as a gateway without a path to the unit.
    PathUnavailable,
    /// Answers with exception 0B, as a gateway whose unit does not respond.
    TargetFailedToRespond,
}

impl UnservedUnit {
    pub(crate) const fn exception(self) -> Option<ExceptionCode> {
        match self {
            Self::Ignore => None,
            Self::PathUnavailable => Some(ExceptionCode::GatewayPathUnavailable),
            Self::TargetFailedToRespond => Some(ExceptionCode::GatewayTargetDeviceFailedToRespond),
        }
    }
}
