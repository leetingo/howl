//! Data that starts no core: a later build wrote it, or it does not open.
//! The window says which and what to do, closing it ends the app, and the
//! app leaves the data as it is.

use std::sync::Arc;

use crate::support::drive::{named, start, start_on, until};
use crate::support::{first_launch, server};
use howl_client::{Client, STORE_FILE};
use nsh_core::Command;
use nsh_core::desktop::{DesktopCommand, WindowRequest};
use nsh_core::platform::Os;

/// Drives `flows::NEWER_DATA`.
#[test]
fn data_from_a_later_build_asks_for_an_update_and_stays_as_it_is() {
    crate::support::drives(&[howl_ui::flows::NEWER_DATA]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path().join("me");
    drop(Client::start(&dir, Box::new(()), Arc::new(()), |_| {}).unwrap());
    let store = dir.join(STORE_FILE);
    let newer = rusqlite::Connection::open(&store).unwrap();
    newer.pragma_update(None, "user_version", 999).unwrap();
    drop(newer);
    let before = std::fs::read(&store).unwrap();

    let mut app = start(crate::support::config(&dir, addr, key, None));
    until(&mut app, "the request to update", |a| {
        named(a, "数据来自更新版本的 Howl").is_some() && named(a, "请更新 Howl").is_some()
    });
    assert!(named(&app, "加入").is_none(), "no way in");
    app.press("role:button[打开发布页]").unwrap();
    until(&mut app, "the newest release in the browser", |a| {
        a.screen().opened_urls() == ["https://github.com/leetingo/howl/releases/latest"]
    });
    drop(app);
    assert_eq!(std::fs::read(&store).unwrap(), before, "left as it was");
}

/// Windows hands each later launch to the process that runs, so one left
/// with no window would keep Howl from ever opening again. Drives
/// `flows::UNREADABLE_DATA`.
#[test]
fn data_that_does_not_open_shows_a_window_whose_close_ends_the_app() {
    crate::support::drives(&[howl_ui::flows::UNREADABLE_DATA]);
    for os in [Os::Windows, Os::MacOs] {
        let dirs = tempfile::tempdir().unwrap();
        let store = dirs.path().join(STORE_FILE);
        let damaged = [0x5a; 4096];
        std::fs::write(&store, damaged).unwrap();

        let mut app = start_on(os, first_launch(dirs.path()));
        until(&mut app, "why Howl does not start", |a| {
            named(a, "无法打开 Howl 的数据").is_some()
                && named(a, "请检查存储空间，然后重新启动 Howl").is_some()
        });
        let page = named(&app, "打开发布页");
        assert!(page.is_none(), "{os:?}: an update does not help");
        app.reopen().unwrap();
        let focused = (app.screen().commands().iter()).any(|(_, c)| match c {
            Command::Desktop(d) => matches!(**d, DesktopCommand::Request(WindowRequest::Focus)),
            _ => false,
        });
        assert!(focused, "{os:?}: a later launch brings the window forward");
        assert!(!app.quit(), "{os:?}: the window is open");
        app.press_window_close("main").unwrap();
        assert!(app.quit(), "{os:?}: the app ends with its window");
        drop(app);
        let after = std::fs::read(&store).unwrap();
        assert_eq!(after, damaged, "{os:?}: left as it was");
    }
}
