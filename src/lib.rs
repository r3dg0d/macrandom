//! macrandom — Linux MAC-address management with NetworkManager awareness.
//!
//! Library surface used by the CLI binary and integration tests.

pub mod classify;
pub mod cli;
pub mod commands;
pub mod config;
pub mod engine;
pub mod error;
pub mod exec;
pub mod iface;
pub mod mac;
pub mod nm;
pub mod output;
pub mod report;
pub mod signal;
pub mod skip;
pub mod state;
pub mod system;

#[cfg(test)]
mod testing;

pub use error::{MacrandomError, Result};
pub use mac::{MacAddress, RandomizeMode};
