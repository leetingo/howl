//! Someone comes into this user's channel or goes: the room's notice
//! shows in a strip of its own between the chat and the message field,
//! with its icon in the avatars' column, so nothing moves and nothing
//! covers a message; a screen reader hears it as it changes.

use crate::support::Peer;
use crate::support::drive::{Live, join_server, named, nodes, open_chat, place, until};
use nsh_core::LiveRegion;
use nsh_core::prelude::AccessibilityRole;

#[test]
fn a_notice_shows_over_the_field_as_someone_comes_and_goes() {
    let dirs = tempfile::tempdir().unwrap();
    let (addr, key, mut app) = join_server(dirs.path());
    open_chat(&mut app);
    let live = Live::watch(&mut app);
    // In the room, not only dialing: else 阿岚 would be in its first
    // snapshot, which comes with no notice.
    until(&mut app, "the room", |a| {
        nodes(a)
            .iter()
            .any(|n| n.role == Some(AccessibilityRole::Header) && n.name == "大厅")
    });
    assert!(app.screen().layout("id:notice").unwrap().is_none());
    let (field, chat) = (place(&app, "id:message"), place(&app, "id:chat"));

    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "阿岚", 0, false);
    until(&mut app, "阿岚 in", |a| {
        named(a, "阿岚 进入了频道").is_some()
    });
    let (x, y, _, h) = place(&app, "id:notice");
    let composer = place(&app, "id:composer");
    assert_eq!(x, composer.0, "across the chat's width");
    assert!(y >= chat.1 + chat.3, "under the last message, over none");
    assert!(y + h <= composer.1, "over the field");
    assert_eq!(place(&app, "id:message"), field, "the field never moves");
    assert_eq!(place(&app, "id:chat"), chat, "the chat never moves");
    assert_eq!(live.of(&app, "id:notice"), Some(LiveRegion::Polite));

    drop(peer);
    until(&mut app, "阿岚 out", |a| {
        named(a, "阿岚 离开了频道").is_some()
    });
}
