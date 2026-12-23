//! Where 导出身份 or 导入身份 in 个人资料 stands, its words, and the rules of
//! its form.

use std::sync::Arc;

use howl_client::{IdentityError, passphrase_fits};

use crate::scene::Confirm;
use crate::strings;

/// Where moving the identity stands, as 个人资料 shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Transfer {
    #[default]
    Idle,
    /// 导出身份…: the form takes the passphrase twice.
    Export { problem: Option<Problem> },
    /// 导入身份…: a file is picked, and the form takes its passphrase.
    Import {
        file: Arc<Vec<u8>>,
        problem: Option<Problem>,
    },
    /// The core seals or opens the file, about 0.1 s on a desktop and a
    /// few times that on a phone, or the save dialog shows.
    Working,
    /// How the last one ended.
    Ended(Outcome),
}

impl Transfer {
    /// What the form shows under its fields, or 个人资料 under its buttons.
    pub fn line(&self) -> Option<&'static str> {
        match self {
            Transfer::Idle => None,
            Transfer::Export { problem } | Transfer::Import { problem, .. } => {
                problem.map(Problem::line)
            }
            Transfer::Working => Some(strings::IDENTITY_WORKING.get()),
            Transfer::Ended(outcome) => Some(outcome.line()),
        }
    }

    /// The line is a problem, which shows in the error color.
    pub fn failed(&self) -> bool {
        match self {
            Transfer::Export { problem } | Transfer::Import { problem, .. } => problem.is_some(),
            Transfer::Ended(Outcome::Failed(_)) => true,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The file is where the user chose.
    Exported,
    /// The app the user chose has the file to read, and may not have kept
    /// it yet.
    Shared,
    Imported,
    /// The file held the identity this device uses already.
    Same,
    Failed(Problem),
}

impl Outcome {
    fn line(self) -> &'static str {
        match self {
            Outcome::Exported => strings::IDENTITY_EXPORTED.get(),
            Outcome::Shared => strings::IDENTITY_SHARED.get(),
            Outcome::Imported => strings::IDENTITY_IMPORTED.get(),
            Outcome::Same => strings::IDENTITY_SAME.get(),
            Outcome::Failed(problem) => problem.line(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    TooShort,
    Mismatch,
    NotIdentity,
    Newer,
    WrongPassphrase,
    NotSaved,
    NotReplaced,
}

impl Problem {
    fn line(self) -> &'static str {
        match self {
            Problem::TooShort => strings::PASSPHRASE_TOO_SHORT,
            Problem::Mismatch => strings::PASSPHRASE_MISMATCH,
            Problem::NotIdentity => strings::NOT_IDENTITY_FILE,
            Problem::Newer => strings::NEWER_IDENTITY_FILE,
            Problem::WrongPassphrase => strings::WRONG_PASSPHRASE,
            Problem::NotSaved => strings::IDENTITY_NOT_SAVED,
            Problem::NotReplaced => strings::IDENTITY_NOT_REPLACED,
        }
        .get()
    }
}

impl From<IdentityError> for Problem {
    fn from(e: IdentityError) -> Self {
        match e {
            IdentityError::TooShort => Problem::TooShort,
            IdentityError::NotIdentity => Problem::NotIdentity,
            IdentityError::Newer => Problem::Newer,
            IdentityError::WrongPassphrase => Problem::WrongPassphrase,
            IdentityError::NotWritten | IdentityError::Stopped => Problem::NotReplaced,
        }
    }
}

/// Why the two passphrases of the export form cannot seal a file.
pub fn passphrase_problem(first: &str, second: &str) -> Option<Problem> {
    if !passphrase_fits(first) {
        Some(Problem::TooShort)
    } else if first != second {
        Some(Problem::Mismatch)
    } else {
        None
    }
}

/// What the user confirms before an identity file replaces this device's.
pub fn import_confirm() -> Confirm {
    Confirm {
        title: strings::CONFIRM_IMPORT_TITLE.get().into(),
        description: strings::CONFIRM_IMPORT_DESC,
        action: strings::REPLACE_IDENTITY,
        also: None,
        destructive: true,
    }
}

#[cfg(test)]
mod tests {
    use howl_client::MIN_PASSPHRASE;

    use super::*;
    use crate::language::Lang;

    #[test]
    fn the_export_form_needs_a_long_passphrase_typed_twice() {
        assert_eq!(
            passphrase_problem("short", "short"),
            Some(Problem::TooShort)
        );
        assert_eq!(
            passphrase_problem("correct horse", "correct hors"),
            Some(Problem::Mismatch)
        );
        assert_eq!(passphrase_problem("correct horse", "correct horse"), None);
        let least = "密".repeat(MIN_PASSPHRASE);
        assert_eq!(passphrase_problem(&least, &least), None);
        assert_eq!(
            passphrase_problem(&least[3..], &least[3..]),
            Some(Problem::TooShort)
        );
    }

    /// The words name the core's least length.
    #[test]
    fn the_too_short_line_names_the_least_length() {
        let n = MIN_PASSPHRASE.to_string();
        for lang in [Lang::Zh, Lang::En] {
            let line = strings::PASSPHRASE_TOO_SHORT.of(lang);
            assert!(line.contains(&n), "{line}");
        }
    }
}
