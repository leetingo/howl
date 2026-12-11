//! The chat follows a new message only while the user reads at its end,
//! or when this user wrote it: scrolled back to read, someone else's
//! message leaves the list where it is, as on the phone.

use std::time::{Duration, Instant};

use crate::support::drive::{WAIT, named, open_chat, start, until};
use crate::support::{Peer, server};
use nsh_core::prelude::*;
use nsh_testing::Headless;

/// At the end, the chat cannot go further down; a probe that can goes
/// back where it was.
fn at_end(app: &mut Headless) -> bool {
    let moved = app.scroll("id:chat", px(10.0)).is_ok();
    if moved {
        app.scroll("id:chat", px(-10.0)).unwrap();
    }
    !moved
}

fn reach_end(app: &mut Headless, what: &str) {
    let deadline = Instant::now() + WAIT;
    while !at_end(app) {
        assert!(Instant::now() < deadline, "{what}");
        app.wait(Duration::from_millis(50)).unwrap();
    }
}

#[test]
fn the_chat_follows_a_new_message_only_at_its_end_or_for_ones_own() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("lan"), addr, key, "阿岚", 0, false);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    open_chat(&mut app);
    until(&mut app, "the room", |a| named(a, "阿岚").is_some());
    for i in 1..=60 {
        peer.say(&format!("第{i}条"));
    }
    until(&mut app, "the messages", |a| a.screen().shows("第60条"));
    reach_end(&mut app, "the newest never showed");
    app.scroll("id:chat", px(-600.0)).unwrap();
    peer.say("有人吗");
    until(&mut app, "their message", |a| a.screen().shows("有人吗"));
    app.wait(Duration::from_millis(300)).unwrap();
    assert!(!at_end(&mut app), "scrolled back, it stays");
    app.type_text("id:message", "我在").unwrap();
    app.submit("id:message").unwrap();
    until(&mut app, "my message", |a| a.screen().shows("我在"));
    reach_end(&mut app, "my message never followed");
}
