//! The chat pages back: scrolled near its top it asks for older
//! messages, the message in view stays in place as they land, and the
//! top line, a button while there is more, ends at the first message.

use crate::support::drive::{named, nodes, open_chat, place, start, until};
use crate::support::server_with_history;
use nsh_core::prelude::{AccessibilityRole, Points, point};
use nsh_testing::Headless;

/// The row of message `text`, as a screen reader names it.
fn row(app: &Headless, text: &str) -> Option<String> {
    let said = format!("：{text}");
    (nodes(app).into_iter())
        .map(|n| n.name)
        .find(|n| n.ends_with(&said))
}

/// Drives `flows::OLDER_MESSAGES`.
#[test]
fn the_chat_pages_back_to_its_first_message_and_keeps_its_place() {
    crate::support::drives(&[howl_ui::flows::OLDER_MESSAGES]);
    // Sixty messages, two people taking turns, so each row has its name
    // line; the last 25 are on a day after the others, and the last
    // `HISTORY` of them come first.
    const DAY: u64 = 24 * 3_600_000;
    let start_ms = 1_700_000_000_000;
    let said: Vec<(&str, u64, String)> = (1..=60_u64)
        .map(|i| {
            let who = if i % 2 == 0 { "阿岚" } else { "Bob" };
            let day = if i > 35 { DAY } else { 0 };
            (who, start_ms + day + i * 60_000, format!("第{i}条"))
        })
        .collect();
    let said: Vec<(&str, u64, &str)> = (said.iter())
        .map(|(who, at, text)| (*who, *at, text.as_str()))
        .collect();
    let (addr, key, _stop, _db) = server_with_history(&said);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    open_chat(&mut app);
    until(&mut app, "the last page", |a| row(a, "第60条").is_some());
    assert!(row(&app, "第35条").is_none(), "only the last page at first");

    // 300 points under the list's top, then 100 more up, near the top: the
    // chat asks for the page before, and the message in view stays where
    // the scroll left it as the page lands.
    let list = "label:消息";
    let (_, top, _, _) = place(&app, list);
    let (_, head, _, _) = place(&app, "id:older");
    app.scroll(list, Points(300.0 - (top - head))).unwrap();
    assert!(row(&app, "第35条").is_none(), "not near the top yet");
    let kept = format!("label:{}", row(&app, "第40条").unwrap());
    let (_, y, _, _) = place(&app, &kept);
    // A wheel moves the list once, as a user's does. The driver's `scroll`
    // aims at an offset frame by frame: a page that lands within it moves
    // the list away from that offset, and the driver drags on after it.
    app.wheel(list, point(Points(0.0), Points(-100.0))).unwrap();
    until(&mut app, "the page before", |a| row(a, "第35条").is_some());
    let (_, after, _, _) = place(&app, &kept);
    assert!(
        (after - (y + 100.0)).abs() < 1.0,
        "the message in view stays: {y} + 100, then {after}"
    );

    // The top line is a button while there is more: it asks for the
    // first page, and then says there is none before it.
    app.press("role:button[加载更早的消息]").unwrap();
    app.wait_id("label:没有更早的消息");
    app.scroll(list, Points(-100_000.0)).unwrap();
    until(&mut app, "the first message", |a| row(a, "第1条").is_some());
    let start = named(&app, "没有更早的消息").unwrap();
    assert_eq!(start.role, Some(AccessibilityRole::Text));
    assert!(named(&app, "加载更早的消息").is_none());
}
