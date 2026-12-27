//! A share's sound from the window: 关闭共享声音 and 共享音量 over a watched
//! share, and 共享声音 in the popover of the call bar's share key.

use crate::support::drive::{named, nodes, place, point_at_picture, start, until};
use crate::support::video::{FakeVideo, config};
use crate::support::{Peer, server};
use howl_client::{Action, ShareSource};
use nsh_core::Checked;
use nsh_core::prelude::*;

fn count(app: &nsh_testing::Headless, id: &str) -> usize {
    app.screen().count(&format!("id:{id}")).unwrap()
}

fn muted(app: &nsh_testing::Headless) -> bool {
    named(app, "打开共享声音").is_some()
}

/// The level a screen reader reads off the slider.
fn level(app: &nsh_testing::Headless) -> String {
    nodes(app)
        .into_iter()
        .find(|n| n.role == Some(AccessibilityRole::Adjustable) && n.name == "共享音量")
        .and_then(|n| n.value)
        .expect("the level")
}

/// The bar over the picture has 关闭共享声音 and the level beside it; the core
/// keeps both for the next watch, and moving the level of a muted share
/// lets it be heard. 共享声音 shows before a share and during it; off, a share
/// starts with no capture of its sound, and a press turns the capture on
/// and off during it.
/// Drives `flows::SHARE_VOLUME` and `flows::SHARE_SOUND`.
#[test]
fn the_share_volume_and_the_share_sound_reach_the_core() {
    crate::support::drives(&[howl_ui::flows::SHARE_SOUND, howl_ui::flows::SHARE_VOLUME]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let source = ShareSource::Window(7);
    let peer_video = FakeVideo::default();
    let peer = Peer::sharing(
        &dirs.path().join("xu"),
        addr,
        key,
        "老许",
        0,
        peer_video.clone(),
        source.clone(),
    );
    let video = FakeVideo::default();
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "老许's badge", |a| {
        named(a, "观看老许的窗口").is_some()
    });

    app.press("id:tree >> role:button[观看老许的窗口]").unwrap();
    until(&mut app, "the share", |a| count(a, "share-view") == 1);
    app.press_key("f").unwrap();
    point_at_picture(&mut app);
    assert_eq!(level(&app), "0");
    let ten_db = place(&app, "id:volume").2 / 4.0;
    let lower = |app: &mut nsh_testing::Headless| {
        app.drag(
            "role:adjustable[共享音量]",
            Point::new(Points(-ten_db), Points(0.0)),
            nsh_testing::DragOptions::default(),
        )
        .unwrap();
    };
    lower(&mut app);
    until(&mut app, "the level lowered", |a| level(a) == "-10");
    app.press("id:share-mute").unwrap();
    until(&mut app, "the mute", muted);
    app.press_key("escape").unwrap();

    point_at_picture(&mut app);
    app.press("id:stop-watching").unwrap();
    until(&mut app, "the chat", |a| count(a, "share-view") == 0);
    app.press("id:tree >> role:button[观看老许的窗口]").unwrap();
    until(&mut app, "the share again", |a| count(a, "share-view") == 1);
    assert!(muted(&app), "the mute kept");
    app.press_key("f").unwrap();
    point_at_picture(&mut app);
    assert_eq!(level(&app), "-10", "the level kept");
    lower(&mut app);
    until(&mut app, "heard, and lower", |a| {
        !muted(a) && level(a) == "-20"
    });
    peer.client.act(Action::StopShare(key));
    until(&mut app, "the watch ended", |a| count(a, "share-view") == 0);

    // 共享屏幕 opens its popover, whose 共享声音 is on at first.
    let sound = |a: &nsh_testing::Headless| named(a, "共享声音").and_then(|n| n.checked);
    let key = place(&app, "id:share");
    app.press("id:share").unwrap();
    until(&mut app, "the popover", |a| sound(a) == Some(Checked::True));
    app.press("role:switch[共享声音]").unwrap();
    until(&mut app, "the sound off", |a| {
        sound(a) == Some(Checked::False)
    });
    app.press("id:start-share").unwrap();
    until(&mut app, "the picker", |_| video.picking());
    video.answer(Ok(Some(source)));
    until(&mut app, "the share", |a| named(a, "我的直播").is_some());
    // A run for the share's picture alone hears nothing in any case.
    peer.watch("林舟");
    until(&mut app, "the capture", |_| peer_video.decoded() > 0);
    assert_eq!(
        video.hearing(),
        0,
        "a share with its sound off hears nothing"
    );
    assert_eq!(place(&app, "id:share"), key, "直播 keeps its place");
    app.press("id:share").unwrap();
    until(&mut app, "我的直播", |a| {
        sound(a) == Some(Checked::False)
    });
    app.press("role:switch[共享声音]").unwrap();
    until(&mut app, "the sound on", |a| {
        sound(a) == Some(Checked::True) && video.hearing() == 1
    });
    app.press("role:switch[共享声音]").unwrap();
    until(&mut app, "the sound off again", |a| {
        sound(a) == Some(Checked::False) && video.hearing() == 0
    });
    app.press("id:stop-share").unwrap();
    until(&mut app, "the share stopped", |a| {
        named(a, "共享屏幕").is_some()
    });
    assert_eq!(place(&app, "id:share"), key, "直播 keeps its place");
}
