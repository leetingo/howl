//! The Howl desktop app: NSH views over the shared client core.

mod app;
mod call;
mod chat;
mod column;
mod controls;
mod dock;
mod inbox;
mod invites;
mod kept;
mod layer;
mod lobby;
mod look;
mod parts;
mod picker;
mod rail;
mod server_settings;
mod settings;
mod share;
mod stage;
mod state;
mod tray;
mod viewer;
mod volume;
mod welcome;

pub use app::{App, Config, app, configure, root, use_system_title_bar, window_size};
pub use howl_ui::invite::Invite;
pub use parts::{Symbols, use_login_mark, use_screens, use_symbols};
