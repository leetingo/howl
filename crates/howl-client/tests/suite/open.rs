//! Servers added by address alone, which the client trusts on first use,
//! and bans, against real servers in this process.

use std::net::TcpListener;
use std::time::Duration;

use crate::common::{TestServer, User};
use howl_client::{
    Action, AdminChange, BanTarget, Denied, Failure, NoticeKind, Refusal, Status, UserId,
};

/// A server whose admin `Ann` opened it, so anyone with the address joins.
fn opened(dir: &std::path::Path) -> (TestServer, User) {
    let server = TestServer::members_only(&["Lobby"]);
    let key = server.key();
    let mut ann = User::start(dir, "Ann", &[]);
    ann.act(server.add_with(server.admin));
    ann.connect(key);
    assert!(!ann.room(key).unwrap().open, "closed at first");
    let change = AdminChange::Open(true);
    ann.act(Action::Admin {
        server: key,
        change,
    });
    ann.until("opened", |u| u.room(key).is_some_and(|r| r.open));
    (server, ann)
}

fn add(user: &User, server: &TestServer, request: u64) {
    user.act(Action::AddAddress {
        addr: server.addr.to_string(),
        channel: None,
        name: None,
        request,
    });
}

#[test]
fn an_address_alone_joins_an_open_server_and_pins_its_key() {
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut server, _ann) = opened(d1.path());
    let key = server.key();
    let mut bob = User::start(d2.path(), "Bob", &[]);
    add(&bob, &server, 1);
    bob.until("added", |u| u.added.get(&1) == Some(&Ok(key)));
    bob.until("online", |u| u.online(key));
    assert_eq!(bob.server(key).unwrap().addr, server.addr.to_string());

    // A member now, back after the server comes back.
    server.stop();
    server.run();
    bob.until("online again", |u| u.online(key));

    // Another key at the address is refused for good.
    server.rekey();
    let changed = Status::Refused(Refusal::KeyChanged);
    bob.until("refused", |u| u.status(key) == Some(&changed));
    let stays = |u: &User| u.status(key) == Some(&changed);
    bob.stays("refused", Duration::from_secs(1), stays);
    assert_eq!(bob.servers.len(), 1);
}

#[test]
fn a_closed_server_takes_the_address_but_not_a_stranger() {
    let server = TestServer::members_only(&["Lobby"]);
    let key = server.key();
    let dir = tempfile::tempdir().unwrap();
    let mut bob = User::start(dir.path(), "Bob", &[]);
    add(&bob, &server, 1);
    bob.until("added", |u| u.added.get(&1) == Some(&Ok(key)));
    let refused = Status::Refused(Refusal::NotMember);
    bob.until("refused", |u| u.status(key) == Some(&refused));
}

#[test]
fn an_address_not_reached_saves_no_server() {
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = free.local_addr().unwrap().to_string();
    drop(free);
    let dir = tempfile::tempdir().unwrap();
    let mut bob = User::start(dir.path(), "Bob", &[]);
    for (request, addr) in [(1, addr.as_str()), (2, "no port"), (3, "example.com:0")] {
        let addr = addr.to_owned();
        bob.act(Action::AddAddress {
            addr,
            channel: None,
            name: None,
            request,
        });
    }
    bob.until("answered", |u| u.added.len() == 3);
    for request in 1..=3 {
        assert_eq!(bob.added[&request], Err(Failure::Unreachable), "{request}");
    }
    assert!(bob.servers.is_empty());
}

#[test]
fn a_banned_member_is_refused_until_an_unban() {
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (server, mut ann) = opened(d1.path());
    let key = server.key();
    let mut bob = User::start(d2.path(), "Bob", &[]);
    add(&bob, &server, 1);
    bob.until("online", |u| u.online(key));
    let user = bob.me();

    let ban = AdminChange::Ban { user, ip: false };
    ann.act(Action::Admin {
        server: key,
        change: ban,
    });
    let banned = Status::Refused(Refusal::Banned);
    bob.until("banned", |u| u.status(key) == Some(&banned));
    let target = BanTarget::User(user);
    let listed = |u: &User, want: &[(BanTarget, &str)]| {
        let bans = u.bans.as_deref().unwrap_or_default();
        let got: Vec<_> = bans.iter().map(|b| (b.target, b.name.as_str())).collect();
        got == want
    };
    ann.until("listed", |u| listed(u, &[(target, "Bob")]));
    ann.bans = None;
    ann.act(Action::ListBans(key));
    ann.until("listed again", |u| listed(u, &[(target, "Bob")]));

    let unban = AdminChange::Unban(target);
    ann.act(Action::Admin {
        server: key,
        change: unban,
    });
    ann.until("unbanned", |u| listed(u, &[]));
    bob.connect(key);
}

#[test]
fn a_member_who_is_not_an_admin_lists_no_bans() {
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (server, _ann) = opened(d1.path());
    let key = server.key();
    let mut bob = User::start(d2.path(), "Bob", &[]);
    add(&bob, &server, 1);
    bob.until("online", |u| u.online(key));
    let denied = |u: &User| {
        let notice = u.room(key).and_then(|r| r.notice.as_ref());
        notice.is_some_and(|n| n.kind == NoticeKind::Denied(Denied::NotAdmin))
    };
    bob.act(Action::ListBans(key));
    bob.until("denied", denied);
    let ban = AdminChange::Ban {
        user: UserId([9; 32]),
        ip: false,
    };
    bob.act(Action::Admin {
        server: key,
        change: ban,
    });
    let before = bob.room(key).unwrap().notice.as_ref().unwrap().id;
    bob.until("denied again", |u| {
        denied(u) && u.room(key).unwrap().notice.as_ref().unwrap().id != before
    });
    assert!(bob.bans.is_none() && bob.online(key));
}
