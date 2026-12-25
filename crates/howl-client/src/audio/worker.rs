//! Off-loop worker that opens, switches, refreshes, and closes the platform's
//! `Duplex` without blocking the `howl-client` thread.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use howl_audio::{
    Boundary, Choice, Device, DeviceError, DeviceEvent, Direction, Duplex, LoopbackStop,
    Media as AudioMedia, Period, Stereo, devices,
};

use crate::view::AudioEvent;

/// How long a drop of the worker waits for it to end: past a Duplex's own
/// drop, which takes up to 2 s. A worker stuck in a platform call is left
/// to end alone.
const EXIT_WAIT: Duration = Duration::from_secs(3);

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
pub(super) struct Overrides {
    pub(super) input: Option<String>,
    pub(super) output: Option<String>,
}

/// Handle to a running duplex device (platform `Duplex` or a test fake).
/// Dropping it drops the callback it got, also when the system keeps a
/// unit it failed to dispose of.
pub(super) trait DeviceHandle: Send {
    fn choose(&self, choice: Choice);
}

impl DeviceHandle for Duplex {
    fn choose(&self, choice: Choice) {
        Duplex::choose(self, choice);
    }
}

pub(super) type EventCb = Box<dyn FnMut(DeviceEvent) + Send>;
pub(super) type AudioCb = Box<dyn FnMut(Period<'_>) + Send>;
pub(super) type Opener = Box<
    dyn FnMut(Choice, Boundary, EventCb, AudioCb) -> Result<Box<dyn DeviceHandle>, DeviceError>
        + Send,
>;
pub(super) type Lister = Box<dyn FnMut() -> Result<(Vec<Device>, Vec<Device>), DeviceError> + Send>;
pub(super) type ProcessTap =
    Box<dyn FnMut(&[f32], &mut [Stereo], &mut dyn FnMut(&[f32], &mut [Stereo])) + Send>;
/// An event and the device generation it belongs to.
pub(super) type Tagged = (u64, AudioEvent);

pub(super) fn platform_opener() -> Opener {
    Box::new(|choice, boundary, on_event, callback| {
        Duplex::open(choice, boundary, on_event, callback)
            .map(|duplex| Box::new(duplex) as Box<dyn DeviceHandle>)
    })
}

pub(super) fn platform_lister() -> Lister {
    Box::new(|| Ok((devices(Direction::Input)?, devices(Direction::Output)?)))
}

struct WorkerState {
    /// `Some(choice)` while a call is online or on its way back; `None` while closed.
    want: Option<Choice>,
    /// Per-run CLI choices that win over `want`.
    overrides: Overrides,
    /// Bumped on every change to `want` or `overrides`, so a choice made
    /// again, as after a failed open, opens again.
    request: u64,
    /// Settings asked for the device lists; it stays set until served.
    refresh: bool,
    stop: bool,
    /// The worker has ended.
    done: bool,
}

pub(super) struct WorkerControl {
    state: Mutex<WorkerState>,
    wake: Condvar,
    /// Bumped on each close, so the events of a device closed since are
    /// told from those of the next.
    device: AtomicU64,
}

impl WorkerControl {
    pub(super) fn new(overrides: Overrides, refresh: bool) -> Self {
        Self {
            state: Mutex::new(WorkerState {
                want: None,
                overrides,
                request: 0,
                refresh,
                stop: false,
                done: false,
            }),
            wake: Condvar::new(),
            device: AtomicU64::new(0),
        }
    }

    fn update(&self, change: impl FnOnce(&mut WorkerState)) {
        change(&mut lock(&self.state));
        self.wake.notify_all();
    }

    pub(super) fn choose(&self, choice: Choice) {
        self.update(|s| {
            s.want = Some(choice);
            s.request += 1;
        });
    }

    pub(super) fn close(&self) {
        self.update(|s| {
            self.device.fetch_add(1, Relaxed);
            s.want = None;
            s.request += 1;
        });
    }

    /// The device stays open, but what it reports from now on is over, as
    /// after a close; the next choice makes it current again.
    pub(super) fn retire(&self) {
        self.device.fetch_add(1, Relaxed);
    }

    pub(super) fn refresh(&self) {
        self.update(|s| s.refresh = true);
    }

    pub(super) fn idle(&self) -> bool {
        lock(&self.state).want.is_none()
    }

    /// The generation of the device the client wants now.
    pub(super) fn device(&self) -> u64 {
        self.device.load(Relaxed)
    }

    /// `/input` or `/output` on the CLI: the per-run override gives way to
    /// `uid` in one step, so no other device opens in between.
    #[cfg(feature = "cli")]
    pub(super) fn choose_for_run(&self, direction: Direction, uid: Option<String>) {
        self.update(|s| {
            let (side, wanted) = match direction {
                Direction::Input => (
                    &mut s.overrides.input,
                    s.want.as_mut().map(|c| &mut c.input),
                ),
                Direction::Output => (
                    &mut s.overrides.output,
                    s.want.as_mut().map(|c| &mut c.output),
                ),
            };
            *side = None;
            if let Some(wanted) = wanted {
                *wanted = uid;
                s.request += 1;
            }
        });
    }
}

/// Returns `(AudioMedia, Option<ProcessTap>)` back to the device worker when a
/// `Duplex` drops or fails to open, so reopening and retrying reuse the same
/// `AudioMedia` without any lock on the real-time audio thread.
struct CallbackGuard {
    state: Option<(Box<AudioMedia>, Option<ProcessTap>)>,
    ret: mpsc::Sender<(Box<AudioMedia>, Option<ProcessTap>)>,
}

impl CallbackGuard {
    fn call(&mut self, mut period: Period<'_>) {
        let Some((media, tap)) = &mut self.state else {
            return;
        };
        if let Some(tap) = tap {
            tap(period.input, period.output, &mut |input, output| {
                media.process(Period {
                    input,
                    output,
                    own: period.own.as_deref_mut(),
                    agc: period.agc.as_deref_mut(),
                    ..period
                })
            });
        } else {
            media.process(period);
        }
    }
}

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            let _ = self.ret.send(state);
        }
    }
}

pub(super) struct DeviceWorker {
    pub(super) control: Arc<WorkerControl>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for DeviceWorker {
    /// Takes at most `EXIT_WAIT`: an enumeration or an open that hangs in
    /// the system must not hang the client's exit.
    fn drop(&mut self) {
        self.control.update(|s| s.stop = true);
        let state = lock(&self.control.state);
        let (state, _) = (self.control.wake)
            .wait_timeout_while(state, EXIT_WAIT, |s| !s.done)
            .unwrap_or_else(PoisonError::into_inner);
        let done = state.done;
        drop(state);
        if let (true, Some(thread)) = (done, self.thread.take()) {
            let _ = thread.join();
        }
    }
}

pub(super) struct WorkerInit {
    pub(super) open: Opener,
    pub(super) list: Lister,
    pub(super) media: Box<AudioMedia>,
    pub(super) tap: Option<ProcessTap>,
    pub(super) boundary: Boundary,
    pub(super) loopback: LoopbackStop,
    pub(super) events: mpsc::Sender<Tagged>,
}

/// One step of work, taken from the state as it is when the worker looks.
enum Job {
    Apply {
        want: Option<Choice>,
        request: u64,
        device: u64,
    },
    List,
}

pub(super) fn spawn_worker(control: Arc<WorkerControl>, init: WorkerInit) -> DeviceWorker {
    let worker_control = Arc::clone(&control);
    let thread = thread::Builder::new()
        .name("howl-voice-device".into())
        .spawn(move || {
            run(&worker_control, init);
            worker_control.update(|s| s.done = true);
        })
        .expect("the OS starts a thread");
    DeviceWorker {
        control,
        thread: Some(thread),
    }
}

/// What `work` gives. A panic counts as a device that failed, as it does
/// on a Duplex's own thread, so the worker goes on: the user is told, and
/// the next choice or refresh tries again.
fn tried<T>(work: impl FnOnce() -> Result<T, DeviceError>) -> Result<T, DeviceError> {
    let failed = DeviceError::Os {
        step: "device worker",
        status: -1,
    };
    catch_unwind(AssertUnwindSafe(work)).unwrap_or(Err(failed))
}

/// Each job may block in the system, so the worker reads the state anew
/// after each one: a request made meanwhile is never lost or acted on late.
fn run(control: &WorkerControl, init: WorkerInit) {
    let WorkerInit {
        mut open,
        mut list,
        media,
        tap,
        boundary,
        loopback,
        events,
    } = init;
    let (back, returned) = mpsc::channel();
    let mut kept = Some((media, tap));
    let mut duplex: Option<Box<dyn DeviceHandle>> = None;
    // The device generation that the running Duplex's events carry.
    let tag = Arc::new(AtomicU64::new(0));
    let mut applied = 0;
    loop {
        let job = {
            let mut s = lock(&control.state);
            loop {
                if s.stop {
                    return;
                }
                if s.request != applied {
                    let want = s.want.clone().map(|mut choice| {
                        if let Some(input) = &s.overrides.input {
                            choice.input = Some(input.clone());
                        }
                        if let Some(output) = &s.overrides.output {
                            choice.output = Some(output.clone());
                        }
                        choice
                    });
                    let device = control.device();
                    break Job::Apply {
                        want,
                        request: s.request,
                        device,
                    };
                }
                if s.refresh {
                    s.refresh = false;
                    // A running Duplex reports its lists as they change.
                    if duplex.is_none() {
                        break Job::List;
                    }
                }
                s = control.wake.wait(s).unwrap_or_else(PoisonError::into_inner);
            }
        };
        match job {
            Job::List => {
                let event = match tried(&mut list) {
                    Ok((inputs, outputs)) => AudioEvent::Devices { inputs, outputs },
                    Err(error) => AudioEvent::Failed(error),
                };
                let _ = events.send((control.device(), event));
            }
            Job::Apply {
                want: None,
                request,
                ..
            } => {
                applied = request;
                // Its drop drops the callback, which hands the media back.
                duplex = None;
            }
            Job::Apply {
                want: Some(choice),
                request,
                device,
            } => {
                applied = request;
                tag.store(device, Relaxed);
                if let Some(handle) = &duplex {
                    handle.choose(choice);
                    continue;
                }
                let Some((media, tap)) = kept.take().or_else(|| returned.try_recv().ok()) else {
                    let lost = DeviceError::Os {
                        step: "audio callback",
                        status: -1,
                    };
                    let _ = events.send((device, AudioEvent::Failed(lost)));
                    continue;
                };
                let mut guard = CallbackGuard {
                    state: Some((media, tap)),
                    ret: back.clone(),
                };
                let (to, tag, loopback) = (events.clone(), Arc::clone(&tag), loopback.clone());
                let on_event: EventCb = Box::new(move |event| {
                    // 试音 waits for the core to see where it would play.
                    if !matches!(
                        event,
                        DeviceEvent::Devices { .. } | DeviceEvent::Microphone { .. }
                    ) {
                        loopback.stop();
                    }
                    let _ = to.send((tag.load(Relaxed), event));
                });
                let callback: AudioCb = Box::new(move |period| guard.call(period));
                match tried(|| open(choice, boundary.clone(), on_event, callback)) {
                    Ok(handle) => duplex = Some(handle),
                    Err(error) => {
                        let _ = events.send((device, AudioEvent::Failed(error)));
                    }
                }
            }
        }
    }
}
