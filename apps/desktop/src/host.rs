//! What the system gives the app. The platform entry says it all in one
//! `Host`, what the system lacks too, before the app runs.

use std::any::Any;
use std::cell::Cell;
use std::path::PathBuf;

/// Draws the native symbol a name gives, at a point size, in a color.
#[derive(Clone, Copy)]
pub struct Symbols {
    /// The native component that draws one, by its registered name.
    pub view: &'static str,
    pub exists: fn(&str) -> bool,
}

/// What Steam says of itself on this device now.
#[derive(Clone, Debug, Default)]
pub struct Steam {
    /// A Steam process lives. One that crashed leaves the rest as it was.
    pub alive: bool,
    /// The app Steam runs, or 0. The emulator of a cracked game writes it
    /// too, and Steam sets the high bit for a shortcut the user added.
    pub running_app: u32,
    /// Steam's own mark on that app that it runs, which an emulator lacks.
    pub app_flag: bool,
    /// Where Steam is installed.
    pub dir: PathBuf,
}

/// No `Default`: a new field makes every entry say what its system has.
#[derive(Clone, Copy)]
pub struct Host {
    /// The window keeps the system's title bar; else the rail's top holds
    /// the window's buttons.
    pub title_bar: bool,
    /// The system draws Mica behind a window that asks for it.
    pub backdrop: bool,
    /// A watched share and the preview each show in a native view,
    /// registered as `howl_ui::media::screen_view` names it; else their
    /// places stay empty.
    pub screens: bool,
    /// Without it every icon is the design's SVG.
    pub symbols: Option<Symbols>,
    /// Marks the login item, so a launch at login is told apart. It runs
    /// each time the user turned 开机时启动 on and the system wrote the
    /// item, also one that waits for the user's approval.
    pub login_mark: Option<fn()>,
    /// Keeps the display on until what it returns is dropped, on the same
    /// thread. More than one may be held at once.
    pub hold_display: Option<fn() -> Box<dyn Any>>,
    /// A mark that changes with each key or pointer input and stays the
    /// same while none comes; `None` where the system cannot tell now.
    /// Without it the device never shows as idle.
    pub input_mark: Option<fn() -> Option<u32>>,
    /// Which app Steam runs, read off the UI thread.
    pub steam: Option<fn() -> Steam>,
}

impl Host {
    /// A system that gives nothing, as in a headless test.
    pub const NONE: Host = Host {
        title_bar: false,
        backdrop: false,
        screens: false,
        symbols: None,
        login_mark: None,
        hold_display: None,
        input_mark: None,
        steam: None,
    };
}

thread_local! {
    // Clippy on Android misses the const block.
    #[allow(clippy::missing_const_for_thread_local)]
    static HOST: Cell<Host> = const { Cell::new(Host::NONE) };
}

/// The app that starts on this thread runs on `host`.
pub(crate) fn start(host: Host) {
    HOST.set(host);
}

pub(crate) fn host() -> Host {
    HOST.get()
}
