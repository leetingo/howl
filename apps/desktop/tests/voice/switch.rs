//! Two servers: the server's menu copies the first's invite link, the
//! rail's + adds the second from an invite link, the window shows it once
//! it is in, the first's tile out of view only removes it, and the rail
//! shows the first again, whose room shows again. The rail marks the
//! server shown. The microphone goes to each server added, and back to
//! the first with its 加入; a chat draft stays with the server it was
//! written on.

use crate::support::drive::{named, nodes, open_chat, place, start, until};
use crate::support::{named_server, server};
use howl_desktop::Invite;

/// Drives `flows::SERVER_SWITCH`.
#[test]
fn the_rail_adds_a_second_server_and_switches_back() {
    crate::support::drives(&[howl_ui::flows::SERVER_SWITCH]);
    let (first, first_key) = server();
    let (second, second_key) = named_server("上海");
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        first,
        first_key,
        Some(crate::support::invite(first)),
    ));
    open_chat(&mut app);
    until(&mut app, "the first room", |a| named(a, "离开").is_some());
    // The column's title names the server shown.
    let titled = |a: &nsh_testing::Headless, label: &str| {
        named(a, &format!("{label}，服务器菜单")).is_some()
    };
    assert!(titled(&app, "杭州"));
    // The rail's marker stands beside the server shown, at its height.
    let marked = |a: &nsh_testing::Headless, label: &str| {
        let (_, y, _, h) = place(a, "id:marker");
        let (_, my, _, mh) = place(a, &format!("role:button[{label}]"));
        (y + h / 2.0 - (my + mh / 2.0)).abs() < 0.5
    };
    assert!(marked(&app, "杭州"));
    // It shows: a fill that is not clear.
    let fill = app.screen().view_style("id:marker").unwrap();
    let fill = fill.and_then(|s| s.background_color);
    assert!(fill.is_some_and(|rgba| rgba & 0xFF > 0), "{fill:?}");

    // The invite key copies the shown server's invite link.
    app.press("id:invite").unwrap();
    until(&mut app, "invite link copied", |a| {
        a.screen()
            .clipboard()
            .and_then(Invite::parse)
            .is_some_and(|i| i.addr == first.to_string() && i.key == first_key)
    });

    // On this user's own row, no mark: the microphone goes here.
    let mic_here = |a: &nsh_testing::Headless| named(a, "林舟（你）").is_some();
    // On the rail, the server shown is selected and says its signal.
    let mark = named(&app, "杭州").unwrap();
    assert!(mark.selected && mark.value.is_some_and(|v| v.starts_with("延迟")));
    assert!(mic_here(&app));
    app.type_text("id:message", "给杭州的话").unwrap();

    app.press("id:add").unwrap();
    app.wait_id("role:button[加入]");
    let invite = Invite {
        addr: second.to_string(),
        key: second_key,
        token: Some(crate::support::invite(second)),
        channel: None,
    };
    app.type_text("id:address", &invite.link()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "the second room", |a| {
        titled(a, "上海") && named(a, "离开").is_some() && named(a, "大厅").is_some()
    });
    until(&mut app, "the microphone in 上海", mic_here);
    assert!(marked(&app, "上海"));
    // 杭州's draft stays there: 上海's field is empty and sends nothing.
    assert_eq!(app.screen().input_text("id:message").unwrap(), Some(""));
    app.submit("id:message").unwrap();
    let said = |a: &nsh_testing::Headless| nodes(a).iter().any(|n| n.name.contains("给杭州的话"));
    assert!(!said(&app));

    // The menu of 杭州's tile, out of view, only removes it.
    app.right_click("role:button[杭州]").unwrap();
    let items: Vec<_> = (app.menu().expect("杭州's menu").iter())
        .map(|e| e.label.clone())
        .collect();
    assert_eq!(items, ["移除服务器"]);
    app.close_menu().unwrap();

    app.press("role:button[杭州]").unwrap();
    until(&mut app, "the first room again", |a| {
        titled(a, "杭州") && !titled(a, "上海") && named(a, "加入").is_some()
    });
    app.press("id:join").unwrap();
    until(&mut app, "the microphone back in 杭州", |a| {
        mic_here(a) && named(a, "离开").is_some()
    });
    until(&mut app, "杭州's draft", |a| {
        a.screen().input_text("id:message").unwrap() == Some("给杭州的话")
    });
    assert!(!said(&app), "the draft was never sent");

    // An invite to a saved server joins it under the name its server gave.
    app.press("id:add").unwrap();
    app.wait_id("role:button[加入]");
    let again = Invite {
        addr: first.to_string(),
        key: first_key,
        token: None,
        channel: None,
    };
    app.type_text("id:address", &again.link()).unwrap();
    app.press("role:button[加入]").unwrap();
    until(&mut app, "the first room by its name", |a| {
        titled(a, "杭州") && named(a, "离开").is_some()
    });
}
