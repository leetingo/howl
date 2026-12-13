//! The audio core: Opus, a jitter buffer whose delay follows measured
//! arrivals, a mixer, the media that runs them in an audio callback and
//! trades packets with the network side, noise suppression with a voice
//! gate, the cues played over the voice, and on macOS, iOS, Android and
//! Windows the device. It owns no sockets.
//! It also holds the push-to-talk trigger, the global key or button that
//! opens the microphone, as the one other device input Howl reads.

#[cfg(any(target_os = "android", test))]
mod android_routes;
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "android", windows))]
#[allow(unsafe_code)]
mod callback;
mod canceller;
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "android", windows))]
mod control;
mod cue;
#[allow(unsafe_code)]
mod denoise;
mod device;
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "android", windows))]
mod duplex;
#[cfg(any(target_os = "macos", windows))]
mod follow;
mod gate;
#[cfg(any(target_os = "ios", test))]
mod ios_ports;
mod jitter;
mod media;
mod network;
#[allow(unsafe_code)]
mod opus;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod permission;
pub mod trigger;
mod vad;

pub use canceller::Canceller;
pub use cue::Cue;
pub use denoise::Denoiser;
pub use device::{Choice, Device, DeviceError, DeviceEvent, DeviceKind, DeviceName, Direction};
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "android", windows))]
pub use duplex::{Duplex, HAS_DEVICES};
pub use gate::{Gate, Heard, LEVEL_FLOOR, MicLevel, PreRoll, Step, Threshold};
use jitter::Window;
pub use jitter::{JitterBuffer, Pace, Playout, SHARE_HOLD};
pub use media::{Boundary, CUE_LATE, MAX_GAIN, Media, Mute, Port, TalkSwitch, media};
pub use network::{NetworkWatch, watch_network};
pub use opus::{DEFAULT_BITRATE, Decoder, Encoder, MAX_PACKET, OpusError, SHARE_BITRATE};
pub use vad::Vad;

use std::sync::{Mutex, MutexGuard, PoisonError};

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac;
#[cfg(target_os = "macos")]
use mac as backend;
#[cfg(target_os = "macos")]
pub use mac::{OUTPUT_CARRIES_MIC, OUTPUTS_WITHOUT_INPUT, devices};

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod ios;
#[cfg(target_os = "ios")]
use ios as backend;
#[cfg(target_os = "ios")]
pub use ios::{OUTPUT_CARRIES_MIC, OUTPUTS_WITHOUT_INPUT, devices};
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "android", windows))]
mod turn;
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[allow(unsafe_code)]
mod vpio;
#[cfg(windows)]
#[allow(unsafe_code)]
mod wasapi;
#[cfg(windows)]
use wasapi as backend;
#[cfg(windows)]
pub use wasapi::{OUTPUT_CARRIES_MIC, OUTPUTS_WITHOUT_INPUT, devices};

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
mod android;
#[cfg(any(target_os = "android", windows, test))]
mod backlog;
#[cfg(target_os = "android")]
use android as backend;
#[cfg(target_os = "android")]
pub use android::{OUTPUT_CARRIES_MIC, OUTPUTS_WITHOUT_INPUT, devices, set_call_notice};
#[cfg(not(target_os = "android"))]
mod no_notice;
#[cfg(not(target_os = "android"))]
pub use no_notice::set_call_notice;

/// What Android's ongoing call notification says: its title, the name of
/// its category in the system's settings, and the call's channel, `""`
/// for none. The app gives the words, as this crate holds no copy.
#[derive(Clone, Copy, Debug)]
pub struct CallNotice<'a> {
    pub title: &'a str,
    pub category: &'a str,
    pub channel: &'a str,
}

#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android", windows)))]
mod none;
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android", windows)))]
pub use none::{Duplex, HAS_DEVICES, OUTPUT_CARRIES_MIC, OUTPUTS_WITHOUT_INPUT, devices};

pub const SAMPLE_RATE: u32 = 48_000;
/// Samples in one 20 ms mono frame.
pub const FRAME: usize = 960;

/// Every lock in the crate guards state that a panic leaves whole.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One speaker: packets in, one frame out per tick.
pub struct Track {
    jitter: JitterBuffer,
    decoder: Decoder,
    /// The levels of the last 2 s of played frames.
    levels: Window<u32, 100>,
    /// Whether the last tick played a frame.
    playing: bool,
}

impl Track {
    pub fn new() -> Result<Self, OpusError> {
        Ok(Self {
            jitter: JitterBuffer::default(),
            decoder: Decoder::new()?,
            levels: Window::new(),
            playing: false,
        })
    }

    /// Discards buffered packets and resets decoder state without allocating.
    pub fn reset(&mut self) {
        self.jitter.reset();
        self.decoder.reset();
        self.levels.clear();
        self.playing = false;
    }

    /// What the track's delay follows, from the next packet on.
    pub fn set_pace(&mut self, pace: Pace) {
        self.jitter.set_pace(pace);
    }

    /// `now` is the playback clock in samples, as for `JitterBuffer::push`.
    pub fn push(&mut self, now: u64, seq: u32, packet: &[u8]) {
        self.jitter.push(now, seq, packet, opus::has_fec(packet));
    }

    /// Call once per `FRAME` samples of playback. Returns false, with `out`
    /// silent, while the speaker has nothing to play.
    pub fn render(&mut self, out: &mut [f32; FRAME]) -> bool {
        let Some(playout) = self.jitter.pop() else {
            // The decoder's state after concealment fades the next word in
            // over some 8 frames; a fresh one plays it at full level from
            // its second frame.
            if std::mem::take(&mut self.playing) {
                self.decoder.reset();
            }
            out.fill(0.0);
            return false;
        };
        self.playing = true;
        decode(&mut self.decoder, playout, out);
        // A mean square is never negative, so its bits sort like its value.
        let level = (out.iter().map(|s| s * s).sum::<f32>() / FRAME as f32).to_bits();
        self.levels.push(level);
        // Deleting time cuts the frame just decoded. On speech, the
        // quietest tenth of the last 2 s held no words, and a deletion
        // waited under a second on average.
        if self.levels.quantile(10).is_some_and(|quiet| level <= quiet)
            && let Some(next) = self.jitter.skip()
        {
            decode(&mut self.decoder, Playout::Packet(next), out);
        }
        true
    }
}

fn decode(decoder: &mut Decoder, playout: Playout, out: &mut [f32; FRAME]) {
    let decoded = match playout {
        Playout::Packet(packet) => decoder.decode(packet, out),
        Playout::Fec(next) => decoder.decode_fec(next, out),
        Playout::Conceal => decoder.conceal(out),
    };
    if decoded.is_err() && decoder.conceal(out).is_err() {
        out.fill(0.0);
    }
    // A malformed packet can decode far past full scale: one of 5 bytes
    // peaks at 300. The mix would turn everyone down for seconds to fit it.
    out.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
}

/// e^(-1/7200): the peak falls by a factor of e every 150 ms.
const FALL: f32 = 0.999_861_1;

/// Sums frames into one, and keeps what plays within full scale.
pub struct Mixer {
    /// The recent peak of the sum, never below full scale.
    peak: f32,
}

impl Default for Mixer {
    fn default() -> Self {
        Self { peak: 1.0 }
    }
}

impl Mixer {
    pub fn reset(&mut self) {
        self.peak = 1.0;
    }

    /// Sums `frames` into `out`. A sample that is not finite counts as
    /// silence.
    pub fn sum<'a>(frames: impl IntoIterator<Item = &'a [f32; FRAME]>, out: &mut [f32; FRAME]) {
        out.fill(0.0);
        for frame in frames {
            for (sum, &s) in out.iter_mut().zip(frame) {
                if s.is_finite() {
                    *sum += s;
                }
            }
        }
    }

    /// The next sample of a sum as it plays. One within full scale comes
    /// out as it is. A louder one turns the whole sum down at once, so
    /// that its peak is at full scale, and the gain comes back by a
    /// factor of e every 150 ms. So a sum far past full scale turns the
    /// rest down for long, and one that overflows to infinity silences it
    /// for good: a `Track` keeps its frames within full scale. Clipping
    /// would distort the loud part instead: a 200 Hz tone 4 dB over full
    /// scale comes out with 0.5 % THD+N here, and 17 % clipped.
    pub fn limit(&mut self, sum: f32) -> f32 {
        self.peak = (self.peak * FALL).max(sum.abs()).max(1.0);
        sum / self.peak
    }
}
