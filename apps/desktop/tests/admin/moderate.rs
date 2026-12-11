//! An admin mutes someone for everyone from the menu on their row, which
//! every member sees, and lifts it; 移出通话 ends their call, and they join
//! again as a member.

use crate::support::drive::{copy_invite, named, start, until};
use crate::support::{Peer, members_only_server};
use howl_client::Action;

/// Drives `flows::MODERATE`.
#[test]
fn an_admin_mutes_someone_for_everyone_and_ends_their_call() {
    crate::support::drives(&[howl_ui::flows::MODERATE]);
    let (addr, key, admin) = members_only_server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(admin),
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
        copy_invite(&mut app),
    );
    until(&mut app, "Bob in", |a| named(a, "Bob").is_some());

    app.right_click("id:tree >> role:button[Bob]").unwrap();
    app.choose_menu_item("禁麦").unwrap();
    until(&mut app, "Bob's row muted by an admin", |a| {
        named(a, "Bob，已被管理员禁麦").is_some() && a.screen().count("id:silenced").unwrap() > 0
    });
    until(&mut app, "Bob sees it too", |_| {
        bob.sees_silenced("Bob") == Some(true)
    });
    app.right_click("id:tree >> role:button[Bob，已被管理员禁麦]")
        .unwrap();
    app.choose_menu_item("解除禁麦").unwrap();
    until(&mut app, "the mute lifted", |a| {
        named(a, "Bob").is_some() && a.screen().count("id:silenced").unwrap() == 0
    });

    app.right_click("id:tree >> role:button[Bob]").unwrap();
    app.choose_menu_item("移出通话").unwrap();
    until(&mut app, "Bob out of the call", |a| {
        named(a, "Bob").is_none()
    });
    bob.client.act(Action::Connect(key));
    until(&mut app, "Bob back, still a member", |a| {
        named(a, "Bob").is_some()
    });
}
