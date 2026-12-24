//! Runs a plugin, a program in any language that reads JSON lines on
//! stdin and writes JSON lines on stdout, as an extension of a Howl
//! server. README.md holds the plugin API.

#![warn(clippy::print_stderr)]

/// `howl_proto::log` with the syntax of `eprintln!`.
#[macro_export]
macro_rules! log {
    ($($line:tt)*) => {
        howl_proto::log(format_args!($($line)*))
    };
}

pub mod api;
pub mod dev;
pub mod manifest;
mod platform;
pub mod plugin;
pub mod runner;
pub mod state;
