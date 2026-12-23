//! Run the same reading positions against both apps and their actual local peers.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use howl_client::harness::Peer;
use nsh_core::TransformKind;
use nsh_core::animation::{AnimationOp, Driver};
use nsh_core::{MountItem, Points};
use nsh_testing::Headless;

#[derive(Clone, Copy, Debug)]
pub enum Position {
    Above,
    Inside,
    Below,
    End,
    Reduced,
    ReducedVisible,
    Interrupt,
    Straddle,
    NearEnd,
    /// The message under the recalled one has this many lines and starts this
    /// far under the list's top; a long one starts 100 points higher.
    Next(usize, f32),
}

pub fn check(app: &mut Headless, peer: &Peer, list: &str, position: Position, lines: usize) {
    let y = |a: &Headless, s: &str| {
        a.screen()
            .layout(s)
            .unwrap()
            .unwrap_or_else(|| panic!("{s}"))
            .bounds
            .origin
            .y
            .0
    };
    let wait = |app: &mut Headless, s: &str| {
        app.wait_for_within(s, Duration::from_secs(10)).unwrap();
    };
    for i in 1..=36 {
        peer.say(&format!("第{i}条"));
    }
    wait(app, "text:第36条");
    let text = vec!["收回"; lines].join("\n");
    let words = if lines == 0 {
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
        "图片"
    } else {
        peer.say(&text);
        &text
    };
    let target = |a: &Headless| {
        super::nodes(a)
            .iter()
            .any(|n| n.name.ends_with(&format!("：{words}")))
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !target(app) {
        assert!(std::time::Instant::now() < deadline, "{words}");
        app.wait(Duration::from_millis(16)).unwrap();
    }
    let near = matches!(position, Position::NearEnd);
    let end = near || matches!(position, Position::End);
    let last = if end { 41 } else { 70 };
    let next = match position {
        Position::Next(lines, _) => vec!["第37条"; lines].join("\n"),
        _ => "第37条".to_owned(),
    };
    peer.say(&next);
    for i in 38..=last {
        peer.say(&format!("第{i}条"));
    }
    wait(app, &format!("text:第{last}条"));
    app.settle();
    let bounds = app.screen().layout(list).unwrap().unwrap().bounds;
    let top = bounds.origin.y.0;
    let bottom = top + bounds.size.height.0;
    let next = format!("text:{next}");
    let (at, to) = match position {
        Position::Next(lines, by) => {
            let cut = if lines == 1 { 0.0 } else { 100.0 };
            (next.as_str(), top + by - cut)
        }
        Position::Above | Position::Reduced => ("text:第37条", top - 54.0),
        Position::Below => ("text:第36条", bottom + 8.0),
        Position::Straddle => ("text:第37条", top + 100.0),
        Position::Inside | Position::Interrupt | Position::ReducedVisible => {
            ("text:第36条", top + 175.0)
        }
        Position::NearEnd | Position::End => ("", 0.0),
    };
    let newest = format!("text:第{last}条");
    let end_y = near.then(|| y(app, &newest));
    if near {
        app.scroll(list, Points(-30.0)).unwrap();
        app.settle();
        assert_eq!(y(app, &newest), end_y.unwrap() + 30.0);
    } else if !end {
        app.scroll(list, Points(y(app, at) - to)).unwrap();
        app.settle();
        assert!(
            (y(app, at) - to).abs() < 1.0,
            "{position:?}: {} vs {to}",
            y(app, at)
        );
    }
    let reduced = matches!(position, Position::Reduced | Position::ReducedVisible);
    if reduced {
        app.set_environment("reduced motion", |e| e.reduce_motion = true)
            .unwrap();
    }
    let reading = if matches!(position, Position::Next(..)) {
        next.clone()
    } else if near {
        "text:第36条".to_owned()
    } else if end {
        format!("text:第{last}条")
    } else {
        let screen = app.screen();
        (1..=last)
            .map(|i| format!("text:第{i}条"))
            .find(|s| {
                screen.layout(s).unwrap().is_some_and(|l| {
                    let y = l.bounds.origin.y.0;
                    y >= top && y + l.bounds.size.height.0 <= bottom
                })
            })
            .expect("a complete line in the viewport")
    };
    let before = y(app, &reading);
    if !matches!(position, Position::Next(..)) {
        assert!((top..bottom).contains(&before), "{position:?}: {before}");
    }
    assert!(target(app), "{position:?} outside the render window");
    let old = super::nodes(app)
        .into_iter()
        .find(|n| n.name.ends_with(&format!("：{words}")))
        .unwrap();
    let mut id = app.screen().id(&format!("label:{}", old.name)).unwrap();
    let tree = app.screen().layout_nodes();
    let mut parents = vec![id];
    while let Some(node) = tree.iter().find(|n| n.id == id) {
        if node.parent == id {
            break;
        }
        id = node.parent;
        parents.push(id);
    }
    let changes = Arc::new(Mutex::new(Vec::new()));
    let seen = changes.clone();
    let named = Arc::new(Mutex::new(Vec::new()));
    let fades = named.clone();
    let shifts = Arc::new(Mutex::new(Vec::new()));
    let recorded = shifts.clone();
    app.observe(move |_, batch| {
        for item in &batch.items {
            if let MountItem::ViewStyle { id, style } = item
                && parents.contains(id)
                && let Some(op) = style
                    .transform
                    .ops()
                    .iter()
                    .find(|op| op.kind == TransformKind::TranslateY)
            {
                recorded.lock().unwrap().push(op.value);
            }
            if let MountItem::Animation(AnimationOp::Start { driver, .. }) = item
                && let Driver::Timing {
                    to: 1.0,
                    delay_ms,
                    duration_ms,
                    ..
                } = driver
            {
                fades.lock().unwrap().push((*delay_ms, *duration_ms));
            }
            if let MountItem::LayoutAnimation(a) = item
                && let Some(t) = a.update
            {
                let inert = batch.items.iter().any(|m| {
                    matches!(m,
                        MountItem::ViewProps { id, props } if parents.contains(id)
                            && props.pointer_events == nsh_core::PointerEvents::None
                            && props.accessibility.hidden
                    )
                });
                seen.lock().unwrap().push((t.duration_ms, inert));
            }
        }
    });
    peer.recall(&text);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while target(app) {
        assert!(std::time::Instant::now() < deadline, "recall {position:?}");
        app.wait(Duration::from_millis(16)).unwrap();
    }
    let mut expected = before;
    if matches!(position, Position::Interrupt) {
        peer.recall("第37条");
        peer.say("后来");
        app.scroll(list, Points(-40.0)).unwrap();
        expected += 40.0;
        wait(app, "text:后来");
    }
    if near && lines != 1 {
        app.settle();
        assert_eq!(y(app, &newest), end_y.unwrap());
        expected = y(app, &reading);
        let moved = expected - before;
        assert!(moved > 0.0);
        assert!(shifts.lock().unwrap().contains(&-moved), "{moved}");
    }
    // Headless layout includes relative positions but omits transforms.
    // The recorded translation applies to every row of this list.
    for frame in 0..=16 {
        let actual = y(app, &reading) + shifts.lock().unwrap().last().copied().unwrap_or_default();
        assert_eq!(actual, expected, "{position:?} {lines} frame {frame}");
        app.wait(Duration::from_millis(16)).unwrap();
    }
    if matches!(position, Position::Interrupt) {
        assert!(!app.screen().shows("第37条"));
    }
    if lines == 0 {
        assert_eq!(app.screen().count("id:picture").unwrap(), 0);
    }
    if matches!(position, Position::Next(..)) {
        // How much of the recalled one shows, and moves, is the app's spacing.
        return;
    }
    let motion = changes.lock().unwrap();
    let visible = matches!(
        position,
        Position::Inside
            | Position::End
            | Position::Interrupt
            | Position::Straddle
            | Position::NearEnd
    );
    assert_eq!(
        motion.iter().any(|(ms, _)| (180.0..=250.0).contains(ms)),
        visible,
        "{position:?} {lines}: {motion:?}"
    );
    // The next message gains an author line. It waits for its room.
    let named = named.lock().unwrap();
    let late = (named.iter()).any(|(delay, long)| *delay >= 90.0 && delay + long <= 190.0);
    // Under the list's end nobody sees it wait.
    if !matches!(position, Position::Below) {
        assert_eq!(late, visible, "{position:?} {lines}: {named:?}");
    }
    if visible {
        assert!(motion.iter().any(|(_, inert)| *inert), "{motion:?}");
    } else {
        assert!(motion.is_empty(), "{motion:?}");
    }
}

macro_rules! cases {
    ($($test:ident: $position:ident $(($($next:expr),*))?, $lines:literal;)*) => {$(
        #[test]
        fn $test() {
            super::run_recall(Position::$position $(($($next),*))?, $lines);
        }
    )*};
}

cases! {
    above_short: Above, 1;
    above_long: Above, 9;
    above_picture: Above, 0;
    inside_short: Inside, 1;
    inside_long: Inside, 9;
    inside_picture: Inside, 0;
    below_short: Below, 1;
    below_long: Below, 9;
    below_picture: Below, 0;
    end_short: End, 1;
    end_long: End, 9;
    end_picture: End, 0;
    reduced: Reduced, 9;
    reduced_visible: ReducedVisible, 9;
    interrupted: Interrupt, 9;
    near_end_short: NearEnd, 1;
    near_end_long: NearEnd, 9;
    near_end_picture: NearEnd, 0;
    straddle_long: Straddle, 9;
    straddle_picture: Straddle, 0;
    next_6_over_the_top: Next(1, -6.0), 1;
    next_2_over_the_top: Next(1, -2.0), 1;
    next_at_the_top: Next(1, 0.0), 1;
    next_3_under_the_top: Next(1, 3.0), 1;
    next_of_nine_lines: Next(9, 0.0), 1;
    next_taller_than_the_list: Next(120, 0.0), 1;
    next_under_a_long_one: Next(1, -2.0), 9;
}
