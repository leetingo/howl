//! A link back within about a second never shows down: no 正在重连, no
//! 立即重试 and no dimmed room, as if it never dropped. An open window
//! and what the user typed in it stay; a longer drop closes the window.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::support::drive::{
    Driver, named, nodes, opacity, open_chat, sends, start, start_on, until,
};
use crate::support::video::FakeVideo;
use crate::support::{Pipe, invite, server};
use howl_client::{ShareSource, Shareable};
use howl_ui::core::ServerKey;
use nsh_core::platform::Os;
use nsh_testing::Headless;

/// How long the window holds a dropped link.
const GRACE: Duration = Duration::from_secs(1);
const ONLINE: &str = "已连接，大厅 / 杭州";

fn open(addr: SocketAddr, key: ServerKey, pipe: &Pipe, dir: &std::path::Path) -> Driver {
    let mut app = start(crate::support::config(
        dir.join("me"),
        pipe.addr,
        key,
        Some(invite(addr)),
    ));
    open_chat(&mut app);
    until(&mut app, "the room", |a| {
        named(a, ONLINE).is_some() && sends(a)
    });
    app
}

#[test]
fn a_link_back_within_the_grace_never_shows_down() {
    let (addr, key) = server();
    let pipe = Pipe::to(addr);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = open(addr, key, &pipe, dirs.path());
    let cut = Instant::now();
    pipe.cut(false);
    // The core dials again after about half a second. The window looks
    // at every frame until well past the grace.
    let (mut gone, mut back, mut down) = (None, None, Vec::new());
    while cut.elapsed() < GRACE + Duration::from_millis(500) {
        app.wait(Duration::from_millis(10)).unwrap();
        let at = cut.elapsed();
        if !sends(&app) {
            gone.get_or_insert(at);
        } else if gone.is_some() {
            back.get_or_insert(at);
        }
        let shows_down = nodes(&app)
            .iter()
            .any(|n| n.name == "立即重试" || n.name.starts_with("正在重连"))
            || opacity(&app, "id:chat") < 1.0
            || named(&app, ONLINE).is_none();
        if shows_down {
            down.push(at);
        }
    }
    assert!(gone.is_some(), "the link never dropped");
    let back = back.expect("the link came back");
    assert!(back < GRACE, "the link came back {back:?} after the cut");
    assert!(down.is_empty(), "the window showed the drop at {down:?}");
}

/// An admin's 服务器设置 and the name typed there stay through a drop
/// the window hides; a drop past the grace closes them as it shows.
#[test]
fn a_link_back_within_the_grace_keeps_server_settings_and_the_name_typed() {
    let (addr, key, admin) = crate::support::members_only_server();
    let pipe = Pipe::to(addr);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        pipe.addr,
        key,
        Some(admin),
    ));
    open_chat(&mut app);
    until(&mut app, "online as admin", |a| {
        named(a, "林舟（你），管理员").is_some() && sends(a)
    });
    app.press("id:server").unwrap();
    app.choose_menu_item("服务器设置…").unwrap();
    app.wait_id("id:server-name");
    app.clear("id:server-name").unwrap();
    app.type_text("id:server-name", "西湖").unwrap();
    let kept = |a: &Headless| a.screen().input_text("id:server-name").unwrap() == Some("西湖");
    assert!(kept(&app));

    let cut = Instant::now();
    pipe.cut(false);
    let (mut gone, mut lost) = (false, Vec::new());
    while cut.elapsed() < GRACE + Duration::from_millis(500) {
        app.wait(Duration::from_millis(10)).unwrap();
        gone |= !sends(&app);
        if !kept(&app) {
            lost.push(cut.elapsed());
        }
    }
    assert!(gone, "the link never dropped");
    assert!(sends(&app), "the link came back");
    assert!(lost.is_empty(), "the settings or the name went at {lost:?}");

    // A drop past the grace closes the settings, once it shows.
    let cut = Instant::now();
    pipe.cut(true);
    until(&mut app, "the settings closed", |a| {
        a.screen().layout("id:server-name").unwrap().is_none()
    });
    assert!(
        cut.elapsed() >= GRACE,
        "closed {:?} after the cut",
        cut.elapsed()
    );
    let windows = app.window_ids().unwrap();
    assert!(!windows.contains(&"server-settings".to_owned()));
    let down = (nodes(&app).iter()).any(|n| n.name == "立即重试" || n.name.starts_with("正在重连"));
    assert!(down, "the window shows the drop");
}

/// The app's share picker, opened in a channel other than the first,
/// stays through a drop the window hides: the link back lands in the
/// first channel and then goes back. A move to another channel closes
/// it.
#[test]
fn a_link_back_within_the_grace_keeps_the_share_picker_in_any_channel() {
    let (addr, key) = server();
    let pipe = Pipe::to(addr);
    let dirs = tempfile::tempdir().unwrap();
    let video = FakeVideo::listing(vec![Shareable {
        source: ShareSource::Screen(2),
        app: String::new(),
        title: String::new(),
        width: 2560,
        height: 1440,
        main: true,
    }]);
    let mut config = howl_desktop::Config {
        video: Some(Arc::new(video.clone())),
        ..crate::support::config(dirs.path().join("me"), pipe.addr, key, Some(invite(addr)))
    };
    config.server.as_mut().unwrap().channel = Some("游戏开黑".into());
    let mut app = start_on(Os::Windows, config);
    open_chat(&mut app);
    let in_channel = |a: &Headless| named(a, "已连接，游戏开黑 / 杭州").is_some() && sends(a);
    let usable = |a: &Headless| named(a, "共享屏幕").is_some_and(|n| !n.disabled);
    until(&mut app, "in 游戏开黑", |a| in_channel(a) && usable(a));
    let open = |a: &Headless| a.screen().count("id:share-picker").unwrap() == 1;
    app.press("id:share").unwrap();
    app.press("id:start-share").unwrap();
    until(&mut app, "the picker", open);

    let cut = Instant::now();
    pipe.cut(false);
    let (mut gone, mut closed) = (false, Vec::new());
    while cut.elapsed() < GRACE + Duration::from_millis(500) {
        app.wait(Duration::from_millis(10)).unwrap();
        gone |= !sends(&app);
        if !open(&app) {
            closed.push(cut.elapsed());
        }
    }
    assert!(gone, "the link never dropped");
    until(&mut app, "back in 游戏开黑", in_channel);
    assert!(closed.is_empty(), "the picker closed at {closed:?}");
    assert!(open(&app), "the picker stays");

    app.press("id:tree >> role:button[自习室]").unwrap();
    until(&mut app, "the picker gone", |a| !open(a));
}

/// An admin's invite links, asked for on a link that died, fill once the
/// link is back within the grace; the window stays through the drop.
#[test]
fn a_link_back_within_the_grace_fills_the_invite_links_asked_on_the_dead_link() {
    let (addr, key, admin, _) = crate::support::members_only_server_with(1);
    let pipe = Pipe::to(addr);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        pipe.addr,
        key,
        Some(admin),
    ));
    open_chat(&mut app);
    until(&mut app, "online as admin", |a| {
        named(a, "林舟（你），管理员").is_some() && sends(a)
    });
    let open = |a: &mut Headless| a.window_ids().unwrap().contains(&"invites".to_owned());
    let listed = |a: &Headless| nodes(a).iter().any(|n| n.name.starts_with("成员邀请"));

    pipe.hold();
    app.press("id:server").unwrap();
    app.choose_menu_item("邀请链接…").unwrap();
    app.wait(Duration::from_millis(500)).unwrap();
    assert!(open(&mut app), "the window opened");
    assert!(!listed(&app), "the request was lost");

    let cut = Instant::now();
    pipe.cut(false);
    until(&mut app, "the invite links listed", listed);
    assert!(
        cut.elapsed() < GRACE * 2,
        "listed {:?} after the cut",
        cut.elapsed()
    );
    assert!(open(&mut app), "the window stays");
}
