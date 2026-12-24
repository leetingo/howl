/// Decides per frame whether the microphone sends, from how likely the
/// frame holds speech, as RNNoise (`Denoiser::process`) and Silero
/// (`Vad::process`) rate it, and how loud the speech is. Receivers see who
/// speaks from which packets arrive. Noise that both models take for
/// speech, such as a cough, still opens it while nobody speaks. The frames
/// it has not sent yet wait in a `PreRoll`.
///
/// It opens on one frame that the `Threshold` hears as speech and Silero
/// verifies. Silero's check rejects most noise that RNNoise rates as
/// speech, so a run of speech frames would cost words and stop little more.
/// Words at 0 dB missed or cut by 40 ms or more at the start, and noise
/// frames sent at -32 dBFS: 19 and 4.82 % on 1 frame, 27 and 4.55 % on a run
/// of 2, 38 and 3.91 % on a run of 3. It first sends the up to
/// `PRE_ROLL` unsent frames held before the opening frame, so the start of
/// the word goes out too. Those leave together, each with its own sequence
/// number. A receiver plays them all, then catches up: its jitter buffer
/// takes their wait for no jitter, and its track plays faster until it is
/// back at the link's delay.
///
/// The constants come from replaying both scores of real recordings,
/// frame by frame, through this rule. Speech: 320 Mandarin words from
/// MLCommons Spoken Words, one speaker each, in a stream, clean and at 10
/// and 0 dB SNR. Noise: 12 ESC-50 classes, 300 s at -32 and at -44 dBFS.
/// Echo: far-end speech alone through WebRTC AEC3. Each frame that goes
/// out counts, pre-roll and hangover included. With RNNoise alone on 2
/// frames in a row, -32 dBFS noise sent 31.37 % of its frames; with this
/// rule and the constants below, 4.82 %.
#[derive(Clone, Copy, Debug)]
pub struct Gate(State);

#[derive(Clone, Copy, Debug)]
enum State {
    Closed,
    /// Quiet frames the gate still sends before it closes.
    Open {
        hang: u32,
    },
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
/// and echo frames sent: 1, 36.37 % and 43.49 % with no check; 3, 5.49 %
/// and 23.55 % at 0.05; 3, 4.82 % and 19.05 % at 0.10; 5, 3.43 % and
/// 16.01 % at 0.20. Clean words missed: 2 of 320 at 0.10, none with no
/// check.
const VERIFY: f32 = 0.10;
/// Words at 0 dB missed or cut by 40 ms or more at the start: 42, 32, 19,
/// 16 and 13 with 2 to 6 frames; noise sent at -32 dBFS stays within 4.55 to
/// 5.06 %. Each frame more is one that the receiver catches up with; one of
/// 0.1.13 or older does not, and plays the whole talk that much later.
pub(crate) const PRE_ROLL: usize = 4;
/// 300 ms of frames. Bridging pauses keeps a sentence in one talk, and every
/// new talk starts a pre-roll behind. Noise frames sent at -32
/// dBFS: 4.09, 4.82 and 5.47 % with 10, 15 and 20.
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
        Self(State::Closed)
    }

    /// Takes what the threshold heard of the next frame. Open, only
    /// verified speech holds it open.
    pub fn step(&mut self, heard: Heard) -> Step {
        let (state, step) = match self.0 {
            State::Open { .. } if heard.speech && heard.verified => {
                (State::Open { hang: HANGOVER }, Step::Pass)
            }
            State::Open { hang } if hang > 0 => (State::Open { hang: hang - 1 }, Step::Pass),
            State::Open { .. } => (State::Closed, Step::Hold),
            State::Closed if heard.speech && heard.verified => {
                (State::Open { hang: HANGOVER }, Step::Open)
            }
            State::Closed => (State::Closed, Step::Hold),
        };
        self.0 = state;
        step
    }

    /// Closes, and so ends the hangover.
    pub fn close(&mut self) {
        self.0 = State::Closed;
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
    /// Speech at any level: RNNoise rates it as speech and Silero
    /// verifies it.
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
