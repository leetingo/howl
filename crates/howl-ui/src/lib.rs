//! What every Howl app shows and does the same way, whatever its
//! platform: the one door to the core (its state, with a drop repaired at
//! once never shown, and the user's intents), the core's latest state as
//! the apps hold it, the chat drafts, the design tokens, the design's rules
//! over the core's state and its images, the cues and the notifications it
//! makes, the screen sharing rules, the words in Chinese and English and the
//! language the user picks, the icons, the invite link,
//! and the voice and video media entry.

pub mod core;
mod cues;
pub mod drafts;
pub mod feeds;
pub mod files;
#[cfg(any(test, feature = "testing"))]
pub mod fixture;
#[cfg(feature = "testing")]
pub mod flows;
mod grace;
pub mod icons;
pub mod images;
pub mod inbox;
pub mod invite;
pub mod language;
pub mod live;
pub mod media;
pub mod motion;
pub mod notify;
pub mod onboarding;
pub mod scene;
pub mod share;
pub mod stats;
pub mod strings;
pub mod task;
pub mod theme;
pub mod tray;
pub mod update;
pub mod widgets;
