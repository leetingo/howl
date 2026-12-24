//! Runs a plugin, a program in any language that reads JSON lines on
//! stdin and writes JSON lines on stdout, as an extension of a Howl
//! server. README.md holds the plugin API.

#![warn(clippy::print_stderr)]

/// Logs a line on stderr. One that cannot be written is lost: `eprintln!`
/// panics on it, so a full disk under the log would end the bot.
#[macro_export]
macro_rules! log {
    ($($line:tt)*) => {{
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), $($line)*);
    }};
}

pub mod api;
pub mod dev;
pub mod manifest;
mod platform;
pub mod plugin;
pub mod runner;
pub mod state;
