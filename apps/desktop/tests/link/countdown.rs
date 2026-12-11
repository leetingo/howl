//! The retry countdown counts from the moment the wait arrives, not from
//! the last tick of the window's clock. On a manual clock the window's
//! ticks stop, while the core retries by the real one: a countdown that
//! counted from the last tick would grow with the real time passed.

use std::time::{Duration, SystemTime};

use crate::support::drive::{Driver, engine, seconds_left};
use crate::support::stoppable_server;
use howl_desktop::Config;
use nsh_core::platform::Os;
use nsh_core::time::Clock;

#[test]
fn the_countdown_starts_from_when_the_wait_arrives() {
    let (addr, key, stop) = stoppable_server();
    drop(stop);
    let dirs = tempfile::tempdir().unwrap();
    let mut engine = engine(
        Os::MacOs,
        Config {
            ..crate::support::config(
                dirs.path().join("me"),
                addr,
                key,
                Some(crate::support::invite(addr)),
            )
        },
    );
    engine.clock = Clock::manual(SystemTime::now());
    let mut app = Driver::launch(engine);
    // The core fails and waits, longer each time: 0.5, 1, 2, 4 and 8 s,
    // each ±20 %, then 15 s; 20 s in, the wait is at most 18 s.
    std::thread::sleep(Duration::from_secs(20));
    app.settle();
    let left = seconds_left(&app).expect("a countdown");
    assert!(left <= 18, "{left} s left, counted from the start");
}
