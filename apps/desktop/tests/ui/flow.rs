//! The window's flows on NSH's headless driver, against a local server
//! with people in it: join, the mic, the sound, chat, one person's volume
//! and leaving. Everything is found the way assistive technology finds it.

use crate::support::drive::{
    Driver, Inks, WAIT, WIDTH, ink_of_text, named, nodes, open_chat, packed, palette, place,
    pressed, stage_middle, start, until,
};
use crate::support::{Peer, server};
use howl_client::Action;
use howl_ui::theme;
use nsh_core::Checked;
use nsh_core::prelude::*;

/// Drives `flows::JOIN`, `flows::MUTE`, `flows::SOUND_OFF`, `flows::CHAT_SEND`,
/// `flows::PERSON_VOLUME` and `flows::LEAVE`.
#[test]
fn join_mute_sound_off_chat_volume_and_leave() {
    crate::support::drives(&[
        howl_ui::flows::CHAT_SEND,
        howl_ui::flows::JOIN,
        howl_ui::flows::LEAVE,
        howl_ui::flows::MUTE,
        howl_ui::flows::PERSON_VOLUME,
        howl_ui::flows::SOUND_OFF,
    ]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = |name: &str, channel, talking| {
        Peer::join(&dirs.path().join(name), addr, key, name, channel, talking)
    };
    let peers = [
        peer("阿岚", 0, true),
        peer("Bob", 0, false),
        peer("老许", 1, false),
    ];
    peers[1].client.act(Action::SetMuted(true));
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    let inks = Inks::watch(&mut app);

    until(&mut app, "the room", |a| {
        named(a, "大厅").is_some()
            && named(a, "阿岚，正在说话").is_some()
            && named(a, "Bob，已闭麦").is_some()
    });
    // Bob's row in the tree swaps its mark from mic off to sound off.
    let marks = |a: &nsh_testing::Headless, id: &str| {
        a.screen()
            .layout(&format!("id:tree >> id:{id}"))
            .unwrap()
            .is_some()
    };
    assert!(marks(&app, "mic-off"));
    peers[1].client.act(Action::SetSoundOff(true));
    until(&mut app, "Bob's sound off", |a| {
        named(a, "Bob，已关闭声音").is_some() && marks(a, "headphones-off") && !marks(a, "mic-off")
    });

    // The call bar floats at the stage's foot, in its middle: 麦克风,
    // 声音, 共享屏幕, 离开语音 and ⌃. The dock at the window's bottom left
    // holds the name and says where the call is.
    let (stage_x, stage_y, stage_w, stage_h) = place(&app, "id:stage");
    let (bar_x, bar_y, bar_w, bar_h) = place(&app, "id:call");
    let off_middle = bar_x + bar_w / 2.0 - (stage_x + stage_w / 2.0);
    assert!(
        off_middle.abs() <= 0.5,
        "the bar centered, {off_middle} off"
    );
    assert_eq!(
        bar_y + bar_h,
        stage_y + stage_h - theme::CALL_BAR_BOTTOM,
        "the bar at the stage's foot"
    );
    for control in ["mic", "headphones", "share", "leave", "audio"] {
        let (x, y, w, h) = place(&app, &format!("id:call >> id:{control}"));
        assert!(x >= bar_x && x + w <= bar_x + bar_w, "{control} in the bar");
        assert!(y >= bar_y && y + h <= bar_y + bar_h, "{control} in the bar");
    }
    let (x, y, w, _) = place(&app, "id:settings");
    assert!(x + w <= theme::SIDEBAR_WIDTH, "the dock under the column");
    assert!(y > stage_y + stage_h / 2.0, "the dock at the bottom");
    assert!(named(&app, "大厅，杭州").is_some());
    let p = palette();
    let fill = |a: &nsh_testing::Headless, id: &str| {
        let style = a.screen().view_style(&format!("id:{id}")).unwrap();
        style.and_then(|s| s.background_color)
    };
    // Red means leaving or a voice off, and the accent means speech: 离开语音
    // is red, the open mic neutral, and a speaker's name in the accent.
    assert_eq!(inks.of(&app, "id:leave"), [packed(p.danger_on)]);
    assert_eq!(fill(&app, "leave"), Some(packed(p.danger)));
    assert_eq!(inks.of(&app, "id:mic"), [packed(p.text_primary)]);
    assert_eq!(fill(&app, "mic"), Some(packed(p.fill_key)));
    assert_eq!(
        ink_of_text(&app, "id:tree >> text:阿岚"),
        packed(p.accent_text)
    );
    assert_eq!(
        ink_of_text(&app, "id:tree >> text:Bob"),
        packed(p.text_secondary)
    );
    // Speech shows on the people, never on the server's mark in the rail.
    let rail_value = (nodes(&app).into_iter())
        .find(|n| n.role == Some(AccessibilityRole::Button) && n.name == "杭州")
        .and_then(|n| n.value)
        .unwrap_or_default();
    assert!(!rail_value.contains("正在说话"), "{rail_value}");
    // This user and the dock's keys keep their places in a call or out of
    // it.
    let dock = |a: &Driver| ["id:dock-avatar", "id:bell", "id:settings"].map(|part| place(a, part));
    let in_call = dock(&app);

    // The mic: the button says what pressing does, and its state is on.
    assert_eq!(pressed(&app, "闭麦"), Some(Checked::False));
    let mic = app.screen().layout("id:mic").unwrap();
    app.press("role:button[闭麦]").unwrap();
    until(&mut app, "the mic off", |a| {
        pressed(a, "取消闭麦") == Some(Checked::True)
    });
    assert_eq!(inks.of(&app, "id:mic"), [packed(p.danger_on)]);
    assert_eq!(fill(&app, "mic"), Some(packed(p.danger)));
    let moved = app.screen().layout("id:mic").unwrap();
    assert_eq!(
        moved.map(|l| l.bounds),
        mic.map(|l| l.bounds),
        "the button keeps its place"
    );
    assert!(
        named(&app, "林舟（你），已闭麦").is_some(),
        "my own row shows it"
    );
    app.press("role:button[取消闭麦]").unwrap();
    until(&mut app, "the mic on", |a| {
        pressed(a, "闭麦") == Some(Checked::False)
    });

    // Sound off also closes the mic; sound on brings it back as it was.
    app.press("role:button[关闭声音]").unwrap();
    until(&mut app, "the sound off", |a| {
        pressed(a, "打开声音") == Some(Checked::True)
            && pressed(a, "取消闭麦") == Some(Checked::True)
    });
    assert!(named(&app, "林舟（你），已关闭声音").is_some());
    app.press("role:button[打开声音]").unwrap();
    until(&mut app, "the sound on", |a| {
        pressed(a, "关闭声音") == Some(Checked::False) && pressed(a, "闭麦") == Some(Checked::False)
    });

    // The chat starts closed; its toggle opens it. Enter sends to this
    // channel, the field empties, and the message is sent.
    assert!(app.screen().layout("id:chat-panel").unwrap().is_none());
    open_chat(&mut app);
    app.type_text("id:message", "我先进来等你们").unwrap();
    app.submit("id:message").unwrap();
    until(&mut app, "the message sent", |a| {
        nodes(a)
            .iter()
            .any(|n| n.name.ends_with("：我先进来等你们"))
    });
    assert_eq!(app.screen().input_text("id:message").unwrap(), Some(""));
    let rows = nodes(&app)
        .into_iter()
        .filter(|n| n.name.contains("：我先进来等你们"))
        .count();
    assert_eq!(rows, 1, "one Enter sends one message");

    // A long chat: the newest message shows at the bottom, also when the
    // list reuses its rows for it.
    for i in 0..99 {
        peers[1].say(&format!("row{i:03}"));
    }
    let shows_row = |a: &nsh_testing::Headless, i: u32| {
        nodes(a)
            .iter()
            .any(|n| n.name.ends_with(&format!("：row{i:03}")))
    };
    until(&mut app, "row 98", |a| shows_row(a, 98));
    peers[1].say("row099");
    until(&mut app, "row 99 at the bottom", |a| shows_row(a, 99));

    // The chat is the card's right panel, the field inside its margins.
    let (panel_x, _, panel_w, _) = place(&app, "id:chat-panel");
    assert_eq!(panel_w, theme::CHAT_WIDTH);
    assert_eq!(panel_x + panel_w, WIDTH - theme::CARD_INSET);
    let (x, _, w, _) = place(&app, "id:composer");
    assert!(
        x >= panel_x && x + w <= panel_x + panel_w,
        "the field in the panel"
    );

    // The stage: a card for each person in this user's channel. A card
    // opens the person's popover, as their row in the tree does.
    let cards = |a: &nsh_testing::Headless, name: &str| {
        a.screen()
            .count(&format!("id:people >> text:{name}"))
            .unwrap()
    };
    assert_eq!(cards(&app, "林舟"), 1);
    assert_eq!(cards(&app, "Bob"), 1);
    assert_eq!(
        cards(&app, "老许"),
        0,
        "one in another channel is only in the tree"
    );
    let bob = (nodes(&app).into_iter())
        .find(|n| n.name.starts_with("Bob，"))
        .unwrap()
        .name;
    app.press(&format!("id:people >> role:button[{bob}]"))
        .unwrap();
    until(&mut app, "the popover from the card", |a| {
        named(a, "Bob的音量").is_some()
    });
    app.press_key("escape").unwrap();
    until(&mut app, "the popover closed", |a| {
        named(a, "Bob的音量").is_none()
    });
    // The header's toggle closes the chat, and the stage takes its place.
    let toggle = |a: &nsh_testing::Headless| pressed(a, "隐藏聊天").or(pressed(a, "显示聊天"));
    assert_eq!(toggle(&app), Some(Checked::True));
    assert_eq!(place(&app, "id:stage").2, stage_w - theme::CHAT_WIDTH);
    app.press("id:chat-toggle").unwrap();
    app.wait_for_gone("id:chat-panel", WAIT).unwrap();
    assert_eq!(toggle(&app), Some(Checked::False));
    assert_eq!(place(&app, "id:stage").2, stage_w);
    open_chat(&mut app);

    // Join another channel: the title and the dock follow.
    app.press("role:button[游戏开黑]").unwrap();
    until(&mut app, "the join", |a| {
        nodes(a)
            .iter()
            .any(|n| n.expanded.is_some() && n.name.starts_with("游戏开黑，"))
    });
    assert!(nodes(&app).iter().any(|n| {
        n.role == Some(AccessibilityRole::Button) && n.name == "游戏开黑" && n.selected
    }));
    until(&mut app, "the dock in 游戏开黑", |a| {
        named(a, "游戏开黑，杭州").is_some()
    });

    // Another person's row is a button, in the tree and on the stage;
    // this user's is not.
    let buttons = |name: &str| {
        nodes(&app)
            .iter()
            .filter(|n| n.role == Some(AccessibilityRole::Button) && n.name == name)
            .count()
    };
    assert_eq!(buttons("老许"), 2);
    assert_eq!(buttons("林舟（你）"), 0);
    // One person, for this user only: a click on their row opens it
    // beside the row.
    app.press("id:tree >> role:button[老许]").unwrap();
    until(&mut app, "the popover", |a| {
        nodes(a)
            .iter()
            .any(|n| n.role == Some(AccessibilityRole::Adjustable) && n.name == "老许的音量")
    });
    let (_, row_y, _, row_h) = place(&app, "id:tree >> role:button[老许]");
    let (pop_x, pop_y, _, pop_h) = place(&app, "id:popover");
    assert!(pop_x >= theme::SPACE_4, "inside the window");
    assert!(
        pop_y <= row_y + row_h && row_y <= pop_y + pop_h,
        "the popover at {pop_y}..{}, the row at {row_y}",
        pop_y + pop_h
    );
    let shows = |a: &nsh_testing::Headless, db: &str| a.screen().texts().contains(&db);
    assert!(shows(&app, "0 dB"));
    // The 0 dB tick sits a hairline under the track, which the slider
    // centers.
    let (_, slider_y, _, _) = place(&app, "id:volume");
    let (_, tick_y, _, _) = place(&app, "id:zero");
    assert_eq!(
        tick_y - slider_y,
        (theme::SLIDER + theme::TRACK) / 2.0 + 1.0
    );
    // A drag steps in whole dB, the slider's width for 40. The double click that
    // puts it back to 0 is read from mouse releases, which the driver does
    // not send for the primary button.
    let ten_db = place(&app, "id:volume").2 / 4.0;
    app.drag(
        "label:老许的音量",
        Point::new(Points(-ten_db), Points(0.0)),
        nsh_testing::DragOptions::default(),
    )
    .unwrap();
    until(&mut app, "the level lowered", |a| shows(a, "\u{2212}10 dB"));
    app.press("role:switch[只对我静音]").unwrap();
    until(&mut app, "the mute for me", |a| {
        named(a, "只对我静音").is_some_and(|n| n.checked == Some(Checked::True))
    });
    app.press_key("escape").unwrap();
    until(&mut app, "the popover closed", |a| {
        named(a, "只对我静音").is_none()
    });
    // A right-click opens the same popover; it closes with a person who
    // goes.
    app.right_click("id:tree >> role:button[老许]").unwrap();
    app.wait_for_within("role:switch[只对我静音]", WAIT)
        .unwrap();
    peers[2].client.act(Action::Disconnect(key));
    until(&mut app, "the popover gone with 老许", |a| {
        named(a, "只对我静音").is_none() && named(a, "老许").is_none()
    });

    // 断开连接 in the server menu disconnects: the call bar goes, and the
    // stage shows this user's card in its middle, with the name to join
    // with and 加入. A draft waits for the room; the field takes nothing
    // while there is none.
    app.type_text("id:message", "回来再发").unwrap();
    app.press("id:server").unwrap();
    app.choose_menu_item("断开连接").unwrap();
    app.wait_id("role:button[加入]");
    assert!(
        app.submit("id:message").is_err() || {
            app.wait(std::time::Duration::from_millis(100)).unwrap();
            !nodes(&app).iter().any(|n| n.name.contains("：回来再发"))
        }
    );
    assert!(app.screen().layout("id:call").unwrap().is_none());
    assert_eq!(dock(&app), in_call);
    let (x, _, w, _) = place(&app, "id:name");
    assert_eq!(x + w / 2.0, stage_middle(&app));
    assert_eq!(app.screen().input_text("id:name").unwrap(), Some("林舟"));
    app.press("role:button[加入]").unwrap();
    app.wait_id("role:button[离开语音]");
    // A new link starts in the first channel; the draft is 游戏开黑's.
    app.wait_id("role:button[游戏开黑]");
    app.press("role:button[游戏开黑]").unwrap();
    until(&mut app, "the draft back", |a| {
        a.screen().input_text("id:message").unwrap() == Some("回来再发")
    });
}
