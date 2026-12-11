//! The command-line rules that howl-server and the howl-client tool share.

use std::ffi::OsString;
use std::fmt::Display;

pub use lexopt::{Arg, Error};

/// A command line, read by three rules: each option takes its value once,
/// unless it is a list; a value is not empty; and a value given apart is
/// not an option, so a left-out value never takes the next option as its
/// own. `--opt=-x` still gives a value that starts with `-`.
pub struct Args {
    parser: lexopt::Parser,
    lists: &'static [&'static str],
    given: Vec<String>,
}

impl Args {
    /// `args` with the program's name first. `lists` names the options,
    /// as `--name`, that may repeat.
    pub fn new(args: impl IntoIterator<Item = OsString>, lists: &'static [&'static str]) -> Self {
        Self {
            parser: lexopt::Parser::from_iter(args),
            lists,
            given: Vec::new(),
        }
    }

    pub fn next_arg(&mut self) -> Result<Option<Arg<'_>>, Error> {
        let arg = self.parser.next()?;
        if let Some(Arg::Long(name)) = arg {
            let option = format!("--{name}");
            if self.given.contains(&option) && !self.lists.contains(&option.as_str()) {
                return Err(
                    format!("the argument '{option}' cannot be used multiple times").into(),
                );
            }
            self.given.push(option);
        }
        Ok(arg)
    }

    /// The value of the option `next_arg` gave last.
    pub fn value(&mut self) -> Result<OsString, Error> {
        let value = match self.parser.optional_value() {
            Some(value) => value,
            None => {
                let value = self.parser.value()?;
                let bytes = value.as_encoded_bytes();
                if bytes.len() > 1 && bytes[0] == b'-' {
                    return Err(self.missing());
                }
                value
            }
        };
        if value.is_empty() {
            return Err(self.missing());
        }
        Ok(value)
    }

    fn missing(&self) -> Error {
        Error::MissingValue {
            option: self.given.last().cloned(),
        }
    }

    pub fn string(&mut self) -> Result<String, Error> {
        lexopt::ValueExt::string(self.value()?)
    }

    /// The value, as `read` reads it.
    pub fn read<T, E: Display>(
        &mut self,
        read: impl FnOnce(&str) -> Result<T, E>,
    ) -> Result<T, Error> {
        let value = self.string()?;
        read(&value).map_err(|e| {
            let option = self.given.last().map_or("", String::as_str);
            format!("invalid value '{value}' for '{option}': {e}").into()
        })
    }

    /// Whether the command line held `option`, as `--name`.
    pub fn has(&self, option: &str) -> bool {
        self.given.iter().any(|g| g == option)
    }

    /// How many options the command line held.
    pub fn options(&self) -> usize {
        self.given.len()
    }
}
