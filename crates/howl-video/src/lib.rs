//! The device side of screen sharing: what captures a share, the hardware
//! codecs, and the screen that shows a watched share. On macOS that is
//! ScreenCaptureKit, VideoToolbox and an AVSampleBufferDisplayLayer. iOS
//! shares and shows with the same, and its camera too, and shows in
//! picture in picture in the background. Android records the screen with
//! MediaProjection or a camera with Camera2, encodes with AMediaCodec, and
//! decodes with it into the app's TextureView. On Windows it captures with
//! Windows.Graphics.Capture, encodes and decodes with Media Foundation on
//! the GPU, and shows in a DirectComposition swap chain; elsewhere the
//! device shares and shows nothing. A share's sound comes from
//! ScreenCaptureKit on macOS and iOS, from process loopback on Windows,
//! and from playback capture on Android. It owns no sockets.
//!
//! It also encodes WebP, still and moving, the same on every platform.
//!
//! The `measure` feature adds what tests and the command-line client
//! measure a share with: stamped test pictures as a source, and what
//! reads the stamps back. No product build turns it on.

// It panics when the line cannot be written.
#![cfg_attr(not(test), deny(clippy::print_stderr))]

// Each platform uses its own part: only the Apple codecs convert; Android
// and Windows take Annex B as it comes, find the parameter sets, and add
// them to a keyframe that lacks them.
#[cfg_attr(not(test), allow(dead_code))]
mod annexb;
#[cfg(any(
    target_vendor = "apple",
    target_os = "windows",
    target_os = "android",
    test
))]
#[cfg_attr(
    not(any(target_vendor = "apple", target_os = "windows", target_os = "android")),
    allow(dead_code, reason = "only its tests run here")
)]
mod found;
#[cfg_attr(not(test), allow(dead_code))]
mod obu;
#[cfg(any(target_vendor = "apple", target_os = "windows", test))]
#[cfg_attr(
    not(any(target_vendor = "apple", target_os = "windows")),
    allow(dead_code, reason = "only its tests run here")
)]
mod output;
#[cfg(feature = "measure")]
// Only the platforms that share paint test pictures.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
mod stamp;
#[cfg(feature = "measure")]
mod tally;

#[cfg(feature = "measure")]
pub use stamp::Stamp;
#[cfg(feature = "measure")]
pub use tally::{Report, Tally};

#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
mod buffer;
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod camera;
#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
mod capture;
#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
mod decode;
#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
mod display;
#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
mod encode;
#[cfg(any(target_vendor = "apple", target_os = "windows"))]
mod encoder;
#[cfg(all(target_vendor = "apple", feature = "measure"))]
#[allow(unsafe_code)]
mod meter;
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod pip;
#[cfg(any(target_os = "ios", test))]
#[cfg_attr(
    not(target_os = "ios"),
    allow(dead_code, reason = "only its tests run here")
)]
mod shape;
// The iOS simulator's SDK has no ScreenCaptureKit to link.
#[cfg(any(
    all(target_os = "ios", not(target_abi = "sim")),
    all(target_os = "macos", test)
))]
#[allow(unsafe_code)]
mod held;
#[cfg(any(
    all(target_os = "ios", not(target_abi = "sim")),
    all(target_os = "macos", test)
))]
#[allow(unsafe_code)]
mod upright;
#[cfg(all(target_os = "ios", not(target_abi = "sim")))]
pub use held::{Hearing, hear, hold};
#[cfg(all(target_vendor = "apple", not(target_abi = "sim")))]
#[allow(unsafe_code)]
mod screen;
#[cfg(all(target_vendor = "apple", not(target_abi = "sim")))]
#[allow(unsafe_code)]
mod sound;
#[cfg(all(target_vendor = "apple", feature = "measure"))]
#[allow(unsafe_code)]
mod synthetic;
#[cfg(target_vendor = "apple")]
pub use buffer::Picture;
#[cfg(target_os = "ios")]
pub use camera::{allow_camera, cameras};
#[cfg(target_vendor = "apple")]
pub use capture::{LAYERS, MOST_FPS};
#[cfg(target_vendor = "apple")]
pub use decode::{Decoder, decodes};
#[cfg(target_vendor = "apple")]
pub use display::{Screen, Shown};
#[cfg(target_vendor = "apple")]
pub use encode::{encodes, has_encoder};
#[cfg(any(target_vendor = "apple", target_os = "windows"))]
pub use encoder::Encoder;
#[cfg(all(target_vendor = "apple", feature = "measure"))]
pub use meter::Meter;
#[cfg(all(target_os = "macos", feature = "measure"))]
pub use meter::run_window;
#[cfg(target_os = "macos")]
pub use screen::LISTS_SOURCES;
#[cfg(target_os = "macos")]
use screen::listed;
#[cfg(all(target_vendor = "apple", not(target_abi = "sim")))]
pub use screen::{pick, picks_screen};
#[cfg(all(target_vendor = "apple", not(target_abi = "sim")))]
pub use sound::hears;
#[cfg(target_os = "macos")]
pub use sound::{Hearing, hear};

#[cfg(any(target_os = "android", target_os = "windows", test))]
#[cfg_attr(
    target_os = "windows",
    allow(dead_code, reason = "only `seal` runs there")
)]
mod framer;
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
mod mediacodec;
#[cfg(any(target_os = "android", test))]
mod place;
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
mod record;
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
mod surface;
#[cfg(target_os = "android")]
pub use mediacodec::{Decoder, decodes, encodes, has_encoder};
#[cfg(target_os = "android")]
pub use record::{
    Encoder, Hearing, LAYERS, MOST_FPS, allow_camera, cameras, hear, hears, hold, pick,
    picks_screen, set_share_notice,
};
#[cfg(target_os = "android")]
pub use surface::{Picture, Screen};

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod dcomp;
#[cfg(any(target_vendor = "apple", target_os = "windows", test))]
#[cfg_attr(
    not(any(target_vendor = "apple", target_os = "windows")),
    allow(dead_code, reason = "only its tests run here")
)]
mod layers;
#[cfg(any(target_os = "windows", test))]
mod letterbox;
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod loopback;
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod mf;
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod mf_encode;
#[cfg(any(
    target_vendor = "apple",
    target_os = "windows",
    target_os = "android",
    test
))]
mod pace;
#[cfg(any(target_os = "windows", test))]
mod quiet;
mod rate;
#[cfg(any(target_os = "macos", target_os = "windows", test))]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows")),
    allow(dead_code, reason = "only its tests run here")
)]
mod resize;
#[cfg(any(
    target_vendor = "apple",
    target_os = "windows",
    target_os = "android",
    test
))]
mod sink;
#[cfg(any(
    target_vendor = "apple",
    target_os = "windows",
    target_os = "android",
    test
))]
mod size;
mod sps;
#[cfg(all(target_os = "windows", feature = "measure"))]
#[allow(unsafe_code)]
mod synthetic_win;
pub use sps::of_keyframe as keyframe_size;
#[allow(unsafe_code)]
mod webp;
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod wgc;
#[cfg(any(target_os = "windows", test))]
mod wgc_rules;
#[cfg(target_os = "windows")]
pub use dcomp::{Mount, Place, Screen, Shown};
#[cfg(target_os = "windows")]
pub use loopback::{Hearing, hear, hears};
#[cfg(target_os = "windows")]
pub use mf::{Decoder, Picture, decodes};
pub use webp::{MovingWebp, Pictures, WebpFormat, say_alpha, webp};
#[cfg(target_os = "windows")]
use wgc::listed;
#[cfg(target_os = "windows")]
pub use wgc::{LAYERS, LISTS_SOURCES, MOST_FPS, encodes, has_encoder, still, system_too_old};

#[cfg(any(target_vendor = "apple", target_os = "windows", target_os = "android"))]
mod still;
// Apple's decoder converts for itself.
#[cfg(any(target_os = "windows", target_os = "android", test))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod yuv;
#[cfg(any(target_vendor = "apple", target_os = "windows", target_os = "android"))]
pub use still::still_of;

mod none;
#[cfg(not(any(target_vendor = "apple", target_os = "android", target_os = "windows")))]
mod unwatched;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub use none::LISTS_SOURCES;
#[cfg(not(any(target_os = "android", all(target_os = "ios", not(target_abi = "sim")))))]
pub use none::hold;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use none::listed;
#[cfg(not(target_os = "android"))]
pub use none::set_share_notice;
#[cfg(not(any(target_vendor = "apple", target_os = "android", target_os = "windows")))]
pub use none::{Encoder, LAYERS, MOST_FPS, encodes, has_encoder, still_of};
#[cfg(not(any(
    all(target_vendor = "apple", not(target_abi = "sim")),
    target_os = "windows",
    target_os = "android"
)))]
pub use none::{Hearing, hear, hears};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use none::{allow_camera, cameras};
#[cfg(not(any(
    all(target_vendor = "apple", not(target_abi = "sim")),
    target_os = "android"
)))]
pub use none::{pick, picks_screen};
#[cfg(not(target_os = "windows"))]
pub use none::{still, system_too_old};
#[cfg(not(any(target_vendor = "apple", target_os = "android", target_os = "windows")))]
pub use unwatched::{Decoder, Picture, decodes};

/// The largest frame a decoder must take whole, in bytes: the most the
/// wire carries in one frame, howl-proto's `MAX_FRAGMENTS` fragments of
/// `MAX_FRAGMENT` bytes. This crate cannot see howl-proto, so howl-client
/// checks the two agree as it builds.
pub const MAX_FRAME: usize = 4096 * 1161;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
    H264,
    H265,
    Av1,
}

/// What a screen shows: the share this device watches, or this device's
/// own share's top layer as it goes out. Each has a screen of its own, so
/// both show at once; one decoder at a time draws on a screen. Android's
/// decoder draws straight into its screen's surface, so it is made for
/// one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shows {
    Watch,
    Preview,
}

impl Shows {
    pub const ALL: [Shows; 2] = [Shows::Watch, Shows::Preview];
}

/// One encoded frame. H.264 and H.265 frames are Annex B: each NAL unit
/// after a 4-byte start code, and a keyframe starts with its parameter
/// sets, so it decodes with nothing before it. An AV1 frame is one
/// temporal unit of OBUs in the low-overhead format (AV1 spec 5.2), each
/// OBU with its size field, and a keyframe's unit carries the sequence
/// header OBU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub codec: Codec,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

/// A frame as a share's encoder makes it: with the layer that made it,
/// the largest 0, and that layer's size in pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encoded {
    pub frame: Frame,
    pub layer: u8,
    pub size: (u32, u32),
}

/// How a share is encoded: its frame rate, its bitrate, and its layers,
/// each the same picture at its own size and rate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// Pictures a second at most.
    pub fps: u32,
    /// What the top layer is given at most, in bits per second; `None`
    /// for what its size and frame rate are given. A lower layer is given
    /// its share of it by its pixels.
    pub bitrate: Option<u32>,
    /// The box each layer is scaled down to fit, the top layer's first;
    /// `None` keeps the source's size. A layer that does not come out
    /// smaller than the one above it is left out, as are those a device
    /// cannot encode at once: at most `LAYERS`.
    pub boxes: Vec<Option<(u32, u32)>>,
}

pub use rate::{LEAST_BITRATE, ceiling};

/// The rate of a share's sound, in frames per second.
pub const SOUND_RATE: u32 = 48_000;

/// What a share shows, and where its sound comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// A window, by its window server number.
    Window(u32),
    /// A whole display, by the number `sources` lists it with, which stays
    /// while it stays attached; a phone's own screen, by its pick's
    /// number.
    Screen(u32),
    Camera(Lens),
    /// Moving test pictures, each stamped with its number and time.
    #[cfg(feature = "measure")]
    Synthetic {
        width: u32,
        height: u32,
        fps: u32,
    },
}

/// A phone's camera.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lens {
    Front,
    Back,
}

/// The size in pixels a phone's camera shares at: 720p, upright.
pub const CAMERA_SIZE: (u32, u32) = (720, 1280);

/// The size of an Android camera's share as the phone is held: upright
/// in portrait, on its side in landscape. When the phone turns from one
/// to the other, the encoder ends with `Error::Turned`. An iPhone's
/// camera shares at the size of its pictures.
pub fn camera_size(portrait: bool) -> (u32, u32) {
    let (short, long) = CAMERA_SIZE;
    if portrait {
        (short, long)
    } else {
        (long, short)
    }
}

/// The words of what the system shows while a share records the screen,
/// as Android's notification: its channel's name and its title.
#[derive(Clone, Copy, Debug)]
pub struct ShareNotice<'a> {
    pub channel: &'a str,
    pub title: &'a str,
}

/// What the user picked in the system's picker, and its size in pixels
/// then, which a share keeps or scales down from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    pub source: Source,
    pub size: (u32, u32),
}

/// A window or display on this device that a share may show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shareable {
    pub source: Source,
    /// The app that shows the window; empty for a display.
    pub app: String,
    /// The window's title, or the display's own name, as `DELL U2720Q`;
    /// empty where it has none.
    pub title: String,
    /// Its size in pixels now, which a share keeps or scales down from.
    pub size: (u32, u32),
    /// The main display; false for a window.
    pub main: bool,
}

/// What a share may show now, each display and then each window, in the
/// order the platform lists them. A Mac may ask the user first to let the
/// app record the screen, and fails with `Error::Permission` until they
/// do. A source with no pixels, as a window
/// the system keeps on screen at 0×0, would share nothing, so it is left
/// out.
pub fn sources() -> Result<Vec<Shareable>, Error> {
    let mut all = listed()?;
    all.retain(|s| s.size.0 > 0 && s.size.1 > 0);
    Ok(all)
}

/// One picture, of a window or a display for the app's picker, or of a
/// share's keyframe: BGRA, rows top to bottom with no padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Still {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Clone, Copy, Debug, thiserror::Error)]
pub enum Error {
    #[error("this device has no hardware for it")]
    Unsupported,
    #[error("no permission to record the screen or use the camera")]
    Permission,
    #[error("no such window or display")]
    NoWindow,
    #[error("the user stopped the capture in the system's controls")]
    Stopped,
    #[error("the system refused: {0}")]
    System(i32),
    /// The decoder needs a keyframe before it can go on.
    #[error("the frame does not decode")]
    BadFrame,
    /// The share starts again, and an encoder started again takes the
    /// source's new size: a phone turned between portrait and landscape, a
    /// shared window was resized, the displays changed under a monitor's
    /// capture, or a PC's GPU was reset.
    #[error("the source or the GPU changed")]
    Turned,
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_camera_share_takes_the_shape_the_phone_is_held_in() {
        assert_eq!(super::camera_size(true), (720, 1280));
        assert_eq!(super::camera_size(false), (1280, 720));
    }
}
