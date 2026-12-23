//! Which moving stickers of a chat play, in both apps: those of the rows the
//! list shows any of, and no other of those it keeps.
use std::time::{Duration, Instant};

use howl_client::harness::{Peer, moving_face};
use nsh_core::{NodeId, Points};
use nsh_testing::{Headless, LayoutNode};

/// A chat longer than a page, a moving sticker in every second message.
pub fn fill(peer: &Peer) {
    let set: Vec<_> = (0..4)
        .map(|n| peer.add_sticker(moving_face(n, 160, 3)))
        .collect();
    for n in 0..30 {
        peer.say(&format!("第{n}条"));
        peer.say_sticker(set[n % set.len()]);
    }
}

/// The stickers mounted: each one's row, whether the list shows any of it,
/// and what plays in it.
fn stickers(app: &Headless, list: &str) -> Vec<(NodeId, bool, Option<NodeId>)> {
    let list = app.screen().id(list).unwrap();
    let nodes = app.screen().layout_nodes();
    let of = |id: NodeId| nodes.iter().find(|n| n.id == id).unwrap();
    let row = |mut n: NodeId| {
        while of(n).parent != list {
            n = of(n).parent;
        }
        of(n)
    };
    let within = |n: &LayoutNode, id: NodeId| {
        let mut at = n.parent;
        while at != id && at != list {
            match nodes.iter().find(|n| n.id == at) {
                Some(n) => at = n.parent,
                None => return false,
            }
        }
        at == id
    };
    let view = of(list).bounds;
    let is = |n: &&LayoutNode, id: &str| n.test_id.as_deref() == Some(id);
    let all = nodes.iter().filter(|n| is(n, "sticker"));
    all.map(|sticker| {
        let row = row(sticker.id);
        let shows = row.bounds.origin.y < view.bottom() && row.bounds.bottom() > view.origin.y;
        let moving = nodes.iter().filter(|n| is(n, "sticker-moving"));
        let plays = { moving }.find(|n| within(n, sticker.id)).map(|n| n.id);
        (row.id, shows, plays)
    })
    .collect()
}

fn wrong(all: &[(NodeId, bool, Option<NodeId>)]) -> bool {
    all.iter()
        .any(|(_, shows, plays)| *shows != plays.is_some())
}

/// Waits until the stickers in view play and no other does, some of each.
fn hold(app: &mut Headless, list: &str, what: &str) -> Vec<(NodeId, bool, Option<NodeId>)> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.settle();
        let all = stickers(app, list);
        if !wrong(&all) && all.iter().any(|s| s.1) && all.iter().any(|s| !s.1) {
            return all;
        }
        assert!(Instant::now() < deadline, "{what}: {all:?}");
        app.wait(Duration::from_millis(50)).unwrap();
    }
}

/// Recalls the message over a sticker in view, whose row then says its author
/// and moves: at no frame does a sticker that stays in view stop or start
/// again.
fn recall_over_one(app: &mut Headless, peer: &Peer, list: &str) {
    let view = app.screen().layout(list).unwrap().unwrap().bounds;
    let text = (0..30).rev().map(|n| format!("第{n}条")).find(|text| {
        let at = app.screen().layout(&format!("text:{text}")).unwrap();
        at.is_some_and(|at| {
            let y = at.bounds.origin.y.0;
            y > view.origin.y.0 && y + 60.0 < view.bottom().0
        })
    });
    let text = text.expect("a message with its sticker in view");
    let before = stickers(app, list);
    peer.recall(&text);
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.screen().shows(&text) {
        assert!(Instant::now() < deadline, "{text} stays");
        app.wait(Duration::from_millis(16)).unwrap();
    }
    for frame in 0..=16 {
        let now = stickers(app, list);
        let mut stay = 0;
        for (row, _, plays) in before.iter().filter(|s| s.1) {
            if let Some((_, _, still)) = now.iter().find(|n| n.0 == *row && n.1) {
                assert_eq!(still, plays, "{text} recalled, frame {frame}");
                stay += 1;
            }
        }
        assert!(stay > 0, "none in view");
        app.wait(Duration::from_millis(16)).unwrap();
    }
}

/// `app` just opened the chat `fill` filled, whose list is `list`; `lower`
/// makes that lower and `raise` puts it back.
pub fn check(
    app: &mut Headless,
    peer: &Peer,
    list: &str,
    lower: impl Fn(&mut Headless),
    raise: impl Fn(&mut Headless),
) {
    let mut before = hold(app, list, "opened");
    // One that plays on in view is never started again.
    let mut step = |app: &mut Headless, what: &str| {
        let now = hold(app, list, what);
        for (row, _, plays) in before.iter().filter(|s| s.1) {
            let same = now.iter().find(|n| n.0 == *row && n.1);
            if let Some((_, _, still)) = same {
                assert_eq!(still, plays, "{what}: started again");
            }
        }
        before = now;
    };
    // To the first message, on a page before the one it opened with.
    let first = |a: &Headless| a.screen().shows("第0条");
    let deadline = Instant::now() + Duration::from_secs(60);
    for n in 0.. {
        if app.scroll(list, Points(-151.0)).is_err() && first(app) {
            break;
        }
        assert!(Instant::now() < deadline, "the first message never came");
        // At once, not when the scroll rests.
        let all = stickers(app, list);
        assert!(all.iter().all(|s| !s.1 || s.2.is_some()), "{n}: {all:?}");
        step(app, &format!("scroll {n}"));
    }
    recall_over_one(app, peer, list);
    step(app, "a recall at the start");
    lower(app);
    step(app, "a lower list away from its end");
    raise(app);
    step(app, "a higher list away from its end");
    peer.say("后来");
    step(app, "a new message below");
    while app.scroll(list, Points(400.0)).is_ok() {
        step(app, "down");
    }
    recall_over_one(app, peer, list);
    step(app, "a recall at the end");
    let last = peer.stickers()[0];
    peer.say_sticker(last);
    step(app, "a new sticker at the end");
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(240, 160)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    drop(peer.client.attach(
        peer.server,
        peer.channel,
        "图.png".into(),
        howl_client::Source::Bytes(png.into_inner()),
        None,
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.screen().count("id:picture").unwrap() == 0 {
        assert!(Instant::now() < deadline, "no picture");
        app.wait(Duration::from_millis(16)).unwrap();
        step(app, "a picture on its way");
    }
    step(app, "a picture");
    lower(app);
    step(app, "a lower list at its end");
    raise(app);
    step(app, "a higher list at its end");

    let reduce = |app: &mut Headless, on: bool| {
        app.set_environment("reduced motion", |e| e.reduce_motion = on)
            .unwrap();
        app.settle();
    };
    reduce(app, true);
    assert_eq!(app.screen().count("id:sticker-moving").unwrap(), 0);
    reduce(app, false);
    hold(app, list, "motion again");
}
