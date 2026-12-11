//! Data a later build wrote: the window says so and asks for an update,
//! and the app leaves the data as it is.

use std::sync::Arc;

use crate::support::drive::{named, start, until};
use crate::support::server;
use howl_client::{Client, STORE_FILE};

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
    drop(app);
    assert_eq!(std::fs::read(&store).unwrap(), before, "left as it was");
}
