//! A saved server whose key changed: its card says so and offers
//! 重新信任, which asks first, then replaces the server with the one
//! that answers at its address, as an address alone joins, under the name
//! on the card. The card says 正在连接 until the address answers.

use crate::support::drive::{named, start, until};
use crate::support::{open_server_on, server_on, stoppable_server};
use nsh_testing::DialogAnswer;

/// Drives `flows::TRUST_AGAIN`.
#[test]
fn a_changed_key_offers_trust_again_which_joins_the_new_server() {
    crate::support::drives(&[howl_ui::flows::TRUST_AGAIN]);
    let (addr, key, stop) = stoppable_server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    app.answer_dialogs_myself();
    until(&mut app, "the call in 杭州", |a| {
        named(a, "已连接，大厅 / 杭州").is_some()
    });

    // Another server, with another key, answers at 杭州's address.
    drop(stop);
    until(&mut app, "杭州 gone", |a| named(a, "立即重试").is_some());
    let (_, new_key) = open_server_on(&addr.to_string());
    assert_ne!(new_key, key);
    app.press("role:button[立即重试]").unwrap();
    until(&mut app, "the card says the key changed", |a| {
        (a.screen().texts()).contains(&"服务器身份已变化，可能不是原来的服务器")
    });
    assert!(named(&app, "加入").is_none(), "加入 would be refused again");

    // A name no server takes says so, before any question.
    app.clear("id:name").unwrap();
    app.press("role:button[重新信任]").unwrap();
    until(&mut app, "why the name does not go", |a| {
        a.screen().texts().contains(&"请填写名字")
    });
    assert!(app.pending_dialog().is_none());
    app.type_text("id:name", "林小舟").unwrap();

    // 重新信任 asks first; 取消 leaves the server as it is.
    app.press("role:button[重新信任]").unwrap();
    until(&mut app, "the question", |a| a.pending_dialog().is_some());
    let title = app.pending_dialog().unwrap().title.clone();
    assert_eq!(title.as_deref(), Some("重新信任“杭州”？"));
    app.answer_dialog(DialogAnswer::Press("取消".into()))
        .unwrap();
    assert!(named(&app, "重新信任").is_some());
    app.press("role:button[重新信任]").unwrap();
    until(&mut app, "the question again", |a| {
        a.pending_dialog().is_some()
    });
    app.answer_dialog(DialogAnswer::Press("重新信任".into()))
        .unwrap();

    // The server at the address joins, and the window shows it.
    let place = format!("已连接，大厅 / {}", addr.ip());
    until(&mut app, "the new server in view, with the call", |a| {
        named(a, &place).is_some() && named(a, "离开语音").is_some()
    });
    app.wait_id("role:button[离开语音]");
    assert!(named(&app, "已连接，大厅 / 杭州").is_none());
    until(&mut app, "the name on the card", |a| {
        named(a, "林小舟（你）").is_some()
    });
}

#[test]
fn trust_again_says_that_it_dials() {
    let (addr, key, stop) = stoppable_server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    app.answer_dialogs_myself();
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
    drop(stop);
    until(&mut app, "杭州 gone", |a| named(a, "立即重试").is_some());
    let other = howl_server::Keypair::generate();
    let (_, _, stop) = server_on(&addr.to_string(), other, ":memory:".as_ref());
    app.press("role:button[立即重试]").unwrap();
    app.wait_id("role:button[重新信任]");

    // Now something at the address takes the connection and never answers.
    drop(stop);
    let silent = until_bound(addr);
    std::thread::spawn(move || {
        let held: Vec<_> = silent.incoming().collect();
        drop(held);
    });
    app.press("role:button[重新信任]").unwrap();
    until(&mut app, "the question", |a| a.pending_dialog().is_some());
    app.answer_dialog(DialogAnswer::Press("重新信任".into()))
        .unwrap();
    until(&mut app, "the dial", |a| {
        named(a, "正在连接").is_some_and(|n| n.disabled) && named(a, "重新信任").is_none()
    });
}

/// Listens at `addr` once the server there let go of it.
fn until_bound(addr: std::net::SocketAddr) -> std::net::TcpListener {
    let end = std::time::Instant::now() + crate::support::drive::WAIT;
    loop {
        match std::net::TcpListener::bind(addr) {
            Ok(silent) => return silent,
            Err(e) => assert!(std::time::Instant::now() < end, "{addr}: {e}"),
        }
        std::thread::yield_now();
    }
}
