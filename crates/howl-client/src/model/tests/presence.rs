use super::*;

/// What each login of `A` asks first: the extensions, as a message
/// resolves its command by them.
const LIST: Out = Out::Send(A, ClientMsg::Extensions);

/// The server drops voice from a user it holds muted, so the mic opens only
/// once the server has the unmuted state.
#[test]
fn the_mic_opens_only_after_the_server_holds_the_user_unmuted() {
    let mut t = T::new();
    t.act(Action::SetMuted(true));
    let link = t.online(A, vec![]);
    assert_eq!(t.m.uplink(), None);
    let held_muted = ServerMsg::State {
        id: ME,
        state: VoiceState {
            off: false,
            muted: true,
            deafened: false,
        },
    };
    t.msg(A, link, held_muted);
    assert_eq!(t.act(Action::SetMuted(false)), [set_state(A, false, false)]);
    assert_eq!(t.m.uplink(), None);
    let held = ServerMsg::State {
        id: ME,
        state: VoiceState::default(),
    };
    assert_eq!(t.msg(A, link, held), [Out::Mic(true)]);
    assert_eq!(t.m.uplink(), Some(A));
}

#[test]
fn the_mic_goes_to_the_active_server_and_the_others_hold_the_user_muted() {
    let mut t = T::new();
    let a = t.online(A, vec![]);
    assert_eq!(t.settings().active, Some(A));
    let dial = t.act(Action::Connect(B));
    let b = T::dialed(&dial, B);
    let welcome = welcome(vec!["Lobby".into()], vec![]);
    let list = Out::Send(B, ClientMsg::Extensions);
    assert_eq!(t.event(B, b, welcome), [list, set_state(B, true, false)]);
    assert_eq!(t.settings().active, Some(A));
    assert_eq!(t.m.uplink(), Some(A));

    let out = t.act(Action::SetActive(B));
    assert_eq!(
        out,
        [
            set_state(A, true, false),
            set_state(B, false, false),
            Out::Mic(false)
        ]
    );
    let held = |muted| ServerMsg::State {
        id: ME,
        state: VoiceState {
            off: false,
            muted,
            deafened: false,
        },
    };
    t.msg(A, a, held(true));
    // B echoes the muted state sent at its Welcome first.
    assert_eq!(t.msg(B, b, held(true)), []);
    assert_eq!(t.m.uplink(), None);
    assert_eq!(t.msg(B, b, held(false)), [Out::Mic(true)]);
    assert_eq!(t.m.uplink(), Some(B));

    t.act(Action::Disconnect(B));
    assert_eq!((t.settings().active, t.m.uplink()), (Some(B), None));
}

/// A login that lands in another channel than the user was in, as one to
/// a server before wire revision 5 lands in the first, is followed by the
/// move back. The view holds the user where the server does,
/// and names the channel the move goes to, whose chat shows, while the
/// mic waits for the echo. A move of the user's own shows so too.
#[test]
fn a_move_on_its_way_shows_apart_from_where_the_server_holds_the_user() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1), user(3, 2)]);
    let (lobby, side) = (ChannelId(1), ChannelId(2));
    t.act(Action::Join {
        server: A,
        channel: side,
    });
    t.msg(
        A,
        link,
        ServerMsg::Moved {
            id: ME,
            channel: side,
            by: None,
        },
    );
    // Where the server holds the user, where a move takes them, and the
    // chat shown.
    let mine = |t: &mut T| {
        let room = t.room(A);
        let me = room.members.iter().find(|m| m.id == ME).unwrap().channel;
        (me, room.going, t.chat(A).unwrap().channel)
    };
    assert_eq!(mine(&mut t), (side, None, side));
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let until = t.retry_until(A);
    let wait = until - t.now;
    let link = T::dialed(&t.pass(wait), A);
    let welcome = welcome(
        vec!["Lobby".into(), "Side".into()],
        vec![user(2, 1), user(3, 2)],
    );
    let out = t.event(A, link, welcome);
    assert!(
        out.contains(&Out::Send(A, ClientMsg::Move(side))),
        "{out:?}"
    );
    assert_eq!(t.server(A).status, Status::Online);
    assert_eq!(mine(&mut t), (lobby, Some(side), side), "the landing");
    assert_eq!(t.m.uplink(), None, "the mic went before the move back");
    t.msg(
        A,
        link,
        ServerMsg::Moved {
            id: ME,
            channel: side,
            by: None,
        },
    );
    assert_eq!(mine(&mut t), (side, None, side));
    assert_eq!(t.m.uplink(), Some(A));
    t.act(Action::Join {
        server: A,
        channel: lobby,
    });
    assert_eq!(mine(&mut t), (side, Some(lobby), lobby));
    t.msg(
        A,
        link,
        ServerMsg::Moved {
            id: ME,
            channel: lobby,
            by: None,
        },
    );
    assert_eq!(mine(&mut t), (lobby, None, lobby));
}

/// A move the server ends where the user was, as to a channel an admin
/// deleted meanwhile, leaves nothing on its way, and the chat goes back.
#[test]
fn a_move_that_lands_where_it_began_shows_the_channel_the_user_is_in() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let (lobby, side) = (ChannelId(1), ChannelId(2));
    t.act(Action::Join {
        server: A,
        channel: side,
    });
    assert_eq!(t.room(A).going, Some(side));
    t.msg(
        A,
        link,
        ServerMsg::Moved {
            id: ME,
            channel: lobby,
            by: None,
        },
    );
    assert_eq!(t.room(A).going, None);
    assert_eq!(t.chat(A).unwrap().channel, lobby);
}

#[test]
fn moving_shows_the_new_channel_under_the_name_sent() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let out = t.act(Action::Join {
        server: A,
        channel: ChannelId(2),
    });
    let move_to_side = Out::Send(A, ClientMsg::Move(ChannelId(2)));
    assert_eq!(out, [move_to_side, Out::Mic(false)]);
    let again = Action::Join {
        server: A,
        channel: ChannelId(2),
    };
    assert_eq!(t.act(again), []);
    let moved = ServerMsg::Moved {
        id: ME,
        channel: ChannelId(2),
        by: None,
    };
    t.msg(A, link, moved);
    let room = t.room(A);
    let me = room.members.iter().find(|m| m.id == ME).unwrap();
    assert_eq!(me.channel, ChannelId(2));
    assert_eq!(me.name, "Ann");
}

/// The mic goes only to the server the user chose. When it is offline,
/// whether the user left it, it refused them or they chose it so, the mic
/// goes nowhere; it never moves to a server the user did not choose.
#[test]
fn the_mic_goes_only_to_the_server_the_user_chose() {
    let unmuted = |out: &[Out], key| out.contains(&set_state(key, false, false));
    let ends: [fn(&mut T, u64) -> Vec<Out>; 2] = [
        |t, _| t.act(Action::Disconnect(A)),
        |t, a| t.event(A, a, LinkEvent::Closed(CloseReason::Full)),
    ];
    for end in ends {
        let mut t = T::new();
        let a = t.online(A, vec![]);
        t.online(B, vec![]);
        assert_eq!(t.m.uplink(), Some(A));
        let out = end(&mut t, a);
        assert!(!unmuted(&out, B), "{out:?}");
        assert_eq!((t.active(), t.m.uplink()), (Some(A), None));
        let a = T::dialed(&t.act(Action::Connect(A)), A);
        assert_eq!(t.welcome(A, a, &["Lobby"]), [LIST, Out::Mic(true)]);
    }

    let mut t = T::new();
    t.act(Action::AddServer {
        key: C,
        addr: "c:1".into(),
        invite: None,
        channel: None,
    });
    t.online(A, vec![]);
    t.online(B, vec![]);
    let out = t.act(Action::SetActive(C));
    assert_eq!(out, [set_state(A, true, false), Out::Mic(false)]);
    assert_eq!((t.active(), t.m.uplink()), (Some(C), None));
    assert_eq!(t.act(Action::SetActive(ServerKey([0x99; 32]))), []);
    assert_eq!(t.active(), Some(C));
    let c = T::dialed(&t.act(Action::Connect(C)), C);
    let list = Out::Send(C, ClientMsg::Extensions);
    assert_eq!(t.welcome(C, c, &["Lobby"]), [list, Out::Mic(true)]);
    t.act(Action::RemoveServer(C));
    assert_eq!((t.active(), t.m.uplink()), (None, None));
}

/// While the chosen server retries, its room stays on screen and the mic
/// waits for it: it never moves to people the user did not choose.
#[test]
fn the_mic_waits_for_the_chosen_server_while_it_retries() {
    let mut t = T::new();
    t.online(A, vec![]);
    let b = t.online(B, vec![]);
    t.act(Action::SetActive(B));
    let out = t.event(B, b, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(t.active(), Some(B));
    assert!(!out.contains(&set_state(A, false, false)), "{out:?}");
    assert_eq!(t.m.uplink(), None);
}

/// The server's channels may change while it is away, so the channel the
/// user chose is found again by its id. The mic waits until the server
/// has moved the user there.
#[test]
fn the_channel_chosen_is_found_by_id_and_the_mic_waits_for_the_move() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.act(Action::Join {
        server: A,
        channel: ChannelId(2),
    });
    let moved = |channel| ServerMsg::Moved {
        id: ME,
        channel: ChannelId(channel),
        by: None,
    };
    assert_eq!(t.msg(A, link, moved(2)), [Out::Mic(true)]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.act(Action::NetworkChanged), A);
    let out = t.welcome(A, link, &["Lobby", "Other", "Side"]);
    assert_eq!(out, [LIST, Out::Send(A, ClientMsg::Move(ChannelId(2)))]);
    assert_eq!(t.m.uplink(), None);
    assert_eq!(t.msg(A, link, moved(2)), [Out::Mic(true)]);
}

/// A Join for a channel the room does not have changes nothing.
#[test]
fn a_join_outside_the_room_is_ignored() {
    let mut t = T::new();
    t.online(A, vec![]);
    let join = |channel| Action::Join {
        server: A,
        channel: ChannelId(channel),
    };
    assert_eq!(t.act(join(3)), []);
    assert_eq!(
        t.act(Action::Join {
            server: B,
            channel: ChannelId(1)
        }),
        []
    );
}

/// A new name reaches an online server at once; the member and the
/// later messages take it from the server's echo. A name the server
/// would refuse is not sent.
#[test]
fn a_new_name_reaches_an_online_server() {
    let mut t = T::new();
    let a = t.online(A, vec![]);
    t.online(B, vec![]);
    t.act(Action::SetServerName {
        server: B,
        name: Some("Ann on B".into()),
    });
    assert_eq!(
        t.act(Action::SetName("Annie".into())),
        [Out::Send(A, ClientMsg::Rename("Annie".into()))]
    );
    assert_eq!(t.act(Action::SetName("Annie".into())), []);
    t.msg(
        A,
        a,
        ServerMsg::Renamed {
            id: ME,
            name: "Annie".into(),
        },
    );
    let me = |t: &mut T, key| {
        let room = t.room(key);
        room.members.into_iter().find(|m| m.id == ME).unwrap().name
    };
    assert_eq!(me(&mut t, A), "Annie");
    assert_eq!(me(&mut t, B), "Ann");
    t.say("hi");
    assert_eq!(t.chat(A).unwrap().messages[0].name, "Annie");
    assert_eq!(t.act(Action::SetName(" ".into())), []);
}

/// Two moves out and back leave the user where they were, but the server
/// may not have made either yet: the mic waits for both.
#[test]
fn the_mic_waits_for_every_move_sent() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let join = |channel| Action::Join {
        server: A,
        channel: ChannelId(channel),
    };
    let moved = |channel| ServerMsg::Moved {
        id: ME,
        channel: ChannelId(channel),
        by: None,
    };
    t.act(join(2));
    let out = t.act(join(1));
    assert!(!out.contains(&Out::Mic(true)), "{out:?}");
    assert_eq!(t.m.uplink(), None);
    t.msg(A, link, moved(2));
    assert_eq!(t.m.uplink(), None);
    assert_eq!(t.msg(A, link, moved(1)), [Out::Mic(true)]);
}

/// A user who disconnects starts in the first channel next time.
#[test]
fn a_disconnect_forgets_the_channel_chosen() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.act(Action::Join {
        server: A,
        channel: ChannelId(2),
    });
    t.msg(
        A,
        link,
        ServerMsg::Moved {
            id: ME,
            channel: ChannelId(2),
            by: None,
        },
    );
    t.act(Action::Disconnect(A));
    let link = T::dialed(&t.act(Action::Connect(A)), A);
    let out = t.welcome(A, link, &["Lobby", "Side"]);
    assert!(
        !out.iter()
            .any(|o| matches!(o, Out::Send(_, ClientMsg::Move(_)))),
        "{out:?}"
    );
}

/// An invite link's `c` field chooses the channel after join, for a new
/// server and a saved one; a channel the server lacks leaves the user in
/// the first channel, where a login that names no channel lands.
#[test]
fn an_invite_channel_is_entered_after_welcome() {
    const C: ServerKey = ServerKey([0xc; 32]);
    let mut t = T::new();
    let moves = |out: &[Out]| -> Vec<(ServerKey, ChannelId)> {
        (out.iter())
            .filter_map(|o| match o {
                Out::Send(key, ClientMsg::Move(c)) => Some((*key, *c)),
                _ => None,
            })
            .collect()
    };
    for (key, channel, moved) in [
        (C, "Side", Some(ChannelId(2))),
        (A, "Side", Some(ChannelId(2))),
        (B, "Gone", None),
    ] {
        t.act(Action::AddServer {
            key,
            addr: "10:1".into(),
            invite: Some(Token([3; 16])),
            channel: Some(channel.into()),
        });
        let link = T::dialed(&t.act(Action::Connect(key)), key);
        let out = t.welcome(key, link, &["Lobby", "Side"]);
        let want: Vec<_> = moved.into_iter().map(|c| (key, c)).collect();
        assert_eq!(moves(&out), want, "{key:?}");
    }
}

/// Online, a link for the same server moves the user to its channel, or
/// to the first one when the link names none or one the server lacks;
/// the server's own name stays.
#[test]
fn a_link_for_an_online_server_moves_to_its_channel_and_keeps_the_name() {
    let mut t = T::new();
    let link = T::dialed(&t.act(Action::Connect(A)), A);
    t.welcome(A, link, &["Lobby", "Side"]);
    t.msg(
        A,
        link,
        ServerMsg::Server(ServerInfo {
            name: Some("西湖".into()),
            ..two_channels()
        }),
    );
    let paste = |t: &mut T, channel: Option<&str>| {
        t.act(Action::AddServer {
            key: A,
            addr: "10:1".into(),
            invite: None,
            channel: channel.map(Into::into),
        })
    };
    let side = Out::Send(A, ClientMsg::Move(ChannelId(2)));
    let first = Out::Send(A, ClientMsg::Move(ChannelId(1)));
    assert!(paste(&mut t, Some("Side")).contains(&side));
    assert!(paste(&mut t, None).contains(&first));
    assert!(paste(&mut t, Some("Side")).contains(&side));
    assert!(paste(&mut t, Some("Gone")).contains(&first));
    assert_eq!(t.server(A).label, "西湖");
}

/// An admin's move becomes this user's choice: it sends no move back,
/// tells who moved them, ends the share, and a reconnect returns there.
#[test]
fn an_admins_move_becomes_the_choice_and_holds_through_a_reconnect() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let share_test = Action::Share {
        server: A,
        channel: LOBBY,
        source: TEST,
    };
    let out = t.act(share_test);
    assert_eq!(out, [share(Some(TEST), 1), viewers([2])]);
    let out = t.msg(A, link, moved_by(SIDE, Some(ADMIN)));
    assert_eq!(
        out,
        [share(None, 2)],
        "the share ends and no move goes back"
    );
    let room = t.room(A);
    let me = room.members.iter().find(|m| m.id == ME).unwrap();
    assert_eq!(me.channel, SIDE);
    let notice = room.notice.expect("a notice");
    assert_eq!((notice.kind, notice.user), (NoticeKind::Moved(SIDE), ADMIN));
    assert_eq!(t.m.audience(), Some((A, SIDE)), "nothing to wait for");

    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.act(Action::NetworkChanged), A);
    let out = t.welcome(A, link, &["Lobby", "Side"]);
    assert_eq!(out, [LIST, Out::Send(A, ClientMsg::Move(SIDE))]);
}

/// The channels as an admin placed them, Lobby and Side keeping their
/// ids.
fn placed(names: &[&str]) -> ServerMsg {
    let names = names.iter().map(|n| n.to_string()).collect();
    let LinkEvent::Welcome { server, .. } = welcome(names, vec![]) else {
        unreachable!()
    };
    ServerMsg::Server(server)
}

/// A session holds its channel by id: an admin who puts another channel
/// first moves no one, whether the user never chose or came by a link
/// that names a channel the server lacks.
#[test]
fn an_admins_reorder_moves_no_one() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    assert_eq!(moves(&t.msg(A, link, placed(&["Side", "Lobby"]))), []);
    let out = t.act(Action::AddServer {
        key: A,
        addr: "10:1".into(),
        invite: None,
        channel: Some("Gone".into()),
    });
    assert_eq!(moves(&out), [SIDE], "to the first channel");
    t.msg(A, link, moved_by(SIDE, None));
    assert_eq!(moves(&t.msg(A, link, placed(&["Lobby", "Side"]))), []);
}

/// A channel chosen that an admin deletes while the move there is on its
/// way leaves the user where the server holds them, and a reorder after
/// that moves no one.
#[test]
fn a_choice_of_a_deleted_channel_stays_where_the_user_is() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.msg(A, link, placed(&["Lobby", "Side", "Games"]));
    let games = t.room(A).channels[2].id;
    t.join(link, 2);
    let out = t.act(Action::Join {
        server: A,
        channel: games,
    });
    assert_eq!(moves(&out), [games]);
    let out = t.msg(A, link, placed(&["Lobby", "Side"]));
    assert!(moves(&out).iter().all(|c| *c == SIDE), "{out:?}");
    t.msg(A, link, moved_by(SIDE, None));
    t.msg(A, link, moved_by(SIDE, None));
    assert_eq!(moves(&t.msg(A, link, placed(&["Side", "Lobby"]))), []);
    assert_eq!(moves(&t.msg(A, link, placed(&["Lobby", "Side"]))), []);
    assert_eq!(t.chat(A).unwrap().channel, SIDE);
}

/// After a drop, the channel to go back to may go before the move there
/// lands. The answer to that move ends the wait, and the view shows the
/// channel the server holds the user in, which the user may page back in.
#[test]
fn a_move_back_to_a_channel_that_went_shows_where_the_user_is() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.join(link, 2);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.act(Action::NetworkChanged), A);
    let out = t.welcome(A, link, &["Lobby", "Side"]);
    assert_eq!(out, [LIST, Out::Send(A, ClientMsg::Move(SIDE))]);
    t.msg(A, link, history(1, 100..100 + H));
    assert_eq!(t.chat(A).unwrap().channel, SIDE, "shown where it was");
    t.msg(A, link, placed(&["Lobby"]));
    t.msg(A, link, moved_by(LOBBY, None));
    t.msg(A, link, moved_by(LOBBY, None));
    assert_eq!(t.chat(A).unwrap().channel, LOBBY);
    assert_eq!(t.said(A).len(), HISTORY);
    let out = t.act(Action::Older(A));
    let asked = ClientMsg::Page {
        channel: LOBBY,
        before: 100,
    };
    assert!(out.contains(&Out::Send(A, asked)), "{out:?}");
    t.msg(A, link, page(100, 100 - H..100, false));
    assert_eq!(t.said(A).len(), 2 * HISTORY);
}

/// The server takes a move of this user's own after an admin's that
/// came first, so the own one wins and the mic waits for its answer,
/// even when the admin's move left nothing for it to change.
#[test]
fn an_own_move_on_its_way_wins_over_an_admins_and_each_is_answered() {
    let mut t = T::new();
    t.act(Action::Connect(A));
    let link = t.link(A);
    t.welcome(A, link, &["Lobby", "Side", "Games"]);
    let games = ChannelId(3);
    let out = t.act(Action::Join {
        server: A,
        channel: SIDE,
    });
    assert!(
        out.contains(&Out::Send(A, ClientMsg::Move(SIDE))),
        "{out:?}"
    );
    assert!(t.msg(A, link, moved_by(games, Some(ADMIN))).is_empty());
    assert_eq!(t.m.uplink(), None);
    assert_eq!(t.msg(A, link, moved_by(SIDE, None)), [Out::Mic(true)]);

    // The admin moves this user where their own move goes: the server
    // answers that one with the channel they stay in.
    t.act(Action::Join {
        server: A,
        channel: LOBBY,
    });
    assert!(t.msg(A, link, moved_by(LOBBY, Some(ADMIN))).is_empty());
    assert_eq!(t.m.uplink(), None);
    assert_eq!(t.msg(A, link, moved_by(LOBBY, None)), [Out::Mic(true)]);
    let room = t.room(A);
    let me = room.members.iter().find(|m| m.id == ME).unwrap();
    assert_eq!(me.channel, LOBBY);
}

/// One move ends the share and the watch of the channel left: the plane
/// hears both before the server hears the move, and the mic waits for
/// its echo.
#[test]
fn a_move_ends_the_share_then_the_watch_then_moves() {
    let mut t = T::new();
    let other = user(2, 1);
    sharing_and_watching(&mut t, &other);
    let out = t.act(Action::Join {
        server: A,
        channel: SIDE,
    });
    assert_eq!(
        out,
        [
            share(None, 2),
            watch(None, 2),
            Out::Send(A, ClientMsg::Move(SIDE)),
            Out::Mic(false),
        ]
    );
}
