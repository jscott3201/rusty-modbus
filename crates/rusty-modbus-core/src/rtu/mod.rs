//! RTU framing.

pub mod assembler;
mod frame;
pub mod length;

pub use frame::{AduError, EncodeError, Frame, check_frame, encode};
