//! The stage's title says the link of the server in view: its latency while
//! good or poor, 语音不通 while UDP is blocked, 正在重连 while it is down. A
//! press opens 网络 under it: the latency now and its grade, the chart with a tip under the pointer,
//! the span's numbers and the address; 1 小时 switches the span, and
//! Escape closes it.

use std::time::Duration;

use crate::support::drive::{Node, named, nodes, start, until};
use crate::support::path::Path;
use crate::support::{Peer, config, invite, server};
use nsh_core::Checked;
use nsh_testing::Headless;

/// The stage's title, whose panel opens: the dock's call starts with the
/// channel too.
fn title(app: &Headless) -> Option<Node> {
    nodes(app)
        .into_iter()
        .find(|n| n.name.starts_with("大厅，") && n.expanded.is_some())
}

/// What it says of the link.
fn link(app: &Headless) -> Option<String> {
    Some(title(app)?.name.strip_prefix("大厅，")?.to_owned())
}

/// The latency it says.
fn latency(app: &Headless) -> Option<u32> {
    link(app)?
        .strip_prefix("延迟 ")?
        .strip_suffix(" ms")?
        .parse()
        .ok()
}

/// The panel's loss over the span, in percent.
fn loss(app: &Headless) -> Option<f64> {
    let name = nodes(app)
        .into_iter()
        .find(|n| n.name.starts_with("丢包，"))?
        .name;
    name.strip_prefix("丢包，")?.strip_suffix('%')?.parse().ok()
}

fn shows(app: &Headless, selector: &str) -> bool {
    app.screen().layout(selector).unwrap().is_some()
}

/// Drives `flows::NETWORK`.
#[test]
fn the_signal_says_the_link_and_opens_its_panel() {
    crate::support::drives(&[howl_ui::flows::NETWORK]);
    let dirs = tempfile::tempdir().unwrap();
    let (addr, key) = server();
    let path = Path::to(addr);
    let mut app = start(config(
        dirs.path().join("me"),
        path.addr,
        key,
        Some(invite(addr)),
    ));

    // Good: the first ping's round trip, well under 150 ms.
    until(&mut app, "a good link", |a| {
        latency(a).is_some_and(|ms| ms <= 150)
    });
    assert_eq!(title(&app).unwrap().expanded, Some(false));

    // The panel: the latency now, 良好, the numbers and the address.
    app.press("id:stage-title").unwrap();
    app.wait_id("id:network");
    assert_eq!(title(&app).unwrap().expanded, Some(true));
    let now = latency(&app).unwrap().to_string();
    assert!(shows(&app, &format!("id:network-now >> text:{now}")));
    assert!(shows(&app, "id:network-grade >> text:良好"));
    assert!(named(&app, &format!("平均延迟，{now}ms")).is_some());
    assert!(named(&app, "重连，0次").is_some());
    assert!(shows(&app, &format!("id:network >> text:{}", path.addr)));
    let chart = (nodes(&app).into_iter())
        .find(|n| n.name.starts_with("近期："))
        .expect("the chart's summary");
    assert!(chart.name.contains(&format!("平均延迟 {now} ms")));

    // Under the pointer, the tip: the value first, its loss, its time.
    assert!(!shows(&app, "id:network-tip"));
    app.hover("id:network-chart").unwrap();
    app.wait_id("id:network-tip");
    // The chart's middle is before the first ping: nothing known there.
    assert!(shows(&app, "id:network-tip >> text:—"));
    assert!(shows(&app, "id:network-tip >> text:丢包 —"));

    // 10 分钟 first; 1 小时 switches the span.
    let span = |a: &Headless, name: &str| named(a, name).and_then(|n| n.checked);
    assert_eq!(span(&app, "10 分钟"), Some(Checked::True));
    app.press("role:radio[1 小时]").unwrap();
    until(&mut app, "the hour", |a| {
        span(a, "1 小时") == Some(Checked::True) && span(a, "10 分钟") == Some(Checked::False)
    });

    // Escape closes it, and the bell opens its own popover alone.
    app.press_key("escape").unwrap();
    app.wait_for_gone("id:network", Duration::from_secs(10))
        .unwrap();
    app.press("id:stage-title").unwrap();
    app.wait_id("id:network");
    app.press("id:bell").unwrap();
    app.wait_id("id:inbox");
    app.wait_for_gone("id:network", Duration::from_secs(10))
        .unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("id:inbox", Duration::from_secs(10))
        .unwrap();

    // Down: the signal says 正在重连.
    path.cut();
    until(&mut app, "the link down", |a| {
        link(a).as_deref() == Some("正在重连")
    });

    // Back on a slow path: one slow ping is no poor link, the second in
    // a row is, and the panel says 较差 and the drop.
    path.delay(Duration::from_millis(250));
    path.mend();
    until(&mut app, "a slow ping", |a| {
        latency(a).is_some_and(|ms| ms > 150)
    });
    app.press("id:stage-title").unwrap();
    app.wait_id("id:network");
    assert!(shows(&app, "id:network-grade >> text:良好"));
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !shows(&app, "id:network-grade >> text:较差") {
        assert!(std::time::Instant::now() < deadline, "no second slow ping");
        app.wait(Duration::from_millis(50)).unwrap();
    }
    assert!(named(&app, "重连，1次").is_some());
}

/// On a network that blocks UDP, the link is up but takes no voice: the
/// signal and the panel say so, not a good latency, until UDP gets
/// through.
#[test]
fn a_path_that_blocks_udp_shows_that_voice_does_not_work() {
    let dirs = tempfile::tempdir().unwrap();
    let (addr, key) = server();
    let path = Path::to(addr);
    path.block_udp(true);
    let mut app = start(config(
        dirs.path().join("me"),
        path.addr,
        key,
        Some(invite(addr)),
    ));
    let says = |a: &Headless, name: &str| link(a).as_deref() == Some(name);
    until(&mut app, "blocked voice", |a| says(a, "语音不通"));
    app.press("id:stage-title").unwrap();
    app.wait_id("id:network");
    assert!(shows(&app, "id:network-grade >> text:语音不通"));
    assert!(shows(&app, "id:network >> text:无法与服务器传输语音数据"));
    let place = |a: &Headless, id: &str| a.screen().layout(id).unwrap().expect(id).bounds;
    let (panel, line) = (place(&app, "id:network"), place(&app, "id:network-problem"));
    assert!(panel.contains(&line.origin), "{line:?} in {panel:?}");
    assert!(
        line.origin.x.0 + line.size.width.0 <= panel.origin.x.0 + panel.size.width.0,
        "{line:?} in {panel:?}"
    );

    path.block_udp(false);
    until(&mut app, "voice back", |a| latency(a).is_some());
    assert!(shows(&app, "id:network-grade >> text:良好"));
    assert!(!shows(&app, "id:network-problem"));

    // It dies in the call.
    path.block_udp(true);
    until(&mut app, "voice lost", |a| says(a, "语音不通"));
}

/// The panel's loss is the share of the voice that the path lost on its
/// way to the app: the client counts the datagrams the server numbered
/// for it that never came. The path loses one in 10, then one in 4, so a
/// panel that kept its first figure fails.
#[test]
fn the_loss_is_what_the_path_lost() {
    let dirs = tempfile::tempdir().unwrap();
    let (addr, key) = server();
    let path = Path::to(addr);
    path.lose_one_in(10);
    let _talker = Peer::join(&dirs.path().join("阿岚"), addr, key, "阿岚", 0, true);
    let mut app = start(config(
        dirs.path().join("me"),
        path.addr,
        key,
        Some(invite(addr)),
    ));
    until(&mut app, "a link", |a| latency(a).is_some());
    app.press("id:stage-title").unwrap();
    app.wait_id("id:network");
    // A ping each 10 s marks the loss since the one before, so the panel
    // covers the voice up to the last ping; the path counts up to now.
    // Each is read as a new figure shows, within a few datagrams of the
    // ping. Two marks at one in 4 follow the first, and the probe the
    // share plane sends from its own socket every 25 s falls among them.
    let next = |app: &mut Headless, after: Option<f64>| {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(shown) = loss(app).filter(|l| Some(*l) != after) {
                return shown;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no new loss after {after:?}"
            );
            app.wait(Duration::from_millis(50)).unwrap();
        }
    };
    let first = next(&mut app, None);
    path.lose_one_in(4);
    let mut shown = first;
    for _ in 0..2 {
        shown = next(&mut app, Some(shown));
        let (passed, lost) = path.counts();
        let path_loss = lost as f64 * 100.0 / passed as f64;
        assert!(
            (shown - path_loss).abs() < 1.0,
            "the panel says {shown}%, the path lost {lost} of {passed}"
        );
    }
    assert!(
        shown > first + 5.0,
        "from {first}% at one in 10 to {shown}%"
    );
}
