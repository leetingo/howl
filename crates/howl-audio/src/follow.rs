//! The device follower that the macOS and Windows backends run. It moves
//! the callback to a unit on the devices the Choice resolves to, or on the
//! speaker alone while no microphone opens, and reports what it finds as
//! events.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::callback::Shared;
use crate::control::{Backend, Control, Emit, ReportState, Wait};
use crate::permission::Permission;
use crate::turn::Turn;
use crate::{Choice, Device, DeviceError, DeviceEvent, Direction};

/// A device change comes as a burst: a headset adds a device, then becomes
/// the default.
pub(crate) const SETTLE: Duration = Duration::from_millis(100);
/// How often a Duplex without a unit, or whose unit has no microphone,
/// tries again.
pub(crate) const RETRY: Duration = Duration::from_secs(1);

/// What a platform gives the follower. It lives on the Duplex's thread.
pub(crate) trait Platform {
    /// The devices and the system defaults at one moment.
    type Look;
    /// What a unit opens one side by.
    type Pick: Clone;
    /// Audio running on a speaker, and on a microphone unless there is none
    /// that opens, until it drops.
    type Unit;
    /// How often to look while a unit runs with its microphone, for what
    /// the system does not announce.
    const POLL: Option<Duration>;

    fn look(&self) -> Result<Self::Look, DeviceError>;
    fn list(look: &Self::Look, direction: Direction) -> Vec<Device>;
    fn device(pick: Self::Pick) -> Device;
    /// Keeps `unit` if the Choice resolves to its devices and it still
    /// works. The follower passes no unit whose echo cancellation differs
    /// from the Choice's, nor one that ran before the user allowed its
    /// microphone. Fails only without a speaker.
    fn plan(
        look: &Self::Look,
        choice: &Choice,
        unit: Option<&Self::Unit>,
    ) -> Result<Plan<Self::Pick>, DeviceError>;
    /// Without `input`, the unit plays on the speaker alone and opens no
    /// microphone. The caller holds the Turn and has dropped its last unit.
    fn open(
        &self,
        input: Option<Self::Pick>,
        output: Self::Pick,
        cancel_echo: bool,
        shared: &Arc<Shared>,
    ) -> Result<Self::Unit, DeviceError>;
    /// Replaces `unit`, which plays on `output` alone, with one that has
    /// the microphone `input` too. While the microphone fails to open, the
    /// speaker plays on; `unit` is None if the speaker failed.
    fn add_mic(
        &self,
        unit: &mut Option<Self::Unit>,
        input: Self::Pick,
        output: Self::Pick,
        cancel_echo: bool,
        shared: &Arc<Shared>,
    ) -> Result<(), DeviceError>;
    /// The user's answer on the microphone, if the system tells it: in
    /// `look`, or by `refused`, the error the microphone gave.
    fn allowed(look: &Self::Look, refused: Option<DeviceError>) -> Option<bool>;
}

/// What the follower does with what it sees. A side without a microphone
/// means that the system has none to use.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Plan<P> {
    /// The running unit is on the devices the Choice resolves to, which
    /// these describe now.
    Keep(Option<Device>, Device),
    /// The running unit is on the speaker the Choice resolves to, and has
    /// no microphone though there is one.
    AddMic(P, P),
    /// A unit on these devices replaces the running one, if any.
    Open(Option<P>, P),
}

/// The microphone a unit runs on or why it has none, its speaker, and
/// whether the unit is new; or why no unit runs.
type Ran = Result<(Result<Device, DeviceError>, Device, bool), DeviceError>;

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
    permission: Permission,
    /// `unit` has a microphone.
    hears: bool,
    /// `unit` has a microphone, and ran while the user had not allowed it.
    unallowed: bool,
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
            permission: Permission::default(),
            hears: false,
            unallowed: false,
            cancel_echo: true,
        }
    }

    /// Reports the lists if `look` succeeds and they changed (so a failed
    /// first `look` emits `Failed` with no `Devices`), and moves the
    /// callback to a unit on the devices the Choice resolves to now.
    fn step(&mut self, mut choice: Choice, mut chosen: bool) {
        let ran = loop {
            let look = match self.platform.look() {
                Ok(look) => look,
                Err(error) => break Err(error),
            };
            self.report(&look);
            // Unverified: a microphone that opened before the user allowed
            // it may stay silent until it opens again.
            let granted = self.unallowed && P::allowed(&look, None) == Some(true);
            let same = self.cancel_echo == choice.cancel_echo && !granted;
            let plan = P::plan(&look, &choice, self.unit.as_ref().filter(|_| same));
            let ran = match plan {
                // What the system says of a device that keeps running can
                // change, as an output's playback does on a Mac whose
                // jack takes headphones: that is news as a switch is.
                Ok(Plan::Keep(input, output)) => {
                    let no_mic = DeviceError::NoDevice(Direction::Input);
                    Ok((input.ok_or(no_mic), output, false))
                }
                Ok(Plan::AddMic(input, output)) => self.add_mic(input, output),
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
                    self.cancel_echo = choice.cancel_echo;
                    self.open(input, output)
                }
                Err(error) => Err(error),
            };
            break ran.map(|(input, output, opened)| {
                let allowed = P::allowed(&look, input.as_ref().err().copied());
                (input, output, opened, allowed)
            });
        };
        match ran {
            Ok((input, output, opened, allowed)) => {
                self.hears = input.is_ok();
                self.unallowed = self.hears && allowed != Some(true);
                self.shared.plays_on(output.playback, false);
                self.report.clear_failed();
                let running = match input {
                    Ok(input) => DeviceEvent::Switched { input, output },
                    Err(error) => DeviceEvent::SpeakerOnly { output, error },
                };
                self.report.emit_running(running, opened || chosen);
                if let Some(event) = self.permission.report(allowed, chosen) {
                    self.report.emit(event);
                }
            }
            Err(error) => {
                self.unit = None;
                self.turn = None;
                self.report.emit_failed(error, chosen);
            }
        }
    }

    /// Opens a unit on `input` and `output`, or on `output` alone if there
    /// is no microphone or the first fails, since a microphone's failure
    /// must not cost the user the sound.
    fn open(&mut self, input: Option<P::Pick>, output: P::Pick) -> Ran {
        let open = |input: Option<P::Pick>| {
            let output = output.clone();
            (self.platform).open(input, output, self.cancel_echo, &self.shared)
        };
        let mut heard = Err(DeviceError::NoDevice(Direction::Input));
        if let Some(input) = input {
            heard = match open(Some(input.clone())) {
                Ok(unit) => {
                    self.unit = Some(unit);
                    Ok(P::device(input))
                }
                Err(error) => Err(error),
            };
        }
        if heard.is_err() {
            self.unit = Some(open(None)?);
        }
        Ok((heard, P::device(output), true))
    }

    /// Tries to give the running unit, which has none, its microphone.
    fn add_mic(&mut self, input: P::Pick, output: P::Pick) -> Ran {
        let (unit, cancel_echo) = (&mut self.unit, self.cancel_echo);
        let (mic, speaker) = (input.clone(), output.clone());
        let added = (self.platform).add_mic(unit, mic, speaker, cancel_echo, &self.shared);
        let output = P::device(output);
        match added {
            Ok(()) => Ok((Ok(P::device(input)), output, true)),
            Err(error) if self.unit.is_some() => Ok((Err(error), output, false)),
            Err(error) => Err(error),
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
            Some(_) if self.hears => Wait {
                at: P::POLL.map(|poll| Instant::now() + poll),
                change: Some(SETTLE),
            },
            // Opening a unit fires device notifications, even when it
            // fails, so without a unit or its microphone only the retry
            // time counts.
            _ => Wait {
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
    use crate::Stereo;
    use crate::callback::{Channels, Echo, Feed};
    use crate::duplex::{DROP_WAIT, Duplex};
    use crate::turn::TESTS;
    use crate::{Boundary, Mic, lock};

    /// How often the fake platform looks for what no change tells.
    const POLL: Duration = Duration::from_millis(50);

    /// A Duplex on the fake platform that `start` makes.
    fn start_fake(
        choice: Choice,
        boundary: Boundary,
        on_event: impl FnMut(DeviceEvent) + Send + 'static,
        callback: impl FnMut(&[f32], Mic, &mut [Stereo], Option<&mut [f32]>) + Send + 'static,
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
            playback: crate::Playback::Unknown,
        }
    }

    /// The device's UID, empty for none.
    fn uid(device: &Option<Device>) -> String {
        device.as_ref().map_or_else(String::new, |d| d.uid.clone())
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
                ..Self::all()
            }
        }

        fn no_speaker() -> Self {
            Self {
                outputs: Vec::new(),
                ..Self::all()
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
        input: Option<Device>,
        output: Device,
        on_drop: Option<Box<dyn FnOnce() + Send>>,
    }

    impl FakeUnit {
        fn new(input: Option<Device>, output: Device) -> Self {
            Self {
                input,
                output,
                on_drop: None,
            }
        }

        fn with_drop(
            input: Option<Device>,
            output: Device,
            on_drop: impl FnOnce() + Send + 'static,
        ) -> Self {
            let mut unit = Self::new(input, output);
            unit.on_drop = Some(Box::new(on_drop));
            unit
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
    type OpenFn = Mutex<
        Box<
            dyn FnMut(Option<Device>, Device, &Arc<Shared>) -> Result<FakeUnit, DeviceError> + Send,
        >,
    >;

    struct FakePlatform {
        look: LookFn,
        open: OpenFn,
        on_drop: Option<Box<dyn FnOnce() + Send>>,
        /// Whether each unit opened with echo cancellation.
        cancel_echo: Arc<Mutex<Vec<bool>>>,
        /// The user's answer on the microphone.
        allowed: Arc<Mutex<Option<bool>>>,
    }

    impl FakePlatform {
        fn new(
            look: impl FnMut() -> Result<FakeLook, DeviceError> + Send + 'static,
            open: impl FnMut(Option<Device>, Device, &Arc<Shared>) -> Result<FakeUnit, DeviceError>
            + Send
            + 'static,
        ) -> Self {
            Self {
                look: Mutex::new(Box::new(look)),
                open: Mutex::new(Box::new(open)),
                on_drop: None,
                cancel_echo: Arc::default(),
                allowed: Arc::default(),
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
        type Look = (FakeLook, Option<bool>);
        type Pick = Device;
        type Unit = FakeUnit;
        const POLL: Option<Duration> = Some(POLL);

        fn look(&self) -> Result<Self::Look, DeviceError> {
            Ok(((lock(&self.look))()?, *lock(&self.allowed)))
        }

        fn list((look, _): &Self::Look, direction: Direction) -> Vec<Device> {
            match direction {
                Direction::Input => look.inputs.clone(),
                Direction::Output => look.outputs.clone(),
            }
        }

        fn device(device: Device) -> Device {
            device
        }

        fn plan(
            (look, _): &Self::Look,
            choice: &Choice,
            unit: Option<&FakeUnit>,
        ) -> Result<Plan<Device>, DeviceError> {
            let pick = |all: &[Device], uid: &Option<String>| {
                let chosen = uid
                    .as_ref()
                    .and_then(|uid| all.iter().find(|d| d.uid == *uid));
                chosen.or_else(|| all.iter().find(|d| d.default)).cloned()
            };
            let input = pick(&look.inputs, &choice.input);
            let output = pick(&look.outputs, &choice.output)
                .ok_or(DeviceError::NoDevice(Direction::Output))?;
            Ok(match (unit.filter(|u| u.output.uid == output.uid), input) {
                (Some(u), input) if uid(&u.input) == uid(&input) => Plan::Keep(input, output),
                (Some(FakeUnit { input: None, .. }), Some(input)) => Plan::AddMic(input, output),
                (_, input) => Plan::Open(input, output),
            })
        }

        fn open(
            &self,
            input: Option<Device>,
            output: Device,
            cancel_echo: bool,
            shared: &Arc<Shared>,
        ) -> Result<FakeUnit, DeviceError> {
            let unit = (lock(&self.open))(input, output, shared)?;
            lock(&self.cancel_echo).push(cancel_echo);
            Ok(unit)
        }

        fn add_mic(
            &self,
            unit: &mut Option<FakeUnit>,
            input: Device,
            output: Device,
            cancel_echo: bool,
            shared: &Arc<Shared>,
        ) -> Result<(), DeviceError> {
            *unit = Some(self.open(Some(input), output, cancel_echo, shared)?);
            Ok(())
        }

        fn allowed((_, allowed): &Self::Look, _: Option<DeviceError>) -> Option<bool> {
            *allowed
        }
    }

    fn switched_to(input: Device, output: Device) -> DeviceEvent {
        DeviceEvent::Switched { input, output }
    }

    /// The speaker of `FakeLook::all` alone, as `error` says why.
    fn alone(error: DeviceError) -> DeviceEvent {
        DeviceEvent::SpeakerOnly {
            output: device("speaker", true),
            error,
        }
    }

    /// Audio on the default microphone and speaker of `FakeLook::all`.
    fn on_mic() -> DeviceEvent {
        switched_to(device("mic", true), device("speaker", true))
    }

    fn plain(
        input: Option<Device>,
        output: Device,
        _: &Arc<Shared>,
    ) -> Result<FakeUnit, DeviceError> {
        Ok(FakeUnit::new(input, output))
    }

    fn recv(events: &mpsc::Receiver<DeviceEvent>) -> DeviceEvent {
        events.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    fn open_fake(
        choice: Choice,
        look: impl FnMut() -> Result<FakeLook, DeviceError> + Send + 'static,
        open: impl FnMut(Option<Device>, Device, &Arc<Shared>) -> Result<FakeUnit, DeviceError>
        + Send
        + 'static,
    ) -> (Duplex, mpsc::Receiver<DeviceEvent>) {
        let (tx, events) = mpsc::channel();
        let handle = start_fake(
            choice,
            Boundary::default(),
            move |event| {
                let _ = tx.send(event);
            },
            |_, _, _, _| {},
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
        open: impl FnMut(Option<Device>, Device, &Arc<Shared>) -> Result<FakeUnit, DeviceError>
        + Send
        + 'static,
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
        let no_output = DeviceEvent::Failed(DeviceError::NoDevice(Direction::Output));
        assert_eq!(recv(&events), FakeLook::all().listed());
        assert_eq!(recv(&events), mic);

        *lock(&look) = Ok(FakeLook::no_speaker());
        handle.changed();
        assert_eq!(recv(&events), FakeLook::no_speaker().listed());
        assert_eq!(recv(&events), no_output);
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
        assert_eq!(recv(&events), no_output, "a choice that fails");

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

    /// The last unit's feed, and whether the unit still runs.
    type LastFeed = Arc<Mutex<Option<(Feed, Arc<AtomicBool>)>>>;

    /// A Duplex whose callback plays 0.5, and what a test changes under it.
    struct Rig {
        duplex: Duplex,
        events: mpsc::Receiver<DeviceEvent>,
        look: Arc<Mutex<FakeLook>>,
        /// Why no microphone opens.
        mic_error: Arc<Mutex<Option<DeviceError>>>,
        allowed: Arc<Mutex<Option<bool>>>,
        /// Opens tried with a microphone.
        tries: Arc<AtomicUsize>,
        /// The microphone of each unit that opened, empty for none.
        opened: Arc<Mutex<Vec<String>>>,
        feed: LastFeed,
    }

    fn rig(look: FakeLook, mic_error: Option<DeviceError>) -> Rig {
        let look = Arc::new(Mutex::new(look));
        let mic_error = Arc::new(Mutex::new(mic_error));
        let tries = Arc::new(AtomicUsize::new(0));
        let opened = Arc::<Mutex<Vec<String>>>::default();
        let feed = LastFeed::default();
        let (look_f, error_f) = (Arc::clone(&look), Arc::clone(&mic_error));
        let (tries_f, opened_f, feed_f) =
            (Arc::clone(&tries), Arc::clone(&opened), Arc::clone(&feed));
        let platform = FakePlatform::new(
            move || Ok(lock(&look_f).clone()),
            move |input, output, shared| {
                if input.is_some() {
                    tries_f.fetch_add(1, SeqCst);
                    if let Some(error) = *lock(&error_f) {
                        return Err(error);
                    }
                }
                lock(&opened_f).push(uid(&input));
                let runs = Arc::new(AtomicBool::new(true));
                let echo = Echo::Off { levels: false };
                *lock(&feed_f) = Some((
                    Feed::new(shared, 4, Channels::Mono, echo),
                    Arc::clone(&runs),
                ));
                Ok(FakeUnit::with_drop(input, output, move || {
                    runs.store(false, SeqCst);
                }))
            },
        );
        let allowed = Arc::clone(&platform.allowed);
        let (tx, events) = mpsc::channel();
        let duplex = start_fake(
            Choice::default(),
            Boundary::default(),
            move |event| {
                let _ = tx.send(event);
            },
            |_, _, output, _| output.fill([0.5; 2]),
            move |_| Ok(platform),
        )
        .unwrap();
        Rig {
            duplex,
            events,
            look,
            mic_error,
            allowed,
            tries,
            opened,
            feed,
        }
    }

    impl Rig {
        /// Whether a period of the running unit plays the callback's sound.
        fn plays(&self) -> bool {
            let mut output = [0.0; 4];
            if let Some((feed, runs)) = &*lock(&self.feed)
                && runs.load(SeqCst)
            {
                feed.run(&mut output, |_, _| false);
            }
            output == [0.5; 4]
        }

        fn set_look(&self, look: FakeLook) {
            *lock(&self.look) = look;
            self.duplex.changed();
        }
    }

    const NO_MIC: DeviceError = DeviceError::NoDevice(Direction::Input);

    #[test]
    fn without_a_microphone_the_speaker_plays_until_one_appears() {
        let _turn = lock(&TESTS);
        let rig = rig(FakeLook::no_mic(), None);
        assert_eq!(recv(&rig.events), FakeLook::no_mic().listed());
        assert_eq!(recv(&rig.events), alone(NO_MIC));
        assert!(rig.plays());
        rig.duplex.choose(Choice::default());
        assert_eq!(recv(&rig.events), alone(NO_MIC), "a choice is answered");

        rig.set_look(FakeLook::all());
        assert_eq!(recv(&rig.events), FakeLook::all().listed());
        assert_eq!(recv(&rig.events), on_mic());
        assert!(rig.plays());
        assert_eq!(*lock(&rig.opened), ["", "mic"]);
    }

    #[test]
    fn a_microphone_unplugged_in_a_call_leaves_the_speaker_playing() {
        let _turn = lock(&TESTS);
        let rig = rig(FakeLook::all(), None);
        assert_eq!(recv(&rig.events), FakeLook::all().listed());
        assert_eq!(recv(&rig.events), on_mic());
        rig.set_look(FakeLook::no_mic());
        assert_eq!(recv(&rig.events), FakeLook::no_mic().listed());
        assert_eq!(recv(&rig.events), alone(NO_MIC));
        assert!(rig.plays());
    }

    #[test]
    fn a_microphone_that_fails_to_open_is_tried_again_beside_the_playing_speaker() {
        let _turn = lock(&TESTS);
        let error = |status| DeviceError::Os {
            step: "microphone",
            status,
        };
        let rig = rig(FakeLook::all(), Some(error(1)));
        assert_eq!(recv(&rig.events), FakeLook::all().listed());
        assert_eq!(recv(&rig.events), alone(error(1)));
        assert!(rig.plays());
        assert_eq!(rig.tries.load(SeqCst), 1);

        let quiet = rig.events.recv_timeout(RETRY + Duration::from_millis(300));
        assert_eq!(quiet, Err(RecvTimeoutError::Timeout), "the same error");
        assert_eq!(rig.tries.load(SeqCst), 2, "not tried again");
        assert!(rig.plays());
        *lock(&rig.mic_error) = Some(error(2));
        assert_eq!(recv(&rig.events), alone(error(2)));
        assert_eq!(*lock(&rig.opened), [""], "the speaker was opened again");

        *lock(&rig.mic_error) = None;
        assert_eq!(recv(&rig.events), on_mic());
        assert!(rig.plays());
        assert_eq!(*lock(&rig.opened), ["", "mic"]);
    }

    /// The user may leave a call and join again while the device still
    /// runs, which then says again that the microphone is denied.
    #[test]
    fn a_denied_microphone_is_reported_again_after_a_choice() {
        let _turn = lock(&TESTS);
        let rig = rig(FakeLook::all(), None);
        *lock(&rig.allowed) = Some(false);
        let denied = DeviceEvent::Microphone { allowed: false };
        assert_eq!(recv(&rig.events), FakeLook::all().listed());
        assert_eq!(recv(&rig.events), on_mic());
        assert_eq!(recv(&rig.events), denied);
        rig.duplex.choose(Choice::default());
        assert_eq!(recv(&rig.events), on_mic());
        assert_eq!(recv(&rig.events), denied);
        assert_eq!(*lock(&rig.opened), ["mic"], "the unit stays");
    }

    /// No change of a device tells of the user's answer. One that allows
    /// the microphone opens it again.
    #[test]
    fn the_users_answer_on_the_microphone_is_reported_as_it_changes() {
        let _turn = lock(&TESTS);
        let rig = rig(FakeLook::all(), None);
        let mic = |allowed| DeviceEvent::Microphone { allowed };
        assert_eq!(recv(&rig.events), FakeLook::all().listed());
        assert_eq!(recv(&rig.events), on_mic());
        for _ in 0..2 {
            *lock(&rig.allowed) = Some(false);
            assert_eq!(recv(&rig.events), mic(false));
            assert!(rig.plays());
            *lock(&rig.allowed) = Some(true);
            assert_eq!(recv(&rig.events), on_mic());
            assert_eq!(recv(&rig.events), mic(true));
        }
        assert_eq!(
            rig.events.recv_timeout(POLL * 4),
            Err(RecvTimeoutError::Timeout),
            "news without a change"
        );
        assert_eq!(*lock(&rig.opened), ["mic", "mic", "mic"]);
    }

    /// The first unit raises the system's prompt, so it opens before the
    /// user answers.
    #[test]
    fn a_microphone_allowed_after_its_unit_opened_opens_again() {
        let _turn = lock(&TESTS);
        let rig = rig(FakeLook::all(), None);
        assert_eq!(recv(&rig.events), FakeLook::all().listed());
        assert_eq!(recv(&rig.events), on_mic());
        assert_eq!(
            rig.events.recv_timeout(POLL * 4),
            Err(RecvTimeoutError::Timeout),
            "news before the answer"
        );
        assert_eq!(*lock(&rig.opened), ["mic"], "opened again unanswered");
        *lock(&rig.allowed) = Some(true);
        assert_eq!(recv(&rig.events), on_mic());
        assert!(rig.plays());
        assert_eq!(
            rig.events.recv_timeout(POLL * 4),
            Err(RecvTimeoutError::Timeout),
            "news without a change"
        );
        assert_eq!(*lock(&rig.opened), ["mic", "mic"]);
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
            |_, _, _, _| {},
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

    /// A running output that becomes the loudspeaker, as a Mac's jack
    /// does when headphones come out, is reported with no choice made.
    #[test]
    fn a_kept_output_that_becomes_the_loudspeaker_is_reported() {
        let _turn = lock(&TESTS);
        let look = Arc::new(Mutex::new(FakeLook::all()));
        let look_f = Arc::clone(&look);
        let (handle, events) =
            open_fake(Choice::default(), move || Ok(lock(&look_f).clone()), plain);
        assert_eq!(recv(&events), FakeLook::all().listed());
        assert_eq!(recv(&events), on_mic());
        let mut speaker = FakeLook::all();
        speaker.outputs[0].playback = crate::Playback::Loudspeaker;
        *lock(&look) = speaker.clone();
        handle.changed();
        assert_eq!(recv(&events), speaker.listed());
        assert_eq!(
            recv(&events),
            switched_to(device("mic", true), speaker.outputs[0].clone())
        );
        drop(handle);
    }

    #[test]
    fn no_event_starts_once_the_duplex_drops() {
        let _turn = lock(&TESTS);
        for look in [FakeLook::no_speaker(), FakeLook::all()] {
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
                    |_, _, _, _| {},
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
                // With the microphone, then the speaker alone.
                if attempts_f.fetch_add(1, SeqCst) < 2 {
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
                move |_, _, _, _| {
                    called_cb.fetch_add(1, SeqCst);
                },
                move |_| {
                    let gone = unit_gone_tx.clone();
                    let feed_slot = Arc::clone(&feed_slot);
                    Ok(FakePlatform::new(
                        || Ok(FakeLook::all()),
                        move |i, o, shared| {
                            *lock(&feed_slot) = Some(Feed::new(
                                shared,
                                4,
                                Channels::Mono,
                                Echo::Platform { levels: true },
                            ));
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
            |_, _, _, _| {},
            move |_| {
                Ok(FakePlatform::new(
                    || Ok(FakeLook::all()),
                    move |i, o, _| {
                        lock(&opened_f).push(uid(&i));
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
            |_, _, _, _| {},
            |_| Err(DeviceError::NoVoiceProcessing),
        );
        assert_eq!(failed.err(), Some(DeviceError::NoVoiceProcessing));

        let panicked = start_fake(
            Choice::default(),
            Boundary::default(),
            |_| {},
            |_, _, _, _| {},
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
            move |_, _, _, _| {
                called_cb.fetch_add(1, SeqCst);
            },
            move |_| {
                let feed_tx = Mutex::new(Some(feed_tx));
                let gone_tx = Mutex::new(Some(gone_tx));
                Ok(FakePlatform::new(
                    || Ok(FakeLook::all()),
                    move |i, o, shared| {
                        if let Some(tx) = lock(&feed_tx).take() {
                            let _ = tx.send(Feed::new(
                                shared,
                                4,
                                Channels::Mono,
                                Echo::Platform { levels: true },
                            ));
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
            |_, _, _, _| {},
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
                |_, _, _, _| {},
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
                lock(&opened_f).push(uid(&i));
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
                lock(&opened_f).push(uid(&i));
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
        let look = Arc::new(Mutex::new(FakeLook::no_speaker()));
        let look_f = Arc::clone(&look);
        let (second, events2) =
            open_fake(Choice::default(), move || Ok(lock(&look_f).clone()), plain);
        assert_eq!(recv(&events2), FakeLook::no_speaker().listed());
        assert_eq!(
            recv(&events2),
            DeviceEvent::Failed(DeviceError::NoDevice(Direction::Output))
        );

        let (first, _events1) = running(plain);

        *lock(&look) = FakeLook::all();
        // Wait for second's automatic retry (chosen=false) to report the new
        // list and enter Turn::take.
        assert_eq!(recv(&events2), FakeLook::all().listed());
        thread::sleep(Duration::from_millis(30));
        *lock(&look) = FakeLook::no_speaker();
        second.choose(Choice::default());
        drop(first);
        assert_eq!(recv(&events2), FakeLook::no_speaker().listed());
        assert_eq!(
            recv(&events2),
            DeviceEvent::Failed(DeviceError::NoDevice(Direction::Output)),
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
            opened.push(uid(&i));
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
