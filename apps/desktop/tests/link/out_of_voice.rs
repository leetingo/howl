//! Out of voice there is no call bar, so a dropped link shows its strip on
//! the stage alone: 正在重连, the seconds to the next try, which count
//! down, and 立即重试. The link back keeps the user out of voice: 加入语音
//! waits, and no call comes.

use crate::support::drive::{named, seconds_left, start, until, until_step};
use crate::support::{invite, server_on_db};
use howl_ui::core::ServerKey;

#[test]
fn out_of_voice_a_dropped_link_shows_its_strip_and_comes_back_out_of_voice() {
    let dirs = tempfile::tempdir().unwrap();
    // On a file, so the user is still a member once the server is back.
    let db = dirs.path().join("server.db");
    let (addr, keys, stop) =
        server_on_db("127.0.0.1:0", howl_server::Keypair::generate(), &db, true);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        ServerKey(*keys.public()),
        Some(invite(addr)),
    ));
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
    app.press("id:leave").unwrap();
    until(&mut app, "out of voice", |a| {
        named(a, "加入语音").is_some() && a.screen().layout("id:call").unwrap().is_none()
    });

    drop(stop);
    until(&mut app, "the retry", |a| {
        a.screen()
            .count("id:link-strip >> role:button[立即重试]")
            .unwrap()
            > 0
    });
    // Each wait is longer than the last, so only a running count gives
    // fewer seconds than it showed before.
    let mut shown = 0;
    until_step(&mut app, "the count down", |a| {
        let left = seconds_left(a).unwrap_or(shown);
        std::mem::replace(&mut shown, left) > left
    });
    let (_, _, _again) = server_on_db(&addr.to_string(), keys, &db, false);
    app.press("role:button[立即重试]").unwrap();
    until(&mut app, "the room again, out of voice", |a| {
        named(a, "加入语音").is_some() && named(a, "立即重试").is_none()
    });
    assert!(app.screen().layout("id:call").unwrap().is_none());
    assert!(named(&app, "离开语音").is_none());
}
