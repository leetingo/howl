//! The Windows entry: the Win32 backend runs the app's window under the
//! system's title bar, over Mica where the system draws it, and a watched
//! share and the preview each show in a screen of the device's, a native
//! view whose visual NSH composes with its own drawing. The app's login
//! item is a value of the `Run` key. The session's last input tells when
//! the device is idle, a watch keeps the display on, and Steam's registry
//! keys tell which game runs.

#[allow(unsafe_code)]
#[path = "win/awake.rs"]
mod awake;
#[allow(unsafe_code)]
#[path = "win/idle.rs"]
mod idle;
#[allow(unsafe_code)]
#[path = "win/login.rs"]
mod login;
#[allow(unsafe_code)]
#[path = "win/os.rs"]
mod os;
#[allow(unsafe_code)]
#[path = "win/registry.rs"]
mod registry;
#[allow(unsafe_code)]
#[path = "win/steam.rs"]
mod steam;

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use howl_ui::media::{DeviceVideo, Mount, Place, Screen, Shows, screen_view};
use howl_ui::update::{
    InstallOutcome, PlatformUpdater, UpdateTarget, dir_writable, set_platform_updater, setup_args,
};
use nsh_core::JsonValue;
use nsh_platform_windows::windows::Win32::Graphics::DirectComposition::{
    IDCompositionDesktopDevice, IDCompositionVisual2,
};
use nsh_platform_windows::{
    ComponentContext, Components, NativeComponent, Placement, set_components,
};

/// The one screen of each of `Shows`, made at start: the decoders feed
/// them from threads of their own, and each time a screen mounts, its
/// view on NSH's UI thread, not this one, puts the screen's visual in.
/// One watch and one preview show at a time, so a screen is never in two
/// places.
static SCREENS: OnceLock<[Screen; 2]> = OnceLock::new();

/// The app's id: its taskbar group, and the name of its `Run` value.
const APP_ID: &str = "Howl.Desktop";

pub fn run() -> std::process::ExitCode {
    use nsh_platform_windows::{AppOptions, AppSource, run_app};
    set_platform_updater(PlatformUpdater {
        target: Some(UpdateTarget::WindowsX64),
        can_install: true,
        proxy: login::system_proxy,
        install: Arc::new(install_exe),
    });
    let mut config = howl_desktop::Config::from_env();
    config.video = Some(Arc::new(video()));
    config.at_login = Box::pin(std::future::ready(login::at_login()));
    howl_desktop::configure(config);
    howl_desktop::use_login_mark(|| login::mark(APP_ID));
    howl_desktop::use_display_hold(awake::hold);
    howl_desktop::use_input_mark(idle::input_mark);
    howl_desktop::use_steam(steam::read);
    set_components(register);
    howl_desktop::use_screens();
    howl_desktop::use_system_title_bar();
    if os::draws_backdrop() {
        howl_desktop::use_system_backdrop();
    }
    let root = howl_desktop::root();
    // Windows has no Info.plist: the runner registers these schemes for
    // the user and passes on a link from the command line, at launch or
    // to the instance that runs.
    let schemes = root.url_schemes_ref().to_vec();
    run_app(
        AppSource::Rust(root),
        AppOptions {
            app_id: APP_ID.to_owned(),
            title: howl_ui::strings::APP_NAME.to_owned(),
            size: howl_desktop::window_size(),
            schemes,
            // A second instance would fail on the data folder the first
            // holds: a later launch, link or not, goes to the first.
            single_instance: true,
            login_item: true,
            ..AppOptions::default()
        },
    )
}

/// Updates the copy that runs, in place. The setup opens instead and asks
/// for a folder where this user cannot write to this one, as one that an
/// administrator filled, and where the copy has another name: the setup
/// replaces a `Howl.exe`, and would install beside this copy, over files
/// of other programs.
fn install_exe(setup: PathBuf) -> Result<InstallOutcome, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let named = exe
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("Howl.exe"));
    let dir = exe.parent().filter(|dir| named && dir_writable(dir));
    let mut command = Command::new(&setup);
    if let Some(dir) = dir {
        command.raw_arg(setup_args(dir));
    }
    command.spawn().map_err(|e| e.to_string())?;
    Ok(match dir {
        Some(_) => InstallOutcome::Quit,
        None => InstallOutcome::HandedOff,
    })
}

/// The device's codecs, with the decoded pictures on the screens.
fn video() -> DeviceVideo {
    let screens = SCREENS.get_or_init(|| Shows::ALL.map(|_| Screen::default()));
    let (shown, cleared) = (
        screens.each_ref().map(Screen::feed),
        screens.each_ref().map(Screen::feed),
    );
    DeviceVideo::new(
        move |shows, picture| shown[shows as usize].show(picture),
        move |shows| cleared[shows as usize].clear(),
    )
    .rewinding(howl_desktop::REWIND)
}

fn register(components: &Components) {
    for shows in Shows::ALL {
        components.register(
            screen_view(shows),
            Rc::new(move |cx| {
                Box::new(Shown {
                    cx,
                    shows,
                    mount: None,
                })
            }),
        );
    }
}

/// A screen's view, as NSH lays it out: the screen's visual, once NSH
/// asks for it, placed where NSH draws the view.
struct Shown {
    cx: ComponentContext,
    shows: Shows,
    mount: Option<Mount>,
}

impl NativeComponent for Shown {
    fn composed(&self) -> bool {
        true
    }

    fn visual(&mut self, device: &IDCompositionDesktopDevice) -> Option<IDCompositionVisual2> {
        // A frame of the window places the view.
        let cx = self.cx.clone();
        let screen = &SCREENS.get()?[self.shows as usize];
        self.mount = screen.mount(device, move || cx.redraw());
        self.mount.as_ref().map(Mount::visual)
    }

    fn placed(&mut self, at: Option<Placement>) {
        let Some(mount) = &mut self.mount else { return };
        mount.place(at.map(|p| Place {
            matrix: [
                p.matrix.M11,
                p.matrix.M12,
                p.matrix.M21,
                p.matrix.M22,
                p.matrix.M31,
                p.matrix.M32,
            ],
            size: p.size,
            clip: [p.clip.left, p.clip.top, p.clip.right, p.clip.bottom],
            radii: p.radii,
            alpha: p.alpha,
        }));
    }

    fn set_prop(&mut self, _: &str, _: Option<&JsonValue>) {}
}

impl Drop for Shown {
    /// While a screen is mounted, NSH draws what lies above its visual
    /// (the call bar, the dock) into a composition layer, not into the
    /// window's swap chain. With the last screen the layer goes, and NSH's
    /// next frames redraw only what changed over a buffer from before:
    /// everything that was in the layer would stay blank. A whole frame
    /// draws it into the swap chain.
    fn drop(&mut self) {
        if self.mount.is_some() {
            self.cx.redraw();
        }
    }
}
