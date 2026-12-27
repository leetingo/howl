//! The hotkeys, the one global input Howl reads: the talk key, and the keys
//! that mute and deafen. A listener watches the keyboard and the mouse on
//! its own thread, also while another app such as a game has focus, and
//! reports when a bound key or button goes down and comes up, by the
//! hotkey it is bound to. It only listens: every key and button still
//! reaches the app in front.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::AcqRel, Ordering::Release};
use std::sync::{Arc, Mutex};

use crate::lock;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac;
#[cfg(target_os = "macos")]
use mac as backend;

#[cfg(windows)]
#[allow(unsafe_code)]
mod win;
#[cfg(windows)]
use win as backend;

#[cfg(not(any(target_os = "macos", windows)))]
mod none;
#[cfg(any(target_os = "ios", target_os = "android"))]
use none as backend;

#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android", windows)))]
mod simulated;
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android", windows)))]
use simulated as backend;

#[cfg(any(
    not(any(target_os = "macos", target_os = "ios", target_os = "android")),
    test
))]
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod raw;

/// A keyboard key by its USB HID usage on the keyboard page: the same
/// physical key on every platform and keyboard layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key(u16);

impl Key {
    /// Ends a capture with no binding.
    pub const ESCAPE: Self = Self(0x29);
    /// Sends its release with its press, so no one can hold it.
    pub const PAUSE: Self = Self(0x48);

    /// `None` unless `usage` is a key on the keyboard page (0x04 to 0xE7).
    pub const fn from_usage(usage: u16) -> Option<Self> {
        match usage {
            0x04..=0xE7 => Some(Self(usage)),
            _ => None,
        }
    }

    pub const fn usage(self) -> u16 {
        self.0
    }

    /// One of the eight modifiers, which secure input does not hide.
    pub const fn is_modifier(self) -> bool {
        matches!(self.0, 0xE0..=0xE7)
    }
}

/// A mouse button past the two main ones, which a binding never takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    Middle,
    Back,
    Forward,
}

impl Button {
    /// The button's number as mice count them: 3, 4 and 5.
    pub const fn number(self) -> u8 {
        match self {
            Self::Middle => 3,
            Self::Back => 4,
            Self::Forward => 5,
        }
    }

    pub const fn from_number(number: u8) -> Option<Self> {
        match number {
            3 => Some(Self::Middle),
            4 => Some(Self::Back),
            5 => Some(Self::Forward),
            _ => None,
        }
    }
}

/// One key or one button. A modifier key alone is a key like any other,
/// and there are no chords: a chord is held with two fingers, and either
/// one coming up would end the talk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Trigger {
    Key(Key),
    Button(Button),
}

impl Trigger {
    /// Any trigger but Escape and Pause.
    pub fn bindable(self) -> bool {
        !matches!(self, Self::Key(Key::ESCAPE | Key::PAUSE))
    }
}

/// What a binding does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hotkey {
    /// Talks while held.
    Talk,
    /// Each press mutes or unmutes.
    Mute,
    /// Each press turns the sound off or on.
    Deafen,
}

impl Hotkey {
    pub const ALL: [Self; 3] = [Self::Talk, Self::Mute, Self::Deafen];
}

/// The trigger of each hotkey. Each is one `Trigger::bindable` takes, and
/// no two hotkeys share one: a press does one thing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bindings([Option<Trigger>; Hotkey::ALL.len()]);

impl Bindings {
    pub fn get(&self, hotkey: Hotkey) -> Option<Trigger> {
        self.0[hotkey as usize]
    }

    /// Binds `hotkey` to `trigger`, or with `None` unbinds it; whether
    /// anything changed. A trigger `Trigger::bindable` refuses changes
    /// nothing. A trigger that another hotkey has moves to this one: the
    /// user just chose it for this hotkey, and a refusal would make them
    /// clear the other one first.
    pub fn set(&mut self, hotkey: Hotkey, trigger: Option<Trigger>) -> bool {
        if trigger.is_some_and(|t| !t.bindable()) || self.get(hotkey) == trigger {
            return false;
        }
        for other in &mut self.0 {
            if trigger.is_some() && *other == trigger {
                *other = None;
            }
        }
        self.0[hotkey as usize] = trigger;
        true
    }

    /// The hotkey that `trigger` is bound to.
    pub fn hotkey(&self, trigger: Trigger) -> Option<Hotkey> {
        Hotkey::ALL
            .into_iter()
            .find(|&h| self.get(h) == Some(trigger))
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(Option::is_none)
    }

    /// Only the bindings that `keep` takes.
    pub fn filter(mut self, keep: impl Fn(Hotkey, Trigger) -> bool) -> Self {
        for hotkey in Hotkey::ALL {
            if self.get(hotkey).is_some_and(|t| !keep(hotkey, t)) {
                self.0[hotkey as usize] = None;
            }
        }
        self
    }
}

/// Whether the listener sees input now, and if not, why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Every key and button the listener needs reaches it.
    Ready,
    /// Another app holds secure input, as a password field or a terminal's
    /// secure keyboard entry does: keys other than modifiers stay hidden
    /// until it ends. Modifiers and buttons still count.
    KeysHidden,
    /// The user has not answered yet; `Listener::request_access` asks.
    Undetermined,
    /// The user refused. Only the system settings can grant it now.
    Denied,
    /// Access is granted, but the system did not let the listener start, or
    /// stopped it. On macOS it tries again every second; on Windows a new
    /// listener is the next try.
    Failed,
    /// Another listener runs in this process, so this one could not start.
    Busy,
    /// This platform has no global input (phones, Linux).
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    /// The trigger bound to this hotkey went down. A `Down` always gets
    /// its `Up` before the hotkey's next `Down`, and before the listener
    /// is gone.
    Down(Hotkey),
    /// That trigger came up, or the listener can no longer tell, as when
    /// the hotkey's binding changes or the listener stops listening.
    Up(Hotkey),
    /// Capture `request` saw this trigger go down, and capture is over.
    /// The press that it took acts as no hotkey, even if the trigger is
    /// bound at once.
    Captured { request: u64, trigger: Trigger },
    /// At the start, and on every change.
    Access(Access),
}

/// Looks in a row at which a pressed trigger reads up before it counts as
/// released: a look just after the press may read the state from before it.
const UP_LOOKS: u8 = 2;

/// The rules that every platform's input runs through.
#[derive(Default)]
struct Rules {
    bound: Bindings,
    /// Every trigger seen going down and not yet coming up, bound or not,
    /// with the looks in a row at which it read up.
    pressed: HashMap<Trigger, u8>,
    /// Each hotkey whose `Down` went out and whose `Up` did not.
    held: Vec<Hotkey>,
    /// The capture request waiting for a press.
    capturing: Option<u64>,
}

impl Rules {
    /// Only a press and its release count. A key repeat reports nothing:
    /// the platform flags it, or the trigger is pressed already. A release
    /// whose press came before the listener saw it reports nothing too. A
    /// press that capture took or that began before the binding never
    /// acts.
    fn input(&mut self, trigger: Trigger, down: bool, repeat: bool) -> Option<Report> {
        let changed = if down {
            !repeat && self.pressed.insert(trigger, 0).is_none()
        } else {
            self.pressed.remove(&trigger).is_some()
        };
        if !changed {
            return None;
        }
        if down && let Some(request) = self.capturing.take() {
            return Some(Report::Captured { request, trigger });
        }
        let hotkey = self.bound.hotkey(trigger)?;
        if self.held.contains(&hotkey) == down {
            return None;
        }
        if down {
            self.held.push(hotkey);
            Some(Report::Down(hotkey))
        } else {
            self.held.retain(|&h| h != hotkey);
            Some(Report::Up(hotkey))
        }
    }

    /// Whether the platform should look at the real state of what is
    /// pressed: an event that tells a release may never come, as when
    /// secure input, another session or a stalled tap hides it.
    fn watching(&self) -> bool {
        !self.pressed.is_empty()
    }

    /// Whether a mouse button counts now: one is bound or still down, or
    /// the capture takes any. Where the platform gives buttons only along
    /// with every move, it reads the mouse only then.
    fn needs_mouse(&self) -> bool {
        let button = |t: &Trigger| matches!(t, Trigger::Button(_));
        self.capturing.is_some()
            || self.bound.0.iter().flatten().any(button)
            || self.pressed.keys().any(button)
    }

    /// The platform looked at each pressed trigger; `up` tells whether it
    /// is up now. One that reads up at `UP_LOOKS` looks in a row came up
    /// unseen. A trigger whose events stopped while it stays down, such as
    /// a button on a mouse gone to sleep, stays pressed.
    fn look(&mut self, up: impl Fn(Trigger) -> bool) -> Vec<Report> {
        let mut gone = Vec::new();
        for (trigger, looks) in &mut self.pressed {
            *looks = if up(*trigger) { *looks + 1 } else { 0 };
            if *looks >= UP_LOOKS {
                gone.push(*trigger);
            }
        }
        (gone.into_iter())
            .filter_map(|trigger| self.input(trigger, false, false))
            .collect()
    }

    /// A held hotkey whose trigger changes comes up; one whose trigger
    /// stays keeps its press. A trigger held as it moves to another
    /// hotkey acts as that one only from its next press.
    fn bind(&mut self, bound: Bindings) -> Vec<Report> {
        let old = std::mem::replace(&mut self.bound, bound);
        let (gone, kept) = (self.held.iter()).partition(|&&h| old.get(h) != bound.get(h));
        self.held = kept;
        gone.into_iter().map(Report::Up).collect()
    }

    fn capture(&mut self, request: Option<u64>) {
        self.capturing = request;
    }

    /// Ends every hotkey held. What is pressed stays pressed, so a key
    /// still held when input comes back cannot act by its repeats.
    fn release(&mut self) -> Vec<Report> {
        std::mem::take(&mut self.held)
            .into_iter()
            .map(Report::Up)
            .collect()
    }
}

type Sink = Box<dyn FnMut(Report) + Send>;

struct State {
    rules: Rules,
    /// `None` once the listener is gone.
    sink: Option<Sink>,
    reported: Option<Access>,
}

/// What a listener shares with its platform thread. Reports go out under
/// the lock, so those from `bind` on the owner's thread and those from
/// input on the platform thread reach the sink in the order they happened.
struct Shared(Mutex<State>);

impl Shared {
    fn new(sink: Sink) -> Self {
        Self(Mutex::new(State {
            rules: Rules::default(),
            sink: Some(sink),
            reported: None,
        }))
    }

    fn apply<T>(&self, rule: impl FnOnce(&mut Rules) -> (Vec<Report>, T)) -> T {
        let mut state = lock(&self.0);
        let State { rules, sink, .. } = &mut *state;
        let (reports, out) = rule(rules);
        if let Some(sink) = sink {
            reports.into_iter().for_each(sink);
        }
        out
    }

    /// Platforms call this whenever they look; only a change goes out.
    fn access(&self, access: Access) {
        let mut state = lock(&self.0);
        if state.reported.replace(access) != Some(access)
            && let Some(sink) = &mut state.sink
        {
            sink(Report::Access(access));
        }
    }

    /// In one step under the lock, so that no input between the release
    /// and the end can report a `Down` that never gets its `Up`.
    fn close(&self) {
        let mut state = lock(&self.0);
        if let Some(sink) = state.sink.take() {
            state.rules.release().into_iter().for_each(sink);
        }
    }
}

// Platforms without global input feed none of this.
#[allow(dead_code)]
impl Shared {
    fn input(&self, trigger: Trigger, down: bool, repeat: bool) {
        self.apply(|rules| (rules.input(trigger, down, repeat).into_iter().collect(), ()));
    }

    /// Looks at the real state of what is pressed; whether to look again.
    fn look(&self, up: impl Fn(Trigger) -> bool) -> bool {
        self.apply(|rules| (rules.look(up), rules.watching()))
    }

    fn watching(&self) -> bool {
        self.apply(|rules| (Vec::new(), rules.watching()))
    }

    fn needs_mouse(&self) -> bool {
        self.apply(|rules| (Vec::new(), rules.needs_mouse()))
    }

    /// The platform stopped listening: every hotkey held comes up.
    fn stopped(&self) {
        self.apply(|rules| (rules.release(), ()));
    }
}

/// One listener at most runs in a process: Windows sends a process's raw
/// input to one window only, so a second listener would starve the first.
static LIVE: AtomicBool = AtomicBool::new(false);

struct Live;

impl Live {
    fn claim() -> Result<Self, Busy> {
        if LIVE.swap(true, AcqRel) {
            Err(Busy)
        } else {
            Ok(Self)
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        LIVE.store(false, Release);
    }
}

/// Another listener runs in this process.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("another push-to-talk listener runs in this process")]
pub struct Busy;

/// Whether this platform's listener can report the trigger: macOS, for
/// one, sees no Caps Lock press.
pub fn sees(trigger: Trigger) -> bool {
    backend::sees(trigger)
}

/// Watches global input on its own thread until dropped. Nothing is bound
/// at the start.
pub struct Listener {
    shared: Arc<Shared>,
    // Dropped in this order: the backend lets go of the system's input (on
    // Windows its thread ends) before `Live` lets another listener start.
    backend: backend::Backend,
    _live: Live,
}

impl Listener {
    /// `sink` gets every report, first the access. It runs on the
    /// listener's thread or on the thread that starts the listener, calls
    /// `bind` or drops it, must return at once, and must not call the
    /// listener.
    pub fn start(sink: impl FnMut(Report) + Send + 'static) -> Result<Self, Busy> {
        let live = Live::claim()?;
        let shared = Arc::new(Shared::new(Box::new(sink)));
        let backend = backend::Backend::start(Arc::clone(&shared));
        Ok(Self {
            shared,
            backend,
            _live: live,
        })
    }

    /// Reports `Down` and `Up` for these bindings only. A held hotkey
    /// reports `Up` when its binding changes.
    pub fn bind(&self, bound: Bindings) {
        self.shared.apply(|rules| (rules.bind(bound), ()));
        self.backend.changed();
    }

    /// While `Some`, the next trigger to go down is reported as
    /// `Captured` with this request, instead of acting as a binding. The
    /// request tells a report from one of an earlier capture.
    pub fn capture(&self, request: Option<u64>) {
        self.shared
            .apply(|rules| (Vec::new(), rules.capture(request)));
        self.backend.changed();
    }

    /// Asks the user for access if they have not answered yet. It returns
    /// at once; an `Access` report tells the answer.
    pub fn request_access(&self) {
        self.backend.request_access();
    }
}

impl Drop for Listener {
    /// Each held hotkey reports `Up`, and nothing comes after.
    fn drop(&mut self) {
        self.shared.close();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::sync::atomic::Ordering::Acquire;
    use std::thread;

    use super::Hotkey::{Deafen, Mute, Talk};
    use super::*;

    const F13: Trigger = Trigger::Key(Key(0x68));
    const A: Trigger = Trigger::Key(Key(0x04));
    const LEFT_SHIFT: Trigger = Trigger::Key(Key(0xE1));
    const BACK: Trigger = Trigger::Button(Button::Back);

    fn shared() -> (Shared, Arc<Mutex<Vec<Report>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let shared = Shared::new(Box::new(move |r| log.lock().unwrap().push(r)));
        (shared, seen)
    }

    fn taken(seen: &Mutex<Vec<Report>>) -> Vec<Report> {
        std::mem::take(&mut *seen.lock().unwrap())
    }

    fn bindings(table: &[(Hotkey, Trigger)]) -> Bindings {
        let mut bound = Bindings::default();
        for &(hotkey, trigger) in table {
            bound.set(hotkey, Some(trigger));
        }
        bound
    }

    fn bind_all(shared: &Shared, table: &[(Hotkey, Trigger)]) {
        shared.apply(|r| (r.bind(bindings(table)), ()));
    }

    /// Binds the talk key alone.
    fn bind(shared: &Shared, trigger: Option<Trigger>) {
        bind_all(
            shared,
            &trigger.map(|t| (Talk, t)).into_iter().collect::<Vec<_>>(),
        );
    }

    fn capture(shared: &Shared, on: bool) {
        shared.apply(|r| (Vec::new(), r.capture(on.then_some(7))));
    }

    fn captured(trigger: Trigger) -> Report {
        Report::Captured {
            request: 7,
            trigger,
        }
    }

    fn bound(trigger: Trigger) -> (Shared, Arc<Mutex<Vec<Report>>>) {
        let (shared, seen) = shared();
        bind(&shared, Some(trigger));
        (shared, seen)
    }

    /// A press and a release, as every platform sends them.
    fn press(shared: &Shared, trigger: Trigger) {
        shared.input(trigger, true, false);
    }

    fn lift(shared: &Shared, trigger: Trigger) {
        shared.input(trigger, false, false);
    }

    #[test]
    fn key_repeat_reports_one_down() {
        let (s, seen) = bound(F13);
        press(&s, F13);
        for _ in 0..3 {
            // Windows does not flag a repeat; macOS does.
            press(&s, F13);
            s.input(F13, true, true);
        }
        lift(&s, F13);
        assert_eq!(taken(&seen), [Report::Down(Talk), Report::Up(Talk)]);
    }

    #[test]
    fn an_up_without_its_down_reports_nothing() {
        let (s, seen) = bound(F13);
        lift(&s, F13);
        press(&s, F13);
        lift(&s, F13);
        lift(&s, F13);
        assert_eq!(taken(&seen), [Report::Down(Talk), Report::Up(Talk)]);
    }

    #[test]
    fn a_flagged_repeat_of_a_press_never_seen_never_talks() {
        let (s, seen) = bound(F13);
        s.input(F13, true, true);
        s.input(F13, true, true);
        lift(&s, F13);
        assert_eq!(taken(&seen), []);
        press(&s, F13);
        assert_eq!(taken(&seen), [Report::Down(Talk)]);
    }

    #[test]
    fn only_the_bound_trigger_reports() {
        let (s, seen) = bound(F13);
        press(&s, A);
        press(&s, BACK);
        lift(&s, A);
        lift(&s, BACK);
        assert_eq!(taken(&seen), []);
    }

    #[test]
    fn nothing_bound_reports_nothing() {
        let (s, seen) = shared();
        press(&s, F13);
        lift(&s, F13);
        assert_eq!(taken(&seen), []);
    }

    #[test]
    fn a_modifier_alone_is_a_trigger() {
        let (s, seen) = bound(LEFT_SHIFT);
        press(&s, LEFT_SHIFT);
        press(&s, A);
        lift(&s, A);
        lift(&s, LEFT_SHIFT);
        assert_eq!(taken(&seen), [Report::Down(Talk), Report::Up(Talk)]);
    }

    /// A mouse that Windows reports a thousand times a second beside a game
    /// is read only while a button counts.
    #[test]
    fn the_mouse_is_needed_only_while_a_button_counts() {
        let (s, _) = bound(F13);
        press(&s, F13);
        assert!(!s.needs_mouse(), "a key alone");
        bind_all(&s, &[(Talk, F13), (Mute, BACK)]);
        assert!(s.needs_mouse(), "a bound button");
        bind(&s, Some(F13));
        assert!(!s.needs_mouse());

        capture(&s, true);
        assert!(s.needs_mouse(), "a capture");
        press(&s, BACK);
        assert!(s.needs_mouse(), "until the captured button is up");
        lift(&s, BACK);
        assert!(!s.needs_mouse());
        capture(&s, true);
        capture(&s, false);
        assert!(!s.needs_mouse(), "a cancelled capture");
    }

    #[test]
    fn capture_reports_the_next_trigger_down_once() {
        let (s, seen) = bound(F13);
        capture(&s, true);
        lift(&s, A);
        press(&s, BACK);
        lift(&s, BACK);
        press(&s, A);
        assert_eq!(taken(&seen), [captured(BACK)]);
    }

    #[test]
    fn a_capture_reports_its_own_request() {
        let (s, seen) = shared();
        s.apply(|r| (Vec::new(), r.capture(Some(1))));
        s.apply(|r| (Vec::new(), r.capture(Some(2))));
        press(&s, BACK);
        let request = 2;
        let trigger = BACK;
        assert_eq!(taken(&seen), [Report::Captured { request, trigger }]);
    }

    #[test]
    fn a_cancelled_capture_takes_nothing() {
        let (s, seen) = bound(F13);
        capture(&s, true);
        capture(&s, false);
        press(&s, BACK);
        press(&s, F13);
        assert_eq!(taken(&seen), [Report::Down(Talk)]);
    }

    #[test]
    fn the_captured_press_never_talks() {
        let (s, seen) = shared();
        capture(&s, true);
        press(&s, F13);
        bind(&s, Some(F13));
        press(&s, F13);
        s.input(F13, true, true);
        lift(&s, F13);
        press(&s, F13);
        lift(&s, F13);
        assert_eq!(
            taken(&seen),
            [captured(F13), Report::Down(Talk), Report::Up(Talk)]
        );
    }

    #[test]
    fn capture_takes_a_new_press_and_not_a_repeat() {
        let (s, seen) = bound(F13);
        press(&s, A);
        capture(&s, true);
        press(&s, A);
        s.input(BACK, true, true);
        press(&s, F13);
        lift(&s, F13);
        press(&s, F13);
        assert_eq!(taken(&seen), [captured(F13), Report::Down(Talk)]);
    }

    #[test]
    fn capture_keeps_a_held_trigger_paired() {
        let (s, seen) = bound(F13);
        press(&s, F13);
        capture(&s, true);
        press(&s, BACK);
        lift(&s, F13);
        assert_eq!(
            taken(&seen),
            [Report::Down(Talk), captured(BACK), Report::Up(Talk)]
        );
    }

    #[test]
    fn a_new_binding_releases_a_held_trigger() {
        let (s, seen) = bound(F13);
        press(&s, F13);
        bind(&s, Some(F13));
        assert_eq!(
            taken(&seen),
            [Report::Down(Talk)],
            "the same binding keeps it"
        );
        bind(&s, Some(BACK));
        lift(&s, F13);
        assert_eq!(taken(&seen), [Report::Up(Talk)]);
        press(&s, BACK);
        bind(&s, None);
        assert_eq!(taken(&seen), [Report::Down(Talk), Report::Up(Talk)]);
    }

    #[test]
    fn stopping_ends_the_talk_and_a_held_key_never_talks_again() {
        let (s, seen) = bound(F13);
        press(&s, F13);
        s.stopped();
        s.stopped();
        assert_eq!(taken(&seen), [Report::Down(Talk), Report::Up(Talk)]);
        // Windows repeats a held key as presses without a flag.
        press(&s, F13);
        s.input(F13, true, true);
        lift(&s, F13);
        assert_eq!(taken(&seen), []);
        press(&s, F13);
        assert_eq!(taken(&seen), [Report::Down(Talk)]);
    }

    #[test]
    fn the_captured_key_held_through_a_stop_never_talks() {
        let (s, seen) = shared();
        capture(&s, true);
        press(&s, F13);
        bind(&s, Some(F13));
        s.stopped();
        press(&s, F13);
        s.input(F13, true, true);
        assert_eq!(taken(&seen), [captured(F13)]);
    }

    #[test]
    fn a_trigger_that_reads_up_twice_in_a_row_came_up() {
        let (s, seen) = bound(F13);
        assert!(!s.watching());
        press(&s, F13);
        assert!(s.watching());
        assert!(s.look(|_| true), "one look may be early");
        assert!(s.look(|_| false));
        assert!(s.look(|_| true));
        assert_eq!(taken(&seen), [Report::Down(Talk)]);
        assert!(!s.look(|_| true));
        assert_eq!(taken(&seen), [Report::Up(Talk)]);
        lift(&s, F13);
        press(&s, F13);
        assert_eq!(taken(&seen), [Report::Down(Talk)], "the next press talks");
    }

    #[test]
    fn a_trigger_still_down_stays_pressed() {
        let (s, seen) = bound(BACK);
        press(&s, BACK);
        press(&s, A);
        for _ in 0..10 {
            assert!(s.look(|t| t != BACK));
        }
        assert_eq!(taken(&seen), [Report::Down(Talk)]);
        lift(&s, BACK);
        assert!(!s.watching(), "A read up and went");
        assert_eq!(taken(&seen), [Report::Up(Talk)]);
    }

    #[test]
    fn a_missed_release_of_another_key_keeps_its_next_press() {
        let (s, seen) = bound(F13);
        press(&s, A);
        s.look(|_| true);
        s.look(|_| true);
        capture(&s, true);
        press(&s, A);
        assert_eq!(taken(&seen), [captured(A)]);
    }

    #[test]
    fn closing_releases_and_then_reports_nothing() {
        let (s, seen) = bound(F13);
        s.access(Access::Ready);
        press(&s, F13);
        s.close();
        lift(&s, F13);
        press(&s, F13);
        s.access(Access::Denied);
        assert_eq!(
            taken(&seen),
            [
                Report::Access(Access::Ready),
                Report::Down(Talk),
                Report::Up(Talk)
            ]
        );
    }

    /// The platform thread may press and lift while the owner closes: the
    /// last report is never a `Down`.
    #[test]
    fn closing_beside_input_leaves_no_down_open() {
        for _ in 0..200 {
            let (s, seen) = bound(F13);
            let s = Arc::new(s);
            press(&s, F13);
            let done = Arc::new(AtomicBool::new(false));
            let started = Arc::new(Barrier::new(2));
            let platform = thread::spawn({
                let (s, done, started) = (Arc::clone(&s), Arc::clone(&done), Arc::clone(&started));
                move || {
                    started.wait();
                    while !done.load(Acquire) {
                        lift(&s, F13);
                        press(&s, F13);
                    }
                }
            });
            started.wait();
            s.close();
            done.store(true, Release);
            platform.join().unwrap();
            let reports = taken(&seen);
            assert_eq!(reports.last(), Some(&Report::Up(Talk)), "{reports:?}");
        }
    }

    #[test]
    fn access_reports_each_change_once() {
        let (s, seen) = shared();
        s.access(Access::Undetermined);
        s.access(Access::Undetermined);
        s.access(Access::Ready);
        s.access(Access::Ready);
        s.access(Access::KeysHidden);
        s.access(Access::Failed);
        assert_eq!(
            taken(&seen),
            [
                Report::Access(Access::Undetermined),
                Report::Access(Access::Ready),
                Report::Access(Access::KeysHidden),
                Report::Access(Access::Failed),
            ]
        );
    }

    #[test]
    fn one_listener_runs_at_a_time() {
        let first = Live::claim().unwrap();
        assert!(matches!(Live::claim(), Err(Busy)));
        drop(first);
        assert!(Live::claim().is_ok());
    }

    #[test]
    fn each_hotkey_reports_its_own_presses() {
        let (s, seen) = shared();
        bind_all(&s, &[(Talk, F13), (Mute, BACK), (Deafen, LEFT_SHIFT)]);
        press(&s, F13);
        press(&s, BACK);
        lift(&s, F13);
        press(&s, LEFT_SHIFT);
        press(&s, A);
        lift(&s, LEFT_SHIFT);
        lift(&s, BACK);
        assert_eq!(
            taken(&seen),
            [
                Report::Down(Talk),
                Report::Down(Mute),
                Report::Up(Talk),
                Report::Down(Deafen),
                Report::Up(Deafen),
                Report::Up(Mute),
            ]
        );
    }

    /// A trigger chosen for a second hotkey leaves the first: one press
    /// never does two things. A key no binding takes changes nothing.
    #[test]
    fn a_trigger_moves_to_the_hotkey_that_takes_it_last() {
        let mut bound = bindings(&[(Talk, F13), (Mute, BACK)]);
        assert!(bound.set(Deafen, Some(F13)));
        assert_eq!(
            Hotkey::ALL.map(|h| bound.get(h)),
            [None, Some(BACK), Some(F13)]
        );
        assert_eq!(bound.hotkey(F13), Some(Deafen));
        assert!(!bound.set(Deafen, Some(F13)), "already so");
        assert!(!bound.set(Talk, Some(Trigger::Key(Key::ESCAPE))));
        assert!(!bound.set(Talk, Some(Trigger::Key(Key::PAUSE))));
        assert!(bound.set(Mute, None));
        assert_eq!(bound, bindings(&[(Deafen, F13)]));
        assert!(!bound.is_empty());
        assert!(bound.filter(|h, _| h != Deafen).is_empty());
    }

    /// A trigger held while it moves to another hotkey ends the first
    /// one's press and acts as the second only from its next press; a
    /// hotkey whose trigger stays keeps its press.
    #[test]
    fn rebinding_keeps_every_held_press_paired() {
        let (s, seen) = shared();
        bind_all(&s, &[(Talk, F13), (Mute, BACK)]);
        press(&s, F13);
        press(&s, BACK);
        bind_all(&s, &[(Talk, F13), (Deafen, BACK)]);
        assert_eq!(
            taken(&seen),
            [Report::Down(Talk), Report::Down(Mute), Report::Up(Mute)]
        );
        lift(&s, BACK);
        press(&s, BACK);
        lift(&s, F13);
        assert_eq!(
            taken(&seen),
            [Report::Down(Deafen), Report::Up(Talk)],
            "talk kept its press"
        );
        press(&s, F13);
        s.stopped();
        assert_eq!(
            taken(&seen),
            [Report::Down(Talk), Report::Up(Deafen), Report::Up(Talk)]
        );
    }

    #[test]
    fn keys_and_buttons_round_trip() {
        assert_eq!(Key::from_usage(0x03), None);
        assert_eq!(Key::from_usage(0xE8), None);
        assert_eq!(Key::from_usage(0x68).map(Key::usage), Some(0x68));
        for n in 0..=u8::MAX {
            let button = Button::from_number(n);
            assert_eq!(button.is_some(), (3..=5).contains(&n));
            assert!(button.is_none_or(|b| b.number() == n));
        }
    }
}
