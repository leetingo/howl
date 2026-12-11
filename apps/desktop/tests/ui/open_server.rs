//! An admin's 允许凭地址加入 in the server settings, with what it does
//! under it: on, someone joins by the address alone, and a removal says
//! they can come back so. A server that turns
//! this user away says why on its card: one closed to them, then one
//! whose admin banned them.

use crate::support::drive::{WAIT, named, start, until};
use crate::support::{Peer, members_only_server};
use howl_client::{Action, AdminChange};
use nsh_core::Checked;
use nsh_testing::DialogAnswer;

/// Drives `flows::OPEN_SERVER`.
#[test]
fn an_admin_opens_the_server_and_a_refusal_shows_on_the_card() {
    crate::support::drives(&[howl_ui::flows::OPEN_SERVER]);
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

    // 概览: the switch, off, with its line under it, and the server's
    // version.
    app.press("id:server").unwrap();
    app.choose_menu_item("服务器设置…").unwrap();
    app.wait_for_within("role:switch[允许凭地址加入]", WAIT)
        .unwrap();
    let switch = |a: &nsh_testing::Headless| named(a, "允许凭地址加入").and_then(|n| n.checked);
    assert_eq!(switch(&app), Some(Checked::False));
    assert!((app.screen().texts()).contains(&"开启后，知道服务器地址的人无需邀请即可加入。"));
    let version = format!("服务器版本 {}", howl_client::VERSION);
    assert!(
        app.screen().texts().contains(&version.as_str()),
        "{version}"
    );
    app.press("role:switch[允许凭地址加入]").unwrap();
    until(&mut app, "the server open", |a| {
        switch(a) == Some(Checked::True)
    });
    // Bob comes with the address alone.
    let _bob = Peer::join_with_invite(&dirs.path().join("bob"), addr, key, "Bob", 0, false, None);
    until(&mut app, "Bob in", |a| named(a, "Bob").is_some());
    // Removed from an open server, Bob could come back by the address,
    // and the question says so.
    app.answer_dialogs_myself();
    app.press("role:tab[成员]").unwrap();
    app.wait_for_within("role:button[移出服务器]", WAIT)
        .unwrap();
    app.press("role:button[移出服务器]").unwrap();
    until(&mut app, "the question", |a| a.pending_dialog().is_some());
    let ask = app.pending_dialog().unwrap().message.clone();
    assert_eq!(
        ask.as_deref(),
        Some("此服务器允许凭地址加入，移出后对方仍可凭服务器地址再次加入。")
    );
    app.answer_dialog(DialogAnswer::Press("取消".into()))
        .unwrap();
    app.press("role:tab[概览]").unwrap();
    app.press("role:switch[允许凭地址加入]").unwrap();
    until(&mut app, "the server closed", |a| {
        switch(a) == Some(Checked::False)
    });

    // A closed server added by its address says why on its card.
    let (closed, _, _) = members_only_server();
    app.press("id:add").unwrap();
    app.wait_id("id:address");
    app.type_text("id:address", &closed.to_string()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "the closed server's refusal", |a| {
        a.screen().texts().contains(&"此服务器仅限受邀加入")
    });

    // An open one joins by its address; banned, its card says so.
    let (other, other_key, other_admin) = members_only_server();
    let ann = Peer::join_with_invite(
        &dirs.path().join("ann"),
        other,
        other_key,
        "Ann",
        0,
        false,
        Some(other_admin),
    );
    ann.client.act(Action::Admin {
        server: other_key,
        change: AdminChange::Open(true),
    });
    until(&mut app, "Ann's server open", |_| ann.sees_open());
    app.press("id:add").unwrap();
    app.wait_id("id:address");
    app.type_text("id:address", &other.to_string()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "in Ann's server", |a| {
        named(a, "Ann，管理员").is_some()
    });
    until(&mut app, "Ann sees 林舟", |_| ann.user("林舟").is_some());
    let me = ann.user("林舟").unwrap();
    ann.client.act(Action::Admin {
        server: other_key,
        change: AdminChange::Ban {
            user: me,
            ip: false,
        },
    });
    until(&mut app, "the ban on the card", |a| {
        a.screen().texts().contains(&"已被封禁")
    });
}
