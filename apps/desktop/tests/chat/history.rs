//! The chat reads by day: a line names each day, a person's messages
//! close together share one name line, and such a message shows its time
//! only under the mouse.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::support::drive::{nodes, open_chat, place, start, until};
use crate::support::server_with_history;
use howl_ui::scene;
use nsh_core::prelude::*;

#[test]
fn days_and_one_name_line_for_a_person_s_messages_close_together() {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    // Yesterday, two minutes that share one day.
    let mut then = now - 24 * 3_600_000;
    if scene::day(then) != scene::day(then + 120_000) {
        then -= 3_600_000;
    }
    let (addr, key, _stop, _db) = server_with_history(&[
        ("阿岚", then, "昨晚谁在"),
        ("阿岚", then + 60_000, "我先睡了"),
        ("Bob", then + 120_000, "晚安"),
        ("Bob", now - 1_000, "早"),
    ]);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    open_chat(&mut app);
    until(&mut app, "the history", |a| {
        nodes(a).iter().any(|n| n.name.ends_with("：早"))
    });

    // One line per day, yesterday's above today's.
    let days = nodes(&app)
        .into_iter()
        .filter(|n| n.role == Some(AccessibilityRole::Header) && n.name.ends_with('日'))
        .count();
    assert_eq!(days, 2);
    let top = |day: u64| place(&app, &format!("text:{}", scene::day(day))).1;
    assert!(top(then) < top(now));

    // A name line for 阿岚 and two for Bob, one on each day.
    let lines = |name: &str| app.screen().texts().iter().filter(|t| **t == name).count();
    assert_eq!((lines("阿岚"), lines("Bob")), (1, 2));
    // A screen reader still hears who wrote each message.
    let second = nodes(&app)
        .into_iter()
        .find(|n| n.name.ends_with("：我先睡了"))
        .unwrap();
    assert!(second.name.starts_with("阿岚 "));

    // The continued message's time shows under the mouse.
    let time = format!("label:{} >> id:time", second.name);
    let shown = |a: &nsh_testing::Headless| {
        a.screen()
            .view_style(&time)
            .unwrap()
            .map(|s| s.effective_opacity)
    };
    assert_eq!(shown(&app), Some(0.0));
    app.hover(&format!("label:{}", second.name)).unwrap();
    until(&mut app, "the time under the mouse", |a| {
        shown(a) == Some(1.0)
    });
}
