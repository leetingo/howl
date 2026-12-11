//! 按键说话 on the desktop: the mode, the system's access, binding the key,
//! and the talk state on the call bar's mic key, which also talks while
//! held.

use crate::support::drive::{named, picked, pressed, until};
use crate::support::keys::{Fake, in_room};
use howl_client::trigger::{Access, Key, Report, Trigger};
use nsh_core::Checked;
use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_testing::DragOptions;
use nsh_testing::Headless;

fn shows(app: &Headless, line: &str) -> bool {
    app.screen().texts().contains(&line)
}

/// Drives `flows::PUSH_TO_TALK`.
#[test]
fn the_talk_key_binds_from_settings_and_talks_while_held() {
    crate::support::drives(&[howl_ui::flows::PUSH_TO_TALK]);
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::default();
    let mut app = in_room(Os::MacOs, dir.path(), &fake);
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[语音]");
    assert_eq!(picked(&app, "输入模式").as_deref(), Some("语音激活"));
    assert!(named(&app, "说话按键").is_none());

    app.press("role:radio[按键说话]").unwrap();
    until(&mut app, "the key mode, silent", |a| {
        picked(a, "说话按键").as_deref() == Some("未设置")
            && fake.told(|t| t.talk == Some(Some(false)) && t.sink.is_some())
    });
    // The strip over the call bar says why the key does not talk; the
    // mic key holds to talk.
    assert!(named(&app, "请设置说话按键").is_some());
    assert!(named(&app, "按住说话").is_some());

    // macOS asks for Input Monitoring only on the user's press.
    fake.report(Report::Access(Access::Undetermined));
    until(&mut app, "the ask", |a| named(a, "允许").is_some());
    assert!(shows(&app, "需要输入监控权限"));
    assert_eq!(fake.told(|t| t.asked), 0);
    let off = app.press("role:button[说话按键]").unwrap_err();
    assert!(
        off.contains("disabled"),
        "a capture sees nothing before access"
    );
    app.press("role:button[允许]").unwrap();
    until(&mut app, "the system asked", |_| {
        fake.told(|t| t.asked) == 1
    });

    fake.report(Report::Access(Access::Ready));
    until(&mut app, "access", |a| named(a, "允许").is_none());
    app.press("role:button[说话按键]").unwrap();
    until(&mut app, "the capture", |a| {
        picked(a, "说话按键").as_deref() == Some("请按下按键，Esc 取消")
            && fake.capturing().is_some()
    });
    let request = fake.capturing().unwrap();
    let trigger = Trigger::Key(Key::from_usage(0x68).unwrap());
    fake.report(Report::Captured { request, trigger });
    until(&mut app, "F13 bound", |a| {
        picked(a, "说话按键").as_deref() == Some("F13") && named(a, "按住 F13 说话").is_some()
    });

    fake.report(Report::Down);
    until(&mut app, "talking", |a| {
        pressed(a, "按住 F13 说话") == Some(Checked::True)
            && fake.told(|t| t.talk == Some(Some(true)))
    });
    fake.report(Report::Up);
    until(&mut app, "silent again", |a| {
        pressed(a, "按住 F13 说话") == Some(Checked::False)
            && fake.told(|t| t.talk == Some(Some(false)))
    });

    // Held, the mic key talks as the key does, and lets go as it lifts.
    let still = point(px(0.0), px(0.0));
    app.press_window_close("settings").unwrap();
    app.drag_and_hold("id:mic", still, DragOptions::default())
        .unwrap();
    until(&mut app, "talking by the mic key", |a| {
        pressed(a, "按住 F13 说话") == Some(Checked::True)
            && fake.told(|t| t.talk == Some(Some(true)))
    });
    app.drop_held().unwrap();
    until(&mut app, "the mic key let go", |a| {
        pressed(a, "按住 F13 说话") == Some(Checked::False)
            && fake.told(|t| t.talk == Some(Some(false)))
    });
    // The key only talks; ⇧⌘M mutes, and muted, the mic key unmutes.
    app.press_key("mod+shift+m").unwrap();
    until(&mut app, "muted by the shortcut", |a| {
        pressed(a, "取消闭麦") == Some(Checked::True)
    });
    app.press("id:mic").unwrap();
    until(&mut app, "the talk key back", |a| {
        pressed(a, "按住 F13 说话") == Some(Checked::False)
    });
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[语音]");

    // Closing settings ends a capture: no key binds out of sight.
    app.press("role:button[说话按键]").unwrap();
    until(&mut app, "a second capture", |_| fake.capturing().is_some());
    app.press_window_close("settings").unwrap();
    until(&mut app, "the capture ended", |_| {
        fake.capturing().is_none()
    });

    app.press("id:settings").unwrap();
    app.wait_id("role:tab[语音]");
    app.press("role:radio[语音激活]").unwrap();
    until(&mut app, "the voice mode", |a| {
        named(a, "说话按键").is_none() && fake.told(|t| t.talk == Some(None))
    });
    assert!(named(&app, "闭麦").is_some());
}
