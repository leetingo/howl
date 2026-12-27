//! A watched share in a window of its own.

use std::sync::atomic::Ordering;

use crate::support::drive::{Fills, named, place, point_at_picture, pressed, start, until};
use crate::support::video::{FakeVideo, config};
use crate::support::{Peer, server};
use howl_client::ShareSource;
use howl_ui::theme::{self, contrast};
use nsh_core::desktop::{DesktopCommand, WindowLevel};
use nsh_core::prelude::{Rgba, rgba};
use nsh_core::{Checked, Command};
use nsh_testing::Headless;

fn count(app: &Headless, id: &str) -> usize {
    app.screen().count(&format!("id:{id}")).unwrap()
}

fn open(app: &mut Headless) -> bool {
    app.window_ids().unwrap().contains(&"share".to_owned())
}

/// The window level the app last asked the platform for since the
/// commands were cleared: only the share's window has one.
fn level(app: &Headless) -> Option<WindowLevel> {
    app.screen()
        .commands()
        .iter()
        .rev()
        .find_map(|(_, c)| match c {
            Command::Desktop(d) => match &**d {
                DesktopCommand::SetAttributes(a) => a.level,
                _ => None,
            },
            _ => None,
        })
}

/// The fill of the view with this id, as the screen draws it.
fn fill(app: &Headless, id: &str) -> Rgba {
    let style = app.screen().view_style(&format!("id:{id}")).unwrap();
    rgba(style.and_then(|s| s.background_color).unwrap_or_default())
}

/// 在新窗口中打开 moves the share to a window of its own, and its tile
/// on the stage shrinks to a bar whose 收回 brings it back. 总在最前
/// puts the window on top at once and shows pressed with a filled pin,
/// and a second press takes it back. 关闭共享声音 and 统计信息's key work there
/// too. Closing the window puts the share back on the stage; the watch,
/// its lane and its decoder go on throughout. 停止观看 in the window ends
/// the watch, and closing the main window closes the share's window with
/// it. Drives `flows::POP_OUT`.
#[test]
fn a_watched_share_moves_to_its_own_window_and_back() {
    crate::support::drives(&[howl_ui::flows::POP_OUT]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let _xu = Peer::sharing(
        &dirs.path().join("xu"),
        addr,
        key,
        "老许",
        0,
        FakeVideo::default(),
        ShareSource::Window(7),
    );
    // The dark look, where the pressed key once matched its bar.
    std::fs::create_dir_all(dirs.path().join("me")).unwrap();
    std::fs::write(dirs.path().join("me/appearance"), "dark").unwrap();
    let video = FakeVideo::default();
    let mut app = start(config(dirs.path(), addr, key, &video));
    let fills = Fills::watch(&mut app);
    until(&mut app, "老许's badge", |a| {
        named(a, "观看老许的窗口").is_some()
    });
    app.press("id:tree >> role:button[观看老许的窗口]").unwrap();
    until(&mut app, "the share live", |a| {
        count(a, "share-view") == 1 && video.decoded() > 0
    });
    assert!(!open(&mut app));

    point_at_picture(&mut app);
    app.press("id:pop-out").unwrap();
    until(&mut app, "its own window", |a| {
        count(a, "popped") == 1 && count(a, "share-view") == 1
    });
    assert!(open(&mut app));
    app.settle();
    let (_, _, _, bar) = place(&app, "id:popped");
    assert_eq!(bar, theme::LIVE_TILE_MIN, "the people take the room");
    // 统计信息's key works in the share's window, which has the focus.
    let focused = |a: &mut Headless, id| a.window_state(id).unwrap().is_some_and(|s| s.focused);
    assert!(focused(&mut app, "share") && !focused(&mut app, "main"));
    app.press_key("cmd+shift+i").unwrap();
    until(&mut app, "the plate in the window", |a| {
        count(a, "stats") == 1
    });
    app.press_key("cmd+shift+i").unwrap();
    until(&mut app, "the plate hidden", |a| count(a, "stats") == 0);
    // The share's sound goes with it into its window.
    point_at_picture(&mut app);
    app.press("id:share-mute").unwrap();
    until(&mut app, "the share muted", |a| {
        named(a, "打开共享声音").is_some()
    });
    assert_eq!(pressed(&app, "总在最前"), Some(Checked::False));
    let filled = |a: &Headless| fills.of(a, "id:on-top");
    assert_eq!(filled(&app), Some(false), "the outlined pin");
    app.clear_commands();
    app.press("id:on-top").unwrap();
    until(&mut app, "on top", |a| {
        pressed(a, "总在最前") == Some(Checked::True) && filled(a) == Some(true)
    });
    assert_eq!(level(&app), Some(WindowLevel::Floating), "on top at once");
    // Pressed, the key stands out of the bar it sits on.
    let palette = theme::Theme::Dark.palette();
    let bar = palette.surface_media.blend(palette.shade_media);
    let plate = bar.blend(fill(&app, "on-top"));
    let ratio = contrast(plate, bar);
    assert!(ratio >= 1.3, "the pressed key at {ratio:.2}:1 on its bar");
    app.press("id:on-top").unwrap();
    until(&mut app, "not on top", |a| {
        pressed(a, "总在最前") == Some(Checked::False) && filled(a) == Some(false)
    });
    assert_eq!(level(&app), Some(WindowLevel::Normal));
    point_at_picture(&mut app);
    app.press("id:on-top").unwrap();
    let before = video.decoded();
    until(&mut app, "frames in the window", |_| {
        video.decoded() > before + 5
    });

    app.press_window_close("share").unwrap();
    until(&mut app, "back on the stage", |a| {
        count(a, "popped") == 0 && count(a, "share-view") == 1
    });
    assert!(!open(&mut app));
    let before = video.decoded();
    until(&mut app, "frames go on", |_| video.decoded() > before + 5);
    let watches = video.watches.load(Ordering::Relaxed);
    assert_eq!(watches, 1, "one lane throughout");

    point_at_picture(&mut app);
    app.press("id:pop-out").unwrap();
    until(&mut app, "its own window again", |a| {
        count(a, "popped") == 1
    });
    app.press("id:pop-in").unwrap();
    until(&mut app, "收回 brings it back", |a| {
        count(a, "popped") == 0 && count(a, "share-view") == 1
    });
    assert!(!open(&mut app));
    point_at_picture(&mut app);
    app.press("id:pop-out").unwrap();
    until(&mut app, "its own window a third time", |a| {
        count(a, "popped") == 1
    });
    point_at_picture(&mut app);
    app.press("id:stop-watching").unwrap();
    until(&mut app, "the watch ended", |a| count(a, "share-view") == 0);
    assert!(!open(&mut app));

    app.press("id:tree >> role:button[观看老许的窗口]").unwrap();
    until(&mut app, "watched again, on the stage", |a| {
        count(a, "share-view") == 1 && count(a, "popped") == 0
    });
    point_at_picture(&mut app);
    app.press("id:pop-out").unwrap();
    until(&mut app, "its own window once more", |a| {
        count(a, "popped") == 1
    });
    app.press_window_close("main").unwrap();
    assert!(!open(&mut app), "the share's window goes with the main one");
    assert!(!app.quit(), "the app runs on");
}
