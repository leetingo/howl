//! A mention in the chat reads bold on its own fill, as on the phone; the
//! rest of the message and an `@` before no one's name stay plain.

use crate::support::drive::{named, nodes, open_chat, start, until};
use crate::support::{Peer, server};

#[test]
fn a_mention_in_the_chat_is_marked() {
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
    peer.say_to("林舟", "@林舟 八点半见 @nobody");
    until(&mut app, "the message", |a| {
        nodes(a)
            .iter()
            .any(|n| n.name.ends_with("：@林舟 八点半见 @nobody"))
    });
    let style = |what: &str| app.screen().span_style(what).unwrap();
    let (mention, plain, stranger) = (
        style("id:mention"),
        style("text:八点半见"),
        style("text:@nobody"),
    );
    assert!(mention.font_weight > plain.font_weight, "bold");
    assert!(mention.background.is_some(), "on a fill");
    assert!(plain.background.is_none() && stranger.background.is_none());
}
