//! The Duplex's callback, which outlives each unit, and the gate that lets
//! one period at a time call it. Every platform's units run it.

#![warn(clippy::undocumented_unsafe_blocks)]

use std::cell::UnsafeCell;
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::*};
use std::thread;

use crate::Boundary;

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

/// One unit's way into the callback: the Duplex's Shared, and a microphone
/// buffer, allocated before the unit starts, that a period touches only
/// inside the gate of that Shared.
pub(crate) struct Feed {
    shared: Arc<Shared>,
    input: UnsafeCell<Box<[f32]>>,
}

// SAFETY: a period touches `input` only inside the gate of `shared`.
unsafe impl Sync for Feed {}

impl Feed {
    /// A new unit's microphone does not follow what the last one captured,
    /// so this crosses the capture boundary before the unit's first period.
    pub(crate) fn new(shared: &Arc<Shared>, frames: usize) -> Self {
        shared.boundary.cross();
        Self {
            shared: Arc::clone(shared),
            input: UnsafeCell::new(vec![0.0; frames].into()),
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
        let (input, callback) =
            unsafe { (&mut *self.input.get(), &mut *self.shared.callback.get()) };
        let mut next = OPEN;
        if let (Some(input), Some(callback)) = (input.get_mut(..output.len()), callback) {
            // After a panic, the callback's state or the microphone may be
            // broken, so the gate stays closed. A panic that left it
            // IN_CALL would keep `close` waiting forever.
            let epoch = self.shared.boundary.epoch();
            let result = panic::catch_unwind(AssertUnwindSafe(|| {
                if !pull(input, epoch) {
                    input.fill(0.0);
                }
                callback(input, output)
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
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use super::*;

    const FRAMES: usize = 4;

    fn feed(callback: impl FnMut(&[f32], &mut [f32]) + Send + 'static) -> Feed {
        Feed::new(
            &Arc::new(Shared::new(Boundary::default(), callback)),
            FRAMES,
        )
    }

    #[test]
    fn each_feed_crosses_the_capture_boundary_before_its_unit_runs() {
        let boundary = Boundary::default();
        let shared = Arc::new(Shared::new(boundary.clone(), |_, _| {}));
        let before = boundary.epoch();
        let _first = Feed::new(&shared, FRAMES);
        let second = Feed::new(&shared, FRAMES);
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
