//! What is left of a recall's motion while something else happens to the
//! list: another recall, or another channel.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use howl_ui::theme;
use nsh_core::platform::Os;
use nsh_core::prelude::px;
use nsh_core::time::Clock;
use nsh_core::{MountItem, TransformKind};

use crate::support::drive::{Driver, Node, engine, named, nodes, open_chat, place, until};
use crate::support::{Peer, config, invite, server};

const SECOND: &str = "二\n二\n二\n二\n二\n二\n二\n二\n二";
const FIRST: &str = "一\n一\n一\n一\n一\n一\n一\n一\n一";

/// The chat with `SECOND` cut by the list's top, on a clock that only the
/// test moves, and each shift of its rows so far.
fn cut_by_the_top(dir: &std::path::Path) -> (Peer, Driver, Arc<Mutex<Vec<f32>>>) {
    let (addr, key) = server();
    let peer = Peer::join(&dir.join("peer"), addr, key, "阿岚", 0, false);
    let mut engine = engine(
        Os::MacOs,
        config(dir.join("me"), addr, key, Some(invite(addr))),
    );
    engine.clock = Clock::manual(SystemTime::now());
    let mut app = Driver::launch(engine);
    open_chat(&mut app);
    until(&mut app, "阿岚", |a| named(a, "阿岚").is_some());
    for i in 1..=20 {
        peer.say(&format!("第{i}条"));
    }
    peer.say(FIRST);
    peer.say("第21条");
    peer.say(SECOND);
    for i in 22..=60 {
        peer.say(&format!("第{i}条"));
    }
    until(&mut app, "the last message", |a| a.screen().shows("第60条"));
    app.settle();
    let (_, top, ..) = place(&app, "label:消息");
    let (_, y, ..) = place(&app, "text:第22条");
    app.scroll("label:消息", px(y - top - 100.0)).unwrap();
    app.settle();
    app.pause_clock().unwrap();
    let shifts = Arc::new(Mutex::new(Vec::new()));
    let seen = shifts.clone();
    app.observe(move |_, batch| {
        let shift = batch.items.iter().rev().find_map(|item| match item {
            MountItem::ViewStyle { style, .. } => (style.transform.ops().iter())
                .find(|op| op.kind == TransformKind::TranslateY)
                .map(|op| op.value),
            _ => None,
        });
        seen.lock().unwrap().extend(shift);
    });
    (peer, app, shifts)
}

fn recalled(peer: &Peer, app: &mut Driver, text: &str, lines: usize) {
    peer.recall(text);
    until(app, "the gray line", |a| {
        let gray = |n: &&Node| n.name.contains(" 撤回了一条消息，");
        nodes(a).iter().filter(gray).count() == lines
    });
}

fn part(of: f32) -> Duration {
    Duration::from_millis((theme::DURATION_RELEASE * of) as u64)
}

/// The rows move up at once and glide back. The end of one motion must not
/// take back what another still glides over.
#[test]
fn a_recall_during_another_keeps_its_own_motion() {
    let dirs = tempfile::tempdir().unwrap();
    let (peer, mut app, shifts) = cut_by_the_top(dirs.path());
    let last = || shifts.lock().unwrap().last().copied().unwrap_or_default();
    recalled(&peer, &mut app, SECOND, 1);
    assert!(last() != 0.0);
    app.run_for(part(0.6)).unwrap();
    recalled(&peer, &mut app, FIRST, 2);
    app.run_for(part(0.6)).unwrap();
    assert!(last() != 0.0, "the second still glides");
    app.run_for(part(0.6)).unwrap();
    assert_eq!(last(), 0.0);
}

#[test]
fn a_channel_opened_during_a_recall_does_not_move() {
    let dirs = tempfile::tempdir().unwrap();
    let (peer, mut app, shifts) = cut_by_the_top(dirs.path());
    recalled(&peer, &mut app, SECOND, 1);
    app.run_for(part(0.3)).unwrap();
    app.press("role:button[游戏开黑]").unwrap();
    until(&mut app, "the other channel", |a| {
        !a.screen().shows("第22条")
    });
    app.type_text("id:message", "这里").unwrap();
    app.submit("id:message").unwrap();
    until(&mut app, "its message", |a| a.screen().shows("这里"));
    assert_eq!(shifts.lock().unwrap().last(), Some(&0.0));
}

/// Whether a view between the row of `text` and the list cuts what stands
/// out of it.
fn row_cuts(app: &Driver, text: &str) -> bool {
    let nodes = app.screen().layout_nodes();
    let list = app.screen().id("label:消息").unwrap();
    let mut at = app.screen().id(&format!("text:{text}")).unwrap();
    while at != list {
        let node = nodes.iter().find(|n| n.id == at).unwrap();
        if node.clips {
            return true;
        }
        at = node.parent;
    }
    false
}

/// What was said is taller than the gray line it fades under, and the
/// message under it still makes room for its author.
#[test]
fn a_recall_cuts_the_rows_that_resize_until_it_ends() {
    let dirs = tempfile::tempdir().unwrap();
    let (peer, mut app, _) = cut_by_the_top(dirs.path());
    app.resume_clock().unwrap();
    app.scroll("label:消息", px(-200.0)).unwrap();
    app.settle();
    app.pause_clock().unwrap();
    assert!(!row_cuts(&app, "第22条"));
    recalled(&peer, &mut app, SECOND, 1);
    app.run_for(part(0.6)).unwrap();
    assert!(row_cuts(&app, SECOND) && row_cuts(&app, "第22条"));
    assert!(!row_cuts(&app, "第23条"), "it keeps its height");
    app.run_for(part(0.6)).unwrap();
    assert!(!app.screen().shows(SECOND));
    assert!(!row_cuts(&app, "第22条"));
}
