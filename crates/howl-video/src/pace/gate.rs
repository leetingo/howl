//! The pacer for a source whose last picture must not be lost.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::Pacer;
use crate::lock;

/// Holds a share to its frame rate. A picture that comes early is held
/// back, and goes once a frame's time passed with no newer one: a screen
/// that stands still gives no other. A source that runs gives its next one
/// sooner than that, so its held ones never go in place of newer ones.
pub(crate) struct Gate {
    shared: Arc<Shared>,
    /// Lets held pictures go, until the gate drops.
    thread: Option<JoinHandle<()>>,
}

struct Shared {
    /// Held while a picture goes, so that none goes after a newer one.
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    pacer: Pacer,
    /// The time of the picture held back, and when it goes.
    held: Option<(Duration, Instant)>,
    ended: bool,
}

impl Gate {
    /// Lets `fps` pictures a second through at most. `go` encodes the last
    /// picture that `picture` said to keep.
    pub(crate) fn new(fps: u32, go: impl Fn() + Send + 'static) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                pacer: Pacer::new(fps),
                held: None,
                ended: false,
            }),
            changed: Condvar::new(),
        });
        let held = shared.clone();
        let thread = thread::Builder::new()
            .name("howl-pace".into())
            .spawn(move || held.run(&go))
            .ok();
        Self { shared, thread }
    }

    /// Runs `take` for a picture from `time`, with whether it goes to the
    /// encoder now or is only kept, for `go`. One with no time goes.
    pub(crate) fn picture(&self, time: Option<Duration>, take: impl FnOnce(bool)) {
        let mut state = lock(&self.shared.state);
        let goes = time.is_none_or(|time| state.pacer.admit(time));
        let until = Instant::now() + state.pacer.interval;
        state.held = time.filter(|_| !goes).map(|time| (time, until));
        if !goes {
            self.shared.changed.notify_one();
        }
        take(goes);
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        lock(&self.shared.state).ended = true;
        self.shared.changed.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Shared {
    fn run(&self, go: &impl Fn()) {
        let mut state = lock(&self.state);
        while !state.ended {
            let Some((time, until)) = state.held else {
                state = (self.changed.wait(state)).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            let left = until.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                let woke = self.changed.wait_timeout(state, left);
                state = woke.unwrap_or_else(PoisonError::into_inner).0;
                continue;
            }
            state.held = None;
            // It takes a slot, as each picture that goes does.
            let goes_at = time + state.pacer.interval;
            state.pacer.admit(goes_at);
            go();
        }
    }
}
