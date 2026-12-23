//! What a device lacks: each platform takes from here only the calls it
//! has no answer of its own for. A device that cannot share says so in
//! what it encodes and picks.

// Each platform uses some of these.
#![allow(dead_code)]

use crate::{Codec, Encoded, Error, Frame, Layout, Pick, ShareNotice, Shareable, Source, Still};

/// Whether `sources` lists what a share may show on this platform. It
/// tells without a list, which on a Mac asks the user for leave to record
/// the screen.
pub const LISTS_SOURCES: bool = false;

/// Nothing for the app's own picker to list: a phone's system picker
/// asks what to share.
pub fn listed() -> Result<Vec<Shareable>, Error> {
    Err(Error::Unsupported)
}

/// No picture of a source before its share: only the app's own picker,
/// on Windows, shows them.
pub fn still(_: &Source) -> Option<Still> {
    None
}

/// No picture of a keyframe, as nothing decodes it.
pub fn still_of(_: &Frame) -> Option<Still> {
    None
}

/// No system picker of what to share.
pub fn pick(done: impl FnOnce(Result<Option<Pick>, Error>) + Send + 'static) {
    done(Err(Error::Unsupported));
}

/// Whether the system shows its own picker of what to share; where it
/// does not, the app lists `sources`.
pub fn picks_screen() -> bool {
    false
}

pub fn cameras() -> usize {
    0
}

pub fn allow_camera(done: impl FnOnce(Result<(), Error>) + Send + 'static) {
    done(Err(Error::Unsupported));
}

pub fn has_encoder(_: Codec) -> bool {
    false
}

pub fn encodes(_: Codec) -> bool {
    false
}

/// Whether the system is too old to share on any device, so an update
/// of it, not of the device, would let this one share.
pub fn system_too_old() -> bool {
    false
}

pub const LAYERS: usize = 1;
pub const MOST_FPS: u32 = 60;

pub struct Encoder(());

impl Encoder {
    pub fn start(
        _: &Source,
        _: Codec,
        _: &Layout,
        _: impl FnMut(Result<Encoded, Error>) + Send + 'static,
    ) -> Result<Self, Error> {
        Err(Error::Unsupported)
    }

    pub fn layers(&self) -> usize {
        LAYERS
    }

    pub fn keyframe(&self, _: u8) {}

    pub fn bitrate(&self, _: u8, _: u32) {}

    pub fn pause(&self, _: u8, _: bool) {}
}

/// Captures a share's sound until dropped.
pub struct Hearing(());

/// Starts capturing the sound `source` plays, as `SOUND_RATE` stereo f32,
/// left and right interleaved, in chunks of any whole number of frames,
/// on a thread of the system's. This app's own sound is left out, so
/// the voices the sharer hears do not go back to the call.
pub fn hear(_: &Source, _: impl FnMut(&[f32]) + Send + 'static) -> Result<Hearing, Error> {
    Err(Error::Unsupported)
}

/// Whether `hear` captures the sound of a window or a screen here.
pub fn hears() -> bool {
    false
}

/// Tells the device what this user shares, on any server, from the moment
/// they ask until the share ends: `goal`. A device that holds a capture
/// across its encoders, as a phone holds the screen the user let it
/// record, holds it while `goal` names it and lets go once it does not.
/// If the system ends that capture first, such as as the screen locks,
/// `stopped` gets why, once, on a thread of the system's. Elsewhere a
/// capture starts and ends with its encoder, so this holds nothing.
pub fn hold(_goal: Option<&Source>, _stopped: impl FnOnce(Error) + Send + 'static) {}

/// Only Android shows a notification while it records the screen.
pub fn set_share_notice(_: ShareNotice<'_>) {}
