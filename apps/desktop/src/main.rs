//! Runs the app on the platform's backend.

// No console window behind the app window. The app writes nothing to the
// console; a panic message still reaches a redirected stderr (`2> log.txt`).
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
use mac as platform;
#[cfg(target_os = "windows")]
mod win;
#[cfg(target_os = "windows")]
use win as platform;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod other;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use other as platform;

fn main() -> std::process::ExitCode {
    platform::run()
}
