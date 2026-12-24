//! 移除服务器 in the server menu forgets the server shown, once the user
//! confirms: cancelling keeps it, confirming hangs up there and shows the
//! next saved server; the last one gone, the card that adds a server.

use std::net::SocketAddr;

use crate::support::drive::{Driver, named, start, until};
use crate::support::{named_server, server};
use howl_desktop::Invite;
use howl_ui::strings;
use nsh_testing::{DialogAnswer, Headless};

fn titled(app: &Headless, label: &str) -> bool {
    named(app, &format!("{label}，服务器菜单")).is_some()
}

fn ask_to_remove(app: &mut Driver, addr: SocketAddr) {
    app.press("id:server").unwrap();
    // Every member sees the server's address, then its version, last,
    // where no one chooses them.
    let mut menu = app.menu().unwrap();
    let (last, before) = (menu.pop().unwrap(), menu.pop().unwrap());
    let version = strings::server_version(howl_client::VERSION);
    assert!(last.label == version && last.disabled, "{last:?}");
    let address = strings::server_address(&addr.to_string());
    assert!(before.label == address && before.disabled, "{before:?}");
    app.choose_menu_item("移除服务器").unwrap();
    until(app, "the question", |a| a.pending_dialog().is_some());
}

/// Drives `flows::REMOVE_SERVER`.
#[test]
fn removing_a_server_shows_the_next_or_the_card_that_adds_one() {
    crate::support::drives(&[howl_ui::flows::REMOVE_SERVER]);
    let (first, first_key) = server();
    let (second, second_key) = named_server("上海");
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        first,
        first_key,
        Some(crate::support::invite(first)),
    ));
    app.answer_dialogs_myself();
    until(&mut app, "the first room", |a| {
        named(a, "离开语音").is_some()
    });
    app.press("id:add").unwrap();
    app.wait_id("role:button[加入]");
    let invite = Invite {
        addr: second.to_string(),
        key: second_key,
        token: Some(crate::support::invite(second)),
        channel: None,
    };
    app.type_text("id:address", &invite.link()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "the second room", |a| {
        titled(a, "上海") && named(a, "离开语音").is_some()
    });

    ask_to_remove(&mut app, second);
    app.answer_dialog(DialogAnswer::Press("取消".into()))
        .unwrap();
    assert!(titled(&app, "上海"), "cancelling keeps it");
    assert!(named(&app, "上海").is_some());

    // Its open windows go with it: each would else stay, on 杭州.
    for item in ["邀请链接…", "成员"] {
        app.press("id:server").unwrap();
        app.choose_menu_item(item).unwrap();
    }
    assert_eq!(app.window_ids().unwrap().len(), 3);
    ask_to_remove(&mut app, second);
    app.answer_dialog(DialogAnswer::Press("移除服务器".into()))
        .unwrap();
    until(&mut app, "杭州 shown", |a| {
        titled(a, "杭州") && named(a, "上海").is_none()
    });
    assert_eq!(app.window_ids().unwrap(), ["main"]);

    ask_to_remove(&mut app, first);
    app.answer_dialog(DialogAnswer::Press("移除服务器".into()))
        .unwrap();
    until(&mut app, "the card that adds a server", |a| {
        a.screen().count("id:address").unwrap_or(0) == 1 && named(a, "杭州").is_none()
    });
}
