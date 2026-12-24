//! An open server joins by its address alone: the card that adds a server
//! takes the address with no key, the core learns the key, and the window
//! shows the server once it is saved. While the address is dialed, the
//! card says 正在连接 and takes no second press. An address no server
//! answers at says so under the card, until the user edits it.

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::support::drive::{named, start, until};
use crate::support::{members_only_server, open_server, server};
use howl_desktop::Invite;

#[test]
fn an_address_alone_joins_an_open_server_and_a_dead_one_says_so() {
    let (hz, hz_key) = server();
    let (open, _) = open_server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        hz,
        hz_key,
        Some(crate::support::invite(hz)),
    ));
    until(&mut app, "the call in 杭州", |a| {
        named(a, "已连接，大厅 / 杭州").is_some()
    });

    // Nothing listens at this address.
    let dead = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_addr = dead.local_addr().unwrap();
    drop(dead);
    app.press("id:add").unwrap();
    app.wait_id("id:address");
    app.type_text("id:address", &dead_addr.to_string()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "why it failed", |a| {
        a.screen().texts().contains(&"无法连接到此地址")
    });
    assert!(
        named(&app, "已连接，大厅 / 杭州").is_some(),
        "the call stays"
    );
    // An edit clears the line.
    app.clear("id:address").unwrap();
    until(&mut app, "the line gone", |a| {
        !a.screen().texts().contains(&"无法连接到此地址")
    });

    // The open server's address joins it, and the window shows it with
    // the call there.
    app.type_text("id:address", &open.to_string()).unwrap();
    app.press("role:button[加入]").unwrap();
    let place = format!("已连接，大厅 / {}", open.ip());
    until(&mut app, "the open server in view, with the call", |a| {
        named(a, &place).is_some() && named(a, "离开语音").is_some()
    });
    assert!(app.screen().layout("id:address").unwrap().is_none());
}

/// The dial of an address that takes the connection and never answers runs
/// for 10 s: the card says so. A link opened meanwhile takes its place.
#[test]
fn a_card_whose_address_is_dialed_says_so_and_takes_no_second_press() {
    let (hz, hz_key) = server();
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let slow = silent.local_addr().unwrap();
    let dials = Arc::new(AtomicUsize::new(0));
    let dialed = Arc::clone(&dials);
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in silent.incoming() {
            dialed.fetch_add(1, Ordering::Relaxed);
            held.push(stream);
        }
    });
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        hz,
        hz_key,
        Some(crate::support::invite(hz)),
    ));
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
    app.press("id:add").unwrap();
    app.wait_id("id:address");
    app.type_text("id:address", &slow.to_string()).unwrap();
    app.press("id:join").unwrap();
    until(&mut app, "the dial", |a| {
        named(a, "正在连接").is_some_and(|n| n.disabled) && dials.load(Ordering::Relaxed) == 1
    });

    let link = Invite {
        addr: hz.to_string(),
        key: hz_key,
        token: None,
        channel: None,
    }
    .link();
    app.open_with_url(&link).unwrap();
    until(&mut app, "the link, ready to join", |a| {
        a.screen().input_text("id:address").unwrap() == Some(link.as_str())
            && named(a, "加入").is_some_and(|n| !n.disabled)
    });
}

/// At the first launch, an address whose server turns this user away
/// saves the server and shows its card, which asks for an invite link
/// with an empty field: the address typed before is no link.
#[test]
fn a_first_address_a_server_refuses_leaves_the_invite_field_empty() {
    let (closed, _, _) = members_only_server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::first_launch(dirs.path().join("me")));
    app.wait_id("id:address");
    app.type_text("id:name", "林舟").unwrap();
    app.type_text("id:address", &closed.to_string()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "the refusal on the server's card", |a| {
        a.screen().texts().contains(&"此服务器仅限受邀加入")
            && a.screen().layout("id:invite").unwrap().is_some()
    });
    assert_eq!(app.screen().input_text("id:invite").unwrap(), Some(""));
}
