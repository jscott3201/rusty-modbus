//! Simulator error types.

use rusty_modbus_server::{ConnectionRefused, ServerError, StoreError};
use rusty_modbus_types::UnitId;

/// Errors that can occur during simulator operations.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SimError {
    /// The text is not JSON, or has a field or value that the configuration does not know.
    /// This is the message of the parser, with the line and the column.
    #[error("config parse error: {0}")]
    ConfigParse(String),

    /// The configuration, or a change while the simulator runs, breaks a rule.
    #[error("config error: {0}")]
    Config(#[from] ConfigError),

    /// The simulator has no unit with this id.
    #[error("there is no unit {}", .0.0)]
    UnknownUnit(UnitId),

    /// The simulator has not been started, or has been stopped.
    #[error("the simulator does not run")]
    NotRunning,

    /// The simulator does not take the connection, for example because it restarts.
    #[error("connection refused: {0}")]
    Refused(#[from] ConnectionRefused),

    /// Underlying server error.
    #[error("server error: {0}")]
    Server(#[from] ServerError),

    /// In-memory store setup error.
    #[error("store error: {0}")]
    Store(#[from] StoreError),
}

/// A part of the configuration that breaks a rule.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{place}: {problem}")]
pub struct ConfigError {
    /// Where it is, such as `units[0].registers.holding[1]`. A fault that a test has added
    /// is `unit 1, fault 3`, with the number of its [`FaultId`](crate::FaultId).
    pub place: String,
    /// What is wrong with it.
    pub problem: ConfigProblem,
}

/// What is wrong with a part of the configuration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigProblem {
    /// There is no unit.
    #[error("at least one unit is needed")]
    NoUnits,
    /// A unit cannot have this id.
    #[error("must be 1 to 247 or 255, and is {0}")]
    UnitId(u8),
    /// Another unit has the same id.
    #[error("is also the id of {with}")]
    DuplicateUnit {
        /// The place of the other unit.
        with: String,
    },
    /// No unit has this id.
    #[error("there is no unit {0}")]
    UnknownUnit(u8),
    /// The device itself answers id 255, and another unit has that id.
    #[error("names unit {0}, but a unit with the id 255 is the device itself")]
    NotUnit255(u8),
    /// A text of the device identification does not fit in an answer.
    #[error("has {bytes} bytes, and an answer has room for {longest}")]
    TextTooLong {
        /// The length of the text.
        bytes: usize,
        /// The longest text that fits.
        longest: usize,
    },
    /// A block or a list of values is empty.
    #[error("the count must not be 0")]
    Empty,
    /// A block goes past the last address.
    #[error("{count} addresses from {address} on go past 65535")]
    PastLastAddress {
        /// The first address.
        address: u16,
        /// The number of addresses.
        count: u16,
    },
    /// A block has more initial values than addresses.
    #[error("has {values} initial values for {count} addresses")]
    TooManyInitialValues {
        /// The number of initial values.
        values: usize,
        /// The number of addresses.
        count: u16,
    },
    /// Two blocks of a table, or two values in a block, have an address in common.
    #[error("address {address} also belongs to {with}")]
    Overlap {
        /// The first address in common.
        address: u16,
        /// The place of the other one.
        with: String,
    },
    /// The update mode does not work yet.
    #[error("only the mode `static` is supported")]
    UnsupportedMode,
    /// A lower or upper bound has no meaning for a static block.
    #[error("`min` and `max` of a static block must be 0 and 65535")]
    UnsupportedBounds,
    /// A value has another size than 2 or 4 registers.
    #[error("a value must have 2 or 4 registers, and not {0}")]
    ValueSize(u8),
    /// A value is not, or not as a whole, in the registers of its block.
    #[error("the values go outside the registers of the block")]
    ValueOutsideRegisters,
    /// The word order is to change, but the unit has no values of several registers.
    #[error("the unit has no `values` whose word order could change")]
    NoValues,
    /// The end does not come after the start.
    #[error("the end must come after the start")]
    EndBeforeStart,
    /// The end has passed already.
    #[error("the end has already passed")]
    AlreadyOver,
    /// A restart has no end.
    #[error("a restart needs an end")]
    NoEnd,
    /// The longest delay is shorter than the shortest one.
    #[error("the longest delay is shorter than the shortest one")]
    DelayRange,
    /// The trigger can match no request.
    #[error("no request matches the trigger: {0}")]
    Trigger(&'static str),
    /// The fault takes no trigger.
    #[error("this kind of fault takes no trigger")]
    TriggerNotUsed,
    /// Another fault wants something else at the same time, for the same request.
    #[error("contradicts {with} at the same time")]
    Contradiction {
        /// The place of the other one.
        with: String,
    },
}
