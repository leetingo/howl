//! A message this user has not read marks where it is, as on the phone:
//! the rail marks its server while another server is in view, and the
//! channel row marks this user's channel while the chat is out of sight,
//! as under settings or a picture opened whole. Seeing the chat clears
//! both.

use std::time::Duration;

use crate::support::drive::{named, nodes, open_chat, place, start, until};
use crate::support::notes::asked;
use crate::support::pictures::{picked, pictures, png};
use crate::support::{Peer, named_server, server};
use howl_desktop::Invite;
use nsh_core::prelude::AccessibilityRole;

/// The value a screen reader hears on the button `name`.
fn value(app: &nsh_testing::Headless, name: &str) -> String {
    (nodes(app).into_iter())
        .find(|n| n.role == Some(AccessibilityRole::Button) && n.name == name)
        .and_then(|n| n.value)
        .unwrap_or_default()
}

fn marked(app: &nsh_testing::Headless, name: &str) -> bool {
    value(app, name).contains("有新消息")
}

#[test]
fn the_rail_and_the_channel_mark_a_message_not_read() {
    let (first, first_key) = server();
    let (second, second_key) = named_server("上海");
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("lan"), first, first_key, "阿岚", 0, false);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        first,
        first_key,
        Some(crate::support::invite(first)),
    ));
    open_chat(&mut app);
    until(&mut app, "the first room", |a| named(a, "阿岚").is_some());

    // Under settings, the chat is out of sight: 大厅 marks the message.
    app.press("id:settings").unwrap();
    app.wait(Duration::from_millis(100)).unwrap();
    peer.say("在吗");
    until(&mut app, "大厅 marked", |a| marked(a, "大厅"));
    assert_eq!(app.screen().count("id:unread").unwrap(), 1, "the row only");
    app.press_window_close("settings").unwrap();
    until(&mut app, "read once seen", |a| !marked(a, "大厅"));

    // With another server in view, the rail marks 杭州.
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
        named(a, "上海，服务器菜单").is_some() && named(a, "离开语音").is_some()
    });
    peer.say("还在吗");
    until(&mut app, "杭州 marked", |a| marked(a, "杭州"));
    // A short mark at the rail's edge, beside 杭州's middle.
    let (x, y, _, h) = place(&app, "id:unread");
    let (_, my, _, mh) = place(&app, "role:button[杭州]");
    assert!((y + h / 2.0 - (my + mh / 2.0)).abs() < 0.5, "{y} {my}");
    assert!(x < 10.0, "{x}");
    app.press("role:button[杭州]").unwrap();
    until(&mut app, "read once shown", |a| {
        named(a, "杭州，服务器菜单").is_some() && !marked(a, "杭州") && !marked(a, "大厅")
    });
    assert_eq!(app.screen().count("id:unread").unwrap(), 0);
}

/// A picture opened whole covers the chat: a message that comes under it
/// stays unread, and tells of itself, until the picture closes.
#[test]
fn a_message_under_a_picture_opened_whole_is_not_read() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("lan"), addr, key, "阿岚", 0, false);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    app.set_environment("a platform that shows notifications", |e| {
        e.notifications = true;
    })
    .unwrap();
    app.answer_picks_myself();
    open_chat(&mut app);
    until(&mut app, "阿岚 there", |a| named(a, "阿岚").is_some());
    app.press("id:attach").unwrap();
    app.answer_pick(vec![picked(png(300, 200))]).unwrap();
    until(&mut app, "the picture", |a| pictures(a) == 1);
    app.press("id:thumbnail").unwrap();
    app.wait_id("id:viewer");
    peer.say("看到了吗");
    until(&mut app, "大厅 marked", |a| marked(a, "大厅"));
    until(&mut app, "a note asks", |a| asked(a).len() == 1);
    app.press("id:close-viewer").unwrap();
    until(&mut app, "read once seen", |a| !marked(a, "大厅"));
}
