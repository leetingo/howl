//! In a call on one server while the window shows another, the dock
//! stays with the call: it says 已连接 and the name that server knows. A
//! press on its call goes back to it, also while the card adds a server,
//! where 立即重试, 离开 and 断开连接 act on it.

use std::time::{Duration, Instant};

use crate::support::drive::{Driver, named, nodes, seconds_left, start, until};
use crate::support::{server_on, server_on_db, stoppable_server};
use howl_desktop::{Config, Invite};
use howl_ui::core::ServerKey;
use nsh_testing::Headless;

/// What the rail's mark of `label` says of that server's link.
/// The rail's button for `label`: the one with a value, as the lobby's
/// title has the same name.
fn rail(app: &Headless, label: &str) -> Option<String> {
    nodes(app)
        .into_iter()
        .find(|n| n.name == label && n.value.is_some())?
        .value
}

/// Goes back to the call with the dock's, which then is the current item.
fn back_to_call(app: &mut Driver) {
    let current = |a: &Headless| named(a, "大厅，杭州").unwrap().selected;
    assert!(!current(app));
    app.press("id:dock-call").unwrap();
    app.wait_id("id:call");
    until(app, "the call is the current item", |a| current(a));
}

#[test]
fn the_dock_follows_the_call_whatever_the_window_shows() {
    let dirs = tempfile::tempdir().unwrap();
    // On a file, so this user is still a member once 杭州 is back.
    let db = dirs.path().join("hz.db");
    let (hz, keys, stop) = server_on("127.0.0.1:0", howl_server::Keypair::generate(), &db);
    let (sh, sh_key, sh_stop) = stoppable_server();
    drop(sh_stop);
    let mut app = start(Config {
        name: Some("杭名".into()),
        ..crate::support::config(
            dirs.path().join("me"),
            hz,
            ServerKey(*keys.public()),
            Some(crate::support::invite(hz)),
        )
    });
    let in_hz = |a: &Headless| named(a, "大厅，杭州").is_some();
    until(&mut app, "the call in 杭州", in_hz);

    // 上海 never answers, so it goes by its host.
    let sh_label = sh.ip().to_string();
    let sh_name = format!("label:{sh_label}的名字");
    // 上海, added, takes the microphone; 离开 leaves it off. It gets a
    // name of its own.
    app.press("id:add").unwrap();
    app.wait_id("role:button[加入]");
    let invite = Invite {
        addr: sh.to_string(),
        key: sh_key,
        token: Some(crate::support::invite(sh)),
        channel: None,
    };
    app.type_text("id:address", &invite.link()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "the call in 上海", |a| {
        nodes(a)
            .iter()
            .any(|n| n.name.starts_with("正在") && n.name.ends_with(&format!("，{sh_label}")))
    });
    app.press("role:button[离开]").unwrap();
    until(&mut app, "上海 off", |a| {
        rail(a, &sh_label).as_deref() == Some("未连接")
    });
    app.press("id:settings").unwrap();
    app.press("role:tab[个人资料]").unwrap();
    app.press("id:server-names").unwrap();
    app.type_text(&sh_name, "沪名").unwrap();
    app.submit(&sh_name).unwrap();
    until(&mut app, "上海's name", |a| {
        a.screen().input_text(&sh_name).unwrap() == Some("沪名")
    });
    app.press_window_close("settings").unwrap();

    // 加入 on 杭州, joined and in view, takes the microphone back; then
    // the window shows 上海, off, and the call stays 杭州's.
    app.press("role:button[杭州]").unwrap();
    app.wait_id("id:join");
    app.press("id:join").unwrap();
    until(&mut app, "the call in 杭州 again", in_hz);
    app.press(&format!("role:button[{sh_label}]")).unwrap();
    app.wait_id("role:button[加入]");
    assert!(in_hz(&app));
    assert_eq!(app.screen().input_text("id:name").unwrap(), Some("沪名"));
    // The dock's avatar says the name and draws the initial 杭州 knows.
    assert!(named(&app, "杭名，在线").is_some());
    assert_eq!(app.count("id:dock-avatar >> text:杭"), 1);
    // The call bar is 杭州's alone; the dock's call goes back to
    // 杭州, and is the current item there.
    assert!(app.screen().layout("id:call").unwrap().is_none());
    back_to_call(&mut app);
    // It says 杭州's latency.
    until(&mut app, "杭州's latency", |a| {
        named(a, "大厅，杭州")
            .and_then(|n| n.value)
            .is_some_and(|v| v.starts_with("延迟 "))
    });

    // 杭州's link drops: 立即重试 tries 杭州 at once, and never 上海.
    drop(stop);
    until(&mut app, "a long wait in 杭州", |a| {
        seconds_left(a).is_some_and(|s| s >= 3)
    });
    let (_, _, _again) = server_on_db(&hz.to_string(), keys, &db, false);
    let pressed = Instant::now();
    app.press("role:button[立即重试]").unwrap();
    until(&mut app, "the call in 杭州 once more", in_hz);
    assert!(
        pressed.elapsed() < Duration::from_secs(2),
        "the core's own try, not the press"
    );
    assert_eq!(rail(&app, &sh_label).as_deref(), Some("未连接"));

    // While the card adds a server, the dock's call goes back too.
    app.press("id:add").unwrap();
    app.wait_id("id:address");
    assert!(in_hz(&app));
    back_to_call(&mut app);
    app.press("id:server").unwrap();
    app.choose_menu_item("断开连接").unwrap();
    until(&mut app, "杭州 off", |a| {
        rail(a, "杭州").as_deref() == Some("未连接")
    });
    assert!(app.screen().layout("id:call").unwrap().is_none());
}
