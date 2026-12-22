//! RTU framing.

pub mod assembler;
mod frame;
pub mod length;
mod timing;

pub use frame::{AduError, EncodeError, Frame, check_frame, encode};
pub use timing::{CharacterBits, MAX_CALCULATED_BAUD, Timing, TimingError, character_time};
