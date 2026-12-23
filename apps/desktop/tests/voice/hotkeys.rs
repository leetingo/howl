//! 闭麦快捷键 and 关闭声音快捷键 on the desktop: bound from 语音 settings
//! in the voice mode, the first binding asks for access, each press
//! toggles what the call bar's keys toggle, and a key chosen for one row
//! leaves the other.

use crate::support::drive::{named, picked, place, pressed, until};
use crate::support::keys::{Fake, bind, in_room, open_voice_settings};
use howl_client::trigger::{Access, Hotkey, Key, Report, Trigger};
use howl_ui::theme;
use nsh_core::Checked;
use nsh_core::platform::Os;

const F14: u16 = 0x69;

#[test]
fn the_mute_and_deafen_keys_bind_in_the_voice_mode_and_toggle() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::default();
    let mut app = in_room(Os::MacOs, dir.path(), &fake);
    open_voice_settings(&mut app);
    assert_eq!(picked(&app, "输入模式").as_deref(), Some("语音激活"));
    assert!(named(&app, "说话按键").is_none());
    assert_eq!(picked(&app, "闭麦快捷键").as_deref(), Some("未设置"));
    assert_eq!(picked(&app, "关闭声音快捷键").as_deref(), Some("未设置"));
    // No key bound: no listener, so no access check and no ask.
    assert!(fake.told(|t| t.sink.is_none()));

    // The first binding starts the listener; the system asks then.
    app.press("role:button[闭麦快捷键]").unwrap();
    until(&mut app, "a listener", |_| {
        fake.told(|t| t.sink.is_some()) && fake.capturing().is_some()
    });
    fake.report(Report::Access(Access::Undetermined));
    until(&mut app, "the system asked", |_| {
        fake.told(|t| t.asked) == 1
    });
    fake.report(Report::Access(Access::Ready));
    let request = fake.capturing().unwrap();
    let trigger = Trigger::Key(Key::from_usage(F14).unwrap());
    fake.report(Report::Captured { request, trigger });
    until(&mut app, "F14 mutes", |a| {
        picked(a, "闭麦快捷键").as_deref() == Some("F14")
    });
    // Bound or not, a field is as wide as the column, 清除 inside it.
    let (bound, unbound) = (place(&app, "id:mute-key"), place(&app, "id:deafen-key"));
    assert_eq!((bound.0, bound.2), (unbound.0, unbound.2));
    assert_eq!(bound.2, theme::VALUE_WIDTH);
    let (key, clear) = (
        place(&app, "id:mute-key >> text:F14"),
        place(&app, "id:clear-mute-key"),
    );
    assert!(key.0 + key.2 <= clear.0, "{key:?} before {clear:?}");
    assert!(
        clear.0 + clear.2 < bound.0 + bound.2,
        "{clear:?} in {bound:?}"
    );
    assert!(bound.1 <= clear.1 && clear.1 + clear.3 <= bound.1 + bound.3);

    app.press_window_close("settings").unwrap();
    fake.report(Report::Down(Hotkey::Mute));
    until(&mut app, "muted by the key", |a| {
        pressed(a, "取消闭麦") == Some(Checked::True)
    });
    fake.report(Report::Up(Hotkey::Mute));
    fake.report(Report::Down(Hotkey::Mute));
    until(&mut app, "unmuted by the key", |a| {
        pressed(a, "闭麦") == Some(Checked::False)
    });

    // The same key for 关闭声音快捷键 leaves 闭麦快捷键.
    open_voice_settings(&mut app);
    bind(&mut app, &fake, "关闭声音快捷键", F14);
    until(&mut app, "F14 moved", |a| {
        picked(a, "关闭声音快捷键").as_deref() == Some("F14")
            && picked(a, "闭麦快捷键").as_deref() == Some("未设置")
    });
    app.press_window_close("settings").unwrap();
    fake.report(Report::Down(Hotkey::Deafen));
    until(&mut app, "deafened by the key", |a| {
        pressed(a, "打开声音") == Some(Checked::True)
    });
    fake.report(Report::Down(Hotkey::Deafen));
    until(&mut app, "the sound back", |a| {
        pressed(a, "关闭声音") == Some(Checked::False)
    });

    open_voice_settings(&mut app);
    app.press("id:clear-deafen-key").unwrap();
    until(&mut app, "no key", |a| {
        picked(a, "关闭声音快捷键").as_deref() == Some("未设置")
            && a.screen().count("id:clear-deafen-key").unwrap() == 0
    });
}
