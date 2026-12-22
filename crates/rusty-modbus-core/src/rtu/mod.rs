//! RTU framing.

pub mod assembler;
mod frame;
mod length;
mod timing;

pub use frame::{AduError, EncodeError, Frame, check_frame, encode};
pub use length::{LengthError, LengthRule, PendingRequest, request_length, response_length};
pub use timing::{CharacterBits, MAX_CALCULATED_BAUD, Timing, TimingError, character_time};
