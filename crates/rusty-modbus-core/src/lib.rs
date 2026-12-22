//! Modbus framing and RTU timing as code that does no I/O.
//!
//! `no_std` always, no allocator required.

#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all, clippy::pedantic)]

#[cfg(test)]
extern crate alloc;

pub mod crc;
pub mod mbap;
pub mod rtu;
pub mod time;
