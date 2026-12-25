//! The macOS entry: AppKit runs the app's window, icons are SF Symbols
//! drawn by a native image view NSH lays out like any view, and a watched
//! share and the preview each show in a display layer of the device's,
//! each another native view. The app's login item is `SMAppService`'s.
//! The session's last input tells when the device is idle, and a watch
//! keeps the display on.

#[allow(unsafe_code)]
#[path = "mac/awake.rs"]
mod awake;
#[path = "mac/idle.rs"]
mod idle;
#[allow(unsafe_code)]
#[path = "mac/login.rs"]
mod login;
#[allow(unsafe_code)]
#[path = "mac/reopen.rs"]
pub mod reopen;

use std::cell::OnceCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;

use howl_desktop::{Host, Symbols};
use howl_ui::media::{DeviceVideo, Screen, Shows, screen_view};
use howl_ui::update::{
    InstallOutcome, PlatformUpdater, UpdateTarget, dir_writable, set_platform_updater,
};
use nsh_core::JsonValue;
use nsh_platform_macos::objc2::MainThreadMarker;
use nsh_platform_macos::objc2::rc::Retained;
use nsh_platform_macos::objc2_app_kit::{
    NSAccessibility, NSColor, NSImage, NSImageSymbolConfiguration, NSImageView, NSView,
};
use nsh_platform_macos::objc2_foundation::NSString;
use nsh_platform_macos::{
    AppOptions, AppSource, Components, NativeComponent, run_app, set_components,
};

const SYMBOL_VIEW: &str = "howl/symbol";

thread_local! {
    /// The one view of each screen, by `Shows`, made on the main thread
    /// at start: the decoders feed them from threads of their own, and NSH
    /// asks for a view each time its screen mounts. One watch and one
    /// preview show at a time, so a view is never in two places.
    static SCREENS: OnceCell<[Screen; 2]> = const { OnceCell::new() };
}

pub fn run() -> std::process::ExitCode {
    set_platform_updater(PlatformUpdater {
        target: Some(UpdateTarget::MacosArm64),
        can_install: true,
        proxy: system_proxy,
        install: Arc::new(install_dmg),
    });
    set_components(register);
    let mut config = howl_desktop::Config::from_env(Host {
        title_bar: false,
        backdrop: false,
        screens: true,
        symbols: Some(SYMBOLS),
        // `login::listen` tells a launch at login.
        login_mark: None,
        hold_display: Some(awake::hold),
        input_mark: Some(idle::input_mark),
        // Steam's registry is Windows'.
        steam: None,
    });
    config.video = Some(Arc::new(video()));
    config.at_login = login::listen();
    howl_desktop::configure(config);
    reopen::keep_host_hidden();
    run_app(
        AppSource::Rust(howl_desktop::root()),
        AppOptions {
            title: howl_ui::strings::APP_NAME.to_owned(),
            size: howl_desktop::window_size(),
            login_item: true,
            ..AppOptions::default()
        },
    )
}

/// The device's capture and codecs, with the decoded pictures on the
/// screen views.
fn video() -> DeviceVideo {
    let mtm = MainThreadMarker::new().expect("the app starts on the main thread");
    let screens = Shows::ALL.map(|_| Screen::new(mtm));
    let (shown, cleared) = (
        screens.each_ref().map(Screen::feed),
        screens.each_ref().map(Screen::feed),
    );
    SCREENS.with(|s| {
        let _ = s.set(screens);
    });
    DeviceVideo::new(
        move |shows, picture| shown[shows as usize].show(&picture),
        move |shows| cleared[shows as usize].clear(),
    )
    .rewinding(howl_desktop::REWIND)
}

/// Icons the system has are SF Symbols; the AppKit test draws them so too.
pub const SYMBOLS: Symbols = Symbols {
    view: SYMBOL_VIEW,
    exists,
};

/// Whether macOS has the symbol, so the icon can fall back to its SVG.
fn exists(symbol: &str) -> bool {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(symbol), None)
        .is_some()
}

pub fn register(components: &Components) {
    for shows in Shows::ALL {
        components.register(
            screen_view(shows),
            Rc::new(move |_| {
                let view = SCREENS.with(|s| s.get().map(|s| s[shows as usize].view()));
                Box::new(Shown {
                    view: view.expect("the screens are made before the app runs"),
                })
            }),
        );
    }
    components.register(
        SYMBOL_VIEW,
        Rc::new(|_| {
            let mtm = MainThreadMarker::new().expect("components are made on the main thread");
            let view = NSImageView::new(mtm);
            // The control around the symbol names it; the symbol's own
            // English description stays out of reach, hit tests included.
            view.setAccessibilityElement(false);
            if let Some(cell) = view.cell() {
                cell.setAccessibilityElement(false);
            }
            Box::new(Symbol {
                view,
                name: String::new(),
                size: f64::from(howl_ui::theme::ICON_MD),
            })
        }),
    );
}

/// The screen's view, as NSH lays it out.
struct Shown {
    view: Retained<NSView>,
}

impl NativeComponent for Shown {
    fn view(&self) -> Retained<NSView> {
        self.view.clone()
    }

    fn set_prop(&mut self, _: &str, _: Option<&JsonValue>) {}
}

struct Symbol {
    view: Retained<NSImageView>,
    name: String,
    size: f64,
}

impl Symbol {
    fn show(&self) {
        let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(&self.name),
            None,
        );
        // NSFontWeightMedium's value: reading the AppKit constant is an
        // unsafe extern static, which the workspace forbids. Medium matches
        // the design's 2 pt strokes at these sizes.
        let config = NSImageSymbolConfiguration::configurationWithPointSize_weight(self.size, 0.23);
        self.view.setImage(image.as_deref());
        self.view.setSymbolConfiguration(Some(&config));
    }
}

impl NativeComponent for Symbol {
    fn view(&self) -> Retained<NSView> {
        Retained::into_super(Retained::into_super(self.view.clone()))
    }

    fn set_prop(&mut self, name: &str, value: Option<&JsonValue>) {
        match (name, value) {
            ("name", Some(v)) => {
                self.name = v.as_str().unwrap_or_default().to_owned();
                self.show();
            }
            // The app always sends a number; anything else keeps the last.
            ("size", Some(v)) => {
                let Some(size) = v.as_f64() else { return };
                self.size = size;
                self.show();
            }
            ("color", Some(v)) => {
                let Some(argb) = v.as_u64() else { return };
                let argb = argb as u32;
                let part = |shift: u32| f64::from((argb >> shift) & 0xff) / 255.0;
                let color = NSColor::colorWithSRGBRed_green_blue_alpha(
                    part(16),
                    part(8),
                    part(0),
                    part(24),
                );
                self.view.setContentTintColor(Some(&color));
            }
            _ => {}
        }
    }
}

fn system_proxy() -> Option<String> {
    let out = Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_scutil_proxy(&String::from_utf8_lossy(&out.stdout))
}

fn parse_scutil_proxy(text: &str) -> Option<String> {
    let value = |key: &str| -> Option<String> {
        text.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            (k.trim() == key).then(|| v.trim().to_owned())
        })
    };
    for (enable, host, port) in [
        ("HTTPSEnable", "HTTPSProxy", "HTTPSPort"),
        ("HTTPEnable", "HTTPProxy", "HTTPPort"),
    ] {
        if value(enable).as_deref() == Some("1")
            && let (Some(h), Some(p)) = (value(host), value(port))
            && !h.is_empty()
            && !p.is_empty()
        {
            return Some(format!("http://{h}:{p}"));
        }
    }
    None
}

fn app_bundle(exe: &Path) -> Option<&Path> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app")
        .then_some(bundle)
}

struct MountGuard {
    mount_point: PathBuf,
    mounted: bool,
}

impl Drop for MountGuard {
    fn drop(&mut self) {
        if self.mounted {
            let _ = Command::new("/usr/bin/hdiutil")
                .args(["detach", "-quiet"])
                .arg(&self.mount_point)
                .status();
        }
        let _ = fs::remove_dir_all(&self.mount_point);
    }
}

fn install_dmg(dmg_path: PathBuf) -> Result<InstallOutcome, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let Some(bundle) = app_bundle(&exe).map(Path::to_path_buf) else {
        open_dmg(&dmg_path)?;
        return Ok(InstallOutcome::HandedOff);
    };
    let Some(parent) = bundle.parent() else {
        open_dmg(&dmg_path)?;
        return Ok(InstallOutcome::HandedOff);
    };
    if !dir_writable(parent) {
        open_dmg(&dmg_path)?;
        return Ok(InstallOutcome::HandedOff);
    }

    nsh_core::restart::remember_program();

    let mount_point = std::env::temp_dir().join(format!("howl-update-{}", std::process::id()));
    let _ = fs::remove_dir_all(&mount_point);
    fs::create_dir_all(&mount_point).map_err(|e| e.to_string())?;
    let mut guard = MountGuard {
        mount_point: mount_point.clone(),
        mounted: false,
    };

    let attach = Command::new("/usr/bin/hdiutil")
        .args([
            "attach",
            "-quiet",
            "-nobrowse",
            "-readonly",
            "-noautoopen",
            "-mountpoint",
        ])
        .arg(&mount_point)
        .arg(&dmg_path)
        .status()
        .map_err(|e| e.to_string())?;
    if !attach.success() {
        return Err("hdiutil attach failed".to_owned());
    }
    guard.mounted = true;

    let source_app = mount_point.join("Howl.app");
    if !source_app.is_dir() {
        return Err("mounted disk image missing Howl.app".to_owned());
    }
    let verify = Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict"])
        .arg(&source_app)
        .status()
        .map_err(|e| e.to_string())?;
    if !verify.success() {
        return Err("updated Howl.app failed codesign verification".to_owned());
    }

    let pid = std::process::id();
    let staged = parent.join(format!(".Howl.app.new.{pid}"));
    let backup = parent.join(format!(".Howl.app.old.{pid}"));
    let _ = fs::remove_dir_all(&staged);
    let _ = fs::remove_dir_all(&backup);

    let ditto = Command::new("/usr/bin/ditto")
        .arg(&source_app)
        .arg(&staged)
        .status()
        .map_err(|e| e.to_string())?;
    if !ditto.success() {
        let _ = fs::remove_dir_all(&staged);
        return Err("ditto copy failed".to_owned());
    }
    let _ = Command::new("/usr/bin/xattr")
        .args(["-dr", "com.apple.quarantine"])
        .arg(&staged)
        .status();

    drop(guard);

    if let Err(e) = fs::rename(&bundle, &backup) {
        let _ = fs::remove_dir_all(&staged);
        return Err(e.to_string());
    }
    if let Err(e) = fs::rename(&staged, &bundle) {
        let _ = fs::rename(&backup, &bundle);
        let _ = fs::remove_dir_all(&staged);
        return Err(e.to_string());
    }
    let _ = fs::remove_dir_all(&backup);
    Ok(InstallOutcome::Restart)
}

fn open_dmg(dmg_path: &Path) -> Result<(), String> {
    let status = Command::new("/usr/bin/open")
        .arg(dmg_path)
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err("failed to open dmg".to_owned())
    }
}
