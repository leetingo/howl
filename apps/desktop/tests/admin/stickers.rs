//! The server settings page 表情: an admin adds images to the server's set
//! and takes one out.

use crate::support::drive::Driver;
use crate::support::drive::{start, until};
use crate::support::pictures::{picked, png};
use crate::support::{Pipe, members_only_server};
use nsh_core::picker::Pick;
use nsh_testing::Headless;

fn holds(app: &Headless, words: &str) -> bool {
    app.screen().texts().contains(&words)
}

/// The settings page of an empty set, and the pipe the admin's links go
/// through.
fn page(dir: &std::path::Path) -> (Driver, Pipe) {
    let (addr, key, admin) = members_only_server();
    let pipe = Pipe::to(addr);
    let mut app = start(crate::support::config(
        dir.join("admin"),
        pipe.addr,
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
    until(&mut app, "an empty set", |a| holds(a, "0 / 200"));
    (app, pipe)
}

/// Picks three images and a file that is none.
fn add(app: &mut Driver) {
    app.press("id:add-stickers").unwrap();
    until(app, "the picker of files", |a| a.pending_pick().is_some());
    assert!(matches!(app.pending_pick(), Some(Pick::Files(f)) if f.multiple()));
    let images = [(300, 200), (200, 300), (90, 90)];
    let chosen = images.map(|(w, h)| picked(png(w, h))).into_iter();
    app.answer_pick(chosen.chain([picked(b"no image".to_vec())]).collect())
        .unwrap();
}

/// Drives `flows::STICKER_SET`.
#[test]
fn an_admin_fills_the_server_s_set() {
    crate::support::drives(&[howl_ui::flows::STICKER_SET]);
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, _pipe) = page(dirs.path());
    add(&mut app);
    // The three join, and the one that is no image says why it did not.
    until(&mut app, "three of the four", |a| {
        holds(a, "3 / 200")
            && a.screen().count("id:sticker-tile").unwrap() == 3
            && holds(a, "无法读取这张图片")
            && a.screen().count("id:stickers-left").unwrap() == 0
    });

    app.hover("id:sticker-tile >> nth=0").unwrap();
    app.press("id:remove-sticker >> nth=0").unwrap();
    until(&mut app, "one taken out", |a| {
        holds(a, "2 / 200") && a.screen().count("id:sticker-tile").unwrap() == 2
    });
}

/// Those the server did not take yet are still counted, beside why another
/// failed. The link that drops ends the count and says so of them all.
#[test]
fn the_count_lasts_until_the_server_took_them() {
    let dirs = tempfile::tempdir().unwrap();
    let (mut app, pipe) = page(dirs.path());
    pipe.hold();
    add(&mut app);
    until(&mut app, "three on their way, and why one is not", |a| {
        holds(a, "正在添加表情，剩余 3 个") && holds(a, "无法读取这张图片")
    });
    pipe.cut(false);
    until(&mut app, "none on its way", |a| {
        a.screen().count("id:stickers-left").unwrap() == 0
            && holds(a, "4 个表情未添加：连接断开，操作未完成")
    });
    assert!(holds(&app, "0 / 200"));
}
