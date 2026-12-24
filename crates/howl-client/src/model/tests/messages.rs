use super::*;
use howl_proto::{PRESENCE_REV, Presence, Spot};

/// A message names whom it mentions by id as it goes: the `@` and the
/// name of someone online. Another's message that names this user says
/// so, and keeps its mention through a rename.
#[test]
fn a_mention_goes_by_id_and_marks_the_message_that_names_this_user() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let bob = Mention {
        user: UserId([2; 32]),
        start: 0,
        end: 7,
    };
    let (_, out) = t.say("@user 2 hi");
    assert_eq!(
        masked(out),
        [Out::Send(
            A,
            ClientMsg::Say {
                channel: Some(LOBBY),
                say_id: ANY,
                text: "@user 2 hi".into(),
                mentions: vec![bob],
                image: None,
                file: None,
                command: None,
                reply: None,
                sticker: None,
            }
        )]
    );
    let me = Mention {
        user: ME,
        start: 0,
        end: 3,
    };
    let to_me = howl_proto::Chat {
        mentions: vec![me],
        ..chat(UserId([2; 32]), 5, "@me hi")
    };
    t.msg(A, link, heard(1, to_me));
    t.msg(
        A,
        link,
        ServerMsg::Renamed {
            id: ME,
            name: "renamed".into(),
        },
    );
    let chat = t.chat(A).unwrap();
    let shown = |m: &Message| (m.text.clone(), m.mentions.clone(), m.mentions_me);
    assert_eq!(
        chat.messages.iter().map(shown).collect::<Vec<_>>(),
        // In time order: the server stamped the other at 5.
        [
            ("@me hi".into(), vec![me], true),
            ("@user 2 hi".into(), vec![bob], false),
        ]
    );
}

/// A channel is unread while it has a message numbered past the newest
/// read, whatever the server's clock stamped on it: a message after one
/// read with an older time still counts. Marks go to the server at most
/// once a `READ_GAP`, and stay for the next start; a login keeps the
/// newer of the device's and the server's.
#[test]
fn a_channel_is_unread_by_the_servers_order_and_its_mark_reaches_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![user(2, 1)]);
    let bob = UserId([2; 32]);
    t.msg(A, link, unread([10, 0], [10, 0], vec![]));
    assert_eq!(t.unread(A), [false, false]);
    t.msg(A, link, heard(1, chat(bob, 20, "new")));
    assert_eq!(t.unread(A), [true, false]);
    let all = |t: &mut T| {
        t.act(Action::Read {
            server: A,
            channel: LOBBY,
            seq: u64::MAX,
        })
    };
    assert_eq!(all(&mut t), [], "marks wait for the time");
    assert_eq!(t.unread(A), [false, false]);
    assert_eq!(t.m.deadline(), Some(t.now));
    assert_eq!(t.pass(Duration::ZERO), [read(A, LOBBY, 20)]);
    // The server's clock stepped back.
    let earlier = howl_proto::Chat {
        seq: 21,
        ..chat(bob, 5, "after, stamped before")
    };
    t.msg(A, link, heard(1, earlier));
    assert_eq!(t.unread(A), [true, false], "by seq, not by time");
    all(&mut t);
    assert_eq!(t.pass(Duration::ZERO), [], "too soon after the last");
    assert_eq!(t.pass(READ_GAP), [read(A, LOBBY, 21)]);
    assert_eq!(t.m.deadline(), None);
    drop(t);
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![user(2, 1)]);
    assert_eq!(t.pass(Duration::ZERO), [], "none before the server's");
    // Another device read Side; this one's Lobby mark never reached it.
    t.msg(A, link, unread([21, 30], [15, 30], vec![]));
    assert_eq!(t.unread(A), [false, false]);
    assert_eq!(t.pass(Duration::ZERO), [read(A, LOBBY, 21)]);
    // This user's own message is read: the server marks it so.
    t.msg(A, link, heard(2, chat(ME, 31, "mine")));
    assert_eq!(t.unread(A), [false, false]);
    assert_eq!(t.pass(READ_GAP), []);
}

/// Mentions of this user come from every channel: those a login says are
/// unread, and those heard live, each once, read as their channel is.
/// Lines held that stop before a channel's newest message go, as more
/// came between.
#[test]
fn mentions_come_from_every_channel_and_a_gap_drops_the_lines_before_it() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let bob = UserId([2; 32]);
    let to_me = |seq| howl_proto::Chat {
        mentions: vec![Mention {
            user: ME,
            start: 0,
            end: 3,
        }],
        ..chat(bob, seq, "@me hi")
    };
    t.msg(A, link, heard(2, chat(bob, 4, "old")));
    let posted = |seq| Posted {
        channel: SIDE,
        chat: to_me(seq),
    };
    t.msg(A, link, unread([3, 9], [3, 6], vec![posted(8), posted(7)]));
    let held = |t: &T| t.held(A, SIDE);
    assert_eq!(held(&t), 0, "4 does not adjoin 9");
    t.msg(A, link, heard(2, to_me(10)));
    t.msg(A, link, heard(2, to_me(10)));
    t.msg(A, link, heard(1, chat(ME, 11, "@me mine")));
    let mentions = |t: &mut T| -> Vec<_> {
        (t.room(A).mentions.iter())
            .map(|m| (m.seq, m.channel, m.read, m.live))
            .collect()
    };
    assert_eq!(
        mentions(&mut t),
        [
            (10, SIDE, false, true),
            (8, SIDE, false, false),
            (7, SIDE, false, false)
        ]
    );
    assert_eq!(t.unread(A), [false, true]);
    t.act(Action::Read {
        server: A,
        channel: SIDE,
        seq: 8,
    });
    assert_eq!(
        mentions(&mut t),
        [
            (10, SIDE, false, true),
            (8, SIDE, true, false),
            (7, SIDE, true, false)
        ]
    );
    assert_eq!(t.unread(A), [false, true]);
}

/// The chat may show any channel, wherever this user is, and pages back
/// in it; one with no line held asks for the newest page. A channel that
/// goes takes the choice with it.
#[test]
fn the_chat_shows_and_pages_any_channel_wherever_this_user_is() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 2)]);
    let bob = UserId([2; 32]);
    let view = |t: &mut T, channel| t.act(Action::ViewChat { server: A, channel });
    view(&mut t, Some(SIDE));
    let shown = t.chat(A).unwrap();
    assert_eq!((shown.channel, shown.messages.len()), (SIDE, 0));
    assert_eq!(
        t.act(Action::Older(A)),
        [Out::Send(
            A,
            ClientMsg::Page {
                channel: SIDE,
                before: u64::MAX
            }
        )]
    );
    let page = (1..=3).map(|seq| chat(bob, seq, "side")).collect();
    t.msg(
        A,
        link,
        ServerMsg::Page {
            events: Vec::new(),
            channel: SIDE,
            before: u64::MAX,
            chats: page,
            start: true,
        },
    );
    t.msg(A, link, heard(2, chat(bob, 4, "live")));
    t.msg(A, link, heard(1, chat(bob, 5, "lobby")));
    let shown = t.chat(A).unwrap();
    assert_eq!(shown.messages.len(), 4, "Side's, not the Lobby's");
    assert_eq!(shown.older, Older::Start);
    view(&mut t, None);
    assert_eq!(t.chat(A).unwrap().channel, LOBBY, "this user's own");
    view(&mut t, Some(SIDE));
    let mut gone = two_channels();
    gone.channels.pop();
    t.msg(A, link, ServerMsg::Server(gone));
    assert_eq!(t.chat(A).unwrap().channel, LOBBY);
}

/// A channel opened whose messages the login told of, with none held,
/// asks for its newest page by itself, as no `History` brings it: on its
/// first open, and after a reconnect cut what it held. Once a link, so an
/// empty answer is not asked for again.
#[test]
fn a_channel_opened_with_its_messages_missing_asks_for_its_newest_page() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let bob = UserId([2; 32]);
    let page = |before| ClientMsg::Page {
        channel: SIDE,
        before,
    };
    let asked = |out: &[Out]| (out.iter()).any(|o| *o == Out::Send(A, page(u64::MAX)));
    t.msg(A, link, unread([0, 9], [0, 3], Vec::new()));
    let out = t.act(Action::ViewChat {
        server: A,
        channel: Some(SIDE),
    });
    assert!(asked(&out), "{out:?}");
    assert_eq!(t.chat(A).unwrap().older, Older::Loading);
    let chats: Vec<_> = (7..=9).map(|seq| chat(bob, seq, "side")).collect();
    let answer = |chats| ServerMsg::Page {
        events: Vec::new(),
        channel: SIDE,
        before: u64::MAX,
        chats,
        start: false,
    };
    t.msg(A, link, answer(chats.clone()));
    assert_eq!(t.chat(A).unwrap().messages.len(), 3);

    // The link drops; Side got news meanwhile, so the catch-up cuts it.
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.retry(A), A);
    t.welcome(A, link, &["Lobby", "Side"]);
    t.msg(A, link, ServerMsg::Shares(Vec::new()));
    let out = t.msg(A, link, unread([0, 12], [0, 9], Vec::new()));
    assert!(asked(&out), "{out:?}");
    let out = t.msg(A, link, answer(Vec::new()));
    assert!(!asked(&out), "{out:?}");
    assert!(!asked(&t.act(Action::ViewChat {
        server: A,
        channel: None
    })));
    assert!(!asked(&t.act(Action::ViewChat {
        server: A,
        channel: Some(SIDE)
    })));
}

/// The channel whose chat shows goes: the chat and the send target go
/// back to this user's channel together, and the apps hear of it, so the
/// composer never sends to a channel other than the one shown.
#[test]
fn the_chat_shown_goes_with_its_channel_and_the_send_target_with_it() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.act(Action::ViewChat {
        server: A,
        channel: Some(SIDE),
    });
    t.m.updates();
    let mut gone = two_channels();
    gone.channels.pop();
    t.msg(A, link, ServerMsg::Server(gone));
    let chats: Vec<_> = (t.m.updates().into_iter())
        .filter_map(|u| match u {
            Update::Chat { server: A, chat } => Some(chat.map(|c| c.channel)),
            _ => None,
        })
        .collect();
    assert_eq!(chats.last(), Some(&Some(LOBBY)), "{chats:?}");
    assert_eq!(t.room(A).viewing, None);
}

/// On a device whose clock is slow, this user's message shows after the
/// lines that are here as they send it, and again as they resend it; what
/// comes later goes below it.
#[test]
fn an_own_message_goes_last_on_a_device_with_a_slow_clock() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let ahead = now_ms() + 120_000;
    let bob = |seq, text| howl_proto::Chat {
        at: ahead + seq,
        ..chat(UserId([2; 32]), seq, text)
    };
    let texts = |t: &mut T| {
        t.said(A)
            .into_iter()
            .map(|(text, _)| text)
            .collect::<Vec<_>>()
    };
    t.msg(A, link, heard(1, bob(1, "one")));
    t.say("mine");
    assert_eq!(texts(&mut t), ["one", "mine"]);
    t.msg(A, link, heard(1, bob(2, "two")));
    assert_eq!(texts(&mut t), ["one", "mine", "two"]);

    let id = t.chat(A).unwrap().messages[1].id;
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.retry(A), A);
    t.welcome(A, link, &["Lobby", "Side"]);
    t.msg(A, link, came_at(1, 3, ahead + 3));
    t.resend(id);
    assert_eq!(texts(&mut t), ["one", "two", "mine"]);
    let shown = t.chat(A).unwrap();
    assert!(
        shown.messages[2].at_ms >= shown.events[0].at,
        "and after them"
    );
}

/// Each message has its own `SayId`, and the server's copy names it, so
/// an echo finds its line whatever the order the echoes come in.
#[test]
fn an_own_message_shows_at_once_and_turns_into_the_servers_copy() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let (kept, out) = t.say("one");
    let first = echo(&out, 5);
    let say = ClientMsg::Say {
        channel: Some(LOBBY),
        say_id: ANY,
        text: "one".into(),
        mentions: Vec::new(),
        image: None,
        file: None,
        command: None,
        reply: None,
        sticker: None,
    };
    assert_eq!((kept, masked(out)), (true, vec![Out::Send(A, say)]));
    let second = echo(&t.say("one").1, 6);
    assert_ne!(first.say_id, second.say_id);
    assert_eq!(
        t.said(A),
        [s("one", Delivery::Sending), s("one", Delivery::Sending)]
    );
    let ids: Vec<_> = t.chat(A).unwrap().messages.iter().map(|m| m.id).collect();
    let by_id = |t: &mut T| -> Vec<_> {
        let mut lines: Vec<_> = (t.chat(A).unwrap().messages.iter())
            .map(|m| (m.id, m.at_ms, m.delivery))
            .collect();
        lines.sort_by_key(|l| l.0);
        lines
    };
    t.msg(A, link, heard(1, second));
    let now = by_id(&mut t);
    assert_eq!((now[0].0, now[0].2), (ids[0], Delivery::Sending));
    assert_eq!(now[1], (ids[1], 6, Delivery::Sent));
    t.msg(A, link, heard(1, first));
    assert_eq!(
        by_id(&mut t),
        [(ids[0], 5, Delivery::Sent), (ids[1], 6, Delivery::Sent)]
    );
}

#[test]
fn what_the_server_never_confirmed_fails_and_a_message_it_cannot_take_is_dropped() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    assert_eq!(
        t.say(" "),
        (false, vec![]),
        "a server closes a link for a bad message"
    );
    t.say("in flight");
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(t.say("offline"), (true, vec![]));
    assert_eq!(
        t.said(A),
        [
            s("in flight", Delivery::Failed),
            s("offline", Delivery::Failed)
        ]
    );
}

/// A message may reach the server and its echo not this client: the link
/// drops between them, and the line fails. The history after the next
/// login holds the server's copy, which names the line by its `SayId`:
/// the line shows once, sent. History merges once.
#[test]
fn history_with_a_failed_message_shows_it_once_as_sent() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let mine = echo(&t.say("mine").1, 2);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(t.said(A), [s("mine", Delivery::Failed)]);
    let id = t.chat(A).unwrap().messages[0].id;
    let link = T::dialed(&t.act(Action::NetworkChanged), A);
    let welcome = welcome(vec!["Lobby".into(), "Side".into()], vec![]);
    t.event(A, link, welcome);
    // Another message of this user's with the same text, from another
    // device, is another message.
    let elsewhere = howl_proto::Chat {
        say_id: SayId([9; 6]),
        ..chat(ME, 3, "mine")
    };
    let history = || ServerMsg::History {
        events: Vec::new(),
        channel: ChannelId(1),
        chats: vec![
            chat(UserId([2; 32]), 1, "theirs"),
            mine.clone(),
            elsewhere.clone(),
        ],
    };
    t.msg(A, link, history());
    let merged = [
        s("theirs", Delivery::Sent),
        s("mine", Delivery::Sent),
        s("mine", Delivery::Sent),
    ];
    assert_eq!(t.said(A), merged);
    assert_eq!(t.chat(A).unwrap().messages[1].id, id, "the same line");
    t.msg(A, link, history());
    assert_eq!(t.said(A), merged);
    assert_eq!(t.kept(A), merged, "on disk too");
}

/// Two messages are in flight and the link drops after the first one's
/// echo. The server did not take the second: it stays failed through the
/// next history, and a resend sends it with its own `SayId` again, so a
/// server that took it after all answers with its copy.
#[test]
fn a_message_lost_between_two_echoes_fails_alone_and_goes_again_as_itself() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let one = echo(&t.say("one").1, 1);
    let two = echo(&t.say("two").1, 2);
    t.msg(A, link, heard(1, one.clone()));
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(
        t.said(A),
        [s("one", Delivery::Sent), s("two", Delivery::Failed)]
    );
    let link = T::dialed(&t.act(Action::NetworkChanged), A);
    t.welcome(A, link, &["Lobby"]);
    let history = ServerMsg::History {
        events: Vec::new(),
        channel: LOBBY,
        chats: vec![one],
    };
    t.msg(A, link, history);
    assert_eq!(
        t.said(A),
        [s("one", Delivery::Sent), s("two", Delivery::Failed)]
    );
    let id = t.chat(A).unwrap().messages[1].id;
    let out = t.resend(id);
    assert_eq!(
        echoes(&out, 2),
        std::slice::from_ref(&two),
        "the same SayId"
    );
    t.msg(A, link, heard(1, two));
    assert_eq!(
        t.said(A),
        [s("one", Delivery::Sent), s("two", Delivery::Sent)]
    );
}

/// More than a `History` of messages came after one whose echo was lost:
/// the server's copy comes back only in a page, which finds the failed
/// line by its `SayId`.
#[test]
fn a_page_with_a_failed_message_shows_it_once_as_sent() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let top = 2_000;
    let mine = echo(&t.say("mine").1, top - H - 1);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.act(Action::NetworkChanged), A);
    t.welcome(A, link, &["Lobby"]);
    t.msg(A, link, history(1, top - H..top));
    let failed = |t: &mut T| {
        let said = t.said(A);
        said.iter().filter(|l| l.1 == Delivery::Failed).count()
    };
    assert_eq!(failed(&mut t), 1);
    t.act(Action::Older(A));
    let page = ServerMsg::Page {
        events: Vec::new(),
        channel: LOBBY,
        before: top - H,
        chats: vec![mine],
        start: true,
    };
    t.msg(A, link, page);
    let said = t.said(A);
    assert_eq!(failed(&mut t), 0);
    assert_eq!(
        (said.len(), &said[0]),
        (H as usize + 1, &s("mine", Delivery::Sent))
    );
}

/// A failed line that a page past the window the store keeps finds sent
/// leaves the store with the window: after a restart no failed copy
/// shows, so no resend repeats it.
#[test]
fn a_failed_line_a_page_finds_past_the_window_leaves_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![]);
    let (top, at) = (2_000, 1_000);
    let mine = echo(&t.say("mine").1, at);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.act(Action::NetworkChanged), A);
    t.welcome(A, link, &["Lobby"]);
    t.msg(A, link, history(1, top - H..top));
    let mut before = top - H;
    while before > at + 1 {
        t.act(Action::Older(A));
        let from = (before - H).max(at + 1);
        t.msg(A, link, page(before, from..before, false));
        before = from;
    }
    t.act(Action::Older(A));
    let page = ServerMsg::Page {
        events: Vec::new(),
        channel: LOBBY,
        before,
        chats: vec![mine],
        start: false,
    };
    t.msg(A, link, page);
    let mine = |lines: Vec<(String, Delivery)>| -> Vec<Delivery> {
        (lines.into_iter())
            .filter(|(text, _)| text == "mine")
            .map(|(_, d)| d)
            .collect()
    };
    assert_eq!(mine(t.said(A)), [Delivery::Sent]);
    assert_eq!(mine(t.kept(A)), [], "past the window");
    drop(t);
    let mut t = T::with(Store::open(&path, ME).unwrap());
    t.online(A, vec![]);
    assert_eq!(mine(t.said(A)), []);
}

/// The app stops while a message is sending: the next start shows it
/// failed, and the history of the next login finds it by the `SayId`
/// the store kept.
#[test]
fn a_message_sending_as_the_app_stops_shows_once_as_sent_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    t.online(A, vec![]);
    let mine = echo(&t.say("mine").1, 1);
    drop(t);
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![]);
    assert_eq!(t.said(A), [s("mine", Delivery::Failed)]);
    let history = ServerMsg::History {
        events: Vec::new(),
        channel: LOBBY,
        chats: vec![mine],
    };
    t.msg(A, link, history);
    assert_eq!(t.said(A), [s("mine", Delivery::Sent)]);
}

/// A cache from before server colors holds a stand-in color; the
/// server's history replays the author's real one over it, for good.
#[test]
fn replayed_history_repaints_a_kept_message_in_the_servers_color() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let bob = UserId([2; 32]);
    let history = |color| ServerMsg::History {
        events: Vec::new(),
        channel: ChannelId(1),
        chats: vec![howl_proto::Chat {
            color,
            ..chat(bob, 1, "theirs")
        }],
    };
    let colors = |t: &mut T| -> Vec<_> {
        let messages = &t.chat(A).unwrap().messages;
        messages.iter().map(|m| m.color).collect()
    };
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![]);
    t.msg(A, link, history(Color::default()));
    drop(t);
    let assigned = Color::new(2).unwrap();
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![]);
    t.msg(A, link, history(assigned));
    assert_eq!(colors(&mut t), [assigned]);
    drop(t);
    let mut t = T::with(Store::open(&path, ME).unwrap());
    t.online(A, vec![]);
    assert_eq!(colors(&mut t), [assigned], "kept on disk");
}

#[test]
fn history_messages_are_not_live_and_chat_messages_are() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.msg(
        A,
        link,
        ServerMsg::History {
            events: Vec::new(),
            channel: ChannelId(1),
            chats: vec![chat(UserId([2; 32]), 1, "old")],
        },
    );
    t.msg(A, link, heard(1, chat(UserId([2; 32]), 2, "now")));
    let lines = t.chat(A).unwrap();
    let flags: Vec<_> = lines
        .messages
        .iter()
        .map(|m| (m.text.as_str(), m.live))
        .collect();
    assert_eq!(flags, [("old", false), ("now", true)]);
}

/// What came to a channel while its chat did not show is no news once
/// this user goes there, by their own move, an admin's or a look back at
/// their own channel, also when it came as the link was down. A mention
/// is news as it comes, in any channel.
#[test]
fn what_came_to_a_channel_not_viewed_is_no_news_there() {
    let bob = UserId([2; 32]);
    let moved = |channel, by| ServerMsg::Moved {
        id: ME,
        channel,
        by,
    };
    let news = |t: &mut T, channel| -> Vec<_> {
        let shown = t.chat(A).unwrap();
        assert_eq!(shown.channel, channel);
        (shown.messages.into_iter())
            .map(|m| (m.text, m.live))
            .collect()
    };
    for by in [None, Some(bob)] {
        let mut t = T::new();
        let link = t.online(A, vec![user(2, 2)]);
        let to_me = howl_proto::Chat {
            mentions: vec![Mention {
                user: ME,
                start: 0,
                end: 3,
            }],
            ..chat(bob, 5, "@me hi")
        };
        t.msg(A, link, heard(2, chat(bob, 4, "before")));
        t.msg(A, link, heard(2, to_me.clone()));
        assert!(t.room(A).mentions[0].live);
        if by.is_none() {
            t.act(Action::Join {
                server: A,
                channel: SIDE,
            });
            // On its way: the chat shows Side already.
            t.msg(A, link, heard(2, chat(bob, 6, "on the way")));
        }
        t.msg(A, link, moved(SIDE, by));
        let held = vec![chat(bob, 4, "before"), to_me];
        t.msg(
            A,
            link,
            ServerMsg::History {
                events: Vec::new(),
                channel: SIDE,
                chats: held,
            },
        );
        t.msg(A, link, heard(2, chat(bob, 7, "there")));
        let mut lines = vec![("before".into(), false), ("@me hi".into(), false)];
        lines.extend(by.is_none().then(|| ("on the way".into(), true)));
        lines.push(("there".into(), true));
        assert_eq!(news(&mut t, SIDE), lines, "moved by {by:?}");
    }

    let mut t = T::new();
    let link = t.online(A, vec![user(2, 2)]);
    let lobby = |chats| ServerMsg::History {
        events: Vec::new(),
        channel: LOBBY,
        chats,
    };
    let view = |t: &mut T, channel| t.act(Action::ViewChat { server: A, channel });
    t.msg(A, link, lobby(vec![chat(bob, 1, "first")]));
    view(&mut t, Some(SIDE));
    t.msg(A, link, heard(1, chat(bob, 2, "live")));
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.act(Action::NetworkChanged), A);
    t.welcome(A, link, &["Lobby", "Side"]);
    let all = [(1, "first"), (2, "live"), (3, "missed")];
    let all = all.map(|(seq, text)| chat(bob, seq, text));
    t.msg(A, link, lobby(all.to_vec()));
    view(&mut t, None);
    assert_eq!(
        news(&mut t, LOBBY),
        ["first", "live", "missed"].map(|text| (text.into(), false))
    );
}

/// A link that drops again before the `History` of the channel this
/// user goes back to keeps what this device had held there: the messages
/// it had are no news, though the `Unread` between dropped them.
#[test]
fn a_second_drop_before_the_history_keeps_old_messages_old() {
    let mut t = T::new();
    let mut link = t.online(A, vec![user(2, 2)]);
    let bob = UserId([2; 32]);
    let history = |channel, chats| ServerMsg::History {
        events: Vec::new(),
        channel,
        chats,
    };
    let moved = ServerMsg::Moved {
        id: ME,
        channel: SIDE,
        by: None,
    };
    t.act(Action::Join {
        server: A,
        channel: SIDE,
    });
    t.msg(A, link, moved.clone());
    t.msg(A, link, history(SIDE, vec![chat(bob, 3, "seen")]));
    for _ in 0..2 {
        t.event(A, link, LinkEvent::Lost(Failure::Dropped));
        link = T::dialed(&t.act(Action::Connect(A)), A);
        t.welcome(A, link, &["Lobby", "Side"]);
        t.msg(A, link, history(LOBBY, Vec::new()));
        t.msg(A, link, unread([0, 9], [0, 0], Vec::new()));
    }
    t.msg(A, link, moved);
    let side = vec![chat(bob, 3, "seen"), chat(bob, 9, "meanwhile")];
    t.msg(A, link, history(SIDE, side));
    let lines: Vec<_> = (t.chat(A).unwrap().messages.into_iter())
        .map(|m| (m.text, m.live))
        .collect();
    assert_eq!(lines, [("seen".into(), false), ("meanwhile".into(), true)]);
}

/// What came while the link was down is news once a login brings it: the
/// messages of the channel this user goes back to, and the mentions. What
/// the first login brings, the history of a channel this user enters, and
/// what a login after a disconnect brings are not.
#[test]
fn what_came_while_the_link_was_down_is_news() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 2)]);
    let bob = UserId([2; 32]);
    let posted = |seq| Posted {
        channel: LOBBY,
        chat: howl_proto::Chat {
            mentions: vec![Mention {
                user: ME,
                start: 0,
                end: 3,
            }],
            ..chat(bob, seq, "@me hi")
        },
    };
    let history = |channel, chats| ServerMsg::History {
        events: Vec::new(),
        channel,
        chats,
    };
    let moved = ServerMsg::Moved {
        id: ME,
        channel: SIDE,
        by: None,
    };
    t.msg(A, link, history(LOBBY, vec![chat(bob, 1, "lobby")]));
    t.msg(A, link, unread([2, 3], [0, 0], vec![posted(2)]));
    t.act(Action::Join {
        server: A,
        channel: SIDE,
    });
    t.msg(A, link, moved.clone());
    t.msg(A, link, history(SIDE, vec![chat(bob, 3, "before")]));
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.act(Action::NetworkChanged), A);
    t.welcome(A, link, &["Lobby", "Side"]);
    t.msg(A, link, history(LOBBY, vec![chat(bob, 1, "lobby")]));
    t.msg(A, link, unread([6, 5], [0, 0], vec![posted(6), posted(2)]));
    t.msg(A, link, moved);
    let side = vec![chat(bob, 3, "before"), chat(bob, 5, "meanwhile")];
    t.msg(A, link, history(SIDE, side));
    let lines = |t: &mut T| -> Vec<_> {
        (t.chat(A).unwrap().messages.into_iter())
            .map(|m| (m.text, m.live))
            .collect()
    };
    let mentions = |t: &mut T| -> Vec<_> {
        (t.room(A).mentions.iter())
            .map(|m| (m.seq, m.live))
            .collect()
    };
    assert_eq!(
        lines(&mut t),
        [("before".into(), false), ("meanwhile".into(), true)]
    );
    assert_eq!(mentions(&mut t), [(6, true), (2, false)]);
    t.act(Action::Join {
        server: A,
        channel: LOBBY,
    });
    let back = ServerMsg::Moved {
        id: ME,
        channel: LOBBY,
        by: None,
    };
    t.msg(A, link, back);
    let lobby = vec![chat(bob, 1, "lobby"), chat(bob, 7, "since")];
    t.msg(A, link, history(LOBBY, lobby));
    assert_eq!(
        lines(&mut t),
        [("lobby".into(), false), ("since".into(), false)],
        "entered, not caught up"
    );
    t.act(Action::Disconnect(A));
    let link = T::dialed(&t.act(Action::Connect(A)), A);
    t.welcome(A, link, &["Lobby", "Side"]);
    t.msg(A, link, unread([8, 5], [0, 0], vec![posted(8)]));
    assert_eq!(mentions(&mut t)[0], (8, false), "after a disconnect");
}

/// A failed message goes again in its channel and takes the server's copy.
/// A server before wire revision 3 puts it where it holds the user, so
/// there it goes only while the user is in its channel.
#[test]
fn a_failed_message_is_resent_in_its_channel_only() {
    let mut t = T::new();
    let link = t.online_at(A, vec![], 2);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    t.say("again");
    let id = t.chat(A).unwrap().messages[0].id;
    assert_eq!(t.resend(id), [], "offline");
    let link = T::dialed(&t.act(Action::NetworkChanged), A);
    t.welcome_at(A, link, &["Lobby", "Side"], 2);
    t.act(Action::Join {
        server: A,
        channel: ChannelId(2),
    });
    let out = t.resend(id);
    assert!(
        !out.iter()
            .any(|o| matches!(o, Out::Send(_, ClientMsg::Say { .. }))),
        "{out:?}"
    );
    t.act(Action::Join {
        server: A,
        channel: ChannelId(1),
    });
    let out = t.resend(id);
    let again = echo(&out, 9);
    assert!(masked(out).contains(&Out::Send(
        A,
        ClientMsg::Say {
            channel: Some(LOBBY),
            say_id: ANY,
            text: "again".into(),
            mentions: Vec::new(),
            image: None,
            file: None,
            command: None,
            reply: None,
            sticker: None,
        }
    )),);
    assert_eq!(t.said(A), [s("again", Delivery::Sending)]);
    t.msg(A, link, heard(1, again));
    let m = &t.chat(A).unwrap().messages[0];
    assert_eq!((m.id, m.delivery), (id, Delivery::Sent));
}

#[test]
fn the_chat_is_the_channel_this_user_is_in() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.msg(A, link, heard(1, chat(UserId([2; 32]), 1, "in Lobby")));
    t.msg(
        A,
        link,
        ServerMsg::Moved {
            id: ME,
            channel: ChannelId(2),
            by: None,
        },
    );
    assert_eq!(t.chat(A).unwrap().channel, ChannelId(2));
    assert_eq!(t.said(A), []);
    t.msg(
        A,
        link,
        ServerMsg::History {
            events: Vec::new(),
            channel: ChannelId(2),
            chats: vec![chat(UserId([2; 32]), 2, "in Side")],
        },
    );
    assert_eq!(t.said(A), [s("in Side", Delivery::Sent)]);
    t.act(Action::Disconnect(A));
    assert_eq!(t.chat(A), None);
}

#[test]
fn a_channel_keeps_its_last_500_messages() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    for at in 0..501 {
        t.msg(
            A,
            link,
            heard(1, chat(UserId([2; 32]), at, &at.to_string())),
        );
    }
    let said = t.said(A);
    assert_eq!(said.len(), 500);
    assert_eq!(said[0].0, "1");
}

#[test]
fn a_message_still_sending_when_the_client_stopped_shows_as_failed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    t.online(A, vec![]);
    t.say("late");
    assert_eq!(t.said(A), [s("late", Delivery::Sending)]);
    drop(t);
    let mut t = T::with(Store::open(&path, ME).unwrap());
    t.online(A, vec![]);
    assert_eq!(t.said(A), [s("late", Delivery::Failed)]);
}

/// A message still sending stays beside the 500 that came since, so its
/// echo finds it.
#[test]
fn trimming_keeps_a_message_still_sending() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let ahead = now_ms() + 3_600_000;
    let mine = echo(&t.say("mine").1, ahead + 500);
    for n in 0..500 {
        t.msg(
            A,
            link,
            heard(1, chat(UserId([2; 32]), ahead + n, "theirs")),
        );
    }
    let said = t.said(A);
    assert_eq!((said.len(), &said[0]), (501, &s("mine", Delivery::Sending)));
    t.msg(A, link, heard(1, mine));
    let said = t.said(A);
    assert_eq!((said.len(), &said[499]), (500, &s("mine", Delivery::Sent)));
}

/// On a server before wire revision 3, a message goes only to the channel
/// it names, and only once the server has the user there: while a move is
/// on its way, the server would put it in the channel the user is leaving
/// or the one not yet entered.
#[test]
fn a_message_said_while_a_move_is_on_its_way_is_refused() {
    let mut t = T::new();
    let link = t.online_at(A, vec![], 2);
    t.act(Action::Join {
        server: A,
        channel: ChannelId(2),
    });
    assert_eq!(t.say("hi"), (false, vec![]), "leaving Lobby");
    assert_eq!(
        t.m.say(A, SIDE, "hi", None, None),
        Err(NotSent::NotHere),
        "not yet in Side"
    );
    assert_eq!(t.said(A), []);
    t.msg(
        A,
        link,
        ServerMsg::Moved {
            id: ME,
            channel: ChannelId(2),
            by: None,
        },
    );
    assert_eq!(t.m.say(A, SIDE, "hi", None, None), Ok(()));
    assert_eq!(t.said(A), [s("hi", Delivery::Sending)]);
    assert_eq!(
        t.m.say(B, LOBBY, "hi", None, None),
        Err(NotSent::NotHere),
        "no room"
    );
}

/// An id is never given twice, even after the newest message went, so a
/// front end never mistakes one message for another.
#[test]
fn a_message_id_is_never_used_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    t.online(A, vec![]);
    t.act(Action::Disconnect(A));
    t.online(A, vec![]);
    let link = t.link(A);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    t.say("first");
    let first = t.chat(A).unwrap().messages[0].id;
    t.act(Action::Discard(first));
    drop(t);
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    t.say("second");
    assert!(t.chat(A).unwrap().messages[0].id > first);
}

/// Equal messages in one millisecond are still two messages: the seq,
/// not the text, names each, for this user's own and for others'.
#[test]
fn equal_messages_in_one_millisecond_stay_two() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let at = |chat| howl_proto::Chat { at: 1000, ..chat };
    let mut out = Vec::new();
    for _ in 0..2 {
        out.extend(t.say("same").1);
    }
    let mine = echoes(&out, 1).into_iter().map(at);
    let theirs = (3..=4).map(|seq| at(chat(UserId([2; 32]), seq, "same")));
    let all: Vec<_> = mine.chain(theirs).collect();
    for chat in &all {
        t.msg(A, link, heard(1, chat.clone()));
    }
    let four = vec![s("same", Delivery::Sent); 4];
    assert_eq!(t.said(A), four);
    let history = ServerMsg::History {
        events: Vec::new(),
        channel: ChannelId(1),
        chats: all,
    };
    t.msg(A, link, history);
    assert_eq!(t.said(A), four);
}

/// A failed message stays, however many newer ones come, until the user
/// resends or discards it.
#[test]
fn a_failed_message_stays_until_the_user_resends_or_discards_it() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.say("keep");
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.act(Action::NetworkChanged), A);
    t.welcome(A, link, &["Lobby"]);
    let ahead = now_ms() + 3_600_000;
    for n in 0..500 {
        t.msg(
            A,
            link,
            heard(1, chat(UserId([2; 32]), ahead + n, "theirs")),
        );
    }
    let said = t.said(A);
    assert_eq!((said.len(), &said[0]), (501, &s("keep", Delivery::Failed)));
    assert_eq!(t.kept(A).len(), 501);
    let id = t.chat(A).unwrap().messages[0].id;
    let out = t.resend(id);
    assert!(masked(out).contains(&Out::Send(
        A,
        ClientMsg::Say {
            channel: Some(LOBBY),
            say_id: ANY,
            text: "keep".into(),
            mentions: Vec::new(),
            image: None,
            file: None,
            command: None,
            reply: None,
            sticker: None,
        }
    )));
}

/// Messages still sending when the link goes all fail, and the next start
/// finds each; a message from someone else still finds room beside them.
#[test]
fn every_message_not_yet_sent_is_kept() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    for n in 0..505 {
        t.say(&n.to_string());
    }
    t.msg(
        A,
        link,
        heard(1, chat(UserId([2; 32]), now_ms() + 1, "theirs")),
    );
    assert!(t.said(A).contains(&s("theirs", Delivery::Sent)));
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let failed =
        |said: &[(String, Delivery)]| said.iter().filter(|l| l.1 == Delivery::Failed).count();
    assert_eq!(failed(&t.said(A)), 505);
    assert_eq!(failed(&t.kept(A)), 505);
}

/// The server numbers its messages in order, though its clock may step
/// back: the newest by number stay.
#[test]
fn the_newest_messages_stay_when_the_servers_clock_steps_back() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let bob = UserId([2; 32]);
    for seq in 1..=500 {
        let at = 10_000 + seq;
        t.msg(
            A,
            link,
            heard(
                1,
                howl_proto::Chat {
                    seq,
                    ..chat(bob, at, "old")
                },
            ),
        );
    }
    let back = howl_proto::Chat {
        seq: 501,
        ..chat(bob, 5, "new")
    };
    t.msg(A, link, heard(1, back));
    let said = t.said(A);
    assert_eq!((said.len(), &said[0]), (500, &s("new", Delivery::Sent)));
}

/// An echo confirms the message of its `SayId` even when its seq is one
/// this chat already holds, as a server whose clock stepped back gives.
#[test]
fn an_echo_confirms_its_message_whatever_its_seq() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.msg(A, link, heard(1, chat(UserId([2; 32]), 100, "theirs")));
    let first = echo(&t.say("first").1, 100);
    let second = echo(&t.say("second").1, 101);
    t.msg(A, link, heard(1, first));
    t.msg(A, link, heard(1, second));
    let said = t.said(A);
    assert!(said.iter().all(|l| l.1 == Delivery::Sent), "{said:?}");
}

/// Only a failed message may be resent or discarded: one sending waits
/// for its echo and one sent is the server's.
#[test]
fn only_a_failed_message_is_resent_or_discarded() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let first = echo(&t.say("sending").1, 1);
    t.say("sent");
    t.msg(A, link, heard(1, first));
    let ids: Vec<_> = t.chat(A).unwrap().messages.iter().map(|m| m.id).collect();
    for id in ids {
        assert_eq!(t.resend(id), []);
        t.act(Action::Discard(id));
    }
    assert_eq!(
        t.said(A),
        [s("sending", Delivery::Sent), s("sent", Delivery::Sending)]
    );
}

/// Only the server's copy of a message confirms it: history may hold an
/// older one with the same text.
#[test]
fn history_confirms_no_other_message_waiting() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.say("hi");
    let history = ServerMsg::History {
        events: Vec::new(),
        channel: ChannelId(1),
        chats: vec![chat(ME, 1, "hi")],
    };
    t.msg(A, link, history);
    assert_eq!(
        t.said(A),
        [s("hi", Delivery::Sent), s("hi", Delivery::Sending)]
    );
}

/// The suffix in the chat follows who is present: a newcomer or a rename
/// may make a name shared. Names that differ in width are not shared.
#[test]
fn the_chat_shows_a_suffix_once_a_join_or_rename_shares_a_name() {
    let mut t = T::new();
    let bob = User {
        name: "Bob".into(),
        ..user(2, 1)
    };
    let link = t.online(A, vec![bob]);
    t.msg(
        A,
        link,
        heard(
            1,
            howl_proto::Chat {
                name: "Bob".into(),
                ..chat(UserId([2; 32]), 1, "hi")
            },
        ),
    );
    t.m.updates();
    let chat_suffix = |t: &mut T| {
        (t.m.updates().into_iter()).find_map(|u| match u {
            Update::Chat { chat: Some(c), .. } => Some(c.messages[0].suffix.clone()),
            _ => None,
        })
    };
    let wide = User {
        name: "\u{ff22}ob".into(),
        ..user(3, 1)
    };
    t.msg(A, link, ServerMsg::Joined(wide));
    assert_eq!(t.chat(A).unwrap().messages[0].suffix, None, "width");
    t.m.updates();
    t.msg(
        A,
        link,
        ServerMsg::Renamed {
            id: UserId([3; 32]),
            name: "Bob".into(),
        },
    );
    assert_eq!(chat_suffix(&mut t), Some(Some("#0202".into())));
    t.msg(A, link, ServerMsg::Left(UserId([3; 32])));
    t.m.updates();
    t.msg(
        A,
        link,
        ServerMsg::Joined(User {
            name: "Bob".into(),
            ..user(4, 1)
        }),
    );
    assert_eq!(chat_suffix(&mut t), Some(Some("#0202".into())));
}

/// The server may let a blob go between its upload and a message that
/// names it: it says `NotSaid`, and the message goes up again, once.
#[test]
fn a_message_the_server_lost_a_blob_of_goes_again_once() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let p = picture(1);
    t.show(p);
    t.show(p);
    t.blob(A, link, BlobEvent::Stored(p.full));
    let out = t.blob(A, link, BlobEvent::Stored(p.thumb));
    let [first, second] = echoes(&out, 5).try_into().unwrap();
    // The server answers by `SayId`, the second message first.
    let out = t.msg(A, link, ServerMsg::NotSaid(second.say_id));
    assert_eq!(out, [Out::Put(A, p.full), Out::Put(A, p.thumb)]);
    t.msg(A, link, heard(1, first));
    let (sent, sending) = (Delivery::Sent, Delivery::Sending);
    assert_eq!(t.said(A), [s("", sent), s("", sending)]);
    t.blob(A, link, BlobEvent::Stored(p.full));
    let again = t.blob(A, link, BlobEvent::Stored(p.thumb));
    assert_eq!(
        echoes(&again, 6),
        std::slice::from_ref(&second),
        "the same message"
    );
    t.msg(A, link, ServerMsg::NotSaid(second.say_id));
    assert_eq!(t.said(A), [s("", sent), s("", Delivery::Failed)]);
    assert!(masked(t.say("still online").1).contains(&Out::Send(
        A,
        ClientMsg::Say {
            channel: Some(LOBBY),
            say_id: ANY,
            text: "still online".into(),
            mentions: Vec::new(),
            image: None,
            file: None,
            command: None,
            reply: None,
            sticker: None,
        }
    )));
}

/// A `NotSaid` or `SayBusy` that finds its line failed, as the link
/// dropped, sends nothing: the line shows failed until the user resends it.
#[test]
fn a_refusal_of_a_failed_line_sends_nothing() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let said = echo(&t.say("mine").1, 5);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.act(Action::NetworkChanged), A);
    t.welcome(A, link, &["Lobby"]);
    for refusal in [
        ServerMsg::NotSaid(said.say_id),
        ServerMsg::SayBusy(said.say_id),
    ] {
        let out = t.msg(A, link, refusal);
        assert!(!out.iter().any(|o| matches!(o, Out::Send(..))), "{out:?}");
        assert_eq!(t.said(A), [s("mine", Delivery::Failed)]);
    }
}

/// When the server refuses a chat under write backpressure (`SayBusy`),
/// its already-uploaded attachment is not re-uploaded on retry.
#[test]
fn a_say_busy_message_retries_without_reuploading_blobs() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let p = picture(1);
    t.show(p);
    t.blob(A, link, BlobEvent::Stored(p.full));
    let out = t.blob(A, link, BlobEvent::Stored(p.thumb));
    let picture = echo(&out, 5);
    let words = echo(&t.say("words").1, 6);

    let retry = t.msg(A, link, ServerMsg::SayBusy(picture.say_id));
    assert_eq!(
        echoes(&retry, 5),
        std::slice::from_ref(&picture),
        "the picture alone"
    );
    assert!(
        !retry.iter().any(|o| matches!(o, Out::Put(..))),
        "SayBusy must not re-upload blobs: {retry:?}"
    );
    let sending = Delivery::Sending;
    assert_eq!(t.said(A), [s("", sending), s("words", sending)]);

    t.msg(A, link, ServerMsg::SayBusy(picture.say_id));
    t.msg(A, link, heard(1, words));
    assert_eq!(
        t.said(A),
        [s("words", Delivery::Sent), s("", Delivery::Failed)]
    );
}

/// A channel the server deleted goes with its lines, from memory and from
/// the store.
#[test]
fn the_chat_of_a_deleted_channel_goes() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let bob = UserId([2; 32]);
    t.msg(A, link, heard(1, chat(bob, 1, "lobby")));
    t.join(link, 2);
    t.msg(A, link, heard(2, chat(bob, 2, "side")));
    assert_eq!(t.kept(A).len(), 2);
    t.msg(A, link, moved_by(LOBBY, Some(ADMIN)));
    let lobby_only = ServerInfo {
        channels: vec![ChannelInfo::new(LOBBY, "Lobby")],
        ..ServerInfo::default()
    };
    t.msg(A, link, ServerMsg::Server(lobby_only));
    assert_eq!(t.kept(A), [s("lobby", Delivery::Sent)]);
    assert_eq!(t.said(A), [s("lobby", Delivery::Sent)]);
}

/// The user pages back from the oldest message shown, one page at a time,
/// to the channel's first; the pages beyond the window the store keeps
/// stay in memory while the user stays in the channel.
#[test]
fn older_pages_reach_the_first_message_and_only_the_window_is_kept() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let top = 2_000;
    t.msg(A, link, history(1, top - H..top));
    assert_eq!(older(&mut t), Older::More);
    let out = t.act(Action::Older(A));
    let asked = Out::Send(
        A,
        ClientMsg::Page {
            channel: LOBBY,
            before: top - H,
        },
    );
    assert!(out.contains(&asked), "{out:?}");
    assert_eq!(older(&mut t), Older::Loading);
    let again = t.act(Action::Older(A));
    assert!(
        !again
            .iter()
            .any(|o| matches!(o, Out::Send(_, ClientMsg::Page { .. })))
    );

    // Pages fill the window the store keeps, then memory alone.
    let mut before = top - H;
    while before > 1_000 {
        t.msg(A, link, page(before, before - H..before, false));
        assert_eq!(older(&mut t), Older::More);
        before -= H;
        let out = t.act(Action::Older(A));
        assert!(out.contains(&Out::Send(
            A,
            ClientMsg::Page {
                channel: LOBBY,
                before
            }
        )));
    }
    t.msg(A, link, page(before, 990..before, true));
    assert_eq!(older(&mut t), Older::Start);
    assert!(!(t.act(Action::Older(A)).iter()).any(|o| matches!(o, Out::Send(..))));
    let said = t.said(A);
    assert_eq!((said.len(), said[0].0.as_str()), (1_010, "990"));
    let kept = t.kept(A);
    assert_eq!((kept.len(), kept[0].0.as_str()), (500, "1500"));

    // Leaving drops the pages beyond the window.
    t.join(link, 2);
    t.msg(A, link, history(2, 0..0));
    t.join(link, 1);
    t.msg(A, link, history(1, top - H..top));
    let said = t.said(A);
    assert_eq!((said.len(), said[0].0.as_str()), (500, "1500"));
    assert_eq!(older(&mut t), Older::More);
}

/// A page that comes after the user left its channel adds nothing: its
/// lines would leave a full window at once, and the channel does not reach
/// its first message. Back there, the user pages on.
#[test]
fn a_page_for_a_channel_the_user_left_is_dropped() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let top = 2_000;
    t.msg(A, link, history(1, top - H..top));
    let mut before = top - H;
    while before > top - 500 {
        t.act(Action::Older(A));
        t.msg(A, link, page(before, before - H..before, false));
        before -= H;
    }
    assert_eq!(t.kept(A).len(), 500, "the window is full");
    t.act(Action::Older(A));
    t.join(link, 2);
    t.msg(A, link, history(2, 0..0));
    t.msg(A, link, page(before, before - 10..before, true));
    t.join(link, 1);
    t.msg(A, link, history(1, top - H..top));
    assert_eq!(older(&mut t), Older::More);
    let out = t.act(Action::Older(A));
    let asked = ClientMsg::Page {
        channel: LOBBY,
        before: top - 500,
    };
    assert!(
        out.contains(&Out::Send(A, asked)),
        "the window's oldest: {out:?}"
    );
}

/// An empty history is the whole channel. A short one may be cut to fit
/// one message, so older messages may come in pages. One that holds no
/// message held may follow a gap, so the older lines go.
#[test]
fn a_history_shows_the_start_or_cuts_what_may_not_adjoin_it() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.msg(A, link, history(1, 0..0));
    t.msg(A, link, heard(1, chat(UserId([2; 32]), 5, "first")));
    assert_eq!(older(&mut t), Older::Start);

    t.msg(A, link, history(1, 10..13));
    assert_eq!(older(&mut t), Older::More);
    assert_eq!(t.said(A).len(), 3);

    t.msg(A, link, history(1, 100..100 + H));
    let said = t.said(A);
    assert_eq!((said.len(), said[0].0.as_str()), (HISTORY, "100"));
    assert_eq!(t.kept(A).len(), HISTORY);
    assert_eq!(older(&mut t), Older::More);

    // One that overlaps keeps them.
    t.msg(A, link, history(1, 110..135));
    assert_eq!(t.said(A).len(), 35);
}

/// A page that no longer adjoins the oldest message held, or that answers
/// no request, adds nothing; the user may ask again.
#[test]
fn a_page_that_does_not_adjoin_is_dropped() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.msg(A, link, history(1, 100..100 + H));
    t.msg(A, link, page(100, 75..100, false));
    assert_eq!(t.said(A).len(), HISTORY, "no page was asked for");
    t.act(Action::Older(A));
    t.msg(A, link, history(1, 200..200 + H));
    assert_eq!(older(&mut t), Older::Loading);
    t.msg(A, link, page(100, 75..100, false));
    assert_eq!(t.said(A).len(), HISTORY);
    assert_eq!(older(&mut t), Older::More);
    let out = t.act(Action::Older(A));
    assert!(out.contains(&Out::Send(
        A,
        ClientMsg::Page {
            channel: LOBBY,
            before: 200
        }
    )));
}

/// A picture on an older page is fetched as any other the chat shows; one
/// the server evicted shows as gone.
#[test]
fn a_picture_on_an_older_page_the_server_evicted_shows_as_gone() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.msg(A, link, history(1, 100..100 + H));
    t.act(Action::Older(A));
    let old = howl_proto::Chat {
        image: Some(picture(1)),
        ..chat(UserId([2; 32]), 99, "")
    };
    let answer = ServerMsg::Page {
        events: Vec::new(),
        channel: LOBBY,
        before: 100,
        chats: vec![old],
        start: true,
    };
    let out = t.msg(A, link, answer);
    assert!(
        out.contains(&get(picture(1).thumb, Purpose::Thumb)),
        "{out:?}"
    );
    t.blob(A, link, BlobEvent::Missing(picture(1).thumb));
    assert_eq!(t.image(A, 0).thumb.state, ImgState::Gone);
}

/// Read marks and mentions are the identity's that made them. Another
/// identity starts with none and takes the server's: the old one's
/// newer mark never goes as its own, and the old one's mentions go.
#[test]
fn another_identity_takes_the_servers_reads_and_mentions_not_the_old_ones() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let to_me = howl_proto::Chat {
        mentions: vec![Mention {
            user: ME,
            start: 0,
            end: 3,
        }],
        ..chat(UserId([2; 32]), 100, "@me hi")
    };
    t.msg(A, link, unread([99, 0], [99, 0], vec![]));
    t.msg(A, link, heard(1, to_me));
    t.act(Action::Read {
        server: A,
        channel: LOBBY,
        seq: 100,
    });
    assert_eq!(t.pass(Duration::ZERO), [read(A, LOBBY, 100)]);
    assert_eq!(t.room(A).mentions.len(), 1);

    let link = t.become_other(A);
    t.msg(A, link, unread([100, 0], [20, 0], vec![]));
    assert_eq!(t.pass(READ_GAP), [], "the old identity's 100");
    assert_eq!(t.unread(A), [true, false], "OTHER read up to 20");
    assert_eq!(t.room(A).mentions, [], "the old identity's mention");
}

/// The store keeps each mark under the identity that made it, so a start
/// after an import neither shows nor sends the old identity's.
#[test]
fn a_start_after_an_import_never_sends_the_old_identitys_reads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![]);
    t.msg(A, link, unread([100, 0], [100, 0], vec![]));
    drop(t);
    let mut t = T::with_me(Store::open(&path, OTHER).unwrap(), OTHER);
    t.act(Action::Connect(A));
    let link = t.link(A);
    t.event(A, link, welcome_of(OTHER));
    t.msg(A, link, unread([100, 0], [20, 0], vec![]));
    assert_eq!(t.unread(A), [true, false], "OTHER read up to 20");
    assert_eq!(t.pass(READ_GAP), [], "the old identity's 100");
}

/// A failed message goes again only as its author: another identity
/// cannot send it, and it stays for the user to discard.
#[test]
fn a_failed_message_of_the_old_identity_never_goes_as_the_new_one() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    t.say("as ME");
    let id = t.chat(A).unwrap().messages[0].id;
    t.become_other(A);
    let out = t.resend(id);
    assert!(
        !out.iter()
            .any(|o| matches!(o, Out::Send(_, ClientMsg::Say { .. }))),
        "{out:?}"
    );
    assert_eq!(t.said(A), [s("as ME", Delivery::Failed)]);
}

/// A presence line from the server.
fn came(channel: u32, seq: u64) -> ServerMsg {
    ServerMsg::Presence {
        channel: ChannelId(channel),
        presence: presence(channel, seq),
    }
}

/// As `came`, at a time.
fn came_at(channel: u32, seq: u64, at: u64) -> ServerMsg {
    ServerMsg::Presence {
        channel: ChannelId(channel),
        presence: Presence {
            at,
            ..presence(channel, seq)
        },
    }
}

/// Bob, online in `channel` as the line `seq`.
fn presence(channel: u32, seq: u64) -> Presence {
    Presence {
        seq,
        user: UserId([2; 32]),
        name: "Bob".into(),
        color: Color::new(2).unwrap(),
        at: seq,
        from: None,
        to: Some(Spot {
            channel: ChannelId(channel),
            voice: true,
        }),
    }
}

fn shown_events(t: &mut T) -> Vec<u64> {
    t.chat(A).unwrap().events.iter().map(|e| e.seq).collect()
}

/// A login's `Unread`, with each channel's newest line of either kind.
fn unread_to(lasts: [u64; 2], tails: [u64; 2]) -> ServerMsg {
    let channel = |i: usize| ChannelRead {
        channel: [LOBBY, SIDE][i],
        last: lasts[i],
        read: lasts[i],
        tail: tails[i],
    };
    ServerMsg::Unread {
        channels: vec![channel(0), channel(1)],
        mentions: Vec::new(),
    }
}

/// Presence lines show in their channel's chat once each, in seq order,
/// make no channel unread, and stay for the next start. A login whose
/// channel has a newer line of either kind than those held drops them, as
/// more came between.
#[test]
fn presence_lines_show_once_are_never_unread_and_stay_until_a_gap() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, unread_to([10, 0], [10, 0]));
    t.msg(A, link, heard(1, chat(UserId([2; 32]), 10, "hi")));
    for msg in [came(1, 12), came(1, 11), came(1, 12), came(2, 13)] {
        t.msg(A, link, msg);
    }
    assert_eq!(shown_events(&mut t), [11, 12]);
    assert_eq!(t.unread(A), [false, false]);
    drop(t);

    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![user(2, 1)]);
    assert_eq!(shown_events(&mut t), [11, 12], "from the store");
    t.msg(A, link, unread_to([10, 0], [12, 13]));
    assert_eq!(shown_events(&mut t), [11, 12], "no gap");
    assert_eq!(t.unread(A), [false, false]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.retry(A), A);
    t.welcome(A, link, &["Lobby", "Side"]);
    t.msg(A, link, ServerMsg::Shares(Vec::new()));
    t.msg(A, link, unread_to([10, 0], [14, 13]));
    assert!(shown_events(&mut t).is_empty(), "a line came between");
    assert_eq!(t.held(A, LOBBY), 0);
    assert_eq!(t.unread(A), [false, false]);
    drop(t);
    let kept = Store::open(&path, ME).unwrap().load(ME).unwrap();
    let side: Vec<_> = (kept.events.iter()).map(|(_, c, e)| (*c, e.seq)).collect();
    assert_eq!(side, [(SIDE, 13)], "the store follows");
}

/// A history and a page bring presence lines among the messages, and a
/// page reaches the start once both kinds do. The page asked for goes
/// back from the oldest line of either kind.
#[test]
fn a_history_and_pages_bring_presence_lines_in_one_order() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let bob = UserId([2; 32]);
    t.msg(
        A,
        link,
        ServerMsg::History {
            channel: LOBBY,
            chats: vec![chat(bob, 5, "5"), chat(bob, 7, "7")],
            events: vec![presence(1, 4), presence(1, 6)],
        },
    );
    let shown = t.chat(A).unwrap();
    let seqs: Vec<_> = shown.messages.iter().map(|m| m.seq.unwrap()).collect();
    assert_eq!(seqs, [5, 7]);
    assert_eq!(shown_events(&mut t), [4, 6]);
    assert_eq!(older(&mut t), Older::More);
    let out = t.act(Action::Older(A));
    let asked = ClientMsg::Page {
        channel: LOBBY,
        before: 4,
    };
    assert_eq!(out, [Out::Send(A, asked)]);
    t.msg(
        A,
        link,
        ServerMsg::Page {
            channel: LOBBY,
            before: 4,
            chats: vec![chat(bob, 2, "2")],
            events: vec![presence(1, 1), presence(1, 3)],
            start: true,
        },
    );
    assert_eq!(shown_events(&mut t), [1, 3, 4, 6]);
    assert_eq!(t.chat(A).unwrap().messages.len(), 3);
    assert_eq!(older(&mut t), Older::Start);
}

/// Bob's presence lines `seqs` in `channel`, oldest first.
fn presences(channel: u32, seqs: impl IntoIterator<Item = u64>) -> Vec<Presence> {
    seqs.into_iter().map(|seq| presence(channel, seq)).collect()
}

/// The pages `out` asks for, by channel and `before`.
fn pages(out: &[Out]) -> Vec<(ChannelId, u64)> {
    (out.iter())
        .filter_map(|o| match o {
            Out::Send(_, ClientMsg::Page { channel, before }) => Some((*channel, *before)),
            _ => None,
        })
        .collect()
}

/// A history with presence lines alone, as more of them came after the
/// newest message than one holds, pages back by itself once the login
/// tells the channel has a message: page by page from the oldest line
/// held, until a message comes. A page that brings nothing is not asked
/// for again. The user then pages back from the oldest line.
#[test]
fn a_channel_of_presence_lines_alone_pages_back_until_a_message_shows() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let bob = UserId([2; 32]);
    let history = ServerMsg::History {
        channel: LOBBY,
        chats: Vec::new(),
        events: presences(1, 105..=200),
    };
    assert_eq!(
        pages(&t.msg(A, link, history)),
        [],
        "before the login tells"
    );
    let out = t.msg(A, link, unread_to([2, 0], [200, 0]));
    assert_eq!(pages(&out), [(LOBBY, 105)]);
    assert_eq!(older(&mut t), Older::Loading);
    let page = |before, chats: Vec<u64>, events| ServerMsg::Page {
        channel: LOBBY,
        before,
        chats: chats.into_iter().map(|n| chat(bob, n, "hi")).collect(),
        events,
        start: false,
    };
    let out = t.msg(A, link, page(105, vec![], presences(1, 9..=104)));
    assert_eq!(pages(&out), [(LOBBY, 9)]);
    let out = t.msg(A, link, page(9, vec![2], presences(1, 3..=8)));
    assert_eq!(pages(&out), [], "a message shows");
    let shown = t.chat(A).unwrap();
    assert_eq!(shown.messages.len(), 1);
    assert_eq!(shown.events.len(), 198);
    assert_eq!(older(&mut t), Older::More);
    assert_eq!(pages(&t.act(Action::Older(A))), [(LOBBY, 2)]);

    // An empty page goes no further, so it is not asked for again.
    let link = t.online(B, vec![user(2, 1)]);
    let history = ServerMsg::History {
        channel: LOBBY,
        chats: Vec::new(),
        events: presences(1, 50..=60),
    };
    t.msg(B, link, history);
    let out = t.msg(B, link, unread_to([2, 0], [60, 0]));
    assert_eq!(pages(&out), [(LOBBY, 50)]);
    let empty = ServerMsg::Page {
        channel: LOBBY,
        before: 50,
        chats: Vec::new(),
        events: Vec::new(),
        start: false,
    };
    assert_eq!(pages(&t.msg(B, link, empty)), []);
    assert_eq!(pages(&t.pass(READ_GAP)), []);
}

/// A channel never opened on this device whose first line held is a live
/// presence line pages back from it when it opens, until its messages
/// show; the user pages back from there.
#[test]
fn a_channel_whose_first_line_held_came_live_pages_back_to_its_messages() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let bob = UserId([2; 32]);
    t.msg(A, link, unread_to([0, 9], [0, 12]));
    t.msg(A, link, came(2, 13));
    let out = t.act(Action::ViewChat {
        server: A,
        channel: Some(SIDE),
    });
    assert_eq!(pages(&out), [(SIDE, 13)]);
    let page = ServerMsg::Page {
        channel: SIDE,
        before: 13,
        chats: (7..=9).map(|n| chat(bob, n, "side")).collect(),
        events: presences(2, 10..=12),
        start: false,
    };
    assert_eq!(pages(&t.msg(A, link, page)), []);
    let shown = t.chat(A).unwrap();
    assert_eq!(shown.messages.len(), 3);
    assert_eq!(shown.events.len(), 4);
    assert_eq!(pages(&t.act(Action::Older(A))), [(SIDE, 7)]);
}

/// A channel that got messages while the link was down holds only the ones
/// that came live since: its chat asks for those before them as it opens,
/// once, so none is marked read that never showed.
#[test]
fn a_channel_with_a_few_live_messages_asks_for_those_before_them() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let bob = UserId([2; 32]);
    t.msg(A, link, unread([0, 9], [0, 3], Vec::new()));
    t.msg(A, link, heard(2, chat(bob, 10, "live")));
    let view = |t: &mut T, channel| pages(&t.act(Action::ViewChat { server: A, channel }));
    assert_eq!(view(&mut t, Some(SIDE)), [(SIDE, 10)]);
    let page = ServerMsg::Page {
        channel: SIDE,
        before: 10,
        chats: (4..=9).map(|n| chat(bob, n, "missed")).collect(),
        events: Vec::new(),
        start: false,
    };
    assert_eq!(pages(&t.msg(A, link, page)), []);
    assert_eq!(t.chat(A).unwrap().messages.len(), 7);
    view(&mut t, None);
    assert_eq!(view(&mut t, Some(SIDE)), [], "the rest as the user asks");
}

/// A page that brings no line to the chat, as the user left it or a line
/// came live since the ask, does not count as the answer: the chat asks
/// again as it shows.
#[test]
fn a_channel_whose_first_page_was_dropped_asks_again() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let bob = UserId([2; 32]);
    let view = |t: &mut T, channel| pages(&t.act(Action::ViewChat { server: A, channel }));
    let page = |before| ServerMsg::Page {
        channel: SIDE,
        before,
        chats: (7..=9).map(|n| chat(bob, n, "side")).collect(),
        events: Vec::new(),
        start: false,
    };
    t.msg(A, link, unread([0, 9], [0, 9], Vec::new()));
    assert_eq!(view(&mut t, Some(SIDE)), [(SIDE, u64::MAX)]);
    assert_eq!(view(&mut t, None), []);
    assert_eq!(pages(&t.msg(A, link, page(u64::MAX))), [], "no one looks");
    assert_eq!(view(&mut t, Some(SIDE)), [(SIDE, u64::MAX)]);
    let live = t.msg(A, link, heard(2, chat(bob, 10, "live")));
    assert_eq!(pages(&live), [], "one at a time");
    let out = t.msg(A, link, page(u64::MAX));
    assert_eq!(pages(&out), [(SIDE, 10)]);
    assert_eq!(pages(&t.msg(A, link, page(10))), []);
    assert_eq!(t.chat(A).unwrap().messages.len(), 4);
}

/// A channel this user saw empty, which got messages while the link was
/// down, asks for them as it opens. A server before wire revision 5 tells
/// no presence line, so nothing was held there.
#[test]
fn a_channel_seen_empty_asks_for_the_messages_it_got_since() {
    let mut t = T::new();
    let rev = PRESENCE_REV - 1;
    let link = t.online_at(A, vec![user(2, 1)], rev);
    t.msg(A, link, history(1, 0..0));
    t.msg(A, link, unread_to([0, 0], [0, 0]));
    t.join(link, 2);
    t.msg(A, link, history(2, 0..0));
    t.join(link, 1);
    t.msg(A, link, history(1, 0..0));
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.retry(A), A);
    t.welcome_at(A, link, &["Lobby", "Side"], rev);
    t.msg(A, link, history(1, 0..0));
    t.msg(A, link, unread_to([0, 9], [0, 0]));
    let out = t.act(Action::ViewChat {
        server: A,
        channel: Some(SIDE),
    });
    assert_eq!(pages(&out), [(SIDE, u64::MAX)]);
}

/// The server sends the newest lines of a channel as this user enters it,
/// so the chat does not ask for them too.
#[test]
fn a_channel_entered_does_not_ask_for_the_lines_on_their_way() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, history(1, 0..0));
    t.msg(A, link, unread_to([0, 9], [0, 9]));
    let asked = pages(&t.act(Action::Join {
        server: A,
        channel: SIDE,
    }));
    assert_eq!(asked, []);
    assert_eq!(pages(&t.msg(A, link, moved_by(SIDE, None))), []);
    assert_eq!(pages(&t.msg(A, link, history(2, 7..10))), []);
    assert_eq!(t.said(A).len(), 3);
}

/// The server took presence lines before this client did: the cache an
/// older build kept holds messages with presence lines missing between
/// them, as its link read none. The store drops that cache as it moves
/// up, so the history and pages bring the lines back whole.
#[test]
fn a_cache_kept_before_presence_lines_comes_back_whole_from_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let bob = UserId([2; 32]);
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![user(2, 1)]);
    for seq in [1].into_iter().chain(3..=27) {
        t.msg(A, link, heard(1, chat(bob, seq, "hi")));
    }
    drop(t);
    crate::store::before_schema_7(&path);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "ALTER TABLE setting DROP COLUMN share_game;
             DROP TABLE presence;
             PRAGMA user_version = 4;",
        )
        .unwrap();

    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![user(2, 1)]);
    let history = ServerMsg::History {
        channel: LOBBY,
        chats: (4..=27).map(|n| chat(bob, n, "hi")).collect(),
        events: Vec::new(),
    };
    t.msg(A, link, history);
    t.msg(A, link, unread_to([27, 0], [27, 0]));
    assert_eq!(pages(&t.act(Action::Older(A))), [(LOBBY, 4)]);
    let page = ServerMsg::Page {
        channel: LOBBY,
        before: 4,
        chats: [1, 3].map(|n| chat(bob, n, "hi")).into(),
        events: presences(1, [2]),
        start: true,
    };
    t.msg(A, link, page);
    assert_eq!(shown_events(&mut t), [2]);
    assert_eq!(t.chat(A).unwrap().messages.len(), 26);
}

/// The server kept "one" of this user's in Side as 1, but the link went
/// before its echo; then Bob said "two" there. The next login finds `tail`
/// newest in Side. Returns its link, the failed line and the echo.
fn echo_lost(t: &mut T, tail: u64) -> (u64, i64, howl_proto::Chat) {
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, unread_to([0, 0], [0, 0]));
    let _ = t.m.say(A, SIDE, "one", None, None);
    let one = echo(&t.step(), 1);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.retry(A), A);
    t.welcome(A, link, &["Lobby", "Side"]);
    t.msg(A, link, unread_to([0, tail], [0, tail]));
    let out = t.act(Action::ViewChat {
        server: A,
        channel: Some(SIDE),
    });
    assert_eq!(pages(&out), [(SIDE, u64::MAX)]);
    let id = t.chat(A).unwrap().messages[0].id;
    (link, id, one)
}

/// The echo of a message sent again overtakes the page that holds it and
/// what others said since: the page still comes in, so none of theirs is
/// left out, here or in the store.
#[test]
fn a_message_sent_again_before_the_page_hides_no_other() {
    let mut t = T::new();
    let (link, id, one) = echo_lost(&mut t, 2);
    t.resend(id);
    t.msg(A, link, heard(2, one.clone()));
    let page = ServerMsg::Page {
        channel: SIDE,
        before: u64::MAX,
        chats: vec![one, chat(UserId([2; 32]), 2, "two")],
        events: Vec::new(),
        start: true,
    };
    assert_eq!(pages(&t.msg(A, link, page)), []);
    let whole = [s("one", Delivery::Sent), s("two", Delivery::Sent)];
    assert_eq!(t.said(A), whole);
    assert_eq!(t.kept(A), whole);
}

/// More presence lines came since than a page holds, so what the login
/// brings stops short of the message sent again: it leaves the chat until
/// the user pages back to it, past what others said.
#[test]
fn a_message_sent_again_from_before_the_lines_held_comes_with_its_page() {
    let mut t = T::new();
    let bob = UserId([2; 32]);
    let (link, id, one) = echo_lost(&mut t, 111);
    let page = |before, chats, events, start| ServerMsg::Page {
        channel: SIDE,
        before,
        chats,
        events: presences(2, events),
        start,
    };
    let newest = vec![chat(bob, 111, "three")];
    t.msg(A, link, page(u64::MAX, newest, 15..=110, false));
    t.resend(id);
    t.msg(A, link, heard(2, one.clone()));
    assert_eq!(t.said(A), [s("three", Delivery::Sent)]);
    assert_eq!(pages(&t.act(Action::Older(A))), [(SIDE, 15)]);
    let rest = vec![one, chat(bob, 2, "two")];
    t.msg(A, link, page(15, rest, 3..=14, true));
    let all = ["one", "two", "three"].map(|text| s(text, Delivery::Sent));
    assert_eq!(t.said(A), all);
}

/// The picture of a message sent again stays on this device until the page
/// brings the message back, as the server took it.
#[test]
fn a_picture_sent_again_before_the_page_is_not_fetched() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.show(picture(1));
    t.blob(A, link, BlobEvent::Stored(hash(1)));
    let one = echo(&t.blob(A, link, BlobEvent::Stored(hash(101))), 1);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.retry(A), A);
    t.welcome(A, link, &["Lobby", "Side"]);
    t.msg(A, link, unread_to([2, 0], [2, 0]));
    let id = t.chat(A).unwrap().messages[0].id;
    t.resend(id);
    for n in [1, 101] {
        t.blob(A, link, BlobEvent::Stored(hash(n)));
    }
    t.msg(A, link, heard(1, one));
    assert_eq!(t.said(A), []);
    assert_eq!(t.deleted(), []);
}
