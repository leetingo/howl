//! The sharer's side of a running share in 我的直播, which the call
//! bar's 共享屏幕 opens: the quality menu, whose choices follow the size of
//! what was picked, and who watches.

use crate::support::drive::{Driver, named, start, until};
use crate::support::video::{FakeVideo, config};
use crate::support::{Peer, server};
use howl_client::{ShareQuality, ShareSource};

/// Opens 我的直播 unless it is open.
fn open(app: &mut Driver) {
    if app.screen().layout("id:my-live").unwrap().is_none() {
        app.press("id:share").unwrap();
    }
    app.wait_id("id:my-live");
}

/// The quality menu's items, and the one checked.
fn menu(app: &mut Driver) -> (Vec<String>, Option<String>) {
    open(app);
    app.press("id:quality").unwrap();
    let items = app.menu().expect("the quality menu");
    let checked = (items.iter())
        .find(|e| e.checked == Some(true))
        .map(|e| e.label.clone());
    (items.into_iter().map(|e| e.label).collect(), checked)
}

/// A share starts at 1080p. The menu offers 原始 and each size that would
/// shrink the 1440p display picked, so neither 2160p nor 1440p; a choice
/// starts the share's encoder again at that size, while the watcher goes
/// on watching. The panel names who watches, and says when no one does.
/// Drives `flows::SHARE_QUALITY`.
#[test]
fn a_sharer_chooses_the_quality_and_sees_who_watches() {
    crate::support::drives(&[howl_ui::flows::SHARE_QUALITY]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let video = FakeVideo::default();
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "the room", |a| {
        named(a, "共享屏幕").is_some_and(|n| !n.disabled)
    });
    app.press("id:share").unwrap();
    app.press("id:start-share").unwrap();
    until(&mut app, "the picker", |_| video.picking());
    video.answer(Ok(Some(ShareSource::Screen(1))));
    until(&mut app, "the share", |a| named(a, "我的直播").is_some());
    open(&mut app);
    until(&mut app, "the share and its quality", |a| {
        named(a, "画质，1080p").is_some() && named(a, "无人观看").is_some()
    });

    let peer_video = FakeVideo::default();
    let xu = Peer::join_with_video(
        &dirs.path().join("xu"),
        addr,
        key,
        "老许",
        0,
        peer_video.clone(),
    );
    until(&mut app, "老许 in the call", |a| {
        a.screen().count("id:people >> role:button[老许]").unwrap() == 1
    });
    xu.watch("林舟");
    open(&mut app);
    until(&mut app, "老许 watching", |a| {
        named(a, "老许 正在观看").is_some() && peer_video.decoded() > 0
    });
    assert_eq!(*video.qualities.lock().unwrap(), [ShareQuality::P1080]);

    let (items, checked) = menu(&mut app);
    assert_eq!(items, ["原始", "1080p", "720p"]);
    assert_eq!(checked.as_deref(), Some("1080p"));
    app.choose_menu_item("720p").unwrap();
    open(&mut app);
    until(&mut app, "the new quality", |a| {
        named(a, "画质，720p").is_some() && video.qualities.lock().unwrap().len() == 2
    });
    assert_eq!(
        *video.qualities.lock().unwrap(),
        [ShareQuality::P1080, ShareQuality::P720]
    );
    let before = peer_video.decoded();
    until(&mut app, "frames at 720p", |a| {
        peer_video.decoded() > before + 5 && named(a, "老许 正在观看").is_some()
    });

    let (_, checked) = menu(&mut app);
    assert_eq!(checked.as_deref(), Some("720p"));
    app.choose_menu_item("原始").unwrap();
    open(&mut app);
    until(&mut app, "the source's size", |a| {
        named(a, "画质，原始").is_some()
    });
    assert_eq!(
        video.qualities.lock().unwrap().last(),
        Some(&ShareQuality::Original)
    );

    drop(xu);
    until(&mut app, "no one watches", |a| {
        named(a, "无人观看").is_some()
    });
    app.press("id:stop-share").unwrap();
    until(&mut app, "the share stopped", |a| {
        named(a, "共享屏幕").is_some() && named(a, "画质，原始").is_none()
    });
}
