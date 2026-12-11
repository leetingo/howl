//! A share and a watch on a server out of view: the call bar's
//! 我的直播 stops the share, and the panel names the watch, which a press
//! goes back to.

use crate::support::drive::{named, nodes, start, until};
use crate::support::video::{FakeVideo, config};
use crate::support::{Peer, named_server, server};
use howl_client::ShareSource;
use howl_desktop::Invite;
use nsh_core::Checked;
use nsh_testing::Headless;

/// The call bar's share key: what pressing it opens, whether it is on,
/// and whether it is disabled.
fn share_button(app: &Headless) -> Option<(String, Option<Checked>, bool)> {
    let node = (nodes(app).into_iter()).find(|n| n.name == "共享屏幕" || n.name == "我的直播")?;
    Some((node.name, node.pressed, node.disabled))
}

fn start_button(app: &Headless) -> bool {
    share_button(app) == Some(("共享屏幕".into(), Some(Checked::False), false))
}

fn stop_button(app: &Headless) -> bool {
    share_button(app) == Some(("我的直播".into(), Some(Checked::True), false))
}

/// A share and a watch go on while the window shows another server: the
/// call bar's 我的直播 stops the share, and the strip names the watch,
/// which a press goes back to.
/// Drives `flows::SHARE` and `flows::WATCH`.
#[test]
fn the_voice_panel_stops_a_share_and_names_a_watch_on_another_server() {
    crate::support::drives(&[howl_ui::flows::SHARE, howl_ui::flows::WATCH]);
    let (hz, hz_key) = server();
    let (sh, sh_key) = named_server("上海");
    let dirs = tempfile::tempdir().unwrap();
    let _xu = Peer::sharing(
        &dirs.path().join("xu"),
        hz,
        hz_key,
        "老许",
        0,
        FakeVideo::default(),
        ShareSource::Window(7),
    );
    let video = FakeVideo::default();
    let mut app = start(config(dirs.path(), hz, hz_key, &video));
    let share_view = |a: &Headless| a.screen().count("id:share-view").unwrap();
    until(&mut app, "老许's badge", |a| {
        named(a, "观看老许的窗口").is_some()
    });
    app.press("id:tree >> role:button[观看老许的窗口]").unwrap();
    until(&mut app, "the watch", |a| share_view(a) == 1);
    app.press("id:share").unwrap();
    app.press("id:start-share").unwrap();
    until(&mut app, "the picker", |_| video.picking());
    video.answer(Ok(Some(ShareSource::Screen(1))));
    until(&mut app, "the share", stop_button);

    app.press("id:add").unwrap();
    app.wait_id("role:button[加入]");
    let invite = Invite {
        addr: sh.to_string(),
        key: sh_key,
        token: Some(crate::support::invite(sh)),
        channel: None,
    };
    app.type_text("id:address", &invite.link()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "the call in 上海", |a| {
        named(a, "已连接，大厅 / 上海").is_some() && named(a, "正在观看 老许").is_some()
    });
    assert_eq!(share_view(&app), 0);
    assert!(stop_button(&app), "{:?}", share_button(&app));

    // Back to the watch only shows 杭州: the call stays in 上海.
    app.press("role:button[正在观看 老许]").unwrap();
    until(&mut app, "back to the watch", |a| {
        share_view(a) == 1 && named(a, "已连接，大厅 / 上海").is_some()
    });
    assert!(named(&app, "正在观看 老许").is_none(), "the share in view");

    app.press("role:button[上海]").unwrap();
    until(&mut app, "上海's call bar again", |a| {
        named(a, "正在观看 老许").is_some()
    });
    app.press("id:share").unwrap();
    app.press("id:stop-share").unwrap();
    until(&mut app, "the share stopped from 上海", start_button);
}
