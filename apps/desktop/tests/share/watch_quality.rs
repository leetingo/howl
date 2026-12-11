//! The watched share's menu, 更多: 观看画质 over a share of several
//! layers, and 统计信息, a plate over the picture.

use crate::support::drive::{named, start, until};
use crate::support::video::{FakeVideo, config};
use crate::support::{Peer, server};
use howl_client::ShareSource;

/// The menu 更多 opens: its items, and those checked.
fn menu(app: &mut nsh_testing::Headless) -> (Vec<String>, Vec<String>) {
    app.press("id:more").unwrap();
    let items = app.menu().expect("the menu");
    let checked = (items.iter())
        .filter(|e| e.checked == Some(true))
        .map(|e| e.label.clone())
        .collect();
    (items.into_iter().map(|e| e.label).collect(), checked)
}

fn stats_shown(app: &nsh_testing::Headless) -> bool {
    app.screen().count("id:stats").unwrap() == 1
}

/// 观看画质 offers 自动, naming the layer that comes, and each layer the
/// sharer sends; a layer chosen comes and shows checked. 统计信息, from
/// the menu or ⇧⌘I, shows the plate with the picture's numbers and hides
/// it again.
/// Drives `flows::WATCH_QUALITY` and `flows::STATS`.
#[test]
fn a_watcher_chooses_a_layer_and_reads_the_stats() {
    crate::support::drives(&[howl_ui::flows::STATS, howl_ui::flows::WATCH_QUALITY]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let _xu = Peer::sharing(
        &dirs.path().join("xu"),
        addr,
        key,
        "老许",
        0,
        FakeVideo::with_layers(3),
        ShareSource::Screen(1),
    );
    let video = FakeVideo::default();
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "老许's share", |a| {
        named(a, "观看老许的屏幕").is_some()
    });
    app.press("id:tree >> role:button[观看老许的屏幕]").unwrap();
    until(&mut app, "the picture", |_| video.decoded() > 0);

    menu(&mut app);
    app.choose_menu_item("统计信息").unwrap();
    until(&mut app, "the plate", |a| {
        stats_shown(a)
            && named(a, "分辨率，1920×1080").is_some()
            && named(a, "观看画质，自动（1080p）").is_some()
            && named(a, "连接，IPv6 直连").is_some()
    });
    let (items, checked) = menu(&mut app);
    assert_eq!(
        items,
        [
            "观看画质 > 自动（1080p）",
            "观看画质 > 1080p",
            "观看画质 > 720p",
            "统计信息",
        ]
    );
    assert_eq!(checked, ["观看画质 > 自动（1080p）", "统计信息"]);
    app.choose_menu_item("观看画质 > 720p").unwrap();
    until(&mut app, "the plate at 720p", |a| {
        named(a, "分辨率，1280×720").is_some() && named(a, "观看画质，720p").is_some()
    });
    let (_, checked) = menu(&mut app);
    assert_eq!(checked, ["观看画质 > 720p", "统计信息"]);
    app.choose_menu_item("观看画质 > 自动").unwrap();
    until(&mut app, "自动 again, at the top layer", |a| {
        named(a, "观看画质，自动（1080p）").is_some()
    });

    app.press_key("cmd+shift+i").unwrap();
    until(&mut app, "the plate hidden", |a| !stats_shown(a));
    app.press_key("cmd+shift+i").unwrap();
    until(&mut app, "the plate again", stats_shown);
    app.press("id:stop-watching").unwrap();
    until(&mut app, "no watch, no plate", |a| {
        !stats_shown(a) && a.screen().count("id:share-view").unwrap() == 0
    });
}

/// A share of one layer has nothing to choose: 更多 holds 统计信息 only.
#[test]
fn one_layer_offers_no_watch_quality() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let _xu = Peer::sharing(
        &dirs.path().join("xu"),
        addr,
        key,
        "老许",
        0,
        FakeVideo::default(),
        ShareSource::Screen(1),
    );
    let video = FakeVideo::default();
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "老许's share", |a| {
        named(a, "观看老许的屏幕").is_some()
    });
    app.press("id:tree >> role:button[观看老许的屏幕]").unwrap();
    until(&mut app, "the picture", |_| video.decoded() > 0);
    let (items, _) = menu(&mut app);
    assert_eq!(items, ["统计信息"]);
}
