//! An admin bans a member from the menu on their row or from the server
//! settings member list: 封禁… asks first, its second button bans the
//! address too. 封禁列表 shows each ban, newest first, and 解除封禁
//! lifts it. `scene::ban_rows` tests how a ban of an address reads: every
//! test peer shares this user's address, which no admin may ban.

use crate::support::drive::{WAIT, named, nodes, start, until};
use crate::support::{Peer, members_only_server_with};
use nsh_testing::{DialogAnswer, Headless};

fn unbans(app: &Headless) -> usize {
    (nodes(app).iter()).filter(|n| n.name == "解除封禁").count()
}

/// Drives `flows::BAN`.
#[test]
fn an_admin_bans_from_the_menu_and_the_list_and_lifts_the_bans() {
    crate::support::drives(&[howl_ui::flows::BAN]);
    let (addr, key, admin, invites) = members_only_server_with(2);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(admin),
    ));
    app.answer_dialogs_myself();
    until(&mut app, "the admin online", |a| {
        named(a, "林舟（你），管理员").is_some()
    });
    let join = |name: &str, invite| {
        Peer::join_with_invite(&dirs.path().join(name), addr, key, name, 0, false, invite)
    };
    let mut invites = invites.into_iter();
    let _bob = join("Bob", invites.next());
    let _cy = join("Cy", invites.next());
    until(&mut app, "Bob and Cy online", |a| {
        named(a, "Bob").is_some() && named(a, "Cy").is_some()
    });

    // 封禁… ends the menu on Bob's row; it asks first.
    app.right_click("id:tree >> role:button[Bob]").unwrap();
    let menu = app.menu().expect("Bob's menu");
    assert_eq!(menu.last().map(|e| e.label.as_str()), Some("封禁…"));
    app.choose_menu_item("封禁…").unwrap();
    until(&mut app, "the question", |a| a.pending_dialog().is_some());
    let ask = app.pending_dialog().unwrap();
    assert_eq!(ask.title.as_deref(), Some("封禁 Bob？"));
    let buttons: Vec<_> = (ask.buttons.iter()).map(|b| b.text.clone()).collect();
    assert_eq!(buttons, ["取消", "封禁", "同时封禁其 IP 地址"]);
    app.answer_dialog(DialogAnswer::Press("封禁".into()))
        .unwrap();
    until(&mut app, "Bob gone", |a| named(a, "Bob").is_none());

    // In the server settings member list too. Here everyone comes from
    // one address, this user's own, so the server refuses to ban it, and
    // the window says so.
    app.press("id:server").unwrap();
    app.choose_menu_item("服务器设置…").unwrap();
    app.wait_id("id:server-name");
    app.press("role:tab[成员]").unwrap();
    app.wait_id("role:button[封禁…]");
    app.press("role:button[封禁…]").unwrap();
    until(&mut app, "the question on Cy", |a| {
        a.pending_dialog().is_some()
    });
    app.answer_dialog(DialogAnswer::Press("同时封禁其 IP 地址".into()))
        .unwrap();
    app.wait_for_within("id:server-settings-denied", WAIT)
        .unwrap();
    assert!(app.screen().texts().contains(&"不能封禁自己或自己的地址"));
    app.press("role:button[封禁…]").unwrap();
    until(&mut app, "the question again", |a| {
        a.pending_dialog().is_some()
    });
    app.answer_dialog(DialogAnswer::Press("封禁".into()))
        .unwrap();
    until(&mut app, "Cy gone", |a| !a.screen().texts().contains(&"Cy"));

    // 封禁列表: Cy, then Bob, each with 解除封禁, which lifts it.
    app.press("role:tab[封禁列表]").unwrap();
    until(&mut app, "two bans", |a| unbans(a) == 2);
    let shown = app.screen().texts();
    let at = |t: &str| shown.iter().position(|s| *s == t).unwrap();
    assert!(at("Cy") < at("Bob"), "newest first");
    for left in (0..2).rev() {
        app.press("role:button[解除封禁] >> nth=0").unwrap();
        until(&mut app, "one ban fewer", |a| unbans(a) == left);
    }
    app.wait_id("text:没有封禁");
}
