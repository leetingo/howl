//! The command-line rules that howl-server, howl-bot and the howl-client
//! tool share.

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

    /// The value, as `read` reads it. An error names no `howl://` link.
    pub fn read<T, E: Display>(
        &mut self,
        read: impl FnOnce(&str) -> Result<T, E>,
    ) -> Result<T, Error> {
        let value = self.string()?;
        read(&value).map_err(|e| {
            let option = self.given.last().map_or("", String::as_str);
            redact(&format!("invalid value '{value}' for '{option}': {e}")).into()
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

/// `text` with each `howl://` link in it cut to `howl://…`: a link may hold
/// an invite's token, and whoever reads a log or a terminal could spend it.
pub fn redact(text: &str) -> String {
    const LINK: &str = "howl://";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(LINK) {
        let link = &rest[at + LINK.len()..];
        let end = link
            .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '<' | '>'))
            .unwrap_or(link.len());
        out.push_str(&rest[..at + LINK.len()]);
        if end > 0 {
            out.push('…');
        }
        rest = &link[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invalid_value_names_no_link() {
        let given = ["howl", "--invite", "howl://bad?i=SYNTHETIC_TOKEN"];
        let mut args = Args::new(given.map(OsString::from), &[]);
        assert!(matches!(args.next_arg(), Ok(Some(Arg::Long("invite")))));
        let e = args
            .read(|_| Err::<(), _>("expected a howl:// link"))
            .unwrap_err();
        assert_eq!(
            e.to_string(),
            "invalid value 'howl://…' for '--invite': expected a howl:// link"
        );
    }

    #[test]
    fn redact_cuts_each_link_to_its_scheme() {
        assert_eq!(
            redact("'howl://h:1/k?i=T' and howl://x?i=U\nhowl:// end"),
            "'howl://…' and howl://…\nhowl:// end"
        );
        assert_eq!(redact("no link"), "no link");
    }
}
