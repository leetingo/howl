use std::fmt::Display;
use std::io::Write as _;

/// Writes a line to the log, this process's stderr. The log may be on the
/// full disk that the line tells of, or a pipe whose reader has ended:
/// `eprintln!` panics there, and this goes on without the line.
pub fn log(line: impl Display) {
    let _ = writeln!(std::io::stderr(), "{line}");
}
