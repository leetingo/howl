//! Short, quiet sounds that mark what happens in a call. Each is a few
//! sine notes made here, sample by sample, so the app ships no sound
//! file and the audio thread computes each sample as it plays it.

use std::f32::consts::TAU;
use std::time::Duration;

use crate::SAMPLE_RATE;

/// A sound the media plays over the voice. Each name says what the sound
/// means; the front end decides when it plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cue {
    /// Two notes up.
    Join,
    /// Two notes down.
    Leave,
    /// Three notes down, lower.
    Drop,
    /// One note that slides down.
    Mute,
    /// One note that slides up.
    Unmute,
    /// Two low notes down.
    Deafen,
    /// Two low notes up.
    Undeafen,
}

/// A tone: when it starts and how long it lasts, in ms, and the pitch it
/// slides from and to, in Hz.
struct Note(f32, f32, f32, f32);

const E5: f32 = 659.26;
const A5: f32 = 880.0;
const D5: f32 = 587.33;
const C5: f32 = 523.25;
const A4: f32 = 440.0;
const G4: f32 = 392.0;
const E4: f32 = 329.63;
const D4: f32 = 293.66;

/// Each note's peak before the overtone: with it and the tail of the note
/// before, a cue peaks under -18 dBFS, below speech at a normal level.
const AMPLITUDE: f32 = 0.08;
/// The second harmonic, against the first: a softer tone than a bare sine.
const OVERTONE: f32 = 0.2;
const ATTACK_S: f32 = 0.005;
/// The end of each note fades to zero, so no note ends in a click.
const RELEASE_S: f32 = 0.01;

impl Cue {
    pub const ALL: [Cue; 7] = [
        Cue::Join,
        Cue::Leave,
        Cue::Drop,
        Cue::Mute,
        Cue::Unmute,
        Cue::Deafen,
        Cue::Undeafen,
    ];

    fn notes(self) -> &'static [Note] {
        match self {
            Cue::Join => &[Note(0.0, 110.0, E5, E5), Note(90.0, 140.0, A5, A5)],
            Cue::Leave => &[Note(0.0, 110.0, A5, A5), Note(90.0, 140.0, E5, E5)],
            Cue::Drop => &[
                Note(0.0, 100.0, D5, D5),
                Note(80.0, 100.0, A4, A4),
                Note(160.0, 140.0, E4, E4),
            ],
            Cue::Mute => &[Note(0.0, 120.0, C5, G4)],
            Cue::Unmute => &[Note(0.0, 120.0, G4, C5)],
            Cue::Deafen => &[Note(0.0, 90.0, A4, A4), Note(70.0, 150.0, D4, D4)],
            Cue::Undeafen => &[Note(0.0, 90.0, D4, D4), Note(70.0, 150.0, A4, A4)],
        }
    }

    /// How many samples it lasts, at `SAMPLE_RATE`.
    pub fn samples(self) -> usize {
        let end_ms = (self.notes().iter()).map(|n| n.0 + n.1).fold(0.0, f32::max);
        (end_ms * SAMPLE_RATE as f32 / 1000.0) as usize
    }

    pub fn duration(self) -> Duration {
        Duration::from_secs_f64(self.samples() as f64 / f64::from(SAMPLE_RATE))
    }

    /// Sample `n` of the sound, 0 past its end.
    pub fn sample(self, n: usize) -> f32 {
        let t = n as f32 / SAMPLE_RATE as f32;
        let mut sum = 0.0;
        for &Note(at_ms, len_ms, from, to) in self.notes() {
            let (at, len) = (at_ms / 1000.0, len_ms / 1000.0);
            let t = t - at;
            if !(0.0..len).contains(&t) {
                continue;
            }
            // The pitch slides at an even rate, so the phase is its
            // integral.
            let phase = TAU * (from * t + (to - from) * t * t / (2.0 * len));
            let envelope = (t / ATTACK_S).min(1.0)
                * (-(t - ATTACK_S).max(0.0) * 3.0 / len).exp()
                * ((len - t) / RELEASE_S).min(1.0);
            sum += AMPLITUDE * envelope * (phase.sin() + OVERTONE * (2.0 * phase).sin());
        }
        sum
    }
}
