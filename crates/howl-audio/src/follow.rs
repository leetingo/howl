//! The device follower that the macOS and Windows backends run. It moves
//! the callback to a unit on the devices the Choice resolves to, and reports
//! what it finds as events.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::callback::Shared;
use crate::control::{Backend, Control, Emit, ReportState, Wait};
use crate::turn::Turn;
use crate::{Choice, Device, DeviceError, DeviceEvent, Direction};

/// A device change comes as a burst: a headset adds a device, then becomes
/// the default.
pub(crate) const SETTLE: Duration = Duration::from_millis(100);
/// How often a Duplex without a unit tries again.
pub(crate) const RETRY: Duration = Duration::from_secs(1);

/// What a platform gives the follower. It lives on the Duplex's thread.
pub(crate) trait Platform {
    /// The devices and the system defaults at one moment.
    type Look;
    /// What a unit opens one side by.
    type Pick;
    /// Audio running on two devices, until it drops.
    type Unit;

    fn look(&self) -> Result<Self::Look, DeviceError>;
    fn list(look: &Self::Look, direction: Direction) -> Vec<Device>;
    /// Keeps `unit` if the Choice resolves to its devices and it still
    /// works. The follower passes no unit whose echo cancellation differs
    /// from the Choice's.
    fn plan(
        look: &Self::Look,
        choice: &Choice,
        unit: Option<&Self::Unit>,
    ) -> Result<Plan<Self::Pick>, DeviceError>;
    /// The caller holds the Turn and has dropped its last unit.
    fn open(
        &self,
        input: Self::Pick,
        output: Self::Pick,
        cancel_echo: bool,
        shared: &Arc<Shared>,
    ) -> Result<Self::Unit, DeviceError>;
    /// The devices `unit` runs on, as last reported.
    fn devices(unit: &mut Self::Unit) -> (&mut Device, &mut Device);
}

/// What the follower does with what it sees.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Plan<P> {
    /// The running unit is on the devices the Choice resolves to, which
    /// these describe now.
    Keep(Device, Device),
    /// A unit on these devices replaces the running one, if any.
    Open(P, P),
}

/// What happened while the follower dropped its old unit or waited for the
/// Turn.
enum AfterTurn {
    Continue,
    Refresh(Choice, bool),
    Stop,
}

/// Checks whether stop, `choose`, or (when `waited`, after waiting for the
/// Turn) a device change arrived before `open`.
fn after_turn(control: &Control, waited: bool) -> AfterTurn {
    let mut state = control.state();
    if state.stop {
        return AfterTurn::Stop;
    }
    if !state.chosen && !(waited && state.changed) {
        return AfterTurn::Continue;
    }
    if !state.chosen {
        state = control.settle(state, SETTLE);
        if state.stop {
            return AfterTurn::Stop;
        }
    }
    let (choice, chosen) = Control::look(state);
    AfterTurn::Refresh(choice, chosen)
}

/// Keeps a unit on the devices the Choice resolves to.
pub(crate) struct Follower<P: Platform> {
    // Fields drop in order: the unit stops before the Turn passes on, and
    // the platform's teardown comes last.
    unit: Option<P::Unit>,
    /// Held while the follower has a unit, and across its switches.
    turn: Option<Turn>,
    platform: P,
    control: Arc<Control>,
    shared: Arc<Shared>,
    report: ReportState<[Vec<Device>; 2]>,
    /// Whether `unit` opened with echo cancellation. Each platform sets it
    /// up as a unit opens, so a change opens a new unit.
    cancel_echo: bool,
}

impl<P: Platform> Follower<P> {
    pub(crate) fn new(
        platform: P,
        control: &Arc<Control>,
        shared: &Arc<Shared>,
        emit: Emit,
    ) -> Self {
        Self {
            unit: None,
            turn: None,
            platform,
            control: Arc::clone(control),
            shared: Arc::clone(shared),
            report: ReportState::new(emit),
            cancel_echo: true,
        }
    }

    /// Reports the lists if `look` succeeds and they changed (so a failed
    /// first `look` emits `Failed` with no `Devices`), and moves the
    /// callback to a unit on the devices the Choice resolves to now.
    fn step(&mut self, mut choice: Choice, mut chosen: bool) {
        let opened = loop {
            let plan = self.platform.look().and_then(|look| {
                self.report(&look);
                let same = self.cancel_echo == choice.cancel_echo;
                P::plan(&look, &choice, self.unit.as_ref().filter(|_| same))
            });
            break match plan {
                Ok(Plan::Keep(input, output)) => {
                    if let Some(unit) = &mut self.unit {
                        let (running_input, running_output) = P::devices(unit);
                        (*running_input, *running_output) = (input, output);
                    }
                    Ok(false)
                }
                Ok(Plan::Open(input, output)) => {
                    self.unit = None;
                    let waited = self.turn.is_none();
                    if waited {
                        self.turn = Turn::take(|| self.control.stopped());
                    }
                    if self.turn.is_none() {
                        return;
                    }
                    match after_turn(&self.control, waited) {
                        AfterTurn::Stop => {
                            self.turn = None;
                            return;
                        }
                        AfterTurn::Refresh(latest, more) => {
                            choice = latest;
                            chosen |= more;
                            continue;
                        }
                        AfterTurn::Continue => {}
                    }
                    let cancel_echo = choice.cancel_echo;
                    let opened = self.platform.open(input, output, cancel_echo, &self.shared);
                    opened.map(|unit| {
                        self.unit = Some(unit);
                        self.cancel_echo = cancel_echo;
                        true
                    })
                }
                Err(error) => {
                    self.unit = None;
                    Err(error)
                }
            };
        };
        if self.unit.is_none() {
            self.turn = None;
        }
        match opened {
            Ok(opened) => {
                self.report.clear_failed();
                if let (true, Some(unit)) = (opened || chosen, &mut self.unit) {
                    let (input, output) = P::devices(unit);
                    self.report.emit(DeviceEvent::Switched {
                        input: input.clone(),
                        output: output.clone(),
                    });
                }
            }
            Err(error) => self.report.emit_failed(error, chosen),
        }
    }

    fn report(&mut self, look: &P::Look) {
        let lists = [
            P::list(look, Direction::Input),
            P::list(look, Direction::Output),
        ];
        self.report
            .emit_devices(lists, |[inputs, outputs]| (inputs.clone(), outputs.clone()));
    }
}

impl<P: Platform> Backend for Follower<P> {
    fn follow(&mut self, choice: Choice, chosen: bool) -> Wait {
        self.step(choice, chosen);
        match self.unit {
            Some(_) => Wait {
                at: None,
                change: Some(SETTLE),
            },
            // Opening a unit fires device notifications, even when it
            // fails, so after a failure only the retry time counts.
            None => Wait {
                at: Some(Instant::now() + RETRY),
                change: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use std::sync::mpsc::RecvTimeoutError;

    use std::sync::Mutex;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::callback::{Echo, Feed};
    use crate::duplex::{DROP_WAIT, Duplex};
    use crate::turn::TESTS;
    use crate::{Boundary, lock};

    /// A Duplex on the fake platform that `start` makes.
    fn start_fake(
        choice: Choice,
        boundary: Boundary,
        on_event: impl FnMut(DeviceEvent) + Send + 'static,
        callback: impl FnMut(&[f32], &mut [f32]) + Send + 'static,
        start: impl FnOnce(&Arc<Control>) -> Result<FakePlatform, DeviceError> + Send + 'static,
    ) -> Result<Duplex, DeviceError> {
        Duplex::start(
            choice,
            boundary,
            on_event,
            callback,
            |control, shared, emit| Ok(Follower::new(start(control)?, control, shared, emit)),
        )
    }

    fn device(uid: &str, default: bool) -> Device {
        Device {
            uid: uid.into(),
            name: crate::DeviceName::Given(uid.into()),
            default,
        }
    }

    fn input_choice(uid: &str) -> Choice {
        Choice {
            input: Some(uid.into()),
            output: None,
            ..Choice::default()
        }
    }

    #[derive(Clone)]
    struct FakeLook {
        inputs: Vec<Device>,
        outputs: Vec<Device>,
    }

    impl FakeLook {
        fn all() -> Self {
            Self {
                inputs: vec![
                    device("mic", true),
                    device("headset", false),
                    device("aux", false),
                ],
                outputs: vec![device("speaker", true)],
            }
        }

        /// `all`, with the headset as the default microphone.
        fn headset_default() -> Self {
            let mut look = Self::all();
            for input in &mut look.inputs {
                input.default = input.uid == "headset";
            }
            look
        }

        fn no_mic() -> Self {
            Self {
                inputs: Vec::new(),
                outputs: vec![device("speaker", true)],
            }
        }

        fn listed(&self) -> DeviceEvent {
            DeviceEvent::Devices {
                inputs: self.inputs.clone(),
                outputs: self.outputs.clone(),
            }
        }
    }

    struct FakeUnit {
        input: Device,
        output: Device,
        on_drop: Option<Box<dyn FnOnce() + Send>>,
    }

    impl FakeUnit {
        fn new(input: Device, output: Device) -> Self {
            Self {
                input,
                output,
                on_drop: None,
            }
        }

        fn with_drop(
            input: Device,
            output: Device,
            on_drop: impl FnOnce() + Send + 'static,
        ) -> Self {
            Self {
                input,
                output,
                on_drop: Some(Box::new(on_drop)),
            }
        }
    }

    impl Drop for FakeUnit {
        fn drop(&mut self) {
            if let Some(on_drop) = self.on_drop.take() {
                on_drop();
            }
        }
    }

    type LookFn = Mutex<Box<dyn FnMut() -> Result<FakeLook, DeviceError> + Send>>;
    type OpenFn =
        Mutex<Box<dyn FnMut(Device, Device, &Arc<Shared>) -> Result<FakeUnit, DeviceError> + Send>>;

    struct FakePlatform {
        look: LookFn,
        open: OpenFn,
        on_drop: Option<Box<dyn FnOnce() + Send>>,
        /// Whether each unit opened with echo cancellation.
        cancel_echo: Arc<Mutex<Vec<bool>>>,
    }

    impl FakePlatform {
        fn new(
            look: impl FnMut() -> Result<FakeLook, DeviceError> + Send + 'static,
            open: impl FnMut(Device, Device, &Arc<Shared>) -> Result<FakeUnit, DeviceError>
            + Send
            + 'static,
        ) -> Self {
            Self {
                look: Mutex::new(Box::new(look)),
                open: Mutex::new(Box::new(open)),
                on_drop: None,
                cancel_echo: Arc::default(),
            }
        }
    }

    impl Drop for FakePlatform {
        fn drop(&mut self) {
            if let Some(on_drop) = self.on_drop.take() {
                on_drop();
            }
        }
    }

    impl Platform for FakePlatform {
        type Look = FakeLook;
        type Pick = Device;
        type Unit = FakeUnit;

        fn look(&self) -> Result<FakeLook, DeviceError> {
            (lock(&self.look))()
        }

        fn list(look: &FakeLook, direction: Direction) -> Vec<Device> {
            match direction {
                Direction::Input => look.inputs.clone(),
                Direction::Output => look.outputs.clone(),
            }
        }

        fn plan(
            look: &FakeLook,
            choice: &Choice,
            unit: Option<&FakeUnit>,
        ) -> Result<Plan<Device>, DeviceError> {
            let pick = |all: &[Device], uid: &Option<String>, direction| {
                let chosen = uid
                    .as_ref()
                    .and_then(|uid| all.iter().find(|d| d.uid == *uid));
                chosen
                    .or_else(|| all.iter().find(|d| d.default))
                    .cloned()
                    .ok_or(DeviceError::NoDevice(direction))
            };
            let input = pick(&look.inputs, &choice.input, Direction::Input)?;
            let output = pick(&look.outputs, &choice.output, Direction::Output)?;
            if unit.is_some_and(|u| u.input.uid == input.uid && u.output.uid == output.uid) {
                Ok(Plan::Keep(input, output))
            } else {
                Ok(Plan::Open(input, output))
            }
        }

        fn open(
            &self,
            input: Device,
            output: Device,
            cancel_echo: bool,
            shared: &Arc<Shared>,
        ) -> Result<FakeUnit, DeviceError> {
            let unit = (lock(&self.open))(input, output, shared)?;
            lock(&self.cancel_echo).push(cancel_echo);
            Ok(unit)
        }

        fn devices(unit: &mut FakeUnit) -> (&mut Device, &mut Device) {
            (&mut unit.input, &mut unit.output)
        }
    }

    fn switched_to(input: Device, output: Device) -> DeviceEvent {
        DeviceEvent::Switched { input, output }
    }

    /// Audio on the default microphone and speaker of `FakeLook::all`.
    fn on_mic() -> DeviceEvent {
        switched_to(device("mic", true), device("speaker", true))
    }

    fn plain(input: Device, output: Device, _: &Arc<Shared>) -> Result<FakeUnit, DeviceError> {
        Ok(FakeUnit::new(input, output))
    }

    fn recv(events: &mpsc::Receiver<DeviceEvent>) -> DeviceEvent {
        events.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    fn open_fake(
        choice: Choice,
        look: impl FnMut() -> Result<FakeLook, DeviceError> + Send + 'static,
        open: impl FnMut(Device, Device, &Arc<Shared>) -> Result<FakeUnit, DeviceError> + Send + 'static,
    ) -> (Duplex, mpsc::Receiver<DeviceEvent>) {
        let (tx, events) = mpsc::channel();
        let handle = start_fake(
            choice,
            Boundary::default(),
            move |event| {
                let _ = tx.send(event);
            },
            |_, _| {},
            move |_| Ok(FakePlatform::new(look, open)),
        )
        .unwrap();
        (handle, events)
    }

    /// Whether another thread takes the Turn within `wait`.
    fn turn_taken_within(wait: Duration) -> bool {
        let (got, rx) = mpsc::channel();
        let give_up = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&give_up);
        let thread = thread::spawn(move || {
            let turn = Turn::take(|| flag.load(SeqCst));
            let _ = got.send(turn.is_some());
        });
        let taken = rx.recv_timeout(wait) == Ok(true);
        give_up.store(true, SeqCst);
        Turn::wake();
        thread.join().unwrap();
        taken
    }

    /// A Duplex on `FakeLook::all` with the default Choice, once its first
    /// unit runs.
    fn running(
        open: impl FnMut(Device, Device, &Arc<Shared>) -> Result<FakeUnit, DeviceError> + Send + 'static,
    ) -> (Duplex, mpsc::Receiver<DeviceEvent>) {
        let (handle, events) = open_fake(Choice::default(), || Ok(FakeLook::all()), open);
        assert_eq!(recv(&events), FakeLook::all().listed());
        assert_eq!(recv(&events), on_mic());
        (handle, events)
    }

    fn assert_turn_free() {
        assert!(
            turn_taken_within(Duration::from_millis(200)),
            "the Turn was still held"
        );
    }

    fn assert_turn_held() {
        assert!(
            !turn_taken_within(Duration::from_millis(100)),
            "the Turn was released before the unit finished dropping"
        );
    }

    #[test]
    fn a_failure_drops_the_unit_gives_up_the_turn_and_is_reported_once() {
        let _turn = lock(&TESTS);
        let look = Arc::new(Mutex::new(Ok(FakeLook::all())));
        let looks = Arc::new(AtomicUsize::new(0));
        let open_err = Arc::new(Mutex::new(None::<DeviceError>));
        let dropped = Arc::new(AtomicBool::new(false));
        let (look_f, looks_f, open_f, dropped_f) = (
            Arc::clone(&look),
            Arc::clone(&looks),
            Arc::clone(&open_err),
            Arc::clone(&dropped),
        );
        let (handle, events) = open_fake(
            Choice::default(),
            move || {
                looks_f.fetch_add(1, SeqCst);
                lock(&look_f).clone()
            },
            move |input, output, _| {
                if let Some(error) = *lock(&open_f) {
                    return Err(error);
                }
                let flag = Arc::clone(&dropped_f);
                Ok(FakeUnit::with_drop(input, output, move || {
                    flag.store(true, SeqCst);
                }))
            },
        );
        let mic = on_mic();
        let no_input = DeviceEvent::Failed(DeviceError::NoDevice(Direction::Input));
        assert_eq!(recv(&events), FakeLook::all().listed());
        assert_eq!(recv(&events), mic);

        *lock(&look) = Ok(FakeLook::no_mic());
        handle.changed();
        assert_eq!(recv(&events), FakeLook::no_mic().listed());
        assert_eq!(recv(&events), no_input);
        assert!(dropped.load(SeqCst), "a unit on a device that went");
        assert_turn_free();

        // Wait past one RETRY so follow() actually re-runs and deduplicates.
        let looks_before = looks.load(SeqCst);
        handle.changed();
        assert_eq!(
            events.recv_timeout(RETRY + Duration::from_millis(300)),
            Err(RecvTimeoutError::Timeout),
            "the same failure again on retry"
        );
        assert!(
            looks.load(SeqCst) > looks_before,
            "retry did not look again"
        );

        handle.choose(Choice::default());
        assert_eq!(recv(&events), no_input, "a choice that fails");

        // A different failure on an unchosen look is reported.
        *lock(&open_err) = Some(DeviceError::NoVoiceProcessing);
        *lock(&look) = Ok(FakeLook::all());
        handle.changed();
        assert_eq!(recv(&events), FakeLook::all().listed());
        assert_eq!(
            recv(&events),
            DeviceEvent::Failed(DeviceError::NoVoiceProcessing),
            "a different failure"
        );

        // Recovery clears the recorded failure, so the same failure reports again.
        *lock(&open_err) = None;
        handle.choose(Choice::default());
        assert_eq!(recv(&events), mic);
        let headset_default = FakeLook::headset_default();
        *lock(&open_err) = Some(DeviceError::NoVoiceProcessing);
        *lock(&look) = Ok(headset_default.clone());
        handle.changed();
        assert_eq!(recv(&events), headset_default.listed());
        assert_eq!(
            recv(&events),
            DeviceEvent::Failed(DeviceError::NoVoiceProcessing),
            "the same failure after recovery"
        );
        drop(handle);
    }

    #[test]
    fn a_choice_that_turns_echo_cancellation_off_opens_a_unit_without_it() {
        let _turn = lock(&TESTS);
        let (tx, events) = mpsc::channel();
        let platform = FakePlatform::new(|| Ok(FakeLook::all()), plain);
        let opened = Arc::clone(&platform.cancel_echo);
        let handle = start_fake(
            Choice::default(),
            Boundary::default(),
            move |event| {
                let _ = tx.send(event);
            },
            |_, _| {},
            move |_| Ok(platform),
        )
        .unwrap();
        assert_eq!(recv(&events), FakeLook::all().listed());
        assert_eq!(recv(&events), on_mic());
        assert_eq!(*lock(&opened), [true], "on by default");

        let off = Choice {
            cancel_echo: false,
            ..Choice::default()
        };
        handle.choose(off.clone());
        assert_eq!(recv(&events), on_mic(), "the same devices");
        assert_eq!(*lock(&opened), [true, false]);

        handle.choose(off);
        assert_eq!(recv(&events), on_mic());
        handle.changed();
        assert_eq!(
            events.recv_timeout(SETTLE * 3),
            Err(RecvTimeoutError::Timeout)
        );
        assert_eq!(*lock(&opened), [true, false], "the unit stays");
        drop(handle);
    }

    #[test]
    fn a_switch_drops_the_old_unit_before_the_new_one_opens() {
        let _turn = lock(&TESTS);
        let old_dropped = Arc::new(AtomicBool::new(false));
        let opened_count = Arc::new(AtomicUsize::new(0));
        let (dropped_f, count_f) = (Arc::clone(&old_dropped), Arc::clone(&opened_count));
        let (handle, events) = running(move |input, output, _| {
            if count_f.fetch_add(1, SeqCst) == 0 {
                let flag = Arc::clone(&dropped_f);
                Ok(FakeUnit::with_drop(input, output, move || {
                    flag.store(true, SeqCst);
                }))
            } else {
                assert!(
                    dropped_f.load(SeqCst),
                    "the old unit ran while the new one opened"
                );
                Ok(FakeUnit::new(input, output))
            }
        });
        handle.choose(input_choice("headset"));
        assert_eq!(
            recv(&events),
            switched_to(device("headset", false), device("speaker", true))
        );
        drop(handle);
    }

    #[test]
    fn a_kept_unit_reports_its_devices_as_they_are_now() {
        let _turn = lock(&TESTS);
        let look = Arc::new(Mutex::new(FakeLook::all()));
        let opens = Arc::new(AtomicUsize::new(0));
        let (look_f, opens_f) = (Arc::clone(&look), Arc::clone(&opens));
        let (handle, events) = open_fake(
            input_choice("mic"),
            move || Ok(lock(&look_f).clone()),
            move |input, output, _| {
                assert_eq!(opens_f.fetch_add(1, SeqCst), 0, "reopened a kept unit");
                Ok(FakeUnit::new(input, output))
            },
        );
        assert_eq!(recv(&events), FakeLook::all().listed());
        assert_eq!(recv(&events), on_mic());
        let headset_default = FakeLook::headset_default();
        *lock(&look) = headset_default.clone();
        handle.choose(input_choice("mic"));
        assert_eq!(recv(&events), headset_default.listed());
        assert_eq!(
            recv(&events),
            switched_to(device("mic", false), device("speaker", true))
        );
        drop(handle);
    }

    #[test]
    fn no_event_starts_once_the_duplex_drops() {
        let _turn = lock(&TESTS);
        for look in [FakeLook::no_mic(), FakeLook::all()] {
            let expected = look.listed();
            let slot: Arc<Mutex<Option<Duplex>>> = Arc::new(Mutex::new(None));
            let owner = Arc::clone(&slot);
            let (tx, events) = mpsc::channel();
            let mut guard = lock(&slot);
            *guard = Some(
                start_fake(
                    Choice::default(),
                    Boundary::default(),
                    move |event| {
                        if matches!(event, DeviceEvent::Devices { .. }) {
                            drop(lock(&owner).take());
                        }
                        let _ = tx.send(event);
                    },
                    |_, _| {},
                    move |_| {
                        let look = look.clone();
                        Ok(FakePlatform::new(
                            move || Ok(look.clone()),
                            |_, _, _| unreachable!("opened after drop in on_event"),
                        ))
                    },
                )
                .unwrap(),
            );
            drop(guard);
            let seen: Vec<_> = events.iter().collect();
            assert_eq!(seen, [expected], "dropped in on_event");
            assert_turn_free();
        }

        let (in_open_tx, in_open) = mpsc::channel();
        let (go_tx, go) = mpsc::channel();
        let (handle, events) = open_fake(
            Choice::default(),
            || Ok(FakeLook::all()),
            move |input, output, _| {
                let _ = in_open_tx.send(());
                let _ = go.recv_timeout(Duration::from_secs(2));
                Ok(FakeUnit::new(input, output))
            },
        );
        assert_eq!(recv(&events), FakeLook::all().listed());
        assert_eq!(in_open.recv_timeout(Duration::from_secs(2)), Ok(()));
        let dropper = thread::spawn(move || drop(handle));
        thread::sleep(Duration::from_millis(50));
        let _ = go_tx.send(());
        dropper.join().unwrap();
        let rest: Vec<_> = events.iter().collect();
        assert_eq!(rest, [], "dropped during the open");
        assert_turn_free();
    }

    #[test]
    fn a_duplex_opens_its_unit_once_another_has_none() {
        let _turn = lock(&TESTS);
        let (first, _events1) = running(plain);

        let (opened_tx, opened) = mpsc::channel();
        let (second, events2) = open_fake(
            Choice::default(),
            || Ok(FakeLook::all()),
            move |i, o, _| {
                let _ = opened_tx.send(());
                Ok(FakeUnit::new(i, o))
            },
        );
        assert_eq!(
            opened.recv_timeout(Duration::from_millis(200)),
            Err(RecvTimeoutError::Timeout),
            "two units at once"
        );
        drop(first);
        assert_eq!(opened.recv_timeout(Duration::from_secs(1)), Ok(()));
        assert_eq!(recv(&events2), FakeLook::all().listed());
        assert_eq!(recv(&events2), on_mic());
        drop(second);
    }

    #[test]
    fn a_drop_wakes_a_duplex_that_waits_for_its_turn() {
        let _turn = lock(&TESTS);
        let (first, _events1) = running(plain);

        let (second, events2) = open_fake(
            Choice::default(),
            || Ok(FakeLook::all()),
            |_, _, _| unreachable!("opened while waiting for turn"),
        );
        assert_eq!(recv(&events2), FakeLook::all().listed());
        thread::sleep(Duration::from_millis(50));
        let start = Instant::now();
        drop(second);
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "drop waited {:?}",
            start.elapsed()
        );
        drop(first);
    }

    #[test]
    fn a_failed_open_retries_automatically() {
        let _turn = lock(&TESTS);
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_f = Arc::clone(&attempts);
        let (handle, events) = open_fake(
            Choice::default(),
            || Ok(FakeLook::all()),
            move |i, o, _| {
                if attempts_f.fetch_add(1, SeqCst) == 0 {
                    Err(DeviceError::NoVoiceProcessing)
                } else {
                    Ok(FakeUnit::new(i, o))
                }
            },
        );
        assert_eq!(recv(&events), FakeLook::all().listed());
        assert_eq!(
            recv(&events),
            DeviceEvent::Failed(DeviceError::NoVoiceProcessing)
        );
        let failed_at = Instant::now();
        let switched = events.recv_timeout(RETRY + Duration::from_secs(1));
        let took = failed_at.elapsed();
        assert_eq!(switched, Ok(on_mic()));
        assert!(
            took >= Duration::from_millis(900),
            "retry ran too early: {took:?}"
        );
        assert!(
            took < Duration::from_millis(1075),
            "retry waited too long: {took:?}"
        );
        drop(handle);
    }

    #[test]
    fn dropping_a_handle_from_on_event_returns_without_deadlocking() {
        let _turn = lock(&TESTS);
        let slot: Arc<Mutex<Option<Duplex>>> = Arc::new(Mutex::new(None));
        let owner = Arc::clone(&slot);
        let feed_slot: Arc<Mutex<Option<Feed>>> = Arc::new(Mutex::new(None));
        let feed_for_event = Arc::clone(&feed_slot);
        let called = Arc::new(AtomicUsize::new(0));
        let called_cb = Arc::clone(&called);
        let called_event = Arc::clone(&called);
        let (dropped_tx, dropped) = mpsc::channel();
        let (unit_gone_tx, unit_gone) = mpsc::channel();
        let mut guard = lock(&slot);
        *guard = Some(
            start_fake(
                Choice::default(),
                Boundary::default(),
                move |event| {
                    if matches!(event, DeviceEvent::Switched { .. }) {
                        let feed = lock(&feed_for_event).take().unwrap();
                        let mut out = [0.0; 4];
                        feed.run(&mut out, |_, _| true);
                        assert_eq!(called_event.load(SeqCst), 1, "callback did not run");
                        let start = Instant::now();
                        drop(lock(&owner).take());
                        let took = start.elapsed();
                        // Duplex::drop returned before Follower::drop ran; the
                        // gate must already be closed.
                        feed.run(&mut out, |_, _| true);
                        assert_eq!(
                            called_event.load(SeqCst),
                            1,
                            "callback ran after Duplex::drop returned"
                        );
                        let _ = dropped_tx.send(took);
                    }
                },
                move |_, _| {
                    called_cb.fetch_add(1, SeqCst);
                },
                move |_| {
                    let gone = unit_gone_tx.clone();
                    let feed_slot = Arc::clone(&feed_slot);
                    Ok(FakePlatform::new(
                        || Ok(FakeLook::all()),
                        move |i, o, shared| {
                            *lock(&feed_slot) = Some(Feed::new(shared, 4, Echo::Platform));
                            let gone = gone.clone();
                            Ok(FakeUnit::with_drop(i, o, move || {
                                let _ = gone.send(());
                            }))
                        },
                    ))
                },
            )
            .unwrap(),
        );
        drop(guard);
        let took = dropped.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            took < Duration::from_millis(500),
            "drop in on_event took {took:?}"
        );
        assert_eq!(unit_gone.recv_timeout(Duration::from_secs(2)), Ok(()));
        assert_turn_free();
    }

    #[test]
    fn drop_returns_after_drop_wait_when_the_unit_hangs() {
        let _turn = lock(&TESTS);
        let (in_drop_tx, in_drop) = mpsc::channel();
        let (unblock_tx, unblock) = mpsc::channel();
        let (gone_tx, gone) = mpsc::channel();
        let in_drop_tx = Mutex::new(Some(in_drop_tx));
        let unblock = Mutex::new(Some(unblock));
        let gone_tx = Mutex::new(Some(gone_tx));
        let (handle, _events) = running(move |i, o, _| {
            let in_drop_tx = lock(&in_drop_tx).take().unwrap();
            let unblock = lock(&unblock).take().unwrap();
            let gone_tx = lock(&gone_tx).take().unwrap();
            Ok(FakeUnit::with_drop(i, o, move || {
                let _ = in_drop_tx.send(());
                let _ = unblock.recv_timeout(Duration::from_secs(5));
                let _ = gone_tx.send(());
            }))
        });
        let start = Instant::now();
        drop(handle);
        let took = start.elapsed();
        assert_eq!(in_drop.recv_timeout(Duration::from_secs(1)), Ok(()));
        assert_turn_held();
        let _ = unblock_tx.send(());
        assert_eq!(gone.recv_timeout(Duration::from_secs(2)), Ok(()));
        assert!(took >= DROP_WAIT, "drop returned early: {took:?}");
        assert!(
            took < DROP_WAIT + Duration::from_millis(500),
            "drop did not stop at DROP_WAIT: {took:?}"
        );
        assert_turn_free();
    }

    #[test]
    fn choices_made_before_the_follower_looks_coalesce_to_the_last() {
        let _turn = lock(&TESTS);
        let (paused_tx, paused) = mpsc::channel();
        let (go_tx, go) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        let opened_inputs = Arc::new(Mutex::new(Vec::new()));
        let opened_f = Arc::clone(&opened_inputs);
        let mut paused_once = Some((paused_tx, go));
        let handle = start_fake(
            Choice::default(),
            Boundary::default(),
            move |event| {
                let _ = tx.send(event.clone());
                if matches!(event, DeviceEvent::Switched { .. })
                    && let Some((paused_tx, go)) = paused_once.take()
                {
                    let _ = paused_tx.send(());
                    let _ = go.recv_timeout(Duration::from_secs(2));
                }
            },
            |_, _| {},
            move |_| {
                Ok(FakePlatform::new(
                    || Ok(FakeLook::all()),
                    move |i, o, _| {
                        lock(&opened_f).push(i.uid.clone());
                        Ok(FakeUnit::new(i, o))
                    },
                ))
            },
        )
        .unwrap();
        assert_eq!(recv(&events), FakeLook::all().listed());
        assert_eq!(recv(&events), on_mic());
        assert_eq!(paused.recv_timeout(Duration::from_secs(2)), Ok(()));
        handle.choose(input_choice("headset"));
        handle.choose(input_choice("aux"));
        let _ = go_tx.send(());
        assert_eq!(
            recv(&events),
            switched_to(device("aux", false), device("speaker", true))
        );
        drop(handle);
        assert_eq!(*lock(&opened_inputs), ["mic", "aux"]);
    }

    #[test]
    fn open_reports_start_error_and_start_panic() {
        let failed = start_fake(
            Choice::default(),
            Boundary::default(),
            |_| {},
            |_, _| {},
            |_| Err(DeviceError::NoVoiceProcessing),
        );
        assert_eq!(failed.err(), Some(DeviceError::NoVoiceProcessing));

        let panicked = start_fake(
            Choice::default(),
            Boundary::default(),
            |_| {},
            |_, _| {},
            |_| panic!("platform start failed"),
        );
        assert_eq!(
            panicked.err(),
            Some(DeviceError::Os {
                step: "device thread",
                status: -1,
            })
        );
    }

    #[test]
    fn a_panicking_on_event_closes_the_callback_and_releases_the_turn() {
        let _turn = lock(&TESTS);
        let (feed_tx, feed_rx) = mpsc::channel();
        let (gone_tx, gone) = mpsc::channel();
        let called = Arc::new(AtomicUsize::new(0));
        let called_cb = Arc::clone(&called);
        let handle = start_fake(
            Choice::default(),
            Boundary::default(),
            move |event| {
                if matches!(event, DeviceEvent::Switched { .. }) {
                    panic!("on_event failed");
                }
            },
            move |_, _| {
                called_cb.fetch_add(1, SeqCst);
            },
            move |_| {
                let feed_tx = Mutex::new(Some(feed_tx));
                let gone_tx = Mutex::new(Some(gone_tx));
                Ok(FakePlatform::new(
                    || Ok(FakeLook::all()),
                    move |i, o, shared| {
                        if let Some(tx) = lock(&feed_tx).take() {
                            let _ = tx.send(Feed::new(shared, 4, Echo::Platform));
                        }
                        let gone_tx = lock(&gone_tx).take().unwrap();
                        Ok(FakeUnit::with_drop(i, o, move || {
                            let _ = gone_tx.send(());
                        }))
                    },
                ))
            },
        )
        .unwrap();
        let feed = feed_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(gone.recv_timeout(Duration::from_secs(2)), Ok(()));
        assert_turn_free();
        let mut out = [0.0; 4];
        feed.run(&mut out, |_, _| true);
        assert_eq!(called.load(SeqCst), 0, "callback ran after on_event panic");
        drop(handle);
    }

    #[test]
    fn platform_drops_before_done_so_drop_wait_bounds_it() {
        let _turn = lock(&TESTS);
        let (unblock_tx, unblock) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        let handle = start_fake(
            Choice::default(),
            Boundary::default(),
            move |event| {
                let _ = tx.send(event);
            },
            |_, _| {},
            move |control| {
                let control = Arc::clone(control);
                let mut platform = FakePlatform::new(|| Ok(FakeLook::all()), plain);
                platform.on_drop = Some(Box::new(move || {
                    let already_done = control.state().done;
                    let _ = unblock.recv_timeout(DROP_WAIT + Duration::from_secs(1));
                    let _ = done_tx.send(already_done);
                }));
                Ok(platform)
            },
        )
        .unwrap();
        assert_eq!(recv(&events), FakeLook::all().listed());
        assert_eq!(recv(&events), on_mic());
        let start = Instant::now();
        drop(handle);
        let took = start.elapsed();
        let _ = unblock_tx.send(());
        let already_done = done.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(!already_done, "state.done was set before platform dropped");
        assert!(took >= DROP_WAIT, "drop returned early: {took:?}");
        assert!(
            took < DROP_WAIT + Duration::from_millis(500),
            "platform drop escaped DROP_WAIT: {took:?}"
        );
        assert_turn_free();
    }

    #[test]
    fn a_stop_while_holding_the_turn_does_not_open_a_new_unit() {
        let _turn = lock(&TESTS);

        // Case 1: dropped in a second Devices event while already holding the Turn.
        let look = Arc::new(Mutex::new(FakeLook::all()));
        let look_f = Arc::clone(&look);
        let opens = Arc::new(AtomicUsize::new(0));
        let opens_f = Arc::clone(&opens);
        let slot: Arc<Mutex<Option<Duplex>>> = Arc::new(Mutex::new(None));
        let owner = Arc::clone(&slot);
        let (tx, events) = mpsc::channel();
        let (stopped_tx, stopped) = mpsc::channel();
        let mut devices_seen = 0usize;
        let mut guard = lock(&slot);
        *guard = Some(
            start_fake(
                Choice::default(),
                Boundary::default(),
                move |event| {
                    if matches!(event, DeviceEvent::Devices { .. }) {
                        devices_seen += 1;
                        if devices_seen == 2 {
                            drop(lock(&owner).take());
                            let _ = stopped_tx.send(());
                        }
                    }
                    let _ = tx.send(event);
                },
                |_, _| {},
                move |_| {
                    Ok(FakePlatform::new(
                        move || Ok(lock(&look_f).clone()),
                        move |i, o, _| {
                            opens_f.fetch_add(1, SeqCst);
                            Ok(FakeUnit::new(i, o))
                        },
                    ))
                },
            )
            .unwrap(),
        );
        drop(guard);
        assert_eq!(recv(&events), FakeLook::all().listed());
        assert_eq!(recv(&events), on_mic());
        *lock(&look) = FakeLook {
            inputs: vec![device("mic", false), device("headset", true)],
            outputs: vec![device("speaker", true)],
        };
        lock(&slot).as_ref().unwrap().changed();
        assert_eq!(stopped.recv_timeout(Duration::from_secs(2)), Ok(()));
        // Drain until follower thread exits and closes tx.
        let _: Vec<_> = events.iter().collect();
        assert_eq!(
            opens.load(SeqCst),
            1,
            "opened a new unit after drop in Devices"
        );
        assert_turn_free();

        // Case 2: dropped while the old unit is tearing down during a switch.
        let opens = Arc::new(AtomicUsize::new(0));
        let opens_f = Arc::clone(&opens);
        let (in_drop_tx, in_drop) = mpsc::channel();
        let (go_tx, go) = mpsc::channel();
        let in_drop_tx = Mutex::new(Some(in_drop_tx));
        let go = Mutex::new(Some(go));
        let (handle, _events) = running(move |i, o, _| {
            if opens_f.fetch_add(1, SeqCst) == 0 {
                let in_drop_tx = lock(&in_drop_tx).take().unwrap();
                let go = lock(&go).take().unwrap();
                Ok(FakeUnit::with_drop(i, o, move || {
                    let _ = in_drop_tx.send(());
                    let _ = go.recv_timeout(Duration::from_secs(2));
                }))
            } else {
                Ok(FakeUnit::new(i, o))
            }
        });
        handle.choose(input_choice("headset"));
        assert_eq!(in_drop.recv_timeout(Duration::from_secs(2)), Ok(()));
        let dropper = thread::spawn(move || drop(handle));
        thread::sleep(Duration::from_millis(50));
        let _ = go_tx.send(());
        dropper.join().unwrap();
        assert_eq!(
            opens.load(SeqCst),
            1,
            "opened a new unit after drop during old unit teardown"
        );
        assert_turn_free();
    }

    #[test]
    fn waiting_for_the_turn_refreshes_stale_choice_and_devices() {
        let _turn = lock(&TESTS);

        // Case 1: choose arrives while waiting for the Turn.
        let (first, _events1) = running(plain);
        let opened = Arc::new(Mutex::new(Vec::new()));
        let opened_f = Arc::clone(&opened);
        let (second, events2) = open_fake(
            input_choice("mic"),
            || Ok(FakeLook::all()),
            move |i, o, _| {
                lock(&opened_f).push(i.uid.clone());
                Ok(FakeUnit::new(i, o))
            },
        );
        assert_eq!(recv(&events2), FakeLook::all().listed());
        thread::sleep(Duration::from_millis(50));
        second.choose(input_choice("headset"));
        drop(first);
        assert_eq!(
            recv(&events2),
            switched_to(device("headset", false), device("speaker", true))
        );
        assert_eq!(
            events2.recv_timeout(Duration::from_millis(150)),
            Err(RecvTimeoutError::Timeout),
            "extra Switched after Turn hand-off"
        );
        drop(second);
        assert_eq!(
            *lock(&opened),
            ["headset"],
            "opened the stale choice before the new one"
        );

        // Case 2: a device changes while waiting for the Turn.
        let (first, _events1) = running(plain);
        let look = Arc::new(Mutex::new(FakeLook::all()));
        let look_f = Arc::clone(&look);
        let opened = Arc::new(Mutex::new(Vec::new()));
        let opened_f = Arc::clone(&opened);
        let (second, events2) = open_fake(
            Choice::default(),
            move || Ok(lock(&look_f).clone()),
            move |i, o, _| {
                lock(&opened_f).push(i.uid.clone());
                Ok(FakeUnit::new(i, o))
            },
        );
        assert_eq!(recv(&events2), FakeLook::all().listed());
        thread::sleep(Duration::from_millis(50));
        let headset_only = FakeLook {
            inputs: vec![device("headset", true)],
            outputs: vec![device("speaker", true)],
        };
        *lock(&look) = headset_only.clone();
        second.changed();
        drop(first);
        assert_eq!(recv(&events2), headset_only.listed());
        assert_eq!(
            recv(&events2),
            switched_to(device("headset", true), device("speaker", true))
        );
        drop(second);
        assert_eq!(
            *lock(&opened),
            ["headset"],
            "opened the unplugged device from the stale snapshot"
        );

        // Case 3: chosen=true, then changed arrives during Turn wait and the
        // refreshed open fails with the same error already in self.failed.
        let look = Arc::new(Mutex::new(FakeLook::all()));
        let look_f = Arc::clone(&look);
        let (looked_tx, looked) = mpsc::channel();
        let (second, events2) = open_fake(
            Choice::default(),
            move || {
                let _ = looked_tx.send(());
                Ok(lock(&look_f).clone())
            },
            |_, _, _| Err(DeviceError::NoVoiceProcessing),
        );
        assert_eq!(recv(&events2), FakeLook::all().listed());
        assert_eq!(
            recv(&events2),
            DeviceEvent::Failed(DeviceError::NoVoiceProcessing)
        );
        assert_eq!(looked.recv_timeout(Duration::from_secs(1)), Ok(()));

        let (first, _events1) = running(plain);

        second.choose(Choice::default());
        assert_eq!(looked.recv_timeout(Duration::from_secs(1)), Ok(()));
        thread::sleep(Duration::from_millis(30));
        let headset_default = FakeLook::headset_default();
        *lock(&look) = headset_default.clone();
        second.changed();
        drop(first);
        assert_eq!(recv(&events2), headset_default.listed());
        assert_eq!(
            recv(&events2),
            DeviceEvent::Failed(DeviceError::NoVoiceProcessing),
            "lost chosen=true across changed refresh"
        );
        drop(second);

        // Case 4: chosen=false (retry), then choose arrives during Turn wait
        // and the refreshed plan fails with the same error already in self.failed.
        let look = Arc::new(Mutex::new(FakeLook::no_mic()));
        let look_f = Arc::clone(&look);
        let (second, events2) =
            open_fake(Choice::default(), move || Ok(lock(&look_f).clone()), plain);
        assert_eq!(recv(&events2), FakeLook::no_mic().listed());
        assert_eq!(
            recv(&events2),
            DeviceEvent::Failed(DeviceError::NoDevice(Direction::Input))
        );

        let (first, _events1) = running(plain);

        *lock(&look) = FakeLook::all();
        // Wait for second's automatic retry (chosen=false) to report the new
        // list and enter Turn::take.
        assert_eq!(recv(&events2), FakeLook::all().listed());
        thread::sleep(Duration::from_millis(30));
        *lock(&look) = FakeLook::no_mic();
        second.choose(Choice::default());
        drop(first);
        assert_eq!(recv(&events2), FakeLook::no_mic().listed());
        assert_eq!(
            recv(&events2),
            DeviceEvent::Failed(DeviceError::NoDevice(Direction::Input)),
            "lost more=true from choose during Turn wait"
        );
        drop(second);
    }

    #[test]
    fn a_device_change_during_turn_wait_settles_before_looking() {
        let _turn = lock(&TESTS);

        // Case 1: default flag flickers off for 40 ms across Turn hand-off.
        let (first, _events1) = running(plain);
        let look = Arc::new(Mutex::new(FakeLook::all()));
        let look_f = Arc::clone(&look);
        let (second, events2) =
            open_fake(Choice::default(), move || Ok(lock(&look_f).clone()), plain);
        assert_eq!(recv(&events2), FakeLook::all().listed());
        thread::sleep(Duration::from_millis(50));
        *lock(&look) = FakeLook {
            inputs: vec![
                device("mic", false),
                device("headset", false),
                device("aux", false),
            ],
            outputs: vec![device("speaker", true)],
        };
        second.changed();
        let look_restore = Arc::clone(&look);
        let restore = thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            *lock(&look_restore) = FakeLook::all();
        });
        let handed_off = Instant::now();
        drop(first);
        assert_eq!(recv(&events2), on_mic());
        let took = handed_off.elapsed();
        assert!(took >= SETTLE, "after_turn skipped SETTLE: {took:?}");
        assert!(took < RETRY / 2, "flicker fell into retry: {took:?}");
        assert_eq!(
            events2.recv_timeout(Duration::from_millis(150)),
            Err(RecvTimeoutError::Timeout),
            "unexpected extra event after settled hand-off"
        );
        restore.join().unwrap();
        drop(second);

        // Case 2: stop during after_turn's SETTLE exits promptly without opening.
        let (first, _events1) = running(plain);
        let looks = Arc::new(AtomicUsize::new(0));
        let looks_f = Arc::clone(&looks);
        let opens = Arc::new(AtomicUsize::new(0));
        let opens_f = Arc::clone(&opens);
        let (second, events2) = open_fake(
            Choice::default(),
            move || {
                looks_f.fetch_add(1, SeqCst);
                Ok(FakeLook::all())
            },
            move |i, o, _| {
                opens_f.fetch_add(1, SeqCst);
                Ok(FakeUnit::new(i, o))
            },
        );
        assert_eq!(recv(&events2), FakeLook::all().listed());
        thread::sleep(Duration::from_millis(50));
        second.changed();
        drop(first);
        thread::sleep(Duration::from_millis(20));
        let start = Instant::now();
        drop(second);
        let delay = start.elapsed();
        assert!(
            delay < SETTLE / 2,
            "stop waited for after_turn SETTLE: {delay:?}"
        );
        assert_eq!(
            looks.load(SeqCst),
            1,
            "looked again after stop during after_turn SETTLE"
        );
        assert_eq!(
            opens.load(SeqCst),
            0,
            "opened after stop during after_turn SETTLE"
        );
        assert_turn_free();
    }

    #[test]
    fn choices_made_during_unit_drop_coalesce_to_the_last() {
        let _turn = lock(&TESTS);
        let opened_inputs = Arc::new(Mutex::new(Vec::new()));
        let opened_f = Arc::clone(&opened_inputs);
        let (in_drop_tx, in_drop) = mpsc::channel();
        let (go_tx, go) = mpsc::channel();
        let in_drop_tx = Mutex::new(Some(in_drop_tx));
        let go = Mutex::new(Some(go));
        let (handle, events) = running(move |i, o, _| {
            let mut opened = lock(&opened_f);
            let first = opened.is_empty();
            opened.push(i.uid.clone());
            drop(opened);
            if first {
                let in_drop_tx = lock(&in_drop_tx).take().unwrap();
                let go = lock(&go).take().unwrap();
                Ok(FakeUnit::with_drop(i, o, move || {
                    let _ = in_drop_tx.send(());
                    let _ = go.recv_timeout(Duration::from_secs(2));
                }))
            } else {
                Ok(FakeUnit::new(i, o))
            }
        });
        handle.choose(input_choice("headset"));
        assert_eq!(in_drop.recv_timeout(Duration::from_secs(2)), Ok(()));
        handle.choose(input_choice("aux"));
        let _ = go_tx.send(());
        assert_eq!(
            recv(&events),
            switched_to(device("aux", false), device("speaker", true))
        );
        assert_eq!(
            events.recv_timeout(Duration::from_millis(150)),
            Err(RecvTimeoutError::Timeout),
            "emitted a second Switched for a coalesced choice"
        );
        drop(handle);
        assert_eq!(*lock(&opened_inputs), ["mic", "aux"]);
    }
}
