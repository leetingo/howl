//! The audio core: Opus, a jitter buffer whose delay follows measured
//! arrivals, a mixer, the media that runs them in an audio callback and
//! trades packets with the network side, noise suppression with a voice
//! gate, the cues played over the voice, and on macOS, iOS, Android and
//! Windows the device. It owns no sockets.
//! It also holds the push-to-talk trigger, the global key or button that
//! opens the microphone, as the one other device input Howl reads.

// It panics when the line cannot be written.
#![cfg_attr(not(test), deny(clippy::print_stderr))]
// The unit tests share the helpers of the test binaries, which name this
// crate from outside.
#[cfg(test)]
extern crate self as howl_audio;
#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod common;
#[cfg(test)]
#[global_allocator]
static ALLOCATOR: common::Counting = common::Counting;

mod agc;
#[cfg(any(target_os = "android", test))]
mod android_focus;
#[cfg(any(target_os = "android", test))]
mod android_follow;
#[cfg(any(target_os = "android", test))]
mod android_routes;
#[cfg_attr(
    not(any(target_os = "macos", target_os = "ios", target_os = "android", windows)),
    allow(dead_code, reason = "only its tests run here")
)]
#[allow(unsafe_code)]
mod callback;
mod canceller;
#[cfg_attr(
    not(any(target_os = "macos", target_os = "ios", target_os = "android", windows)),
    allow(dead_code, reason = "only its tests run here")
)]
mod control;
mod cue;
#[allow(unsafe_code)]
mod denoise;
mod device;
mod duplex;
#[cfg(any(target_os = "macos", windows, test))]
mod follow;
mod gate;
mod hasten;
#[cfg(any(target_os = "ios", test))]
mod ios_ports;
mod jitter;
mod loopback;
mod media;
mod network;
#[allow(unsafe_code)]
mod opus;
#[cfg_attr(
    not(any(target_os = "macos", target_os = "ios", target_os = "android", windows)),
    allow(dead_code, reason = "only its tests run here")
)]
mod permission;
pub mod trigger;
mod vad;

pub use agc::Agc;
pub use canceller::Canceller;
pub use cue::Cue;
pub use denoise::Denoiser;
pub use device::{
    Choice, Device, DeviceError, DeviceEvent, DeviceKind, DeviceName, Direction, Playback,
};
pub use duplex::Duplex;
pub use gate::{Gate, Heard, LEVEL_FLOOR, MicLevel, PreRoll, Step, Threshold};
use hasten::Hasten;
use jitter::Window;
pub use jitter::{JitterBuffer, Pace, Playout, SHARE_HOLD};
pub use media::{
    Boundary, CUE_LATE, LoopbackStop, MAX_GAIN, Media, Mute, Period, Port, TalkSwitch, media,
};
pub use network::{NetworkWatch, watch_network};
pub use opus::{DEFAULT_BITRATE, Decoder, Encoder, MAX_PACKET, OpusError, SHARE_BITRATE};
pub use vad::Vad;

use std::sync::{Mutex, MutexGuard, PoisonError};

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac;
#[cfg(target_os = "macos")]
use mac as backend;

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod ios;
#[cfg(target_os = "ios")]
use ios as backend;
#[cfg_attr(
    not(any(target_os = "macos", target_os = "ios", target_os = "android", windows)),
    allow(dead_code, reason = "only its tests run here")
)]
mod turn;
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[allow(unsafe_code)]
mod vpio;
#[cfg(windows)]
#[allow(unsafe_code)]
mod wasapi;
#[cfg(windows)]
use wasapi as backend;

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
mod android;
#[cfg(any(target_os = "android", windows, test))]
mod backlog;
#[cfg(target_os = "android")]
use android as backend;
#[cfg(target_os = "android")]
pub use android::set_call_notice;
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android", windows)))]
mod none;
pub use backend::{OUTPUT_CARRIES_MIC, OUTPUTS_WITHOUT_INPUT, devices};
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android", windows)))]
use none as backend;
#[cfg(any(target_os = "ios", test))]
mod call_activity;
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod ios_notice;
#[cfg(target_os = "ios")]
pub use ios_notice::set_call_notice;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod no_notice;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use no_notice::set_call_notice;

/// What the system shows of a call and offers on it: Android's ongoing
/// call notification, and iOS's Live Activity in the Dynamic Island and on
/// the lock screen. Its title, the name of its category in Android's
/// settings, the call's channel and server, `""` for none, when the call
/// began, and its buttons. The app gives the words and decides the
/// buttons, as this crate holds no copy and no rule of the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallNotice<'a> {
    pub title: &'a str,
    pub category: &'a str,
    pub channel: &'a str,
    pub server: &'a str,
    /// When this user's voice on the call's server began, in ms since the
    /// Unix epoch by this device's clock; `None` out of a call. A mute, a
    /// language, a channel or a reconnect keeps it. Each server's call has
    /// its own, kept while that server keeps this user in its voice, and a
    /// new join there begins anew. A timer counts from it.
    pub since: Option<u64>,
    /// `None` shows no microphone button.
    pub mic: Option<MicNotice<'a>>,
    /// The leave button's label; `None` shows no leave button.
    pub leave: Option<&'a str>,
}

/// The call's microphone button: whether the microphone is
/// muted now, and the label that says what a press does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MicNotice<'a> {
    pub muted: bool,
    pub label: &'a str,
}

impl MicNotice<'_> {
    /// The state a press sets, not a flip, so a second press, or one on a
    /// button the system has not redrawn yet, changes nothing.
    pub fn press(self) -> CallControl {
        CallControl::SetMuted(!self.muted)
    }
}

/// A press on the system's controls of the call: the buttons of Android's
/// call notification or of iOS's Live Activity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallControl {
    SetMuted(bool),
    Leave,
}

type ControlSink = Box<dyn Fn(CallControl) + Send>;

static CALL_CONTROLS: Mutex<Option<ControlSink>> = Mutex::new(None);

/// Hands each press on the system's call controls to `sink`, in place of
/// the last sink. `sink` runs on the thread the system presses on.
pub fn on_call_control(sink: impl Fn(CallControl) + Send + 'static) {
    *lock(&CALL_CONTROLS) = Some(Box::new(sink));
}

/// Passes a press on the system's call controls to the sink: the
/// platform's bridge calls it, and a test that stands in for the system.
pub fn press_call_control(control: CallControl) {
    if let Some(sink) = &*lock(&CALL_CONTROLS) {
        sink(control);
    }
}

pub const SAMPLE_RATE: u32 = 48_000;
/// Samples in one 20 ms frame, of each side where it is stereo.
pub const FRAME: usize = 960;

/// One sample of what plays: its left side, then its right. The microphone
/// is mono all the way.
pub type Stereo = [f32; 2];

/// What a speaker with one channel plays of a sample. A voice, the same on
/// both sides, keeps its level.
pub fn mono([left, right]: Stereo) -> f32 {
    0.5 * (left + right)
}

/// Every lock in the crate guards state that a panic leaves whole.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One speaker or one share's sound: packets in, one frame out per tick.
pub struct Track {
    jitter: JitterBuffer,
    decoder: Decoder,
    /// Gives a voice's delay back by playing a little faster.
    hasten: Hasten,
    /// The levels of the last 2 s of played frames.
    levels: Window<u32, 100>,
    /// Whether the last tick played a frame.
    playing: bool,
}

impl Track {
    /// A voice, which plays the same on both sides.
    pub fn new() -> Result<Self, OpusError> {
        Ok(Self::over(Decoder::new()?))
    }

    /// A share's sound, which plays in stereo.
    pub fn share() -> Result<Self, OpusError> {
        Ok(Self::over(Decoder::share()?))
    }

    fn over(decoder: Decoder) -> Self {
        Self {
            jitter: JitterBuffer::default(),
            decoder,
            hasten: Hasten::new(),
            levels: Window::new(),
            playing: false,
        }
    }

    /// Discards buffered packets and resets decoder state without allocating.
    pub fn reset(&mut self) {
        // By name, so a new field does not compile until it has its place.
        let Self {
            jitter,
            decoder,
            hasten,
            levels,
            playing,
        } = self;
        jitter.reset();
        decoder.reset();
        hasten.clear();
        levels.clear();
        *playing = false;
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
    pub fn render(&mut self, out: &mut [Stereo; FRAME]) -> bool {
        self.render_within(out, &mut 1)
    }

    /// `render` for one of many tracks: `neural` is how many more of them may
    /// still conceal a loss with `Decoder::conceal_speech` in this tick, and a
    /// track that does takes one.
    pub(crate) fn render_within(&mut self, out: &mut [Stereo; FRAME], neural: &mut usize) -> bool {
        let Some(playout) = self.jitter.pop() else {
            // The decoder's state after concealment starts the next word 2
            // to 5 dB quieter than a fresh one does, measured on speech.
            if std::mem::take(&mut self.playing) {
                self.decoder.reset();
            }
            // What it held was the end of the fade.
            self.hasten.clear();
            out.fill([0.0; 2]);
            return false;
        };
        self.playing = true;
        let speak = playout == Playout::Conceal && self.decoder.is_voice() && *neural > 0;
        if speak {
            *neural -= 1;
        }
        decode(&mut self.decoder, playout, speak, out);
        // A mean square is never negative, so its bits sort like its value.
        // Of both sides, as a cut takes the same from both.
        let level = hasten::power(out);
        self.levels.push(level.to_bits());
        // On speech, the quietest tenth of the last 2 s held no words, so a
        // cut there needs no pitch to go by.
        let quiet = self.levels.quantile(10).map_or(0.0, f32::from_bits);
        // A share's sound gives a frame of delay back at a time, in place of
        // a quiet one. Its quiet may last no longer than that, too short for
        // a cut that fades.
        if !self.decoder.is_voice() {
            if level <= quiet
                && let Some(next) = self.jitter.skip()
            {
                decode(&mut self.decoder, Playout::Packet(next), false, out);
            }
            return true;
        }
        self.hasten.push(out);
        if self.hasten.wants()
            && let Some(next) = self.jitter.skip()
        {
            decode(&mut self.decoder, Playout::Packet(next), false, out);
            self.hasten.push(out);
        }
        self.hasten.play(quiet, out);
        true
    }
}

/// `speak`: a lost frame may be concealed as speech.
fn decode(decoder: &mut Decoder, playout: Playout, speak: bool, out: &mut [Stereo; FRAME]) {
    let out = out.as_flattened_mut();
    let pcm = &mut out[..decoder.samples()];
    let decoded = match playout {
        Playout::Packet(packet) => decoder.decode(packet, pcm),
        Playout::Fec(next) => decoder.decode_fec(next, pcm),
        Playout::Conceal if speak => decoder.conceal_speech(pcm),
        Playout::Conceal => decoder.conceal(pcm),
    };
    if decoded.is_err() && decoder.conceal(pcm).is_err() {
        pcm.fill(0.0);
    }
    // A malformed packet can decode far past full scale: one of 5 bytes
    // peaks at 300. The mix would turn everyone down for seconds to fit it.
    pcm.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
    if pcm.len() == FRAME {
        // A voice goes to both sides, from the last sample back: each is
        // read before its place is written.
        for i in (0..FRAME).rev() {
            out[2 * i + 1] = out[i];
            out[2 * i] = out[i];
        }
    }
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
    pub fn sum<'a>(
        frames: impl IntoIterator<Item = &'a [Stereo; FRAME]>,
        out: &mut [Stereo; FRAME],
    ) {
        let out = out.as_flattened_mut();
        out.fill(0.0);
        for frame in frames {
            for (sum, &s) in out.iter_mut().zip(frame.as_flattened()) {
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
    /// scale comes out with 0.5 % THD+N here, and 17 % clipped. The louder
    /// side sets the gain of both, so no sound moves to the other side.
    pub fn limit(&mut self, [left, right]: Stereo) -> Stereo {
        let loudest = left.abs().max(right.abs());
        self.peak = (self.peak * FALL).max(loudest).max(1.0);
        [left / self.peak, right / self.peak]
    }

    /// The gain at which the last sum `limit` took played, so a part of
    /// that sum played at its level times this.
    pub fn gain(&self) -> f32 {
        1.0 / self.peak
    }
}
