//! The microphone goes only where the user chose: a server added or
//! joined, or 加入 on a room in view. Viewing a server moves nothing, and
//! viewing one that is off connects nothing; the dock stays with the
//! microphone. 离开 leaves the microphone nowhere. Someone in the first
//! room hears the server's copy of it.

use std::time::Duration;

use crate::support::drive::{named, nodes, start, until};
use crate::support::{Peer, Pipe, server};
use howl_desktop::Invite;
use nsh_core::prelude::AccessibilityRole;

#[test]
fn the_microphone_moves_only_with_the_users_choice() {
    let (first, first_key) = server();
    let (behind, gone_key) = server();
    let dead = Pipe::to(behind);
    dead.cut(true);
    let gone = dead.addr;
    // 上海 never answers, so it goes by its host.
    let shanghai = format!("role:button[{}]", gone.ip());
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(
        &dirs.path().join("peer"),
        first,
        first_key,
        "小周",
        0,
        false,
    );
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        first,
        first_key,
        Some(crate::support::invite(first)),
    ));
    let peer = &peer;
    let muted = |want: bool| move |_: &nsh_testing::Headless| peer.sees_muted("林舟") == Some(want);
    until(&mut app, "the microphone in 杭州", muted(false));
    // The dock's call follows the microphone, not the server in
    // view.
    let in_call = |a: &nsh_testing::Headless| named(a, "大厅，杭州").is_some();
    until(&mut app, "the call in 杭州", in_call);

    // A server added takes it at once, though it cannot be reached. While
    // the card asks for it, the call is still 杭州's, and + again keeps
    // what the card holds.
    app.press("id:add").unwrap();
    app.wait_id("role:button[加入]");
    assert!(in_call(&app));
    // + says its card is open.
    let plus = |a: &nsh_testing::Headless| {
        nodes(a)
            .into_iter()
            .find(|n| n.role == Some(AccessibilityRole::Button) && n.name == "添加服务器")
            .is_some_and(|n| n.selected)
    };
    assert!(plus(&app));
    app.type_text("id:address", "h").unwrap();
    app.press("id:add").unwrap();
    app.wait(Duration::from_millis(100)).unwrap();
    assert_eq!(app.screen().input_text("id:address").unwrap(), Some("h"));
    app.clear("id:address").unwrap();
    let unreachable = Invite {
        addr: gone.to_string(),
        key: gone_key,
        token: None,
        channel: None,
    };
    app.type_text("id:address", &unreachable.link()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "上海 retrying", |a| {
        named(a, "立即重试").is_some()
    });
    until(&mut app, "the microphone out of 杭州", muted(true));

    // 离开: it goes nowhere, not back.
    app.press("role:button[离开]").unwrap();
    app.wait_id("role:button[加入]");
    app.wait(Duration::from_millis(300)).unwrap();
    assert_eq!(peer.sees_muted("林舟"), Some(true));

    // Viewing 杭州, joined, only shows it; its 加入 takes the microphone
    // back. Viewing 上海, off, moves nothing.
    app.press("role:button[杭州]").unwrap();
    app.wait_id("id:join");
    app.wait(Duration::from_millis(300)).unwrap();
    assert_eq!(peer.sees_muted("林舟"), Some(true), "viewing moves nothing");
    app.press("id:join").unwrap();
    until(&mut app, "the microphone in 杭州 again", muted(false));
    app.press(&shanghai).unwrap();
    app.wait_id("role:button[加入]");
    app.wait(Duration::from_millis(300)).unwrap();
    assert!(named(&app, "立即重试").is_none(), "viewing never connects");
    assert!(named(&app, "加入").is_some());
    assert_eq!(peer.sees_muted("林舟"), Some(false));
    assert!(in_call(&app), "the call is still 杭州's");
    assert!(!plus(&app));
    // Pressing the server in view again keeps what its card holds.
    app.clear("id:name").unwrap();
    app.type_text("id:name", "林舟二").unwrap();
    app.press(&shanghai).unwrap();
    app.wait(Duration::from_millis(100)).unwrap();
    assert_eq!(app.screen().input_text("id:name").unwrap(), Some("林舟二"));

    // An error on the card stays with it: adding a server starts clean.
    app.clear("id:name").unwrap();
    app.press("role:button[加入]").unwrap();
    app.wait_id("id:reason");
    app.press("id:add").unwrap();
    app.wait(Duration::from_millis(100)).unwrap();
    assert!(app.screen().layout("id:reason").unwrap().is_none());
    assert_eq!(app.screen().input_text("id:name").unwrap(), Some("林舟"));

    // 加入 joins 上海 and gives it the microphone.
    app.press(&shanghai).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "上海 retrying again", |a| {
        named(a, "立即重试").is_some()
    });
    until(&mut app, "the microphone in 上海", muted(true));
}
