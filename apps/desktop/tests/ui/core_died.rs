//! The core dies while the app runs: the window says so and what to do, in
//! place of a call that is over, and closing it ends the app. An app that
//! quits says nothing of the kind.

use std::time::Duration;

use crate::support::drive::{Driver, engine, named, start_on, until};
use crate::support::tray::Icon;
use crate::support::{Peer, config, invite, server};
use howl_client::harness::Dying;
use howl_ui::live::end_core;
use nsh_core::element::desktop::on_reopen;
use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_engine::Root;
use nsh_testing::Headless;

fn says_so(app: &Headless) -> bool {
    named(app, "Howl 出错，通话和消息已停止").is_some() && named(app, "请重新启动 Howl").is_some()
}

/// Drives `flows::CORE_DIED`, with the window open and with it closed.
#[test]
fn a_dead_core_shows_a_page_whose_close_ends_the_app() {
    crate::support::drives(&[howl_ui::flows::CORE_DIED]);
    let (addr, key) = server();
    for (os, closed) in [(Os::MacOs, false), (Os::Windows, true)] {
        let dirs = tempfile::tempdir().unwrap();
        let media = Dying::default();
        let mut config = config(dirs.path(), addr, key, Some(invite(addr)));
        config.media = Some(Box::new(media.clone()));
        let mut app = start_on(os, config);
        let icon = Icon::watch(&mut app);
        until(&mut app, "the call", |a| named(a, "离开语音").is_some());
        assert!(!says_so(&app));
        if closed {
            app.press_window_close("main").unwrap();
            until(&mut app, "no window", |a| named(a, "离开语音").is_none());
        }
        media.die();
        until(&mut app, "what happened", says_so);
        assert!(named(&app, "离开语音").is_none(), "{os:?}: no call");
        let labels = icon.labels();
        assert!(
            !labels.iter().any(|l| l == "断开连接"),
            "{os:?}: {labels:?}"
        );
        assert!(!app.quit(), "{os:?}: the window is open");
        app.press_window_close("main").unwrap();
        assert!(app.quit(), "{os:?}: the app ends with its window");
    }
}

/// The app, whose core ends as at a quit when the system asks it to show
/// itself: a real quit leaves no window to look at.
#[component]
fn Quits() -> impl IntoElement {
    on_reopen(end_core);
    howl_desktop::app()
}

#[test]
fn a_quit_does_not_show_the_page() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "小周", 0, false);
    let me = config(dirs.path().join("me"), addr, key, Some(invite(addr)));
    let mut engine = engine(Os::MacOs, me);
    engine.app = Root::of::<Quits>().into();
    let mut app = Driver::launch(engine);
    until(&mut app, "the call", |a| named(a, "离开语音").is_some());
    until(&mut app, "the peer sees this user", |_| {
        peer.sees_muted("林舟").is_some()
    });
    app.reopen().unwrap();
    until(&mut app, "the core's end", |_| {
        peer.sees_muted("林舟").is_none()
    });
    app.wait(Duration::from_millis(500)).unwrap();
    assert!(!says_so(&app));
}
