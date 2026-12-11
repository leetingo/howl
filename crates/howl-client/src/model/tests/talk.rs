use howl_audio::trigger::{Access, Button, Key, Report, Trigger};

use super::*;
use crate::view::Transmit;

const F13: Trigger = Trigger::Key(Key::from_usage(0x68).unwrap());
const BACK: Trigger = Trigger::Button(Button::Back);

fn captured(request: u64, trigger: Trigger) -> Report {
    Report::Captured { request, trigger }
}

impl T {
    fn key(&mut self, report: Report) -> Vec<Out> {
        self.m.on_key(report);
        self.step()
    }

    fn talk(&self) -> Talk {
        self.m.keys.view()
    }

    /// Online on A with the mic going there, in the key mode.
    fn talking_by_key() -> (Self, u64) {
        let mut t = T::new();
        let link = t.online(A, vec![]);
        t.settle(link);
        t.act(Action::SetTransmit(Transmit::Key));
        t.key(Report::Access(Access::Ready));
        (t, link)
    }

    /// A echoes one state sent; one more than were sent changes
    /// nothing.
    fn echo(&mut self, link: u64, muted: bool) -> Vec<Out> {
        let state = VoiceState {
            muted,
            deafened: false,
        };
        self.msg(A, link, ServerMsg::State { id: ME, state })
    }

    /// A echoes the unmuted state: the mic goes there.
    fn settle(&mut self, link: u64) {
        let held = ServerMsg::State {
            id: ME,
            state: VoiceState::default(),
        };
        self.msg(A, link, held);
        assert_eq!(self.m.uplink(), Some(A));
    }
}

/// The key mode keeps the open mic from sending until a real press,
/// and the mode and the key last a restart. The mode is told to the
/// media before the mic opens.
#[test]
fn the_key_mode_sends_only_from_a_press_to_its_release_and_is_kept() {
    let mut t = T::new();
    let out = t.act(Action::SetTransmit(Transmit::Key));
    let listen = [Out::Listen(true), Out::Bind(None), Out::Talk(Some(false))];
    assert_eq!(out, listen);
    assert_eq!(t.act(Action::SetTalkKey(Some(F13))), [Out::Bind(Some(F13))]);
    assert_eq!(t.key(Report::Access(Access::Ready)), []);
    assert_eq!(t.talk().access, Some(Access::Ready));
    let link = t.online(A, vec![]);
    t.settle(link);
    assert_eq!(t.key(Report::Down), [Out::Talk(Some(true))]);
    assert!(t.talk().held);
    assert_eq!(t.key(Report::Up), [Out::Talk(Some(false))]);
    assert_eq!(
        (t.settings().transmit, t.settings().talk_key),
        (Transmit::Key, Some(F13))
    );

    let kept = t.store.load().unwrap();
    let mut m = Model::new(ME, kept, Cache::empty("/images".into()));
    let out = m.take_out();
    let keys = [
        Out::Listen(true),
        Out::Bind(Some(F13)),
        Out::Talk(Some(false)),
    ];
    assert!(out.ends_with(&keys), "{out:?}");
}

/// A listener that cannot start or sees no keys leaves the mic silent
/// and says why.
#[test]
fn a_key_mode_with_no_listener_stays_silent_and_says_why() {
    let (mut t, _) = T::talking_by_key();
    t.m.key_busy();
    assert_eq!(t.talk().access, Some(Access::Busy));
    for access in [Access::Unsupported, Access::Denied, Access::Failed] {
        assert_eq!(t.key(Report::Access(access)), []);
        assert!(t.talk().access.is_some_and(|a| a != Access::Ready));
    }
    assert!(!t.talk().held);
}

#[test]
fn a_capture_binds_the_next_key_and_escape_or_pause_binds_nothing() {
    let mut t = T::new();
    let out = t.act(Action::CaptureTalkKey(true));
    assert_eq!(
        out,
        [Out::Listen(true), Out::Bind(None), Out::Capture(Some(1))]
    );
    assert!(t.talk().capturing);
    // The voice mode needs no listener once the capture is over.
    assert_eq!(t.key(captured(1, F13)), [Out::Listen(false)]);
    assert_eq!(
        (t.settings().talk_key, t.talk().capturing),
        (Some(F13), false)
    );

    t.act(Action::CaptureTalkKey(true));
    let escape = Trigger::Key(Key::ESCAPE);
    assert_eq!(t.key(captured(2, escape)), [Out::Listen(false)]);
    assert_eq!(t.settings().talk_key, Some(F13));

    t.act(Action::CaptureTalkKey(true));
    let pause = Trigger::Key(Key::PAUSE);
    assert_eq!(
        t.key(captured(3, pause)),
        [Out::Capture(Some(4))],
        "still waits"
    );
    assert_eq!(t.key(captured(4, BACK)), [Out::Listen(false)]);
    assert_eq!(t.settings().talk_key, Some(BACK));
}

/// A capture's report that comes after the user cancelled it, began
/// another, or bound a key by hand changes nothing.
#[test]
fn a_late_capture_never_overrides_a_later_choice() {
    let mut t = T::new();
    t.act(Action::CaptureTalkKey(true));
    t.act(Action::CaptureTalkKey(false));
    t.key(captured(1, F13));
    assert_eq!(t.settings().talk_key, None);

    t.act(Action::CaptureTalkKey(true));
    t.act(Action::CaptureTalkKey(true));
    t.key(captured(2, F13));
    assert_eq!(t.settings().talk_key, None);
    t.key(captured(3, BACK));
    assert_eq!(t.settings().talk_key, Some(BACK));

    t.act(Action::CaptureTalkKey(true));
    t.act(Action::SetTalkKey(Some(F13)));
    t.key(captured(4, BACK));
    assert_eq!(
        (t.settings().talk_key, t.talk().capturing),
        (Some(F13), false)
    );

    t.act(Action::CaptureTalkKey(true));
    t.act(Action::SetTransmit(Transmit::Key));
    t.key(captured(5, BACK));
    assert_eq!(
        (t.settings().talk_key, t.talk().capturing),
        (Some(F13), false),
        "the key's row goes with the mode"
    );
}

#[test]
fn a_key_no_binding_takes_is_refused() {
    let mut t = T::new();
    for refused in [Key::ESCAPE, Key::PAUSE].map(Trigger::Key) {
        t.act(Action::SetTalkKey(Some(refused)));
        assert_eq!(t.settings().talk_key, None, "{refused:?}");
    }
    // Execute: a key on no keyboard this listener reads.
    t.act(Action::SetTalkKey(Some(Trigger::Key(
        Key::from_usage(0x74).unwrap(),
    ))));
    assert!(t.talk().unseen);
    t.act(Action::SetTalkKey(None));
    assert!(!t.talk().unseen);
}

/// The talk button and the key each hold the talk; leaving the uplink,
/// a mode switch or a disconnect lets go of both.
#[test]
fn the_key_or_the_button_holds_the_talk_until_a_reset() {
    let (mut t, link) = T::talking_by_key();
    assert_eq!(t.act(Action::Talk(true)), [Out::Talk(Some(true))]);
    assert_eq!(t.key(Report::Down), []);
    assert_eq!(t.act(Action::Talk(false)), [], "the key still holds it");
    assert_eq!(t.key(Report::Up), [Out::Talk(Some(false))]);

    t.act(Action::Talk(true));
    let out = t.act(Action::SetMuted(true));
    assert!(out.contains(&Out::Talk(Some(false))), "{out:?}");
    t.act(Action::SetMuted(false));
    let muted = VoiceState {
        muted: true,
        deafened: false,
    };
    t.msg(
        A,
        link,
        ServerMsg::State {
            id: ME,
            state: muted,
        },
    );
    t.settle(link);
    assert!(!t.talk().held, "unmuting holds nothing");

    t.key(Report::Down);
    t.act(Action::Talk(true));
    assert_eq!(
        t.act(Action::SetTransmit(Transmit::Voice))[1..],
        [Out::Talk(None)]
    );
    t.act(Action::SetTransmit(Transmit::Key));
    assert!(!t.talk().held, "a new mode starts with nothing held");

    t.act(Action::Talk(true));
    let out = t.act(Action::Disconnect(A));
    assert!(out.contains(&Out::Talk(Some(false))), "{out:?}");
}

/// A press with the microphone muted, or with nowhere to send, shows
/// no 说话中 and tells the media nothing; the key still held when the
/// microphone sends again talks.
#[test]
fn a_press_talks_only_while_the_microphone_sends() {
    let (mut t, link) = T::talking_by_key();
    t.act(Action::SetMuted(true));
    assert_eq!(t.key(Report::Down), []);
    assert_eq!(t.act(Action::Talk(true)), []);
    assert!(!t.talk().held, "muted");
    let out = t.act(Action::SetMuted(false));
    assert!(!out.contains(&Out::Talk(Some(true))), "{out:?}");
    assert!(!t.talk().held, "not echoed yet");
    t.echo(link, true);
    let out = t.echo(link, false);
    assert_eq!(t.m.uplink(), Some(A));
    assert!(out.contains(&Out::Talk(Some(true))), "{out:?}");
    assert!(t.talk().held);

    let mut t = T::new();
    t.act(Action::SetTransmit(Transmit::Key));
    t.key(Report::Access(Access::Ready));
    assert_eq!(t.key(Report::Down), [], "no server");
    assert!(!t.talk().held, "no server");
}

/// A disconnect lets go of the key and the button also while muted,
/// so coming back and unmuting never talks without a new press.
#[test]
fn a_disconnect_while_muted_lets_go_of_the_press() {
    let (mut t, _) = T::talking_by_key();
    t.act(Action::SetMuted(true));
    t.key(Report::Down);
    t.act(Action::Talk(true));
    t.act(Action::Disconnect(A));
    let link = t.online(A, vec![]);
    let mut out = t.act(Action::SetMuted(false));
    out.extend(t.echo(link, true));
    out.extend(t.echo(link, false));
    out.extend(t.echo(link, false));
    assert_eq!(t.m.uplink(), Some(A));
    assert!(!out.contains(&Out::Talk(Some(true))), "{out:?}");
    assert!(!t.talk().held);
    assert_eq!(t.key(Report::Up), []);
    assert_eq!(t.key(Report::Down), [Out::Talk(Some(true))], "a new press");
}

#[test]
fn access_is_asked_only_while_a_listener_runs() {
    let mut t = T::new();
    assert_eq!(t.act(Action::RequestKeyAccess), []);
    t.act(Action::SetTransmit(Transmit::Key));
    assert_eq!(t.act(Action::RequestKeyAccess), [Out::AskKeyAccess]);
    t.key(Report::Access(Access::Undetermined));
    assert_eq!(t.talk().access, Some(Access::Undetermined));
    t.act(Action::SetTransmit(Transmit::Voice));
    assert_eq!(t.talk().access, None);
}
