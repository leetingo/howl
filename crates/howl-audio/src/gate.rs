/// Decides per frame whether the microphone sends, from how likely the
/// frame holds speech, as RNNoise (`Denoiser::process`) and Silero
/// (`Vad::process`) rate it, and how loud the speech is. A client sends
/// nothing while nobody speaks, so receivers see who speaks from which
/// packets arrive. The frames it has not sent yet wait in a `PreRoll`.
///
/// It opens on a verified frame that ends a run of `CONFIRM` or more frames
/// the `Threshold` hears as speech. It first sends the up to
/// `PRE_ROLL` unsent frames held before the opening frame, so the start of
/// the word goes out too. Those leave together, each with its own sequence
/// number. A receiver's jitter buffer counts them as late arrivals and
/// raises its target delay: in a run of JitterBuffer, frames 20 or more
/// into a talk played `PRE_ROLL` frames later than with no pre-roll.
///
/// The constants come from replaying both scores of real recordings,
/// frame by frame, through this rule. Speech: 320 Mandarin words from
/// MLCommons Spoken Words, one speaker each, in a stream, clean and at 10
/// and 0 dB SNR. Noise: 12 ESC-50 classes, 300 s at -32 and at -44 dBFS.
/// Echo: far-end speech alone through WebRTC AEC3. Each frame that goes
/// out counts, pre-roll and hangover included. With RNNoise alone, -32
/// dBFS noise sent 31.37 % of its frames; with the constants below, 4.55 %.
#[derive(Clone, Copy, Debug)]
pub struct Gate(State);

#[derive(Clone, Copy, Debug)]
enum State {
    /// `voiced` frames in a row were heard as speech, at most `CONFIRM`.
    Closed { voiced: u32 },
    /// Quiet frames the gate still sends before it closes.
    Open { hang: u32 },
}

/// What happens to one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The gate is shut: the frame waits in the pre-roll.
    Hold,
    /// The gate opens: the pre-roll goes, oldest first, then the frame.
    Open,
    /// The gate is open: the frame goes.
    Pass,
}

/// RNNoise's rating is near 0 or 1 on most frames, so a sensitivity on it
/// would change little: the user's threshold is a level.
const OPEN: f32 = 0.5;
/// Silero's score that verifies speech. RNNoise also rates coughs, keys
/// and machines as speech; Silero tells them apart better but starts later
/// on a word. Missed words of 320 at 0 dB, noise frames sent at -32 dBFS,
/// and echo frames sent: 4, 31.37 % and 40.78 % with no check; 4, 5.21 %
/// and 22.74 % at 0.05; 5, 4.55 % and 18.53 % at 0.10; 6, 3.38 % and
/// 15.93 % at 0.20. Clean words missed: 2 of 320 at 0.10, none with no
/// check.
const VERIFY: f32 = 0.10;
/// Words at 0 dB missed or cut by 40 ms or more at the start, and noise
/// frames sent at -32 dBFS: 19 and 4.82 % with 1; 27 and 4.55 % with 2; 38 and
/// 3.91 % with 3.
const CONFIRM: u32 = 2;
/// Words at 0 dB missed or cut by 40 ms or more at the start: 54, 39, 27,
/// 20 and 17 with 2 to 6 frames; noise sent at -32 dBFS stays within 4.29 to
/// 4.79 %. Each frame more delays the receiver a frame.
const PRE_ROLL: usize = 4;
/// 300 ms of frames. Bridging pauses keeps a sentence in one talk, and every
/// new talk costs a pre-roll's worth of delay. Noise frames sent at -32
/// dBFS: 3.85, 4.55 and 5.18 % with 10, 15 and 20.
const HANGOVER: u32 = 15;

/// What the `Threshold` makes of one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Heard {
    /// RNNoise rates it as speech, at the user's level or louder.
    pub speech: bool,
    /// Silero's latest score verifies speech.
    pub verified: bool,
}

impl Default for Gate {
    fn default() -> Self {
        Self::new()
    }
}

impl Gate {
    pub const fn new() -> Self {
        Self(State::Closed { voiced: 0 })
    }

    /// Takes what the threshold heard of the next frame. Open, only
    /// verified speech holds it open.
    pub fn step(&mut self, heard: Heard) -> Step {
        let (state, step) = match self.0 {
            State::Open { .. } if heard.speech && heard.verified => {
                (State::Open { hang: HANGOVER }, Step::Pass)
            }
            State::Open { hang } if hang > 0 => (State::Open { hang: hang - 1 }, Step::Pass),
            State::Open { .. } => (State::Closed { voiced: 0 }, Step::Hold),
            State::Closed { voiced } => {
                let voiced = if heard.speech {
                    (voiced + 1).min(CONFIRM)
                } else {
                    0
                };
                match voiced == CONFIRM && heard.verified {
                    true => (State::Open { hang: HANGOVER }, Step::Open),
                    false => (State::Closed { voiced }, Step::Hold),
                }
            }
        };
        self.0 = state;
        step
    }

    /// Closes, so a voiced frame before this call does not count toward
    /// opening.
    pub fn close(&mut self) {
        self.0 = State::Closed { voiced: 0 };
    }
}

/// The last `PRE_ROLL` frames the gate held, as `T`.
pub struct PreRoll<T> {
    ring: Box<[Option<T>; PRE_ROLL]>,
    /// Where the next frame goes.
    at: usize,
}

impl<T> Default for PreRoll<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> PreRoll<T> {
    pub fn new() -> Self {
        Self {
            ring: Box::new([const { None }; PRE_ROLL]),
            at: 0,
        }
    }

    /// Carries out `step` for `frame`: passes `send` the frames to send
    /// now, oldest first.
    pub fn take(&mut self, frame: T, step: Step, mut send: impl FnMut(T)) {
        match step {
            Step::Hold => {
                self.ring[self.at] = Some(frame);
                self.at = (self.at + 1) % PRE_ROLL;
            }
            Step::Open => {
                for k in (1..=PRE_ROLL).rev() {
                    let held = &mut self.ring[(self.at + PRE_ROLL - k) % PRE_ROLL];
                    held.take().into_iter().for_each(&mut send);
                }
                send(frame);
            }
            Step::Pass => send(frame),
        }
    }

    /// Drops what it holds, so the next word starts with no frame from
    /// before this call: one that does not follow the frames taken so far.
    pub fn clear(&mut self) {
        self.ring.iter_mut().for_each(|held| *held = None);
    }
}

/// The bottom of the meter and the lowest threshold, in dBFS: a frame
/// quieter than this reads as this.
pub const LEVEL_FLOOR: i8 = -60;

/// How loud speech must be for the gate to hear it. Both verify it with
/// Silero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Threshold {
    /// Any speech that RNNoise rates as speech.
    #[default]
    Auto,
    /// Speech at this level or louder, in whole dBFS of the denoised
    /// frame, `LEVEL_FLOOR` to 0. So noise never counts toward it, and a
    /// voice in the room quieter than the user's stays out.
    Level(i8),
}

impl Threshold {
    /// Within `LEVEL_FLOOR` to 0.
    pub fn clamped(self) -> Self {
        match self {
            Threshold::Auto => Threshold::Auto,
            Threshold::Level(db) => Threshold::Level(db.clamp(LEVEL_FLOOR, 0)),
        }
    }

    /// What the gate hears of a frame that RNNoise rates `rnnoise`, Silero
    /// last scored `silero`, and whose denoised level is `level` dBFS.
    pub fn hears(self, rnnoise: f32, silero: f32, level: f32) -> Heard {
        let loud = match self {
            Threshold::Auto => true,
            Threshold::Level(db) => level >= f32::from(db),
        };
        Heard {
            speech: rnnoise >= OPEN && loud,
            verified: silero >= VERIFY,
        }
    }
}

/// The level of `frame` in dBFS: of its RMS, so a full-scale sine reads
/// -3. Silence reads -100.
pub(crate) fn level(frame: &[f32]) -> f32 {
    let square = frame.iter().map(|s| s * s).sum::<f32>() / frame.len().max(1) as f32;
    10.0 * square.max(1e-10).log10()
}

/// The microphone as a meter shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MicLevel {
    /// The denoised level in whole dBFS, `LEVEL_FLOOR` to 0: it rises at
    /// once and falls 30 dB a second.
    pub db: i8,
    /// In the voice mode, the gate is open: the frame goes out unless the
    /// microphone is muted. Always false in the key mode.
    pub open: bool,
}

impl Default for MicLevel {
    fn default() -> Self {
        Self {
            db: LEVEL_FLOOR,
            open: false,
        }
    }
}
