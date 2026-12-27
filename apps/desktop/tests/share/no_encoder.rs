//! A device without an encoder offers no share, whatever its platform:
//! 共享屏幕 does nothing and says why, and no press opens the picker. On
//! a Windows too old to share, the reason names the Windows that shares.
//! An encoder that was only busy as the app started is found later.

use std::time::Duration;

use crate::support::drive::{named, nodes, start, until};
use crate::support::video::{FakeVideo, config};
use crate::support::{open_server, server, stoppable_server};
use nsh_core::Checked;
use nsh_core::platform::Lifecycle;

#[test]
fn a_device_that_cannot_encode_offers_no_share() {
    let (addr, key, _stop) = stoppable_server();
    let dirs = tempfile::tempdir().unwrap();
    let video = FakeVideo::without_encoder();
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "the reason", |a| {
        named(a, "此设备不支持屏幕共享").is_some()
    });
    let button = nodes(&app).into_iter().find(|n| n.name == "共享屏幕");
    assert!(
        button.is_some_and(|b| b.disabled && b.pressed == Some(Checked::False)),
        "{:?}",
        named(&app, "共享屏幕")
    );
    let _ = app.press("id:share");
    app.wait(Duration::from_millis(100)).unwrap();
    assert!(!video.picking(), "no picker");
}

#[test]
fn an_old_windows_names_the_windows_that_shares() {
    let (addr, key, _stop) = stoppable_server();
    let dirs = tempfile::tempdir().unwrap();
    let video = FakeVideo::on_old_windows();
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "the reason", |a| {
        named(a, "需要 Windows 11").is_some()
    });
    assert!(named(&app, "此设备不支持屏幕共享").is_none());
    let button = nodes(&app).into_iter().find(|n| n.name == "共享屏幕");
    assert!(
        button.is_some_and(|b| b.disabled),
        "{:?}",
        named(&app, "共享屏幕")
    );
}

/// Another app held the encoder as this one started. The user frees it and
/// comes back, still in the call.
#[test]
fn an_encoder_busy_at_the_start_is_found_when_the_user_comes_back() {
    let (addr, key, _stop) = stoppable_server();
    let dirs = tempfile::tempdir().unwrap();
    let video = FakeVideo::without_encoder();
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "the reason", |a| {
        named(a, "此设备不支持屏幕共享").is_some()
    });
    app.set_environment("away", |e| e.lifecycle = Lifecycle::Inactive)
        .unwrap();
    video.encoder_is_free();
    app.set_environment("back", |e| e.lifecycle = Lifecycle::Active)
        .unwrap();
    until(&mut app, "共享屏幕", |a| {
        named(a, "共享屏幕").is_some_and(|b| !b.disabled)
            && named(a, "此设备不支持屏幕共享").is_none()
    });
}

/// The user frees the encoder and enters the voice of another server, with
/// the app in front all the time.
#[test]
fn an_encoder_busy_at_the_start_is_found_in_the_next_call() {
    let (first, first_key) = server();
    let (second, _) = open_server();
    let dirs = tempfile::tempdir().unwrap();
    let video = FakeVideo::without_encoder();
    let mut app = start(config(dirs.path(), first, first_key, &video));
    until(&mut app, "the reason, in the first call", |a| {
        named(a, "此设备不支持屏幕共享").is_some() && named(a, "离开语音").is_some()
    });
    video.encoder_is_free();
    app.press("id:add").unwrap();
    app.wait_id("id:address");
    app.type_text("id:address", &second.to_string()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "共享屏幕", |a| {
        named(a, "共享屏幕").is_some_and(|b| !b.disabled)
    });
}
