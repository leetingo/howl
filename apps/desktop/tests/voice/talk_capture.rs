//! While a binding of the talk key waits, the settings window keeps every
//! key, so the press that binds does nothing else there. The binding waits
//! only while its row shows, and under secure input the window ends it.

use crate::support::drive::{WAIT, named, picked, place, until};
use crate::support::keys::{Fake, bind, in_room};
use howl_client::trigger::{Access, Key, Report, Trigger};
use howl_ui::{strings, theme};
use nsh_core::platform::Os;
use nsh_core::prelude::{point, px, size};
use nsh_testing::Headless;

const SPACE: u16 = 0x2C;

/// The row asks for a key: the window's own state, which comes from the
/// core after the listener is told.
fn waits(app: &Headless) -> bool {
    picked(app, "说话按键")
        .is_some_and(|v| v == strings::PRESS_A_KEY.get() || v == strings::PRESS_A_MODIFIER.get())
}

/// Starts a binding from the row and waits until the listener hears it
/// and the row shows it: what the window does on leaving the row, or on
/// a second press, follows the row.
fn capture(app: &mut Headless, fake: &Fake) -> u64 {
    app.press("role:button[说话按键]").unwrap();
    until(app, "the capture", |a| {
        fake.capturing().is_some() && waits(a)
    });
    fake.capturing().unwrap()
}

fn open_voice_settings(app: &mut Headless) {
    app.press("id:settings").unwrap();
    app.wait_for_within("role:tab[语音]", WAIT).unwrap();
    app.press("role:tab[语音]").unwrap();
}

/// Headless delivers keys to the window's views as a platform does on
/// Linux only, so the capture rule is seen there.
#[test]
fn howl_keeps_its_own_keys_while_a_binding_waits() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::default();
    let mut app = in_room(Os::Linux, dir.path(), &fake);
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[语音]");
    app.press("role:radio[按键说话]").unwrap();
    until(&mut app, "a listener", |_| fake.told(|t| t.sink.is_some()));
    fake.report(Report::Access(Access::Ready));
    // The row binds once the listener's access is in.
    until(&mut app, "access", |a| {
        named(a, "说话按键").is_some_and(|n| !n.disabled)
    });
    let request = capture(&mut app, &fake);
    // Space would press the focused row and Escape close the window: the
    // listener reports the press instead.
    app.press_key("space").unwrap();
    app.press_key("escape").unwrap();
    assert_eq!(fake.capturing(), Some(request));
    assert!(named(&app, "说话按键").is_some(), "settings stay open");
    fake.report(Report::Captured {
        request,
        trigger: Trigger::Key(Key::from_usage(SPACE).unwrap()),
    });
    until(&mut app, "Space bound", |a| {
        picked(a, "说话按键").as_deref() == Some("Space")
    });
    // 清除 unbinds it, and goes with the key.
    app.press("id:clear-talk-key").unwrap();
    until(&mut app, "no key", |a| {
        picked(a, "说话按键").as_deref() == Some("未设置")
            && a.screen().count("id:clear-talk-key").unwrap() == 0
    });
    let request = capture(&mut app, &fake);
    fake.report(Report::Captured {
        request,
        trigger: Trigger::Key(Key::from_usage(SPACE).unwrap()),
    });
    until(&mut app, "Space bound again", |a| {
        picked(a, "说话按键").as_deref() == Some("Space")
    });
    app.press_key("escape").unwrap();
    until(&mut app, "Escape closes settings again", |a| {
        named(a, "说话按键").is_none()
    });

    leaving_the_voice_tab_or_the_window_ends_a_binding(&mut app, &fake);
    under_secure_input_esc_or_the_row_ends_a_binding(&mut app, &fake);
}

/// Another app that turns secure input on puts a line under a key's row with
/// no press here, and the page stays where the user has it. The same line
/// after a press that binds a key comes into view.
#[test]
fn only_a_press_brings_a_keys_problem_into_view() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::default();
    let mut app = in_room(Os::Linux, dir.path(), &fake);
    open_voice_settings(&mut app);
    let key = strings::MUTE_KEY.get();
    let row = format!("role:button[{key}]");
    bind(&mut app, &fake, key, SPACE);
    until(&mut app, "Space bound", |a| {
        picked(a, key).as_deref() == Some("Space")
    });

    // The window ends just under the row, with no room for a line there, as
    // the least window does with a list of devices above.
    let (_, y, _, h) = place(&app, &row);
    let height = y + h + theme::SPACE_4;
    app.set_viewport(size(px(theme::SETTINGS_MIN_WIDTH), px(height)))
        .unwrap();
    app.settle();
    let before = place(&app, &row);
    let line = format!("text:{}", strings::KEYS_HIDDEN.get());
    fake.report(Report::Access(Access::KeysHidden));
    until(&mut app, "keys hidden", |a| {
        a.screen().count(&line).unwrap() == 1
    });
    app.settle();
    assert_eq!(place(&app, &row), before, "the page moved");

    app.press(&row).unwrap();
    until(&mut app, "the capture", |a| {
        picked(a, key).as_deref() == Some(strings::PRESS_A_MODIFIER.get())
    });
    fake.report(Report::Captured {
        request: fake.capturing().unwrap(),
        trigger: Trigger::Key(Key::from_usage(SPACE).unwrap()),
    });
    until(&mut app, "Space bound again", |a| {
        a.screen().count(&line).unwrap() == 1
    });
    app.settle();
    let (_, y, _, h) = place(&app, &line);
    assert!(y + h <= height, "the line at {y}, {h} high");
}

/// While a row waits for a key, another app that turns secure input on changes
/// the row's hint with no press here: the page stays where the user scrolled
/// it.
#[test]
fn a_hint_that_changes_while_a_row_waits_moves_no_page() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::default();
    let mut app = in_room(Os::Linux, dir.path(), &fake);
    open_voice_settings(&mut app);
    app.press("role:radio[按键说话]").unwrap();
    until(&mut app, "a listener", |_| fake.told(|t| t.sink.is_some()));
    fake.report(Report::Access(Access::Ready));
    until(&mut app, "access", |a| {
        named(a, "说话按键").is_some_and(|n| !n.disabled)
    });
    // The window ends under the row, so that the page scrolls, as the least
    // window does with a list of devices.
    let row = "role:button[说话按键]";
    let (_, y, _, h) = place(&app, row);
    app.set_viewport(size(px(theme::SETTINGS_MIN_WIDTH), px(y + 2.0 * h)))
        .unwrap();
    capture(&mut app, &fake);
    app.wheel(row, point(px(0.0), px(3.0 * h))).unwrap();
    app.settle();
    let before = place(&app, row);
    assert!(before.1 < y - 2.0 * h, "scrolled: {before:?}");
    for (access, hint) in [
        (Access::KeysHidden, strings::PRESS_A_MODIFIER),
        (Access::Ready, strings::PRESS_A_KEY),
    ] {
        fake.report(Report::Access(access));
        until(&mut app, "the hint", |a| {
            picked(a, "说话按键").as_deref() == Some(hint.get())
        });
        app.settle();
        assert_eq!(place(&app, row), before, "the page moved at {}", hint.get());
    }
}

/// A binding waits only while its row shows: leaving 语音 or closing the
/// window ends it, and a press the listener reports later binds nothing.
fn leaving_the_voice_tab_or_the_window_ends_a_binding(app: &mut Headless, fake: &Fake) {
    open_voice_settings(app);
    let request = capture(app, fake);
    app.press("role:tab[个人资料]").unwrap();
    until(app, "the capture ended", |_| fake.capturing().is_none());
    fake.report(Report::Captured {
        request,
        trigger: Trigger::Key(Key::from_usage(0x04).unwrap()),
    });
    // Reports come in order: once this one shows, the late press is in.
    fake.report(Report::Access(Access::Denied));
    app.press("role:tab[语音]").unwrap();
    until(app, "the later report", |a| {
        a.screen().texts().contains(&strings::KEYS_DENIED.get())
    });
    assert_eq!(picked(app, "说话按键").as_deref(), Some("Space"));

    fake.report(Report::Access(Access::Ready));
    until(app, "the row binds again", |a| {
        named(a, "说话按键").is_some_and(|n| !n.disabled)
    });
    capture(app, fake);
    app.press_window_close("settings").unwrap();
    until(app, "the capture ended", |_| fake.capturing().is_none());
}

/// While secure input hides keys from the listener, the row asks for a
/// modifier or a mouse button and says why, and the window ends the
/// binding on Esc, staying open, or on a second press of the row.
fn under_secure_input_esc_or_the_row_ends_a_binding(app: &mut Headless, fake: &Fake) {
    open_voice_settings(app);
    fake.report(Report::Access(Access::KeysHidden));
    until(app, "keys hidden", |a| {
        a.screen().texts().contains(&strings::KEYS_HIDDEN.get())
    });
    capture(app, fake);
    until(app, "the row says why", |a| {
        picked(a, "说话按键").as_deref() == Some(strings::PRESS_A_MODIFIER.get())
            && a.screen()
                .texts()
                .contains(&strings::KEYS_HIDDEN_CAPTURE.get())
    });
    app.press_key("escape").unwrap();
    until(app, "Esc ended it", |a| {
        fake.capturing().is_none() && !waits(a)
    });
    assert!(named(app, "说话按键").is_some(), "settings stay open");

    capture(app, fake);
    app.press("role:button[说话按键]").unwrap();
    until(app, "the row ended it", |a| {
        fake.capturing().is_none() && picked(a, "说话按键").as_deref() == Some("Space")
    });
}
