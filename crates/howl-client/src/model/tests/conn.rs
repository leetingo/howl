use super::*;

#[test]
fn a_lost_link_retries_with_growing_waits_and_comes_back_where_it_was() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    t.act(Action::SetMuted(true));
    t.act(Action::Join {
        server: A,
        channel: ChannelId(2),
    });
    let mut link = link;
    for (failures, base) in [(1, 500), (2, 1_000), (3, 2_000)] {
        let lost = now_ms();
        t.event(A, link, LinkEvent::Lost(Failure::Dropped));
        let Status::Retrying {
            attempt,
            retry_at_ms,
            error,
        } = t.server(A).status
        else {
            panic!("not retrying")
        };
        assert_eq!((attempt, error), (failures, Failure::Dropped));
        let wait = retry_at_ms - lost;
        // The clock may tick between the two readings.
        assert!(
            (base * 8 / 10..=base * 12 / 10 + 5).contains(&wait),
            "{wait}"
        );
        assert!(t.server(A).room.is_some(), "the room stays while retrying");
        let until = t.retry_until(A);
        let wait = until - t.now;
        assert_eq!(t.pass(wait - Duration::from_millis(1)), []);
        let out = t.pass(Duration::from_millis(1));
        link = T::dialed(&out, A);
        let channel = out.iter().find_map(|o| match o {
            Out::Dial { channel, .. } => Some(*channel),
            _ => None,
        });
        assert_eq!(channel, Some(Some(ChannelId(2))), "where the user was");
        assert_eq!(t.server(A).status, Status::Connecting { attempt });
    }
    let welcome = welcome(vec!["Lobby".into(), "Side".into()], vec![]);
    let out = t.event(A, link, welcome);
    // The device stayed open through the retries.
    assert_eq!(
        out,
        [
            Out::Send(A, ClientMsg::Extensions),
            set_state(A, true, false),
            Out::Send(A, ClientMsg::Move(ChannelId(2))),
        ]
    );
    assert_eq!(t.server(A).status, Status::Online);
}

/// A login to a server of wire revision 5 lands where the user was, so
/// the client sends no move to get there.
#[test]
fn a_login_that_lands_where_the_user_was_sends_no_move() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.act(Action::Join {
        server: A,
        channel: SIDE,
    });
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.retry(A), A);
    let LinkEvent::Welcome {
        mut users,
        server,
        version,
        rev,
    } = welcome(vec!["Lobby".into(), "Side".into()], vec![])
    else {
        unreachable!()
    };
    users.last_mut().unwrap().channel = SIDE;
    let welcome = LinkEvent::Welcome {
        users,
        server,
        version,
        rev,
    };
    let out = t.event(A, link, welcome);
    assert_eq!(moves(&out), []);
    let room = t.room(A);
    let me = room.members.iter().find(|m| m.id == room.me).unwrap();
    assert_eq!(me.channel, SIDE);
}

/// The wait in ms before each retry, by failures in a row; the last repeats.
const WAITS: [u64; 7] = [500, 1_000, 2_000, 4_000, 8_000, 15_000, 30_000];

fn failures(t: &mut T) -> u32 {
    match t.server(A).status {
        Status::Retrying { attempt, .. } | Status::Connecting { attempt } => attempt,
        other => panic!("{other:?}"),
    }
}

/// Drops A's link now and checks the wait before its retry: within 20 %
/// of `base`, and never past the cap.
fn drop_waits(t: &mut T, link: u64, base: u64) -> Duration {
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let wait = t.retry_until(A) - t.now;
    let ms = wait.as_millis() as u64;
    assert!(
        (base * 8 / 10..=(base * 12 / 10).min(30_000)).contains(&ms),
        "{ms} for {base}"
    );
    wait
}

fn dials(out: &[Out]) -> bool {
    out.iter().any(|o| matches!(o, Out::Dial { .. }))
}

/// A server that lets the user in and drops the link at once, as one on
/// another wire, one that kicks, or one in a crash loop, gets the same
/// growing waits as one that never answers.
#[test]
fn a_server_that_drops_each_link_at_once_gets_growing_waits() {
    let mut t = T::new();
    let mut link = t.online(A, vec![]);
    for (n, base) in (1..).zip(WAITS.into_iter().chain([30_000, 30_000])) {
        let wait = drop_waits(&mut t, link, base);
        assert_eq!(failures(&mut t), n);
        link = T::dialed(&t.pass(wait), A);
        t.welcome(A, link, &["Lobby"]);
    }
}

/// A link that held as long as the longest wait has worked: its drop
/// starts the count again. One that held less counts on.
#[test]
fn a_link_that_held_30_s_starts_the_count_again() {
    let mut t = T::new();
    let mut link = t.online(A, vec![]);
    for base in [500, 1_000, 2_000] {
        let wait = drop_waits(&mut t, link, base);
        link = T::dialed(&t.pass(wait), A);
        t.welcome(A, link, &["Lobby"]);
    }
    t.pass(Duration::from_secs(30) - Duration::from_millis(1));
    let wait = drop_waits(&mut t, link, 4_000);
    assert_eq!(failures(&mut t), 4);
    link = T::dialed(&t.pass(wait), A);
    t.welcome(A, link, &["Lobby"]);
    t.pass(Duration::from_secs(30));
    drop_waits(&mut t, link, 500);
    assert_eq!(failures(&mut t), 1);
}

/// A network that keeps changing, as Windows reports for each interface
/// and a phone for each return to the front, cuts one wait short; the
/// next cut waits until a wait runs its course. A dial on its way is not
/// restarted again either.
#[test]
fn network_changes_dial_no_faster_than_the_waits() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.act(Action::NetworkChanged), A);
    assert!(!dials(&t.act(Action::NetworkChanged)), "a dial again");
    // Let in and dropped at once.
    t.welcome(A, link, &["Lobby"]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(failures(&mut t), 2);
    for _ in 0..5 {
        assert!(!dials(&t.act(Action::NetworkChanged)), "a second cut");
    }
    let wait = t.retry_until(A) - t.now;
    let link = T::dialed(&t.pass(wait), A);
    t.event(A, link, LinkEvent::Lost(Failure::Unreachable));
    assert_eq!(failures(&mut t), 3);
    T::dialed(&t.act(Action::NetworkChanged), A);
    assert_eq!(failures(&mut t), 3, "a cut is no failure");
}

/// The user's try now dials at once, even past the network's cut, and
/// the count goes on.
#[test]
fn the_users_try_now_dials_at_once_and_counts_on() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.act(Action::NetworkChanged), A);
    t.welcome(A, link, &["Lobby"]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert!(!dials(&t.act(Action::NetworkChanged)));
    let link = T::dialed(&t.act(Action::Connect(A)), A);
    assert_eq!(t.server(A).status, Status::Connecting { attempt: 2 });
    t.welcome(A, link, &["Lobby"]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(failures(&mut t), 3);
}

#[test]
fn the_wait_stops_growing_at_30_s_and_still_spreads_there() {
    let waits: Vec<_> = (0..200).map(|n| backoff(7 + n % 3 * 50)).collect();
    let cap = Duration::from_secs(30);
    assert!(waits.iter().all(|w| (cap * 4 / 5..=cap).contains(w)));
    let at_cap = waits.iter().filter(|w| **w == cap).count();
    assert!(at_cap < 10, "{at_cap} of 200 waits are exactly 30 s");
}

#[test]
fn the_waits_spread_so_clients_do_not_all_return_at_once() {
    let waits: std::collections::HashSet<_> = (0..20).map(|_| backoff(3)).collect();
    assert!(waits.len() > 1);
}

#[test]
fn a_refusal_is_not_retried_and_other_closes_are() {
    for (reason, refused) in [
        (CloseReason::Replaced, Some(Refusal::Replaced)),
        (CloseReason::BadName, Some(Refusal::BadName)),
        (CloseReason::Full, Some(Refusal::Full)),
        (CloseReason::NotMember, Some(Refusal::NotMember)),
        (CloseReason::BadInvite, Some(Refusal::BadInvite)),
        (CloseReason::Removed, Some(Refusal::Removed)),
        (CloseReason::Kicked, Some(Refusal::Kicked)),
        (CloseReason::TooSlow, None),
        (CloseReason::BadMessage, None),
    ] {
        let mut t = T::new();
        let link = t.online(A, vec![]);
        let out = t.event(A, link, LinkEvent::Closed(reason));
        assert!(out.contains(&Out::Hang(A)));
        match refused {
            Some(r) => {
                assert_eq!(t.server(A).status, Status::Refused(r));
                assert_eq!(t.m.deadline(), None);
            }
            None => assert!(matches!(t.server(A).status, Status::Retrying { .. })),
        }
    }
}

/// A network change breaks no session: each one online is only asked
/// whether it still works.
#[test]
fn a_network_change_checks_the_links_online() {
    let mut t = T::new();
    t.online(A, vec![]);
    assert_eq!(t.act(Action::NetworkChanged), [Out::Check(A)]);
    assert_eq!(t.server(A).status, Status::Online);
    t.online(B, vec![]);
    let both = [Out::Check(A), Out::Check(B)];
    assert_eq!(t.act(Action::NetworkChanged), both);
}

#[test]
fn a_network_change_retries_at_once() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.act(Action::NetworkChanged);
    let again = T::dialed(&out, A);
    assert_ne!(again, link);
    assert_eq!(t.server(A).status, Status::Connecting { attempt: 1 });
}

/// A try now while waiting is a retry, not a first connection: the count
/// of failures goes on, and so do the growing waits.
#[test]
fn a_try_now_after_a_failed_first_connection_counts_on() {
    let mut t = T::new();
    let link = T::dialed(&t.act(Action::Connect(A)), A);
    t.event(A, link, LinkEvent::Lost(Failure::Unreachable));
    let link = T::dialed(&t.act(Action::Connect(A)), A);
    assert_eq!(t.server(A).status, Status::Connecting { attempt: 1 });
    t.event(A, link, LinkEvent::Lost(Failure::Unreachable));
    let Status::Retrying { attempt: 2, .. } = t.server(A).status else {
        panic!("{:?}", t.server(A).status)
    };
}

#[test]
fn events_from_an_old_link_change_nothing() {
    let mut t = T::new();
    let old = t.online(A, vec![]);
    t.event(A, old, LinkEvent::Lost(Failure::Dropped));
    let new = T::dialed(&t.act(Action::NetworkChanged), A);
    assert_eq!(t.event(A, old, LinkEvent::Lost(Failure::Dropped)), []);
    assert_eq!(t.msg(A, old, ServerMsg::Joined(user(2, 1))), []);
    assert_eq!(t.server(A).status, Status::Connecting { attempt: 1 });
    assert!(new > old);
}

/// The servers the core kept connected connect again at the next start;
/// one the user disconnected or that refused the user does not.
#[test]
fn the_servers_connected_at_the_end_connect_at_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    t.online(A, vec![]);
    let b = t.online(B, vec![]);
    t.event(B, b, LinkEvent::Closed(CloseReason::Replaced));
    drop(t);
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let status = |t: &mut T, key| t.server(key).status;
    assert_eq!(status(&mut t, A), Status::Connecting { attempt: 0 });
    assert_eq!(status(&mut t, B), Status::Off);
    t.act(Action::Disconnect(A));
    drop(t);
    let mut t = T::with(Store::open(&path, ME).unwrap());
    assert_eq!(t.server(A).status, Status::Off);
}

/// A server refused for its version, or for this build's, connects again at
/// the next start: an update of either side mends it, and this one's ends
/// with a start. Not once the user disconnected it.
#[test]
fn a_server_out_of_the_window_connects_at_the_next_start() {
    for out in out_of_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("howl.db");
        let start = || T::with(Store::open(&path, ME).unwrap());
        let mut t = start();
        let link = T::dialed(&t.act(Action::Connect(A)), A);
        t.event(A, link, LinkEvent::Window(out));
        assert!(matches!(t.server(A).status, Status::Refused(_)));
        drop(t);
        let mut t = start();
        assert_eq!(t.server(A).status, Status::Connecting { attempt: 0 });
        let link = t.link(A);
        t.event(A, link, LinkEvent::Window(out));
        t.act(Action::Disconnect(A));
        drop(t);
        assert_eq!(start().server(A).status, Status::Off);
    }
}

/// A change of network also restarts a dial that may hang on the old one.
#[test]
fn a_network_change_redials_a_server_still_dialing() {
    let mut t = T::new();
    let first = T::dialed(&t.act(Action::Connect(A)), A);
    let again = T::dialed(&t.act(Action::NetworkChanged), A);
    assert_ne!(again, first);
}

/// The user's own end of an online session says goodbye, so the server
/// ends their share for good: a disconnect, or removing the server. A
/// link that drops, or one still dialing, ends without a word.
#[test]
fn only_the_users_own_end_of_a_session_says_bye() {
    let mut t = T::new();
    t.online(A, vec![]);
    let out = t.act(Action::Disconnect(A));
    assert!(out.contains(&Out::Bye(A)) && !out.contains(&Out::Hang(A)));

    let link = t.online(A, vec![]);
    let out = t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert!(out.contains(&Out::Hang(A)) && !out.contains(&Out::Bye(A)));
    let out = t.act(Action::Disconnect(A));
    assert!(out.contains(&Out::Hang(A)) && !out.contains(&Out::Bye(A)));

    t.online(A, vec![]);
    let out = t.act(Action::RemoveServer(A));
    assert!(out.contains(&Out::Bye(A)) && !out.contains(&Out::Hang(A)));
}

/// A new address for a server still dialing its old one is dialed at once,
/// as the old one may never answer. The same one leaves the dial alone.
#[test]
fn a_new_address_is_dialed_at_once_while_the_old_one_hangs() {
    let mut t = T::new();
    let at = |addr: &str| Action::AddServer {
        key: A,
        addr: addr.into(),
        invite: None,
        channel: None,
    };
    t.act(at("old.example:7878"));
    T::dialed(&t.act(Action::Connect(A)), A);
    t.act(at("old.example:7878"));
    assert!(!dials(&t.act(Action::Connect(A))), "the same address");
    t.act(at("new.example:7878"));
    let out = t.act(Action::Connect(A));
    let to = out.iter().find_map(|o| match o {
        Out::Dial { addr, .. } => Some(addr.as_str()),
        _ => None,
    });
    assert_eq!(to, Some("new.example:7878"));
}

fn invited(token: u8) -> Action {
    Action::AddServer {
        key: A,
        addr: "10:1".into(),
        invite: Some(Token([token; 16])),
        channel: None,
    }
}

fn dial_invite(out: &[Out]) -> Option<Token> {
    (out.iter())
        .find_map(|o| match o {
            Out::Dial { invite, .. } => Some(*invite),
            _ => None,
        })
        .expect("a dial")
}

/// The invite goes with every login, retries and restarts included, until
/// the server lets the user in; then it has done its work.
#[test]
fn an_invite_goes_with_each_dial_until_the_server_lets_the_user_in() {
    let mut t = T::new();
    t.act(invited(5));
    let out = t.act(Action::Connect(A));
    assert_eq!(dial_invite(&out), Some(Token([5; 16])));
    t.event(A, T::dialed(&out, A), LinkEvent::Lost(Failure::Unreachable));
    let out = t.act(Action::Connect(A));
    assert_eq!(dial_invite(&out), Some(Token([5; 16])));
    // A link without one keeps the one saved.
    t.act(Action::AddServer {
        key: A,
        addr: "10:1".into(),
        invite: None,
        channel: None,
    });
    // The next start dials A again, as it was connecting.
    let mut restarted = Model::new(
        ME,
        t.store.load(ME).unwrap(),
        Cache::empty("/images".into()),
    );
    assert_eq!(dial_invite(&restarted.take_out()), Some(Token([5; 16])));

    let link = T::dialed(&out, A);
    t.event(A, link, welcome(vec!["Lobby".into()], vec![]));
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(dial_invite(&t.act(Action::Connect(A))), None);
    let kept = Store::load(&t.store, ME).unwrap().servers;
    assert_eq!(kept.iter().find(|s| s.key == A).unwrap().invite, None);
}

/// An online member who pastes a link for the same server does not redial
/// or drop voice: the session uses its invite, which may make them an
/// admin; if the link names a channel, they move there directly. The
/// token stays until the answer.
#[test]
fn pasting_a_link_for_an_online_server_does_not_redial() {
    let mut t = T::new();
    let out = t.act(Action::Connect(A));
    let link = T::dialed(&out, A);
    t.welcome(A, link, &["Lobby", "Side"]);
    assert_eq!(t.act(Action::Connect(A)), []);
    let out = t.act(Action::AddServer {
        key: A,
        addr: "10:1".into(),
        invite: Some(Token([9; 16])),
        channel: Some("Side".into()),
    });
    assert!(!out.contains(&Out::Hang(A)));
    assert!(
        out.contains(&Out::Send(A, ClientMsg::Redeem(Token([9; 16])))),
        "{out:?}"
    );
    assert!(
        out.contains(&Out::Send(A, ClientMsg::Move(ChannelId(2)))),
        "{out:?}"
    );
    assert_eq!(t.act(Action::Connect(A)), [], "no redial while online");
    let kept = |t: &T| Store::load(&t.store, ME).unwrap().servers[0].invite;
    assert_eq!(kept(&t), Some(Token([9; 16])), "no answer yet");
    let admin = |id| ServerMsg::Admin { id, admin: true };
    t.msg(A, link, admin(UserId([2; 32])));
    assert_eq!(kept(&t), Some(Token([9; 16])), "another's promotion");
    t.msg(A, link, admin(ME));
    assert_eq!(kept(&t), Some(Token([9; 16])), "of another invite, maybe");
    t.msg(A, link, redeemed(9, true));
    assert_eq!(kept(&t), None);
}

/// An invite opened on a session whose link died unnoticed is not lost:
/// the `Redeem` goes nowhere, so the next login carries the token, and
/// that login uses it.
#[test]
fn an_invite_opened_on_a_dead_link_goes_with_the_next_login() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let out = t.act(invited(7));
    assert!(
        out.contains(&Out::Send(A, ClientMsg::Redeem(Token([7; 16])))),
        "{out:?}"
    );
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.act(Action::Connect(A));
    assert_eq!(dial_invite(&out), Some(Token([7; 16])));
    let link = T::dialed(&out, A);
    let out = t.welcome(A, link, &["Lobby"]);
    assert!(
        !out.iter()
            .any(|o| matches!(o, Out::Send(_, ClientMsg::Redeem(_)))),
        "{out:?}"
    );
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.act(Action::Connect(A));
    assert_eq!(dial_invite(&out), None, "the login used it");
}

/// A token saved after a dial started, which that dial's Welcome did not
/// use, is used in the session, so a later Connect needs no redial. It
/// stays for the next login, as the session may not answer.
#[test]
fn a_token_saved_while_dialing_is_used_in_the_session() {
    let mut t = T::new();
    // Dial 1 starts with no invite.
    let dial1 = T::dialed(&t.act(Action::Connect(A)), A);
    // Before Connect runs for the new invite, AddServer saves token 8.
    t.act(invited(8));
    // Dial 1 finishes and sends Welcome.
    let out = t.welcome(A, dial1, &["Lobby"]);
    assert!(
        out.contains(&Out::Send(A, ClientMsg::Redeem(Token([8; 16])))),
        "{out:?}"
    );
    let kept = Store::load(&t.store, ME).unwrap().servers;
    assert_eq!(
        kept.iter().find(|s| s.key == A).unwrap().invite,
        Some(Token([8; 16]))
    );
    assert_eq!(t.act(Action::Connect(A)), []);
    // The token a dial carried is not sent again.
    t.act(Action::Disconnect(A));
    t.act(invited(5));
    let dial2 = T::dialed(&t.act(Action::Connect(A)), A);
    let out = t.welcome(A, dial2, &["Lobby"]);
    assert!(
        !out.iter()
            .any(|o| matches!(o, Out::Send(_, ClientMsg::Redeem(_)))),
        "{out:?}"
    );
}

fn redeemed(token: u8, open: bool) -> ServerMsg {
    ServerMsg::Redeemed {
        token: Token([token; 16]),
        open,
    }
}

fn saved_invite(t: &T) -> Option<Token> {
    let servers = Store::load(&t.store, ME).unwrap().servers;
    servers.iter().find(|s| s.key == A).unwrap().invite
}

/// The answer to an invite opened in the session ends it: the next login
/// carries none, so the word that it is gone comes once. An invite that
/// was open makes no notice, and an answer to another leaves it saved.
#[test]
fn an_invite_that_is_gone_is_told_once_and_forgotten() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.act(invited(8));
    t.act(invited(9));
    let admin = ServerMsg::Admin {
        id: ME,
        admin: true,
    };
    t.msg(A, link, admin);
    t.msg(A, link, redeemed(8, true));
    assert_eq!(saved_invite(&t), Some(Token([9; 16])), "no answer yet");
    assert_eq!(t.room(A).notice, None, "it was open");
    t.msg(A, link, redeemed(9, false));
    assert_eq!(t.room(A).notice.unwrap().kind, NoticeKind::InviteGone);
    assert_eq!(saved_invite(&t), None);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.act(Action::Connect(A));
    assert_eq!(dial_invite(&out), None);

    t.welcome(A, T::dialed(&out, A), &["Lobby"]);
    t.act(invited(7));
    let link = t.link(A);
    t.msg(A, link, redeemed(7, true));
    assert_eq!(saved_invite(&t), None, "an open one did its work too");
}

/// A login with an invite that is gone says so in the room it opens.
#[test]
fn a_login_with_an_invite_that_is_gone_says_so() {
    let mut t = T::new();
    t.act(invited(5));
    let link = T::dialed(&t.act(Action::Connect(A)), A);
    t.welcome(A, link, &["Lobby"]);
    t.msg(A, link, redeemed(5, false));
    assert_eq!(t.room(A).notice.unwrap().kind, NoticeKind::InviteGone);
    assert_eq!(saved_invite(&t), None);
}

/// A server before `REDEEMED_REV` answers only with a promotion, which ends
/// the invite. Else it goes with the next login, which ends it.
#[test]
fn an_older_server_leaves_an_opened_invite_to_the_next_login() {
    let rev = howl_proto::REDEEMED_REV - 1;
    let mut t = T::new();
    let link = t.online_at(A, vec![], rev);
    t.act(invited(9));
    assert_eq!(t.room(A).notice, None);
    assert_eq!(saved_invite(&t), Some(Token([9; 16])));
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.act(Action::Connect(A));
    assert_eq!(dial_invite(&out), Some(Token([9; 16])));
    let link = T::dialed(&out, A);
    t.welcome_at(A, link, &["Lobby"], rev);
    assert_eq!(saved_invite(&t), None);
    t.act(invited(8));
    assert_eq!(saved_invite(&t), Some(Token([8; 16])));
    let admin = ServerMsg::Admin {
        id: ME,
        admin: true,
    };
    t.msg(A, link, admin);
    assert_eq!(saved_invite(&t), None);
}

/// A link that met another key is refused and not dialed again.
#[test]
fn a_changed_server_key_ends_the_retries() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.pass(Duration::from_secs(60));
    let link = T::dialed(&out, A);
    t.event(A, link, LinkEvent::KeyChanged);
    let refused = Status::Refused(Refusal::KeyChanged);
    assert_eq!(t.server(A).status, refused);
    let out = t.pass(Duration::from_secs(3600));
    assert!(!out.iter().any(|o| matches!(o, Out::Dial { .. })));
}

fn version(minor: u16) -> Version {
    Version {
        major: 0,
        minor,
        patch: 0,
    }
}

/// This build too old for a server, then a server too old for it.
fn out_of_window() -> [OutOfWindow; 2] {
    let peer = howl_proto::Hello {
        rev: 9,
        min_rev: 8,
        version: version(9),
        min_version: version(7),
    };
    [
        OutOfWindow::WeAreTooOld { peer },
        OutOfWindow::PeerTooOld { peer },
    ]
}

/// A server that shares no wire revision with this build refuses it for
/// good: only an update of one side gets past it. The refusal names the
/// version that would.
#[test]
fn a_server_out_of_the_window_ends_the_retries_and_names_the_version() {
    let refusals = [
        Refusal::ClientTooOld { need: version(7) },
        Refusal::ServerTooOld { server: version(9) },
    ];
    for (out, refusal) in out_of_window().into_iter().zip(refusals) {
        let mut t = T::new();
        let link = t.online(A, vec![]);
        t.event(A, link, LinkEvent::Lost(Failure::Dropped));
        let link = T::dialed(&t.pass(Duration::from_secs(60)), A);
        t.event(A, link, LinkEvent::Window(out));
        assert_eq!(t.server(A).status, Status::Refused(refusal));
        let out = t.pass(Duration::from_secs(3600));
        assert!(!out.iter().any(|o| matches!(o, Out::Dial { .. })));
    }
}

/// A server refused for its version connects by itself once an update
/// mends that, and a user who had left its voice stays out of it.
#[test]
fn a_server_out_of_the_window_comes_back_without_the_voice_the_user_left() {
    for left in [false, true] {
        for out in out_of_window() {
            let mut t = T::new();
            let link = t.online(A, vec![]);
            if left {
                t.act(Action::LeaveVoice(A));
            }
            t.event(A, link, LinkEvent::Lost(Failure::Dropped));
            let link = T::dialed(&t.pass(Duration::from_secs(60)), A);
            t.event(A, link, LinkEvent::Window(out));
            let saved = t.m.servers[0].saved.clone();
            assert_eq!((saved.connect, saved.voice), (true, !left));
        }
    }
}

/// A dropped link forgets each voice of the room, then the watched
/// share's sound, then hangs up.
#[test]
fn a_drop_forgets_the_voices_and_the_share_sound_before_it_hangs_up() {
    let mut t = T::new();
    let (two, three) = (user(2, 1), user(3, 1));
    let link = t.online(A, vec![two.clone(), three]);
    t.msg(A, link, started(two.id));
    t.act(Action::Watch {
        server: A,
        share: Some(lobby_share(two.id).id),
    });
    t.event(A, link, watching(Some(two.id)));
    let voice = |t: &T, n| t.m.speaker(A, link, VoiceId(n)).unwrap();
    let (s2, s3) = (voice(&t, 2), voice(&t, 3));
    let sound = t.m.share_speaker(A, link).unwrap();
    let out = t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(
        out,
        [
            Out::Forget(s2),
            Out::Forget(s3),
            Out::Forget(sound),
            Out::Hang(A),
            Out::Mic(false),
        ]
    );
}

/// A link that dials again after a drop keeps the old room on screen, and
/// that room takes no message: only a welcomed session has a room the
/// server speaks of.
#[test]
fn a_redial_before_its_welcome_leaves_the_old_room_as_it_was() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let until = t.retry_until(A);
    let again = T::dialed(&t.pass(until - t.now), A);
    let before = t.room(A);
    t.msg(A, again, ServerMsg::Joined(user(3, 1)));
    t.msg(A, again, ServerMsg::Left(UserId([2; 32])));
    t.event(A, again, LinkEvent::Rtt(Duration::from_millis(5)));
    assert_eq!(t.room(A), before);
}

/// Another identity ends each session as a leave does and dials it again
/// as the new user, who comes back where the old one was. A server that
/// refused the old user dials too; one the user left stays off.
#[test]
fn another_identity_dials_each_server_again_as_it() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    t.act(Action::Join {
        server: A,
        channel: SIDE,
    });
    let b = t.online(B, vec![]);
    t.event(B, b, LinkEvent::Closed(CloseReason::Replaced));
    t.m.set_me(OTHER);
    let out = t.step();
    assert!(out.contains(&Out::Bye(A)), "{out:?}");
    let again = T::dialed(&out, A);
    assert_ne!(again, link);
    T::dialed(&out, B);
    assert_eq!(t.settings().me, OTHER);
    assert!(t.server(A).room.is_none(), "the old user's room is gone");
    assert_eq!(t.server(A).color, None, "the old user's color there");

    let LinkEvent::Welcome {
        mut users,
        server,
        version,
        rev,
    } = welcome(vec!["Lobby".into(), "Side".into()], vec![user(2, 1)])
    else {
        unreachable!()
    };
    users.last_mut().unwrap().id = OTHER;
    let out = t.event(
        A,
        again,
        LinkEvent::Welcome {
            users,
            server,
            version,
            rev,
        },
    );
    assert!(
        out.contains(&Out::Send(A, ClientMsg::Move(SIDE))),
        "{out:?}"
    );
    assert_eq!(t.room(A).me, OTHER);

    t.act(Action::Disconnect(B));
    t.m.set_me(ME);
    let out = t.step();
    assert!(!out.iter().any(|o| matches!(o, Out::Dial { server: B, .. })));
    T::dialed(&out, A);
}
