use super::*;
use crate::view::{Game, Playing};

fn state(muted: bool, off: bool) -> ClientMsg {
    ClientMsg::SetState(VoiceState {
        muted,
        deafened: false,
        off,
    })
}

/// The server's echo of this user's state.
fn echoed(muted: bool, off: bool) -> ServerMsg {
    let ClientMsg::SetState(state) = state(muted, off) else {
        unreachable!()
    };
    ServerMsg::State { id: ME, state }
}

fn sends(out: &[Out]) -> Vec<&ClientMsg> {
    (out.iter())
        .filter_map(|o| match o {
            Out::Send(A, msg) => Some(msg),
            _ => None,
        })
        .collect()
}

fn in_voice(t: &mut T, key: ServerKey) -> bool {
    let room = t.room(key);
    room.members.iter().find(|m| m.id == ME).unwrap().in_voice
}

/// Out of voice the user stays online in their channel: the server holds
/// them `off`, the microphone goes nowhere, and the device closes with no
/// other call. Back in voice in another channel, the move goes before the
/// state, so the user never shows in the old channel's voice.
#[test]
fn leaving_voice_stays_online_and_joining_comes_back_through_the_channel() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    assert_eq!(t.settings().talking_to, Some(A));
    let out = t.act(Action::LeaveVoice(A));
    assert_eq!(sends(&out), [&state(false, true)]);
    assert!(out.contains(&Out::Mic(false)), "{out:?}");
    assert!(out.contains(&Out::CloseDevice), "{out:?}");
    assert!(!in_voice(&mut t, A), "the choice shows at once");
    assert_eq!(t.server(A).status, Status::Online);
    assert_eq!(t.settings().talking_to, None);
    t.msg(A, link, echoed(false, true));
    assert_eq!(t.settings().talking_to, None, "echoed, still out");

    let out = t.act(Action::JoinVoice {
        server: A,
        channel: SIDE,
    });
    assert_eq!(sends(&out), [&ClientMsg::Move(SIDE), &state(false, false)]);
    assert!(out.iter().any(|o| matches!(o, Out::Devices(_))), "{out:?}");
    assert!(in_voice(&mut t, A));
    let moved = ServerMsg::Moved {
        id: ME,
        channel: SIDE,
        by: None,
    };
    t.msg(A, link, moved);
    let out = t.msg(A, link, echoed(false, false));
    assert!(out.contains(&Out::Mic(true)), "{out:?}");
    assert_eq!(t.settings().talking_to, Some(A));
}

/// Out of voice, a channel opened moves the user and keeps them out.
#[test]
fn out_of_voice_a_join_moves_without_voice() {
    let mut t = T::new();
    t.online(A, vec![]);
    t.act(Action::LeaveVoice(A));
    let out = t.act(Action::Join {
        server: A,
        channel: SIDE,
    });
    assert_eq!(sends(&out), [&ClientMsg::Move(SIDE)]);
    assert!(!in_voice(&mut t, A));
}

/// Out of voice, a share or a watch in the user's own channel does
/// nothing, and none starts by itself once the user is back in voice.
/// Asked for then, each goes out.
#[test]
fn out_of_voice_nothing_is_shared_or_watched() {
    let other = user(2, 1);
    let to_share = Action::Share {
        server: A,
        channel: LOBBY,
        source: TEST,
    };
    let to_watch = Action::Watch {
        server: A,
        share: Some(lobby_share(other.id).id),
    };
    for (ask, goes) in [
        (to_share, share(Some(TEST), 1)),
        (to_watch, watch(Some(other.id), 1)),
    ] {
        let mut t = T::new();
        let link = t.online(A, vec![other.clone()]);
        t.msg(A, link, started(other.id));
        t.act(Action::LeaveVoice(A));
        t.msg(A, link, echoed(false, true));

        assert_eq!(t.act(ask.clone()), []);
        let room = t.room(A);
        assert_eq!((room.share, room.watch), (None, None), "{ask:?}");
        let mut back = t.act(Action::JoinVoice {
            server: A,
            channel: LOBBY,
        });
        back.extend(t.msg(A, link, echoed(false, false)));
        assert!(!back.contains(&goes), "{back:?}");

        let out = t.act(ask);
        assert!(out.contains(&goes), "{out:?}");
    }
}

/// The welcome of a session the server opened out of voice, as a dial
/// with `off` asks: this user in the first channel, `off`.
fn welcome_off(channels: &[&str]) -> LinkEvent {
    let channels = channels.iter().map(|c| c.to_string()).collect();
    let LinkEvent::Welcome {
        mut users,
        server,
        version,
        rev,
    } = welcome(channels, vec![])
    else {
        unreachable!()
    };
    for u in users.iter_mut().filter(|u| u.id == ME) {
        u.state.off = true;
    }
    LinkEvent::Welcome {
        users,
        server,
        version,
        rev,
    }
}

/// Whether the last dial of `key` opens its session out of voice.
fn dialed_off(out: &[Out], key: ServerKey) -> Option<bool> {
    (out.iter().rev()).find_map(|o| match o {
        Out::Dial { server, off, .. } if *server == key => Some(*off),
        _ => None,
    })
}

/// A dropped link keeps the user out of voice: the next session opens out
/// of it, so the server never holds them in the first channel's voice, and
/// only the move back goes. A session the user starts again starts in
/// voice.
#[test]
fn a_reconnect_keeps_voice_off_and_the_users_own_connect_turns_it_on() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.act(Action::Join {
        server: A,
        channel: SIDE,
    });
    t.msg(
        A,
        link,
        ServerMsg::Moved {
            id: ME,
            channel: SIDE,
            by: None,
        },
    );
    t.act(Action::LeaveVoice(A));
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.retry(A);
    assert_eq!(dialed_off(&out, A), Some(true), "{out:?}");
    let link = T::dialed(&out, A);
    let out = t.event(A, link, welcome_off(&["Lobby", "Side"]));
    assert_eq!(
        sends(&out),
        [&ClientMsg::Extensions, &ClientMsg::Move(SIDE)]
    );
    assert!(!in_voice(&mut t, A));

    t.act(Action::Disconnect(A));
    let out = t.act(Action::Connect(A));
    assert_eq!(dialed_off(&out, A), Some(false), "{out:?}");
    let link = t.link(A);
    let out = t.welcome(A, link, &["Lobby", "Side"]);
    assert!(!sends(&out).contains(&&state(false, true)), "{out:?}");
    assert!(in_voice(&mut t, A));

    // A refusal ends the session too.
    t.act(Action::LeaveVoice(A));
    t.event(A, link, LinkEvent::Closed(CloseReason::Kicked));
    let out = t.act(Action::Connect(A));
    assert_eq!(dialed_off(&out, A), Some(false), "{out:?}");
    let link = t.link(A);
    let out = t.welcome(A, link, &["Lobby", "Side"]);
    assert!(!sends(&out).contains(&&state(false, true)), "{out:?}");
    assert!(in_voice(&mut t, A));
}

/// The choice to leave voice outlasts a restart: the start dials the
/// server out of voice, and the microphone opens for no one, though the
/// user left it unmuted and the server is the active one. Joining voice
/// again is kept too.
#[test]
fn a_restart_keeps_a_server_the_user_left_out_of_voice() {
    let mut t = T::new();
    t.online(A, vec![]);
    t.act(Action::LeaveVoice(A));
    let store = std::mem::replace(&mut t.store, Store::open(":memory:".as_ref(), ME).unwrap());
    let mut m = Model::new(ME, store.load(ME).unwrap(), Cache::empty("/images".into()));
    assert_eq!(dialed_off(&m.take_out(), A), Some(true));
    let mut t = T::with(store);
    let before = t.server(A);
    assert!(before.room.is_none() && !before.voice, "known with no room");
    let link = t.link(A);
    let out = t.event(A, link, welcome_off(&["Lobby", "Side"]));
    assert_eq!(sends(&out), [&ClientMsg::Extensions]);
    assert!(!out.contains(&Out::Mic(true)), "{out:?}");
    assert!(!in_voice(&mut t, A));
    assert_eq!(t.settings().talking_to, None);

    t.act(Action::JoinVoice {
        server: A,
        channel: LOBBY,
    });
    let store = std::mem::replace(&mut t.store, Store::open(":memory:".as_ref(), ME).unwrap());
    let mut m = Model::new(ME, store.load(ME).unwrap(), Cache::empty("/images".into()));
    assert_eq!(dialed_off(&m.take_out(), A), Some(false));
}

/// An import keeps each server's choice of voice: the new identity dials
/// a server the user left out of voice and one they are in into it, at
/// once and at the next start. The chat chosen to see goes with the
/// session, as at any end.
#[test]
fn an_import_keeps_each_servers_voice_and_forgets_the_chat_chosen() {
    let mut t = T::new();
    t.online(A, vec![]);
    t.online(B, vec![]);
    t.act(Action::LeaveVoice(A));
    t.act(Action::ViewChat {
        server: A,
        channel: Some(SIDE),
    });
    t.m.set_me(OTHER);
    let out = t.step();
    assert_eq!(
        (dialed_off(&out, A), dialed_off(&out, B)),
        (Some(true), Some(false))
    );
    let LinkEvent::Welcome {
        mut users,
        server,
        version,
        rev,
    } = welcome_off(&["Lobby", "Side"])
    else {
        unreachable!()
    };
    for u in users.iter_mut().filter(|u| u.id == ME) {
        u.id = OTHER;
    }
    let link = t.link(A);
    let welcome = LinkEvent::Welcome {
        users,
        server,
        version,
        rev,
    };
    let out = t.event(A, link, welcome);
    assert_eq!(sends(&out), [&ClientMsg::Extensions]);
    let room = t.room(A);
    let other = room.members.iter().find(|m| m.id == OTHER).unwrap();
    assert!(!other.in_voice);
    assert_eq!(room.viewing, None);
    assert_eq!(t.chat(A).unwrap().channel, LOBBY);

    let store = std::mem::replace(
        &mut t.store,
        Store::open(":memory:".as_ref(), OTHER).unwrap(),
    );
    let mut m = Model::new(
        OTHER,
        store.load(OTHER).unwrap(),
        Cache::empty("/images".into()),
    );
    let out = m.take_out();
    assert_eq!(
        (dialed_off(&out, A), dialed_off(&out, B)),
        (Some(true), Some(false))
    );
}

/// Leaving voice stops its sound here at once, before the server's echo:
/// the media drops what it holds of each speaker there and keeps their
/// gain, no datagram of theirs plays, and no one shows speaking.
#[test]
fn leaving_voice_stops_its_sound_at_once() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let bob = t.m.speaker(A, link, VoiceId(2)).expect("Bob plays");
    t.m.speaking(bob, true);
    assert!(t.room(A).members.iter().any(|m| m.speaking));
    let out = t.act(Action::LeaveVoice(A));
    assert!(out.contains(&Out::Hush(bob)), "{out:?}");
    assert!(!out.contains(&Out::Forget(bob)), "{out:?}");
    assert_eq!(t.m.speaker(A, link, VoiceId(2)), None);
    assert!(!t.room(A).members.iter().any(|m| m.speaking));
}

/// Another call keeps the device open while one server leaves voice.
#[test]
fn the_device_stays_open_while_another_server_holds_a_call() {
    let mut t = T::new();
    t.online(A, vec![]);
    t.online(B, vec![]);
    let out = t.act(Action::LeaveVoice(A));
    assert!(!out.contains(&Out::CloseDevice), "{out:?}");
    let out = t.act(Action::LeaveVoice(B));
    assert!(out.contains(&Out::CloseDevice), "{out:?}");
}

/// The availability chosen goes to each server once, and again only as
/// it changes; while the device is idle `Online` goes as `Away`, and the
/// other choices stay.
#[test]
fn idle_turns_only_online_away() {
    let mut t = T::new();
    let out = sends_of(t.online_out(A));
    assert!(
        !out.iter()
            .any(|m| matches!(m, ClientMsg::SetAvailability { .. })),
        "the server starts each session online: {out:?}"
    );
    let reach = |availability, note: Option<&str>| ClientMsg::SetAvailability {
        availability,
        note: note.map(Into::into),
    };
    let out = t.act(Action::SetIdle(true));
    assert_eq!(sends(&out), [&reach(Availability::Away, None)]);
    assert_eq!(
        t.settings().availability,
        Availability::Online,
        "the choice"
    );
    let out = t.act(Action::SetIdle(false));
    assert_eq!(sends(&out), [&reach(Availability::Online, None)]);
    let out = t.act(Action::SetAvailability(Availability::Busy));
    assert_eq!(sends(&out), [&reach(Availability::Busy, None)]);
    assert_eq!(
        sends(&t.act(Action::SetIdle(true))),
        Vec::<&ClientMsg>::new()
    );
    let out = t.act(Action::SetNote(Some("开会".into())));
    assert_eq!(sends(&out), [&reach(Availability::Busy, Some("开会"))]);
    let long = Some("长".repeat(howl_proto::MAX_NAME_CHARS + 1));
    assert_eq!(
        sends(&t.act(Action::SetNote(long))),
        Vec::<&ClientMsg>::new()
    );
    assert_eq!(
        t.settings().note.as_deref(),
        Some("开会"),
        "a bad note is not kept"
    );
    let out = t.act(Action::SetAvailability(Availability::Online));
    assert_eq!(sends(&out), [&reach(Availability::Away, Some("开会"))]);
}

/// The server's word of who is in voice and how to reach them shows on
/// each member, and someone leaving voice leaves this user's call.
#[test]
fn members_show_voice_and_availability_as_the_server_says() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let off = VoiceState {
        off: true,
        ..VoiceState::default()
    };
    t.msg(
        A,
        link,
        ServerMsg::State {
            id: UserId([2; 32]),
            state: off,
        },
    );
    t.msg(
        A,
        link,
        ServerMsg::Availability {
            id: UserId([2; 32]),
            availability: Availability::Busy,
            note: Some("写代码".into()),
        },
    );
    let room = t.room(A);
    let bob = room
        .members
        .iter()
        .find(|m| m.id == UserId([2; 32]))
        .unwrap();
    assert!(!bob.in_voice);
    assert_eq!(bob.availability, Availability::Busy);
    assert_eq!(bob.note.as_deref(), Some("写代码"));
    assert_eq!(room.notice.map(|n| n.kind), Some(NoticeKind::Left));
    assert!(room.presence);
}

/// The game goes out only while the user shares it: once to each server,
/// to each new session again, and gone at once as they stop. Shared
/// again, the one from before stays gone until the device finds it anew.
#[test]
fn the_game_played_goes_out_only_while_shared() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let game = Game::new(570, "Dota 2", Some("刀塔 2"));
    let playing = |playing: &Option<Game>| ClientMsg::SetPlaying(playing.clone().map(|g| g.named));
    let quiet = Vec::<&ClientMsg>::new();

    let out = t.act(Action::SetPlaying(game.clone()));
    assert_eq!(sends(&out), quiet, "not shared");
    assert_eq!(sends(&t.act(Action::SetShareGame(true))), quiet);
    let out = t.act(Action::SetPlaying(game.clone()));
    assert_eq!(sends(&out), [&playing(&game)]);
    assert_eq!(sends(&t.act(Action::SetPlaying(game.clone()))), quiet);
    let on = t.online_out(B);
    assert_eq!(played(&sends_of(on)), [&playing(&game)], "a later server");

    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.retry(A), A);
    let again = sends_of(t.welcome(A, link, &["Lobby", "Side"]));
    assert_eq!(played(&again), [&playing(&game)], "a new session");

    let out = sends_of(t.act(Action::SetShareGame(false)));
    assert_eq!(out, [playing(&None), playing(&None)], "both servers");
    assert_eq!(sends(&t.act(Action::SetShareGame(true))), quiet);
}

/// A server before wire revision 6 hears of no game.
#[test]
fn a_server_before_rev_6_hears_no_game() {
    let mut t = T::new();
    t.online_at(A, vec![], howl_proto::PLAYING_REV - 1);
    let mut out = t.act(Action::SetShareGame(true));
    out.extend(t.act(Action::SetPlaying(Game::new(570, "Dota 2", None))));
    out.extend(t.act(Action::SetShareGame(false)));
    assert_eq!(sends(&out), Vec::<&ClientMsg>::new());
}

/// Each member shows the game the server says they play, until it says
/// none.
#[test]
fn members_show_the_game_the_server_says() {
    let mut t = T::new();
    let bob = UserId([2; 32]);
    let game = howl_proto::Game::new(570, "Dota 2", Some("刀塔 2"));
    let dota = Some(Playing {
        name: "Dota 2".into(),
        name_zh: Some("刀塔 2".into()),
        icon: None,
        wide: None,
    });
    let shown = |t: &mut T| {
        let room = t.room(A);
        let m = room.members.iter().find(|m| m.id == bob).unwrap();
        m.playing.clone()
    };
    let link = t.online(
        A,
        vec![User {
            playing: game.clone(),
            ..user(2, 1)
        }],
    );
    assert_eq!(shown(&mut t), dota, "as the Welcome says");
    for (playing, shows) in [(None, None), (game, dota)] {
        t.msg(A, link, ServerMsg::Playing { id: bob, playing });
        assert_eq!(shown(&mut t), shows);
    }
}

/// The `SetPlaying`s among `sent`.
fn played(sent: &[ClientMsg]) -> Vec<&ClientMsg> {
    (sent.iter())
        .filter(|m| matches!(m, ClientMsg::SetPlaying(_)))
        .collect()
}

/// A message goes to the channel whose chat shows, any one the room has,
/// in voice or out of it, and keeps that channel as it goes again.
#[test]
fn a_message_goes_to_the_channel_viewed_in_voice_or_out_of_it() {
    let mut t = T::new();
    t.online(A, vec![]);
    let say = |text: &str, channel| {
        ClientMsg::from(Say {
            channel: Some(channel),
            ..Say::new(ANY, text)
        })
    };
    t.updates();
    t.act(Action::ViewChat {
        server: A,
        channel: Some(SIDE),
    });
    let sent = t.updates().into_iter().find_map(|u| match u {
        Update::Servers(s) => s[0].room.as_ref().map(|r| r.viewing),
        _ => None,
    });
    assert_eq!(sent, Some(Some(SIDE)), "the apps hear of it at once");
    assert_eq!(t.room(A).viewing, Some(SIDE));
    assert_eq!(t.m.say(A, SIDE, "in voice", None, None), Ok(()));
    assert_eq!(masked(t.step()), [Out::Send(A, say("in voice", SIDE))]);
    t.act(Action::LeaveVoice(A));
    assert_eq!(t.m.say(A, SIDE, "out", None, None), Ok(()));
    assert_eq!(masked(t.step()), [Out::Send(A, say("out", SIDE))]);
    assert_eq!(t.m.say(A, LOBBY, "own", None, None), Ok(()));
    assert_eq!(masked(t.step()), [Out::Send(A, say("own", LOBBY))]);
    assert_eq!(
        t.m.say(A, ChannelId(9), "gone", None, None),
        Err(NotSent::NotHere),
        "a channel the server lacks"
    );
    // A join shows the channel joined.
    t.act(Action::JoinVoice {
        server: A,
        channel: LOBBY,
    });
    assert_eq!(t.room(A).viewing, None);
    assert_eq!(t.chat(A).unwrap().channel, LOBBY);
}

/// A server before wire revision 3 knows no voice apart from being
/// online, nor availability: nothing of them goes there, and the user
/// stays in voice.
#[test]
fn a_server_before_rev_3_hears_nothing_of_presence() {
    let mut t = T::new();
    let link = t.online_at(A, vec![], 2);
    assert!(!t.room(A).presence);
    let mut out = t.act(Action::LeaveVoice(A));
    out.extend(t.act(Action::SetAvailability(Availability::Busy)));
    out.extend(t.act(Action::SetIdle(true)));
    out.extend(t.act(Action::SetNote(Some("忙".into()))));
    assert_eq!(sends(&out), Vec::<&ClientMsg>::new());
    assert!(in_voice(&mut t, A));
    assert_eq!(t.settings().talking_to, Some(A));
    // A session after a drop is the same.
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.retry(A), A);
    t.welcome_at(A, link, &["Lobby", "Side"], 2);
    assert!(in_voice(&mut t, A));
}

impl T {
    /// What connecting `key` sent, through its welcome.
    fn online_out(&mut self, key: ServerKey) -> Vec<Out> {
        let mut out = self.act(Action::Connect(key));
        let link = self.link(key);
        out.extend(self.welcome(key, link, &["Lobby", "Side"]));
        out
    }
}

fn sends_of(out: Vec<Out>) -> Vec<ClientMsg> {
    (out.into_iter())
        .filter_map(|o| match o {
            Out::Send(_, msg) => Some(msg),
            _ => None,
        })
        .collect()
}

/// Out of voice, an invite link to a channel of a server already joined
/// moves the user there and shows its chat, still out of voice, whichever
/// chat showed before.
#[test]
fn out_of_voice_a_link_to_a_channel_shows_it() {
    let mut t = T::new();
    t.online(A, vec![]);
    t.act(Action::LeaveVoice(A));
    t.act(Action::ViewChat {
        server: A,
        channel: Some(LOBBY),
    });
    let out = t.act(Action::AddServer {
        key: A,
        addr: "a:1".into(),
        invite: None,
        channel: Some("Side".into()),
    });
    assert_eq!(sends(&out), [&ClientMsg::Move(SIDE)]);
    assert_eq!(t.chat(A).unwrap().channel, SIDE);
    assert!(!in_voice(&mut t, A));
}

/// A chat chosen to see goes with the session the user ends: connected
/// again, the chat follows them.
#[test]
fn a_disconnect_forgets_the_chat_chosen() {
    let mut t = T::new();
    t.online(A, vec![]);
    t.act(Action::ViewChat {
        server: A,
        channel: Some(SIDE),
    });
    t.act(Action::Disconnect(A));
    t.online(A, vec![]);
    assert_eq!(t.room(A).viewing, None);
    assert_eq!(t.chat(A).unwrap().channel, LOBBY);
}
