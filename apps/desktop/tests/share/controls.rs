//! The controls over a watched picture: when they show, and the keys
//! they answer to.

use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::support::drive::{
    CHINESE, Driver, Silent, engine, named, nodes, open_chat, picked, place, point_at_picture,
    start_speaking, until,
};
use crate::support::keys::{Fake, bind, open_voice_settings};
use crate::support::video::{FakeVideo, config};
use crate::support::{Peer, server};
use howl_client::{ServerKey, ShareSource};
use howl_ui::core::Media;
use nsh_core::desktop::{DesktopCommand, WindowMode};
use nsh_core::platform::Os;
use nsh_core::prelude::{Size, px, size};
use nsh_core::time::Clock;
use nsh_core::{Command, Point, Points};
use nsh_testing::{DragOptions, Headless};

fn count(app: &Headless, id: &str) -> usize {
    app.screen().count(&format!("id:{id}")).unwrap()
}

/// Whether the user sees the controls and their pointer reaches them.
fn shown(app: &Headless) -> bool {
    let style = app.screen().view_style("id:watch-controls").unwrap();
    style.is_some_and(|s| s.opacity > 0.0)
}

/// The app watching 老许's window, on a clock the test moves.
fn watching(dir: &Path, video: &FakeVideo) -> (Driver, Peer, ServerKey) {
    watching_with(dir, video, Silent::default())
}

fn watching_with(dir: &Path, video: &FakeVideo, media: impl Media) -> (Driver, Peer, ServerKey) {
    let (addr, key) = server();
    let xu = Peer::sharing(
        &dir.join("xu"),
        addr,
        key,
        "老许",
        0,
        FakeVideo::default(),
        ShareSource::Window(7),
    );
    let mut config = config(dir, addr, key, video);
    config.media = Some(Box::new(media));
    let mut engine = engine(Os::MacOs, config);
    engine.clock = Clock::manual(SystemTime::now());
    let mut app = Driver::launch(engine);
    until(&mut app, "老许's badge", |a| {
        named(a, "观看老许的窗口").is_some()
    });
    app.press("id:tree >> role:button[观看老许的窗口]").unwrap();
    until(&mut app, "the picture", |a| count(a, "share-view") == 1);
    app.pause_clock().unwrap();
    (app, xu, key)
}

fn run(app: &mut Headless, ms: u64) {
    app.run_for(Duration::from_millis(ms)).unwrap();
}

/// Leaving the picture starts the fade immediately. A stationary pointer starts it after three seconds, except on the bar.
/// Hidden controls stay available to the keyboard and screen reader. The picture receives pointer presses.
#[test]
fn the_controls_hide_once_the_pointer_rests_or_leaves() {
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path(), &FakeVideo::default());
    app.hover("id:player").unwrap();
    run(&mut app, 2_900);
    assert!(shown(&app));
    app.hover("id:player").unwrap();
    run(&mut app, 2_900);
    assert!(shown(&app), "a move starts the wait anew");
    run(&mut app, 400);
    assert!(!shown(&app));
    assert!(named(&app, "停止观看").is_some(), "a screen reader has it");
    app.press("id:stop-watching").unwrap();
    assert_eq!(count(&app, "share-view"), 1, "the picture took the press");
    assert!(shown(&app), "and showed the controls, as a finger asks");

    app.hover("id:watch-bar").unwrap();
    run(&mut app, 10_000);
    assert!(shown(&app), "the pointer is on the bar");
    app.hover("id:mic").unwrap();
    run(&mut app, 400);
    assert!(!shown(&app), "it left the picture");
}

#[test]
fn a_retiring_stop_key_leaves_the_press_to_the_picture() {
    use howl_ui::theme;
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path(), &FakeVideo::default());
    app.hover("id:player").unwrap();
    run(&mut app, theme::DURATION_OPEN as u64);
    app.hover("id:mic").unwrap();
    run(&mut app, (theme::DURATION_CLOSE / 2.0) as u64);
    app.press("id:stop-watching").unwrap();
    assert_eq!(count(&app, "share-view"), 1);
    assert!(shown(&app));
}

/// The level's clip cuts nothing off the tick at 0 dB under the slider.
#[test]
fn the_volumes_tick_shows_whole() {
    let dirs = tempfile::tempdir().unwrap();
    let (app, _xu, _) = watching(dirs.path(), &FakeVideo::default());
    let (_, key_y, _, key_h) = place(&app, "id:share-mute");
    let (_, y, _, h) = place(&app, "id:watch-controls >> id:zero");
    let (_, clip_y, _, clip_h) = place(&app, "id:level-clip");
    assert!(clip_y <= y && y + h <= clip_y + clip_h);
    assert_eq!((clip_y, clip_h), (key_y, key_h));
}

#[test]
fn full_screen_chat_reverses_and_reduced_motion_skips_the_exit() {
    use howl_ui::theme;
    use std::sync::atomic::Ordering;
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path(), &FakeVideo::default());
    app.press_key("f").unwrap();
    let picture = app.screen().id("id:share-view").unwrap();
    let width = place(&app, "id:share-view").2;
    let toggle = "id:fullscreen >> id:chat-toggle";
    let moved = super::stage::track_layout_motion(&mut app, "id:share-view");
    app.press(toggle).unwrap();
    run(&mut app, theme::DURATION_OPEN as u64);
    assert!(moved.swap(false, Ordering::Relaxed));
    assert_eq!(place(&app, "id:share-view").2, width - theme::CHAT_WIDTH);
    let list = app.screen().id("id:chat-panel").unwrap();
    app.press(toggle).unwrap();
    run(&mut app, (theme::DURATION_CLOSE / 2.0) as u64);
    assert!(moved.swap(false, Ordering::Relaxed));
    app.press(toggle).unwrap();
    run(&mut app, theme::DURATION_OPEN as u64);
    assert_eq!(app.screen().id("id:chat-panel").unwrap(), list);
    assert!(moved.swap(false, Ordering::Relaxed));
    app.set_environment("reduced motion", |e| e.reduce_motion = true)
        .unwrap();
    app.press(toggle).unwrap();
    assert!(!moved.load(Ordering::Relaxed));
    assert_eq!(count(&app, "chat-panel"), 0);
    assert_eq!(place(&app, "id:share-view").2, width);
    assert_eq!(app.screen().id("id:share-view").unwrap(), picture);
    app.press(toggle).unwrap();
    assert_ne!(app.screen().id("id:chat-panel").unwrap(), list);
}

/// Tab reaches the keys out of sight and shows them for as long as it is
/// on one, and Space presses the one it is on: 停止观看, the first.
#[test]
fn the_keyboard_on_a_control_keeps_them_all() {
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path(), &FakeVideo::default());
    run(&mut app, 4_000);
    assert!(!shown(&app));
    let tab_to_a_control = |app: &mut Driver| {
        for _ in 0..80 {
            app.press_key("tab").unwrap();
            if shown(app) {
                return;
            }
        }
        panic!("Tab came to no control");
    };
    tab_to_a_control(&mut app);
    run(&mut app, 10_000);
    assert!(shown(&app));
    app.press("id:mic").unwrap();
    run(&mut app, 4_000);
    assert!(!shown(&app), "the focus left them");
    tab_to_a_control(&mut app);
    app.press_key("space").unwrap();
    until(
        &mut app,
        "停止观看 pressed, not the picture held",
        |a| count(a, "share-view") == 0,
    );
}

/// 更多 keeps the bar under it while it is open.
#[test]
fn an_open_menu_keeps_the_controls() {
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path(), &FakeVideo::default());
    point_at_picture(&mut app);
    app.press("id:more").unwrap();
    app.hover("id:mic").unwrap();
    run(&mut app, 10_000);
    assert!(shown(&app));
    app.choose_menu_item("统计信息").unwrap();
    run(&mut app, 4_000);
    assert!(!shown(&app));
    assert_eq!(count(&app, "stats"), 1, "the plate is no control");
}

/// Space, M and F as the user's own 按键说话, 闭麦 and 关闭声音 leave the
/// picture alone, also after a click on a key, and no tooltip names them.
/// The talk key is one in the key mode only.
#[test]
fn a_hotkey_is_not_the_pictures_key() {
    let dirs = tempfile::tempdir().unwrap();
    let fake = Fake::default();
    let (mut app, _xu, _) = watching_with(dirs.path(), &FakeVideo::default(), fake.clone());
    app.resume_clock().unwrap();
    // Whether each control's tooltip names its key.
    let named_keys = |app: &mut Driver| {
        [
            ("play-pause", "暂停", "Space"),
            ("share-mute", "静音", "M"),
            ("fullscreen-key", "全屏", "F"),
        ]
        .map(|(id, tip, key)| {
            point_at_picture(app);
            app.hover(&format!("id:{id}")).unwrap();
            app.until(tip, |a| a.screen().texts().contains(&tip));
            app.has_text(key)
        })
    };
    assert_eq!(named_keys(&mut app), [true; 3]);

    open_voice_settings(&mut app);
    app.press("role:radio[按键说话]").unwrap();
    until(&mut app, "the talk key's row", |a| {
        named(a, "说话按键").is_some()
    });
    for (row, usage, name) in [
        ("说话按键", 0x2C, "Space"),
        ("闭麦快捷键", 0x10, "M"),
        ("关闭声音快捷键", 0x09, "F"),
    ] {
        bind(&mut app, &fake, row, usage);
        until(&mut app, name, |a| picked(a, row).as_deref() == Some(name));
    }
    app.press_window_close("settings").unwrap();
    assert_eq!(named_keys(&mut app), [false; 3]);
    for key in ["space", "m", "f"] {
        app.press_key(key).unwrap();
        app.settle();
    }
    assert!(named(&app, "暂停").is_some(), "it plays on");
    assert!(named(&app, "静音").is_some(), "it is heard");
    assert_eq!(count(&app, "fullscreen"), 0);
    app.press("id:share-mute").unwrap();
    until(&mut app, "muted", |a| named(a, "取消静音").is_some());
    app.press_key("space").unwrap();
    app.settle();
    assert!(named(&app, "取消静音").is_some(), "no press of the key");
    app.press("id:share-mute").unwrap();
    until(&mut app, "heard", |a| named(a, "静音").is_some());

    open_voice_settings(&mut app);
    app.press("role:radio[语音激活]").unwrap();
    until(&mut app, "the voice mode", |a| {
        named(a, "说话按键").is_none()
    });
    app.press_window_close("settings").unwrap();
    assert_eq!(named_keys(&mut app), [true, false, false]);
    app.press_key("space").unwrap();
    until(&mut app, "held", |a| named(a, "播放").is_some());
}

/// A slider held under the pointer keeps the controls, wherever on the
/// picture the pointer goes with it, whether or not it moved the thumb.
#[test]
fn a_held_slider_keeps_the_controls() {
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path(), &FakeVideo::default());
    for (slider, along) in [(LEVEL, 0.0), (LEVEL, -20.0), (LINE, 0.0)] {
        point_at_picture(&mut app);
        let off = Point::new(Points(along), Points(-150.0));
        app.drag_and_hold(slider, off, DragOptions::default())
            .unwrap();
        run(&mut app, 4_100);
        assert!(shown(&app), "{slider} held, {along} along");
        app.drop_held().unwrap();
        run(&mut app, 4_100);
        assert!(!shown(&app), "{slider} let go, {along} along");
    }
}

/// M mutes the share and brings the bar, and neither it nor F does
/// anything while the user writes in the chat.
#[test]
fn m_mutes_the_share_but_not_from_a_field() {
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path(), &FakeVideo::default());
    run(&mut app, 4_000);
    app.press_key("m").unwrap();
    until(&mut app, "muted", |a| named(a, "取消静音").is_some());
    assert!(shown(&app), "it says what the key did");
    app.press_key("m").unwrap();
    until(&mut app, "heard", |a| named(a, "静音").is_some());
    app.resume_clock().unwrap();
    open_chat(&mut app);
    app.type_text("id:message", "a").unwrap();
    app.press_key("m").unwrap();
    app.press_key("f").unwrap();
    app.settle();
    assert_eq!(app.screen().input_text("id:message").unwrap(), Some("amf"));
    assert!(named(&app, "静音").is_some());
    let main = app.window_state("main").unwrap().unwrap();
    assert_eq!(main.mode, WindowMode::Normal);
}

/// The seconds behind live 回到直播 says; `None` live.
fn behind(app: &Headless) -> Option<u32> {
    let to_live = nodes(app)
        .into_iter()
        .find(|n| n.name.starts_with("回到直播，"))?;
    let seconds = to_live.name.trim_start_matches("回到直播，比直播晚 ");
    seconds.trim_end_matches(" 秒").parse().ok()
}

/// How far back the line's bright part goes, in seconds, and its left end.
fn kept(app: &Headless) -> (f32, f32) {
    // No layout yet right after the watch shows.
    let of = |id| {
        let layout = app.screen().layout(id).unwrap();
        layout.map_or((0.0, 0.0), |l| (l.bounds.origin.x.0, l.bounds.size.width.0))
    };
    let ((x, kept), (_, lost)) = (of("id:watch-line"), of("id:watch-lost"));
    (kept / (kept + lost).max(1.0) * 60.0, x)
}

/// The middle of the line's thumb, which its layout starts at and its
/// drawing moves to.
fn thumb(app: &Headless) -> f32 {
    place(app, LINE).0
}

const LINE: &str = "role:adjustable[回放位置]";
const LEVEL: &str = "role:adjustable[共享音量]";

/// The line is a minute wide with live at its right end. Its thumb goes
/// back with the pointer as far as the share is kept, 回到直播 says where
/// to, and the watch goes there once the user lets go: the ends of the
/// line hold still under the thumb while more is kept. What is not kept
/// goes to the oldest place there is.
#[test]
fn the_line_takes_the_watch_back() {
    let dirs = tempfile::tempdir().unwrap();
    let video = FakeVideo::default();
    let (mut app, _xu, _) = watching(dirs.path(), &video);
    app.resume_clock().unwrap();
    until(&mut app, "five seconds kept", |a| kept(a).0 >= 4.9);
    point_at_picture(&mut app);
    assert_eq!(behind(&app), None);
    let (x, _, w, _) = place(&app, "id:watch-line");
    let live = x + w;
    assert!((thumb(&app) - live).abs() < 1.0, "live is the right end");
    let line = place(&app, "id:watch-lost").2 + w;

    let by = -3.0 / 60.0 * line;
    let far = Point::new(Points(by), Points(0.0));
    app.drag_and_hold(LINE, far, DragOptions::default())
        .unwrap();
    assert_eq!(behind(&app), Some(3), "the label says where to");
    let (reach, at) = (kept(&app), thumb(&app));
    assert!((at - (live + by)).abs() < line / 60.0, "under the pointer");
    // More is kept meanwhile.
    let frames = video.decoded();
    until(&mut app, "two seconds on", |_| {
        video.decoded() >= frames + 60
    });
    assert_eq!((kept(&app), thumb(&app)), (reach, at), "all holds still");
    assert!(shown(&app));
    app.drop_held().unwrap();
    until(&mut app, "it plays there, with more kept", |a| {
        behind(a).is_some_and(|s| (2..=4).contains(&s)) && kept(a).0 > reach.0
    });
    assert!((thumb(&app) - at).abs() <= line / 60.0 + 1.0);

    app.drag(
        LINE,
        Point::new(Points(-2.0 * line), Points(0.0)),
        DragOptions::default(),
    )
    .unwrap();
    app.settle();
    let (_, left) = kept(&app);
    assert!(thumb(&app) >= left - 1.0, "no farther than what is kept");
    until(&mut app, "the oldest place", |a| behind(a) >= Some(5));

    app.press("id:to-live").unwrap();
    until(&mut app, "live", |a| behind(a).is_none());
    app.press("id:watch-lost").unwrap();
    until(&mut app, "the oldest place again", |a| behind(a) >= Some(5));
}

/// Space holds the picture, and the controls with it, and plays on. After
/// a click on a key it is still the picture's. 前进 10 秒 is off while live.
#[test]
fn space_holds_the_picture_and_plays_on() {
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _xu, _) = watching(dirs.path(), &FakeVideo::default());
    app.resume_clock().unwrap();
    until(&mut app, "two seconds kept", |a| kept(a).0 >= 1.9);
    let off = |a: &Headless| named(a, "前进 10 秒").unwrap().disabled;
    assert!(off(&app));
    point_at_picture(&mut app);
    app.press("id:share-mute").unwrap();
    until(&mut app, "muted", |a| named(a, "取消静音").is_some());
    app.press_key("space").unwrap();
    until(&mut app, "held", |a| named(a, "播放").is_some());
    assert!(
        named(&app, "取消静音").is_some(),
        "the mute key had no press"
    );
    app.pause_clock().unwrap();
    app.hover("id:mic").unwrap();
    run(&mut app, 10_000);
    assert!(shown(&app), "a held picture keeps them");
    app.resume_clock().unwrap();
    until(&mut app, "behind", |a| behind(a) >= Some(3));
    assert!(!off(&app));
    app.press_key("space").unwrap();
    until(&mut app, "playing behind", |a| {
        named(a, "暂停").is_some() && behind(a).is_some()
    });
    app.press("id:to-live").unwrap();
    until(&mut app, "live", |a| {
        behind(a).is_none() && named(a, "暂停").is_some()
    });
}

/// Every control the bar can have.
const BAR: [&str; 16] = [
    "play-pause",
    "back-10",
    "forward-10",
    "share-mute",
    "volume",
    "at-live",
    "to-live",
    "mic",
    "headphones",
    "more",
    "chat-toggle",
    "pop-out",
    "on-top",
    "pop-in-window",
    "fullscreen-key",
    "stop-watching",
];

/// No control of the bar covers another or leaves the picture. Returns
/// those it has.
fn stand_apart(app: &Headless, what: &str) -> Vec<&'static str> {
    let (left, _, picture, _) = place(app, "id:player");
    let mut last = ("the picture's edge", left);
    let mut has = Vec::new();
    for id in BAR {
        let selector = format!("id:watch-bar >> id:{id}");
        if app.screen().count(&selector) != Ok(1) {
            continue;
        }
        let (x, _, w, _) = place(app, &selector);
        let (before, end) = last;
        assert!(
            x >= end,
            "{what}, {picture}: {id} at {x} on {before} to {end}"
        );
        last = (id, x + w);
        has.push(id);
    }
    let (id, end) = last;
    assert!(
        end <= left + picture,
        "{what}, {picture}: {id} ends at {end}"
    );
    has
}

/// The app in `language` watching 老许's window, with two seconds kept.
fn watching_in(language: &str, dir: &Path) -> (Driver, Peer) {
    let (addr, key) = server();
    let xu = Peer::sharing(
        &dir.join("xu"),
        addr,
        key,
        "老许",
        0,
        FakeVideo::default(),
        ShareSource::Window(7),
    );
    let me = config(dir, addr, key, &FakeVideo::default());
    let mut app = start_speaking(language, me);
    until(&mut app, "老许's tile", |a| count(a, "watch") == 1);
    app.press("id:watch").unwrap();
    until(&mut app, "two seconds kept", |a| kept(a).0 >= 1.9);
    (app, xu)
}

/// The main window's least width.
const LEAST: f32 = {
    use howl_ui::theme;
    theme::SIDEBAR_WIDTH + theme::STAGE_MIN + theme::CHAT_WIDTH + theme::CARD_INSET
};

/// The bar at every width from `from` down to the least the main window
/// allows.
fn at_every_width(app: &mut Headless, from: f32, mut look: impl FnMut(&Headless)) {
    let mut width = from;
    while width >= LEAST {
        app.set_viewport(size(px(width), px(800.0))).unwrap();
        app.settle();
        look(app);
        width -= 8.0;
    }
}

/// Whatever the picture's width and the language, the bar's keys stand
/// apart and end within it, on the stage and in the share's own window;
/// the level goes first, then the 10 s keys. In a low picture 停止观看 is
/// on the bar.
#[test]
fn the_bar_gives_way_to_the_pictures_width() {
    use howl_ui::theme;
    for language in [CHINESE, "en"] {
        let dirs = tempfile::tempdir().unwrap();
        let (mut app, _xu) = watching_in(language, dirs.path());
        app.press_key("space").unwrap();
        until(&mut app, "behind after the live tag leaves", |a| {
            count(a, "to-live") == 1 && count(a, "at-live") == 0
        });
        let fits = |app: &Headless| {
            let has = stand_apart(app, language);
            ["volume", "back-10", "share-mute", "stop-watching"].map(|id| has.contains(&id))
        };
        let whole = [true, true, true, false];
        assert_eq!(fits(&app), whole, "the first window");
        open_chat(&mut app);
        app.settle();
        assert_eq!(fits(&app), whole, "with the chat");
        at_every_width(&mut app, 1280.0, |app| {
            let [level, steps, mute, _] = fits(app);
            assert!(mute && (steps || !level), "{level} {steps}");
        });
        app.set_viewport(size(px(LEAST), px(theme::WINDOW_MIN_HEIGHT)))
            .unwrap();
        app.settle();
        assert_eq!(fits(&app), [false, false, true, false]);
        // As low as other shares' tiles make it.
        app.set_viewport(size(px(LEAST), px(380.0))).unwrap();
        app.settle();
        assert_eq!(fits(&app), [false, false, false, true]);
        app.set_viewport(size(px(1280.0), px(800.0))).unwrap();
        point_at_picture(&mut app);
        app.press("id:pop-out").unwrap();
        until(&mut app, "its own window", |a| count(a, "popped") == 1);
        app.settle();
        fits(&app);
        let least = least_window(&app);
        app.set_viewport(least).unwrap();
        app.settle();
        assert_eq!(
            app.window_state("share")
                .unwrap()
                .unwrap()
                .content_bounds
                .size,
            least
        );
        assert_eq!(fits(&app), [false; 4], "the least window");
    }
}

/// The least size the app gives the share's own window.
fn least_window(app: &Headless) -> Size<Points> {
    let asked = app
        .screen()
        .commands()
        .iter()
        .rev()
        .find_map(|(_, c)| match c {
            Command::Desktop(d) => match &**d {
                DesktopCommand::OpenWindow(o) if o.options.id == "share" => {
                    Some(o.options.attributes.min_size)
                }
                _ => None,
            },
            _ => None,
        });
    let least = asked.expect("the share's own window").flatten();
    least.expect("a least size")
}

/// In 全屏 the call's keys are in the middle of the bar, where nothing
/// covers them, and they stay there as the watch leaves live.
#[test]
fn the_calls_keys_stand_clear_in_full_screen() {
    for language in [CHINESE, "en"] {
        let dirs = tempfile::tempdir().unwrap();
        let (mut app, _xu) = watching_in(language, dirs.path());
        app.press_key("f").unwrap();
        app.settle();
        let looks = |app: &mut Headless, place_of: &str, what: &str| {
            let mut seen = Vec::new();
            for chat in ["closed", "open"] {
                at_every_width(app, 1400.0, |app| {
                    let has = stand_apart(app, &format!("{language}, {what}, chat {chat}"));
                    assert!(has.contains(&"mic") && has.contains(&"headphones"));
                    assert!(has.contains(&place_of), "{what}");
                    let (left, _, picture, _) = place(app, "id:player");
                    let (mic, ..) = place(app, "id:watch-bar >> id:mic");
                    let (x, _, w, _) = place(app, "id:watch-bar >> id:headphones");
                    let middle = (mic + x + w) / 2.0;
                    assert!((middle - (left + picture / 2.0)).abs() <= 1.0, "{picture}");
                    seen.push((picture, has.contains(&"volume"), has.contains(&"back-10")));
                });
                app.set_viewport(size(px(1280.0), px(800.0))).unwrap();
                point_at_picture(app);
                app.press("id:watch-bar >> id:chat-toggle").unwrap();
                app.settle();
            }
            seen
        };
        let live = looks(&mut app, "at-live", "live");
        app.press("id:share-view").unwrap();
        app.press_key("space").unwrap();
        until(&mut app, "behind after the live tag leaves", |a| {
            count(a, "to-live") == 1 && count(a, "at-live") == 0
        });
        let behind = looks(&mut app, "to-live", "behind");
        assert_eq!(live, behind, "no key comes or goes as it leaves live");
        assert!(live.iter().any(|(_, level, _)| *level));
        assert!(live.iter().any(|(_, level, _)| !*level));
    }
}
