//! A member who is no admin opens 成员 from the server menu: the window
//! shows every member, offline ones too, with no other page and no admin
//! action.

use crate::support::Peer;
use crate::support::drive::{join_server, named, nodes, until};

/// Drives `flows::MEMBER_LIST`.
#[test]
fn a_member_sees_every_member_offline_ones_too() {
    crate::support::drives(&[howl_ui::flows::MEMBER_LIST]);
    let dirs = tempfile::tempdir().unwrap();
    let (addr, key, mut app) = join_server(dirs.path());
    until(&mut app, "the room", |a| named(a, "离开").is_some());
    let ding = Peer::join(&dirs.path().join("ding"), addr, key, "小丁", 0, false);
    until(&mut app, "小丁 in", |a| named(a, "小丁").is_some());
    drop(ding);
    until(&mut app, "小丁 gone", |a| named(a, "小丁").is_none());

    app.press("id:server").unwrap();
    app.choose_menu_item("成员").unwrap();
    app.wait_id("role:tab[成员]");
    until(&mut app, "every member, 小丁 last seen", |a| {
        (nodes(a).iter()).any(|n| n.name.starts_with("小丁，最后在线："))
            && named(a, "林舟（你），在线").is_some()
    });
    assert!(
        named(&app, "概览").is_none() && named(&app, "禁麦").is_none(),
        "no settings page and no admin action"
    );
}
