//! A drop the window hides changes nothing on it, whatever is open.
//! 网络 counts the drop, and a message's keys go off with the link.

use crate::hidden::Watch;
use crate::support::drive::{Driver, message_row, named, open_chat, sends, start_on, until};
use crate::support::{Peer, Pipe, members_only_server_with};
use nsh_core::geometry::{point, px};
use nsh_core::platform::Os;
use nsh_testing::DragOptions;

/// This user, an admin, in the chat beside 阿岚, with what `open` opens.
fn stays(open: impl FnOnce(&mut Driver)) {
    let dirs = tempfile::tempdir().unwrap();
    let (addr, key, admin, mut invites) = members_only_server_with(1);
    let pipe = Pipe::to(addr);
    let config = crate::support::config(dirs.path().join("me"), pipe.addr, key, Some(admin));
    // Windows draws the menus itself, so what they hold is on the screen.
    let mut app = start_on(Os::Windows, config);
    let watch = Watch::on(&mut app);
    let peer = dirs.path().join("peer");
    let peer = Peer::join_with_invite(&peer, addr, key, "阿岚", 0, false, invites.pop());
    open_chat(&mut app);
    until(&mut app, "online as admin", |a| {
        named(a, "林舟（你），管理员").is_some() && named(a, "阿岚").is_some() && sends(a)
    });
    peer.say("你好");
    until(&mut app, "their message", |a| {
        message_row(a, "你好").is_some()
    });
    open(&mut app);
    watch.holds_still(&mut app, &pipe);
}

/// 服务器设置 on `page`, with the ⋯ of `row` open.
fn settings(app: &mut Driver, page: &str, row: &str) {
    app.press("id:server").unwrap();
    app.choose_menu_item("服务器设置…").unwrap();
    app.wait_id("id:server-name");
    app.press(&format!("role:tab[{page}]")).unwrap();
    let more = format!("role:button[{row}，更多]");
    app.wait_id(&more);
    app.press(&more).unwrap();
}

/// And the name typed for a new channel stays.
#[test]
fn a_hidden_drop_keeps_the_channels_page() {
    stays(|app| {
        settings(app, "频道", "闲聊");
        app.type_text("id:channel-new", "电影").unwrap();
    });
}

#[test]
fn a_hidden_drop_keeps_the_members_page() {
    stays(|app| settings(app, "成员", "阿岚"));
}

#[test]
fn a_hidden_drop_keeps_the_server_menu() {
    stays(|app| app.press("id:server").unwrap());
}

#[test]
fn a_hidden_drop_keeps_a_persons_card() {
    stays(|app| app.press("id:tree >> role:button[阿岚]").unwrap());
}

#[test]
fn a_hidden_drop_keeps_a_person_dragged() {
    stays(|app| {
        let (row, down) = ("id:tree >> role:button[阿岚]", point(px(0.0), px(60.0)));
        app.drag_and_hold(row, down, DragOptions::default())
            .unwrap();
        app.wait_id("id:drag-chip");
    });
}
