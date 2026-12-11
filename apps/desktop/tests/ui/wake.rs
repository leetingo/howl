//! A wake from sleep, or a new network, dials a link that waits to retry
//! at once, not at the end of its wait: a sleep or a new network may have
//! ended what kept the server out of reach. One such dial waits for a wait
//! that runs its course before the next, so a network that keeps changing
//! does not dial faster than the waits.

use std::time::{Duration, Instant};

use crate::support::drive::{named, seconds_left, start, until};
use crate::support::{invite, server_on_db};
use howl_ui::core::ServerKey;
use nsh_core::platform::NetworkKind;
use nsh_testing::Headless;

/// Waits until the next try is at least 3 s off, so a dial now tells
/// from the core's own.
fn long_wait(app: &mut Headless) {
    until(app, "a long wait", |a| {
        seconds_left(a).is_some_and(|s| s >= 3)
    });
}

/// Lets the core's own retry run out and fail, so the next change of
/// network may cut a wait short again.
fn own_retry_fails(app: &mut Headless) {
    until(app, "the wait runs low", |a| {
        seconds_left(a).is_some_and(|s| s <= 2)
    });
    long_wait(app);
}

fn back_at_once(app: &mut Headless, what: &str) {
    let at = Instant::now();
    until(app, what, |a| named(a, "已连接，大厅 / 杭州").is_some());
    assert!(
        at.elapsed() < Duration::from_secs(2),
        "{what}: back with the core's own try"
    );
}

#[test]
fn a_wake_or_a_new_network_dials_at_once() {
    let dirs = tempfile::tempdir().unwrap();
    // On a file, so the user is still a member once the server is back.
    let db = dirs.path().join("server.db");
    let (addr, keys, stop) =
        server_on_db("127.0.0.1:0", howl_server::Keypair::generate(), &db, true);
    let key = ServerKey(*keys.public());
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(invite(addr)),
    ));
    until(&mut app, "the room", |a| named(a, "离开").is_some());

    drop(stop);
    long_wait(&mut app);
    let (_, keys, again) = server_on_db(&addr.to_string(), keys, &db, false);
    app.set_environment("a wake", |e| e.wake_count += 1)
        .unwrap();
    back_at_once(&mut app, "the room after the wake");

    drop(again);
    own_retry_fails(&mut app);
    let (_, _, _again) = server_on_db(&addr.to_string(), keys, &db, false);
    app.set_environment("a new network", |e| {
        e.network.kind = NetworkKind::Wired;
    })
    .unwrap();
    back_at_once(&mut app, "the room on the new network");
}
