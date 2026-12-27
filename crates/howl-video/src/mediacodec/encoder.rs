//! The Android hardware encoder: AMediaCodec, fed through its input
//! surface, which howl-video.jar's relay draws the screen's or the
//! camera's pictures into on the GPU, so no picture reaches Rust. A
//! keyframe comes only when asked for.

use std::ffi::{CStr, c_char};
use std::ptr::{NonNull, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use ndk_sys::{
    AMEDIACODEC_BUFFER_FLAG_CODEC_CONFIG, AMEDIACODEC_BUFFER_FLAG_KEY_FRAME,
    AMEDIACODEC_CONFIGURE_FLAG_ENCODE, AMEDIACODEC_INFO_OUTPUT_BUFFERS_CHANGED,
    AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED, AMEDIACODEC_INFO_TRY_AGAIN_LATER, AMediaCodec,
    AMediaCodec_configure, AMediaCodec_createEncoderByType, AMediaCodec_createInputSurface,
    AMediaCodec_dequeueOutputBuffer, AMediaCodec_getOutputBuffer, AMediaCodec_releaseOutputBuffer,
    AMediaCodec_setParameters, AMediaCodec_start, AMediaCodec_stop, AMediaCodecBufferInfo,
    ANativeWindow, ANativeWindow_release,
};

use super::{Format, Owned, api28, check, mime, software};
use crate::found::Found;
use crate::framer::Framer;
use crate::rate::within;
use crate::sink::Sink;
use crate::{Codec, Error, Frame};

/// An encoder that fails this many times in a row is broken, not busy:
/// the share ends.
const FAILURES: u32 = 10;
/// How long the output waits for a frame before it looks whether it
/// should stop.
const POLL_US: i64 = 50_000;
/// MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface.
const COLOR_SURFACE: i32 = 0x7F00_0789;
/// MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR: frames of an even
/// size, which arrive in even time.
const CBR: i32 = 2;

/// Whether this device may share with `codec`, as `encodes` says: the NDK
/// lists no codecs before API 36.
pub fn has_encoder(codec: Codec) -> bool {
    encodes(codec)
}

/// Whether this device encodes `codec` in hardware. A share never falls
/// back to a software encoder, but on a device where the shell set
/// `debug.howl.soft_encoder` to 1, such as the emulator in a test.
pub fn encodes(codec: Codec) -> bool {
    static FOUND: Found = Found::new();
    found(&FOUND, codec)
}

fn found(kept: &Found, codec: Codec) -> bool {
    kept.get(codec, |c| ready(c, 1280, 720, 30, 2_000_000).is_ok())
}

/// An encoder of `kind` set up for a share, at a constant bitrate where it
/// takes one. A codec that refused a configuration is not tried again.
fn ready(kind: Codec, width: u32, height: u32, fps: u32, most: u32) -> Result<Owned, Error> {
    let mut refused = Error::Unsupported;
    for cbr in [true, false] {
        let codec = Owned::encoder(kind).ok_or(Error::Unsupported)?;
        match configure(&codec, kind, (width, height), fps, most, cbr) {
            Ok(()) => return Ok(codec),
            Err(e) => refused = e,
        }
    }
    Err(refused)
}

impl Owned {
    /// The system's own encoder for `codec`, if it may share: hardware,
    /// or any where a test allows software. Before Android 9 none, as no
    /// call tells which it is.
    fn encoder(codec: Codec) -> Option<Self> {
        api28()?;
        // SAFETY: a plain constructor; null when there is no encoder.
        let owned = NonNull::new(unsafe { AMediaCodec_createEncoderByType(mime(codec).as_ptr()) })
            .map(Self)?;
        let name = owned.name()?;
        (!software(&name) || soft_allowed()).then_some(owned)
    }
}

/// The test switch of `encodes`, which only the shell can set.
fn soft_allowed() -> bool {
    let mut value = [0 as c_char; 92];
    // SAFETY: the buffer is PROP_VALUE_MAX bytes, as the call wants.
    let len = unsafe {
        libc::__system_property_get(c"debug.howl.soft_encoder".as_ptr(), value.as_mut_ptr())
    };
    // SAFETY: the call wrote a NUL-terminated value.
    len > 0 && unsafe { CStr::from_ptr(value.as_ptr()) }.to_bytes() == b"1"
}

/// Sets the encoder up for a share: the low latency and the keyframes it
/// relies on. `cbr` asks for a constant bitrate, which some encoders
/// refuse.
fn configure(
    codec: &Owned,
    kind: Codec,
    (width, height): (u32, u32),
    fps: u32,
    most: u32,
    cbr: bool,
) -> Result<(), Error> {
    let format = Format::empty();
    format.string(c"mime", mime(kind));
    for (key, value) in [
        (c"width", width as i32),
        (c"height", height as i32),
        (c"color-format", COLOR_SURFACE),
        (c"bitrate", most as i32),
        (c"frame-rate", fps as i32),
        // Keyframes come when a watcher asks, not on a period: a negative
        // interval asks for the first one only.
        (c"i-frame-interval", -1),
        // No B-frames: each frame decodes as it arrives.
        (c"max-bframes", 0),
        (c"latency", 1),
        // Real time.
        (c"priority", 0),
    ] {
        format.int(key, value);
    }
    if cbr {
        format.int(c"bitrate-mode", CBR);
    }
    // SAFETY: the codec and format are alive; no surface, no crypto.
    check(unsafe {
        AMediaCodec_configure(
            codec.ptr(),
            format.0,
            null_mut(),
            null_mut(),
            AMEDIACODEC_CONFIGURE_FLAG_ENCODE as u32,
        )
    })
}

/// A running encoder and the surface it takes pictures from. Its frames go
/// to the sink on a thread of its own, in order. Whoever draws into the
/// surface stops before it is dropped.
pub(crate) struct Compressor {
    codec: Arc<Owned>,
    window: NonNull<ANativeWindow>,
    sink: Arc<Sink<Frame>>,
    stop: Arc<AtomicBool>,
    drain: Option<JoinHandle<()>>,
    /// The most a share of this size and rate is given.
    most: u32,
}

// SAFETY: AMediaCodec's calls may come from any thread, and the window is
// only released, once.
unsafe impl Send for Compressor {}
unsafe impl Sync for Compressor {}

impl Compressor {
    /// Pictures of `width` x `height` at `fps`, given at most `most` bits
    /// a second.
    pub(crate) fn new(
        kind: Codec,
        (width, height): (u32, u32),
        fps: u32,
        most: u32,
        sink: Arc<Sink<Frame>>,
    ) -> Result<Self, Error> {
        let codec = Arc::new(ready(kind, width, height, fps, most)?);
        let mut window = null_mut();
        // SAFETY: the codec is configured and not started, as the call
        // wants; the window it gives is the caller's to release.
        check(unsafe { AMediaCodec_createInputSurface(codec.ptr(), &mut window) })?;
        let window = NonNull::new(window).ok_or(Error::System(-1))?;
        // From here the window goes with the compressor, should it fail.
        let mut compressor = Self {
            codec,
            window,
            sink,
            stop: Arc::new(AtomicBool::new(false)),
            drain: None,
            most,
        };
        // SAFETY: the codec is configured, with its surface.
        check(unsafe { AMediaCodec_start(compressor.codec.ptr()) })?;
        let (codec, sink, stop) = (
            compressor.codec.clone(),
            compressor.sink.clone(),
            compressor.stop.clone(),
        );
        let drain = thread::Builder::new()
            .name("howl-encode".into())
            .spawn(move || drain(&codec, kind, &sink, &stop))
            .map_err(|e| Error::System(e.raw_os_error().unwrap_or(0)))?;
        compressor.drain = Some(drain);
        Ok(compressor)
    }

    /// The surface to draw pictures into, the compressor's own.
    pub(crate) fn window(&self) -> *mut ANativeWindow {
        self.window.as_ptr()
    }

    /// Makes the next picture drawn into the surface a keyframe. A request
    /// the codec refuses is lost: the watcher asks again.
    pub(crate) fn keyframe(&self) {
        let format = Format::empty();
        format.int(c"request-sync", 0);
        // SAFETY: the codec and format are alive.
        unsafe { AMediaCodec_setParameters(self.codec.ptr(), format.0) };
    }

    /// Encodes the next frames at `bps`, at most what the picture's size
    /// and rate are given. A rate the codec refuses leaves the one before.
    pub(crate) fn bitrate(&self, bps: u32) {
        let format = Format::empty();
        format.int(c"video-bitrate", within(bps, self.most) as i32);
        // SAFETY: the codec and format are alive.
        unsafe { AMediaCodec_setParameters(self.codec.ptr(), format.0) };
    }
}

impl Drop for Compressor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(drain) = self.drain.take() {
            let _ = drain.join();
        }
        // SAFETY: the codec is alive, and nothing draws into its surface
        // any more; the window is this compressor's reference.
        unsafe {
            AMediaCodec_stop(self.codec.ptr());
            ANativeWindow_release(self.window.as_ptr());
        }
    }
}

/// Hands out the encoder's frames until told to stop, or until it fails
/// `FAILURES` times in a row.
fn drain(codec: &Owned, kind: Codec, sink: &Sink<Frame>, stop: &AtomicBool) {
    let mut framer = Framer::new(kind);
    let mut failures = 0;
    while !stop.load(Ordering::Relaxed) {
        let mut info = AMediaCodecBufferInfo {
            offset: 0,
            size: 0,
            presentationTimeUs: 0,
            flags: 0,
        };
        // SAFETY: the codec is alive while this thread runs.
        let index = unsafe { AMediaCodec_dequeueOutputBuffer(codec.ptr(), &mut info, POLL_US) };
        if index >= 0 {
            failures = 0;
            let index = index as usize;
            if let Some(frame) = read(codec.ptr(), index, &info, &mut framer) {
                sink.send(frame);
            }
            // SAFETY: the codec lent output buffer `index` until now.
            unsafe { AMediaCodec_releaseOutputBuffer(codec.ptr(), index, false) };
            continue;
        }
        let quiet = [
            AMEDIACODEC_INFO_TRY_AGAIN_LATER,
            AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED,
            AMEDIACODEC_INFO_OUTPUT_BUFFERS_CHANGED,
        ];
        if quiet.contains(&(index as i32)) {
            continue;
        }
        failures += 1;
        if failures >= FAILURES {
            sink.fail(Error::System(index as i32));
            return;
        }
    }
}

/// The frame in output buffer `index`, if it makes one.
fn read(
    codec: *mut AMediaCodec,
    index: usize,
    info: &AMediaCodecBufferInfo,
    framer: &mut Framer,
) -> Option<Frame> {
    let len = usize::try_from(info.size).ok()?;
    // Through API 35 the NDK gives neither a valid offset nor a valid
    // size here: the pointer is the frame's start, and `info.size` alone
    // says how long it is.
    let mut unreliable = 0;
    // SAFETY: the codec lends buffer `index`, which holds `len` bytes of
    // frame from the pointer it gives, until it is released.
    let data = unsafe {
        let buffer = AMediaCodec_getOutputBuffer(codec, index, &mut unreliable);
        if buffer.is_null() {
            return None;
        }
        std::slice::from_raw_parts(buffer, len)
    };
    let flags = info.flags;
    let config = flags & AMEDIACODEC_BUFFER_FLAG_CODEC_CONFIG != 0;
    let keyframe = flags & AMEDIACODEC_BUFFER_FLAG_KEY_FRAME != 0;
    (!data.is_empty())
        .then(|| framer.take(data, config, keyframe))
        .flatten()
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn allow_soft(on: bool) {
        let value = if on { "1" } else { "0" };
        let set = Command::new("setprop")
            .args(["debug.howl.soft_encoder", value])
            .status();
        assert!(set.unwrap().success());
    }

    /// The emulator has only software encoders, so without the switch it is
    /// a device that has none now, and with it one that has them again. A
    /// device with an encoder of its own cannot show this, nor can one
    /// before Android 9, which never has one.
    #[test]
    fn an_encoder_away_at_the_first_ask_is_found_later() {
        if api28().is_none() {
            return;
        }
        // Not the one of `encodes`, whose answer the other tests need.
        let kept = Found::new();
        let was = soft_allowed();
        allow_soft(false);
        let first = found(&kept, Codec::H264);
        allow_soft(true);
        let second = found(&kept, Codec::H264);
        allow_soft(false);
        let third = found(&kept, Codec::H264);
        allow_soft(was);
        assert!(second && third, "found, then kept");
        if first {
            eprintln!("this device has an encoder of its own");
        }
    }
}
