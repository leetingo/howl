//! An admin moves someone online to another channel from the menu on
//! their row in the tree or on their card on the stage: 移动到 and its
//! submenu of the other channels. The person moved sees who moved them.

use crate::support::drive::{WAIT, copy_invite, named, place, start, until};
use crate::support::{Peer, id_of, members_only_server};
use howl_client::{Action, AdminChange};
use nsh_testing::Headless;

/// Whether `who`'s row in the tree hangs under `channel`, before the
/// channel after it.
fn under(app: &Headless, who: &str, channel: &str, next: &str) -> bool {
    let y = |s: &str| {
        let at = format!("id:tree >> role:button[{s}]");
        app.screen()
            .layout(&at)
            .ok()
            .flatten()
            .map(|l| l.bounds.origin.y.0)
    };
    match (y(who), y(channel), y(next)) {
        (Some(w), Some(c), Some(n)) => c < w && w < n,
        _ => false,
    }
}

/// Drives `flows::MOVE_USER`.
#[test]
fn an_admin_moves_someone_from_their_row_and_their_card() {
    crate::support::drives(&[howl_ui::flows::MOVE_USER]);
    let (addr, key, admin) = members_only_server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(admin),
    ));
    until(&mut app, "the admin online", |a| {
        named(a, "林舟（你），管理员").is_some()
    });
    let bob = Peer::join_with_invite(
        &dirs.path().join("bob"),
        addr,
        key,
        "Bob",
        0,
        false,
        copy_invite(&mut app),
    );
    until(&mut app, "Bob in 大厅", |a| {
        under(a, "Bob", "大厅", "游戏开黑")
    });

    // The row's menu offers every channel but Bob's own.
    app.right_click("id:tree >> role:button[Bob]").unwrap();
    let menu: Vec<_> = (app.menu().expect("Bob's menu").into_iter())
        .map(|e| e.label)
        .filter(|l| l.starts_with("移动到 > "))
        .collect();
    assert_eq!(
        menu,
        ["移动到 > 游戏开黑", "移动到 > 自习室", "移动到 > 闲聊"]
    );
    app.choose_menu_item("移动到 > 游戏开黑").unwrap();
    until(&mut app, "Bob in 游戏开黑", |a| {
        under(a, "Bob", "游戏开黑", "自习室")
    });

    // On the stage of Bob's channel, his card's menu moves him on.
    app.press("id:tree >> role:button[游戏开黑]").unwrap();
    app.wait_for_within("id:stage >> role:button[Bob]", WAIT)
        .unwrap();
    app.right_click("id:stage >> role:button[Bob]").unwrap();
    app.choose_menu_item("移动到 > 闲聊").unwrap();
    until(&mut app, "Bob in 闲聊", |a| {
        let y = |s: &str| {
            let at = format!("id:tree >> role:button[{s}]");
            a.screen()
                .layout(&at)
                .ok()
                .flatten()
                .map(|l| l.bounds.origin.y.0)
        };
        y("闲聊").zip(y("Bob")).is_some_and(|(c, b)| c < b)
    });

    // Moved by another admin, this user sees who did it.
    app.right_click("id:tree >> role:button[Bob]").unwrap();
    app.choose_menu_item("设为管理员").unwrap();
    until(&mut app, "Bob an admin", |a| {
        named(a, "Bob，管理员").is_some()
    });
    let me = bob.user("林舟").expect("Bob saw 林舟");
    bob.client.act(Action::Admin {
        server: key,
        change: AdminChange::MoveUser {
            user: me,
            channel: id_of(2),
        },
    });
    until(&mut app, "the notice of the move", |a| {
        named(a, "Bob 将你移至此频道").is_some()
    });
    let me_row = "id:tree >> label:林舟（你），管理员";
    let (_, mine, _, _) = place(&app, me_row);
    let (_, study, _, _) = place(&app, "id:tree >> role:button[自习室]");
    let (_, chat, _, _) = place(&app, "id:tree >> role:button[闲聊]");
    assert!(study < mine && mine < chat, "this user in 自习室");
}
