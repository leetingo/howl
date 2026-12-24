//! Android's follower: it moves the call to the output the Choice asks for
//! and keeps streams open there. `android` gives it the streams and the
//! routes, and tests give it fakes on any machine.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::android_routes::{self, Listing, Steer};
use crate::callback::Shared;
use crate::control::{Control, Emit, ReportState};
use crate::permission::Permission;
use crate::turn::Turn;
use crate::{Choice, Device, DeviceError, DeviceEvent, lock};

/// How often a Duplex without streams tries again.
const RETRY: Duration = Duration::from_secs(1);
/// Streams without a speaker period for this long are opened again.
const STALL: Duration = Duration::from_secs(1);
/// How long a communication device set has to become the one calls use
/// before it is set again. A Bluetooth call link takes seconds.
const SETTLE: Duration = Duration::from_secs(5);

/// What the speaker's callback and the streams' error callback tell the
/// follower.
pub(crate) struct Health {
    epoch: Instant,
    /// When the last speaker period came, in nanoseconds since `epoch`, so
    /// the follower sees the streams stall.
    last: AtomicU64,
    /// Set when a stream fails or a microphone read fails, so the follower
    /// opens new streams.
    pub(crate) broken: AtomicBool,
    pub(crate) control: Arc<Control>,
}

impl Health {
    pub(crate) fn new(control: &Arc<Control>) -> Self {
        Self {
            epoch: Instant::now(),
            last: AtomicU64::new(0),
            broken: AtomicBool::new(false),
            control: Arc::clone(control),
        }
    }

    /// Marks the streams broken and wakes the follower. It locks, so the
    /// speaker's callback only marks them.
    fn report(&self) {
        self.broken.store(true, SeqCst);
        self.control.set(|state| state.changed = true);
    }

    pub(crate) fn beat(&self) {
        self.last
            .store(self.epoch.elapsed().as_nanos() as u64, Relaxed);
    }

    fn last(&self) -> Instant {
        self.epoch + Duration::from_nanos(self.last.load(Relaxed))
    }
}

/// A microphone and a speaker as the follower sees them.
pub(crate) trait Pair {
    /// The device ids the microphone and the speaker run on.
    fn ids(&self) -> (i32, i32);
    fn has_mic(&self) -> bool;
}

/// Lists the devices and routes calls; tests list and route fakes.
pub(crate) trait Router {
    fn listing(&mut self) -> Listing;
    /// Routes calls to the communication device `id`, or to Android's pick.
    fn steer(&mut self, id: Option<i32>);
}

/// Opens streams; tests open fakes.
pub(crate) trait Opener<S: Pair> {
    /// Opens the speaker on the device `speaker`, 0 for Android's pick. If
    /// the microphone fails, opens the speaker alone and returns the
    /// microphone's error alongside it.
    fn open(
        &mut self,
        speaker: i32,
        want_mic: bool,
        cancel_echo: bool,
        shared: &Arc<Shared>,
        health: &Arc<Health>,
    ) -> Result<(S, Option<DeviceError>), DeviceError>;

    /// Tries to add a microphone to a running speaker-only pair without
    /// dropping `current` if the microphone fails. Returns `Ok(Err(e))`
    /// when the microphone failed and a speaker plays on alone, `Ok(Ok(()))`
    /// when `current` was replaced with a full pair, or `Err(e)` if
    /// replacing the speaker itself failed (leaving `current` as `None`).
    fn add_mic(
        &mut self,
        current: &mut Option<S>,
        speaker: i32,
        cancel_echo: bool,
        shared: &Arc<Shared>,
        health: &Arc<Health>,
        reset_errors: impl FnOnce(),
    ) -> Result<Result<(), DeviceError>, DeviceError>;
}

/// Owns the streams on the Duplex's thread, so opening them, which takes
/// some 50 ms, never holds up the audio thread or the owner.
pub(crate) struct Follower<S> {
    control: Arc<Control>,
    shared: Arc<Shared>,
    health: Arc<Health>,
    // Fields drop in order: the streams close before the Turn passes on.
    pub(crate) streams: Option<S>,
    /// Held while the follower has streams, and across its switches.
    turn: Option<Hold>,
    /// The device the speaker opened on, 0 for Android's pick.
    speaker: i32,
    /// The communication device the follower set, and when.
    steered: Option<(i32, Instant)>,
    report: ReportState<Vec<Device>>,
    /// The streams have a microphone: not while the user denies it or the
    /// microphone failed to open.
    hears: bool,
    /// Whether the streams opened with echo cancellation. A microphone
    /// takes its preset as it opens, so a change opens new streams.
    cancel_echo: bool,
    permission: Permission,
}

impl<S: Pair> Follower<S> {
    pub(crate) fn new(control: &Arc<Control>, shared: &Arc<Shared>, emit: Emit) -> Self {
        Self {
            control: Arc::clone(control),
            shared: Arc::clone(shared),
            health: Arc::new(Health::new(control)),
            streams: None,
            turn: None,
            speaker: 0,
            steered: None,
            report: ReportState::new(emit),
            hears: false,
            cancel_echo: true,
            permission: Permission::default(),
        }
    }

    /// Reports the outputs if they changed, routes calls as the Choice asks,
    /// and opens the streams again if there are none, they failed or
    /// stalled, the route or echo cancellation changed, or the user denied
    /// or allowed the microphone (`allowed`, `None` outside an app), and
    /// reports where
    /// they run. While `focus_lost` is true, closes streams and reports
    /// `Interrupted`. When the speaker runs alone and a microphone is wanted,
    /// retries the microphone without dropping the working speaker on failure.
    pub(crate) fn step(
        &mut self,
        choice: Choice,
        chosen: bool,
        allowed: Option<bool>,
        focus_lost: bool,
        opener: &mut impl Opener<S>,
        router: &mut impl Router,
    ) {
        let listing = router.listing();
        let outputs = android_routes::outputs(&listing);
        self.report
            .emit_devices(outputs, |outputs| (Vec::new(), outputs.clone()));
        if self.control.stopped() {
            return;
        }
        if focus_lost {
            self.streams = None;
            self.turn = None;
            self.report.clear_route();
            self.hears = false;
            self.report.emit_failed(DeviceError::Interrupted, chosen);
            return;
        }
        let now = Instant::now();
        let steered = self.steered.map(|(id, at)| (id, now >= at + SETTLE));
        let plan = android_routes::plan(choice.output.as_deref(), &listing, steered);
        let steer = match plan.steer {
            Steer::Keep => None,
            Steer::Set(id) | Steer::Retry(id) => Some(Some(id)),
            Steer::Clear => Some(None),
        };
        if let Some(id) = steer {
            router.steer(id);
            self.steered = id.map(|id| (id, now));
        }
        // New streams report where the call moved.
        let moved = matches!(plan.steer, Steer::Set(_) | Steer::Clear);
        let kept = !moved
            && plan.speaker == self.speaker
            && self.cancel_echo == choice.cancel_echo
            && !self.health.broken.load(SeqCst)
            && Instant::now() < self.health.last() + STALL;
        let want_mic = allowed != Some(false);
        let result: Result<((i32, i32), Option<DeviceError>), DeviceError> = match &self.streams {
            Some(streams) if kept && self.hears == want_mic => Ok((streams.ids(), None)),
            // Speaker runs alone and we want a microphone (after a grant,
            // or after it failed): try the microphone without disturbing
            // the working speaker if it fails.
            Some(_) if kept && !self.hears && want_mic => {
                let health = &self.health;
                let added = opener.add_mic(
                    &mut self.streams,
                    self.speaker,
                    self.cancel_echo,
                    &self.shared,
                    health,
                    || health.broken.store(false, SeqCst),
                );
                match added {
                    Ok(Ok(())) => {
                        self.health.beat();
                        self.report.clear_route();
                        self.hears = true;
                        Ok((self.streams.as_ref().unwrap().ids(), None))
                    }
                    Ok(Err(mic_error)) => {
                        Ok((self.streams.as_ref().unwrap().ids(), Some(mic_error)))
                    }
                    Err(speaker_error) => {
                        self.hears = false;
                        self.report.clear_route();
                        Err(speaker_error)
                    }
                }
            }
            _ => {
                self.streams = None;
                if self.turn.is_none() {
                    self.turn = Hold::take(&self.health);
                }
                if self.turn.is_none() || self.control.stopped() {
                    return;
                }
                // A failure the old streams reported on the way out is
                // theirs.
                self.health.broken.store(false, SeqCst);
                self.report.clear_route();
                self.speaker = plan.speaker;
                self.cancel_echo = choice.cancel_echo;
                let opened = opener.open(
                    self.speaker,
                    want_mic,
                    self.cancel_echo,
                    &self.shared,
                    &self.health,
                );
                self.health.beat();
                match opened {
                    Ok((streams, mic_error)) => {
                        self.hears = streams.has_mic();
                        let ids = self.streams.insert(streams).ids();
                        Ok((ids, mic_error))
                    }
                    Err(error) => {
                        self.hears = false;
                        Err(error)
                    }
                }
            }
        };
        if self.control.stopped() {
            self.streams = None;
        }
        if self.streams.is_none() {
            self.turn = None;
        }
        let route = |(input, output)| {
            (
                android_routes::running(&listing, false, input, None),
                android_routes::running(&listing, true, output, plan.wanted),
            )
        };
        match result {
            Ok((ids, None)) => {
                let route = route(ids);
                self.shared.plays_on(route.1.playback);
                let cleared_error = self.report.clear_failed();
                self.report.emit_switched(route, chosen || cleared_error);
                if let Some(event) = self.permission.report(allowed, chosen) {
                    self.report.emit(event);
                }
            }
            Ok((ids, Some(mic_error))) => {
                // Not denied, or no microphone would have been tried.
                self.report.clear_failed();
                let (_, output) = route(ids);
                self.shared.plays_on(output.playback);
                let error = mic_error;
                let alone = DeviceEvent::SpeakerOnly { output, error };
                self.report.emit_running(alone, chosen);
                if let Some(event) = self.permission.report(allowed, chosen) {
                    self.report.emit(event);
                }
            }
            Err(error) => self.report.emit_failed(error, chosen),
        }
    }

    /// When to look again without a wake: as soon as the streams stall, or
    /// to retry an open.
    pub(crate) fn due(&self) -> Instant {
        match self.streams {
            Some(_) => self.health.last() + STALL,
            None => Instant::now() + RETRY,
        }
    }
}

/// The Health of the follower that holds the Turn.
static HOLDER: Mutex<Option<Arc<Health>>> = Mutex::new(None);

/// The Turn, with its holder's Health where the streams' error callback
/// finds it. One pair of streams at a time also lets the error callbacks
/// and the speaker's period live in statics, which a callback that comes
/// late still finds. AAudio's header permits no concurrent capture beside a
/// VOICE_COMMUNICATION microphone from API 30 on.
pub(crate) struct Hold {
    _turn: Turn,
}

impl Hold {
    /// None once the follower stops.
    pub(crate) fn take(health: &Arc<Health>) -> Option<Self> {
        let turn = Turn::take(|| health.control.stopped())?;
        *lock(&HOLDER) = Some(Arc::clone(health));
        Some(Self { _turn: turn })
    }
}

/// Wakes the follower that holds the Turn to open new streams. The lock is
/// held only to set flags.
pub(crate) fn report_failure() {
    if let Some(health) = &*lock(&HOLDER) {
        health.report();
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        // Before the Turn passes on, so the next holder's Health stays.
        *lock(&HOLDER) = None;
    }
}

#[cfg(test)]
mod tests {
    use std::mem;
    use std::sync::atomic::AtomicI32;
    use std::sync::mpsc;
    use std::thread;

    use super::*;
    use crate::Boundary;
    use crate::turn::TESTS;

    /// Streams that touch no device. They count their drops, and report a
    /// failure as they close if `fail` is set.
    struct Fake {
        ids: (i32, i32),
        has_mic: bool,
        open: Arc<AtomicI32>,
        fail: bool,
    }

    impl Fake {
        fn new(open: &Arc<AtomicI32>, has_mic: bool) -> Self {
            open.fetch_add(1, SeqCst);
            Self {
                ids: (if has_mic { 3 } else { 0 }, 4),
                has_mic,
                open: Arc::clone(open),
                fail: false,
            }
        }
    }

    impl Pair for Fake {
        fn ids(&self) -> (i32, i32) {
            self.ids
        }

        fn has_mic(&self) -> bool {
            self.has_mic
        }
    }

    /// Fake opener driven by closures for unit tests.
    struct FakeOpener<F> {
        open_fn: F,
        /// Whether each open asked for echo cancellation.
        cancel_echo: Arc<Mutex<Vec<bool>>>,
        open: Arc<AtomicI32>,
        opens: Arc<AtomicI32>,
        mic_tries: Arc<AtomicI32>,
        mic_error: Option<DeviceError>,
    }

    impl<F> Opener<Fake> for FakeOpener<F>
    where
        F: FnMut(i32, bool) -> Result<(Fake, Option<DeviceError>), DeviceError>,
    {
        fn open(
            &mut self,
            speaker: i32,
            want_mic: bool,
            cancel_echo: bool,
            _: &Arc<Shared>,
            _: &Arc<Health>,
        ) -> Result<(Fake, Option<DeviceError>), DeviceError> {
            lock(&self.cancel_echo).push(cancel_echo);
            (self.open_fn)(speaker, want_mic)
        }

        fn add_mic(
            &mut self,
            current: &mut Option<Fake>,
            _: i32,
            _: bool,
            _: &Arc<Shared>,
            _: &Arc<Health>,
            reset_errors: impl FnOnce(),
        ) -> Result<Result<(), DeviceError>, DeviceError> {
            self.mic_tries.fetch_add(1, SeqCst);
            if let Some(err) = self.mic_error {
                return Ok(Err(err));
            }
            *current = None;
            reset_errors();
            self.opens.fetch_add(1, SeqCst);
            *current = Some(Fake::new(&self.open, true));
            Ok(Ok(()))
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.open.fetch_sub(1, SeqCst);
            // As a speaker that fails while it closes.
            if self.fail {
                report_failure();
            }
        }
    }

    /// Lists `listing` and keeps each steer.
    #[derive(Default)]
    struct FakeRouter {
        listing: Listing,
        steers: Vec<Option<i32>>,
    }

    impl Router for FakeRouter {
        fn listing(&mut self) -> Listing {
            self.listing.clone()
        }

        fn steer(&mut self, id: Option<i32>) {
            self.steers.push(id);
        }
    }

    type Events = Arc<Mutex<Vec<DeviceEvent>>>;

    struct Rig {
        follower: Follower<Fake>,
        events: Events,
        /// Fakes not yet dropped.
        open: Arc<AtomicI32>,
        /// Opens so far.
        opens: Arc<AtomicI32>,
        /// Mic reopen attempts on a running speaker-only pair.
        mic_tries: Arc<AtomicI32>,
        /// Whether each open asked for a microphone.
        hears: Arc<Mutex<Vec<bool>>>,
        /// Whether each open asked for echo cancellation.
        cancel_echo: Arc<Mutex<Vec<bool>>>,
        /// When set, microphone open fails with this error while the speaker opens.
        mic_error: Option<DeviceError>,
        /// Whether Android audio focus is currently lost.
        focus_lost: bool,
        router: FakeRouter,
    }

    /// A follower whose events land in a list, and which stops as a dropped
    /// Duplex does when an event matches `stop_on`.
    fn setup(stop_on: fn(&DeviceEvent) -> bool) -> Rig {
        let control = Arc::new(Control::new(Choice::default()));
        let events = Events::default();
        let (seen, stopper) = (Arc::clone(&events), Arc::clone(&control));
        let emit = control.reporter(move |event| {
            if stop_on(&event) {
                stopper.stop();
            }
            lock(&seen).push(event);
        });
        let shared = Arc::new(Shared::new(Boundary::default(), |_| {}));
        Rig {
            follower: Follower::new(&control, &shared, emit),
            events,
            open: Arc::default(),
            opens: Arc::default(),
            mic_tries: Arc::default(),
            hears: Arc::default(),
            cancel_echo: Arc::default(),
            mic_error: None,
            focus_lost: false,
            router: FakeRouter::default(),
        }
    }

    impl Rig {
        /// A look, after a stream error if `failed`.
        fn follow(&mut self, chosen: bool, failed: bool) {
            self.follow_as(chosen, failed, Some(true));
        }

        /// `follow`, with the user's answer for the microphone.
        fn follow_as(&mut self, chosen: bool, failed: bool, allowed: Option<bool>) {
            if failed {
                self.follower.health.broken.store(true, SeqCst);
            }
            let (open, opens) = (Arc::clone(&self.open), Arc::clone(&self.opens));
            let hears = Arc::clone(&self.hears);
            let mic_error = self.mic_error;
            self.follow_with(chosen, allowed, move |_, mic| {
                opens.fetch_add(1, SeqCst);
                lock(&hears).push(mic);
                if mic && let Some(err) = mic_error {
                    Ok((Fake::new(&open, false), Some(err)))
                } else {
                    Ok((Fake::new(&open, mic), None))
                }
            });
        }

        fn follow_with(
            &mut self,
            chosen: bool,
            allowed: Option<bool>,
            open_fn: impl FnMut(i32, bool) -> Result<(Fake, Option<DeviceError>), DeviceError>,
        ) {
            let choice = self.follower.control.state().choice.clone();
            let mut opener = FakeOpener {
                open_fn,
                cancel_echo: Arc::clone(&self.cancel_echo),
                open: Arc::clone(&self.open),
                opens: Arc::clone(&self.opens),
                mic_tries: Arc::clone(&self.mic_tries),
                mic_error: self.mic_error,
            };
            let focus_lost = self.focus_lost;
            let router = &mut self.router;
            self.follower
                .step(choice, chosen, allowed, focus_lost, &mut opener, router);
        }

        fn taken(&self) -> Vec<DeviceEvent> {
            mem::take(&mut *lock(&self.events))
        }
    }

    /// What a follower that lists nothing reports for streams on these ids.
    fn switched(input: i32, output: i32, chosen: bool) -> DeviceEvent {
        switched_in(&Listing::default(), input, output, chosen.then_some(output))
    }

    /// `switched`, for a speaker whose microphone fails with `error`.
    fn alone(output: i32, error: DeviceError) -> DeviceEvent {
        DeviceEvent::SpeakerOnly {
            output: android_routes::running(&Listing::default(), true, output, None),
            error,
        }
    }

    fn switched_in(listing: &Listing, input: i32, output: i32, wanted: Option<i32>) -> DeviceEvent {
        DeviceEvent::Switched {
            input: android_routes::running(listing, false, input, None),
            output: android_routes::running(listing, true, output, wanted),
        }
    }

    /// Android 11 or older, where a choice opens the speaker on its id.
    fn by_id() -> Listing {
        android_routes::parse("e\no\t4\t2\t0\t\t\no\t6\t1\t0\t\t")
    }

    /// A follower on `by_id` whose Choice asks for the earpiece, which
    /// opens new streams.
    fn choose_earpiece(rig: &mut Rig) {
        rig.router.listing = by_id();
        rig.follower
            .control
            .set(|state| state.choice.output = Some("1:".into()));
    }

    fn listed() -> DeviceEvent {
        DeviceEvent::Devices {
            inputs: Vec::new(),
            outputs: Vec::new(),
        }
    }

    #[test]
    fn healthy_streams_stay_and_a_failure_a_stall_or_a_read_error_opens_new_ones() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        rig.follow(true, false);
        assert_eq!(rig.taken(), [listed(), switched(3, 4, false)]);
        rig.follow(false, false);
        rig.follow(true, false);
        assert_eq!(rig.opens.load(SeqCst), 1, "healthy streams opened again");
        assert_eq!(
            rig.taken(),
            [switched(3, 4, false)],
            "a choose without a report"
        );
        rig.follow(false, true);
        assert_eq!(rig.opens.load(SeqCst), 2, "an error callback");
        rig.follower.health.broken.store(true, SeqCst);
        rig.follow(false, false);
        assert_eq!(rig.opens.load(SeqCst), 3, "a failed read");
        let health = &rig.follower.health;
        health.last.store(0, Relaxed);
        thread::sleep(STALL.saturating_sub(health.epoch.elapsed()));
        rig.follow(false, false);
        assert_eq!(rig.opens.load(SeqCst), 4, "a stall");
        assert_eq!(rig.open.load(SeqCst), 1, "old streams left open");
        let reopened = vec![switched(3, 4, false); 3];
        assert_eq!(rig.taken(), reopened, "each new pair is reported");
    }

    #[test]
    fn a_choice_that_turns_echo_cancellation_off_opens_new_streams_without_it() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        rig.follow(true, false);
        rig.follower.control.choose(Choice {
            cancel_echo: false,
            ..Choice::default()
        });
        rig.follow(true, false);
        rig.follow(true, false);
        assert_eq!(*lock(&rig.cancel_echo), [true, false]);
        assert_eq!(rig.open.load(SeqCst), 1, "old streams left open");
        let on = switched(3, 4, false);
        assert_eq!(rig.taken(), [listed(), on.clone(), on.clone(), on]);
    }

    #[test]
    fn a_denied_microphone_leaves_the_speaker_alone_until_the_user_allows_it() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        let mic = |allowed| DeviceEvent::Microphone { allowed };
        rig.follow_as(true, false, Some(false));
        assert_eq!(rig.taken(), [listed(), switched(0, 4, false), mic(false)]);
        rig.follow_as(false, false, Some(false));
        assert_eq!(rig.taken(), [], "no change");
        rig.follow_as(false, false, Some(true));
        assert_eq!(rig.taken(), [switched(3, 4, false), mic(true)]);
        rig.follow_as(false, false, None);
        assert_eq!(*lock(&rig.hears), [false]);
        assert_eq!(rig.mic_tries.load(SeqCst), 1);
        assert_eq!(rig.open.load(SeqCst), 1, "old streams left open");
        assert_eq!(rig.taken(), []);
    }

    /// With no answer on the permission, a microphone that fails is a
    /// failure, never a denial, and each poll tries it again.
    #[test]
    fn an_unknown_permission_never_reads_a_failing_mic_as_denied() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        let err = DeviceError::Os {
            step: "open microphone",
            status: -1,
        };
        rig.mic_error = Some(err);
        rig.follow_as(true, false, None);
        assert_eq!(rig.taken(), [listed(), alone(4, err)]);
        assert_eq!(rig.open.load(SeqCst), 1, "speaker should be open");

        // Next poll still fails: speaker stays untouched and no duplicate event.
        rig.follow_as(false, false, None);
        assert_eq!(rig.taken(), []);
        assert_eq!(rig.mic_tries.load(SeqCst), 1);
        assert_eq!(rig.opens.load(SeqCst), 1, "a retry replaced the speaker");

        // The microphone works on a later poll and clears the error.
        rig.mic_error = None;
        rig.follow_as(false, false, None);
        assert_eq!(rig.taken(), [switched(3, 4, false)]);
        assert_eq!(rig.open.load(SeqCst), 1);
        assert!(rig.follower.streams.as_ref().unwrap().has_mic);
    }

    #[test]
    fn a_failed_mic_reopen_after_grant_keeps_the_working_output_and_reports_the_error() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        let mic = |allowed| DeviceEvent::Microphone { allowed };
        let err = DeviceError::Os {
            step: "open microphone",
            status: -1,
        };
        // Denied: speaker runs alone.
        rig.follow_as(true, false, Some(false));
        assert_eq!(rig.taken(), [listed(), switched(0, 4, false), mic(false)]);

        // Granted, but mic open fails: keep the working speaker untouched and
        // report the real error.
        rig.mic_error = Some(err);
        rig.follow_as(false, false, Some(true));
        assert_eq!(rig.opens.load(SeqCst), 1, "a retry replaced the speaker");
        assert_eq!(rig.open.load(SeqCst), 1);
        assert_eq!(rig.taken(), [alone(4, err), mic(true)]);

        // Same failure on next poll stays quiet and keeps speaker untouched.
        rig.follow_as(false, false, Some(true));
        assert_eq!(rig.taken(), []);
        assert_eq!(rig.opens.load(SeqCst), 1);

        // Once mic succeeds, full duplex opens and Switched clears the error.
        rig.mic_error = None;
        rig.follow_as(false, false, Some(true));
        assert_eq!(rig.taken(), [switched(3, 4, false)]);
        assert!(rig.follower.streams.as_ref().unwrap().has_mic);
        assert_eq!(rig.open.load(SeqCst), 1);
    }

    #[test]
    fn an_initial_mic_failure_with_permission_opens_the_speaker_alone_and_reports_the_error() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        let err = DeviceError::Os {
            step: "open microphone",
            status: -1,
        };
        rig.mic_error = Some(err);
        rig.follow_as(true, false, Some(true));
        assert_eq!(rig.open.load(SeqCst), 1, "speaker should open alone");
        assert!(!rig.follower.streams.as_ref().unwrap().has_mic);
        assert_eq!(rig.taken(), [listed(), alone(4, err)]);
    }

    #[test]
    fn a_new_choice_closes_the_old_streams_before_it_opens_new_ones() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        rig.follow(true, false);
        rig.taken();
        choose_earpiece(&mut rig);
        let open = Arc::clone(&rig.open);
        let speakers = Arc::new(Mutex::new(Vec::new()));
        let opened = Arc::clone(&speakers);
        rig.follow_with(true, Some(true), move |speaker, _| {
            assert_eq!(open.load(SeqCst), 0, "the old streams ran on");
            lock(&opened).push(speaker);
            Ok((Fake::new(&open, true), None))
        });
        assert_eq!(*lock(&speakers), [6], "the earpiece's id");
        assert_eq!(
            rig.router.steers,
            [],
            "Android 11 has no communication device"
        );
        let events = rig.taken();
        let listed = android_routes::outputs(&by_id());
        assert_eq!(
            events[0],
            DeviceEvent::Devices {
                inputs: Vec::new(),
                outputs: listed
            }
        );
        // The fake runs on 4, not the 6 it was asked for.
        assert_eq!(events.last(), Some(&switched_in(&by_id(), 3, 4, Some(6))));
    }

    #[test]
    fn from_android_12_a_choice_moves_the_call_once_and_no_choice_gives_it_back() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        let phone = "c\no\t4\t2\t1\t\t\no\t9\t7\t0\tAA:BB\tWH-1000XM5";
        rig.router.listing = android_routes::parse(phone);
        rig.follow(true, false);
        let choose = |rig: &mut Rig, output: Option<&str>| {
            let output = output.map(Into::into);
            rig.follower
                .control
                .set(|state| state.choice.output = output);
        };
        choose(&mut rig, Some("7:AA:BB"));
        rig.follow(true, false);
        assert_eq!(rig.router.steers, [Some(9)]);
        assert_eq!(rig.opens.load(SeqCst), 2, "no new streams on the new route");
        rig.follow(false, false);
        rig.follow(true, false);
        assert_eq!(rig.router.steers, [Some(9)], "set again");
        assert_eq!(rig.opens.load(SeqCst), 2);
        choose(&mut rig, None);
        rig.follow(true, false);
        assert_eq!(rig.router.steers, [Some(9), None]);
        assert_eq!(rig.opens.load(SeqCst), 3);
        assert_eq!(rig.open.load(SeqCst), 1, "old streams left open");
    }

    #[test]
    fn a_headset_android_does_not_take_is_set_again_after_a_wait() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        rig.router.listing = android_routes::parse("c\no\t4\t2\t1\t\t\no\t9\t7\t0\tAA:BB\t");
        rig.follower
            .control
            .set(|state| state.choice.output = Some("7:AA:BB".into()));
        rig.follow(true, false);
        rig.follow(false, false);
        assert_eq!(rig.router.steers, [Some(9)], "the link gets time");
        let (id, at) = rig.follower.steered.unwrap();
        rig.follower.steered = Some((id, at - SETTLE));
        rig.follow(false, false);
        assert_eq!(rig.router.steers, [Some(9), Some(9)], "the speaker stayed");
        assert_eq!(rig.opens.load(SeqCst), 1, "the call went on");
        rig.router.listing = android_routes::parse("c\no\t4\t2\t0\t\t\no\t9\t7\t1\tAA:BB\t");
        let (id, at) = rig.follower.steered.unwrap();
        rig.follower.steered = Some((id, at - SETTLE));
        rig.follow(false, false);
        assert_eq!(rig.router.steers, [Some(9), Some(9)], "calls use it");
    }

    #[test]
    fn a_failure_the_old_streams_report_as_they_close_leaves_the_new_ones() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        rig.follow(true, false);
        rig.follower.streams.as_mut().unwrap().fail = true;
        choose_earpiece(&mut rig);
        rig.follow(true, false);
        assert_eq!(rig.opens.load(SeqCst), 2);
        assert!(!rig.follower.health.broken.load(SeqCst));
    }

    #[test]
    fn a_failure_gives_up_the_turn_and_is_reported_once() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        let error = DeviceError::Os {
            step: "open microphone",
            status: -1,
        };
        for chosen in [true, false, false, true] {
            rig.follow_with(chosen, Some(true), |_, _| Err(error));
            assert!(rig.follower.turn.is_none(), "no streams, but the turn kept");
        }
        let failed = DeviceEvent::Failed(error);
        assert_eq!(rig.taken(), [listed(), failed.clone(), failed]);
    }

    #[test]
    fn no_event_starts_and_no_streams_stay_once_the_duplex_drops() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|event| matches!(event, DeviceEvent::Devices { .. }));
        rig.follow(true, false);
        assert_eq!(rig.taken(), [listed()], "dropped in on_event");
        assert_eq!(rig.opens.load(SeqCst), 0, "streams opened after the drop");

        let mut rig = setup(|_| false);
        let control = Arc::clone(&rig.follower.control);
        let open = Arc::clone(&rig.open);
        rig.follow_with(true, Some(true), move |_, _| {
            control.stop();
            Ok((Fake::new(&open, true), None))
        });
        assert_eq!(rig.taken(), [listed()], "dropped during the open");
        assert_eq!(rig.open.load(SeqCst), 0, "streams kept after the drop");
        assert!(rig.follower.turn.is_none());
    }

    #[test]
    fn a_duplex_opens_its_streams_once_another_has_none() {
        let _turns = lock(&TESTS);
        let mut first = setup(|_| false);
        first.follow(true, false);
        let mut second = setup(|_| false);
        let waiter = thread::spawn(move || {
            second.follow(true, false);
            second
        });
        thread::sleep(Duration::from_millis(200));
        assert!(!waiter.is_finished(), "two pairs of streams at once");
        drop(first);
        let second = waiter.join().unwrap();
        assert_eq!(second.open.load(SeqCst), 1);
    }

    #[test]
    fn a_drop_wakes_a_duplex_that_waits_for_its_turn() {
        let _turns = lock(&TESTS);
        let mut first = setup(|_| false);
        first.follow(true, false);
        let mut second = setup(|_| false);
        let control = Arc::clone(&second.follower.control);
        let (sent, ended) = mpsc::channel();
        thread::spawn(move || {
            second.follow(true, false);
            let _ = sent.send((second.opens.load(SeqCst), second.follower.turn.is_some()));
        });
        thread::sleep(Duration::from_millis(50));
        control.stop();
        let ended = ended.recv_timeout(Duration::from_secs(1));
        drop(first);
        assert_eq!(ended, Ok((0, false)), "(opens, turn held)");
    }

    #[test]
    fn a_stall_counts_from_the_last_speaker_period_and_not_from_before_the_open() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        let opened = Arc::new(Mutex::new(None));
        let (open, stamp) = (Arc::clone(&rig.open), Arc::clone(&opened));
        rig.follow_with(true, Some(true), move |_, _| {
            let streams = Fake::new(&open, true);
            *lock(&stamp) = Some(Instant::now());
            Ok((streams, None))
        });
        let opened = lock(&opened).expect("opened");
        let health = Arc::clone(&rig.follower.health);
        assert!(health.last() >= opened, "a slow open counted as a stall");
        health.last.store(0, Relaxed);
        assert_eq!(rig.follower.due(), health.epoch + STALL);
    }

    #[test]
    fn audio_focus_loss_closes_streams_reports_interrupted_and_gain_reopens() {
        let _turns = lock(&TESTS);
        let mut rig = setup(|_| false);
        rig.follow(true, false);
        assert_eq!(rig.taken(), [listed(), switched(3, 4, false)]);
        assert_eq!(rig.open.load(SeqCst), 1);

        // Losing focus drops streams and reports Interrupted once.
        rig.focus_lost = true;
        rig.follow(false, false);
        assert_eq!(rig.open.load(SeqCst), 0, "streams stayed open during loss");
        assert!(rig.follower.turn.is_none(), "turn kept during loss");
        assert_eq!(rig.taken(), [DeviceEvent::Failed(DeviceError::Interrupted)]);
        rig.follow(false, false);
        assert_eq!(rig.taken(), [], "duplicate Interrupted");

        // Regaining focus reopens streams and clears Interrupted via Switched.
        rig.focus_lost = false;
        rig.follow(false, false);
        assert_eq!(rig.open.load(SeqCst), 1, "streams did not reopen on gain");
        assert_eq!(rig.taken(), [switched(3, 4, false)]);
    }
}
