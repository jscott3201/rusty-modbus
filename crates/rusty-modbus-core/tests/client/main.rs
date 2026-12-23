//! Tests of the client core with a clock that they set by hand, and no runtime.
//!
//! `tcp`, `rtu` and `rtu_line` go through the rules one by one. `sim_tcp` and `sim_rtu` let
//! a simulated host and a simulated device do things at random.

mod common;
mod rtu;
mod rtu_line;
mod sim;
mod sim_rtu;
mod sim_tcp;
mod tcp;
