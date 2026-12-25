//! The keyboard: Tab goes from the server rail through the channel
//! column, the stage and its call bar, and the chat to the dock: this user,
//! the call, the bell and the gear. Only what acts on a press is a
//! stop: no plain message, nor this user's own row or card, nor 共享屏幕 on
//! a device that cannot share.

use crate::support::drive::{WAIT, named, open_chat, pressed, start, until};
use crate::support::{Peer, server};
use nsh_core::Checked;
use nsh_testing::Headless;

/// Return on the stop `tabs` Tabs from the message field; Shift+Tab for a
/// negative count.
fn press_from_field(app: &mut Headless, tabs: i32) {
    app.clear("id:message").unwrap();
    let key = if tabs < 0 { "shift+tab" } else { "tab" };
    for _ in 0..tabs.unsigned_abs() {
        app.press_key(key).unwrap();
    }
    app.press_key("return").unwrap();
}

#[test]
fn tab_goes_from_the_rail_to_the_dock() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "阿岚", 0, false);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    until(&mut app, "the room", |a| {
        named(a, "离开语音").is_some() && named(a, "阿岚").is_some()
    });
    // Nothing has the focus yet: the first Tab goes to the rail's 杭州,
    // the second to its +. Tab goes around, so only this first one tells
    // where the order starts.
    app.press_key("tab").unwrap();
    app.press_key("tab").unwrap();
    app.press_key("return").unwrap();
    app.wait_id("role:button[加入]");
    app.press("role:button[杭州]").unwrap();
    until(&mut app, "the room back", |a| {
        named(a, "离开语音").is_some()
    });
    open_chat(&mut app);
    peer.say("早");
    until(&mut app, "the message", |a| {
        a.screen().texts().contains(&"早")
    });
    let shows = |a: &Headless, id: &str| a.screen().layout(id).unwrap().is_some();

    // Back from the field, past the plain message: the call bar's ⌃.
    press_from_field(&mut app, -1);
    until(&mut app, "the audio settings", |a| {
        shows(a, "id:audio-settings")
    });
    app.press_key("escape").unwrap();
    app.wait_for_gone("id:audio-settings", WAIT).unwrap();
    // Past 离开语音: 共享屏幕 on a device that cannot share is no stop, and
    // says why; then the sound and the mic.
    assert!(named(&app, "此设备不支持屏幕共享").is_some());
    press_from_field(&mut app, -3);
    until(&mut app, "the sound off", |a| {
        pressed(a, "打开声音") == Some(Checked::True)
    });
    app.press("id:headphones").unwrap();
    press_from_field(&mut app, -4);
    until(&mut app, "the mic off", |a| {
        pressed(a, "取消闭麦") == Some(Checked::True)
    });
    app.press("id:mic").unwrap();
    // 阿岚's card, after which this user's own is no stop; then the
    // chat's toggle, which closes the chat.
    press_from_field(&mut app, -5);
    until(&mut app, "阿岚's popover", |a| shows(a, "id:popover"));
    app.press_key("escape").unwrap();
    app.wait_for_gone("id:popover", WAIT).unwrap();
    press_from_field(&mut app, -6);
    app.wait_for_gone("id:chat-panel", WAIT).unwrap();
    open_chat(&mut app);
    // The stage's title, which opens 网络.
    press_from_field(&mut app, -7);
    until(&mut app, "the network", |a| shows(a, "id:network"));
    // The bell's panel and it take each other's place.
    press_from_field(&mut app, 6);
    until(&mut app, "the notifications alone", |a| {
        shows(a, "id:inbox") && !shows(a, "id:network")
    });
    press_from_field(&mut app, -7);
    until(&mut app, "the network alone", |a| {
        shows(a, "id:network") && !shows(a, "id:inbox")
    });
    // Another card in view closes it, and it does not come back by itself.
    press_from_field(&mut app, -15);
    app.wait_id("role:button[加入]");
    app.press("role:button[杭州]").unwrap();
    until(&mut app, "the room, back from the card", |a| {
        named(a, "离开语音").is_some()
    });
    app.settle();
    assert!(!shows(&app, "id:network"));
    open_chat(&mut app);
    // The column, back past the channels after 大厅 (游戏开黑, 自习室,
    // 闲聊): 阿岚's row, after which this user's own row is no stop; then
    // 大厅, the invite key, the server's menu and the rail's +.
    press_from_field(&mut app, -11);
    until(&mut app, "阿岚's popover from the column", |a| {
        shows(a, "id:popover")
    });
    app.press_key("escape").unwrap();
    app.wait_for_gone("id:popover", WAIT).unwrap();
    press_from_field(&mut app, -14);
    assert!(app.menu().is_some(), "the server's menu");
    app.close_menu().unwrap();
    press_from_field(&mut app, -15);
    app.wait_id("role:button[加入]");
    app.press("role:button[杭州]").unwrap();
    until(&mut app, "the room again", |a| {
        named(a, "离开语音").is_some()
    });
    open_chat(&mut app);

    // On from the field: past its keys, this user on the dock, whose menu
    // sets the status, then the call, in view already, then the bell and the
    // gear, then around to the rail: 杭州, then +.
    press_from_field(&mut app, 4);
    assert!(app.menu().is_some(), "the status menu");
    app.close_menu().unwrap();
    press_from_field(&mut app, 6);
    until(&mut app, "the notifications", |a| shows(a, "id:inbox"));
    app.press_key("escape").unwrap();
    app.wait_for_gone("id:inbox", WAIT).unwrap();
    press_from_field(&mut app, 7);
    app.wait_id("role:tab[语音]");
    app.press_window_close("settings").unwrap();
    press_from_field(&mut app, 9);
    app.wait_id("role:button[加入]");
    app.press("role:button[杭州]").unwrap();
    until(&mut app, "the room once more", |a| {
        named(a, "离开语音").is_some()
    });
    open_chat(&mut app);
    // 离开语音 comes after the stage's cards, before ⌃.
    press_from_field(&mut app, -2);
    app.wait_id("id:join-voice");
}
