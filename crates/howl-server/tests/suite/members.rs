//! Members, invites and admins, seen from real sessions.

use std::time::Duration;

use crate::common::{
    Session, bind, handshake, held, id, open, released, run, serve, start, start_running,
};
use howl_proto::{
    ChannelId, ChannelInfo, ClientMsg, CloseReason, DEFAULT_RELAY_BITRATE, Denied, Hello, Keypair,
    MAX_FILE, RATE_BURST, REDEEMED_REV, ServerInfo, ServerMsg, Token, UserId, VoiceQuality,
};
use tokio::time::timeout;

#[tokio::test(start_paused = true)]
async fn only_a_member_or_someone_with_an_invite_gets_in() {
    held(async {
        let (addr, key, admin) = start().await;
        let log_in =
            async |me: &Keypair, invite| Session::log_in(addr, &key, me, &open("u", invite)).await;
        let (ann, bob, cy) = (
            Keypair::generate(),
            Keypair::generate(),
            Keypair::generate(),
        );
        let mut ann_in = log_in(&ann, Some(admin)).await.unwrap();
        assert!(ann_in.admin(id(&ann)), "the admin invite makes an admin");

        let refused = log_in(&bob, None).await.err();
        assert_eq!(refused, Some(CloseReason::NotMember));
        let link = ann_in.invite(false).await;
        let bob_in = log_in(&bob, Some(link)).await.unwrap();
        assert!(!bob_in.admin(id(&bob)));
        let cy_in = log_in(&cy, Some(link)).await.unwrap();
        assert!(!cy_in.admin(id(&cy)), "one member link lets in many");
        let unknown = log_in(&Keypair::generate(), Some(Token([7; 16])))
            .await
            .err();
        assert_eq!(unknown, Some(CloseReason::BadInvite), "unknown");
        drop(bob_in);
        // A member comes back without one, and an old one changes nothing.
        log_in(&bob, None).await.unwrap();
        log_in(&bob, Some(link)).await.unwrap();
        let again = log_in(&ann, Some(admin)).await.unwrap();
        assert!(again.admin(id(&ann)), "used up, so ignored");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_member_link_stays_open_and_a_copy_gives_it_again() {
    held(async {
        let (addr, key, admin) = start().await;
        let log_in = async |me: &Keypair, invite| {
            Session::log_in(addr, &key, me, &open("u", Some(invite))).await
        };
        let ann = Keypair::generate();
        let mut ann_in = log_in(&ann, admin).await.unwrap();
        let link = ann_in.invite(false).await;
        drop(ann_in);
        let mut ann_in = log_in(&ann, link).await.unwrap();
        Session::join(addr, &key, "Bob", link).await;
        Session::join(addr, &key, "Cy", link).await;
        assert_eq!(ann_in.invite(false).await, link, "her one link");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn admins_grant_and_revoke_and_everyone_hears_of_it() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        assert_eq!(ann.admins, 1);
        let mut bob = Session::join(addr, &key, "Bob", ann.invite(false).await).await;
        let mut cy = Session::join(addr, &key, "Cy", ann.invite(false).await).await;
        assert_eq!(cy.admins, 1);
        let set_admin = |id, admin| ClientMsg::SetAdmin { id, admin };

        bob.send(set_admin(bob.id, true)).await;
        bob.until(&ServerMsg::Denied(Denied::NotAdmin)).await;
        ann.send(set_admin(ann.id, false)).await;
        ann.until(&ServerMsg::Denied(Denied::LastAdmin)).await;

        ann.send(set_admin(bob.id, true)).await;
        let granted = ServerMsg::Admin {
            id: bob.id,
            admin: true,
        };
        for session in [&mut ann, &mut bob, &mut cy] {
            session.until(&granted).await;
            session.until(&ServerMsg::Admins(2)).await;
        }
        // Not the last any more, so Ann may step down.
        ann.send(set_admin(ann.id, false)).await;
        let revoked = ServerMsg::Admin {
            id: ann.id,
            admin: false,
        };
        for session in [&mut ann, &mut bob, &mut cy] {
            session.until(&revoked).await;
            session.until(&ServerMsg::Admins(1)).await;
        }
        // Only an admin learns who is a member and offline, and when each
        // was last online. Ann is no admin any more.
        let gone = ServerMsg::Left(cy.id);
        drop(cy);
        for (session, sees) in [
            (&mut ann, &[("Ann", false), ("Bob", true)][..]),
            (&mut bob, &[("Ann", false), ("Bob", true), ("Cy", false)]),
        ] {
            session.until(&gone).await;
            session.send(ClientMsg::Members).await;
            let ServerMsg::Members(mut list) = session.answer().await else {
                panic!("no Members")
            };
            list.sort_by_key(|m| m.name.clone());
            let admins: Vec<_> = list.iter().map(|m| (m.name.as_str(), m.admin)).collect();
            assert_eq!(admins, sees);
            let full = sees.len() == 3;
            assert!(list.iter().all(|m| (m.seen > 0) == full), "{list:?}");
        }
        // A newcomer sees who is an admin.
        let dan = Session::join(addr, &key, "Dan", bob.invite(false).await).await;
        assert!(dan.admin(bob.id) && !dan.admin(ann.id));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_removed_member_is_dropped_at_once_and_needs_an_open_invite() {
    held(async {
        let (addr, key, admin) = start().await;
        let bob = Keypair::generate();
        let log_in = async |invite| Session::log_in(addr, &key, &bob, &open("Bob", invite)).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let mut bob_in = log_in(Some(ann.invite(false).await)).await.unwrap();
        let kept = bob_in.invite(false).await;

        ann.send(ClientMsg::Remove(bob_in.id)).await;
        assert_eq!(bob_in.next().await, ServerMsg::Closed(CloseReason::Removed));
        ann.until(&ServerMsg::Left(bob_in.id)).await;
        ann.until(&ServerMsg::Removed(bob_in.id)).await;
        assert_eq!(log_in(None).await.err(), Some(CloseReason::NotMember));
        assert_eq!(
            log_in(Some(kept)).await.err(),
            Some(CloseReason::BadInvite),
            "his own invite went with him"
        );
        ann.send(ClientMsg::Remove(bob_in.id)).await;
        ann.until(&ServerMsg::Denied(Denied::NotMember)).await;
        ann.send(ClientMsg::Remove(ann.id)).await;
        ann.until(&ServerMsg::Denied(Denied::LastAdmin)).await;
        log_in(Some(ann.invite(false).await)).await.unwrap();
    })
    .await;
}

/// Only an admin changes the server's name, a channel's voice quality and
/// the relay's bitrate, and each change reaches everyone.
#[tokio::test(start_paused = true)]
async fn a_new_server_setting_reaches_everyone() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let mut bob = Session::join(addr, &key, "Bob", ann.invite(false).await).await;
        assert_eq!(
            bob.server.channels,
            [ChannelInfo::new(ChannelId(1), "Lobby")]
        );
        assert_eq!(bob.server.relay_bitrate, DEFAULT_RELAY_BITRATE);
        let quality = ClientMsg::SetChannelQuality {
            channel: ChannelId(1),
            quality: VoiceQuality::Highest,
        };
        for asked in [
            ClientMsg::SetServerName("Bob's".into()),
            quality.clone(),
            ClientMsg::SetRelayBitrate(8_000_000),
        ] {
            bob.send(asked).await;
            bob.until(&ServerMsg::Denied(Denied::NotAdmin)).await;
        }
        let mut info = ServerInfo {
            name: Some("杭州".into()),
            channels: vec![ChannelInfo::new(ChannelId(1), "Lobby")],
            max_file: Some(MAX_FILE as u32),
            ..ServerInfo::default()
        };
        ann.send(ClientMsg::SetServerName("杭州".into())).await;
        for s in [&mut ann, &mut bob] {
            s.until(&ServerMsg::Server(info.clone())).await;
        }
        ann.send(quality).await;
        info.channels[0].quality = VoiceQuality::Highest;
        for s in [&mut ann, &mut bob] {
            s.until(&ServerMsg::Server(info.clone())).await;
        }
        ann.send(ClientMsg::SetRelayBitrate(8_000_000)).await;
        info.relay_bitrate = 8_000_000;
        for s in [&mut ann, &mut bob] {
            s.until(&ServerMsg::Server(info.clone())).await;
        }
    })
    .await;
}

/// No admin sets a relay bitrate past what the server relays together:
/// the server says the most one lane may take, refuses more, and lowers a
/// bitrate set before the operator cut the relay.
#[tokio::test]
async fn the_relay_bitrate_stays_within_what_the_server_relays() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    let up = async |mbps| {
        let mut server = bind(&["Lobby"], &db).await;
        server.set_relay_mbps(mbps);
        let admin = server.admin_invite(false).unwrap();
        let (addr, key, running) = run(server);
        (addr, key, admin, running)
    };
    let ann = Keypair::generate();
    let (addr, key, admin, running) = up(50).await;
    let ann_in = Session::log_in(addr, &key, &ann, &open("Ann", admin)).await;
    let mut ann_in = ann_in.unwrap();
    assert_eq!(ann_in.server.relay_ceiling, 20_000_000);
    ann_in.send(ClientMsg::SetRelayBitrate(8_000_000)).await;
    let mut info = ServerInfo {
        relay_bitrate: 8_000_000,
        ..ann_in.server.clone()
    };
    ann_in.until(&ServerMsg::Server(info.clone())).await;
    drop(ann_in);
    running.stop().await.unwrap();

    let (addr, key, _, running) = up(5).await;
    let ann_in = Session::log_in(addr, &key, &ann, &open("Ann", None)).await;
    let mut ann_in = ann_in.unwrap();
    (info.relay_bitrate, info.relay_ceiling) = (5_000_000, 5_000_000);
    assert_eq!(ann_in.server, info, "lowered to the ceiling");
    ann_in.send(ClientMsg::SetRelayBitrate(2_000_000)).await;
    info.relay_bitrate = 2_000_000;
    ann_in.until(&ServerMsg::Server(info.clone())).await;
    ann_in.send(ClientMsg::SetRelayBitrate(5_000_001)).await;
    ann_in
        .until(&ServerMsg::Closed(CloseReason::BadMessage))
        .await;
    running.stop().await.unwrap();

    let (addr, key, _, running) = up(1).await;
    let ann_in = Session::log_in(addr, &key, &ann, &open("Ann", None)).await;
    let mut ann_in = ann_in.unwrap();
    assert!(
        ann_in.server.relay_bitrates().is_empty(),
        "the server relays none"
    );
    ann_in.send(ClientMsg::SetRelayBitrate(2_000_000)).await;
    ann_in
        .until(&ServerMsg::Closed(CloseReason::BadMessage))
        .await;
    running.stop().await.unwrap();
}

/// The members, the admins, the server's info and the invites still open
/// outlast a restart, and the admin invite is printed no more once used.
#[tokio::test]
async fn members_and_the_server_info_outlast_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    let (addr, key, admin, running) = start_running(&["Lobby"], &db).await;
    let (ann, bob) = (Keypair::generate(), Keypair::generate());
    let ann_in = Session::log_in(addr, &key, &ann, &open("Ann", Some(admin))).await;
    let mut ann_in = ann_in.unwrap();
    let later = ann_in.invite(false).await;
    let bob_invite = Some(ann_in.invite(false).await);
    let bob_in = Session::log_in(addr, &key, &bob, &open("Bob", bob_invite)).await;
    drop(bob_in.unwrap());
    let named = ServerMsg::Server(ServerInfo {
        name: Some("杭州".into()),
        channels: vec![ChannelInfo::new(ChannelId(1), "Lobby")],
        max_file: Some(MAX_FILE as u32),
        ..ServerInfo::default()
    });
    ann_in.send(ClientMsg::SetServerName("杭州".into())).await;
    ann_in.until(&named).await;
    ann_in
        .send(ClientMsg::SetChannelQuality {
            channel: ChannelId(1),
            quality: VoiceQuality::High,
        })
        .await;
    ann_in.send(ClientMsg::SetRelayBitrate(5_000_000)).await;
    let set = ServerMsg::Server(ServerInfo {
        name: Some("杭州".into()),
        channels: vec![ChannelInfo {
            quality: VoiceQuality::High,
            ..ChannelInfo::new(ChannelId(1), "Lobby")
        }],
        relay_bitrate: 5_000_000,
        max_file: Some(MAX_FILE as u32),
        ..ServerInfo::default()
    });
    ann_in.until(&set).await;
    drop(ann_in);
    running.stop().await.unwrap();

    let mut server = bind(&["Lobby"], &db).await;
    assert_eq!(server.admin_invite(false).unwrap(), None);
    server.set_address("voice.example.com:7878".into()).unwrap();
    let (addr, key) = serve(server);
    let ann_in = Session::log_in(addr, &key, &ann, &open("Ann", None)).await;
    let mut ann_in = ann_in.unwrap();
    assert!(ann_in.admin(id(&ann)));
    assert_eq!(ann_in.server.name.as_deref(), Some("杭州"));
    assert_eq!(ann_in.server.channels[0].quality, VoiceQuality::High);
    assert_eq!(ann_in.server.relay_bitrate, 5_000_000);
    ann_in
        .send(ClientMsg::Invite {
            days: 1,
            admin: false,
        })
        .await;
    loop {
        if let ServerMsg::Invite { addr, .. } = ann_in.next().await {
            assert_eq!(addr.as_deref(), Some("voice.example.com:7878"));
            break;
        }
    }
    let bob_in = Session::log_in(addr, &key, &bob, &open("Bob", None)).await;
    bob_in.unwrap();
    Session::join(addr, &key, "Cy", later).await;
}

/// Demoting an admin deletes their unused admin invites in memory and on disk;
/// removing an offline member still broadcasts `ServerMsg::Removed`.
#[tokio::test]
async fn demotion_revokes_admin_invites_across_restart_and_offline_removal_broadcasts() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    let (addr, key, admin, running) = start_running(&["Lobby"], &db).await;
    let bob = Keypair::generate();
    let log_in =
        async |addr, key, invite| Session::log_in(addr, &key, &bob, &open("Bob", invite)).await;
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let mut bob_in = log_in(addr, key, Some(ann.invite(false).await))
        .await
        .unwrap();
    let set_admin = |admin| ClientMsg::SetAdmin {
        id: id(&bob),
        admin,
    };
    let news = |admin| ServerMsg::Admin {
        id: id(&bob),
        admin,
    };
    ann.send(set_admin(true)).await;
    bob_in.until(&news(true)).await;
    let bob_admin_inv = Some(bob_in.invite(true).await);
    ann.send(set_admin(false)).await;
    bob_in.until(&news(false)).await;
    drop(bob_in);
    ann.until(&ServerMsg::Left(id(&bob))).await;
    // His own invite from before the demotion does not make Bob an admin.
    let bob_back = log_in(addr, key, bob_admin_inv).await.unwrap();
    assert!(!bob_back.admin(id(&bob)));
    drop(bob_back);
    ann.until(&ServerMsg::Left(id(&bob))).await;

    // Removing Bob while offline still tells Ann.
    ann.send(ClientMsg::Remove(id(&bob))).await;
    ann.until(&ServerMsg::Removed(id(&bob))).await;
    drop(ann);
    running.stop().await.unwrap();

    // The disk lost that invite too.
    let (addr, key) = serve(bind(&["Lobby"], &db).await);
    let back = log_in(addr, key, bob_admin_inv).await.err();
    assert_eq!(back, Some(CloseReason::BadInvite));
}

/// A new member hears the Welcome only once the disk keeps them in, and a
/// server that stops while the disk refuses says so.
#[tokio::test]
async fn a_new_member_is_welcomed_only_once_the_disk_keeps_them() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    let (addr, key, admin, running) = start_running(&["Lobby"], &db).await;
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let (bob_invite, cy_invite) = (ann.invite(false).await, ann.invite(false).await);
    let side = rusqlite::Connection::open(&db).unwrap();
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON member
         BEGIN SELECT RAISE(ABORT, 'disk error'); END;";
    side.execute_batch(refuse).unwrap();
    let holds = |id: UserId| -> bool {
        let found = "SELECT count(*) FROM member WHERE user = ?1";
        side.query_row(found, [id.0], |row| row.get::<_, i64>(0))
            .unwrap()
            == 1
    };

    let bob = Keypair::generate();
    let mut bob_link = handshake(addr, &key, &bob).await;
    bob_link.send(&open("Bob", Some(bob_invite))).await.unwrap();
    let early = timeout(Duration::from_millis(1500), bob_link.recv::<ServerMsg>()).await;
    assert!(early.is_err(), "{early:?}");
    assert!(!holds(id(&bob)));
    side.execute_batch("DROP TRIGGER refuse").unwrap();
    let welcome = timeout(Duration::from_secs(5), bob_link.recv::<ServerMsg>()).await;
    assert!(
        matches!(welcome, Ok(Ok(ServerMsg::Welcome { .. }))),
        "{welcome:?}"
    );
    assert!(holds(id(&bob)));

    side.execute_batch(refuse).unwrap();
    let cy = Keypair::generate();
    let mut cy_link = handshake(addr, &key, &cy).await;
    cy_link.send(&open("Cy", Some(cy_invite))).await.unwrap();
    while !matches!(ann.next().await, ServerMsg::Joined(u) if u.id == id(&cy)) {}
    let stopped = running.stop().await;
    assert!(stopped.is_err_and(|e| e.to_string().contains("not saved")));
    assert!(!matches!(
        cy_link.recv::<ServerMsg>().await,
        Ok(ServerMsg::Welcome { .. })
    ));
}

/// While the disk refuses the membership, a member it holds still logs in,
/// as a login changes only their name and when they were last seen. One it
/// does not hold yet waits, on a second link too.
#[tokio::test]
async fn a_member_the_disk_holds_logs_in_while_it_refuses_writes() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    let (addr, key, admin, _running) = start_running(&["Lobby"], &db).await;
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let (bob_invite, cy_invite) = (ann.invite(false).await, ann.invite(false).await);
    let (bob, cy) = (Keypair::generate(), Keypair::generate());
    let bob_in = Session::log_in(addr, &key, &bob, &open("Bob", Some(bob_invite))).await;
    drop(bob_in.unwrap());
    let side = rusqlite::Connection::open(&db).unwrap();
    side.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON member
         BEGIN SELECT RAISE(ABORT, 'disk error'); END;",
    )
    .unwrap();

    let mut first = handshake(addr, &key, &cy).await;
    first.send(&open("Cy", Some(cy_invite))).await.unwrap();
    while !matches!(ann.next().await, ServerMsg::Joined(u) if u.id == id(&cy)) {}
    drop(first);
    let mut second = handshake(addr, &key, &cy).await;
    second.send(&open("Cy", None)).await.unwrap();

    let soon = Duration::from_secs(5);
    let bob_open = open("Bob", None);
    let back = Session::log_in(addr, &key, &bob, &bob_open);
    let back = timeout(soon, back).await.expect("Bob waits for the disk");
    assert!(back.unwrap().users.iter().any(|u| u.id == id(&bob)));
    let early = timeout(Duration::from_millis(1500), second.recv::<ServerMsg>()).await;
    assert!(early.is_err(), "{early:?}");
    side.execute_batch("DROP TRIGGER refuse").unwrap();
    let welcome = timeout(soon, second.recv::<ServerMsg>()).await;
    assert!(
        matches!(welcome, Ok(Ok(ServerMsg::Welcome { .. }))),
        "{welcome:?}"
    );
}

/// An admin hears an invite only once the disk keeps it, so a link they
/// pass on still works after the server restarts.
#[tokio::test]
async fn an_invite_is_answered_only_once_the_disk_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    let (addr, key, admin, _running) = start_running(&["Lobby"], &db).await;
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let side = rusqlite::Connection::open(&db).unwrap();
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON invite
         BEGIN SELECT RAISE(ABORT, 'disk error'); END;";
    side.execute_batch(refuse).unwrap();

    ann.send(ClientMsg::Invite {
        days: 1,
        admin: false,
    })
    .await;
    let early = timeout(Duration::from_millis(1500), ann.answer()).await;
    assert!(early.is_err(), "{early:?}");
    side.execute_batch("DROP TRIGGER refuse").unwrap();
    let answer = timeout(Duration::from_secs(5), ann.answer()).await;
    let Ok(ServerMsg::Invite { token, .. }) = answer else {
        panic!("{answer:?}");
    };
    let found = "SELECT count(*) FROM invite WHERE token = ?1";
    let kept: i64 = side.query_row(found, [token.0], |row| row.get(0)).unwrap();
    assert_eq!(kept, 1);
}

/// As many invites as a link reads in a second wait for a slow disk, and
/// each has its answer.
#[tokio::test]
async fn a_burst_of_invites_waits_for_the_disk_and_drops_no_one() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    let (addr, key, admin, _running) = start_running(&["Lobby"], &db).await;
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let side = rusqlite::Connection::open(&db).unwrap();
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON invite
         BEGIN SELECT RAISE(ABORT, 'disk error'); END;";
    side.execute_batch(refuse).unwrap();
    for _ in 0..RATE_BURST {
        ann.send(ClientMsg::Invite {
            days: 1,
            admin: false,
        })
        .await;
    }
    let early = timeout(Duration::from_millis(1500), ann.answer()).await;
    assert!(early.is_err(), "{early:?}");
    side.execute_batch("DROP TRIGGER refuse").unwrap();
    for _ in 0..RATE_BURST {
        let answer = timeout(Duration::from_secs(5), ann.answer()).await;
        assert!(matches!(answer, Ok(ServerMsg::Invite { .. })), "{answer:?}");
    }
}

/// One admin's invite that waits for the disk holds no one else's answer,
/// even once that admin has left.
#[tokio::test]
async fn an_invite_that_waits_for_the_disk_holds_no_other_answer() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    let (addr, key, admin, _running) = start_running(&["Lobby"], &db).await;
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let mut bob = Session::join(addr, &key, "Bob", ann.invite(false).await).await;
    let side = rusqlite::Connection::open(&db).unwrap();
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON invite
         BEGIN SELECT RAISE(ABORT, 'disk error'); END;";
    side.execute_batch(refuse).unwrap();

    let ask = |admin| ClientMsg::Invite { days: 1, admin };
    ann.send(ask(true)).await;
    bob.send(ask(true)).await;
    let soon = Duration::from_secs(1);
    let refused = ServerMsg::InviteDenied(Denied::NotAdmin);
    assert_eq!(timeout(soon, bob.answer()).await, Ok(refused.clone()));
    drop(ann);
    bob.send(ask(true)).await;
    assert_eq!(timeout(soon, bob.answer()).await, Ok(refused));
}

/// A member online uses an admin invite without logging in again: they
/// become an admin, everyone hears it, and the session goes on.
#[tokio::test]
async fn a_member_online_redeems_an_admin_invite() {
    let (addr, key, admin) = start().await;
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let mut bob = Session::join(addr, &key, "Bob", ann.invite(false).await).await;
    let soon = Duration::from_secs(5);
    let ask = ClientMsg::Invite {
        days: 1,
        admin: true,
    };
    bob.send(ask).await;
    let refused = ServerMsg::InviteDenied(Denied::NotAdmin);
    timeout(soon, bob.until(&refused)).await.unwrap();
    let promote = ann.invite(true).await;
    bob.send(ClientMsg::Redeem(promote)).await;
    let news = ServerMsg::Admin {
        id: bob.id,
        admin: true,
    };
    timeout(soon, bob.until(&news)).await.unwrap();
    timeout(soon, ann.until(&news)).await.unwrap();
    bob.send(ClientMsg::Ping).await;
    timeout(soon, bob.until(&ServerMsg::Pong)).await.unwrap();
    let cy = Session::log_in(addr, &key, &Keypair::generate(), &open("Cy", Some(promote))).await;
    assert_eq!(cy.err(), Some(CloseReason::BadInvite));
}

/// Each invite used in the session gets an answer, to its sender alone: it
/// was open, or it no longer is, spent and unknown alike. A client before
/// `REDEEMED_REV` gets none.
#[tokio::test]
async fn an_invite_used_in_the_session_is_answered() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let link = ann.invite(false).await;
        let spent = ann.invite(true).await;
        ann.send(ClientMsg::Redeem(spent)).await;
        let answer = |token, open| ServerMsg::Redeemed { token, open };
        assert_eq!(ann.answer().await, answer(spent, true), "already an admin");

        let mut bob = Session::join(addr, &key, "Bob", link).await;
        for (token, open) in [(link, true), (spent, false), (Token([9; 16]), false)] {
            bob.send(ClientMsg::Redeem(token)).await;
            assert_eq!(bob.answer().await, answer(token, open));
        }
        ann.send(ClientMsg::Ping).await;
        assert_eq!(ann.answer().await, ServerMsg::Pong, "Bob's answers");

        let cy = Keypair::generate();
        let hello = released(REDEEMED_REV - 1);
        let mut cy = Session::log_in_as(addr, &key, &cy, &open("Cy", Some(link)), hello)
            .await
            .unwrap();
        cy.send(ClientMsg::Redeem(spent)).await;
        cy.send(ClientMsg::Ping).await;
        assert_eq!(cy.answer().await, ServerMsg::Pong);
    })
    .await;
}

/// A member who logs in with an invite that is no longer open hears so.
/// One with an open invite does not, nor does an admin, a client before
/// `REDEEMED_REV`, or a stranger whom an open server lets in.
#[tokio::test]
async fn a_members_login_hears_that_its_invite_is_gone() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let link = ann.invite(false).await;
        ann.send(ClientMsg::SetOpen(true)).await;
        ann.send(ClientMsg::Ping).await;
        ann.until(&ServerMsg::Pong).await;
        let gone = Token([9; 16]);
        let first = async |me: &Keypair, token, hello| {
            let open = open("u", Some(token));
            let mut s = Session::log_in_as(addr, &key, me, &open, hello)
                .await
                .unwrap();
            s.send(ClientMsg::Ping).await;
            s.answer().await
        };
        let (bob, ours) = (Keypair::generate(), Hello::ours());
        assert_eq!(first(&bob, gone, ours).await, ServerMsg::Pong, "a stranger");
        let told = ServerMsg::Redeemed {
            token: gone,
            open: false,
        };
        assert_eq!(first(&bob, gone, ours).await, told);
        assert_eq!(first(&bob, link, ours).await, ServerMsg::Pong, "open");
        let old = released(REDEEMED_REV - 1);
        assert_eq!(first(&bob, gone, old).await, ServerMsg::Pong, "old client");
        let make = ClientMsg::SetAdmin {
            id: id(&bob),
            admin: true,
        };
        ann.send(make).await;
        ann.send(ClientMsg::Ping).await;
        ann.until(&ServerMsg::Pong).await;
        assert_eq!(first(&bob, gone, ours).await, ServerMsg::Pong, "an admin");
    })
    .await;
}

/// An admin's mute holds a member's voice whatever they report, through
/// their next login, until an admin lifts it. Voice that must arrive after
/// held voice shows that the relay dropped it, as in `channels.rs`.
#[tokio::test(start_paused = true)]
async fn an_admins_mute_holds_a_members_voice_until_an_admin_lifts_it() {
    held(async {
        let (addr, key, admin) = start().await;
        let bob = Keypair::generate();
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let invite = ann.invite(false).await;
        let mut bob_in = Session::log_in(addr, &key, &bob, &open("Bob", Some(invite)))
            .await
            .unwrap();
        let silence = |silenced| ClientMsg::Silence {
            id: id(&bob),
            silenced,
        };
        let news = |silenced| ServerMsg::Silenced {
            id: id(&bob),
            silenced,
        };

        bob_in.send(silence(false)).await;
        assert_eq!(bob_in.answer().await, ServerMsg::Denied(Denied::NotAdmin));
        ann.send(silence(true)).await;
        ann.until(&news(true)).await;
        bob_in.until(&news(true)).await;
        bob_in.voice.say("held").await;
        ann.voice.say("through").await;
        assert_eq!(bob_in.voice.hear().await, (ann.voice.id, "through".into()));

        drop(bob_in);
        ann.until(&ServerMsg::Left(id(&bob))).await;
        let mut bob_in = Session::log_in(addr, &key, &bob, &open("Bob", None))
            .await
            .unwrap();
        let me = bob_in.users.iter().find(|u| u.id == id(&bob)).unwrap();
        assert!(me.silenced, "the mute lasts across a login");
        bob_in.voice.say("still held").await;
        ann.send(ClientMsg::Members).await;
        let ServerMsg::Members(list) = ann.answer().await else {
            panic!("no Members")
        };
        assert!(list.iter().any(|m| m.id == id(&bob) && m.silenced));

        ann.send(silence(false)).await;
        bob_in.until(&news(false)).await;
        bob_in.voice.say("heard").await;
        assert_eq!(ann.voice.hear().await, (bob_in.voice.id, "heard".into()));
    })
    .await;
}

/// A kick ends a session but not the membership: the member comes back
/// without an invite.
#[tokio::test(start_paused = true)]
async fn a_kicked_member_leaves_the_call_and_comes_back_without_an_invite() {
    held(async {
        let (addr, key, admin) = start().await;
        let bob = Keypair::generate();
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let invite = ann.invite(false).await;
        let mut bob_in = Session::log_in(addr, &key, &bob, &open("Bob", Some(invite)))
            .await
            .unwrap();

        bob_in.send(ClientMsg::Kick(ann.id)).await;
        assert_eq!(bob_in.answer().await, ServerMsg::Denied(Denied::NotAdmin));
        ann.send(ClientMsg::Kick(ann.id)).await;
        ann.until(&ServerMsg::Denied(Denied::Yourself)).await;
        ann.send(ClientMsg::Kick(id(&bob))).await;
        assert_eq!(bob_in.closed().await, CloseReason::Kicked);
        ann.until(&ServerMsg::Left(id(&bob))).await;
        ann.send(ClientMsg::Kick(id(&bob))).await;
        ann.until(&ServerMsg::Denied(Denied::NotOnline)).await;

        let back = Session::log_in(addr, &key, &bob, &open("Bob", None)).await;
        assert!(back.is_ok(), "still a member");
    })
    .await;
}

/// A member lists and revokes their own link, an admin every invite, and
/// a revoked invite stays revoked across a restart. After a revoke, a
/// copy gives a new link.
#[tokio::test]
async fn members_list_and_revoke_invites_and_a_revoked_one_stays_revoked() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    let (addr, key, admin, running) = start_running(&["Lobby"], &db).await;
    let soon = Duration::from_secs(5);
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let ann_link = ann.invite(false).await;
    let mut bob = Session::join(addr, &key, "Bob", ann_link).await;
    let anns = ann.invite(true).await;
    let bobs = bob.invite(false).await;
    assert_eq!(bob.invite(false).await, bobs, "Bob's one link");
    let listed = async |s: &mut Session, msg| {
        s.send(msg).await;
        loop {
            if let ServerMsg::Invites(list) = timeout(soon, s.next()).await.unwrap() {
                let mut tokens: Vec<_> = list.iter().map(|i| (i.token, i.by, i.admin)).collect();
                tokens.sort_by_key(|(t, ..)| t.0);
                return tokens;
            }
        }
    };
    let sorted = |mut v: Vec<(Token, Option<UserId>, bool)>| {
        v.sort_by_key(|(t, ..)| t.0);
        v
    };
    let bob_id = Some(bob.id);
    let own = vec![(bobs, bob_id, false)];
    assert_eq!(listed(&mut bob, ClientMsg::Invites).await, own);
    let anns = vec![(ann_link, Some(ann.id), false), (anns, Some(ann.id), true)];
    let everyone = sorted([own.clone(), anns.clone()].concat());
    assert_eq!(listed(&mut ann, ClientMsg::Invites).await, everyone);
    assert_eq!(
        listed(&mut bob, ClientMsg::Revoke(anns[1].0)).await,
        own,
        "not Bob's to revoke"
    );
    assert_eq!(listed(&mut bob, ClientMsg::Revoke(bobs)).await, []);
    assert_eq!(
        listed(&mut ann, ClientMsg::Revoke(bobs)).await,
        sorted(anns)
    );
    let kept = bob.invite(false).await;
    assert_ne!(kept, bobs, "a new link");
    drop((ann, bob));
    running.stop().await.unwrap();

    let (addr, key) = serve(bind(&["Lobby"], &db).await);
    let cy = Session::log_in(addr, &key, &Keypair::generate(), &open("Cy", Some(bobs))).await;
    assert_eq!(cy.err(), Some(CloseReason::BadInvite));
    Session::join(addr, &key, "Dan", kept).await;
}
