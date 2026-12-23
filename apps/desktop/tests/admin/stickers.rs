//! The server settings page 表情: an admin adds images to the server's set
//! and takes one out.

use crate::support::drive::{start, until};
use crate::support::members_only_server;
use crate::support::pictures::{picked, png};
use nsh_core::picker::Pick;
use nsh_testing::Headless;

/// Drives `flows::STICKER_SET`.
#[test]
fn an_admin_fills_the_server_s_set() {
    crate::support::drives(&[howl_ui::flows::STICKER_SET]);
    let (addr, key, admin) = members_only_server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("admin"),
        addr,
        key,
        Some(admin),
    ));
    app.answer_picks_myself();
    app.wait_id("id:server");
    until(&mut app, "the settings in the menu", |a| {
        a.screen().count("id:invite").unwrap() == 1
    });
    app.press("id:server").unwrap();
    app.choose_menu_item("服务器设置…").unwrap();
    app.wait_id("id:server-name");
    app.press("role:tab[表情]").unwrap();
    app.wait_id("id:add-stickers");
    let holds = |a: &Headless, n: &str| a.screen().texts().contains(&n);
    until(&mut app, "an empty set", |a| holds(a, "0 / 200"));

    app.press("id:add-stickers").unwrap();
    until(&mut app, "the picker of files", |a| {
        a.pending_pick().is_some()
    });
    assert!(matches!(app.pending_pick(), Some(Pick::Files(f)) if f.multiple()));
    let images = [(300, 200), (200, 300), (90, 90)];
    let chosen = images.map(|(w, h)| picked(png(w, h))).into_iter();
    app.answer_pick(chosen.chain([picked(b"no image".to_vec())]).collect())
        .unwrap();
    // The three join, and the one that is no image says why it did not.
    until(&mut app, "three of the four", |a| {
        holds(a, "3 / 200")
            && a.screen().count("id:sticker-tile").unwrap() == 3
            && holds(a, "无法读取这张图片")
    });

    app.hover("id:sticker-tile >> nth=0").unwrap();
    app.press("id:remove-sticker >> nth=0").unwrap();
    until(&mut app, "one taken out", |a| {
        holds(a, "2 / 200") && a.screen().count("id:sticker-tile").unwrap() == 2
    });
}
