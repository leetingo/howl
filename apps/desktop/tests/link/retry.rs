//! The link drops: the room stays as last seen, dimmed, the field takes
//! nothing, and the strip over the call bar says 正在重连, counts to the
//! next try and holds the button that tries now. The chat stays where it
//! was.

use std::time::{Duration, Instant};

use crate::support::drive::{
    Rings, ink_of_text, named, nodes, opacity, open_chat, packed, palette, place, seconds_left,
    start, until,
};
use crate::support::{invite, server_on_db};
use howl_ui::core::ServerKey;

#[test]
fn a_dropped_link_keeps_the_room_and_the_call_panel_retries() {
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
    open_chat(&mut app);
    let rings = Rings::watch(&mut app);
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
    let chat = ["id:message", "id:stage-title"].map(|s| place(&app, s));
    let room = ["id:tree >> role:button[大厅]", "id:people", "id:chat"];
    let dim = |a: &nsh_testing::Headless| room.map(|s| opacity(a, s));
    let online = dim(&app);
    assert_eq!(online, [1.0; 3]);
    let field = opacity(&app, "id:message");
    assert!(app.screen().enabled("id:message").unwrap());
    assert!(app.screen().enabled(room[0]).unwrap());

    drop(stop);
    until(&mut app, "the retry", |a| {
        named(a, "立即重试").is_some_and(|n| n.value.is_some_and(|v| v.starts_with("正在重连")))
    });
    // 立即重试 sits after 正在重连, over the call bar, and the count
    // beside it never moves it.
    let (x, _, _, _) = place(&app, "id:call-state >> role:button[立即重试]");
    let (word_x, _, word_w, _) = place(&app, "id:call-state >> text:正在重连");
    assert!(x >= word_x + word_w, "立即重试 after 正在重连");
    let (_, strip_y, _, strip_h) = place(&app, "id:call-state");
    assert!(
        strip_y + strip_h <= place(&app, "id:call").1,
        "over the bar"
    );
    let count = |a: &nsh_testing::Headless| named(a, "立即重试").and_then(|n| n.value);
    let before = count(&app).expect("a count");
    until(&mut app, "the next second", |a| {
        count(a).is_some_and(|c| c != before)
    });
    assert_eq!(
        place(&app, "id:call-state >> role:button[立即重试]").0,
        x,
        "{before:?}, then {:?}",
        count(&app)
    );
    // The rail's dot is ringed in the glass's color, which it sits on.
    let p = palette();
    assert_eq!(
        rings.of(&app, "id:needs-user"),
        Some(packed(p.surface_rail))
    );
    assert_eq!(
        ["id:message", "id:stage-title"].map(|s| place(&app, s)),
        chat,
        "the chat never moves"
    );
    // The room as last seen stays, dimmed: the channels, this user's row,
    // the people on the stage and the chat. The field takes nothing.
    assert!(named(&app, "大厅").is_some());
    let dimmed = dim(&app);
    assert!(
        dimmed.iter().all(|&o| o == dimmed[0] && o < online[0]),
        "dimmed alike: {dimmed:?}"
    );
    assert!(!app.screen().enabled("id:message").unwrap());
    assert!(opacity(&app, "id:message") < field);
    // A channel row takes no press the core would refuse.
    assert!(!app.screen().enabled(room[0]).unwrap());
    // 正在重连 in the primary ink: not the accent, which means speech,
    // nor red, which means an error.
    assert_eq!(
        ink_of_text(&app, "id:call-state >> text:正在重连"),
        packed(palette().text_primary)
    );
    assert!(named(&app, "离开").is_some(), "离开 still ends the retries");
    assert!(
        !nodes(&app).iter().any(|n| n.name.contains("连接中断")),
        "the approved word is 正在重连"
    );
    // 闭麦 shows on this user's row at once, from this user's settings:
    // the server, out of reach, still holds the mic on.
    app.press("role:button[闭麦]").unwrap();
    until(&mut app, "this user's row muted", |a| {
        named(a, "林舟（你），已闭麦").is_some()
    });
    // The waits grow; at 3 s or more the next try is far enough off to
    // tell a try now from the core's own.
    until(&mut app, "a long wait", |a| {
        seconds_left(a).is_some_and(|s| s >= 3)
    });
    let first = seconds_left(&app).unwrap();
    until(&mut app, "the count going down", |a| {
        seconds_left(a).is_some_and(|s| s < first)
    });

    // The server is back; 立即重试 joins at once.
    let (_, _, _again) = server_on_db(&addr.to_string(), keys, &db, false);
    let pressed = Instant::now();
    app.press("role:button[立即重试]").unwrap();
    until(&mut app, "the room again", |a| {
        named(a, "大厅，杭州").is_some()
    });
    assert!(
        pressed.elapsed() < Duration::from_secs(2),
        "the room came back with the core's own try, not the press"
    );

    // 断开连接 in the server menu ends the link: the card asks to join
    // again, and the call bar is gone.
    app.press("id:server").unwrap();
    app.choose_menu_item("断开连接").unwrap();
    app.wait_id("role:button[加入]");
    assert!(named(&app, "立即重试").is_none());
    assert!(app.screen().layout("id:call").unwrap().is_none());
}
