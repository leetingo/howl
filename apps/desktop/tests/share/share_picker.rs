//! Screen sharing where the system has no picker, as on Windows: 共享屏幕
//! opens the app's own picker, a window of each screen and each window as
//! a tile with its still, under 屏幕 and 窗口, then the quality and 共享.

use crate::support::drive::{named, nodes, start_on, until};
use crate::support::server;
use crate::support::video::{FakeVideo, config};
use howl_client::{ShareSource, Shareable};
use nsh_core::AccessibilityRole;
use nsh_core::platform::Os;
use nsh_testing::Headless;

fn open(app: &Headless) -> bool {
    app.screen().count("id:share-picker").unwrap() == 1
}

fn stills(app: &Headless) -> usize {
    app.screen().count("id:still").unwrap()
}

/// The sizes the picker's quality offers besides 原始, sorted.
fn qualities(app: &Headless) -> Vec<String> {
    let mut all: Vec<_> = (nodes(app).into_iter())
        .filter(|n| n.role == Some(AccessibilityRole::Radio) && n.name.ends_with('p'))
        .map(|n| n.name)
        .collect();
    all.sort();
    all
}

/// Esc and 取消 close the picker and share nothing. A press on a window's
/// tile chooses it, the quality offers only the sizes that shrink that
/// window, not the screen, and 共享 shares it. Drives `flows::SHARE`.
#[test]
fn a_pick_in_the_picker_of_screens_and_windows_shares_it() {
    crate::support::drives(&[howl_ui::flows::SHARE]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let shareable = |source, title: &str, (width, height)| Shareable {
        source,
        app: "notepad".into(),
        title: title.into(),
        width,
        height,
        main: false,
    };
    let video = FakeVideo::listing(vec![
        shareable(ShareSource::Screen(2), "", (2560, 1440)),
        shareable(ShareSource::Window(7), "笔记.txt - 记事本", (1600, 900)),
    ]);
    let mut app = start_on(Os::Windows, config(dirs.path(), addr, key, &video));
    let usable = |a: &_| named(a, "共享屏幕").is_some_and(|n| !n.disabled);
    until(&mut app, "the room", usable);

    app.press("id:share").unwrap();
    app.press("id:start-share").unwrap();
    until(&mut app, "the picker with the stills of both", |a| {
        open(a) && stills(a) == 2
    });
    assert!(named(&app, "屏幕 1").is_some());
    assert!(named(&app, "笔记.txt - 记事本").is_some());
    assert!(!video.picking(), "no system picker");
    let none = app.press("role:button[共享]").unwrap_err();
    assert!(none.contains("disabled"), "共享 waits for a choice");
    app.press_key("escape").unwrap();
    until(&mut app, "the picker closed by Esc", |a| !open(a));

    app.press("id:share").unwrap();
    app.press("id:start-share").unwrap();
    until(&mut app, "the picker again", open);
    assert!(
        app.window_ids()
            .unwrap()
            .contains(&"share-picker".to_owned())
    );
    app.press("role:button[取消]").unwrap();
    until(&mut app, "the picker closed by 取消", |a| !open(a));

    app.press("id:share").unwrap();
    app.press("id:start-share").unwrap();
    until(&mut app, "the picker once more", open);
    app.press("role:button[屏幕 1]").unwrap();
    until(&mut app, "the screen's sizes", |a| {
        qualities(a) == ["1080p", "720p"]
    });
    app.press("role:button[笔记.txt - 记事本]").unwrap();
    until(&mut app, "the window chosen, with its sizes", |a| {
        named(a, "笔记.txt - 记事本").is_some_and(|n| n.selected) && qualities(a) == ["720p"]
    });
    app.press("role:button[共享]").unwrap();
    until(&mut app, "the share", |a| {
        !open(a) && named(a, "直播").is_some() && named(a, "我的直播").is_some()
    });

    app.press("id:share").unwrap();
    app.press("id:quality").unwrap();
    let items = app.menu().expect("the quality menu");
    let items: Vec<_> = items.iter().map(|e| e.label.as_str()).collect();
    assert_eq!(items, ["原始", "1080p", "720p"], "the window can grow");
}

/// The picker goes, with its stills, once the user leaves the call it
/// was opened for: a pick there would share nothing.
#[test]
fn the_picker_goes_once_the_user_leaves_the_call() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let video = FakeVideo::listing(vec![Shareable {
        source: ShareSource::Screen(2),
        app: String::new(),
        title: String::new(),
        width: 2560,
        height: 1440,
        main: true,
    }]);
    let mut app = start_on(Os::Windows, config(dirs.path(), addr, key, &video));
    let usable = |a: &_| named(a, "共享屏幕").is_some_and(|n| !n.disabled);
    until(&mut app, "the room", usable);

    app.press("id:share").unwrap();
    app.press("id:start-share").unwrap();
    until(&mut app, "the picker", open);
    app.press("role:button[离开语音]").unwrap();
    until(&mut app, "the picker gone", |a| !open(a));
    assert!(
        !app.window_ids()
            .unwrap()
            .contains(&"share-picker".to_owned())
    );
}
