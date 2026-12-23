//! Modbus frame layer — bridges the `no_std` codec to tokio async.
//!
//! Implements `tokio_util::codec::Decoder`/`Encoder` for MBAP (TCP) and RTU framing.
//! The framing itself is in `rusty-modbus-core`. A [`Frame`] holds its PDU as `Bytes`, and
//! `rusty_modbus_codec::decode_response` reads the PDU without a copy.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all, clippy::pedantic)]

pub mod error;
pub mod frame;
pub mod mbap;
#[cfg(feature = "rtu")]
pub mod rtu;
#[cfg(feature = "rtu")]
pub mod rtu_tcp;

pub use error::FrameError;
pub use frame::{Frame, FrameHeader, RtuFrameMeta};
pub use mbap::MbapCodec;
