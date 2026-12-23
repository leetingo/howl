use howl_proto::{ExtensionInfo, Invoke, Scopes};

use super::*;

/// A welcome as `welcome` makes it, of a session at `rev`.
fn welcome_at(rev: u16, others: Vec<User>) -> LinkEvent {
    let mut w = welcome(vec!["Lobby".into(), "Side".into()], others);
    if let LinkEvent::Welcome { rev: r, .. } = &mut w {
        *r = rev;
    }
    w
}

/// Connects `key` at `rev`; returns the link's generation.
fn online_at(t: &mut T, key: ServerKey, rev: u16) -> (u64, Vec<Out>) {
    t.act(Action::Connect(key));
    let link = t.link(key);
    let out = t.event(key, link, welcome_at(rev, Vec::new()));
    (link, out)
}

fn extension(n: u8, name: &str) -> ExtensionInfo {
    ExtensionInfo {
        id: UserId([n; 32]),
        name: name.into(),
        avatar: None,
        version: "1.0".into(),
        wants: Scopes::PRESENCE | Scopes::CHAT_WRITE,
        grant: Scopes::NONE,
        decided: Scopes::NONE,
        enabled: true,
        online: false,
        by: None,
        at: 0,
        new_name: None,
        about: String::new(),
        commands: Vec::new(),
    }
}

/// What `out` asks of `key` about extensions.
fn asked(out: &[Out], key: ServerKey) -> Vec<ClientMsg> {
    (out.iter())
        .filter_map(|o| match o {
            Out::Send(
                k,
                m @ (ClientMsg::Extensions
                | ClientMsg::ExtensionLink
                | ClientMsg::SetExtension { .. }
                | ClientMsg::RemoveExtension(_)),
            ) if *k == key => Some(m.clone()),
            _ => None,
        })
        .collect()
}

/// The answers about extensions the front end gets now.
fn answers(t: &mut T) -> Vec<Update> {
    (t.m.updates().into_iter())
        .filter(|u| matches!(u, Update::Extensions { .. } | Update::ExtensionLink { .. }))
        .collect()
}

/// The server marks a bot, and the mark stays with its member and its
/// messages, also those the store kept for the next start. The bot is in
/// no voice, though its wire state is a person's in voice.
#[test]
fn a_bot_shows_its_mark_on_its_member_and_its_messages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let dice = User {
        bot: true,
        ..user(5, 1)
    };
    let link = t.online(A, vec![dice.clone(), user(2, 1)]);
    let room = t.room(A);
    let marks: Vec<_> = (room.members.iter())
        .map(|m| (m.id, m.bot, m.in_voice))
        .collect();
    assert_eq!(
        marks,
        [
            (dice.id, true, false),
            (UserId([2; 32]), false, true),
            (ME, false, true)
        ]
    );
    let said = howl_proto::Chat {
        bot: true,
        ..chat(dice.id, 5, "4")
    };
    t.msg(A, link, heard(1, said));
    t.msg(A, link, heard(1, chat(UserId([2; 32]), 6, "hi")));
    t.say("mine");
    let marks = |t: &mut T| -> Vec<(String, bool)> {
        (t.chat(A).unwrap().messages.into_iter())
            .map(|m| (m.text, m.bot))
            .collect()
    };
    let shown = [
        ("4".into(), true),
        ("hi".into(), false),
        ("mine".into(), false),
    ];
    assert_eq!(marks(&mut t), shown);
    drop(t);
    let mut t = T::with(Store::open(&path, ME).unwrap());
    t.online(A, Vec::new());
    assert_eq!(marks(&mut t), shown, "from the store");
}

/// A bot coming into this channel, moving in or out, or leaving shows no
/// notice: only people's comings and goings are news.
#[test]
fn a_bot_coming_or_going_shows_no_notice() {
    let mut t = T::new();
    let bot = |n, channel| User {
        bot: true,
        ..user(n, channel)
    };
    let link = t.online(A, vec![bot(6, 2)]);
    t.msg(A, link, ServerMsg::Joined(bot(5, 1)));
    let moved = |channel| ServerMsg::Moved {
        id: UserId([6; 32]),
        channel: ChannelId(channel),
        by: None,
    };
    t.msg(A, link, moved(1));
    t.msg(A, link, moved(2));
    t.msg(A, link, ServerMsg::Left(UserId([5; 32])));
    assert_eq!(t.room(A).notice, None);
    t.msg(A, link, ServerMsg::Joined(user(7, 1)));
    assert_eq!(t.room(A).notice.unwrap().kind, NoticeKind::Entered);
}

/// A line kept before the server marked bots gets the mark once the
/// server sends the message again.
#[test]
fn a_kept_line_takes_the_bot_mark_the_server_sends_again() {
    let mut t = T::new();
    let link = t.online(A, Vec::new());
    let dice = UserId([5; 32]);
    t.msg(A, link, heard(1, chat(dice, 5, "4")));
    let marked = howl_proto::Chat {
        bot: true,
        ..chat(dice, 5, "4")
    };
    t.msg(
        A,
        link,
        ServerMsg::History {
            events: Vec::new(),
            channel: LOBBY,
            chats: vec![marked],
        },
    );
    let messages = t.chat(A).unwrap().messages;
    assert_eq!(messages.len(), 1);
    assert!(messages[0].bot);
}

/// A session older than extensions marks no bots and has no extensions:
/// the room says so, and nothing about them goes to the server, whose
/// link would end at the first such request. One that speaks of commands
/// asks for them at once.
#[test]
fn a_server_before_extensions_is_never_asked_about_them() {
    let mut t = T::new();
    let (_, out) = online_at(&mut t, A, EXTENSIONS_REV - 1);
    assert!(!t.room(A).extensions);
    assert_eq!(asked(&out, A), []);
    let id = UserId([5; 32]);
    for action in [
        Action::ListExtensions(A),
        Action::CreateExtensionLink {
            server: A,
            request: 1,
        },
        Action::Admin {
            server: A,
            change: AdminChange::SetExtension {
                id,
                scopes: Scopes::PRESENCE,
                enabled: true,
                wants: Scopes::ALL,
                name: String::new(),
            },
        },
        Action::Admin {
            server: A,
            change: AdminChange::RemoveExtension(id),
        },
    ] {
        assert_eq!(asked(&t.act(action.clone()), A), [], "{action:?}");
    }
    assert_eq!(answers(&mut t), []);
    let (_, out) = online_at(&mut t, B, EXTENSIONS_REV);
    assert!(t.room(B).extensions);
    assert_eq!(asked(&out, B), [], "none asked yet");
    let mut t = T::new();
    let (_, out) = online_at(&mut t, A, WIRE_REV);
    assert_eq!(asked(&out, A), [ClientMsg::Extensions], "for commands");
}

/// The extensions come as asked, and with each change the server tells;
/// once asked, each new session asks again, as the answer may have been
/// lost with a dropped link.
#[test]
fn the_extensions_come_as_asked_and_with_each_change() {
    let mut t = T::new();
    let (link, _) = online_at(&mut t, A, WIRE_REV);
    let out = t.act(Action::ListExtensions(A));
    assert_eq!(asked(&out, A), [ClientMsg::Extensions]);
    let list = vec![extension(5, "Dice")];
    t.msg(A, link, ServerMsg::Extensions(list.clone()));
    let update = |extensions| Update::Extensions {
        server: A,
        extensions,
    };
    assert_eq!(answers(&mut t), [update(list.clone())]);
    // A change the server tells everyone.
    let approved = vec![ExtensionInfo {
        grant: Scopes::PRESENCE,
        by: Some(UserId([2; 32])),
        ..extension(5, "Dice")
    }];
    t.msg(A, link, ServerMsg::Extensions(approved.clone()));
    assert_eq!(answers(&mut t), [update(approved)]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.act(Action::Connect(A)), A);
    let out = t.event(A, link, welcome_at(WIRE_REV, Vec::new()));
    assert_eq!(asked(&out, A), [ClientMsg::Extensions], "asked again");
}

/// An admin's changes to an extension go as asked.
#[test]
fn an_admin_sets_and_removes_an_extension() {
    let mut t = T::new();
    online_at(&mut t, A, WIRE_REV);
    let id = UserId([5; 32]);
    let change = |change| Action::Admin { server: A, change };
    let out = t.act(change(AdminChange::SetExtension {
        id,
        scopes: Scopes::PRESENCE | Scopes::CHAT_MENTIONS,
        enabled: false,
        wants: Scopes::ALL,
        name: String::new(),
    }));
    let set = ClientMsg::SetExtension {
        id,
        scopes: Scopes::PRESENCE | Scopes::CHAT_MENTIONS,
        enabled: false,
        wants: Scopes::ALL,
        name: String::new(),
    };
    assert_eq!(asked(&out, A), [set]);
    let out = t.act(change(AdminChange::RemoveExtension(id)));
    assert_eq!(asked(&out, A), [ClientMsg::RemoveExtension(id)]);
}

/// The server answers each extension link request once, in order, as it
/// answers invites: the link as an invite link with the server's public
/// address, or a refusal, which ends its request too and shows in the
/// room. An answer with no request waiting is ignored.
#[test]
fn an_extension_link_answers_its_request_or_its_refusal() {
    let mut t = T::new();
    let (link, _) = online_at(&mut t, A, WIRE_REV);
    t.m.updates();
    let ask = |request| Action::CreateExtensionLink { server: A, request };
    assert_eq!(asked(&t.act(ask(7)), A), [ClientMsg::ExtensionLink]);
    assert_eq!(asked(&t.act(ask(8)), A), [ClientMsg::ExtensionLink]);
    t.msg(
        A,
        link,
        ServerMsg::ExtensionLink {
            token: Token([4; 16]),
            expires: 0,
            addr: Some("voice.example.com:7878".into()),
        },
    );
    t.msg(A, link, ServerMsg::Denied(Denied::TooManyInvites));
    let made = Invite {
        addr: "voice.example.com:7878".into(),
        key: A,
        token: Some(Token([4; 16])),
        channel: None,
    };
    let answer = |request, link| Update::ExtensionLink {
        server: A,
        request,
        link,
    };
    assert_eq!(
        answers(&mut t),
        [answer(7, Ok(made)), answer(8, Err(Denied::TooManyInvites))]
    );
    let notice = t.room(A).notice.unwrap().kind;
    assert_eq!(notice, NoticeKind::Denied(Denied::TooManyInvites));
    t.msg(
        A,
        link,
        ServerMsg::ExtensionLink {
            token: Token([5; 16]),
            expires: 0,
            addr: None,
        },
    );
    t.msg(A, link, ServerMsg::Denied(Denied::NotAdmin));
    assert_eq!(answers(&mut t), [], "none waiting");
    // Without the server's public address, the one saved.
    t.act(ask(9));
    t.msg(
        A,
        link,
        ServerMsg::ExtensionLink {
            token: Token([6; 16]),
            expires: 0,
            addr: None,
        },
    );
    let [Update::ExtensionLink { link: Ok(made), .. }] = &answers(&mut t)[..] else {
        panic!("no link")
    };
    assert_eq!(made.addr, "10:1");
}

/// A typed command goes with the `Invoke` of its one bot online that may
/// hear it, as the server last listed the bots; the line keeps it, and
/// the server's copy brings it back.
#[test]
fn a_typed_command_goes_to_its_one_bot() {
    let mut t = T::new();
    let (link, _) = online_at(&mut t, A, WIRE_REV);
    let say_of = |out: &[Out]| -> Vec<(String, Option<Invoke>)> {
        (out.iter())
            .filter_map(|o| match o {
                Out::Send(A, ClientMsg::Say { text, command, .. }) => {
                    Some((text.clone(), command.clone()))
                }
                _ => None,
            })
            .collect()
    };
    let (_, out) = t.say("/roll 2d20");
    assert_eq!(say_of(&out), [("/roll 2d20".into(), None)], "no bots yet");
    let roll = |n: u8| ExtensionInfo {
        online: true,
        wants: Scopes::ALL,
        grant: Scopes::CHAT_COMMANDS,
        commands: vec![howl_proto::Command {
            name: "roll".into(),
            args: "[NdM]".into(),
            about: String::new(),
        }],
        ..extension(n, &format!("Dice{n}"))
    };
    t.msg(A, link, ServerMsg::Extensions(vec![roll(5)]));
    let (_, out) = t.say("/roll 2d20");
    let invoke = Some(Invoke {
        bot: UserId([5; 32]),
        name: "roll".into(),
    });
    assert_eq!(say_of(&out), [("/roll 2d20".into(), invoke.clone())]);
    let echo = echoes(&out, 7).remove(0);
    let echo = howl_proto::Chat {
        command: invoke.clone(),
        ..echo
    };
    t.msg(
        A,
        link,
        ServerMsg::Chat {
            channel: LOBBY,
            chat: echo,
        },
    );
    let e = t.m.servers.iter().find(|e| e.saved.key == A).unwrap();
    let kept = (e.messages.chats().lines(LOBBY))
        .find(|l| l.seq == Some(7))
        .and_then(|l| l.command.clone());
    assert_eq!(kept, invoke);
    t.msg(A, link, ServerMsg::Extensions(vec![roll(5), roll(6)]));
    let (_, out) = t.say("/roll");
    assert_eq!(
        say_of(&out),
        [("/roll".into(), None)],
        "two bots: the user picks"
    );
    let picked = Invoke {
        bot: UserId([6; 32]),
        name: "roll".into(),
    };
    t.m.say(A, LOBBY, "/roll 3d6", Some(picked.clone()), None)
        .unwrap();
    assert_eq!(
        say_of(&t.step()),
        [("/roll 3d6".into(), Some(picked.clone()))],
        "the one picked"
    );
    t.m.say(A, LOBBY, "/rolls", Some(picked), None).unwrap();
    assert_eq!(
        say_of(&t.step()),
        [("/rolls".into(), None)],
        "the text names another command"
    );

    // The server dropped the command (its bot went meanwhile): the line
    // holds what the server kept, not what this client asked for.
    t.msg(A, link, ServerMsg::Extensions(vec![roll(5)]));
    let (_, out) = t.say("/roll 1d6");
    assert_eq!(say_of(&out), [("/roll 1d6".into(), invoke.clone())]);
    let dropped = howl_proto::Chat {
        command: None,
        ..echoes(&out, 8).remove(0)
    };
    t.msg(
        A,
        link,
        ServerMsg::Chat {
            channel: LOBBY,
            chat: dropped,
        },
    );
    let e = t.m.servers.iter().find(|e| e.saved.key == A).unwrap();
    let line = (e.messages.chats().lines(LOBBY)).find(|l| l.seq == Some(8));
    assert_eq!(
        line.map(|l| l.command.clone()),
        Some(None),
        "the server's word"
    );
}
