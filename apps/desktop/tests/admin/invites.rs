//! Invite links: one key copies a new one, valid for 7 days; the list of
//! those still open with 撤销; and a link that enters a channel.

use std::sync::Arc;
use std::time::Duration;

use crate::support::drive::{WAIT, named, start, until};
use crate::support::{Peer, members_only_server_with};
use howl_client::{Action, Client, Refusal, ServerKey, Status, Token, Update};
use howl_desktop::Invite;

/// Whether the server refuses a new person who brings `token`, as a
/// link used up, expired or revoked.
fn refused(
    dir: &std::path::Path,
    addr: std::net::SocketAddr,
    key: ServerKey,
    token: Token,
) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    let sink = move |blocks: Vec<Update>| {
        for b in blocks {
            if let Update::Servers(all) = b {
                let status = all.iter().find(|s| s.key == key).map(|s| s.status.clone());
                let _ = tx.send(status);
            }
        }
    };
    let client = Client::start(dir, Box::new(()), Arc::new(()), sink).unwrap();
    client.act(Action::SetName("Cy".into()));
    client.act(Action::AddServer {
        key,
        addr: addr.to_string(),
        invite: Some(token),
        channel: None,
    });
    client.act(Action::Connect(key));
    loop {
        match rx.recv_timeout(Duration::from_secs(10)).expect("an answer") {
            Some(Status::Refused(Refusal::BadInvite)) => return true,
            Some(Status::Online) => return false,
            _ => {}
        }
    }
}

/// The invite links' rows, as a screen reader hears each.
/// This user's member link, as the list shows it.
const OWN: &str = "成员邀请，14 天后过期";
/// The member invite the server made itself, which Bob came in with.
const SERVERS: &str = "成员邀请，服务器 · 永不过期";

fn rows(app: &nsh_testing::Headless) -> Vec<String> {
    let mut rows: Vec<_> = (crate::support::drive::nodes(app).into_iter())
        .map(|n| n.name)
        .filter(|n| n.starts_with("成员邀请") || n.starts_with("管理员邀请"))
        .collect();
    rows.sort();
    rows
}

/// Drives `flows::INVITE_LINKS`.
#[test]
fn invite_links_are_chosen_listed_and_revoked() {
    crate::support::drives(&[howl_ui::flows::INVITE_LINKS]);
    let (addr, key, admin_token, members) = members_only_server_with(1);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("admin"),
        addr,
        key,
        Some(admin_token),
    ));
    until(&mut app, "the admin online", |a| {
        named(a, "林舟（你），管理员").is_some()
    });
    let bob_dir = dirs.path().join("bob");
    let bob = Peer::join_with_invite(&bob_dir, addr, key, "Bob", 0, false, Some(members[0]));
    until(&mut app, "Bob online", |a| named(a, "Bob").is_some());
    let bobs = bob.invite();

    // The server menu copies no member's link: the column's invite key
    // does, with no choice of how long it stays valid.
    app.press("id:server").unwrap();
    let copies: Vec<_> = (app.menu().expect("the server menu").into_iter())
        .map(|e| e.label)
        .filter(|l| l.starts_with("复制"))
        .collect();
    assert_eq!(copies, ["复制管理员邀请链接"]);
    app.close_menu().unwrap();
    app.press("id:invite").unwrap();
    until(&mut app, "a link copied", |a| {
        a.screen().clipboard().and_then(Invite::parse).is_some()
    });
    let own = Invite::parse(app.screen().clipboard().unwrap()).unwrap();
    assert_eq!(own.channel, None);

    // 邀请链接… lists every open link to an admin: Bob's, and the server's
    // that Bob came in with, too. This user's expires in 14 days.
    app.press("id:server").unwrap();
    app.choose_menu_item("邀请链接…").unwrap();
    until(&mut app, "the invite links listed", |a| {
        rows(a) == [OWN, "成员邀请，Bob · 24 小时后过期", SERVERS]
    });
    assert!(app.window_ids().unwrap().contains(&"invites".to_owned()));

    // Bob's link keeps his name for one who opens the list with him gone.
    app.press_window_close("invites").unwrap();
    drop(bob);
    until(&mut app, "Bob offline", |a| named(a, "Bob").is_none());
    app.press("id:server").unwrap();
    app.choose_menu_item("邀请链接…").unwrap();
    until(&mut app, "Bob's link with his name", |a| {
        rows(a) == [OWN, "成员邀请，Bob · 24 小时后过期", SERVERS]
    });

    // 撤销 ends Bob's link, the soonest to expire, and the server lists
    // the rest; then this user's own, then the server's.
    app.press("id:invite-row >> nth=0 >> role:button[撤销]")
        .unwrap();
    until(&mut app, "two links left", |a| rows(a) == [OWN, SERVERS]);
    app.press("id:invite-row >> nth=0 >> role:button[撤销]")
        .unwrap();
    until(&mut app, "one link left", |a| rows(a) == [SERVERS]);
    app.press("id:invite-row >> role:button[撤销]").unwrap();
    until(&mut app, "no link left", |a| {
        a.screen().texts().contains(&"没有有效的邀请链接")
    });
    let own = own.token.unwrap();
    let revoked = refused(&dirs.path().join("cy"), addr, key, own);
    assert!(revoked, "a revoked link lets no one in");
    let revoked = refused(&dirs.path().join("dan"), addr, key, bobs);
    assert!(revoked, "an admin revokes anyone's");
}

#[test]
fn demoted_admin_sees_open_invites_list_refresh() {
    let (addr, key, admin_token, members) = members_only_server_with(1);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("admin"),
        addr,
        key,
        Some(admin_token),
    ));
    until(&mut app, "the admin online", |a| {
        named(a, "林舟（你），管理员").is_some()
    });
    let bob = Peer::join_with_invite(
        &dirs.path().join("bob"),
        addr,
        key,
        "Bob",
        0,
        false,
        Some(members[0]),
    );
    until(&mut app, "Bob online", |a| named(a, "Bob").is_some());

    app.press("label:Bob >> nth=0").unwrap();
    app.wait_for_within("id:popover >> role:button[设为管理员]", WAIT)
        .unwrap();
    app.press("id:popover >> role:button[设为管理员]").unwrap();
    until(&mut app, "Bob becomes admin", |a| {
        named(a, "Bob，管理员").is_some()
    });

    let _bobs = bob.invite();
    app.press("id:invite").unwrap();
    until(&mut app, "a link copied", |a| {
        a.screen().clipboard().and_then(Invite::parse).is_some()
    });
    app.press("id:server").unwrap();
    app.choose_menu_item("邀请链接…").unwrap();
    until(&mut app, "every invite shown", |a| {
        rows(a) == [OWN, "成员邀请，Bob · 24 小时后过期", SERVERS]
    });

    let me = bob.user("林舟").unwrap();
    bob.client.act(Action::Admin {
        server: key,
        change: howl_client::AdminChange::SetAdmin {
            user: me,
            admin: false,
        },
    });
    until(
        &mut app,
        "demoted user's open list refreshes to own invite only",
        |a| rows(a) == [OWN],
    );
}
