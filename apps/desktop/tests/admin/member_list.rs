//! A member who is no admin opens 成员 from the server menu: the window
//! shows the members online and how many they are, with no other page and
//! no admin action.

use crate::support::Peer;
use crate::support::drive::{join_server, named, nodes, until};
use crate::support::pictures::png;
use howl_client::Action;
use nsh_testing::Headless;

/// Drives `flows::MEMBER_LIST`.
#[test]
fn a_member_sees_only_the_members_online() {
    crate::support::drives(&[howl_ui::flows::MEMBER_LIST]);
    let dirs = tempfile::tempdir().unwrap();
    let (addr, key, mut app) = join_server(dirs.path());
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
    let ding = Peer::join(&dirs.path().join("ding"), addr, key, "小丁", 0, false);
    until(&mut app, "小丁 in", |a| named(a, "小丁").is_some());
    drop(ding);
    until(&mut app, "小丁 gone", |a| named(a, "小丁").is_none());

    let qing = Peer::join(&dirs.path().join("qing"), addr, key, "阿青", 0, false);
    until(&mut app, "阿青 in", |a| named(a, "阿青").is_some());

    app.press("id:server").unwrap();
    app.choose_menu_item("成员").unwrap();
    app.wait_id("role:tab[成员]");
    let listed = |a: &Headless, name: &str| nodes(a).iter().any(|n| n.name.starts_with(name));
    until(&mut app, "the members online", |a| {
        named(a, "林舟（你），在线").is_some() && named(a, "阿青，在线").is_some()
    });
    assert!(!listed(&app, "小丁，"), "no one offline");
    let count = |a: &Headless| a.screen().match_texts("id:pane-count").unwrap();
    assert_eq!(count(&app), ["2"]);
    // Their picture shows beside the name, as everywhere else.
    qing.client.act(Action::SetAvatar {
        server: None,
        image: Some(png(64, 64)),
    });
    until(&mut app, "阿青's picture", |a| {
        let picture = "label:阿青，在线 >> id:face-picture";
        a.screen().count(picture).unwrap() == 1
    });
    // One who goes offline leaves the list, and does not stay as 最后在线.
    drop(qing);
    until(&mut app, "阿青 gone", |a| !listed(a, "阿青，"));
    assert_eq!(count(&app), ["1"], "as many as the rows");
    assert!(
        named(&app, "概览").is_none() && named(&app, "禁麦").is_none(),
        "no settings page and no admin action"
    );
}
