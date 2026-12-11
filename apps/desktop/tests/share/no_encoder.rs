//! A device without an encoder offers no share, whatever its platform:
//! 共享屏幕 does nothing and says why, and no press opens the picker. On
//! a Windows too old to share, the reason names the Windows that shares.

use std::time::Duration;

use crate::support::drive::{named, nodes, start, until};
use crate::support::stoppable_server;
use crate::support::video::{FakeVideo, config};
use nsh_core::Checked;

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
