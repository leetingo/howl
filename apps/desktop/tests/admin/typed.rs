//! A name typed and never entered: closing its window saves it, as Return
//! and a click away do. One the user may no longer save is dropped.

use std::path::Path;

use crate::support::drive::{Driver, WAIT, named, nodes, start, until};
use crate::support::{Peer, members_only_server, server};
use howl_client::{Action, AdminChange};
use nsh_core::prelude::AccessibilityRole;
use nsh_testing::Headless;

fn retype(app: &mut Headless, field: &str, text: &str) {
    app.wait_for_within(field, WAIT).unwrap();
    app.clear(field).unwrap();
    app.type_text(field, text).unwrap();
}

fn admin(dir: &Path) -> Driver {
    let (addr, key, admin) = members_only_server();
    let mut app = start(crate::support::config(dir, addr, key, Some(admin)));
    until(&mut app, "the admin online", |a| {
        named(a, "林舟（你），管理员").is_some()
    });
    app
}

fn server_settings(app: &mut Headless, page: &str) {
    app.press("id:server").unwrap();
    app.choose_menu_item("服务器设置…").unwrap();
    app.wait_for_within("id:server-name", WAIT).unwrap();
    app.press(&format!("role:tab[{page}]")).unwrap();
}

fn in_column(app: &Headless, channel: &str) -> bool {
    let at = format!("id:tree >> role:button[{channel}]");
    app.screen().layout(&at).unwrap().is_some()
}

#[test]
fn closing_settings_saves_the_names_and_the_status_typed() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "小周", 0, false);
    let invite = Some(crate::support::invite(addr));
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        invite,
    ));
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
    let profile = |app: &mut Headless| {
        app.press("id:settings").unwrap();
        app.press("role:tab[个人资料]").unwrap();
    };
    profile(&mut app);
    retype(&mut app, "label:名字", "林舟舟");
    retype(&mut app, "label:状态文字", "午饭");
    app.press_window_close("settings").unwrap();
    until(&mut app, "the global name", |_| peer.sees_name("林舟舟"));
    profile(&mut app);
    until(&mut app, "the status text", |a| {
        a.screen().input_text("label:状态文字").unwrap() == Some("午饭")
    });
    app.press("id:server-names").unwrap();
    retype(&mut app, "label:杭州的名字", "杭舟");
    app.press_window_close("settings").unwrap();
    until(&mut app, "the server's own name", |_| {
        peer.sees_name("杭舟")
    });
}

#[test]
fn closing_server_settings_saves_the_names_typed() {
    let dirs = tempfile::tempdir().unwrap();
    let mut app = admin(dirs.path());
    server_settings(&mut app, "概览");
    retype(&mut app, "id:server-name", "西湖");
    app.press_window_close("server-settings").unwrap();
    // The server menu's button names the server as the server does.
    until(&mut app, "the server renamed", |a| {
        (nodes(a).iter())
            .any(|n| n.role == Some(AccessibilityRole::Button) && n.name.contains("西湖"))
    });
    server_settings(&mut app, "频道");
    retype(&mut app, "id:channel-name-2", "开黑");
    app.press_window_close("server-settings").unwrap();
    until(&mut app, "the channel renamed", |a| in_column(a, "开黑"));
}

/// The page goes with the right to it, not because the user is done with
/// it: the server hears nothing of the name typed there, which it would
/// refuse.
#[test]
fn a_name_typed_by_an_admin_demoted_since_is_dropped() {
    let (addr, key, admin) = members_only_server();
    let dirs = tempfile::tempdir().unwrap();
    let boss = Peer::join_with_invite(
        &dirs.path().join("boss"),
        addr,
        key,
        "老许",
        0,
        false,
        Some(admin),
    );
    let dir = dirs.path().join("me");
    let mut app = start(crate::support::config(dir, addr, key, Some(boss.invite())));
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());
    let me = boss.user("林舟").unwrap();
    let set_admin = |admin| {
        boss.client.act(Action::Admin {
            server: key,
            change: AdminChange::SetAdmin { user: me, admin },
        })
    };
    set_admin(true);
    until(&mut app, "an admin", |a| {
        named(a, "林舟（你），管理员").is_some()
    });
    server_settings(&mut app, "概览");
    retype(&mut app, "id:server-name", "西湖");
    set_admin(false);
    until(&mut app, "the page gone", |a| {
        a.screen().layout("id:server-name").unwrap().is_none()
    });
    // The server answers in order: this name comes after any refusal.
    app.press("id:settings").unwrap();
    app.press("role:tab[个人资料]").unwrap();
    retype(&mut app, "label:名字", "林舟舟");
    app.submit("label:名字").unwrap();
    until(&mut app, "the next name", |_| boss.sees_name("林舟舟"));
    until(&mut app, "the next name here", |a| {
        named(a, "林舟舟（你）").is_some()
    });
    let denied = app.screen().layout("id:server-settings-denied").unwrap();
    assert!(denied.is_none(), "nothing was refused");
}
