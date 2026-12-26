//! The Howl client core, shared by every app: the connections to any
//! number of servers, their state and every rule that changes it. An app
//! holds a `Client`, sends it `Action`s from any thread, and gets whole
//! blocks of state back as `Update`s in a closure, which forwards them to
//! the app's UI thread, through a channel for example.

// It panics when the line cannot be written; `howl_proto::log` does not.
#![cfg_attr(not(test), deny(clippy::print_stderr))]

mod audio;
mod blobs;
mod cache;
mod chat;
mod client;
mod identity;
mod link;
mod model;
mod platform;
mod prepare;
mod send;
mod share;
mod store;
mod survive;
mod video;
mod view;

pub use audio::Voice;
#[cfg(feature = "cli")]
pub use audio::VoiceControl;
// How a message's text names people, so a front end's mention list
// writes the text the core reads back as the one it picked.
pub use chat::{Person, hears_commands, mention_text, mentions};
pub use client::{Chime, Client, IDENTITY_FILE, Media};
pub use howl_audio::trigger;
pub use howl_audio::{
    CallControl, CallNotice, Choice, MicNotice, on_call_control, set_call_notice,
};
pub use identity::{IdentityError, Imported, MIN_PASSPHRASE, Opened, passphrase_fits};
// Keys as people read and type them, the rules a front end checks
// before it sends, and the clock of the wire's times, so an app needs no
// howl-proto.
pub use howl_proto::update::{
    AvailableUpdate, MANIFEST_URL, Manifest, RELEASES_URL, UpdateError, UpdateTarget,
    download_verified, fetch_manifest, update_public_key,
};
pub use howl_proto::{
    Codec, DEFAULT_PORT, VERSION, Version, dial_addr, fingerprint, hex, host_of, log, now_ms,
    parse_key, valid_name,
};
// The still picture of a moving sticker, for where it does not play, and the
// sides of a JPEG, read without decoding it.
pub use howl_proto::{jpeg_dimensions, webp_still};
// The device's pictures, which a `DeviceVideo` shows, and on Apple
// devices, Android and Windows the views that show them.
pub use howl_video::Picture;
#[cfg(any(target_vendor = "apple", target_os = "android", target_os = "windows"))]
pub use howl_video::Screen;
#[cfg(target_os = "windows")]
pub use howl_video::{Mount, Place};
pub use howl_video::{ShareNotice, set_share_notice};
pub use platform::config_dir;
pub use prepare::{MAX_IMAGE_BYTES, MAX_PIXELS, read_image};
// The text a message sends, so a front end enables its send key as the
// core decides.
pub use send::chat_text;
pub use share::relay_quality;
pub use store::NewerStore;
pub use video::{CanShare, DeviceVideo, Shows, Video};
// What tests build their stand-ins of the devices and their fixtures
// with: never in a product build.
#[cfg(any(test, feature = "testing"))]
pub mod harness;
#[cfg(feature = "testing")]
pub use client::{KeySink, TalkKeys};
#[cfg(any(feature = "testing", feature = "cli"))]
pub use howl_audio::SAMPLE_RATE;
#[cfg(feature = "testing")]
pub use howl_audio::press_call_control;
#[cfg(feature = "testing")]
pub use howl_proto::Codecs;
#[cfg(feature = "testing")]
pub use howl_proto::update::signed_manifest_bytes;
#[cfg(feature = "testing")]
pub use store::STORE_FILE;
#[cfg(feature = "testing")]
pub use video::{
    Captured, Decoding, Encoding, Failed, Heard, LayerFrame, Layout, Made, Picked, Stopped,
    VideoFrame,
};
// The share limit, which `Room::takes_share` applies, and the bounds of
// a set of stickers, a chat message, a chat file and a name, which a front end's words and
// fields hold to.
pub use howl_proto::{MAX_CHAT_CHARS, MAX_FILE, MAX_NAME_CHARS, MAX_SHARES, MAX_STICKERS};
pub use view::*;

// The client is where codec and wire meet: every Opus packet must fit a
// voice datagram and a lane's sound packet, and the voice of a call that
// starts before its channel is known must stay within what a server relays
// for a session in a channel of the default quality.
const _: () = assert!(howl_audio::MAX_PACKET <= howl_proto::MAX_VOICE);
const _: () = assert!(howl_audio::MAX_PACKET <= howl_proto::MAX_SOUND);
const _: () = assert!(
    howl_audio::FRAME as u128 * 1_000_000_000 / howl_audio::SAMPLE_RATE as u128
        >= howl_proto::MIN_VOICE_FRAME.as_nanos()
);
const _: () =
    assert!(howl_audio::DEFAULT_BITRATE as u32 == howl_proto::VoiceQuality::Standard.bitrate());
