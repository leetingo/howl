//! The first connection fails: no room yet, and the strip over the call
//! bar says 正在重连 and where, once as it appears, and holds the button
//! that tries now; the rail's tile says it too. No people show. A try now
//! is a retry too, and while it dials, no button offers another.

use crate::support::drive::{in_alert, named, nodes, packed, palette, start, until};
use crate::support::stoppable_server;
use nsh_testing::Headless;

/// What the rail's tile of `label` says of that server's link: the node
/// with a value, as the stage's title has the same name.
fn rail(app: &Headless, label: &str) -> Option<String> {
    nodes(app)
        .into_iter()
        .find(|n| n.name == label && n.value.is_some())?
        .value
}

#[test]
fn a_first_connection_that_fails_offers_to_retry() {
    let (addr, key, stop) = stoppable_server();
    drop(stop);
    // Never reached, the server goes by its host.
    let host = addr.ip().to_string();
    let retrying = format!("正在重连，{host}");
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        None,
    ));
    until(&mut app, "the retry", |a| {
        named(a, "立即重试").is_some_and(|n| n.value.is_some_and(|v| v.starts_with("正在重连")))
    });
    // Read once as it appears: an alert around the button, not a text
    // inside it, which a screen reader never reaches.
    assert!(in_alert(&app, &retrying).contains(&"立即重试".to_owned()));
    assert!(
        app.screen()
            .layout("id:call >> role:button[离开]")
            .unwrap()
            .is_some()
    );
    assert!(named(&app, "大厅").is_none(), "no room to show");
    assert!(app.screen().layout("id:member-card").unwrap().is_none());
    // The rail's tile says the signal and marks the server that needs the
    // user.
    assert_eq!(rail(&app, &host), Some("正在重连".into()));
    let mark = app.screen().view_style("id:needs-user").unwrap();
    assert_eq!(
        mark.and_then(|s| s.background_color),
        Some(packed(palette().warning))
    );
    let dot = app.screen().layout("id:needs-user").unwrap();
    assert!(dot.is_some_and(|d| !d.clipped), "the dot shows whole");

    // Something at the address now takes the connection and never
    // answers: a try now dials, and it is still a retry.
    let silent = std::net::TcpListener::bind(addr).unwrap();
    std::thread::spawn(move || {
        let held: Vec<_> = silent.incoming().collect();
        drop(held);
    });
    app.press("role:button[立即重试]").unwrap();
    until(&mut app, "the dial", |a| {
        named(a, "立即重试").is_none() && named(a, &retrying).is_some()
    });
    assert_eq!(
        rail(&app, &host),
        Some("正在重连".into()),
        "the rail never says 正在连接 after the first try"
    );
}
