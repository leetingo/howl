//! A share's sound from the window: 共享音量 over a watched share, and
//! 共享声音 in the popover of the call bar's share key.

use crate::support::drive::{named, nodes, place, start, until};
use crate::support::video::{FakeVideo, config};
use crate::support::{Peer, server};
use howl_client::{Action, ShareSource};
use nsh_core::Checked;
use nsh_core::prelude::*;

fn count(app: &nsh_testing::Headless, id: &str) -> usize {
    app.screen().count(&format!("id:{id}")).unwrap()
}

fn shows(app: &nsh_testing::Headless, text: &str) -> bool {
    app.screen().texts().contains(&text)
}

fn muted(app: &nsh_testing::Headless) -> Option<Checked> {
    named(app, "只对我静音").and_then(|n| n.checked)
}

/// 共享音量 opens the share's level and 只对我静音 under the button; the
/// core keeps both for the next watch, and the popover goes with the
/// watch. 共享声音 shows before a share and during it; off, a share
/// starts with no capture of its sound, and a press turns the capture on
/// and off during it.
/// Drives `flows::SHARE_VOLUME` and `flows::SHARE_SOUND`.
#[test]
fn the_share_volume_and_the_share_sound_reach_the_core() {
    crate::support::drives(&[howl_ui::flows::SHARE_SOUND, howl_ui::flows::SHARE_VOLUME]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let source = ShareSource::Window(7);
    let peer = Peer::sharing(
        &dirs.path().join("xu"),
        addr,
        key,
        "老许",
        0,
        FakeVideo::default(),
        source.clone(),
    );
    let video = FakeVideo::default();
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "老许's badge", |a| {
        named(a, "观看老许的窗口").is_some()
    });

    app.press("id:tree >> role:button[观看老许的窗口]").unwrap();
    until(&mut app, "the share", |a| count(a, "share-view") == 1);
    app.press("id:share-volume").unwrap();
    until(&mut app, "the popover", |a| {
        nodes(a)
            .iter()
            .any(|n| n.role == Some(AccessibilityRole::Adjustable) && n.name == "共享音量")
    });
    let (_, button_y, _, button_h) = place(&app, "id:share-volume");
    let (_, pop_y, _, _) = place(&app, "id:popover");
    assert!(pop_y >= button_y + button_h, "under the button");
    assert!(shows(&app, "0 dB"));
    assert_eq!(muted(&app), Some(Checked::False));
    let ten_db = place(&app, "id:volume").2 / 4.0;
    app.drag(
        "role:adjustable[共享音量]",
        Point::new(Points(-ten_db), Points(0.0)),
        nsh_testing::DragOptions::default(),
    )
    .unwrap();
    until(&mut app, "the level lowered", |a| shows(a, "\u{2212}10 dB"));
    app.press("role:switch[只对我静音]").unwrap();
    until(&mut app, "the mute", |a| muted(a) == Some(Checked::True));
    app.press_key("escape").unwrap();
    until(&mut app, "the popover closed", |a| count(a, "popover") == 0);

    app.press("id:stop-watching").unwrap();
    until(&mut app, "the chat", |a| count(a, "share-view") == 0);
    app.press("id:tree >> role:button[观看老许的窗口]").unwrap();
    until(&mut app, "the share again", |a| count(a, "share-view") == 1);
    app.press("id:share-volume").unwrap();
    until(&mut app, "the level kept", |a| {
        shows(a, "\u{2212}10 dB") && muted(a) == Some(Checked::True)
    });
    peer.client.act(Action::StopShare(key));
    until(&mut app, "the popover gone with the watch", |a| {
        count(a, "share-view") == 0 && count(a, "popover") == 0
    });

    // 直播 opens its popover, whose 共享声音 is on at first.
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
    // The share captures only while someone watches.
    peer.watch("林舟");
    until(&mut app, "the capture", |_| {
        video.shared.lock().unwrap().len() == 1
    });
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
