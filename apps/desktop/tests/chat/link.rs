//! A web address in the chat, someone else's or this user's, reads as a
//! link and opens in the browser when pressed; the words around it stay
//! plain.

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::support::drive::{named, nodes, open_chat, start, until};
use crate::support::{Peer, server};
use howl_ui::scene::{RunKind, TextRun};
use howl_ui::widgets::text_spans;
use nsh_core::prelude::*;
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;

#[test]
fn a_web_address_in_the_chat_is_a_link_that_opens() {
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
    peer.say("房间 https://b23.tv/AbC9，快来");
    until(&mut app, "their message", |a| {
        nodes(a)
            .iter()
            .any(|n| n.name.ends_with("：房间 https://b23.tv/AbC9，快来"))
    });
    let style = |what: &str| app.screen().span_style(what).unwrap();
    let (link, plain) = (style("id:link"), style("text:，快来"));
    assert!(link.decoration.underline, "underlined");
    assert!(!plain.decoration.underline, "the rest is plain");
    assert_ne!(link.color, plain.color, "in its own color");
    app.press("text:https://b23.tv/AbC9").unwrap();
    until(&mut app, "the browser", |a| {
        a.screen().opened_urls() == ["https://b23.tv/AbC9"]
    });

    app.type_text("id:message", "看 https://example.com/a")
        .unwrap();
    app.submit("id:message").unwrap();
    until(&mut app, "my message", |a| {
        nodes(a)
            .iter()
            .any(|n| n.name.ends_with("：看 https://example.com/a"))
    });
    let mine = app
        .screen()
        .span_style("text:https://example.com/a")
        .unwrap();
    assert!(mine.decoration.underline, "this user's link too");
}

/// How often `Said` cut its message, and made the command's span.
static CUT: AtomicUsize = AtomicUsize::new(0);
static MADE: AtomicUsize = AtomicUsize::new(0);

/// A message with a bot command, and a key that changes the server.
#[component]
fn Said() -> impl IntoElement {
    nsh_core::element::desktop::window().id("main").content(|| {
        let server = signal(0);
        let runs = move || {
            server.get();
            CUT.fetch_add(1, Ordering::Relaxed);
            let (text, kind) = ("/roll".into(), RunKind::Command("骰子".into()));
            vec![TextRun { text, kind }]
        };
        view()
            .flex_1()
            .child(
                view()
                    .size(px(50.0))
                    .test_id("server")
                    .on_press(move || server.set(1)),
            )
            .child(text_spans(runs, FontWeight::BOLD, 0.0, 0.0, |span, _| {
                MADE.fetch_add(1, Ordering::Relaxed);
                span
            }))
    })
}

/// The server changes with each speaker, and a chat holds many messages:
/// one that reads the same makes nothing again.
#[test]
fn a_change_of_the_server_makes_no_text_again() {
    let mut app = Headless::start(EngineConfig::new(Root::of::<Said>())).unwrap();
    app.first_render().unwrap();
    app.press("id:server").unwrap();
    let count = |n: &AtomicUsize| n.load(Ordering::Relaxed);
    assert_eq!((count(&CUT), count(&MADE)), (2, 1));
}
