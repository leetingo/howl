//! A first invite stays editable until the user joins.

use crate::support::drive::{Driver, engine, named, place, start, until};
use crate::support::server;
use howl_desktop::Invite;
use nsh_core::Checked;
use nsh_core::platform::Os;
use nsh_core::time::Clock;
use std::time::{Duration, SystemTime};

fn points_to(app: &Driver, selector: &str) {
    let (x, y, _, _) = place(app, "id:guide-cursor");
    let (left, top, w, h) = place(app, selector);
    assert!(
        (left..left + w).contains(&x) && (top..top + h).contains(&y),
        "{selector}: ({x}, {y}) outside ({left}, {top}, {w}, {h})"
    );
}

#[test]
fn the_launch_mark_leaves_in_under_half_a_second_and_stays_gone_on_reopen() {
    for os in [Os::MacOs, Os::Windows] {
        let dirs = tempfile::tempdir().unwrap();
        let mut config = engine(os, crate::support::first_launch(dirs.path().join("me")));
        config.clock = Clock::manual(SystemTime::now());
        let mut app = Driver::launch(config);
        app.wait_id("id:launch");
        app.wait(Duration::from_millis(150)).unwrap();
        assert_eq!(app.count("id:launch"), 1, "{os:?}");
        app.type_text("id:name", "林舟").unwrap();
        assert_eq!(app.screen().input_text("id:name").unwrap(), Some("林舟"));
        app.wait(Duration::from_millis(330)).unwrap();
        assert_eq!(app.count("id:launch"), 0, "{os:?}");
        app.wait_id("id:welcome");
        app.press_window_close("main").unwrap();
        app.reopen().unwrap();
        app.wait_id("id:welcome");
        assert_eq!(app.count("id:launch"), 0);
    }
}

#[test]
fn first_launch_waits_for_the_input_method_before_pointing_to_continue() {
    let dirs = tempfile::tempdir().unwrap();
    let mut config = engine(
        Os::MacOs,
        crate::support::first_launch(dirs.path().join("me")),
    );
    config.clock = Clock::manual(SystemTime::now());
    let mut app = Driver::launch(config);
    app.wait_id("id:guide-cursor");
    app.type_text("id:name", "小").unwrap();
    app.compose("id:name", "man").unwrap();
    app.wait(Duration::from_secs(2)).unwrap();
    points_to(&app, "id:name-row");
    assert_eq!(app.count("id:guide-next"), 0);
    app.type_text("id:name", "满").unwrap();
    app.wait(Duration::from_secs(1)).unwrap();
    points_to(&app, "id:guide-next");
    app.press("id:guide-next").unwrap();
    points_to(&app, "id:paste");
    app.type_text("id:address", "voice.example.org").unwrap();
    app.submit("id:address").unwrap();
    points_to(&app, "id:mute-row");
    app.press("role:button[保持开麦]").unwrap();
    points_to(&app, "id:join");
    assert_eq!(
        named(&app, "加入时闭麦").unwrap().checked,
        Some(Checked::False)
    );
}

#[test]
fn first_launch_checks_the_form_and_joins_muted_on_enter() {
    crate::support::drives(&[howl_ui::flows::FIRST_LAUNCH]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::first_launch(dirs.path().join("me")));
    app.wait_id("role:button[加入]");
    app.wait_id("role:header[欢迎来到 Howl]");
    for absent in ["id:add", "id:call", "id:key", "id:voice-line"] {
        assert_eq!(app.count(absent), 0, "{absent}");
    }
    let (left, _, width, _) = place(&app, "id:welcome-art");
    assert!(width > 0.0);
    assert!(place(&app, "id:name-row").0 > left + width);
    assert!(app.named("加入").unwrap().disabled);
    app.wait_id("id:guide-cursor");
    assert_eq!(place(&app, "id:guide-veil"), place(&app, "id:welcome"));
    points_to(&app, "id:name-row");
    app.press("id:settings").unwrap();
    app.press("role:tab[通用]").unwrap();
    app.wait_id("role:header[通用]");
    app.press_window_close("settings").unwrap();

    app.type_text("id:name", "林舟").unwrap();
    app.wait_id("id:guide-next");
    app.submit("id:name").unwrap();
    points_to(&app, "id:address-row");
    app.type_text("id:address", &addr.to_string()).unwrap();
    app.wait_id("id:key");
    assert!(!app.named("加入").unwrap().disabled);
    app.type_text("id:key", "abc").unwrap();
    app.wait_id("text:密钥无效");
    points_to(&app, "id:key-row");
    assert!(app.named("加入").unwrap().disabled);
    app.clear("id:address").unwrap();
    app.type_text("id:address", "voice.example.org").unwrap();
    assert_eq!(app.screen().input_text("id:key").unwrap(), Some(""));

    let invite = Invite {
        addr: addr.to_string(),
        key,
        token: Some(crate::support::invite(addr)),
        channel: Some("大厅".into()),
    };
    app.set_clipboard(Some(invite.link()));
    app.press("id:paste").unwrap();
    app.wait_id("text:语音频道 · 大厅");
    assert!(app.screen().shows(&addr.to_string()));
    app.press("id:invite-preview").unwrap();
    assert_eq!(app.count("id:invite-preview"), 0);
    assert_eq!(
        app.screen().input_text("id:address").unwrap(),
        Some(invite.link().as_str())
    );
    assert_eq!(app.count("id:key"), 0);
    app.clear("id:name").unwrap();
    app.type_text("id:name", &"长".repeat(33)).unwrap();
    app.wait_id("text:名字不可用");
    assert!(app.named("加入").unwrap().disabled);
    assert_eq!(app.count("id:add"), 0);
    app.clear("id:name").unwrap();
    assert!(app.named("名字不可用").is_none());
    app.type_text("id:name", "林舟").unwrap();
    app.press("id:guide-next").unwrap();
    points_to(&app, "id:mute-row");
    let (_, y, _, h) = place(&app, "id:guide-next");
    assert!(y + h <= place(&app, "id:name-row").1);
    app.press("role:switch[加入时闭麦]").unwrap();
    until(&mut app, "muted before joining", |a| {
        named(a, "加入时闭麦").is_some_and(|n| n.checked == Some(Checked::True))
    });
    points_to(&app, "id:join");
    app.submit("id:address").unwrap();
    until(&mut app, "in the room with the microphone muted", |a| {
        named(a, "大厅").is_some() && named(a, "取消闭麦").is_some()
    });
    assert_eq!(app.count("id:welcome"), 0);
    assert_eq!(app.count("id:add"), 1);
    app.wait_id("id:guide-veil");
    points_to(&app, "id:own");
    app.press("id:settings").unwrap();
    for page in ["语音", "通知", "外观", "身份", "通用"] {
        app.wait_id(&format!("role:header[{page}]"));
        assert_eq!(app.count("id:guide-veil"), 1);
        assert_eq!(app.count("id:guide-cursor"), 1);
        app.press("id:guide-next").unwrap();
    }
    assert_eq!(app.count("id:guide-veil"), 0);
    assert_eq!(app.count("role:header[通用]"), 0);
    assert_eq!(app.count("id:guide-cursor"), 0);
    assert!(app.named("取消闭麦").is_some());
}

#[test]
fn first_launch_resumes_and_the_avatar_starts_at_voice_once() {
    let dirs = tempfile::tempdir().unwrap();
    let config = || crate::support::first_launch(dirs.path().join("me"));
    let mut app = start(config());
    app.wait_id("id:guide-cursor");
    drop(app);

    let (addr, key) = server();
    let link = Invite {
        addr: addr.to_string(),
        key,
        token: Some(crate::support::invite(addr)),
        channel: None,
    }
    .link();
    let mut app = crate::support::drive::start_with_link(config(), &link);
    app.wait_id("id:guide-cursor");
    app.type_text("id:name", "林舟").unwrap();
    app.press("id:join").unwrap();
    app.wait_id("id:dock-avatar");
    app.wait_id("text:大厅");
    drop(app);

    let mut app = start(config());
    app.wait_id("id:dock-avatar");
    app.wait_id("id:guide-veil");
    points_to(&app, "id:own");
    app.press("id:dock-avatar").unwrap();
    app.wait_id("role:header[语音]");
    app.press("id:guide-next").unwrap();
    app.wait_id("role:header[通知]");
    app.press("role:tab[外观]").unwrap();
    app.press("id:settings").unwrap();
    app.wait_id("role:header[外观]");
    app.press_window_close("settings").unwrap();
    app.press("id:dock-avatar").unwrap();
    app.wait_id("role:header[身份]");
    assert_eq!(app.count("id:guide-veil"), 0);
    drop(app);

    let mut app = start(config());
    app.wait_id("id:dock-avatar");
    app.wait_id("text:大厅");
    assert_eq!(app.count("id:guide-cursor"), 0);
}

#[test]
fn first_launch_skip_keeps_the_draft_and_does_not_repeat() {
    let dirs = tempfile::tempdir().unwrap();
    let config = || crate::support::first_launch(dirs.path().join("me"));
    let mut win = engine(Os::Windows, config());
    win.environment.reduce_motion = true;
    let mut app = Driver::launch(win);
    app.wait_id("id:guide-cursor");
    assert_eq!(app.count("id:launch"), 0);
    app.type_text("id:name", "林舟").unwrap();
    points_to(&app, "id:name-row");
    app.press("id:guide-next").unwrap();
    points_to(&app, "id:paste");
    app.press("id:guide-skip").unwrap();
    assert_eq!(app.count("id:guide-cursor"), 0);
    assert_eq!(app.screen().input_text("id:name").unwrap(), Some("林舟"));
    drop(app);
    let mut back = start(config());
    back.wait_id("id:name");
    assert_eq!(back.count("id:guide-skip"), 0);
    assert_eq!(back.count("id:guide-cursor"), 0);
}
