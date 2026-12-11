//! Push to talk: when the talk key's listener runs, what it is told, and
//! what the media hears of the key and the talk button.

use howl_audio::trigger::{self, Access, Key, Report, Trigger};

use super::Out;
use super::fx::Fx;
use crate::view::{ServerKey, Talk, Transmit};

#[derive(Default)]
pub(super) struct Keys {
    pub transmit: Transmit,
    /// Always one `Trigger::bindable` takes.
    pub talk_key: Option<Trigger>,
    /// The loop holds a listener: in the key mode, and while a capture
    /// waits.
    listening: bool,
    access: Option<Access>,
    /// The capture that waits for a press, by request.
    capturing: Option<u64>,
    last_capture: u64,
    /// What the listener was told since it started.
    told_key: Option<Option<Trigger>>,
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
    pub fn new(transmit: Transmit, talk_key: Option<Trigger>) -> Self {
        Self {
            transmit,
            talk_key: talk_key.filter(|k| k.bindable()),
            ..Self::default()
        }
    }

    /// Whether the mode changed, so it is kept. A new mode starts with
    /// nothing held, and ends a capture: the key's row goes with the mode.
    pub fn set_transmit(&mut self, transmit: Transmit) -> bool {
        self.capturing = None;
        let changed = self.transmit != transmit;
        if changed {
            self.transmit = transmit;
            self.let_go();
        }
        changed
    }

    /// Whether the key changed, so it is kept. It ends a capture.
    pub fn set_key(&mut self, key: Option<Trigger>) -> bool {
        self.capturing = None;
        let changed = self.talk_key != key && key.is_none_or(Trigger::bindable);
        if changed {
            self.talk_key = key;
        }
        changed
    }

    pub fn capture(&mut self, on: bool) {
        self.capturing = on.then(|| self.next_capture());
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

    /// Whether the key changed, so it is kept. A report of a capture
    /// ended since changes nothing.
    pub fn report(&mut self, report: Report) -> bool {
        match report {
            Report::Down => self.key_down = true,
            Report::Up => self.key_down = false,
            Report::Access(access) => self.access = self.listening.then_some(access),
            Report::Captured { request, trigger } if self.capturing == Some(request) => {
                // The listener ended this capture itself.
                self.capturing = None;
                self.told_capture = None;
                if trigger == Trigger::Key(Key::ESCAPE) {
                    return false;
                }
                if !trigger.bindable() {
                    self.capturing = Some(self.next_capture());
                    return false;
                }
                let changed = self.talk_key != Some(trigger);
                self.talk_key = Some(trigger);
                return changed;
            }
            Report::Captured { .. } => {}
        }
        false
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

    /// Brings the listener and the media in line with the state, in that
    /// order: a listener starts before it is told anything. `link` is the
    /// active server's link.
    pub fn reconcile(&mut self, uplink: Option<ServerKey>, link: Option<u64>, fx: &mut Fx) {
        let listen = self.transmit == Transmit::Key || self.capturing.is_some();
        if listen != self.listening {
            self.listening = listen;
            self.told_key = None;
            self.told_capture = None;
            if !listen {
                self.access = None;
            }
            fx.out(Out::Listen(listen));
        }
        if listen && self.told_key != Some(self.talk_key) {
            self.told_key = Some(self.talk_key);
            fx.out(Out::Bind(self.talk_key));
        }
        if listen && self.told_capture != self.capturing {
            self.told_capture = self.capturing;
            fx.out(Out::Capture(self.capturing));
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
            capturing: self.capturing.is_some(),
            held: self.transmit == Transmit::Key && self.talking(),
            unseen: self.talk_key.is_some_and(|k| !trigger::sees(k)),
        }
    }
}
