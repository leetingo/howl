//! The hotkeys: when their listener runs, what it is told, what the media
//! hears of the talk key and the talk button, and which presses mute or
//! deafen.

use howl_audio::trigger::{self, Access, Bindings, Hotkey, Key, Report, Trigger};

use super::Out;
use super::fx::Fx;
use crate::view::{ServerKey, Talk, Transmit};

/// What a listener's report asks of the model.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Heard {
    Nothing,
    /// A capture changed the bindings, so they are kept.
    Bound,
    /// The mute key went down.
    Mute,
    /// The deafen key went down.
    Deafen,
}

#[derive(Default)]
pub(super) struct Keys {
    pub transmit: Transmit,
    pub bindings: Bindings,
    /// The loop holds a listener: in the key mode, while a mute or deafen
    /// key is bound, and while a capture waits.
    listening: bool,
    access: Option<Access>,
    /// The capture that waits for a press, by hotkey and request.
    capturing: Option<(Hotkey, u64)>,
    last_capture: u64,
    /// The capture for which the system was asked for access.
    asked: Option<u64>,
    /// What the listener was told since it started.
    told_keys: Option<Bindings>,
    told_capture: Option<u64>,
    /// The listener's talk key is down.
    key_down: bool,
    /// The talk button on screen is down.
    button_down: bool,
    /// Where the microphone went at the last look: leaving it lets go of
    /// the key and the button.
    uplink: Option<ServerKey>,
    /// The active server's link at the last look: its end lets go too,
    /// also while muted, so a reconnect never talks without a new press.
    link: Option<u64>,
    /// What the media was told, once it was.
    sent: Option<Option<bool>>,
}

impl Keys {
    pub fn new(transmit: Transmit, bindings: Bindings) -> Self {
        Self {
            transmit,
            bindings,
            ..Self::default()
        }
    }

    /// Whether the mode changed, so it is kept. A new mode starts with
    /// nothing held, and ends a capture: the talk key's row goes with the
    /// mode.
    pub fn set_transmit(&mut self, transmit: Transmit) -> bool {
        self.capturing = None;
        let changed = self.transmit != transmit;
        if changed {
            self.transmit = transmit;
            self.let_go();
        }
        changed
    }

    /// Whether the bindings changed, so they are kept. It ends a capture.
    pub fn set_key(&mut self, hotkey: Hotkey, key: Option<Trigger>) -> bool {
        self.capturing = None;
        self.bindings.set(hotkey, key)
    }

    pub fn capture(&mut self, hotkey: Option<Hotkey>) {
        self.capturing = hotkey.map(|h| (h, self.next_capture()));
    }

    fn next_capture(&mut self) -> u64 {
        self.last_capture += 1;
        self.last_capture
    }

    /// `AskKeyAccess` while a listener runs to ask.
    pub fn ask(&self) -> Option<Out> {
        self.listening.then_some(Out::AskKeyAccess)
    }

    pub fn button(&mut self, down: bool) {
        self.button_down = down;
    }

    /// A report of a capture ended since changes nothing, and neither
    /// does a press of a mute or deafen hotkey the listener no longer has.
    pub fn report(&mut self, report: Report) -> Heard {
        let told = |h| self.told_keys.is_some_and(|b| b.get(h).is_some());
        match report {
            Report::Down(Hotkey::Talk) => self.key_down = true,
            Report::Up(Hotkey::Talk) => self.key_down = false,
            Report::Down(Hotkey::Mute) if told(Hotkey::Mute) => return Heard::Mute,
            Report::Down(Hotkey::Deafen) if told(Hotkey::Deafen) => return Heard::Deafen,
            Report::Down(_) | Report::Up(_) => {}
            Report::Access(access) => self.access = self.listening.then_some(access),
            Report::Captured { request, trigger } => {
                let Some((hotkey, waiting)) = self.capturing else {
                    return Heard::Nothing;
                };
                if waiting != request {
                    return Heard::Nothing;
                }
                // The listener ended this capture itself.
                self.capturing = None;
                self.told_capture = None;
                if trigger == Trigger::Key(Key::ESCAPE) {
                    return Heard::Nothing;
                }
                if !trigger.bindable() {
                    self.capturing = Some((hotkey, self.next_capture()));
                    return Heard::Nothing;
                }
                if self.bindings.set(hotkey, Some(trigger)) {
                    return Heard::Bound;
                }
            }
        }
        Heard::Nothing
    }

    /// The listener could not start: another runs in this process.
    pub fn busy(&mut self) {
        if self.listening {
            self.access = Some(Access::Busy);
        }
    }

    fn let_go(&mut self) {
        self.key_down = false;
        self.button_down = false;
    }

    /// The bindings that act now: the talk key in the key mode only.
    fn acting(&self) -> Bindings {
        let key_mode = self.transmit == Transmit::Key;
        (self.bindings).filter(|hotkey, _| hotkey != Hotkey::Talk || key_mode)
    }

    /// Brings the listener and the media in line with the state, in that
    /// order: a listener starts before it is told anything. `link` is the
    /// active server's link.
    pub fn reconcile(&mut self, uplink: Option<ServerKey>, link: Option<u64>, fx: &mut Fx) {
        let acting = self.acting();
        let capture = self.capturing.map(|(_, request)| request);
        let listen = self.transmit == Transmit::Key || !acting.is_empty() || capture.is_some();
        if listen != self.listening {
            self.listening = listen;
            self.told_keys = None;
            self.told_capture = None;
            if !listen {
                self.access = None;
            }
            fx.out(Out::Listen(listen));
        }
        if listen && self.told_keys != Some(acting) {
            self.told_keys = Some(acting);
            fx.out(Out::Bind(acting));
        }
        if listen && self.told_capture != capture {
            self.told_capture = capture;
            fx.out(Out::Capture(capture));
        }
        // A press of a key row is the user's choice to bind: where the
        // system has not asked yet (macOS), it asks now, and never before
        // the first binding.
        if capture.is_some() && self.access == Some(Access::Undetermined) && self.asked != capture {
            self.asked = capture;
            fx.out(Out::AskKeyAccess);
        }
        let left = self.uplink.is_some_and(|u| uplink != Some(u));
        let ended = self.link.is_some_and(|l| link != Some(l));
        if left || ended {
            self.let_go();
        }
        (self.uplink, self.link) = (uplink, link);
        let talk = (self.transmit == Transmit::Key).then_some(self.talking());
        if self.sent != Some(talk) {
            self.sent = Some(talk);
            fx.out(Out::Talk(talk));
        }
    }

    /// Held with somewhere to send: a press while muted waits for the
    /// uplink, and shows nothing until then.
    fn talking(&self) -> bool {
        (self.key_down || self.button_down) && self.uplink.is_some()
    }

    pub fn view(&self) -> Talk {
        Talk {
            access: self.access,
            capturing: self.capturing.map(|(hotkey, _)| hotkey),
            held: self.transmit == Transmit::Key && self.talking(),
            unseen: self.bindings.filter(|_, k| !trigger::sees(k)),
        }
    }
}
