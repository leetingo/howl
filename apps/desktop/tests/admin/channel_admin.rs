//! An admin edits the channels: from a channel's menu in the column,
//! whose 重命名 and 新建频道 edit the name in place, and on 频道 in the
//! server settings, with each name, 新建频道, and under a row's ⋯ 上移, 下移
//! and 删除频道.
//! A name the core refuses shows under its field; one the server refuses
//! shows its notice.

use crate::support::drive::{WAIT, named, place, start, start_speaking, until};
use crate::support::members_only_server;
use howl_ui::theme;
use nsh_core::prelude::{px, size};
use nsh_core::{EventKind, EventPayload, PayloadValue};
use nsh_testing::{DialogAnswer, Headless};

/// The channels in the column, top to bottom.
fn column(app: &Headless) -> Vec<String> {
    let mut rows: Vec<(f32, String)> = Vec::new();
    for name in ["大厅", "游戏开黑", "自习室", "闲聊", "电影", "开黑", "临时"] {
        let at = format!("id:tree >> role:button[{name}]");
        if let Some(l) = app.screen().layout(&at).ok().flatten() {
            rows.push((l.bounds.origin.y.0, name.to_owned()));
        }
    }
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.into_iter().map(|(_, n)| n).collect()
}

/// The ⋯ of a channel's row on 频道.
fn more(channel: &str) -> String {
    format!("role:button[{channel}，更多]")
}

fn shows(app: &Headless, line: &str) -> bool {
    app.screen().texts().contains(&line)
}

fn count(app: &Headless, selector: &str) -> usize {
    app.screen().count(selector).unwrap()
}

/// Drives `flows::CHANNEL_ADMIN`.
#[test]
fn an_admin_creates_renames_reorders_and_deletes_channels() {
    crate::support::drives(&[howl_ui::flows::CHANNEL_ADMIN]);
    let (addr, key, admin) = members_only_server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(admin),
    ));
    app.answer_dialogs_myself();
    until(&mut app, "the admin online", |a| {
        named(a, "林舟（你），管理员").is_some()
    });

    // In voice a channel's menu shows its chat; an admin's goes on with
    // 重命名, 新建频道 and 删除频道.
    app.right_click("id:tree >> role:button[闲聊]").unwrap();
    let items: Vec<_> = (app.menu().expect("the channel's menu").into_iter())
        .map(|e| e.label)
        .collect();
    assert_eq!(items, ["查看消息", "重命名", "新建频道", "删除频道"]);

    // 新建频道 edits a name at the column's end; a name another channel
    // has comes back as the server's notice.
    app.choose_menu_item("新建频道").unwrap();
    app.wait_id("id:new-channel");
    app.type_text("id:new-channel", "游戏开黑").unwrap();
    app.submit("id:new-channel").unwrap();
    until(&mut app, "the name refused", |a| {
        shows(a, "频道名称已被使用")
    });
    assert!(app.screen().layout("id:new-channel").unwrap().is_none());
    app.right_click("id:tree >> role:button[闲聊]").unwrap();
    app.choose_menu_item("新建频道").unwrap();
    app.type_text("id:new-channel", "电影").unwrap();
    app.submit("id:new-channel").unwrap();
    until(&mut app, "电影 last", |a| {
        column(a) == ["大厅", "游戏开黑", "自习室", "闲聊", "电影"]
    });

    // 重命名 edits the name in its row; an empty one says why under it.
    app.right_click("id:tree >> role:button[游戏开黑]").unwrap();
    app.choose_menu_item("重命名").unwrap();
    let field = "id:rename-channel-2";
    app.wait_for_within(field, WAIT).unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some("游戏开黑"));
    app.clear(field).unwrap();
    app.submit(field).unwrap();
    app.wait_id("id:channel-name-error");
    assert!(shows(&app, "请填写名字"));
    app.clear(field).unwrap();
    app.type_text(field, "开黑").unwrap();
    app.submit(field).unwrap();
    until(&mut app, "游戏开黑 renamed", |a| {
        column(a) == ["大厅", "开黑", "自习室", "闲聊", "电影"]
    });

    // 频道 in the server settings: 上移, 下移, a name, 新建频道.
    app.press("id:server").unwrap();
    app.choose_menu_item("服务器设置…").unwrap();
    app.wait_id("id:server-name");
    app.press("role:tab[频道]").unwrap();
    app.wait_id("id:channel-name-5");
    // The first goes no higher, the last no lower.
    for (row, off) in [
        ("大厅", vec!["上移"]),
        ("开黑", vec![]),
        ("电影", vec!["下移"]),
    ] {
        app.press(&more(row)).unwrap();
        let items = app.menu().expect("the row's menu");
        let labels: Vec<_> = items.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["上移", "下移", "删除频道"]);
        let disabled: Vec<_> = (items.iter().filter(|e| e.disabled))
            .map(|e| e.label.as_str())
            .collect();
        assert_eq!(disabled, off, "{row}");
        app.close_menu().unwrap();
    }
    app.press_menu(&more("电影"), "上移");
    until(&mut app, "电影 up", |a| {
        column(a) == ["大厅", "开黑", "自习室", "电影", "闲聊"]
    });
    // A name another channel has: the server's refusal shows in the
    // window.
    app.clear("id:channel-name-3").unwrap();
    app.type_text("id:channel-name-3", "闲聊").unwrap();
    app.submit("id:channel-name-3").unwrap();
    app.wait_for_within("id:server-settings-denied", WAIT)
        .unwrap();
    assert!(shows(&app, "频道名称已被使用"));
    until(&mut app, "the name the server has", |a| {
        a.screen().input_text("id:channel-name-3").unwrap() == Some("自习室")
    });
    app.press("id:channel-create").unwrap();
    app.wait_id("id:channel-new-error");
    app.type_text("id:channel-new", "临时").unwrap();
    app.press("id:channel-create").unwrap();
    until(&mut app, "临时 last", |a| {
        column(a) == ["大厅", "开黑", "自习室", "电影", "闲聊", "临时"]
    });
    assert_eq!(app.screen().input_text("id:channel-new").unwrap(), Some(""));

    // 删除频道 asks first: 取消 keeps the channel; from the column's
    // menu too, where 删除频道 deletes it.
    app.press_menu(&more("临时"), "删除频道");
    until(&mut app, "the question", |a| a.pending_dialog().is_some());
    let title = app.pending_dialog().unwrap().title.clone();
    assert_eq!(title.as_deref(), Some("删除频道“临时”？"));
    app.answer_dialog(DialogAnswer::Press("取消".into()))
        .unwrap();
    assert!(column(&app).contains(&"临时".to_owned()));
    app.right_click("id:tree >> role:button[临时]").unwrap();
    app.choose_menu_item("删除频道").unwrap();
    until(&mut app, "the column's question", |a| {
        a.pending_dialog().is_some()
    });
    app.answer_dialog(DialogAnswer::Press("删除频道".into()))
        .unwrap();
    until(&mut app, "临时 gone", |a| {
        column(a) == ["大厅", "开黑", "自习室", "电影", "闲聊"]
    });
}

/// Escape in a channel's name field leaves the channels as they are, for
/// everyone: in the column it makes no new channel and renames none, and
/// in the server settings, which it closes, it renames none.
#[test]
fn escape_in_a_channel_s_name_changes_no_channel() {
    let (addr, key, admin) = members_only_server();
    let dirs = tempfile::tempdir().unwrap();
    let config = crate::support::config(dirs.path().join("me"), addr, key, Some(admin));
    let mut app = start(config);
    until(&mut app, "the admin online", |a| {
        named(a, "林舟（你），管理员").is_some()
    });
    app.right_click("id:tree >> role:button[闲聊]").unwrap();
    app.choose_menu_item("新建频道").unwrap();
    app.wait_id("id:new-channel");
    app.type_text("id:new-channel", "电影").unwrap();
    app.press_key("escape").unwrap();
    until(&mut app, "no field", |a| count(a, "id:new-channel") == 0);

    app.right_click("id:tree >> role:button[闲聊]").unwrap();
    app.choose_menu_item("重命名").unwrap();
    app.wait_id("id:rename-channel-4");
    app.clear("id:rename-channel-4").unwrap();
    app.type_text("id:rename-channel-4", "开黑").unwrap();
    app.press_key("escape").unwrap();
    until(&mut app, "no field", |a| {
        count(a, "id:rename-channel-4") == 0
    });

    app.press("id:server").unwrap();
    app.choose_menu_item("服务器设置…").unwrap();
    app.wait_id("id:server-name");
    app.press("role:tab[频道]").unwrap();
    app.wait_id("id:channel-name-3");
    app.clear("id:channel-name-3").unwrap();
    app.type_text("id:channel-name-3", "书房").unwrap();
    // The desktops tell the field first and then close the window. The
    // test driver closes it alone.
    let field = app.screen().id("id:channel-name-3").unwrap();
    let escape = vec![("key", PayloadValue::Str("Escape".into()))];
    (app.engine().control()).dispatch_event(field, EventKind::KeyPress, EventPayload::Map(escape));
    app.press_key("escape").unwrap();
    until(&mut app, "the settings closed", |a| {
        count(a, "id:channel-name-3") == 0
    });

    // The server does what it is asked in order: with this rename done, it
    // was asked for nothing before it.
    app.right_click("id:tree >> role:button[大厅]").unwrap();
    app.choose_menu_item("重命名").unwrap();
    app.wait_id("id:rename-channel-1");
    app.clear("id:rename-channel-1").unwrap();
    app.type_text("id:rename-channel-1", "临时").unwrap();
    app.submit("id:rename-channel-1").unwrap();
    until(&mut app, "大厅 renamed", |a| {
        column(a).contains(&"临时".to_owned())
    });
    assert_eq!(column(&app), ["临时", "游戏开黑", "自习室", "闲聊"]);
}

/// 新建频道 opens its field, and the line under it, over the dock's top,
/// also where the channels run past the column's foot.
#[test]
fn a_new_channel_s_field_stands_clear_of_the_dock() {
    let channels = (1..=40).map(|i| format!("c{i}")).collect();
    let (addr, key, admin) = server_with_channels(channels);
    let dirs = tempfile::tempdir().unwrap();
    let config = crate::support::config(dirs.path().join("me"), addr, key, Some(admin));
    let mut app = start(config);
    until(&mut app, "the admin online", |a| {
        named(a, "林舟（你），管理员").is_some()
    });
    app.right_click("id:tree >> role:button[c1]").unwrap();
    app.choose_menu_item("新建频道").unwrap();
    app.wait_id("id:new-channel");
    app.type_text("id:new-channel", "长".repeat(40).as_str())
        .unwrap();
    app.submit("id:new-channel").unwrap();
    app.wait_id("id:channel-name-error");
    app.settle();
    let (_, top, ..) = place(&app, "id:tree");
    let (_, dock, ..) = place(&app, "id:own");
    for part in ["id:new-channel", "id:channel-name-error"] {
        let (_, y, _, h) = place(&app, part);
        assert!(top <= y && y + h <= dock, "{part} at {y} to {}", y + h);
    }
}

fn server_with_channels(
    channels: Vec<String>,
) -> (
    std::net::SocketAddr,
    howl_client::ServerKey,
    howl_client::Token,
) {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    std::mem::forget(stop);
    let keys = howl_server::Keypair::generate();
    let pubkey = howl_client::ServerKey(*keys.public());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async move {
            let mut server =
                howl_server::Server::bind("127.0.0.1:0", keys, channels, ":memory:".as_ref())
                    .await
                    .unwrap();
            let admin = server.admin_invite(false).unwrap().unwrap();
            tx.send((server.local_addr().unwrap(), admin)).unwrap();
            server
                .run(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
    });
    let (addr, admin) = rx.recv().unwrap();
    (addr, pubkey, admin)
}

#[test]
fn desktop_server_settings_hides_create_at_limit_and_delete_for_one_channel() {
    let channels_64: Vec<_> = (1..=64).map(|i| format!("c{i}")).collect();
    let (addr_full, key_full, admin_full) = server_with_channels(channels_64);
    let dirs = tempfile::tempdir().unwrap();
    let mut full = start(crate::support::config(
        dirs.path().join("full"),
        addr_full,
        key_full,
        Some(admin_full),
    ));
    until(&mut full, "online on 64-channel server", |a| {
        named(a, "林舟（你），管理员").is_some()
    });
    full.press("id:server").unwrap();
    full.choose_menu_item("服务器设置…").unwrap();
    full.wait_for_within("id:server-name", WAIT).unwrap();
    full.press("role:tab[频道]").unwrap();
    full.wait_for_within("id:channel-name-1", WAIT).unwrap();
    assert!(full.screen().layout("id:channel-new").unwrap().is_none());
    assert!(full.screen().layout("id:channel-create").unwrap().is_none());
    drop(full);

    let (addr_one, key_one, admin_one) = server_with_channels(vec!["大厅".into()]);
    let mut one = start(crate::support::config(
        dirs.path().join("one"),
        addr_one,
        key_one,
        Some(admin_one),
    ));
    until(&mut one, "online on 1-channel server", |a| {
        named(a, "林舟（你），管理员").is_some()
    });
    one.press("id:server").unwrap();
    one.choose_menu_item("服务器设置…").unwrap();
    one.wait_for_within("id:server-name", WAIT).unwrap();
    one.press("role:tab[频道]").unwrap();
    one.wait_for_within("id:channel-new", WAIT).unwrap();
    // The only channel moves nowhere and stays: nothing to list.
    assert_eq!(one.count(&more("大厅")), 0);
}

/// In the smallest window, with the longer English words, a row's name
/// gives way: its ⋯ and the last row's Create share the end edge.
#[test]
fn a_narrow_window_keeps_each_channel_s_menu() {
    let (addr, key, admin) = members_only_server();
    let dirs = tempfile::tempdir().unwrap();
    let config = crate::support::config(dirs.path().join("me"), addr, key, Some(admin));
    let mut app = start_speaking("en-US", config);
    app.wait_id("role:button[Leave voice]");
    app.press("id:server").unwrap();
    app.choose_menu_item("Server settings…").unwrap();
    app.wait_id("id:server-name");
    app.press("role:tab[Channels]").unwrap();
    app.wait_id("id:channel-name-2");
    let least = size(
        px(theme::SETTINGS_MIN_WIDTH),
        px(theme::SETTINGS_MIN_HEIGHT),
    );
    app.set_viewport(least).unwrap();
    app.settle();
    let (x, _, w, _) = place(&app, "role:button[游戏开黑, More]");
    let end = x + w;
    assert!(end < least.width.0, "⋯ ends at {end}");
    let (x, _, w, _) = place(&app, "id:channel-create");
    assert!(
        (x + w - end).abs() < 0.5,
        "Create ends at {}, not {end}",
        x + w
    );
    let (_, _, w, _) = place(&app, "id:channel-name-2");
    assert!(w > 40.0, "the name's field is {w} wide");
}
