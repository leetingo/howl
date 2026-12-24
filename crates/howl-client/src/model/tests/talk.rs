use Hotkey::{Deafen, Mute, Talk as TalkKey};
use howl_audio::trigger::{Access, Bindings, Button, Hotkey, Key, Report, Trigger};

use super::*;
use crate::view::Transmit;

const F13: Trigger = Trigger::Key(Key::from_usage(0x68).unwrap());
const BACK: Trigger = Trigger::Button(Button::Back);

fn bound(table: &[(Hotkey, Trigger)]) -> Bindings {
    let mut bound = Bindings::default();
    for &(hotkey, trigger) in table {
        bound.set(hotkey, Some(trigger));
    }
    bound
}

fn none() -> Out {
    Out::Bind(Bindings::default())
}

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
            off: false,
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
    let listen = [Out::Listen(true), none(), Out::Talk(Some(false))];
    assert_eq!(out, listen);
    let f13 = Out::Bind(bound(&[(TalkKey, F13)]));
    assert_eq!(
        t.act(Action::SetKey(TalkKey, Some(F13))),
        [Out::Bind(bound(&[(TalkKey, F13)]))]
    );
    assert_eq!(t.key(Report::Access(Access::Ready)), []);
    assert_eq!(t.talk().access, Some(Access::Ready));
    let link = t.online(A, vec![]);
    t.settle(link);
    assert_eq!(t.key(Report::Down(TalkKey)), [Out::Talk(Some(true))]);
    assert!(t.talk().held);
    assert_eq!(t.key(Report::Up(TalkKey)), [Out::Talk(Some(false))]);
    assert_eq!(
        (t.settings().transmit, t.settings().keys.get(TalkKey)),
        (Transmit::Key, Some(F13))
    );

    let kept = t.store.load(ME).unwrap();
    let mut m = Model::new(ME, kept, Cache::empty("/images".into()));
    let out = m.take_out();
    let keys = [Out::Listen(true), f13, Out::Talk(Some(false))];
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
    let out = t.act(Action::CaptureKey(Some(TalkKey)));
    assert_eq!(out, [Out::Listen(true), none(), Out::Capture(Some(1))]);
    assert_eq!(t.talk().capturing, Some(TalkKey));
    // The voice mode needs no listener for a talk key once the capture
    // is over.
    assert_eq!(t.key(captured(1, F13)), [Out::Listen(false)]);
    assert_eq!(
        (t.settings().keys.get(TalkKey), t.talk().capturing),
        (Some(F13), None)
    );

    t.act(Action::CaptureKey(Some(TalkKey)));
    let escape = Trigger::Key(Key::ESCAPE);
    assert_eq!(t.key(captured(2, escape)), [Out::Listen(false)]);
    assert_eq!(t.settings().keys.get(TalkKey), Some(F13));

    t.act(Action::CaptureKey(Some(TalkKey)));
    let pause = Trigger::Key(Key::PAUSE);
    assert_eq!(
        t.key(captured(3, pause)),
        [Out::Capture(Some(4))],
        "still waits"
    );
    assert_eq!(t.key(captured(4, BACK)), [Out::Listen(false)]);
    assert_eq!(t.settings().keys.get(TalkKey), Some(BACK));
}

/// A capture's report that comes after the user cancelled it, began
/// another, or bound a key by hand changes nothing.
#[test]
fn a_late_capture_never_overrides_a_later_choice() {
    let mut t = T::new();
    t.act(Action::CaptureKey(Some(TalkKey)));
    t.act(Action::CaptureKey(None));
    t.key(captured(1, F13));
    assert_eq!(t.settings().keys, Bindings::default());

    t.act(Action::CaptureKey(Some(TalkKey)));
    t.act(Action::CaptureKey(Some(Mute)));
    t.key(captured(2, F13));
    assert_eq!(t.settings().keys, Bindings::default());
    t.key(captured(3, BACK));
    assert_eq!(t.settings().keys, bound(&[(Mute, BACK)]), "the later row");

    t.act(Action::CaptureKey(Some(TalkKey)));
    t.act(Action::SetKey(TalkKey, Some(F13)));
    t.key(captured(4, BACK));
    assert_eq!(
        (t.settings().keys.get(TalkKey), t.talk().capturing),
        (Some(F13), None)
    );

    t.act(Action::CaptureKey(Some(TalkKey)));
    t.act(Action::SetTransmit(Transmit::Key));
    t.key(captured(5, BACK));
    assert_eq!(
        (t.settings().keys.get(TalkKey), t.talk().capturing),
        (Some(F13), None),
        "the key's row goes with the mode"
    );
}

#[test]
fn a_key_no_binding_takes_is_refused() {
    let mut t = T::new();
    for refused in [Key::ESCAPE, Key::PAUSE].map(Trigger::Key) {
        for hotkey in Hotkey::ALL {
            t.act(Action::SetKey(hotkey, Some(refused)));
            assert_eq!(t.settings().keys, Bindings::default(), "{refused:?}");
        }
    }
    // Execute: a key on no keyboard this listener reads.
    let execute = Trigger::Key(Key::from_usage(0x74).unwrap());
    t.act(Action::SetKey(Deafen, Some(execute)));
    t.act(Action::SetKey(TalkKey, Some(F13)));
    assert_eq!(t.talk().unseen, bound(&[(Deafen, execute)]));
    t.act(Action::SetKey(Deafen, None));
    assert!(t.talk().unseen.is_empty());
}

/// The talk button and the key each hold the talk; leaving the uplink,
/// a mode switch or a disconnect lets go of both.
#[test]
fn the_key_or_the_button_holds_the_talk_until_a_reset() {
    let (mut t, link) = T::talking_by_key();
    assert_eq!(t.act(Action::Talk(true)), [Out::Talk(Some(true))]);
    assert_eq!(t.key(Report::Down(TalkKey)), []);
    assert_eq!(t.act(Action::Talk(false)), [], "the key still holds it");
    assert_eq!(t.key(Report::Up(TalkKey)), [Out::Talk(Some(false))]);

    t.act(Action::Talk(true));
    let out = t.act(Action::SetMuted(true));
    assert!(out.contains(&Out::Talk(Some(false))), "{out:?}");
    t.act(Action::SetMuted(false));
    let muted = VoiceState {
        off: false,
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

    t.key(Report::Down(TalkKey));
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

/// A press with the microphone muted, or with nowhere to send, shows no
/// talk and tells the media nothing; the key still held when the
/// microphone sends again talks.
#[test]
fn a_press_talks_only_while_the_microphone_sends() {
    let (mut t, link) = T::talking_by_key();
    t.act(Action::SetMuted(true));
    assert_eq!(t.key(Report::Down(TalkKey)), []);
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
    assert_eq!(t.key(Report::Down(TalkKey)), [], "no server");
    assert!(!t.talk().held, "no server");
}

/// A disconnect lets go of the key and the button also while muted,
/// so coming back and unmuting never talks without a new press.
#[test]
fn a_disconnect_while_muted_lets_go_of_the_press() {
    let (mut t, _) = T::talking_by_key();
    t.act(Action::SetMuted(true));
    t.key(Report::Down(TalkKey));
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
    assert_eq!(t.key(Report::Up(TalkKey)), []);
    assert_eq!(
        t.key(Report::Down(TalkKey)),
        [Out::Talk(Some(true))],
        "a new press"
    );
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

/// In the voice mode, a bound mute or deafen key runs the listener, and
/// each press toggles what the call bar's buttons toggle; the talk key is
/// not told to it and talks in no mode but the key mode.
#[test]
fn the_mute_and_deafen_keys_toggle_in_every_mode() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.settle(link);
    assert_eq!(t.act(Action::SetKey(TalkKey, Some(F13))), []);
    let out = t.act(Action::SetKey(Mute, Some(BACK)));
    assert_eq!(out, [Out::Listen(true), Out::Bind(bound(&[(Mute, BACK)]))]);
    t.key(Report::Access(Access::Ready));

    // The talk key talks only in the key mode.
    assert_eq!(t.key(Report::Down(TalkKey)), []);
    assert!(!t.talk().held);
    t.key(Report::Up(TalkKey));
    let out = t.act(Action::SetTransmit(Transmit::Key));
    let both = bound(&[(TalkKey, F13), (Mute, BACK)]);
    assert!(out.contains(&Out::Bind(both)), "{out:?}");
    assert_eq!(t.key(Report::Down(TalkKey)), [Out::Talk(Some(true))]);
    t.key(Report::Up(TalkKey));
    let out = t.act(Action::SetTransmit(Transmit::Voice));
    assert!(out.contains(&Out::Bind(bound(&[(Mute, BACK)]))), "{out:?}");

    let state = |t: &mut T| {
        let s = t.settings();
        (s.muted, s.sound_off)
    };
    t.key(Report::Down(Mute));
    assert_eq!(state(&mut t), (true, false));
    t.key(Report::Up(Mute));
    assert_eq!(state(&mut t), (true, false), "a release does nothing");
    t.key(Report::Down(Mute));
    assert_eq!(state(&mut t), (false, false));

    let right_alt = Trigger::Key(Key::from_usage(0xE6).unwrap());
    let out = t.act(Action::SetKey(Deafen, Some(right_alt)));
    let both = bound(&[(Mute, BACK), (Deafen, right_alt)]);
    assert_eq!(out, [Out::Bind(both)]);
    t.key(Report::Down(Deafen));
    assert_eq!(state(&mut t), (true, true));
    t.key(Report::Down(Mute));
    assert_eq!(state(&mut t), (false, false), "unmuting turns the sound on");
    t.key(Report::Down(Deafen));
    t.key(Report::Down(Deafen));
    assert_eq!(state(&mut t), (false, false));

    t.act(Action::SetTransmit(Transmit::Key));
    t.key(Report::Down(Mute));
    assert_eq!(state(&mut t), (true, false), "the mute key acts in both");

    // With no mute or deafen key, the voice mode needs no listener, and
    // a late press of a key it no longer has does nothing.
    t.act(Action::SetTransmit(Transmit::Voice));
    t.act(Action::SetKey(Deafen, None));
    let out = t.act(Action::SetKey(Mute, None));
    assert_eq!(out, [Out::Listen(false)]);
    t.key(Report::Down(Mute));
    assert_eq!(state(&mut t), (true, false));
}

/// Out of voice the mute and deafen keys still toggle what the call bar's
/// buttons toggle, and the talk key talks nowhere; back in voice it talks.
#[test]
fn out_of_voice_the_mute_and_deafen_keys_act_and_the_talk_key_does_not() {
    let (mut t, link) = T::talking_by_key();
    let right_alt = Trigger::Key(Key::from_usage(0xE6).unwrap());
    t.act(Action::SetKey(TalkKey, Some(F13)));
    t.act(Action::SetKey(Mute, Some(BACK)));
    t.act(Action::SetKey(Deafen, Some(right_alt)));
    let mut out = t.act(Action::LeaveVoice(A));
    assert_eq!(t.m.uplink(), None);

    let state = |t: &mut T| {
        let s = t.settings();
        (s.muted, s.sound_off)
    };
    out.extend(t.key(Report::Down(Mute)));
    assert_eq!(state(&mut t), (true, false));
    out.extend(t.key(Report::Down(Deafen)));
    assert_eq!(state(&mut t), (true, true));
    out.extend(t.key(Report::Down(Deafen)));
    out.extend(t.key(Report::Down(Mute)));
    assert_eq!(state(&mut t), (false, false));

    let down = t.key(Report::Down(TalkKey));
    assert!(!down.contains(&Out::Talk(Some(true))), "{down:?}");
    assert!(!t.talk().held, "out of voice");
    t.key(Report::Up(TalkKey));

    out.extend(t.act(Action::JoinVoice {
        server: A,
        channel: LOBBY,
    }));
    // The server echoes each state sent, in order.
    for o in out {
        if let Out::Send(A, ClientMsg::SetState(state)) = o {
            t.msg(A, link, ServerMsg::State { id: ME, state });
        }
    }
    assert_eq!(t.m.uplink(), Some(A));
    assert_eq!(t.key(Report::Down(TalkKey)), [Out::Talk(Some(true))]);
}

/// A key chosen for another row moves there, and the moved binding is
/// kept.
#[test]
fn a_captured_key_moves_from_the_row_that_had_it() {
    let mut t = T::new();
    t.act(Action::SetKey(TalkKey, Some(F13)));
    t.act(Action::SetKey(Mute, Some(BACK)));
    t.act(Action::CaptureKey(Some(Deafen)));
    t.key(captured(1, F13));
    let moved = bound(&[(Mute, BACK), (Deafen, F13)]);
    assert_eq!(t.settings().keys, moved);
    assert_eq!(t.store.load(ME).unwrap().prefs.keys, moved);
}

/// The system asks the user for access once a press of a key row starts
/// a capture, and not before: a user with no hotkey never sees it.
#[test]
fn access_is_asked_when_the_user_first_binds() {
    let mut t = T::new();
    let out = t.act(Action::CaptureKey(Some(Mute)));
    assert!(!out.contains(&Out::AskKeyAccess), "{out:?}");
    assert_eq!(
        t.key(Report::Access(Access::Undetermined)),
        [Out::AskKeyAccess]
    );
    assert_eq!(t.key(Report::Access(Access::Undetermined)), []);
    t.act(Action::CaptureKey(None));
    assert_eq!(t.talk().access, None, "no listener");

    // In the key mode the listener runs with no key: it says it waits
    // for access, and the system asks only once a capture starts.
    let out = t.act(Action::SetTransmit(Transmit::Key));
    assert!(!out.contains(&Out::AskKeyAccess), "{out:?}");
    assert_eq!(t.key(Report::Access(Access::Undetermined)), []);
    let out = t.act(Action::CaptureKey(Some(TalkKey)));
    assert_eq!(out, [Out::Capture(Some(2)), Out::AskKeyAccess]);
}
