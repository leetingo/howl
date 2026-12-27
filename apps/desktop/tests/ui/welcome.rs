//! A first invite stays editable until the user joins.

use crate::support::audio::{FakeAudio, dev};
use crate::support::drive::{Driver, engine, named, place, start, until};
use crate::support::server;
use howl_desktop::Invite;
use howl_ui::core::AudioEvent;
use howl_ui::strings;
use nsh_core::platform::Os;
use nsh_core::prelude::{px, size};
use nsh_core::time::Clock;
use nsh_core::{Checked, MountItem};
use nsh_testing::Headless;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

#[path = "../../../../tests/guide.rs"]
mod guide;
use guide::{guide_clear, points_to};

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
    app.press("role:button[保持麦克风打开]").unwrap();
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
    for absent in ["id:add", "id:call", "id:key", "id:dock-call"] {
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
    let (x, _, w, _) = place(&app, "id:guide-next");
    let (art, _, art_width, _) = place(&app, "id:welcome-art");
    assert!(x >= art && x + w <= art + art_width);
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
    points_to(&app, "id:settings");
    app.press("id:settings").unwrap();
    for (page, words) in [
        ("语音", strings::GUIDE_VOICE),
        ("通知", strings::GUIDE_NOTIFICATIONS),
        ("外观", strings::GUIDE_LOOK),
        ("个人资料", strings::GUIDE_IDENTITY),
        ("通用", strings::GUIDE_GENERAL),
    ] {
        app.wait_id(&format!("role:header[{page}]"));
        until(&mut app, page, |a| a.screen().shows(words.get()));
        assert_eq!(app.count("id:guide-veil"), 1);
        assert_eq!(app.count("id:guide-cursor"), 1);
        app.press("id:guide-next").unwrap();
    }
    assert_eq!(app.count("id:guide-veil"), 0);
    assert_eq!(app.count("role:header[通用]"), 0);
    assert_eq!(app.count("id:guide-cursor"), 0);
    assert!(app.named("取消闭麦").is_some());
}

/// An address no server answers at brings the guide back to it, and 下一步
/// goes on with the same address, for another try.
#[test]
fn the_guide_goes_on_with_an_address_that_failed() {
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::first_launch(dirs.path().join("me")));
    app.wait_id("id:guide-cursor");
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = dead.local_addr().unwrap().to_string();
    drop(dead);
    app.type_text("id:name", "林舟").unwrap();
    app.press("id:guide-next").unwrap();
    app.type_text("id:address", &address).unwrap();
    app.submit("id:address").unwrap();
    points_to(&app, "id:mute-row");
    app.press("role:button[保持麦克风打开]").unwrap();
    points_to(&app, "id:join");
    app.press("id:join").unwrap();
    let refused = |a: &Headless| a.screen().texts().contains(&"无法连接到此地址");
    until(&mut app, "why it failed", refused);
    app.wait_id("id:guide-next");
    app.press("id:guide-next").unwrap();
    points_to(&app, "id:join");
    assert!(!refused(&app));
    app.press("id:join").unwrap();
    until(&mut app, "why the second try failed", refused);
}

#[test]
fn first_launch_resumes_and_settings_start_at_voice_once() {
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
    points_to(&app, "id:settings");
    app.press("id:settings").unwrap();
    app.wait_id("role:header[语音]");
    app.press("id:guide-next").unwrap();
    app.wait_id("role:header[通知]");
    app.press("role:tab[外观]").unwrap();
    app.press("id:settings").unwrap();
    app.wait_id("role:header[外观]");
    app.press_window_close("settings").unwrap();
    // The avatar opens the status menu; its 个人资料… opens 个人资料.
    app.press("id:dock-avatar").unwrap();
    app.choose_menu_item("个人资料…").unwrap();
    app.wait_id("role:header[个人资料]");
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

/// The spotlight's hole glides to the next target for 365 ms, or jumps
/// with reduced motion. The cursor keeps its own move, never the hole's.
#[test]
fn the_spotlight_glides_to_the_next_target_and_the_cursor_moves_on_its_own() {
    for reduce_motion in [false, true] {
        let dirs = tempfile::tempdir().unwrap();
        let mut config = engine(
            Os::MacOs,
            crate::support::first_launch(dirs.path().join("me")),
        );
        config.environment.reduce_motion = reduce_motion;
        let mut app = Driver::launch(config);
        app.wait_id("id:guide-cursor");
        app.type_text("id:name", "林舟").unwrap();
        app.wait_id("id:guide-next");
        let screen = app.screen();
        let hole = screen.id("id:guide-hole").unwrap();
        let cursor = screen.id("id:guide-cursor").unwrap();
        // Each frame the hole and the cursor take, with how long it moves.
        let moves = Arc::new(Mutex::new(Vec::new()));
        let seen = moves.clone();
        app.observe(move |_, batch| {
            let mut run_ms = 0.0;
            for item in &batch.items {
                match item {
                    MountItem::LayoutAnimation(a) => {
                        run_ms = a.update.map_or(0.0, |t| t.run_ms());
                    }
                    MountItem::Frame { id, .. } if [hole, cursor].contains(id) => {
                        seen.lock().unwrap().push((*id, run_ms));
                    }
                    _ => {}
                }
            }
        });
        app.press("id:guide-next").unwrap();
        points_to(&app, "id:paste");
        let moves = moves.lock().unwrap();
        let glide = if reduce_motion { 0.0 } else { 365.0 };
        assert!(moves.contains(&(hole, glide)), "{moves:?}");
        assert!(
            moves.iter().all(|&(id, ms)| id != cursor || ms == 0.0),
            "{moves:?}"
        );
    }
}

/// A microphone and a speaker, so 语音 shows both device rows.
fn devices() -> Box<FakeAudio> {
    Box::new(FakeAudio::with_events(vec![AudioEvent::Devices {
        inputs: vec![dev("mic", "麦克风", true)],
        outputs: vec![dev("out", "扬声器", true)],
    }]))
}

/// Through the whole tour, at the window's smallest and its first size,
/// the guide's buttons cover no control: each stays pressable.
#[test]
fn the_guide_leaves_every_control_pressable() {
    use crate::support::drive::WAIT;
    use howl_ui::theme;
    let smallest = (
        theme::SIDEBAR_WIDTH + theme::STAGE_MIN + theme::CHAT_WIDTH + theme::CARD_INSET,
        theme::WINDOW_MIN_HEIGHT,
    );
    for (os, (width, height)) in [
        (Os::MacOs, smallest),
        (Os::Windows, (theme::WINDOW_WIDTH, theme::WINDOW_HEIGHT)),
    ] {
        let dirs = tempfile::tempdir().unwrap();
        let launch = |dir: &str, link: Option<&str>| {
            let mut first = crate::support::first_launch(dirs.path().join(dir));
            first.media = Some(devices());
            let config = engine(os, first);
            let mut app = match link {
                Some(link) => Driver::launch_with_link(config, link),
                None => Driver::launch(config),
            };
            // The window opens at its own first size: the launch's viewport
            // does not reach it.
            app.wait_id("id:guide-cursor");
            app.set_viewport(size(px(width), px(height))).unwrap();
            app
        };
        let sized = |app: &Driver| {
            assert_eq!(place(app, "id:guide"), (0.0, 0.0, width, height), "{os:?}");
        };
        let mut app = launch("new", None);
        sized(&app);
        points_to(&app, "id:name-row");
        app.type_text("id:name", "林舟").unwrap();
        app.wait_id("id:guide-next");
        guide_clear(&app);
        app.press("id:guide-next").unwrap();
        points_to(&app, "id:paste");
        drop(app);

        let (addr, key) = server();
        let link = Invite {
            addr: addr.to_string(),
            key,
            token: Some(crate::support::invite(addr)),
            channel: None,
        }
        .link();
        let mut app = launch("me", Some(&link));
        sized(&app);
        app.type_text("id:name", "林舟").unwrap();
        app.press("id:guide-next").unwrap();
        points_to(&app, "id:mute-row");
        app.press("role:button[保持麦克风打开]").unwrap();
        points_to(&app, "id:join");
        app.press("id:join").unwrap();
        app.wait_id("id:guide-veil");
        sized(&app);
        points_to(&app, "id:settings");
        app.press("id:settings").unwrap();
        for page in ["语音", "通知", "外观", "个人资料", "通用"] {
            app.wait_id(&format!("role:header[{page}]"));
            app.wait_id("id:guide-next");
            if page == "语音" {
                app.wait_id("id:output-device");
            }
            guide_clear(&app);
            app.press("id:guide-next").unwrap();
        }
        app.wait_for_gone("id:guide-veil", WAIT).unwrap();
    }
}
