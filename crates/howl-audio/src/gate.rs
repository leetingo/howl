/// Decides per frame whether the microphone sends, from how likely the
/// frame holds speech, as `Denoiser::process` rates it, and how loud the
/// speech is. A client sends nothing while nobody speaks, so receivers see
/// who speaks from which packets arrive. The frames it has not sent yet
/// wait in a `PreRoll`.
///
/// It opens on `CONFIRM` frames in a row that the `Threshold` hears, and
/// first sends the up to `PRE_ROLL` unsent frames held before the opening
/// frame (the `CONFIRM - 1` prior confirming frames plus up to
/// `PRE_ROLL - (CONFIRM - 1)` = 3 frames before them), so the start of the
/// word goes out too. Those leave together, each with its own sequence
/// number. A receiver's jitter buffer counts them as late arrivals and
/// raises its target delay: in a run of JitterBuffer, frames 20 or more
/// into a talk played `PRE_ROLL` frames later than with no pre-roll.
///
/// The constants come from a sweep over noise and speech. Noise: white and
/// pink, -70 to -10 dBFS, 50 seeds each, 5 s from a fresh state and after
/// 1 s of digital silence, 1400 runs. Speech: 78 macOS TTS phrases in
/// English and Mandarin and 10 synthetic words, each after 1 s of silence,
/// clean and with pink or white noise 30, 20, 10 and 0 dB under it.
#[derive(Clone, Copy, Debug)]
pub struct Gate(State);

#[derive(Clone, Copy, Debug)]
enum State {
    /// `voiced` frames in a row were heard.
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
/// Noise runs in `measure`'s sweep that opened the gate: 180 with 1 frame,
/// some at -50 dBFS; 86 with 2, all at -30 dBFS or louder; 42 with 3, which
/// cut more off word starts with the same pre-roll. Other seeds open it
/// with 2 on quieter pink noise: of 200 runs of 5 s with seeds 1 to 200,
/// 4 at -50 dBFS and 10 at -40 dBFS, for up to 73 frames. White noise at
/// -50 dBFS opened it in none.
const CONFIRM: u32 = 2;
/// Speech lost at a word's start, at most, with noise 30, 20 and 10 dB
/// under it: 20, 20 and 40 ms with 4 frames; 60, 60 and 80 ms with 2. None
/// on clean speech, the first word after silence included. The `measure`
/// test, on single phrases in pink noise, gets 20, 20 and 80 ms with 4.
const PRE_ROLL: usize = 4;
/// 300 ms of frames. Bridging pauses keeps a sentence in one talk, and every
/// new talk costs a pre-roll's worth of delay. On the sweep's speech at
/// 10 dB SNR or better, no frame within a phrase was dropped.
const HANGOVER: u32 = 15;

impl Default for Gate {
    fn default() -> Self {
        Self::new()
    }
}

impl Gate {
    pub const fn new() -> Self {
        Self(State::Closed { voiced: 0 })
    }

    /// Takes whether the threshold heard the next frame.
    pub fn step(&mut self, heard: bool) -> Step {
        let (state, step) = match self.0 {
            State::Open { .. } if heard => (State::Open { hang: HANGOVER }, Step::Pass),
            State::Open { hang } if hang > 0 => (State::Open { hang: hang - 1 }, Step::Pass),
            State::Open { .. } => (State::Closed { voiced: 0 }, Step::Hold),
            State::Closed { voiced } if heard && voiced + 1 >= CONFIRM => {
                (State::Open { hang: HANGOVER }, Step::Open)
            }
            State::Closed { voiced } => {
                let voiced = if heard { voiced + 1 } else { 0 };
                (State::Closed { voiced }, Step::Hold)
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

/// How loud speech must be for the gate to hear it.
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

    /// Whether a frame rated `voice` whose denoised level is `level` dBFS
    /// counts as speech.
    pub fn hears(self, voice: f32, level: f32) -> bool {
        voice >= OPEN
            && match self {
                Threshold::Auto => true,
                Threshold::Level(db) => level >= f32::from(db),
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
