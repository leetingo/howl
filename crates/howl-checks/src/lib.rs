//! Architecture checks that run with the workspace's tests. Each module but
//! `source` and `release` holds the tables and tests of its rules.
//! docs/architecture.md gives the layers they enforce. `release` tests the
//! release script's own checks and the committed jars.
#![cfg(test)]

mod behavior;
mod cycles;
mod deps;
mod flows;
mod platform;
mod release;
mod source;
mod tasks;
mod ui;
