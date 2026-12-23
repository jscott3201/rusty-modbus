//! Modbus framing, RTU timing, client and server cores without I/O.
//!
//! The same code serves firmware and the Tokio crates. It is always `no_std`, never
//! allocates, and has no clock, lock or log call. The host passes in the bytes that
//! arrived and the time, and gets back borrowed frames and small error values.
//!
//! - [`mbap`]: frames of Modbus over TCP and TLS.
//! - [`rtu`]: serial frames, their expected length, the timers of a line, and the
//!   timed [`assembler`](rtu::assembler).
//! - [`server`]: from a request PDU to its answer, with a store of your own.
//! - [`client`]: when a request is sent, which answer belongs to it, and when it has failed.
//! - [`crc`] and [`time`]: what the framing and the assembler are built from.

#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all, clippy::pedantic)]

#[cfg(test)]
extern crate alloc;

pub mod client;
pub mod crc;
pub mod mbap;
pub mod rtu;
pub mod server;
pub mod time;

/// Compiles the examples in the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
