//! The Duplex's callback, which outlives each unit, and the gate that lets
//! one period at a time call it. Every platform's units run it.

#![warn(clippy::undocumented_unsafe_blocks)]

use std::cell::UnsafeCell;
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::*};
use std::thread;

use crate::{Boundary, Canceller};

/// Gate states. A period enters only from OPEN, and nothing leaves CLOSED.
const OPEN: u8 = 0;
const IN_CALL: u8 = 1;
const CLOSED: u8 = 2;

type Callback = Box<dyn FnMut(&[f32], &mut [f32]) + Send>;

/// What outlives each unit: the callback, which holds the call's state, and
/// the gate that lets one period at a time touch it, whichever unit runs it.
pub(crate) struct Shared {
    gate: AtomicU8,
    boundary: Boundary,
    /// `None` once `close` dropped it.
    callback: UnsafeCell<Option<Callback>>,
    /// A closer has taken the callback.
    dropped: AtomicBool,
}

// SAFETY: the gate lets one thread at a time touch `callback`.
unsafe impl Sync for Shared {}

impl Shared {
    pub(crate) fn new(
        boundary: Boundary,
        callback: impl FnMut(&[f32], &mut [f32]) + Send + 'static,
    ) -> Self {
        Self {
            gate: AtomicU8::new(OPEN),
            boundary,
            callback: UnsafeCell::new(Some(Box::new(callback))),
            dropped: AtomicBool::new(false),
        }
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

/// Who removes the speaker's echo from a unit's microphone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Echo {
    /// The platform's voice processing, before the samples reach the
    /// callback.
    #[allow(dead_code, reason = "Windows opens units with Software or Off")]
    Platform,
    /// A `Canceller` of the unit's own, between the microphone and the
    /// callback, fed what the callback plays.
    Software,
    /// Nothing: the owner turned echo cancellation off.
    #[allow(dead_code, reason = "macOS and iOS bypass VPIO instead")]
    Off,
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
    /// One per unit, so a new device starts with a canceller that has
    /// learned nothing, built off the audio thread.
    canceller: Option<Box<Canceller>>,
    /// The capture boundary's epoch at the last period.
    epoch: u64,
}

// SAFETY: a period touches `capture` only inside the gate of `shared`.
unsafe impl Sync for Feed {}

impl Feed {
    /// A new unit's microphone does not follow what the last one captured,
    /// so this crosses the capture boundary before the unit's first period.
    pub(crate) fn new(shared: &Arc<Shared>, frames: usize, echo: Echo) -> Self {
        shared.boundary.cross();
        let canceller = (echo == Echo::Software).then(|| Box::new(Canceller::new()));
        Self {
            shared: Arc::clone(shared),
            capture: UnsafeCell::new(Capture {
                input: vec![0.0; frames].into(),
                canceller,
                epoch: shared.boundary.epoch(),
            }),
        }
    }

    /// Runs one period. `output` arrives silent, and `pull` fills its
    /// argument with the period's microphone samples or returns false; it
    /// gets the capture boundary's epoch, so a backlog drops what it held
    /// from before a crossing. A period longer than the buffer plays
    /// silence.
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
            canceller,
            epoch: last,
        } = capture;
        if let (Some(input), Some(callback)) = (input.get_mut(..output.len()), callback) {
            // After a panic, the callback's state or the microphone may be
            // broken, so the gate stays closed. A panic that left it
            // IN_CALL would keep `close` waiting forever.
            let epoch = self.shared.boundary.epoch();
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
                callback(input, output);
                if let Some(canceller) = canceller {
                    canceller.render(output);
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::time::Duration;

    use super::*;
    use crate::canceller::{BLANK, CHUNK};

    const FRAMES: usize = 4;

    fn feed(callback: impl FnMut(&[f32], &mut [f32]) + Send + 'static) -> Feed {
        Feed::new(
            &Arc::new(Shared::new(Boundary::default(), callback)),
            FRAMES,
            Echo::Platform,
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
        let shared = Arc::new(Shared::new(boundary.clone(), move |input, output| {
            for sample in output.iter_mut() {
                phase += 0.05;
                *sample = 0.3 * phase.sin();
            }
            let mut got = mine.lock().unwrap();
            got.0.extend_from_slice(input);
            got.1.extend_from_slice(output);
        }));
        let feed = Feed::new(&shared, 1024, echo);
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
        for echo in [Echo::Platform, Echo::Off] {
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
            canceller.render(&output[at..end]);
            at = end;
        }
        assert_ne!(input, microphone()[..input.len()], "nothing cancelled");
        assert_eq!(input, mic);
    }

    /// The microphone keeps hearing noise across the crossing: the silence
    /// ends, and what it captured after the crossing goes on.
    #[test]
    fn a_crossing_silences_the_canceller_for_its_blank_alone() {
        let (input, _) = echo_run(Echo::Software, Some(20));
        let start: usize = PERIODS.iter().cycle().take(20).sum();
        assert!(input[start..start + BLANK].iter().all(|&s| s == 0.0));
        let next = &input[start + BLANK..start + BLANK + CHUNK];
        assert!(next.iter().all(|&s| s != 0.0));
    }

    /// The talk key goes down after periods of `period` samples in which
    /// the microphone heard a 1 kHz tone, or silence when not `voiced`, and
    /// hears silence from then on. The Feed runs the canceller in front of
    /// a Media. Returns what the callback got from the press on, and the
    /// frames the Port sent, decoded.
    fn press(voiced: bool, period: usize) -> (Vec<f32>, Vec<f32>) {
        use std::f32::consts::PI;
        use std::sync::Mutex;

        use crate::{Decoder, FRAME, SAMPLE_RATE};
        let (mut media, mut port) = crate::media().unwrap();
        let talk = port.talk();
        talk.set(Some(false));
        let got = Arc::new(Mutex::new(Vec::new()));
        let mine = Arc::clone(&got);
        let shared = Arc::new(Shared::new(port.boundary(), move |input, output| {
            mine.lock().unwrap().extend_from_slice(input);
            media.process(input, output);
        }));
        let feed = Feed::new(&shared, 1024, Echo::Software);
        let mut decoder = Decoder::new().unwrap();
        let (mut sent, mut start) = (Vec::new(), 0);
        let pressed = 2 * SAMPLE_RATE as usize / period;
        for i in 0..pressed + 30 {
            if i == pressed {
                talk.set(Some(true));
                start = got.lock().unwrap().len();
            }
            feed.run(&mut vec![0.0; period], |input, _| {
                for (j, sample) in input.iter_mut().enumerate() {
                    let t = (i * period + j) as f32 / SAMPLE_RATE as f32;
                    let tone = 0.1 * (2.0 * PI * 1000.0 * t).sin();
                    *sample = if voiced && i < pressed { tone } else { 0.0 };
                }
                true
            });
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
    /// whether the press falls on a chunk's edge (480) or inside one (441):
    /// against a run that heard silence all along, what the callback gets
    /// and what the Port sends stay within 3 dB, or under -120 dBFS.
    #[test]
    fn nothing_captured_before_a_press_goes_out_after_it() {
        use crate::FRAME;
        let floor = |quiet: &[f32]| 2_f32.sqrt() * rms(quiet) + 1e-6;
        for period in [480, 441] {
            let (input, sent) = press(true, period);
            let (quiet_input, quiet_sent) = press(false, period);
            assert_eq!(input[..BLANK], quiet_input[..BLANK], "period {period}");
            let windows = input.chunks(48).zip(quiet_input.chunks(48));
            for (i, (window, quiet)) in windows.enumerate() {
                let (got, floor) = (rms(window), floor(quiet));
                assert!(
                    got <= floor,
                    "period {period}, window {i}: {got:e} > {floor:e}"
                );
            }
            assert_eq!(sent.len(), quiet_sent.len());
            assert!(sent.len() >= 10 * FRAME, "{} frames", sent.len() / FRAME);
            for (i, (frame, quiet)) in sent.chunks(FRAME).zip(quiet_sent.chunks(FRAME)).enumerate()
            {
                let (got, floor) = (rms(frame), floor(quiet));
                assert!(
                    got <= floor,
                    "period {period}, frame {i}: {got:e} > {floor:e}"
                );
            }
        }
    }

    #[test]
    fn a_failed_mic_reads_as_silence_with_the_canceller_too() {
        let quiet = Arc::new(AtomicBool::new(true));
        let seen = Arc::clone(&quiet);
        let shared = Arc::new(Shared::new(Boundary::default(), move |input, output| {
            output.fill(0.1);
            seen.fetch_and(input.iter().all(|&s| s == 0.0), SeqCst);
        }));
        let feed = Feed::new(&shared, 480, Echo::Software);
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
        let shared = Arc::new(Shared::new(boundary.clone(), |_, _| {}));
        let before = boundary.epoch();
        let _first = Feed::new(&shared, FRAMES, Echo::Platform);
        let second = Feed::new(&shared, FRAMES, Echo::Platform);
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
        let feed = feed(move |_, output| {
            let _held = &held;
            output.fill(1.0);
        });
        let unit = Arc::clone(&feed.shared);
        unit.close();
        assert_eq!(returned.try_recv(), Ok(()), "the callback was kept");
        let mut output = [0.0; FRAMES];
        feed.run(&mut output, |_, _| true);
        assert_eq!(output, [0.0; FRAMES], "a call after close");
        feed.shared.close();
    }

    #[test]
    fn a_failed_mic_reads_as_silence() {
        let feed = feed(|input, output| {
            for (output, input) in output.iter_mut().zip(input) {
                *output = input + 1.0;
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
        let feed = feed(|_, output| output.fill(1.0));
        let mut output = [0.0; FRAMES + 1];
        feed.run(&mut output, |_, _| true);
        assert_eq!(output, [0.0; FRAMES + 1]);
    }

    #[test]
    fn a_panicking_callback_plays_silence_and_is_not_called_again() {
        let mut first = true;
        let feed = feed(move |_, output| {
            output.fill(1.0);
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
        let feed = feed(|_, _| {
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
        let feed = feed(|_, output| output.fill(1.0));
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
}
