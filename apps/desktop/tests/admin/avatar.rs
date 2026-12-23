//! In 个人资料, the picker sets this user's avatar, which shows as their
//! face; 移除头像 takes it away.

use crate::support::drive::until;
use crate::support::pictures::{online_app, picked, png};
use howl_ui::strings;
use nsh_core::picker::Pick;
use nsh_testing::Headless;

/// Drives `flows::AVATAR`.
#[test]
fn an_avatar_chosen_in_the_profile_shows_as_this_users_face() {
    crate::support::drives(&[howl_ui::flows::AVATAR]);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = online_app(dirs.path());
    let faces = |a: &Headless| a.screen().count("id:face-picture").unwrap();
    assert_eq!(faces(&app), 0, "no one has a picture yet");

    app.press("id:settings").unwrap();
    app.press("role:tab[个人资料]").unwrap();
    let choose = format!("role:button[{}]", strings::CHOOSE_AVATAR);
    let remove = format!("role:button[{}]", strings::REMOVE_AVATAR);
    assert_eq!(app.count(&remove), 0, "no picture to remove");
    app.press(&choose).unwrap();
    let Some(Pick::Images(request)) = app.pending_pick() else {
        panic!("the picker shows");
    };
    assert!(!request.multiple(), "one avatar");
    app.answer_pick(vec![picked(png(400, 300))]).unwrap();
    // 个人资料's own face, this user's row and panel.
    until(&mut app, "this user's face shows the picture", |a| {
        faces(a) >= 2
    });

    app.press(&remove).unwrap();
    until(&mut app, "the avatar removed", |a| faces(a) == 0);
    assert_eq!(app.count(&remove), 0, "no picture to remove again");
    // A press on the avatar itself opens the picker too.
    app.press("id:avatar").unwrap();
    assert!(matches!(app.pending_pick(), Some(Pick::Images(_))));
}

/// The dock keeps the server's own avatar once the call ends,
/// as the server in view still holds it.
#[test]
fn the_dock_keeps_the_servers_avatar_after_the_call() {
    let dirs = tempfile::tempdir().unwrap();
    let mut app = online_app(dirs.path());
    let dock = |a: &Headless| a.screen().count("id:own >> id:face-picture").unwrap();
    app.press("id:settings").unwrap();
    app.press("role:tab[个人资料]").unwrap();
    app.press("id:server-names").unwrap();
    app.press(&format!("role:button[{}]", strings::avatar_on("杭州")))
        .unwrap();
    app.choose_menu_item(strings::CHOOSE_AVATAR.get()).unwrap();
    app.answer_pick(vec![picked(png(400, 300))]).unwrap();
    app.press_window_close("settings").unwrap();
    until(&mut app, "the dock shows the server's avatar", |a| {
        dock(a) == 1
    });
    app.press("id:server").unwrap();
    app.choose_menu_item("断开连接").unwrap();
    app.wait_for_within("role:button[加入]", crate::support::drive::WAIT)
        .unwrap();
    assert_eq!(dock(&app), 1, "the avatar stays");
}
