use super::*;

/// A person shows the color their server gave them: on their member, the
/// notice of them, and their messages. This user's own on a server stays
/// for the next start.
#[test]
fn a_person_shows_the_color_their_server_gave_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![user(12, 1)]);
    let color = |n| Color::new(n).unwrap();
    let room = t.room(A);
    let of = |id| room.members.iter().find(|m| m.id == id).unwrap().color;
    assert_eq!((of(ME), of(UserId([12; 32]))), (color(1), color(2)));
    t.msg(A, link, ServerMsg::Joined(user(13, 1)));
    assert_eq!(t.room(A).notice.unwrap().color, color(3));
    let theirs = howl_proto::Chat {
        color: color(7),
        ..chat(UserId([5; 32]), 5, "hi")
    };
    t.msg(A, link, heard(1, theirs));
    t.say("mine");
    let messages = t.chat(A).unwrap().messages;
    let colors: Vec<_> = messages.iter().map(|m| m.color).collect();
    assert_eq!(colors, [color(7), color(1)]);
    assert_eq!(t.server(A).color, Some(color(1)));
    assert_eq!(t.server(B).color, None, "never joined");
    drop(t);
    let mut t = T::with(Store::open(&path, ME).unwrap());
    assert_eq!(t.server(A).color, Some(color(1)), "before the link is up");
}

#[test]
fn a_notice_shows_who_enters_or_leaves_this_channel_and_the_newest_wins() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 2)]);
    t.msg(A, link, ServerMsg::Joined(user(3, 2)));
    assert_eq!(t.room(A).notice, None, "another channel");
    t.msg(A, link, ServerMsg::Joined(user(4, 1)));
    let first = t.room(A).notice.unwrap();
    assert_eq!(
        (first.kind, first.user, first.name.as_str()),
        (NoticeKind::Entered, UserId([4; 32]), "user 4")
    );
    let moved = ServerMsg::Moved {
        id: UserId([2; 32]),
        channel: ChannelId(1),
        by: None,
    };
    t.msg(A, link, moved);
    let second = t.room(A).notice.unwrap();
    assert_eq!(
        (second.kind, second.user),
        (NoticeKind::Entered, UserId([2; 32]))
    );
    assert_ne!(second.id, first.id);
    t.msg(A, link, ServerMsg::Left(UserId([4; 32])));
    let third = t.room(A).notice.unwrap();
    assert_eq!(
        (third.kind, third.user),
        (NoticeKind::Left, UserId([4; 32]))
    );
    let away = ServerMsg::Moved {
        id: UserId([2; 32]),
        channel: ChannelId(2),
        by: None,
    };
    t.msg(A, link, away);
    assert_eq!(t.room(A).notice.unwrap().kind, NoticeKind::Left);
}

/// One removed or banned here leaves, and then the server says they are
/// gone for good: the notice of their leaving says so.
#[test]
fn a_member_removed_here_shows_as_removed() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1), user(3, 1)]);
    t.msg(A, link, ServerMsg::Left(UserId([2; 32])));
    let left = t.room(A).notice.unwrap();
    t.msg(A, link, ServerMsg::Removed(UserId([2; 32])));
    let removed = t.room(A).notice.unwrap();
    assert_eq!(
        (removed.kind, removed.user, removed.id),
        (NoticeKind::Removed, UserId([2; 32]), left.id)
    );
    // A member removed elsewhere leaves the notice of another be.
    t.msg(A, link, ServerMsg::Left(UserId([3; 32])));
    t.msg(A, link, ServerMsg::Removed(UserId([9; 32])));
    assert_eq!(t.room(A).notice.unwrap().kind, NoticeKind::Left);
}

/// A notice shows for 4 s, and the front end hears when it goes.
#[test]
fn a_notice_expires_by_itself() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.msg(A, link, ServerMsg::Joined(user(2, 1)));
    let lifetime = Duration::from_secs(4);
    assert_eq!(t.m.deadline(), Some(t.now + lifetime));
    t.pass(lifetime - Duration::from_millis(1));
    assert!(t.room(A).notice.is_some());
    t.m.updates();
    t.pass(Duration::from_millis(1));
    let notices: Vec<_> = (t.m.updates().into_iter())
        .filter_map(|u| match u {
            Update::Servers(s) => Some(s[0].room.as_ref().unwrap().notice.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(notices, [None]);
    assert_eq!(t.m.deadline(), None);
}

#[test]
fn moving_clears_the_notice() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.msg(A, link, ServerMsg::Joined(user(2, 1)));
    let out = t.act(Action::Join {
        server: A,
        channel: ChannelId(2),
    });
    let move_to_side = Out::Send(A, ClientMsg::Move(ChannelId(2)));
    assert_eq!(out, [move_to_side, Out::Mic(false)]);
    let moved = ServerMsg::Moved {
        id: ME,
        channel: ChannelId(2),
        by: None,
    };
    t.msg(A, link, moved);
    assert_eq!(t.room(A).notice, None);
}

/// An admin's mute keeps the microphone from the server until an admin
/// lifts it, and shows on the member and in the member list.
#[test]
fn an_admins_mute_holds_the_mic_and_shows_on_the_member() {
    let mut t = T::new();
    let bob = UserId([2; 32]);
    let link = t.online(A, vec![user(2, 1)]);
    let info = MemberInfo {
        id: bob,
        name: "user 2".into(),
        color: Color::default(),
        admin: false,
        seen: 1,
        silenced: false,
    };
    t.msg(A, link, ServerMsg::Members(vec![info]));
    let silenced = |id, silenced| ServerMsg::Silenced { id, silenced };
    t.msg(A, link, silenced(ME, true));
    assert_eq!(t.settings().talking_to, None, "the mic goes nowhere");
    t.msg(A, link, silenced(bob, true));
    assert!(t.room(A).members.iter().all(|m| m.silenced));
    assert!(t.member_list(A).unwrap()[0].silenced);
    t.msg(A, link, silenced(ME, false));
    assert_eq!(t.settings().talking_to, Some(A));
}

/// Two people present with the same name, after NFC, each show a short
/// part of their id, in the members and in the chat; it goes when one
/// leaves. Case still tells names apart. This user is one of them too.
#[test]
fn people_with_the_same_name_show_a_suffix_while_both_are_present() {
    let mut t = T::new();
    let namesake = User {
        name: "Ann".into(),
        ..user(5, 1)
    };
    let composed = User {
        name: "Jos\u{e9}".into(),
        ..user(2, 1)
    };
    let decomposed = User {
        name: "Jose\u{301}".into(),
        ..user(3, 1)
    };
    let lower = User {
        name: "jos\u{e9}".into(),
        ..user(4, 1)
    };
    let link = t.online(A, vec![composed, decomposed, lower, namesake]);
    t.msg(
        A,
        link,
        heard(
            1,
            howl_proto::Chat {
                name: "Jose\u{301}".into(),
                ..chat(UserId([3; 32]), 1, "hi")
            },
        ),
    );
    let suffixes = |t: &mut T| -> Vec<Option<String>> {
        let mut members = t.room(A).members;
        members.sort_by_key(|m| m.id.0);
        members.into_iter().map(|m| m.suffix).collect()
    };
    let ann = Some("#0101".into());
    assert_eq!(
        suffixes(&mut t),
        [
            ann.clone(),
            Some("#0202".into()),
            Some("#0303".into()),
            None,
            Some("#0505".into())
        ]
    );
    assert_eq!(t.chat(A).unwrap().messages[0].suffix, Some("#0303".into()));
    t.m.updates();
    t.msg(A, link, ServerMsg::Left(UserId([2; 32])));
    t.msg(A, link, ServerMsg::Left(UserId([5; 32])));
    assert_eq!(suffixes(&mut t), [None, None, None]);
    let shown: Vec<_> = (t.m.updates().into_iter())
        .filter_map(|u| match u {
            Update::Chat { chat: Some(c), .. } => Some(c.messages[0].suffix.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(shown, [None], "the chat shows the suffix gone too");
}

/// The server's name replaces the host as the label, and the room shows
/// who may run the server and the server's build.
#[test]
fn the_server_tells_its_name_and_who_is_admin() {
    let mut t = T::new();
    assert_eq!(t.server(A).label, "10");
    let out = t.act(Action::Connect(A));
    let mut boss = user(2, 1);
    boss.admin = true;
    let LinkEvent::Welcome { users, server, .. } = welcome(vec!["Lobby".into()], vec![boss]) else {
        unreachable!()
    };
    let version = Version {
        major: 7,
        minor: 8,
        patch: 9,
    };
    let server = ServerInfo {
        name: Some("杭州".into()),
        ..server
    };
    let link = T::dialed(&out, A);
    t.event(
        A,
        link,
        LinkEvent::Welcome {
            users,
            server,
            version,
            rev: WIRE_REV,
        },
    );
    assert_eq!(t.server(A).label, "杭州");
    let room = t.room(A);
    assert_eq!(room.version, version);
    let admins: Vec<_> = room.members.iter().map(|m| (m.id, m.admin)).collect();
    assert_eq!(admins, [(UserId([2; 32]), true), (ME, false)]);

    t.msg(
        A,
        link,
        ServerMsg::Admin {
            id: ME,
            admin: true,
        },
    );
    let renamed = ServerInfo {
        name: Some("西湖".into()),
        channels: vec![ChannelInfo::new(LOBBY, "Lobby")],
        ..ServerInfo::default()
    };
    t.msg(A, link, ServerMsg::Server(renamed));
    let room = t.room(A);
    assert!(room.members.iter().all(|m| m.admin));
    assert_eq!(t.server(A).label, "西湖");
    let kept = Store::load(&t.store, ME).unwrap().servers;
    let kept = kept.iter().find(|s| s.key == A).unwrap();
    assert_eq!(kept.title.as_deref(), Some("西湖"));
}

/// A request the server denied shows as a notice, which expires as any.
#[test]
fn a_denied_request_is_a_notice() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.msg(A, link, ServerMsg::Denied(Denied::LastAdmin));
    let notice = t.room(A).notice.expect("a notice");
    assert_eq!(notice.kind, NoticeKind::Denied(Denied::LastAdmin));
    assert_eq!(notice.user, ME);
    t.pass(NOTICE_LIFETIME);
    assert_eq!(t.room(A).notice, None);
}

/// The room states what the server's limits let this user ask for: an
/// admin creates a channel below the server's most and deletes one while
/// another is left, and steps down while another admin is.
#[test]
fn the_room_states_what_the_servers_limits_allow() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1), user(3, 1), user(4, 1), user(5, 2)]);
    let rights = |t: &mut T| t.room(A).rights;
    let member = Rights {
        send_stickers: true,
        ..Rights::default()
    };
    assert_eq!(rights(&mut t), member);
    t.msg(
        A,
        link,
        ServerMsg::Admin {
            id: ME,
            admin: true,
        },
    );
    t.msg(A, link, ServerMsg::Admins(1));
    let last_admin = Rights {
        create_channel: true,
        delete_channel: true,
        drop_admin: false,
        send_stickers: true,
        manage_stickers: true,
    };
    assert_eq!(rights(&mut t), last_admin);
    t.msg(A, link, ServerMsg::Admins(2));
    assert!(rights(&mut t).drop_admin);

    let channels = |n: u32| ServerInfo {
        channels: (1..=n)
            .map(|id| ChannelInfo::new(ChannelId(id), format!("{id}")))
            .collect(),
        ..ServerInfo::default()
    };
    t.msg(A, link, ServerMsg::Server(channels(MAX_CHANNELS as u32)));
    assert!(!rights(&mut t).create_channel);
    assert!(rights(&mut t).delete_channel);
    t.msg(A, link, ServerMsg::Server(channels(1)));
    assert!(rights(&mut t).create_channel);
    assert!(!rights(&mut t).delete_channel);
}

/// A notice names its person with the suffix that tells them from
/// another person of the same name present as it happened, also one who
/// left just then.
#[test]
fn a_notice_tells_people_of_one_name_apart() {
    let mut t = T::new();
    let alex = |n: u8, channel| User {
        name: "Alex".into(),
        ..user(n, channel)
    };
    let link = t.online(A, vec![alex(2, 2), alex(3, 2)]);
    t.msg(
        A,
        link,
        ServerMsg::Moved {
            id: ME,
            channel: SIDE,
            by: Some(UserId([3; 32])),
        },
    );
    let notice = |t: &mut T| t.room(A).notice.expect("a notice");
    let moved = notice(&mut t);
    assert_eq!(moved.kind, NoticeKind::Moved(SIDE));
    assert_eq!(moved.suffix.as_deref(), Some("#0303"));
    t.msg(A, link, ServerMsg::Left(UserId([2; 32])));
    let left = notice(&mut t);
    assert_eq!(
        (left.kind, left.suffix.as_deref()),
        (NoticeKind::Left, Some("#0202"))
    );
}

/// Out of voice this user is in no call, so no one entering or leaving
/// the channel the server holds them in shows a notice.
#[test]
fn out_of_voice_no_one_coming_or_going_shows() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    t.act(Action::LeaveVoice(A));
    t.msg(A, link, ServerMsg::Joined(user(3, 1)));
    t.msg(A, link, ServerMsg::Left(UserId([2; 32])));
    assert_eq!(t.room(A).notice, None);
}
