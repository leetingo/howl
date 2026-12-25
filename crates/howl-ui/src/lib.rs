//! What every Howl app shows and does the same way, whatever its
//! platform: the one door to the core (its state, with a drop repaired at
//! once never shown, and the user's intents), the core's latest state as
//! the apps hold it, the chat drafts, the message field and its lists, the
//! way to a quoted message, the design tokens, the design's rules
//! over the core's state, its images and its stickers, the cues and the
//! notifications it makes, the screen sharing rules, the words in Chinese
//! and English and the language the user picks, the icons, the network
//! panel's chart, the invite link, and the voice and video media entry.

// It panics when the line cannot be written; `howl_client::log` does not.
#![cfg_attr(not(test), deny(clippy::print_stderr))]

pub mod bot_card;
pub mod composer;
pub mod core;
mod cues;
pub mod drafts;
pub mod drag;
pub mod edit;
pub mod extensions;
pub mod feeds;
pub mod files;
#[cfg(any(test, feature = "testing"))]
pub mod fixture;
#[cfg(feature = "testing")]
pub mod flows;
mod grace;
pub mod icons;
pub mod identity;
pub mod images;
pub mod inbox;
pub mod invite;
pub mod jump;
pub mod language;
pub mod link_chart;
pub mod live;
pub mod media;
pub mod mention;
pub mod motion;
pub mod notify;
pub mod onboarding;
pub mod picker;
pub mod scene;
pub mod share;
pub mod slash;
pub mod stats;
pub mod stickers;
pub mod strings;
pub mod task;
pub mod theme;
pub mod transfer;
pub mod tray;
pub mod trend;
pub mod update;
pub mod widgets;
