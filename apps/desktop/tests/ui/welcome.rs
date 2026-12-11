//! The first launch, inside the main window: this user's card with the
//! name, the server's address and key under it, and 加入; the rail's +
//! says this card is open. A name the server refuses leaves the card with
//! one line saying why.

use std::time::Duration;

use crate::support::drive::{WAIT, named, nodes, place, stage_middle, start, until};
use crate::support::server;
use howl_desktop::Invite;
use nsh_core::prelude::AccessibilityRole;

/// Drives `flows::FIRST_LAUNCH`.
#[test]
fn first_launch_joins_from_the_card_and_a_refusal_says_why() {
    crate::support::drives(&[howl_ui::flows::FIRST_LAUNCH]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::first_launch(dirs.path().join("me")));
    app.wait_id("role:button[加入]");
    // The column's title and the rail offer to add a server; the title
    // is a heading, with no menu to open.
    app.wait_for_within("role:header[添加服务器]", WAIT)
        .unwrap();
    app.wait_id("id:add");
    assert!(!nodes(&app).iter().any(|n| n.name.contains("服务器菜单")));
    // The card that adds a server is open: + says so, and pressing it
    // keeps what the card holds.
    let plus = nodes(&app)
        .into_iter()
        .find(|n| n.role == Some(AccessibilityRole::Button) && n.name == "添加服务器");
    assert!(plus.is_some_and(|n| n.selected), "+ is selected");
    app.type_text("id:address", "h").unwrap();
    app.press("id:add").unwrap();
    app.wait(Duration::from_millis(100)).unwrap();
    assert_eq!(app.screen().input_text("id:address").unwrap(), Some("h"));
    app.clear("id:address").unwrap();
    // The fields and 加入 hang under the card, in the middle of the
    // stage. No call bar while not in a call.
    for field in ["id:address", "id:join"] {
        let (x, _, w, _) = place(&app, field);
        assert_eq!(x + w / 2.0, stage_middle(&app), "{field}");
    }
    assert!(app.screen().layout("id:call").unwrap().is_none());

    // A key that is no key does nothing but say so.
    app.type_text("id:address", &addr.to_string()).unwrap();
    app.type_text("id:key", "abc").unwrap();
    app.type_text("id:name", "林舟").unwrap();
    app.press("role:button[加入]").unwrap();
    app.wait_id("text:密钥无效");

    // An invite link in the first field needs no key. A name of 33
    // characters, which the core would refuse, is not saved, nor is the
    // server.
    let invite = Invite {
        addr: addr.to_string(),
        key,
        token: Some(crate::support::invite(addr)),
        channel: None,
    };
    app.clear("id:address").unwrap();
    app.type_text("id:address", &invite.link()).unwrap();
    app.clear("id:name").unwrap();
    app.type_text("id:name", &"长".repeat(33)).unwrap();
    app.press("role:button[加入]").unwrap();
    app.wait_id("text:名字不可用");
    assert!(
        app.screen().layout("id:address").unwrap().is_some(),
        "nothing is saved"
    );
    // A saved server would go by its host, then by its name.
    let host = addr.ip().to_string();
    let texts = app.screen().texts();
    assert!(!texts.contains(&host.as_str()) && !texts.contains(&"杭州"));
    // Editing clears the line.
    app.clear("id:name").unwrap();
    assert!(named(&app, "名字不可用").is_none());

    // A good name joins the room; the card gives way to it. Enter in a
    // field joins as 加入 does.
    app.type_text("id:name", "林舟").unwrap();
    app.submit("id:address").unwrap();
    until(&mut app, "the room", |a| {
        named(a, "大厅").is_some() && named(a, "离开").is_some()
    });
    assert!(named(&app, "名字不可用").is_none());
}
