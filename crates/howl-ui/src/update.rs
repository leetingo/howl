//! Signed release update checks, verified downloads, and platform install
//! orchestration shared by desktop and mobile apps.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use howl_client::{AvailableUpdate, RELEASES_URL, UpdateTarget};
use howl_client::{
    MANIFEST_URL, UpdateError, VERSION, Version, download_verified, fetch_manifest, log,
    update_public_key,
};
use nsh_core::element::desktop::{quit, restart};
use nsh_core::prelude::*;
use tokio::sync::{mpsc, oneshot};

use crate::language::Word;
use crate::strings;
use crate::task::outlive;

const UPDATES_DIR: &str = "updates";

/// The first silent check lets the app start.
const FIRST_CHECK: Duration = Duration::from_secs(3);
/// An app may run for weeks: this finds a release the same day.
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// The wait after a silent check that failed, as without a network. Each
/// further failure doubles it, up to `LAST_RETRY`: a network that is up
/// may still not reach the release's host.
const RETRY: Duration = Duration::from_secs(60);
const LAST_RETRY: Duration = Duration::from_secs(60 * 60);

/// What the UI thread must do once a platform installer has prepared an update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    /// macOS swapped the bundle and asks NSH to relaunch the new app.
    Restart,
    /// Windows started the setup with `setup_args` and asks this process to
    /// exit cleanly.
    Quit,
    /// Android asks NSH's `open_path` (FilesProvider) to open the APK installer.
    OpenPath(PathBuf),
    /// The system installer/DMG was opened externally; this app keeps running.
    HandedOff,
}

/// Platform-specific update configuration registered before the UI starts.
#[derive(Clone)]
pub struct PlatformUpdater {
    pub target: Option<UpdateTarget>,
    pub can_install: bool,
    pub proxy: fn() -> Option<String>,
    pub install: Arc<dyn Fn(PathBuf) -> Result<InstallOutcome, String> + Send + Sync>,
}

/// The folder of `exe`, the Howl that runs, if the Windows setup can
/// replace it there with no questions. The setup writes a `Howl.exe`: it
/// would put one beside a copy of another name, over files of other
/// programs. In a drive's root it writes nothing, as NSIS refuses that
/// folder unless a script allows it.
pub fn replaceable(exe: &Path) -> Option<&Path> {
    let named = exe
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("Howl.exe"));
    exe.parent().filter(|dir| named && dir.parent().is_some())
}

/// The rest of the command line that makes the Windows setup replace the
/// Howl in `dir`, installed or portable, and open it again. NSIS takes all
/// that follows `/D=` as the folder, so it comes last and unquoted, its
/// spaces included.
pub fn setup_args(dir: &Path) -> OsString {
    let mut args = OsString::from("/S /RELAUNCH /D=");
    args.push(dir);
    args
}

/// Whether this user may put a file in `dir`: only a write tells.
pub fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".howl-write-probe-{}", std::process::id()));
    let made = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe);
    if made.is_ok() {
        let _ = fs::remove_file(&probe);
    }
    made.is_ok()
}

/// Local HTTP override for end-to-end tests.
#[doc(hidden)]
#[derive(Clone)]
pub struct TestSource {
    pub url: String,
    pub pubkey: [u8; 32],
    pub allow_local_http: bool,
}

static PLATFORM: Mutex<Option<PlatformUpdater>> = Mutex::new(None);
static TEST_SOURCE: Mutex<Option<TestSource>> = Mutex::new(None);

/// Registers the platform's updater implementation.
pub fn set_platform_updater(updater: PlatformUpdater) {
    *PLATFORM.lock().unwrap_or_else(|e| e.into_inner()) = Some(updater);
}

/// Returns a copy of the registered platform updater, if any.
pub fn platform_updater() -> Option<PlatformUpdater> {
    PLATFORM.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Clears the registered platform updater (for test teardown).
#[doc(hidden)]
pub fn clear_platform_updater() {
    *PLATFORM.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Overrides manifest URL and verification key for integration tests.
#[doc(hidden)]
pub fn set_test_source(source: Option<TestSource>) {
    *TEST_SOURCE.lock().unwrap_or_else(|e| e.into_inner()) = source;
}

/// Whether this platform can download and launch updates directly in-app.
pub fn can_self_install() -> bool {
    platform_updater().is_some_and(|p| p.can_install)
}

/// Which stage of an update attempt failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateFailure {
    Network,
    Verify,
    Download,
    Install,
}

impl UpdateFailure {
    pub fn message(self) -> Word {
        match self {
            Self::Network => strings::UPDATE_ERR_NETWORK,
            Self::Verify => strings::UPDATE_ERR_VERIFY,
            Self::Download => strings::UPDATE_ERR_DOWNLOAD,
            Self::Install => strings::UPDATE_ERR_INSTALL,
        }
    }
}

/// Reactive state of update checking and installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    UpToDate,
    Available(AvailableUpdate),
    Downloading {
        version: Version,
        received: u64,
        total: Option<u64>,
    },
    Installing {
        version: Version,
    },
    HandedOff {
        version: Version,
    },
    Failed {
        kind: UpdateFailure,
        notes_url: Option<String>,
    },
}

/// What 软件更新 shows, in the same words and test ids in both apps.
pub struct UpdatePage {
    /// A newer release is there, and the key installs it.
    pub offers: bool,
    pub now: Now,
    /// How the last step went, and whether it failed.
    pub note: Option<(SharedString, bool)>,
    /// A page on the web about it.
    pub link: Option<Link>,
}

pub enum Now {
    /// A step runs.
    Busy(SharedString),
    /// The key that starts the next one, by `Updater::press`.
    Key { label: Word, id: &'static str },
}

pub struct Link {
    pub label: Word,
    pub id: &'static str,
    pub url: String,
}

impl UpdateStatus {
    fn page(self) -> UpdatePage {
        let offers = matches!(self, Self::Available(_));
        let check = Now::Key {
            label: strings::CHECK_UPDATE,
            id: "check-update",
        };
        let (now, note, link) = match self {
            Self::Idle => (check, None, None),
            Self::Checking => (Now::Busy(strings::CHECKING_UPDATE.get().into()), None, None),
            Self::UpToDate => (check, Some((strings::UP_TO_DATE.get().into(), false)), None),
            Self::Available(u) => (
                Now::Key {
                    label: if can_self_install() {
                        strings::UPDATE_NOW
                    } else {
                        strings::DOWNLOAD_UPDATE
                    },
                    id: "install-update",
                },
                Some((strings::update_available(u.version).into(), false)),
                Some(Link {
                    label: strings::RELEASE_NOTES,
                    id: "update-notes",
                    url: u.notes_url,
                }),
            ),
            Self::Downloading {
                received, total, ..
            } => (
                Now::Busy(strings::downloading_update(received, total).into()),
                None,
                None,
            ),
            Self::Installing { .. } => (
                Now::Busy(strings::INSTALLING_UPDATE.get().into()),
                None,
                None,
            ),
            Self::HandedOff { .. } => (
                check,
                Some((strings::INSTALLER_OPENED.get().into(), false)),
                None,
            ),
            Self::Failed { kind, notes_url } => (
                check,
                Some((kind.message().get().into(), true)),
                notes_url.map(|url| Link {
                    label: strings::OPEN_RELEASE_PAGE,
                    id: "update-release-page",
                    url,
                }),
            ),
        };
        UpdatePage {
            offers,
            now,
            note,
            link,
        }
    }
}

impl Link {
    pub fn open(&self) {
        let url = self.url.clone();
        outlive(async move {
            let _ = open_url(url).await;
        });
    }
}

#[derive(Clone, Copy)]
pub struct Updater {
    pub status: Signal<UpdateStatus>,
    pub dismissed: Signal<Option<Version>>,
    dir: Stored<PathBuf>,
}

enum DownloadMsg {
    Progress { received: u64, total: Option<u64> },
    Ready(PathBuf),
    Failed(UpdateFailure),
}

impl Updater {
    /// Creates an updater storing downloaded installers under `data_dir/updates`
    /// and cleans up stale files from earlier runs in the background.
    pub fn new(data_dir: PathBuf) -> Self {
        let updates_dir = data_dir.join(UPDATES_DIR);
        let cleanup_dir = updates_dir.clone();
        std::thread::spawn(move || cleanup_updates_dir(&cleanup_dir));
        Self {
            status: signal(UpdateStatus::Idle),
            dismissed: signal(None),
            dir: stored(updates_dir),
        }
    }

    /// Checks shortly after launch and again while the app runs, when
    /// enabled and supported. Only a found update shows: a failure or no
    /// newer release leaves the status alone.
    pub fn start_silent_check(self, enabled: bool) {
        if !enabled || std::env::var_os("HOWL_NO_UPDATE_CHECK").is_some() {
            return;
        }
        let Some(platform) = platform_updater() else {
            return;
        };
        if platform.target.is_none() {
            return;
        }
        outlive(async move {
            let (mut wait, mut retry) = (FIRST_CHECK, RETRY);
            loop {
                timer(wait).await;
                let Ok(found) = check(platform.clone()).await else {
                    wait = retry;
                    retry = LAST_RETRY.min(retry * 2);
                    continue;
                };
                (wait, retry) = (CHECK_EVERY, RETRY);
                if let Some(avail) = found
                    && !self.busy()
                {
                    self.status.set(UpdateStatus::Available(avail));
                }
            }
        });
    }

    /// Whether a check that the user asked for, or an install, runs.
    fn busy(self) -> bool {
        matches!(
            self.status.get_untracked(),
            UpdateStatus::Checking
                | UpdateStatus::Downloading { .. }
                | UpdateStatus::Installing { .. }
        )
    }

    /// Checks immediately and surfaces the result (`UpToDate`, `Available`, or `Failed`).
    pub fn check_now(self) {
        if self.busy() {
            return;
        }
        let Some(platform) = platform_updater() else {
            self.status.set(UpdateStatus::Failed {
                kind: UpdateFailure::Network,
                notes_url: None,
            });
            return;
        };
        if platform.target.is_none() {
            self.status.set(UpdateStatus::UpToDate);
            return;
        }
        self.status.set(UpdateStatus::Checking);
        outlive(async move {
            match check(platform).await {
                Ok(Some(avail)) => {
                    self.dismissed.set(None);
                    self.status.set(UpdateStatus::Available(avail));
                }
                Ok(None) => self.status.set(UpdateStatus::UpToDate),
                Err(kind) => self.status.set(UpdateStatus::Failed {
                    kind,
                    notes_url: None,
                }),
            }
        });
    }

    /// What 软件更新 shows now.
    pub fn page(self) -> UpdatePage {
        self.status.get().page()
    }

    /// Does what `Now::Key` says.
    pub fn press(self) {
        match self.status.get_untracked() {
            UpdateStatus::Available(u) => self.install(u),
            _ => self.check_now(),
        }
    }

    /// Installs the update, or opens its release notes where the platform
    /// cannot install one itself.
    fn install(self, avail: AvailableUpdate) {
        let Some(platform) = platform_updater().filter(|p| p.can_install) else {
            outlive(async move {
                let _ = open_url(avail.notes_url).await;
            });
            return;
        };

        let version = avail.version;
        let notes_url = avail.notes_url.clone();
        let dest = self.dir.with(|d| d.join(&avail.asset.name));
        let source = current_source();
        self.status.set(UpdateStatus::Downloading {
            version,
            received: 0,
            total: Some(avail.asset.size),
        });

        let (tx, mut rx) = mpsc::unbounded_channel();
        let dl_platform = platform.clone();
        std::thread::spawn(move || {
            let proxy = (dl_platform.proxy)();
            let res = download_verified(
                &avail.asset.url,
                &dest,
                &avail.asset.sha256,
                Some(avail.asset.size),
                proxy.as_deref(),
                source.allow_local_http,
                &mut |received, total| {
                    let _ = tx.send(DownloadMsg::Progress { received, total });
                },
            );
            let _ = tx.send(match res {
                Ok(()) => DownloadMsg::Ready(dest),
                Err(e) => {
                    log(format_args!("howl: the update did not download: {e}"));
                    DownloadMsg::Failed(match e {
                        UpdateError::ChecksumMismatch | UpdateError::InvalidSignature => {
                            UpdateFailure::Verify
                        }
                        _ => UpdateFailure::Download,
                    })
                }
            });
        });

        outlive(async move {
            let mut ready_path = None;
            while let Some(msg) = rx.recv().await {
                match msg {
                    DownloadMsg::Progress { received, total } => {
                        self.status.set(UpdateStatus::Downloading {
                            version,
                            received,
                            total,
                        });
                    }
                    DownloadMsg::Ready(path) => {
                        ready_path = Some(path);
                        break;
                    }
                    DownloadMsg::Failed(kind) => {
                        self.status.set(UpdateStatus::Failed {
                            kind,
                            notes_url: Some(notes_url),
                        });
                        return;
                    }
                }
            }
            let Some(path) = ready_path else {
                self.status.set(UpdateStatus::Failed {
                    kind: UpdateFailure::Download,
                    notes_url: Some(notes_url),
                });
                return;
            };

            self.status.set(UpdateStatus::Installing { version });
            let (itx, irx) = oneshot::channel();
            std::thread::spawn(move || {
                let _ = itx.send((platform.install)(path));
            });
            let done = match irx.await {
                Ok(Ok(InstallOutcome::OpenPath(path))) => open_path(path).await,
                Ok(Ok(InstallOutcome::HandedOff)) => Ok(()),
                Ok(Ok(InstallOutcome::Restart)) => return restart(),
                Ok(Ok(InstallOutcome::Quit)) => return quit(),
                Ok(Err(e)) => Err(e),
                Err(_) => Err("the installer panicked".to_owned()),
            };
            self.status.set(match done {
                Ok(()) => UpdateStatus::HandedOff { version },
                Err(e) => {
                    log(format_args!("howl: the update did not install: {e}"));
                    UpdateStatus::Failed {
                        kind: UpdateFailure::Install,
                        notes_url: Some(notes_url),
                    }
                }
            });
        });
    }

    /// Hides the banner for the currently offered version without clearing settings state.
    pub fn dismiss_banner(self) {
        if let UpdateStatus::Available(u) = self.status.get_untracked() {
            self.dismissed.set(Some(u.version));
        }
    }

    /// Returns the update that should appear in a top-level banner, if not dismissed.
    pub fn banner_update(&self) -> Option<AvailableUpdate> {
        match self.status.get() {
            UpdateStatus::Available(u) if self.dismissed.get() != Some(u.version) => Some(u),
            _ => None,
        }
    }

    /// Version shown next to the update button on the settings summary row.
    pub fn available_version(&self) -> Option<Version> {
        match self.status.get() {
            UpdateStatus::Available(u) => Some(u.version),
            UpdateStatus::Downloading { version, .. }
            | UpdateStatus::Installing { version }
            | UpdateStatus::HandedOff { version, .. } => Some(version),
            _ => None,
        }
    }
}

fn current_source() -> TestSource {
    if let Some(src) = TEST_SOURCE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return src;
    }
    TestSource {
        url: MANIFEST_URL.to_owned(),
        pubkey: update_public_key(),
        allow_local_http: false,
    }
}

async fn check(platform: PlatformUpdater) -> Result<Option<AvailableUpdate>, UpdateFailure> {
    let source = current_source();
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(check_blocking(&platform, &source));
    });
    rx.await.unwrap_or(Err(UpdateFailure::Network))
}

fn check_blocking(
    platform: &PlatformUpdater,
    source: &TestSource,
) -> Result<Option<AvailableUpdate>, UpdateFailure> {
    let Some(target) = platform.target else {
        return Ok(None);
    };
    let proxy = (platform.proxy)();
    let manifest = fetch_manifest(
        &source.url,
        &source.pubkey,
        proxy.as_deref(),
        source.allow_local_http,
    )
    .map_err(classify_check_err)?;
    match manifest.available_for(VERSION, target) {
        Ok(avail) => Ok(avail),
        Err(UpdateError::MissingAsset) => Ok(None),
        Err(e) => Err(classify_check_err(e)),
    }
}

fn classify_check_err(err: UpdateError) -> UpdateFailure {
    match err {
        UpdateError::InvalidSignature | UpdateError::InvalidManifest(_) => UpdateFailure::Verify,
        _ => UpdateFailure::Network,
    }
}

fn cleanup_updates_dir(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let _ = fs::remove_file(entry.path());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NSIS reads quotes around the folder as part of it, and anything
    /// after it too.
    #[test]
    fn the_setup_takes_the_folder_last_and_unquoted() {
        let args = setup_args(Path::new(r"D:\林舟 的工具\My Howl"));
        assert_eq!(args, r"/S /RELAUNCH /D=D:\林舟 的工具\My Howl");
    }

    /// The setup asks for a folder in place of a copy in a drive's root,
    /// or of one with another name.
    #[test]
    fn the_setup_replaces_a_howl_in_a_folder_of_its_own_name_only() {
        let root = Path::new("/");
        assert_eq!(replaceable(&root.join("Howl.exe")), None);
        let dir = root.join("tools");
        assert_eq!(replaceable(&dir.join("howl.EXE")), Some(&*dir));
        assert_eq!(replaceable(&dir.join("Howl 0.1.12.exe")), None);
    }

    #[test]
    fn a_folder_is_writable_only_where_a_file_can_go() {
        let dir = std::env::temp_dir().join(format!("howl-writable-{}", std::process::id()));
        assert!(!dir_writable(&dir), "no such folder");
        fs::create_dir(&dir).unwrap();
        assert!(dir_writable(&dir));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "leaves nothing");
        fs::remove_dir(&dir).unwrap();
    }
}
