//! Voice apart from being online, and the status. 离开语音 keeps the link:
//! the call bar goes, this user shows under 不在语音, 查看消息 shows a
//! channel's chat and moves nothing, and 加入语音 joins the voice of the
//! channel shown. In voice, 查看消息 shows another channel's chat and the
//! call stays. Out of voice a channel pressed joins its voice. The dock's avatar sets 在线, 暂离 or 请勿打扰 and opens the
//! status text; a person's row shows the dot and, on hover, the text.

use crate::support::drive::{Driver, named, nodes, packed, palette, start, until};
use crate::support::{Peer, server};
use howl_client::{Action, Availability};
use nsh_core::prelude::AccessibilityRole;
use nsh_testing::Headless;

/// The status that the element named `name` says as its value; this
/// user's own row, which takes no press, is a group, not a button.
fn status_of(app: &Headless, name: &str) -> Option<String> {
    (nodes(app).into_iter())
        .find(|n| n.name == name && n.value.is_some())
        .and_then(|n| n.value)
}

fn selected(app: &Headless, channel: &str) -> bool {
    nodes(app)
        .iter()
        .any(|n| n.role == Some(AccessibilityRole::Button) && n.name == channel && n.selected)
}

fn in_tree(app: &Headless, selector: &str) -> usize {
    app.screen()
        .count(&format!("id:tree >> {selector}"))
        .unwrap()
}

/// Drives `flows::VOICE_OFF`.
#[test]
fn leaving_voice_keeps_the_chat_and_joining_comes_back_where_it_shows() {
    crate::support::drives(&[howl_ui::flows::VOICE_OFF]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer =
        |name: &str, channel| Peer::join(&dirs.path().join(name), addr, key, name, channel, false);
    let (alan, xu) = (peer("阿岚", 0), peer("老许", 1));
    let (hall, games) = (alan.channel, xu.channel);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    until(&mut app, "the call", |a| {
        named(a, "离开语音").is_some() && named(a, "已连接，大厅 / 杭州").is_some()
    });
    assert_eq!(in_tree(&app, "id:not-in-voice"), 0, "everyone in voice");

    // 离开语音: the link stays; the call bar, the voice line and this
    // user's card go, and this user shows under 不在语音.
    app.press("role:button[离开语音]").unwrap();
    until(&mut app, "out of voice", |a| {
        a.screen().layout("id:call").unwrap().is_none()
            && a.screen().count("id:not-in-voice >> text:林舟").unwrap() == 1
            && named(a, "加入语音").is_some()
    });
    assert!(
        named(&app, "已连接，大厅 / 杭州").is_none(),
        "no voice line"
    );
    assert_eq!(app.screen().count("id:people >> text:林舟").unwrap(), 0);
    assert_eq!(app.screen().count("id:people >> text:阿岚").unwrap(), 1);
    assert!(named(&app, "不在语音").is_some());

    // 查看消息 shows a channel's chat, and the stage its voice; nothing
    // moves, and a message goes there.
    app.right_click("id:tree >> role:button[游戏开黑]").unwrap();
    let items: Vec<_> = (app.menu().expect("the channel's menu").into_iter())
        .map(|e| e.label)
        .collect();
    assert_eq!(items, ["查看消息"]);
    app.choose_menu_item("查看消息").unwrap();
    until(&mut app, "游戏开黑's chat", |a| {
        selected(a, "游戏开黑")
            && a.screen().layout("id:chat-panel").unwrap().is_some()
            && a.screen().count("id:people >> text:老许").unwrap() == 1
    });
    assert_eq!(xu.sees_in("林舟"), Some(hall), "no move");
    app.type_text("id:message", "我在外面看着").unwrap();
    app.submit("id:message").unwrap();
    until(&mut app, "the message sent", |a| {
        nodes(a).iter().any(|n| n.name.ends_with("：我在外面看着"))
    });
    assert_eq!(xu.sees_in("林舟"), Some(hall), "still no move");

    // 加入语音 joins the voice of the channel shown.
    app.press("id:join-voice").unwrap();
    until(&mut app, "in 游戏开黑's voice", |a| {
        named(a, "离开语音").is_some()
            && named(a, "已连接，游戏开黑 / 杭州").is_some()
            && a.screen().count("id:not-in-voice").unwrap() == 0
    });
    until(&mut app, "老许 sees the move", |_| {
        xu.sees_in("林舟") == Some(games)
    });

    // In voice, 查看消息 shows another channel's chat; the call stays.
    app.right_click("id:tree >> role:button[大厅]").unwrap();
    let items: Vec<_> = (app.menu().expect("the channel's menu").into_iter())
        .map(|e| e.label)
        .collect();
    assert_eq!(items, ["查看消息"]);
    app.choose_menu_item("查看消息").unwrap();
    until(&mut app, "大厅's chat", |a| selected(a, "大厅"));
    assert!(
        named(&app, "已连接，游戏开黑 / 杭州").is_some(),
        "the call stays"
    );
    app.type_text("id:message", "给大厅").unwrap();
    app.submit("id:message").unwrap();
    until(&mut app, "said in 大厅", |a| {
        nodes(a).iter().any(|n| n.name.ends_with("：给大厅"))
    });
    assert_eq!(alan.sees_in("林舟"), Some(games), "the voice stays");

    // Out of voice, a channel pressed joins its voice, with the call, and
    // leaves the chat panel as it was.
    app.press("role:button[离开语音]").unwrap();
    until(&mut app, "out of voice again", |a| {
        a.screen().layout("id:call").unwrap().is_none() && named(a, "加入语音").is_some()
    });
    app.press("id:chat-toggle").unwrap();
    until(&mut app, "the chat closed", |a| {
        a.screen().layout("id:chat-panel").unwrap().is_none()
    });
    app.press("id:tree >> role:button[大厅]").unwrap();
    until(&mut app, "in 大厅's voice", |a| {
        named(a, "离开语音").is_some()
            && named(a, "已连接，大厅 / 杭州").is_some()
            && a.screen().count("id:not-in-voice").unwrap() == 0
    });
    assert!(
        app.screen().layout("id:chat-panel").unwrap().is_none(),
        "the chat stays closed"
    );
    until(&mut app, "阿岚 sees the move", |_| {
        alan.sees_in("林舟") == Some(hall)
    });
}

/// Drives `flows::STATUS`.
#[test]
fn a_status_shows_as_a_dot_with_its_text_on_hover() {
    crate::support::drives(&[howl_ui::flows::STATUS]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let bob = Peer::join(&dirs.path().join("Bob"), addr, key, "Bob", 0, false);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    until(&mut app, "the room", |a| {
        status_of(a, "Bob").as_deref() == Some("在线")
    });
    assert_eq!(in_tree(&app, "id:status-dot"), 0, "在线 shows no dot");
    let p = palette();
    let dot = |a: &Headless| {
        let style = (a.screen()).view_style("id:tree >> id:status-dot").unwrap();
        style.and_then(|s| s.background_color)
    };

    // Others' choice: 暂离 in amber, 请勿打扰 in red with its text, which
    // the row's hover says.
    bob.client.act(Action::SetAvailability(Availability::Away));
    until(&mut app, "Bob away", |a| {
        status_of(a, "Bob").as_deref() == Some("暂离") && in_tree(a, "id:status-dot") == 1
    });
    assert_eq!(dot(&app), Some(packed(p.presence_away)));
    bob.client.act(Action::SetAvailability(Availability::Busy));
    bob.client.act(Action::SetNote(Some("开会".into())));
    until(&mut app, "Bob busy", |a| {
        status_of(a, "Bob").as_deref() == Some("请勿打扰 · 开会")
    });
    assert_eq!(dot(&app), Some(packed(p.presence_busy)));
    app.hover("id:tree >> role:button[Bob]").unwrap();
    until(&mut app, "the hover", |a| {
        a.screen().texts().contains(&"请勿打扰 · 开会")
    });

    // This user's own: the dock's avatar offers the three, the one chosen
    // checked, then the text and 个人资料.
    let menu = |a: &mut Driver| {
        a.press("id:dock-avatar").unwrap();
        a.menu().expect("the status menu")
    };
    let entries = menu(&mut app);
    let labels: Vec<_> = entries.iter().map(|e| e.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "在线",
            "暂离",
            "请勿打扰，不显示消息通知",
            "设置状态文字…",
            "个人资料…"
        ]
    );
    assert_eq!(entries[0].checked, Some(true));
    assert_eq!(entries[2].checked, Some(false));
    app.choose_menu_item("请勿打扰").unwrap();
    until(&mut app, "this user busy", |a| {
        status_of(a, "林舟（你）").as_deref() == Some("请勿打扰")
            && a.screen().count("id:own >> id:status-dot").unwrap() == 1
            && status_of(a, "状态").as_deref() == Some("请勿打扰")
    });
    assert_eq!(menu(&mut app)[2].checked, Some(true));
    app.choose_menu_item("设置状态文字…").unwrap();
    // The field has the focus: keys go to it with no press there.
    app.wait_id("label:状态文字");
    app.settle();
    app.press_keys(&["a"]).unwrap();
    assert_eq!(
        app.screen().input_text("label:状态文字").unwrap(),
        Some("a")
    );
    app.clear("label:状态文字").unwrap();
    app.type_text("label:状态文字", "  午饭 ").unwrap();
    app.submit("label:状态文字").unwrap();
    until(&mut app, "the text", |a| {
        status_of(a, "林舟（你）").as_deref() == Some("请勿打扰 · 午饭")
    });
    // Empty clears it; 在线 takes the dot away.
    app.clear("label:状态文字").unwrap();
    app.submit("label:状态文字").unwrap();
    app.press_window_close("settings").unwrap();
    let _ = menu(&mut app);
    app.choose_menu_item("在线").unwrap();
    until(&mut app, "this user online", |a| {
        status_of(a, "林舟（你）").as_deref() == Some("在线")
            && a.screen().count("id:own >> id:status-dot").unwrap() == 0
    });
}
