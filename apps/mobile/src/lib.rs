//! The Howl phone app for iPhone and Android: NSH views over the shared
//! client core and the shared design in howl-ui.

// It panics when the line cannot be written; `howl_ui::core::log` does not.
#![cfg_attr(not(test), deny(clippy::print_stderr))]

mod admin;
#[cfg(target_os = "android")]
mod android;
mod app;
mod bot;
mod call;
mod channel;
mod chat;
mod corner;
mod dock;
mod extensions;
mod file;
mod float;
mod gesture;
mod home;
mod inbox;
mod invites;
#[cfg(target_os = "ios")]
mod ios;
mod look;
mod network;
mod parts;
mod platform;
mod preview;
mod rail;
mod seek;
mod server_settings;
mod settings;
mod sheets;
mod state;
mod stats;
mod stickers;
mod viewer;
mod voice;
mod volume;
mod watch;
mod welcome;

pub use app::App;
// nsh's generated hosts find the native components at the crate's root.
#[cfg(target_os = "android")]
pub use android::__nsh_native_components_android;
#[cfg(target_os = "ios")]
pub use ios::__nsh_native_components_ios;
#[doc(hidden)]
pub use platform::{MicAnswer, set_camera_hook, set_mic_hook, set_to_back_hook};
pub use state::{Config, configure};

use nsh_core::prelude::*;

/// The most bytes a watch keeps to go back in: what a phone spares. It
/// holds a minute of a share that sends under about 2 Mbit/s, and about
/// 16 s at the 8 Mbit/s a 1080p60 share is given.
pub const REWIND: usize = 16 << 20;

/// The platform's own on / off switch, which only draws: `parts::toggle`
/// takes its presses.
const SWITCH_VIEW: &str = "howl/switch";

/// iOS 26's interactive Liquid Glass with a symbol on it: `look` keys
/// stand on it.
const GLASS_VIEW: &str = "howl/glass";

/// The system menu of a menu key on iOS (`parts::menu_key`), which opens
/// when the finger lifts.
const MENU_VIEW: &str = "howl/menu";

/// While it is mounted, Android hides its navigation bar until a swipe in
/// from an edge shows it for a while. NSH hides only the status bar.
const NAV_BAR_HIDDEN: &str = "howl/nav-bar-hidden";

/// While it is mounted, the system does not turn the screen off by itself.
const SCREEN_KEPT_ON: &str = "howl/screen-kept-on";

/// While it is mounted, Android's volume keys change the call's volume.
/// Android 9 to 14 would change the media volume: Howl plays the call
/// without the phone's communication mode, which they go by.
const CALL_VOLUME_KEYS: &str = "howl/call-volume-keys";

/// Fills a view `PHONE.hit` high whose drags Android must not take as its
/// back swipe where the view reaches a side of the screen.
const EDGE_SWIPES_KEPT: &str = "howl/edge-swipes-kept";

#[native_module("howl/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
}
