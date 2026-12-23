//! What a Duplex, the system's notifications and the device backend share:
//! the Choice and the flags that say when the backend looks again.

use std::mem;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::turn::Turn;
use crate::{Choice, Device, DeviceError, DeviceEvent, lock};

/// Reports to the app's `on_event` until the Duplex drops.
pub(crate) type Emit = Box<dyn FnMut(DeviceEvent) + Send>;

/// What a platform runs on the Duplex's thread. Dropping it stops its audio
/// and gives up the Turn.
pub(crate) trait Backend {
    /// Keeps audio on what `choice` asks for, reports what it finds, and
    /// says when to look again. `chosen` says `choose` asked, so the result
    /// is reported even when nothing changed.
    fn follow(&mut self, choice: Choice, chosen: bool) -> Wait;
}

/// Tracks the last emitted device lists, route, and failure so repeated
/// follower ticks do not re-emit unchanged events.
pub(crate) struct ReportState<L> {
    emit: Emit,
    listed: Option<L>,
    /// The last `Switched` or `SpeakerOnly`.
    route: Option<DeviceEvent>,
    failed: Option<DeviceError>,
}

impl<L: PartialEq> ReportState<L> {
    pub(crate) fn new(emit: Emit) -> Self {
        Self {
            emit,
            listed: None,
            route: None,
            failed: None,
        }
    }

    pub(crate) fn emit(&mut self, event: DeviceEvent) {
        (self.emit)(event);
    }

    pub(crate) fn emit_devices(
        &mut self,
        listed: L,
        split: impl FnOnce(&L) -> (Vec<Device>, Vec<Device>),
    ) {
        if self.listed.as_ref() != Some(&listed) {
            let (inputs, outputs) = split(&listed);
            self.emit(DeviceEvent::Devices { inputs, outputs });
            self.listed = Some(listed);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn emit_switched(&mut self, route: (Device, Device), force: bool) {
        let (input, output) = route;
        self.emit_running(DeviceEvent::Switched { input, output }, force);
    }

    /// Reports `running`, a `Switched` or a `SpeakerOnly`.
    pub(crate) fn emit_running(&mut self, running: DeviceEvent, force: bool) {
        if force || self.route.as_ref() != Some(&running) {
            self.route = Some(running.clone());
            self.emit(running);
        }
    }

    pub(crate) fn emit_failed(&mut self, error: DeviceError, force: bool) {
        if force || self.failed != Some(error) {
            self.emit(DeviceEvent::Failed(error));
        }
        self.failed = Some(error);
    }

    pub(crate) fn clear_failed(&mut self) -> bool {
        self.failed.take().is_some()
    }

    #[allow(dead_code)]
    pub(crate) fn clear_route(&mut self) {
        self.route = None;
    }
}

/// When the follower looks again, besides on a `choose` or a drop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Wait {
    /// When to look anyway.
    pub(crate) at: Option<Instant>,
    /// How long a change waits for the rest of its burst before the look.
    /// None leaves changes to `at`.
    pub(crate) change: Option<Duration>,
}
/// What the Duplex, the system's notifications and the follower share.
pub(crate) struct Control {
    state: Mutex<State>,
    wake: Condvar,
}

/// Flags, not thread wakes, so no wake is lost while the follower is busy.
pub(crate) struct State {
    pub(crate) choice: Choice,
    /// `choose` ran since the follower last looked.
    pub(crate) chosen: bool,
    /// A device came or went, a default changed, or the audio broke, since
    /// then.
    pub(crate) changed: bool,
    pub(crate) stop: bool,
    /// The follower has ended, and its audio is gone.
    pub(crate) done: bool,
}

impl Control {
    pub(crate) fn new(choice: Choice) -> Self {
        let state = State {
            choice,
            // The first look reports what it finds.
            chosen: true,
            changed: false,
            stop: false,
            done: false,
        };
        Self {
            state: Mutex::new(state),
            wake: Condvar::new(),
        }
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    pub(crate) fn set(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state());
        self.wake.notify_all();
    }

    pub(crate) fn stopped(&self) -> bool {
        self.state().stop
    }

    pub(crate) fn stop(&self) {
        self.set(|state| state.stop = true);
        // The follower may be waiting for its turn.
        Turn::wake();
    }

    pub(crate) fn choose(&self, choice: Choice) {
        self.set(|state| {
            state.choice = choice;
            state.chosen = true;
        });
    }

    /// `on_event`, which reports nothing once the Duplex drops: its owner
    /// may have dropped what it reports to.
    pub(crate) fn reporter(
        self: &Arc<Self>,
        mut on_event: impl FnMut(DeviceEvent) + Send + 'static,
    ) -> Emit {
        let control = Arc::clone(self);
        Box::new(move |event| {
            if !control.stopped() {
                on_event(event);
            }
        })
    }

    /// Waits `settle` for the rest of a change's burst, unless a stop or a
    /// `choose` comes first.
    pub(crate) fn settle<'a>(
        &self,
        state: MutexGuard<'a, State>,
        settle: Duration,
    ) -> MutexGuard<'a, State> {
        let settled = self
            .wake
            .wait_timeout_while(state, settle, |state| !state.stop && !state.chosen);
        settled.unwrap_or_else(PoisonError::into_inner).0
    }

    /// Ends a wait: the Choice, and whether `choose` asked.
    pub(crate) fn look(mut state: MutexGuard<'_, State>) -> (Choice, bool) {
        state.changed = false;
        (state.choice.clone(), mem::take(&mut state.chosen))
    }

    /// Waits until the follower should look, and returns the Choice and
    /// whether `choose` asked. None once the Duplex drops.
    pub(crate) fn next(&self, wait: Wait) -> Option<(Choice, bool)> {
        let mut state = self.state();
        loop {
            let now = Instant::now();
            if state.stop {
                return None;
            }
            if state.chosen || wait.at.is_some_and(|at| at <= now) {
                break;
            }
            if let (true, Some(settle)) = (state.changed, wait.change) {
                state = self.settle(state, settle);
                if state.stop {
                    return None;
                }
                break;
            }
            state = match wait.at {
                Some(at) => {
                    let waited = self.wake.wait_timeout(state, at - now);
                    waited.unwrap_or_else(PoisonError::into_inner).0
                }
                None => self
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
        Some(Self::look(state))
    }

    /// Whether the follower ended within `limit`.
    pub(crate) fn wait_done(&self, limit: Duration) -> bool {
        let state = self.state();
        let done = self
            .wake
            .wait_timeout_while(state, limit, |state| !state.done);
        done.unwrap_or_else(PoisonError::into_inner).0.done
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    const SETTLE: Duration = Duration::from_millis(100);
    /// A wait for a change, as a desktop with audio makes.
    const CHANGE: Wait = Wait {
        at: None,
        change: Some(SETTLE),
    };

    fn until(at: Instant, change: Option<Duration>) -> Wait {
        Wait {
            at: Some(at),
            change,
        }
    }

    fn change(control: &Control) {
        control.set(|state| state.changed = true);
    }

    fn input_choice(uid: &str) -> Choice {
        Choice {
            input: Some(uid.into()),
            output: None,
            ..Choice::default()
        }
    }

    /// Runs `next(wait)` on another thread, does `then` 20 ms in, and
    /// returns what `next` returned and how long after `then` it did.
    fn waited(
        control: &Arc<Control>,
        wait: Wait,
        then: impl FnOnce(),
    ) -> (Option<(Choice, bool)>, Duration) {
        let waiter = Arc::clone(control);
        let (done, woke) = mpsc::channel();
        thread::spawn(move || {
            let result = waiter.next(wait);
            let _ = done.send((Instant::now(), result));
        });
        thread::sleep(Duration::from_millis(20));
        let at = Instant::now();
        then();
        let (woke_at, result) = woke.recv_timeout(Duration::from_secs(1)).unwrap();
        (result, woke_at.saturating_duration_since(at))
    }

    #[test]
    fn a_stop_that_comes_before_the_follower_waits_ends_it() {
        let control = Control::new(Choice::default());
        control.stop();
        assert_eq!(control.next(CHANGE), None);
    }

    #[test]
    fn choose_wakes_a_waiting_follower_with_the_new_choice() {
        let control = Arc::new(Control::new(Choice::default()));
        let first = Some((Choice::default(), true));
        assert_eq!(control.next(CHANGE), first);
        let far = Instant::now() + Duration::from_secs(60);
        for wait in [CHANGE, until(far, None), until(far, Some(Duration::ZERO))] {
            let choice = input_choice("headset");
            let (woke, _) = waited(&control, wait, || control.choose(choice.clone()));
            assert_eq!(woke, Some((choice, true)), "{wait:?}");
        }
    }

    #[test]
    fn a_change_wakes_the_follower_after_its_settle() {
        let control = Arc::new(Control::new(Choice::default()));
        control.next(CHANGE);
        change(&control);
        let start = Instant::now();
        assert_eq!(control.next(CHANGE), Some((Choice::default(), false)));
        assert!(start.elapsed() >= SETTLE, "{:?}", start.elapsed());
        assert!(!control.state().changed, "a look takes the change");
        let far = Instant::now() + Duration::from_secs(60);
        let at_once = until(far, Some(Duration::ZERO));
        let (woke, after) = waited(&control, at_once, || change(&control));
        assert_eq!(woke, Some((Choice::default(), false)));
        assert!(after < SETTLE / 2, "{after:?}");
        control.stop();
        assert_eq!(control.next(CHANGE), None);
    }

    #[test]
    fn a_timed_wait_ends_at_its_time_and_one_without_change_ignores_them() {
        let control = Control::new(Choice::default());
        control.next(CHANGE);
        let wait = Duration::from_millis(50);
        for (settle, changed) in [(Some(SETTLE), false), (None, false), (None, true)] {
            if changed {
                change(&control);
            }
            let start = Instant::now();
            let woke = control.next(until(start + wait, settle));
            assert_eq!(woke, Some((Choice::default(), false)));
            let took = start.elapsed();
            assert!(
                took >= wait && took < wait + SETTLE / 2,
                "changed={changed}: {took:?}"
            );
        }
    }

    #[test]
    fn choose_and_stop_cut_a_settle_short() {
        let control = Arc::new(Control::new(Choice::default()));
        control.next(CHANGE);
        change(&control);
        let choice = input_choice("headset");
        let (woke, after) = waited(&control, CHANGE, || control.choose(choice.clone()));
        assert_eq!(woke, Some((choice, true)));
        assert!(after < SETTLE / 2, "choose waited for SETTLE: {after:?}");
        change(&control);
        let (woke, after) = waited(&control, CHANGE, || control.stop());
        assert_eq!(woke, None);
        assert!(after < SETTLE / 2, "stop waited for SETTLE: {after:?}");
    }
}
