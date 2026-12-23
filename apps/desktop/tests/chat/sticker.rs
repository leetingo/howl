//! Stickers in the chat: the picker its key in the field opens, one sent,
//! one of another's kept, and one taken out of 我的表情.

use howl_ui::{flows, theme};
use nsh_core::prelude::{px, size};
use nsh_testing::Headless;

use crate::support::drive::{Driver, named, open_chat, place, start, until};
use crate::support::pictures::{picked, png};
use crate::support::{Peer, config, drives, members_only_server_with};

fn count(app: &Headless, id: &str) -> usize {
    app.screen().count(&format!("id:{id}")).unwrap()
}

/// 阿岚, an admin whose server has two stickers, and this user online there
/// with the chat open.
fn joined(dir: &std::path::Path) -> (Peer, Driver) {
    let (addr, key, admin, mut invites) = members_only_server_with(1);
    let peer = Peer::join_with_invite(&dir.join("peer"), addr, key, "阿岚", 0, false, Some(admin));
    peer.add_sticker(png(300, 200));
    peer.add_sticker(png(40, 30));
    let mut app = start(config(dir.join("me"), addr, key, invites.pop()));
    app.answer_picks_myself();
    open_chat(&mut app);
    app.wait_id("id:stickers");
    (peer, app)
}

fn open_picker(app: &mut Driver, tab: &str) {
    app.press("id:stickers").unwrap();
    app.wait_id("id:popover");
    app.press(&format!("id:popover >> role:radio[{tab}]"))
        .unwrap();
}

/// Drives `flows::STICKER_SEND`.
#[test]
fn a_press_on_a_sticker_sends_it_and_keeps_the_text() {
    drives(&[flows::STICKER_SEND]);
    let dirs = tempfile::tempdir().unwrap();
    let (peer, mut app) = joined(dirs.path());
    peer.say("人齐了吗？");
    until(&mut app, "the message", |a| {
        a.screen().texts().contains(&"人齐了吗？")
    });
    app.right_click("text:人齐了吗？").unwrap();
    app.choose_menu_item("回复").unwrap();
    app.wait_id("id:reply-bar");
    app.type_text("id:message", "先说一句").unwrap();

    let key = place(&app, "id:stickers");
    open_picker(&mut app, "服务器");
    until(&mut app, "the server's stickers", |a| {
        count(a, "sticker-cell") == 2
    });
    let popover = place(&app, "id:popover");
    assert!(popover.1 + popover.3 <= key.1, "over its key");
    let least = (
        theme::SIDEBAR_WIDTH + theme::STAGE_MIN + theme::CHAT_WIDTH + theme::CARD_INSET,
        theme::WINDOW_MIN_HEIGHT,
    );
    app.set_viewport(size(px(least.0), px(least.1))).unwrap();
    let key = place(&app, "id:stickers");
    for tab in ["服务器", "我的", "服务器"] {
        let tab = format!("id:popover >> role:radio[{tab}]");
        app.press(&tab).unwrap();
        let (x, y, w, h) = place(&app, "id:popover");
        assert_eq!(w, theme::STICKER_PICKER, "one width for both sets");
        let inside = x > 0.0 && y > 0.0 && x + w < least.0 && y + h <= key.1;
        assert!(inside, "in the smallest window: {x} {y} {w} {h}");
    }
    assert_eq!(count(&app, "add-stickers"), 0, "admins fill it elsewhere");

    // The server's set shows in the order added: the small one is second.
    app.press("id:sticker-cell >> nth=1").unwrap();
    until(&mut app, "the sticker sent and the picker closed", |a| {
        count(a, "sticker") == 1 && count(a, "popover") == 0
    });
    let (_, _, w, h) = place(&app, "id:sticker");
    assert_eq!((w, h), (40.0, 30.0), "a small one keeps its size");
    until(&mut app, "the reply gone with it", |a| {
        count(a, "quote") == 1 && count(a, "reply-bar") == 0
    });
    let text = app.screen().input_text("id:message").unwrap();
    assert_eq!(text, Some("先说一句"), "the text stays");
}

/// Drives `flows::STICKER_KEEP`.
#[test]
fn another_s_sticker_joins_mine_and_goes_by_its_menu() {
    drives(&[flows::STICKER_KEEP]);
    let dirs = tempfile::tempdir().unwrap();
    let (peer, mut app) = joined(dirs.path());
    open_picker(&mut app, "我的");
    until(&mut app, "no sticker of mine", |a| {
        count(a, "sticker-cell") == 0 && a.screen().texts().contains(&"没有表情")
    });
    // A file that is no image says so and joins nothing.
    app.press("id:add-stickers").unwrap();
    until(&mut app, "the picker of files", |a| {
        a.pending_pick().is_some()
    });
    app.answer_pick(vec![picked(b"no image".to_vec())]).unwrap();
    until(&mut app, "why it did not join", |a| {
        a.screen().texts().contains(&"无法读取这张图片")
    });
    app.press_key("escape").unwrap();
    until(&mut app, "the picker closed", |a| count(a, "popover") == 0);

    peer.say_sticker(peer.add_sticker(png(500, 500)));
    until(&mut app, "her sticker", |a| count(a, "sticker") == 1);
    let (_, _, w, h) = place(&app, "id:sticker");
    assert_eq!((w, h), (120.0, 120.0));
    let menu = |app: &mut Headless| {
        app.right_click("id:sticker").unwrap();
        let items = app.menu().expect("the message's menu");
        (items.into_iter().map(|e| (e.label, e.disabled))).collect::<Vec<_>>()
    };
    let keep = ("添加到我的表情".to_owned(), false);
    crate::support::drive::until_step(&mut app, "its file here", |a| menu(a).contains(&keep));
    app.choose_menu_item("添加到我的表情").unwrap();
    crate::support::drive::until_step(&mut app, "it is kept", |a| {
        menu(a).iter().all(|(label, _)| *label != keep.0)
    });

    open_picker(&mut app, "我的");
    until(&mut app, "it under 我的", |a| {
        count(a, "sticker-cell") == 1
    });
    app.right_click("id:sticker-cell").unwrap();
    app.choose_menu_item("删除表情").unwrap();
    until(&mut app, "it gone", |a| count(a, "sticker-cell") == 0);
    assert!(named(&app, "表情").is_some());
}
