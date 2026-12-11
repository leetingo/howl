//! A start with an invite while another server is saved: the window shows
//! the invited server, not the saved one the core lists first.

use std::sync::Arc;

use crate::support::drive::{named, start, until};
use crate::support::{named_server, server};
use howl_client::{Action, Client};

#[test]
fn the_invite_at_start_comes_into_view() {
    let (saved_addr, saved_key) = server();
    let (addr, key) = named_server("上海");
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path().join("me");
    {
        let client = Client::start(&dir, Box::new(()), Arc::new(()), |_| {}).unwrap();
        client.act(Action::AddServer {
            key: saved_key,
            addr: saved_addr.to_string(),
            invite: None,
            channel: None,
        });
    }
    let config = crate::support::config(dir, addr, key, Some(crate::support::invite(addr)));
    let mut app = start(config);
    until(&mut app, "上海's room", |a| {
        a.screen().texts().contains(&"上海") && named(a, "离开").is_some()
    });
    // Never joined, the saved server goes by its host.
    let saved = saved_addr.ip().to_string();
    assert!(!app.screen().texts().contains(&saved.as_str()));
}

/// Apps started one right after another, as the test harness starts them,
/// each run on the config given for it: an app takes its config only once
/// its engine runs, after its start returned.
#[test]
fn apps_started_at_once_each_take_their_own_config() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let dir = |n: usize| dirs.path().join(format!("app{n}"));
    let mut apps: Vec<_> = (0..4)
        .map(|n| start(crate::support::config(dir(n), addr, key, None)))
        .collect();
    for (n, app) in apps.iter_mut().enumerate() {
        until(app, "its own client", |_| {
            dir(n).join(howl_client::IDENTITY_FILE).exists()
        });
    }
}
