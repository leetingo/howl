//! The Duplex's callback, which outlives each unit, and the gate that lets
//! one period at a time call it. Every platform's units run it.

#![warn(clippy::undocumented_unsafe_blocks)]

use std::cell::UnsafeCell;
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::*};
use std::thread;

use crate::agc::Agc;
use crate::{Boundary, Canceller, Period, Playback, Stereo, mono};
use flush::Flush;

/// Gate states. A period enters only from OPEN, and nothing leaves CLOSED.
const OPEN: u8 = 0;
const IN_CALL: u8 = 1;
const CLOSED: u8 = 2;

type Callback = Box<dyn FnMut(Period<'_>) + Send>;

/// What outlives each unit: the callback, which holds the call's state, and
/// the gate that lets one period at a time touch it, whichever unit runs it.
pub(crate) struct Shared {
    gate: AtomicU8,
    boundary: Boundary,
    /// `None` once `close` dropped it.
    callback: UnsafeCell<Option<Callback>>,
    /// A closer has taken the callback.
    dropped: AtomicBool,
    /// The speaker that runs plays into the room, or none was told yet.
    loud: AtomicBool,
    /// The speaker that runs has one channel, whatever its unit takes.
    one_channel: AtomicBool,
}

// SAFETY: the gate lets one thread at a time touch `callback`.
unsafe impl Sync for Shared {}

impl Shared {
    pub(crate) fn new(
        boundary: Boundary,
        callback: impl FnMut(Period<'_>) + Send + 'static,
    ) -> Self {
        Self {
            gate: AtomicU8::new(OPEN),
            boundary,
            callback: UnsafeCell::new(Some(Box::new(callback))),
            dropped: AtomicBool::new(false),
            loud: AtomicBool::new(true),
            one_channel: AtomicBool::new(false),
        }
    }

    /// Takes in where the speaker that runs plays, which can change under a
    /// unit: a jack takes headphones, or an iPhone's route changes.
    pub(crate) fn plays_on(&self, playback: Playback) {
        self.loud.store(playback == Playback::Loudspeaker, Relaxed);
    }

    /// Takes in whether the speaker that runs has one channel, for a unit
    /// that takes stereo there.
    #[allow(dead_code, reason = "Windows and Android tell no count")]
    pub(crate) fn has_one_channel(&self, one: bool) {
        self.one_channel.store(one, Relaxed);
    }

    /// Whether both sides play their mix, by one rule on every platform.
    /// VPIO cancels only that (measured on a Mac), and what Android's
    /// canceller does is unverified: from a loudspeaker, the others would
    /// hear what the sides do not share. A speaker of unknown kind plays
    /// them apart all the same: most are USB or Bluetooth headsets, plain
    /// stereo music left no echo, and Windows, which knows only headphones
    /// by kind, cancels both sides by Sonora. One channel may play one
    /// side alone (unverified).
    fn mixes(&self, echo: Echo) -> bool {
        let cancels = !matches!(echo, Echo::Off { .. });
        self.one_channel.load(Relaxed) || cancels && self.loud.load(Relaxed)
    }

    /// Waits until no call is inside, keeps every later call out, and drops
    /// the callback, so what it holds goes back to its owner even when the
    /// system keeps a unit it failed to dispose of.
    pub(crate) fn close(&self) {
        while self.gate.compare_exchange(OPEN, CLOSED, Acquire, Acquire) == Err(IN_CALL) {
            thread::yield_now();
        }
        // The Duplex and its follower may close at once.
        if !self.dropped.swap(true, AcqRel) {
            // SAFETY: the gate stays closed, so no period touches the
            // callback, and only the swap's winner gets here.
            drop(unsafe { (*self.callback.get()).take() });
        }
    }
}

/// Who removes the speaker's echo from a unit's microphone, and whether
/// the platform levels it, so that `Media` levels it only where the
/// platform does not: one gain control on another would raise the voice
/// twice. `levels`: the platform's automatic gain control is on, or VPIO
/// could not say that it is off. Android's counts as off then, as a voice
/// leveled twice is better than one never leveled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Echo {
    /// The platform's voice processing, before the samples reach the
    /// callback.
    #[allow(dead_code, reason = "Windows opens units with Software or Off")]
    Platform { levels: bool },
    /// A `Canceller` of the unit's own, between the microphone and the
    /// callback, fed what the callback plays but the user's own voice.
    Software,
    /// No canceller: the owner turned echo cancellation off.
    Off { levels: bool },
}

/// The channels a unit's speaker plays, interleaved. The callback plays
/// two sides on every unit, alike where `Period::mix` asks for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Channels {
    Mono = 1,
    Stereo = 2,
}

impl Channels {
    pub(crate) fn count(self) -> usize {
        self as usize
    }

    /// What `open` makes with these channels, or with one where the speaker
    /// takes no stereo, at whatever step it refuses it: no user may lose
    /// the call's sound for it.
    pub(crate) fn or_mono<T, E>(self, mut open: impl FnMut(Self) -> Result<T, E>) -> Result<T, E> {
        match self {
            Self::Stereo => open(Self::Stereo).or_else(|_| open(Self::Mono)),
            Self::Mono => open(Self::Mono),
        }
    }

    /// Writes `played` to `output`, which has room for it in these
    /// channels. Where one plays, `Period::mix` had the callback fill both
    /// sides alike.
    fn write(self, played: &[Stereo], output: &mut [f32]) {
        match self {
            Self::Stereo => output.copy_from_slice(played.as_flattened()),
            Self::Mono => {
                for (&sides, output) in played.iter().zip(output) {
                    *output = mono(sides);
                }
            }
        }
    }
}

/// One unit's way into the callback: the Duplex's Shared, and what a period
/// touches only inside the gate of that Shared, allocated before the unit
/// starts.
pub(crate) struct Feed {
    shared: Arc<Shared>,
    capture: UnsafeCell<Capture>,
}

struct Capture {
    input: Box<[f32]>,
    /// What the callback plays.
    played: Box<[Stereo]>,
    channels: Channels,
    /// One per unit, so a new device starts with a canceller that has
    /// learned nothing, built off the audio thread.
    canceller: Option<Box<Canceller>>,
    /// Where the platform does not level the microphone. One per unit too: a
    /// gain learned on another microphone would raise this one's noise until
    /// speech taught a new one. A crossing leaves it alone, so a mute or a
    /// press of the talk key keeps the gain.
    agc: Option<Box<Agc>>,
    /// With a canceller: the part of each side of a period's output that
    /// is the user's own voice.
    own: Box<[f32]>,
    /// The capture boundary's epoch at the last period.
    epoch: u64,
    echo: Echo,
}

// SAFETY: a period touches `capture` only inside the gate of `shared`.
unsafe impl Sync for Feed {}

impl Feed {
    /// A new unit's microphone does not follow what the last one captured,
    /// so this crosses the capture boundary before the unit's first period.
    pub(crate) fn new(shared: &Arc<Shared>, frames: usize, channels: Channels, echo: Echo) -> Self {
        shared.boundary.cross();
        let canceller = (echo == Echo::Software).then(|| Box::new(Canceller::new()));
        let own = if canceller.is_some() { frames } else { 0 };
        let agc = match echo {
            Echo::Platform { levels: true } | Echo::Off { levels: true } => None,
            _ => Some(Box::new(Agc::default())),
        };
        Self {
            shared: Arc::clone(shared),
            capture: UnsafeCell::new(Capture {
                input: vec![0.0; frames].into(),
                played: vec![[0.0; 2]; frames].into(),
                channels,
                canceller,
                agc,
                own: vec![0.0; own].into(),
                epoch: shared.boundary.epoch(),
                echo,
            }),
        }
    }

    /// Runs one period. `output`, in the unit's channels, arrives silent,
    /// and `pull` fills its argument with the period's microphone samples
    /// or returns false. With a canceller, the callback also gets a silent
    /// buffer as long as what it plays, into which it adds the part of each
    /// side that is the user's own voice: 试音 plays it into headphones, so
    /// the microphone never hears it, and a canceller that took it for echo
    /// would cut it from the microphone, and so from 试音 itself. The
    /// capture boundary's epoch is read once per period, and `pull`, the
    /// canceller and the callback all get it, so all of them act on the
    /// same crossings: a backlog drops what it held from before one. A
    /// period longer than the buffer plays silence.
    pub(crate) fn run(&self, output: &mut [f32], pull: impl FnOnce(&mut [f32], u64) -> bool) {
        let gate = &self.shared.gate;
        if gate.compare_exchange(OPEN, IN_CALL, Acquire, Relaxed) != Ok(OPEN) {
            return;
        }
        // SAFETY: this call holds the gate, so nothing else touches the
        // cells until it reopens.
        let (capture, callback) =
            unsafe { (&mut *self.capture.get(), &mut *self.shared.callback.get()) };
        let mut next = OPEN;
        let Capture {
            input,
            played,
            channels,
            canceller,
            agc,
            own,
            epoch: last,
            echo,
        } = capture;
        let frames = output.len() / channels.count();
        if let (Some(input), Some(callback)) = (input.get_mut(..frames), callback) {
            // After a panic, the callback's state or the microphone may be
            // broken, so the gate stays closed. A panic that left it
            // IN_CALL would keep `close` waiting forever.
            let epoch = self.shared.boundary.epoch();
            let _flush = Flush::new();
            let result = panic::catch_unwind(AssertUnwindSafe(|| {
                let heard = pull(input, epoch);
                if !heard {
                    input.fill(0.0);
                }
                // A failed microphone gives silence: the canceller would
                // add what it still holds, and noise of its own.
                let mut canceller = canceller.as_mut().filter(|_| heard);
                if let Some(canceller) = &mut canceller {
                    if mem::replace(last, epoch) != epoch {
                        canceller.cross();
                    }
                    canceller.capture(input);
                }
                // As long as `input`, which holds the period.
                let played = &mut played[..frames];
                played.fill([0.0; 2]);
                let mut own = canceller.is_some().then(|| &mut own[..frames]);
                if let Some(own) = &mut own {
                    own.fill(0.0);
                }
                callback(Period {
                    input,
                    output: played,
                    own: own.as_deref_mut(),
                    agc: agc.as_deref_mut(),
                    epoch,
                    mix: *channels == Channels::Mono || self.shared.mixes(*echo),
                });
                channels.write(played, output);
                if let (Some(canceller), Some(own)) = (canceller, own) {
                    for (played, own) in played.iter_mut().zip(own) {
                        *played = played.map(|side| side - *own);
                    }
                    canceller.render(played);
                }
            }));
            if let Err(payload) = result {
                // Dropping the payload could panic outside the catch.
                mem::forget(payload);
                output.fill(0.0);
                next = CLOSED;
            }
        }
        gate.store(next, Release);
    }
}

/// While it lives, this thread reads subnormal floats as zero and writes
/// zero for them. On x86 each operation on one takes a microcode assist,
/// and RNNoise's and Opus's filters decay through them when the microphone
/// goes silent. The bits stay set for Sonora, whose own guard then changes
/// nothing. Elsewhere it does nothing.
#[cfg(all(
    any(target_arch = "x86", target_arch = "x86_64"),
    target_feature = "sse"
))]
mod flush {
    use std::arch::asm;

    /// MXCSR's flush-to-zero (bit 15) and denormals-are-zero (bit 6).
    const BITS: u32 = 0x8040;

    /// The thread's MXCSR from before, if this changed it.
    pub(super) struct Flush(Option<u32>);

    impl Flush {
        pub(super) fn new() -> Self {
            let before = read();
            if before & BITS == BITS {
                return Self(None);
            }
            write(before | BITS);
            Self(Some(before))
        }
    }

    impl Drop for Flush {
        fn drop(&mut self) {
            if let Some(before) = self.0 {
                write(before);
            }
        }
    }

    fn read() -> u32 {
        let mut word = 0;
        // SAFETY: `stmxcsr` stores MXCSR in the 4 bytes of `word`.
        unsafe {
            asm!("stmxcsr [{p}]", p = in(reg) &raw mut word, options(nostack, preserves_flags));
        }
        word
    }

    fn write(word: u32) {
        // SAFETY: `word` differs from what `read` gave only in `BITS`. What
        // runs meanwhile is audio DSP, which never tells a subnormal from
        // zero. WebRTC runs its audio pipeline with the same bits.
        unsafe {
            asm!("ldmxcsr [{p}]", p = in(reg) &raw const word, options(nostack, readonly, preserves_flags));
        }
    }
}

#[cfg(not(all(
    any(target_arch = "x86", target_arch = "x86_64"),
    target_feature = "sse"
)))]
mod flush {
    pub(super) struct Flush;

    impl Flush {
        pub(super) fn new() -> Self {
            Self
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::time::Duration;

    use super::*;
    use crate::backlog::Backlog;
    use crate::canceller::{BLANK, CHUNK};
    use crate::common::counting;

    const FRAMES: usize = 4;

    fn feed(callback: impl FnMut(Period<'_>) + Send + 'static) -> Feed {
        Feed::new(
            &Arc::new(Shared::new(Boundary::default(), callback)),
            FRAMES,
            Channels::Mono,
            Echo::Platform { levels: true },
        )
    }

    /// Runs a Feed with `echo` over a microphone of noise in periods of
    /// varied length, crossing the capture boundary before period
    /// `cross_at`. The callback plays a tone. Returns what the callback
    /// got, and what it played.
    fn echo_run(echo: Echo, cross_at: Option<usize>) -> (Vec<f32>, Vec<f32>) {
        use std::sync::Mutex;
        let got = Arc::new(Mutex::new((Vec::new(), Vec::new())));
        let mine = Arc::clone(&got);
        let mut phase = 0.0_f32;
        let boundary = Boundary::default();
        let shared = Arc::new(Shared::new(
            boundary.clone(),
            move |Period { input, output, .. }| {
                for sample in output.iter_mut() {
                    phase += 0.05;
                    *sample = [0.3 * phase.sin(); 2];
                }
                let mut got = mine.lock().unwrap();
                got.0.extend_from_slice(input);
                got.1.extend(output.iter().copied().map(mono));
            },
        ));
        let feed = Feed::new(&shared, 1024, Channels::Mono, echo);
        let mic = microphone();
        let mut at = 0;
        for (i, len) in PERIODS.iter().cycle().enumerate() {
            let Some(span) = mic.get(at..at + len) else {
                break;
            };
            if cross_at == Some(i) {
                boundary.cross();
            }
            feed.run(&mut vec![0.0; *len], |input, _| {
                input.copy_from_slice(span);
                true
            });
            at += len;
        }
        got.lock().unwrap().clone()
    }

    fn stereo(samples: &[f32]) -> Vec<Stereo> {
        samples.iter().map(|&s| [s; 2]).collect()
    }

    const PERIODS: [usize; 6] = [441, 512, 480, 1024, 256, 1];

    /// Two seconds of noise, the same each run.
    fn microphone() -> Vec<f32> {
        let mut state = 0x9e37_79b9_u32;
        (0..96_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                0.1 * (state as f32 / u32::MAX as f32 - 0.5)
            })
            .collect()
    }

    #[test]
    fn the_platform_path_and_no_cancellation_hand_the_microphone_on_untouched() {
        let mic = microphone();
        let mut fed = 0;
        for len in PERIODS.iter().cycle() {
            if fed + len > mic.len() {
                break;
            }
            fed += len;
        }
        for echo in [Echo::Platform { levels: true }, Echo::Off { levels: false }] {
            let (input, _) = echo_run(echo, None);
            assert_eq!(input.len(), fed, "{echo:?}");
            assert_eq!(input, mic[..fed], "{echo:?}");
        }
    }

    /// Each microphone sample goes through the canceller once and in order,
    /// and so does each sample played: a canceller fed the same streams
    /// once gives the same.
    #[test]
    fn the_software_path_cancels_each_sample_once() {
        let (input, output) = echo_run(Echo::Software, None);
        let mut mic = microphone();
        mic.truncate(input.len());
        let mut canceller = Canceller::new();
        let mut at = 0;
        for len in PERIODS.iter().cycle() {
            if at >= mic.len() {
                break;
            }
            let end = (at + len).min(mic.len());
            canceller.capture(&mut mic[at..end]);
            canceller.render(&stereo(&output[at..end]));
            at = end;
        }
        assert_ne!(input, microphone()[..input.len()], "nothing cancelled");
        assert_eq!(input, mic);
    }

    /// The microphone keeps hearing noise across the crossing: the silence
    /// ends within a chunk of its blank, and what it captured after the
    /// crossing goes on.
    #[test]
    fn a_crossing_silences_the_canceller_for_its_blank_alone() {
        let (input, _) = echo_run(Echo::Software, Some(20));
        let start: usize = PERIODS.iter().cycle().take(20).sum();
        let quiet = input[start..].iter().position(|&s| s != 0.0).unwrap();
        assert!((BLANK..BLANK + CHUNK).contains(&quiet), "{quiet}");
        let next = &input[start + quiet..start + quiet + CHUNK];
        assert!(next.iter().all(|&s| s != 0.0));
    }

    /// The talk key goes down after periods of `period` samples in which
    /// the microphone heard a 1 kHz tone, or silence when not `voiced`, and
    /// hears silence from then on. `during` a period, the press lands while
    /// the microphone is read, so that period was captured before it. The
    /// Feed runs the canceller in front of a Media. Returns what the
    /// callback got from the press on, and the frames the Port sent,
    /// decoded.
    fn press(voiced: bool, period: usize, during: bool) -> (Vec<f32>, Vec<f32>) {
        use std::f32::consts::PI;
        use std::sync::Mutex;

        use crate::{Decoder, FRAME, SAMPLE_RATE};
        let (mut media, mut port) = crate::media().unwrap();
        let talk = port.talk();
        talk.set(Some(false));
        let got = Arc::new(Mutex::new(Vec::new()));
        let mine = Arc::clone(&got);
        let shared = Arc::new(Shared::new(port.boundary(), move |period| {
            mine.lock().unwrap().extend_from_slice(period.input);
            media.process(period);
        }));
        let feed = Feed::new(&shared, period, Channels::Mono, Echo::Software);
        let mut decoder = Decoder::new().unwrap();
        let (mut sent, mut start) = (Vec::new(), 0);
        let pressed = 2 * SAMPLE_RATE as usize / period;
        for i in 0..=pressed + (15 * FRAME).div_ceil(period) {
            if i == pressed && !during {
                talk.set(Some(true));
                start = got.lock().unwrap().len();
            }
            feed.run(&mut vec![0.0; period], |input, _| {
                if i == pressed && during {
                    talk.set(Some(true));
                }
                for (j, sample) in input.iter_mut().enumerate() {
                    let t = (i * period + j) as f32 / SAMPLE_RATE as f32;
                    let tone = 0.1 * (2.0 * PI * 1000.0 * t).sin();
                    *sample = if voiced && i < pressed { tone } else { 0.0 };
                }
                true
            });
            if i == pressed && during {
                start = got.lock().unwrap().len();
            }
            port.collect(|_, packet| {
                let mut frame = [0.0; FRAME];
                decoder.decode(packet, &mut frame).unwrap();
                sent.extend_from_slice(&frame);
            });
        }
        let input = got.lock().unwrap().split_off(start);
        (input, sent)
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    /// Nothing the microphone captured before a press goes out after it,
    /// whether the press falls on a chunk's edge (480) or inside one, for
    /// periods shorter and longer than a chunk, between periods or during
    /// one: against a run that heard silence all along, what the callback
    /// gets and what the Port sends stay within 3 dB, or under -120 dBFS.
    #[test]
    fn nothing_captured_before_a_press_goes_out_after_it() {
        use crate::FRAME;
        let floor = |quiet: &[f32]| 2_f32.sqrt() * rms(quiet) + 1e-6;
        let periods = [480, 441, 256, 1024, 1056, 2180, 2181, 8192];
        for (period, during) in periods.into_iter().flat_map(|p| [(p, false), (p, true)]) {
            let at = format!("period {period}, during {during}");
            let (input, sent) = press(true, period, during);
            let (quiet_input, quiet_sent) = press(false, period, during);
            assert_eq!(input[..BLANK], quiet_input[..BLANK], "{at}");
            let windows = input.chunks(48).zip(quiet_input.chunks(48));
            for (i, (window, quiet)) in windows.enumerate() {
                let (got, floor) = (rms(window), floor(quiet));
                assert!(got <= floor, "{at}, window {i}: {got:e} > {floor:e}");
            }
            assert_eq!(sent.len(), quiet_sent.len(), "{at}");
            assert!(
                sent.len() >= 10 * FRAME,
                "{at}: {} frames",
                sent.len() / FRAME
            );
            for (i, (frame, quiet)) in sent.chunks(FRAME).zip(quiet_sent.chunks(FRAME)).enumerate()
            {
                let (got, floor) = (rms(frame), floor(quiet));
                assert!(got <= floor, "{at}, frame {i}: {got:e} > {floor:e}");
            }
        }
    }

    /// 2 s of recorded speech with a pause, `times` over, turned down 20 dB
    /// to about -40 dBFS: `silero/export.py fixture`.
    fn quiet_speech(times: usize) -> Vec<f32> {
        let pcm = include_bytes!("../silero/fixture.pcm").as_chunks().0.iter();
        let once: Vec<f32> = pcm
            .map(|b| 0.1 * f32::from(i16::from_le_bytes(*b)) / 32768.0)
            .collect();
        once.repeat(times)
    }

    /// 试音 over a microphone that hears no echo, as with headphones:
    /// recorded speech 20 dB down, the talk key down, so no gate decides.
    /// With `deaf`, the canceller runs ahead of the callback and hears
    /// silence played. Returns what plays.
    fn mic_test(deaf: bool) -> Vec<f32> {
        use std::sync::Mutex;

        let talk = quiet_speech(5);
        let (mut media, port) = crate::media().unwrap();
        port.mute().set(true);
        port.talk().set(Some(true));
        port.set_loopback(true);
        let played = Arc::new(Mutex::new(Vec::new()));
        let mine = Arc::clone(&played);
        let shared = Arc::new(Shared::new(port.boundary(), move |period| {
            media.process(Period {
                output: &mut *period.output,
                ..period
            });
            mine.lock()
                .unwrap()
                .extend(period.output.iter().copied().map(mono));
        }));
        let echo = if deaf {
            Echo::Off { levels: false }
        } else {
            Echo::Software
        };
        let feed = Feed::new(&shared, 480, Channels::Mono, echo);
        let mut canceller = Canceller::new();
        for span in talk.as_chunks::<480>().0 {
            feed.run(&mut [0.0; 480], |input, _| {
                input.copy_from_slice(span);
                if deaf {
                    canceller.capture(input);
                    canceller.render(&[[0.0; 2]; 480]);
                }
                true
            });
        }
        played.lock().unwrap().clone()
    }

    /// 试音 plays the user's own voice, which the microphone does not hear
    /// back, so the canceller must not take it for echo: what plays is
    /// what a canceller that hears silence played lets through. AEC3 that
    /// heard it turned 294 of 297 such frames down by 6 dB or more.
    #[test]
    fn the_canceller_does_not_take_the_mic_test_for_echo() {
        use crate::FRAME;
        let db = |x: &[f32]| 20.0 * rms(x).max(1e-6).log10();
        let (real, deaf) = (mic_test(false), mic_test(true));
        let half = real.len() / 2 / FRAME * FRAME;
        let mut drops: Vec<f32> = (real[half..].chunks(FRAME))
            .zip(deaf[half..].chunks(FRAME))
            .filter(|(_, deaf)| db(deaf) > -40.0)
            .map(|(real, deaf)| db(real) - db(deaf))
            .collect();
        drops.sort_by(f32::total_cmp);
        let (n, under) = (drops.len(), drops.iter().filter(|&&d| d < -6.0).count());
        let median = drops[n / 2];
        println!("{n} speech frames: median {median:.1} dB, {under} 6 dB down");
        assert!(n > 100, "{n} frames");
        assert!(median.abs() < 1.0, "median {median:.1} dB");
        assert!(under <= n / 50, "{under} of {n} frames 6 dB down");
    }

    #[test]
    fn a_failed_mic_reads_as_silence_with_the_canceller_too() {
        let quiet = Arc::new(AtomicBool::new(true));
        let seen = Arc::clone(&quiet);
        let shared = Arc::new(Shared::new(
            Boundary::default(),
            move |Period { input, output, .. }| {
                output.fill([0.1; 2]);
                seen.fetch_and(input.iter().all(|&s| s == 0.0), SeqCst);
            },
        ));
        let feed = Feed::new(&shared, 480, Channels::Mono, Echo::Software);
        for span in microphone().as_chunks::<480>().0 {
            feed.run(&mut [0.0; 480], |input, _| {
                input.copy_from_slice(span);
                true
            });
        }
        quiet.store(true, SeqCst);
        for _ in 0..100 {
            feed.run(&mut [0.0; 480], |input, _| {
                input.fill(0.5);
                false
            });
        }
        assert!(quiet.load(SeqCst));
    }

    #[test]
    fn each_feed_crosses_the_capture_boundary_before_its_unit_runs() {
        let boundary = Boundary::default();
        let shared = Arc::new(Shared::new(boundary.clone(), |_| {}));
        let before = boundary.epoch();
        let _first = Feed::new(&shared, FRAMES, Channels::Mono, Echo::Off { levels: false });
        let second = Feed::new(&shared, FRAMES, Channels::Mono, Echo::Off { levels: false });
        assert_eq!(boundary.epoch(), before + 2);
        // Each period's read gets the epoch as it is then.
        boundary.cross();
        let mut seen = None;
        second.run(&mut [0.0; FRAMES], |_, epoch| {
            seen = Some(epoch);
            true
        });
        assert_eq!(seen, Some(before + 3));
    }

    /// The gain in dB over the speech of one second, 12 s into quiet speech
    /// with the talk key down or up. Just before that second come a mute and
    /// a press of the key, which cross the capture boundary, and with
    /// `new_unit` another unit.
    fn gain_after(new_unit: bool, down: bool) -> f32 {
        use crate::{Decoder, FRAME, SAMPLE_RATE};
        let (mut media, mut port) = crate::media().unwrap();
        port.talk().set(Some(down));
        let shared = Arc::new(Shared::new(port.boundary(), move |period| {
            media.process(period)
        }));
        let unit = || Feed::new(&shared, FRAME, Channels::Mono, Echo::Off { levels: false });
        let (mut feed, mut decoder) = (unit(), Decoder::new().unwrap());
        let talk = quiet_speech(7);
        let change = 12 * SAMPLE_RATE as usize / FRAME;
        let (mut said, mut heard) = (Vec::new(), Vec::new());
        for (k, frame) in talk.chunks(FRAME).enumerate().take(change + 50) {
            if k == change {
                port.mute().set(true);
                feed.run(&mut [0.0; FRAME], |_, _| true);
                port.mute().set(false);
                port.talk().set(Some(false));
                port.talk().set(Some(true));
                if new_unit {
                    feed = unit();
                }
            }
            feed.run(&mut [0.0; FRAME], |input, _| {
                input.copy_from_slice(frame);
                true
            });
            port.collect(|_, packet| {
                let mut pcm = [0.0; FRAME];
                decoder.decode(packet, &mut pcm).unwrap();
                // Of the frames that hold words.
                if k >= change && rms(frame) > 0.003 {
                    said.extend_from_slice(frame);
                    heard.extend(pcm);
                }
            });
        }
        assert!(said.len() > 10 * FRAME, "{} samples", said.len());
        20.0 * (rms(&heard) / rms(&said)).log10()
    }

    #[test]
    fn the_gain_holds_on_one_unit_and_starts_anew_on_the_next() {
        let (kept, fresh) = (gain_after(false, true), gain_after(true, true));
        println!("after a mute and a press: {kept:.1} dB; a new unit: {fresh:.1} dB");
        assert!(kept > 10.0, "the gain went: {kept:.1} dB");
        assert!(fresh.abs() < 4.0, "the gain stayed: {fresh:.1} dB");
        let up = gain_after(false, false);
        assert!(up > 10.0, "the first talk: {up:.1} dB");
    }

    /// Media levels every microphone but one whose platform levels it.
    #[test]
    fn only_a_platform_that_levels_the_microphone_says_so() {
        for (echo, leveled) in [
            (Echo::Platform { levels: true }, true),
            (Echo::Platform { levels: false }, false),
            (Echo::Software, false),
            (Echo::Off { levels: true }, true),
            (Echo::Off { levels: false }, false),
        ] {
            let heard = Arc::new(AtomicUsize::new(0));
            let seen = Arc::clone(&heard);
            let shared = Arc::new(Shared::new(Boundary::default(), move |period| {
                seen.store(1 + usize::from(period.agc.is_none()), SeqCst);
            }));
            Feed::new(&shared, FRAMES, Channels::Mono, echo).run(&mut [0.0; FRAMES], |_, _| true);
            assert_eq!(heard.load(SeqCst), 1 + usize::from(leveled), "{echo:?}");
        }
    }

    /// The system may keep a unit it failed to dispose of, and the unit
    /// keeps the Shared: `close` alone gives back what the callback holds.
    #[test]
    fn close_drops_the_callback_while_a_unit_still_holds_the_shared() {
        struct Back(std::sync::mpsc::Sender<()>);
        impl Drop for Back {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (back, returned) = std::sync::mpsc::channel();
        let held = Back(back);
        let feed = feed(move |Period { output, .. }| {
            let _held = &held;
            output.fill([1.0; 2]);
        });
        let unit = Arc::clone(&feed.shared);
        unit.close();
        assert_eq!(returned.try_recv(), Ok(()), "the callback was kept");
        let mut output = [0.0; FRAMES];
        feed.run(&mut output, |_, _| true);
        assert_eq!(output, [0.0; FRAMES], "a call after close");
        feed.shared.close();
    }

    /// On x86 each operation on a subnormal float takes a microcode assist,
    /// and filters decay through them when the microphone goes silent. So
    /// the callback reads them as zero, and the thread's own mode comes
    /// back after.
    #[cfg(all(
        any(target_arch = "x86", target_arch = "x86_64"),
        target_feature = "sse"
    ))]
    #[test]
    fn the_callback_reads_subnormals_as_zero_on_x86() {
        use std::hint::black_box;
        use std::sync::atomic::AtomicU32;
        let product = || black_box(f32::MIN_POSITIVE / 4.0) * black_box(1.0);
        let seen = Arc::new(AtomicU32::new(u32::MAX));
        let mine = Arc::clone(&seen);
        let feed = feed(move |_| mine.store(product().to_bits(), SeqCst));
        feed.run(&mut [0.0; FRAMES], |_, _| true);
        assert_eq!(f32::from_bits(seen.load(SeqCst)), 0.0);
        assert_eq!(product(), f32::MIN_POSITIVE / 4.0, "after the period");
    }

    /// A second of a voice, and of a share whose sound is on the left
    /// alone, as a unit of `channels` plays them through a Media.
    fn device(channels: Channels, share: bool, echo: Echo) -> Vec<f32> {
        device_on(Playback::Unknown, false, channels, share, echo)
    }

    /// `device`, on a speaker of which `Shared` knows this.
    fn device_on(
        playback: Playback,
        one_channel: bool,
        channels: Channels,
        share: bool,
        echo: Echo,
    ) -> Vec<f32> {
        use crate::{Encoder, FRAME, MAX_PACKET};
        let (mut media, mut port) = crate::media().unwrap();
        let shared = Arc::new(Shared::new(port.boundary(), move |period| {
            media.process(period)
        }));
        shared.plays_on(playback);
        shared.has_one_channel(one_channel);
        let feed = Feed::new(&shared, FRAME, channels, echo);
        let mut encoder = match share {
            true => Encoder::share().unwrap(),
            false => Encoder::new(crate::DEFAULT_BITRATE).unwrap(),
        };
        let mut packet = [0; MAX_PACKET];
        let mut heard = Vec::new();
        for n in 0..50 {
            let tone = (n * FRAME..(n + 1) * FRAME).map(|i| 0.3 * (i as f32 * 0.06).sin());
            let pcm: Vec<f32> = match share {
                true => tone.flat_map(|s| [s, 0.0]).collect(),
                false => tone.collect(),
            };
            let len = encoder.encode(&pcm, &mut packet).unwrap();
            match share {
                true => port.deliver_share(1, n as u32, &packet[..len], Duration::ZERO),
                false => port.deliver(1, n as u32, &packet[..len]),
            }
            let mut output = vec![0.0; FRAME * channels.count()];
            feed.run(&mut output, |_, _| true);
            port.collect(|_, _| {});
            heard.extend(output);
        }
        // From 0.4 s on, past the start of the stream.
        heard.split_off(20 * FRAME * channels.count())
    }

    fn sides(output: &[f32]) -> [Vec<f32>; 2] {
        let frames = output.as_chunks::<2>().0;
        [0, 1].map(|side| frames.iter().map(|frame| frame[side]).collect())
    }

    /// With and without a canceller, whose reference is made of what plays.
    const ECHOES: [Echo; 2] = [Echo::Software, Echo::Off { levels: false }];

    #[test]
    fn a_share_with_sound_on_the_left_plays_on_the_left_alone() {
        for echo in ECHOES {
            let [left, right] = sides(&device(Channels::Stereo, true, echo)).map(|s| rms(&s));
            assert!((0.18..0.24).contains(&left), "{echo:?}: left {left}");
            assert!(right < 0.001, "{echo:?}: right {right}");
        }
    }

    #[test]
    fn a_voice_plays_the_same_on_both_sides_and_as_loud_on_one_channel() {
        for echo in ECHOES {
            let [left, right] = sides(&device(Channels::Stereo, false, echo));
            assert!((0.18..0.24).contains(&rms(&left)), "{echo:?}");
            assert_eq!(left, right, "{echo:?}");
            assert_eq!(left, device(Channels::Mono, false, echo), "{echo:?}");
        }
    }

    #[test]
    fn a_unit_with_one_channel_plays_the_mix_of_both_sides() {
        let [left, right] = sides(&device(Channels::Stereo, true, Echo::Software));
        let mix: Vec<f32> = left
            .iter()
            .zip(&right)
            .map(|(l, r)| 0.5 * (l + r))
            .collect();
        assert_eq!(device(Channels::Mono, true, Echo::Software), mix);
    }

    /// While its echo is cancelled, a loudspeaker plays the mix. One
    /// channel gets it anyhow.
    #[test]
    fn a_loudspeaker_whose_echo_is_cancelled_plays_the_mix_on_both_sides() {
        let platform = Echo::Platform { levels: true };
        let off = Echo::Off { levels: false };
        for (playback, one_channel, echo, apart) in [
            (Playback::Loudspeaker, false, platform, false),
            (Playback::Unknown, false, platform, true),
            (Playback::Ear, false, platform, true),
            (Playback::Ear, true, platform, false),
            (Playback::Loudspeaker, false, Echo::Software, false),
            (Playback::Unknown, false, Echo::Software, true),
            (Playback::Loudspeaker, false, off, true),
            (Playback::Unknown, true, off, false),
        ] {
            let what = format!("{playback:?} {one_channel} {echo:?}");
            let heard = device_on(playback, one_channel, Channels::Stereo, true, echo);
            let [left, right] = sides(&heard);
            if apart {
                assert!(rms(&left) > 0.18 && rms(&right) < 0.001, "{what}");
            } else {
                assert!((0.09..0.12).contains(&rms(&left)), "{what}");
                assert_eq!(left, right, "{what}");
            }
        }
    }

    #[test]
    fn a_speaker_that_refuses_stereo_opens_in_mono() {
        use Channels::{Mono, Stereo};
        for (wanted, takes, tried, got) in [
            (Stereo, &[Stereo, Mono][..], &[Stereo][..], Ok(Stereo)),
            (Stereo, &[Mono], &[Stereo, Mono], Ok(Mono)),
            (Stereo, &[], &[Stereo, Mono], Err(Mono)),
            (Mono, &[Stereo, Mono], &[Mono], Ok(Mono)),
        ] {
            let mut opens = Vec::new();
            let opened = wanted.or_mono(|channels| {
                opens.push(channels);
                takes
                    .contains(&channels)
                    .then_some(channels)
                    .ok_or(channels)
            });
            assert_eq!((opened, &opens[..]), (got, tried), "{wanted:?} {takes:?}");
        }
    }

    #[test]
    fn a_failed_mic_reads_as_silence() {
        let feed = feed(|Period { input, output, .. }| {
            for (output, input) in output.iter_mut().zip(input) {
                *output = [input + 1.0; 2];
            }
        });
        let mut output = [0.0; FRAMES];
        feed.run(&mut output, |input, _| {
            input.fill(0.5);
            false
        });
        assert_eq!(output, [1.0; FRAMES]);
    }

    #[test]
    fn a_period_longer_than_the_mic_buffer_plays_silence() {
        let feed = feed(|Period { output, .. }| output.fill([1.0; 2]));
        let mut output = [0.0; FRAMES + 1];
        feed.run(&mut output, |_, _| true);
        assert_eq!(output, [0.0; FRAMES + 1]);
    }

    #[test]
    fn a_panicking_callback_plays_silence_and_is_not_called_again() {
        let mut first = true;
        let feed = feed(move |Period { output, .. }| {
            output.fill([1.0; 2]);
            if mem::take(&mut first) {
                panic!("a bug in the callback");
            }
        });
        for _ in 0..2 {
            let mut output = [0.0; FRAMES];
            feed.run(&mut output, |_, _| true);
            assert_eq!(output, [0.0; FRAMES]);
        }
    }

    #[test]
    fn close_waits_for_a_running_callback_and_keeps_later_ones_out() {
        static PHASE: AtomicUsize = AtomicUsize::new(0);
        let feed = feed(|_| {
            PHASE.fetch_add(1, SeqCst);
            thread::sleep(Duration::from_millis(50));
            PHASE.fetch_add(1, SeqCst);
        });
        thread::scope(|scope| {
            scope.spawn(|| feed.run(&mut [0.0; FRAMES], |_, _| true));
            while PHASE.load(SeqCst) == 0 {
                thread::yield_now();
            }
            feed.shared.close();
            assert_eq!(PHASE.load(SeqCst), 2, "close returned during a call");
        });
        feed.run(&mut [0.0; FRAMES], |_, _| true);
        assert_eq!(PHASE.load(SeqCst), 2, "a call after close");
    }

    #[test]
    fn a_microphone_read_that_panics_plays_silence_and_lets_close_return() {
        let feed = feed(|Period { output, .. }| output.fill([1.0; 2]));
        let mut output = [0.0; FRAMES];
        feed.run(&mut output, |_, _| panic!("a bug in the microphone read"));
        assert_eq!(output, [0.0; FRAMES]);
        feed.run(&mut output, |_, _| true);
        assert_eq!(output, [0.0; FRAMES], "a call after the panic");
        let (closed, close) = std::sync::mpsc::channel();
        let shared = Arc::clone(&feed.shared);
        thread::spawn(move || {
            shared.close();
            let _ = closed.send(());
        });
        assert_eq!(close.recv_timeout(Duration::from_secs(1)), Ok(()));
    }

    /// All that runs in a period, over a real Media, but for the one buffer
    /// the canceller frees some 4 s in: mixed lengths, a mute, a failed
    /// microphone, and a unit that takes over.
    #[test]
    fn a_period_never_touches_the_heap() {
        let (mut media, mut port) = crate::media().unwrap();
        port.talk().set(Some(true));
        port.set_loopback(true);
        let shared = Arc::new(Shared::new(port.boundary(), move |period| {
            media.process(period)
        }));
        let mic = microphone();
        for echo in [Echo::Software, Echo::Off { levels: false }, Echo::Software] {
            let feed = Feed::new(&shared, 1024, Channels::Stereo, echo);
            let mut backlog = Backlog::new(8192, 1024);
            let (mut at, mut allocs, mut frees) = (0, 0, 0);
            for (i, len) in PERIODS.into_iter().cycle().take(600).enumerate() {
                port.mute().set((300..310).contains(&i));
                let mut out = [0.0; 2048];
                let ((), heap) = counting(|| {
                    feed.run(&mut out[..2 * len], |input, epoch| {
                        backlog.push(mic[at..at + len].iter().copied());
                        backlog.pull(input, epoch);
                        i % 50 != 7
                    })
                });
                (allocs, frees) = (allocs + heap.allocs, frees + heap.frees);
                at = (at + len) % (mic.len() - 1024);
                port.collect(|_, _| {});
            }
            let canceller = usize::from(echo == Echo::Software);
            assert!(
                allocs == 0 && frees <= canceller,
                "{echo:?}: {allocs}, {frees}"
            );
        }
    }
}
