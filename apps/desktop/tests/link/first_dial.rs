//! The first dial runs: the strip over the call bar says 正在连接 and
//! where, with 离开, which cancels it; nothing offers to try now while a
//! dial runs.

use crate::support::drive::{named, nodes, start, until};
use howl_ui::core::ServerKey;

#[test]
fn the_first_dial_shows_the_call_panel_and_leave_cancels_it() {
    // Something at the address takes the connection and never answers,
    // so the first dial runs on.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = silent.local_addr().unwrap();
    std::thread::spawn(move || {
        let held: Vec<_> = silent.incoming().collect();
        drop(held);
    });
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        ServerKey([7; 32]),
        None,
    ));
    // Before it answers, the server goes by its host.
    let host = addr.ip().to_string();
    until(&mut app, "the first dial", |a| {
        named(a, &format!("正在连接，{host}")).is_some()
    });
    assert!(
        app.screen()
            .layout("id:call >> role:button[离开]")
            .unwrap()
            .is_some()
    );
    assert!(named(&app, "立即重试").is_none(), "a dial runs");

    app.press("role:button[离开]").unwrap();
    until(&mut app, "the dial cancelled", |a| {
        // The rail's button, not the lobby's title of the same name.
        (nodes(a).iter()).any(|n| n.name == host && n.value.as_deref() == Some("未连接"))
    });
    assert!(app.screen().layout("id:call").unwrap().is_none());
    app.wait_id("role:button[加入]");
}
