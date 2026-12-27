//! Screen sharing from the window: the call bar's share key, its
//! popover's 共享 and the system's picker, 我的直播 and its 停止共享, the
//! 直播 tag on this user's row, why the picker failed, and the channel's
//! limit.

use std::time::{Duration, Instant};

use crate::support::drive::{Driver, WAIT, named, nodes, start, until};
use crate::support::video::{FakeVideo, config};
use crate::support::{Peer, stoppable_server};
use howl_client::{ShareProblem, ShareSource};
use nsh_core::Checked;
use nsh_testing::Headless;

/// The call bar's share key: what pressing it opens, whether it is on,
/// and whether it is disabled.
fn share_button(app: &Headless) -> Option<(String, Option<Checked>, bool)> {
    let node = (nodes(app).into_iter()).find(|n| n.name == "共享屏幕" || n.name == "我的直播")?;
    Some((node.name, node.pressed, node.disabled))
}

fn usable(app: &Headless) -> bool {
    share_button(app).is_some_and(|b| !b.2)
}

fn start_button(app: &Headless) -> bool {
    share_button(app) == Some(("共享屏幕".into(), Some(Checked::False), false))
}

fn stop_button(app: &Headless) -> bool {
    share_button(app) == Some(("我的直播".into(), Some(Checked::True), false))
}

/// Presses 共享屏幕, then its 共享.
fn start_share(app: &mut Driver) {
    app.press("id:share").unwrap();
    app.wait_id("id:start-share");
    app.press("id:start-share").unwrap();
}

/// Presses 共享屏幕 and its 共享, and answers the picker with `picked`.
fn pick(app: &mut Driver, video: &FakeVideo, picked: Result<Option<ShareSource>, ShareProblem>) {
    start_share(app);
    until(app, "the picker", |_| video.picking());
    video.answer(picked);
}

/// Presses the share key, which opens 我的直播 during a share, then 停止共享.
fn stop_share(app: &mut Driver) {
    app.press("id:share").unwrap();
    app.wait_id("id:stop-share");
    app.press("id:stop-share").unwrap();
}

/// Why the list of what to share could not show goes after its while,
/// also once the user left the call and joined again within it.
#[test]
fn why_the_list_failed_goes_after_its_while_across_a_rejoin() {
    crate::support::drives(&[howl_ui::flows::SHARE]);
    let (addr, key, _stop) = stoppable_server();
    let dirs = tempfile::tempdir().unwrap();
    let video = FakeVideo::unlisted(ShareProblem::NoPermission);
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "the room", usable);
    start_share(&mut app);
    until(&mut app, "the problem", |a| {
        named(a, "没有屏幕录制权限").is_some()
    });
    app.press("id:server").unwrap();
    app.choose_menu_item("断开连接").unwrap();
    app.wait_id("role:button[加入]");
    app.press("role:button[加入]").unwrap();
    until(&mut app, "the call again", |a| {
        named(a, "大厅，杭州").is_some()
    });
    until(&mut app, "the problem gone", |a| {
        named(a, "没有屏幕录制权限").is_none()
    });
}

/// Why the picker failed shows over the call bar for 3 s. A pick shares
/// the window or the screen, this user's row shows 直播, and 我的直播
/// stops the share, also while the link is down. A pick made after the
/// user moved or left shares nothing. While the others in the channel
/// hold as many shares as it may, the button does nothing and says why.
/// Drives `flows::SHARE`.
#[test]
fn a_pick_shares_until_stopped_within_the_channels_limit() {
    let (addr, key, stop) = stoppable_server();
    let dirs = tempfile::tempdir().unwrap();
    let video = FakeVideo::default();
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "the room", usable);
    assert!(start_button(&app));

    pick(&mut app, &video, Err(ShareProblem::NoPermission));
    until(&mut app, "the problem", |a| {
        named(a, "没有屏幕录制权限").is_some()
    });
    let shown = Instant::now();
    until(&mut app, "the problem gone", |a| {
        named(a, "没有屏幕录制权限").is_none()
    });
    assert!(shown.elapsed() >= Duration::from_millis(2_500), "for 3 s");

    pick(&mut app, &video, Ok(Some(ShareSource::Window(7))));
    until(&mut app, "the share", |a| {
        named(a, "直播").is_some() && stop_button(a)
    });
    stop_share(&mut app);
    until(&mut app, "the share stopped", |a| {
        named(a, "直播").is_none() && start_button(a)
    });

    // Picked in 大厅 after the user moved to 游戏开黑: nothing shares. The
    // next pick there does.
    start_share(&mut app);
    until(&mut app, "the picker", |_| video.picking());
    app.press("role:button[游戏开黑]").unwrap();
    until(&mut app, "the move", |a| {
        named(a, "游戏开黑，杭州").is_some()
    });
    video.answer(Ok(Some(ShareSource::Screen(1))));
    pick(&mut app, &video, Ok(Some(ShareSource::Window(8))));
    until(&mut app, "the share", |a| named(a, "直播").is_some());
    let shared = video.shared.lock().unwrap().clone();
    assert!(!shared.contains(&ShareSource::Screen(1)), "{shared:?}");
    stop_share(&mut app);
    until(&mut app, "the share stopped", start_button);

    // Picked after the user left the voice: nothing shares, also once the
    // user joins it again, back in 游戏开黑, whose chat still shows.
    start_share(&mut app);
    until(&mut app, "the picker", |_| video.picking());
    app.press("role:button[离开语音]").unwrap();
    app.wait_id("id:join-voice");
    video.answer(Ok(Some(ShareSource::Screen(1))));
    app.press("id:join-voice").unwrap();
    until(&mut app, "the call again", |a| {
        named(a, "游戏开黑，杭州").is_some()
    });
    assert!(start_button(&app), "{:?}", share_button(&app));
    app.press("id:tree >> role:button[大厅]").unwrap();
    until(&mut app, "大厅", |a| named(a, "大厅，杭州").is_some());

    // The popover open as the channel fills closes for good: it never
    // opens again by itself as a place frees.
    app.press("id:share").unwrap();
    app.wait_id("id:start-share");
    let peers: Vec<Peer> = ["甲", "乙", "丙"]
        .iter()
        .map(|name| {
            let dir = dirs.path().join(name);
            let video = FakeVideo::default();
            Peer::sharing(&dir, addr, key, name, 0, video, ShareSource::Screen(1))
        })
        .collect();
    until(&mut app, "the limit", |a| {
        share_button(a) == Some(("共享屏幕".into(), Some(Checked::False), true))
            && named(a, "频道内的共享已满").is_some()
    });
    // It leaves as its exit animation ends.
    app.wait_for_gone("id:start-share", WAIT).unwrap();
    drop(peers);
    until(&mut app, "the shares ended", usable);
    app.wait(Duration::from_millis(100)).unwrap();
    assert_eq!(
        app.screen().count("id:start-share").unwrap(),
        0,
        "the popover stays closed"
    );

    pick(&mut app, &video, Ok(Some(ShareSource::Window(7))));
    until(&mut app, "the share", stop_button);
    drop(stop);
    until(&mut app, "the link down", |a| {
        named(a, "立即重试").is_some()
    });
    assert!(stop_button(&app), "{:?}", share_button(&app));
    stop_share(&mut app);
    until(&mut app, "the share stopped", |a| {
        share_button(a) == Some(("共享屏幕".into(), Some(Checked::False), true))
    });
}
