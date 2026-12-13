//! The welcome page previews the destination of a launch invite.
//! Later invites open the form that adds a server.

use crate::support::drive::{Driver, engine, named, start_with_link, until};
use crate::support::server;
use howl_desktop::Invite;
use nsh_core::platform::Os;

/// An invite link to a new server.
fn link() -> String {
    let (addr, key) = server();
    Invite {
        addr: addr.to_string(),
        key,
        token: Some(crate::support::invite(addr)),
        channel: None,
    }
    .link()
}

#[test]
fn focusing_an_invite_keeps_the_entire_link_selected_for_replacement() {
    let first = link();
    for os in [Os::MacOs, Os::Windows] {
        let dirs = tempfile::tempdir().unwrap();
        let config = crate::support::first_launch(dirs.path().join("me"));
        let mut app = Driver::launch_with_link(engine(os, config), &first);
        app.wait_id("id:invite-preview");
        assert_eq!(
            app.screen().input_text("id:address").unwrap(),
            Some(first.as_str())
        );
        app.type_text("id:address", "").unwrap();
        assert_eq!(app.count("id:invite-preview"), 0);
        assert_eq!(
            app.screen().input_text("id:address").unwrap(),
            Some(first.as_str())
        );
        app.type_text("id:address", "voice.example.org").unwrap();
        assert_eq!(
            app.screen().input_text("id:address").unwrap(),
            Some("voice.example.org")
        );
        app.wait_id("id:key");
    }
}

/// Drives `flows::OPEN_LINK`.
#[test]
fn an_external_link_waits_for_join_on_both_forms() {
    crate::support::drives(&[howl_ui::flows::OPEN_LINK]);
    let first = link();
    let dirs = tempfile::tempdir().unwrap();
    let config = crate::support::first_launch(dirs.path().join("me"));
    let mut app = start_with_link(config, &first);
    let addr = Invite::parse(&first).unwrap().addr;
    until(&mut app, "the launch link destination", |a| {
        a.screen().shows(&addr)
            && a.screen().input_text("id:address").unwrap() == Some(first.as_str())
    });
    assert_eq!(
        named(&app, "邀请链接或服务器地址")
            .unwrap()
            .value
            .as_deref(),
        Some(addr.as_str())
    );
    assert!(
        crate::support::drive::nodes(&app)
            .iter()
            .all(|n| n.value.as_deref() != Some(first.as_str()))
    );
    app.type_text("id:name", "林舟").unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "the room", |a| {
        named(a, "大厅").is_some() && named(a, "离开").is_some()
    });

    let second = link();
    app.open_with_url(&second).unwrap();
    until(&mut app, "the second link in the card", |a| {
        a.screen().input_text("id:address").unwrap() == Some(second.as_str())
    });
    app.press("role:button[加入]").unwrap();
    until(&mut app, "the second server's room", |a| {
        a.screen().layout("id:address").unwrap().is_none() && named(a, "离开").is_some()
    });
}
