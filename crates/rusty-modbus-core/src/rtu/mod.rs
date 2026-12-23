//! RTU framing: unit identifier, PDU and CRC, with silence between frames.
//!
//! There are two ways to find the end of a frame, and [`check_frame`] checks the CRC
//! after either of them.
//!
//! - A host that sees when each byte arrives uses the [`assembler`], which measures
//!   the silence.
//! - Any other host gets bytes in groups, with no timing. It finds the length from
//!   the function code with [`response_length`] or [`request_length`].
//!
//! A client then asks [`PendingRequest::check_answer`] whether the frame answers its
//! request.

mod answer;
pub mod assembler;
mod frame;
mod length;
mod timing;

pub use answer::AnswerError;
pub use frame::{AduError, EncodeError, Frame, check_frame, encode, encode_in_place};
pub(crate) use length::{AnswerForm, form_length};
pub use length::{LengthError, LengthRule, PendingRequest, request_length, response_length};
pub use timing::{CharacterBits, MAX_CALCULATED_BAUD, Timing, TimingError, character_time};
