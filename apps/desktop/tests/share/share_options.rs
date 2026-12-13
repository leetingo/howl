//! The share's options in the popover of the call bar's share key: 帧率
//! and 码率 before and during a share, and 共享声音 only where the device
//! carries a share's sound.

use crate::support::drive::{named, start, until};
use crate::support::video::{FakeVideo, config};
use crate::support::{Peer, server};
use howl_client::{ShareBitrate, ShareSource};

/// Opens the popover unless it is open.
fn open(app: &mut nsh_testing::Headless) {
    if app.screen().layout("id:my-live").unwrap().is_none() {
        app.press("id:share").unwrap();
    }
    app.wait_for_within("id:my-live", crate::support::drive::WAIT)
        .unwrap();
}

/// The menu `id` opens: its items, and the one checked.
fn menu(app: &mut nsh_testing::Headless, id: &str) -> (Vec<String>, Option<String>) {
    open(app);
    app.press(&format!("id:{id}")).unwrap();
    let items = app.menu().expect("the menu");
    let checked = (items.iter())
        .find(|e| e.checked == Some(true))
        .map(|e| e.label.clone());
    (items.into_iter().map(|e| e.label).collect(), checked)
}

/// 帧率 offers what the device sends, the most checked at first, and 码率
/// starts at 自动. Choices made before a share start it at them; a choice
/// during a share starts it again at the new rate. The share sound's
/// switch shows, as this device carries it.
/// Drives `flows::SHARE_OPTIONS` and `flows::SHARE_SOUND`.
#[test]
fn the_frame_rate_and_the_bitrate_start_the_share_again() {
    crate::support::drives(&[howl_ui::flows::SHARE_OPTIONS, howl_ui::flows::SHARE_SOUND]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let video = FakeVideo::default();
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "the room", |a| {
        named(a, "共享屏幕").is_some_and(|n| !n.disabled)
    });

    open(&mut app);
    assert!(named(&app, "共享声音").is_some(), "this device carries it");
    let (items, checked) = menu(&mut app, "fps");
    assert_eq!(items, ["15 fps", "30 fps", "60 fps"]);
    assert_eq!(checked.as_deref(), Some("60 fps"));
    app.choose_menu_item("30 fps").unwrap();
    let (items, checked) = menu(&mut app, "bitrate");
    assert_eq!(
        items,
        ["自动", "2 Mbps", "4 Mbps", "8 Mbps", "16 Mbps", "30 Mbps"]
    );
    assert_eq!(checked.as_deref(), Some("自动"));
    app.choose_menu_item("8 Mbps").unwrap();
    open(&mut app);
    until(&mut app, "both choices", |a| {
        named(a, "帧率，30 fps").is_some() && named(a, "码率，8 Mbps").is_some()
    });

    app.press("id:start-share").unwrap();
    until(&mut app, "the picker", |_| video.picking());
    video.answer(Ok(Some(ShareSource::Screen(1))));
    until(&mut app, "the share", |a| named(a, "我的直播").is_some());
    let xu = Peer::join_with_video(
        &dirs.path().join("xu"),
        addr,
        key,
        "老许",
        0,
        FakeVideo::default(),
    );
    xu.watch("林舟");
    let eight = ShareBitrate::M8.bps();
    until(&mut app, "the share at the choices", |_| {
        video.layouts.lock().unwrap().first() == Some(&(30, eight))
    });

    let (_, checked) = menu(&mut app, "fps");
    assert_eq!(checked.as_deref(), Some("30 fps"));
    app.choose_menu_item("15 fps").unwrap();
    until(&mut app, "the share started again", |_| {
        video.layouts.lock().unwrap().last() == Some(&(15, eight))
    });
    let (_, checked) = menu(&mut app, "bitrate");
    assert_eq!(checked.as_deref(), Some("8 Mbps"));
    app.choose_menu_item("自动").unwrap();
    until(&mut app, "the share at its own rate", |_| {
        video.layouts.lock().unwrap().last() == Some(&(15, None))
    });
    open(&mut app);
    until(&mut app, "the note on the preview", |a| {
        a.screen()
            .texts()
            .contains(&"预览显示最高画质，观看者收到的画质可能更低")
    });
}

/// A device that carries no sound of a share shows no 共享声音, before a
/// share or during one.
#[test]
fn no_share_sound_where_the_device_carries_none() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let video = FakeVideo::without_sound();
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "the room", |a| {
        named(a, "共享屏幕").is_some_and(|n| !n.disabled)
    });
    open(&mut app);
    assert!(named(&app, "帧率，60 fps").is_some());
    assert!(named(&app, "共享声音").is_none());
    app.press("id:start-share").unwrap();
    until(&mut app, "the picker", |_| video.picking());
    video.answer(Ok(Some(ShareSource::Screen(1))));
    until(&mut app, "the share", |a| named(a, "我的直播").is_some());
    open(&mut app);
    until(&mut app, "我的直播", |a| {
        named(a, "码率，自动").is_some()
    });
    assert!(named(&app, "共享声音").is_none());
}
