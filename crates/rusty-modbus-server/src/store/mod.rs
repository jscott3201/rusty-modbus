//! What holds the data of a unit.

mod access;
mod locked;
pub mod memory;

pub use access::AsyncStore;
pub use locked::Locked;
