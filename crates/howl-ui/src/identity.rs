//! 导出身份 and 导入身份 in 个人资料: this user carried to another device in a
//! file sealed with a passphrase. A server lets one device of a user in at
//! a time, so the words say what an import does to the other device.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use howl_client::Imported;
use nsh_core::picker::{FilePickRequest, PickedStatus};
use nsh_core::prelude::*;

use crate::live::{Kept, Live, Shell, core};
use crate::scene::{Answer, Confirm};
use crate::strings;
use crate::task::outlive;
use crate::transfer::{Outcome, Problem, Transfer, import_confirm, passphrase_problem};

/// The largest file the picker reads: an identity file is about a
/// hundred bytes, so anything larger is no identity file.
const MOST_BYTES: u64 = 4096;

impl Live {
    /// 导出身份…: the form that takes the passphrase.
    pub fn start_export(self) {
        self.transfer.set(Transfer::Export { problem: None });
    }

    /// 取消: the form closes, and nothing was written.
    pub fn cancel_transfer(self) {
        self.transfer.set(Transfer::Idle);
    }

    /// 个人资料 goes: a form left open and how the last one ended go with it.
    /// One still at work stays, so its end shows as the page opens again.
    pub fn leave_transfer(self) {
        if self.transfer.with_untracked(|t| *t != Transfer::Working) {
            self.cancel_transfer();
        }
    }

    /// 导出: seals this user's key with `first` once `second` repeats it,
    /// and lets the user keep the file where they choose
    /// (`Shell::keep_file`). The file Howl wrote for that goes after,
    /// unless an app the user chose reads it later: Android says only that
    /// it was shared, and the file stays until the next export or start.
    pub fn export_identity(self, shell: impl Shell, first: &str, second: &str) {
        if let Some(problem) = passphrase_problem(first, second) {
            let problem = Some(problem);
            return self.transfer.set(Transfer::Export { problem });
        }
        let Some((sealing, dir)) =
            core(|c| (c.export_identity(first), c.exported_dir().to_owned()))
        else {
            return;
        };
        self.transfer.set(Transfer::Working);
        outlive(async move {
            let ended = match sealing.await {
                Ok(file) => {
                    let kept = match write_export(&dir, &file) {
                        Ok(path) => shell.keep_file(path).await,
                        Err(_) => Kept::Failed,
                    };
                    if kept != Kept::Shared {
                        let _ = std::fs::remove_dir_all(&dir);
                    }
                    match kept {
                        Kept::Kept => Transfer::Ended(Outcome::Exported),
                        Kept::Shared => Transfer::Ended(Outcome::Shared),
                        Kept::Cancelled => Transfer::Idle,
                        Kept::Failed => Transfer::Ended(Outcome::Failed(Problem::NotSaved)),
                    }
                }
                Err(e) => Transfer::Export {
                    problem: Some(e.into()),
                },
            };
            self.transfer.set(ended);
        });
    }

    /// 导入身份…: the system's picker for the file, then the form for its
    /// passphrase. A cancelled pick changes nothing.
    pub fn pick_identity(self) {
        let picking = pick_files(FilePickRequest::new(false, 1).max_size(MOST_BYTES));
        outlive(async move {
            let Some(file) = picking.await.into_iter().next() else {
                return;
            };
            let problem = (file.status != PickedStatus::Read).then_some(Problem::NotIdentity);
            let file = Arc::new(file.data.bytes().to_vec());
            self.transfer.set(Transfer::Import { file, problem });
        });
    }

    /// 导入: opens the picked file with `passphrase`. A file of the
    /// identity in use ends there; any other replaces this device's
    /// identity once the user confirmed `import_confirm`, which `ask`
    /// shows. A wrong passphrase keeps the file for another try.
    pub fn import_identity<F>(self, passphrase: &str, ask: impl FnOnce(Confirm) -> F + 'static)
    where
        F: Future<Output = Answer> + 'static,
    {
        let Transfer::Import { file, .. } = self.transfer.get_untracked() else {
            return;
        };
        let Some(opening) = core(|c| c.open_identity(file.to_vec(), passphrase)) else {
            return;
        };
        self.transfer.set(Transfer::Working);
        outlive(async move {
            let opened = match opening.await {
                Ok(opened) if opened.same() => {
                    return self.transfer.set(Transfer::Ended(Outcome::Same));
                }
                Ok(opened) => opened,
                Err(e) => {
                    let problem = Some(e.into());
                    return self.transfer.set(Transfer::Import { file, problem });
                }
            };
            if ask(import_confirm()).await != Answer::Action {
                return self.transfer.set(Transfer::Idle);
            }
            let Some(using) = core(|c| c.use_identity(opened)) else {
                return;
            };
            let outcome = match using.await {
                Ok(Imported::Replaced) => Outcome::Imported,
                Ok(Imported::Same) => Outcome::Same,
                Err(e) => Outcome::Failed(e.into()),
            };
            self.transfer.set(Transfer::Ended(outcome));
        });
    }
}

/// Writes `file` in a folder of its own under `dir` and gives its path.
/// The folders of earlier exports go first. A new folder each time, named
/// by the time and the count of this run's exports, means an export never
/// writes over a file that an app may still read.
fn write_export(dir: &Path, file: &[u8]) -> io::Result<PathBuf> {
    static EXPORTS: AtomicU64 = AtomicU64::new(0);
    let _ = std::fs::remove_dir_all(dir);
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let count = EXPORTS.fetch_add(1, Ordering::Relaxed);
    let folder = dir.join(format!("{:x}-{count}", now.unwrap_or_default().as_nanos()));
    std::fs::create_dir_all(&folder)?;
    let path = folder.join(strings::IDENTITY_FILE_NAME.get());
    std::fs::write(&path, file)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each export writes its file at a new path, under the file's name,
    /// and the file of the export before goes.
    #[test]
    fn each_export_takes_a_new_path_and_the_one_before_goes() {
        let exported = std::env::temp_dir().join(format!("howl-exported-{}", std::process::id()));
        let first = write_export(&exported, b"one").unwrap();
        let second = write_export(&exported, b"two").unwrap();
        assert_ne!(first, second);
        assert!(!first.exists());
        assert_eq!(std::fs::read(&second).unwrap(), b"two");
        let name = strings::IDENTITY_FILE_NAME.get();
        assert_eq!(second.file_name().unwrap(), name);
        std::fs::remove_dir_all(&exported).unwrap();
    }
}
