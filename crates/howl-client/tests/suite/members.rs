//! Members, invites and admins through the client's public API against a
//! real server.

use std::time::Duration;

use crate::common::{TestServer, User};
use howl_client::{Action, AdminChange, Denied, Invite, NoticeKind, Refusal, Status};
use tempfile::TempDir;

/// A user who joined `server` with `invite`, or tried to.
fn joined(dir: &TempDir, name: &str, server: &TestServer, invite: &Invite) -> User {
    let user = User::start(dir.path(), name, &[]);
    user.act(Action::AddServer {
        key: invite.key,
        addr: invite.addr.clone(),
        invite: invite.token,
        channel: invite.channel.clone(),
    });
    user.act(Action::Connect(server.key()));
    user
}

fn refused(user: &User, server: &TestServer) -> Option<Refusal> {
    match user.status(server.key()) {
        Some(Status::Refused(r)) => Some(*r),
        _ => None,
    }
}

/// New people get in with the link a member made; without one, the client
/// says why and does not try again.
#[test]
fn a_member_link_lets_new_people_in() {
    let server = TestServer::members_only(&["Lobby"]);
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut ann = User::start(dirs[0].path(), "Ann", &[]);
    ann.act(server.add_with(server.admin));
    ann.act(Action::Connect(server.key()));
    ann.until("online", |u| u.online(server.key()));
    let me = ann.me();
    assert!(ann.member(server.key(), me).unwrap().admin);

    let mut bob = User::start(dirs[1].path(), "Bob", &[&server]);
    bob.act(Action::Connect(server.key()));
    bob.until("refused", |u| {
        refused(u, &server) == Some(Refusal::NotMember)
    });

    ann.act(Action::CreateInvite {
        server: server.key(),
        days: 7,
        admin: false,
        request: 0,
    });
    ann.until("an invite", |u| !u.invites.is_empty());
    let invite = ann.invites[0].clone();
    assert!(invite.token.is_some());
    assert_eq!(
        (invite.key, invite.addr.clone()),
        (server.key(), server.addr.to_string())
    );
    let link = Invite::parse(&invite.link()).unwrap();
    bob.act(Action::AddServer {
        key: link.key,
        addr: link.addr.clone(),
        invite: link.token,
        channel: link.channel.clone(),
    });
    bob.act(Action::Connect(server.key()));
    bob.until("online", |u| u.online(server.key()));
    let bob_id = bob.me();
    ann.until("Bob in", |u| u.member(server.key(), bob_id).is_some());
    let color = |u: &User, id| u.member(server.key(), id).unwrap().color;
    assert_ne!(
        color(&ann, me),
        color(&ann, bob_id),
        "two members, two colors"
    );
    assert_eq!(color(&bob, bob_id), color(&ann, bob_id), "the same for all");

    let mut cy = joined(&dirs[2], "Cy", &server, &link);
    cy.until("online", |u| u.online(server.key()));
}

/// An admin's grant reaches everyone; a request only an admin may make
/// shows a notice to anyone else; a removed member is out, for good.
#[test]
fn admins_grant_and_remove_and_others_are_denied() {
    let server = TestServer::members_only(&["Lobby"]);
    let dirs: Vec<_> = (0..2).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut ann = User::start(dirs[0].path(), "Ann", &[]);
    ann.act(server.add_with(server.admin));
    ann.act(Action::Connect(server.key()));
    ann.until("online", |u| u.online(server.key()));
    let key = server.key();
    ann.act(Action::CreateInvite {
        server: key,
        days: 1,
        admin: false,
        request: 0,
    });
    ann.until("an invite", |u| !u.invites.is_empty());
    let mut bob = joined(&dirs[1], "Bob", &server, &ann.invites[0]);
    bob.until("online", |u| u.online(key));
    let bob_id = bob.me();

    bob.act(Action::Admin {
        server: key,
        change: AdminChange::ServerName("Nope".into()),
    });
    bob.until("denied", |u| {
        let notice = u.room(key).and_then(|r| r.notice.as_ref());
        notice.is_some_and(|n| n.kind == NoticeKind::Denied(Denied::NotAdmin))
    });

    let grant = |admin| Action::Admin {
        server: key,
        change: AdminChange::SetAdmin {
            user: bob_id,
            admin,
        },
    };
    ann.act(grant(true));
    bob.until("an admin", |u| {
        u.member(key, bob_id).is_some_and(|m| m.admin)
    });
    ann.act(grant(false));
    bob.until("not an admin", |u| {
        u.member(key, bob_id).is_some_and(|m| !m.admin)
    });

    ann.act(Action::ListMembers(key));
    ann.until("the members", |u| {
        u.members.as_ref().is_some_and(|m| m.len() == 2)
    });

    ann.act(Action::Admin {
        server: key,
        change: AdminChange::Remove(bob_id),
    });
    bob.until("removed", |u| refused(u, &server) == Some(Refusal::Removed));
    ann.until("Bob gone", |u| u.member(key, bob_id).is_none());
    bob.act(Action::Connect(key));
    bob.until("not a member", |u| {
        refused(u, &server) == Some(Refusal::NotMember)
    });
}

/// A user lists the invites they made and revokes one; the link it made
/// lets no one in after that, and the client says so and does not try
/// again. A new copy is a new link.
#[test]
fn a_user_lists_and_revokes_their_invites() {
    let server = TestServer::members_only(&["Lobby"]);
    let dirs: Vec<_> = (0..2).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut ann = User::start(dirs[0].path(), "Ann", &[]);
    ann.act(server.add_with(server.admin));
    ann.act(Action::Connect(server.key()));
    ann.until("online", |u| u.online(server.key()));
    let ask = |request, admin| Action::CreateInvite {
        server: server.key(),
        days: 30,
        admin,
        request,
    };
    for (request, admin) in [(0, false), (1, true)] {
        ann.act(ask(request, admin));
    }
    ann.until("two invites", |u| u.invites.len() == 2);
    let tokens: Vec<_> = ann.invites.iter().map(|i| i.token.unwrap()).collect();
    ann.act(Action::ListInvites(server.key()));
    ann.until("listed", |u| {
        u.open_invites.as_ref().is_some_and(|l| l.len() == 2)
    });
    let me = ann.me();
    let listed = ann.open_invites.clone().unwrap();
    assert!(listed.iter().all(|i| i.by == Some(me)));
    assert_eq!(listed.iter().filter(|i| i.admin).count(), 1);
    assert!(tokens.iter().all(|t| listed.iter().any(|i| i.token == *t)));

    ann.act(Action::RevokeInvite {
        server: server.key(),
        token: tokens[0],
    });
    ann.until("one left", |u| {
        u.open_invites.as_ref().is_some_and(|l| l.len() == 1)
    });
    assert_eq!(ann.open_invites.as_ref().unwrap()[0].token, tokens[1]);
    let mut bob = joined(&dirs[1], "Bob", &server, &ann.invites[0]);
    bob.until("refused", |u| {
        refused(u, &server) == Some(Refusal::BadInvite)
    });
    bob.stays("refused", Duration::from_secs(1), |u| {
        refused(u, &server) == Some(Refusal::BadInvite)
    });

    ann.act(ask(2, false));
    ann.until("a new link", |u| u.invites.len() == 3);
    assert_ne!(ann.invites[2].token, Some(tokens[0]));
}
