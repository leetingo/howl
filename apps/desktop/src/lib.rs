//! The Howl desktop app: NSH views over the shared client core.

// It panics when the line cannot be written; `howl_ui::core::log` does not.
#![cfg_attr(not(test), deny(clippy::print_stderr))]

mod app;
mod awake;
mod bot_card;
mod call;
mod chat;
mod column;
mod controls;
mod dock;
mod drag;
mod extensions;
mod fullscreen;
mod idle;
mod inbox;
mod invites;
mod kept;
mod layer;
mod lobby;
mod look;
mod network;
mod parts;
mod picker;
mod picture;
mod player;
mod playing;
mod popup;
mod rail;
mod server_settings;
mod settings;
mod share;
mod stage;
mod state;
mod stickers;
mod tray;
mod viewer;
mod volume;
mod welcome;

pub use app::{
    App, AtLogin, Config, REWIND, app, configure, root, use_system_title_bar, window_size,
};
pub use awake::use_display_hold;
pub use howl_ui::invite::Invite;
pub use idle::use_input_mark;
pub use parts::{Symbols, use_login_mark, use_screens, use_symbols, use_system_backdrop};
pub use playing::{Steam, reads_games, use_steam};
pub use popup::{ActionMenu, Popover, ValueMenu};
