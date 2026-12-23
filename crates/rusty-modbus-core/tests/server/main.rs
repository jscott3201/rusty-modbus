//! The server core as a host uses it. Every expected answer is written by hand from the
//! specification (V1.1b3) or ADR 0013, never calculated with the crate.

mod broadcast;
mod device_id;
mod exceptions;
mod files;
mod functions;
mod host;
mod limits;
mod store;
mod support;
