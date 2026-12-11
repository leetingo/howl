//! While the window holds a dropped link, the call only looks online:
//! no message, resend or join goes out on the dead link, and the draft
//! waits for the link to come back.

use std::time::Duration;

use crate::support::drive::{message_row as row, named, nodes, open_chat, sends, start, until};
use crate::support::{Pipe, invite, server};
use nsh_core::prelude::AccessibilityRole;
use nsh_testing::Headless;

const ONLINE: &str = "已连接，大厅 / 杭州";

#[test]
fn a_held_link_sends_resends_and_joins_nothing() {
    let (addr, key) = server();
    let pipe = Pipe::to(addr);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        pipe.addr,
        key,
        Some(invite(addr)),
    ));
    open_chat(&mut app);
    let draft = |a: &Headless| {
        a.screen()
            .input_text("id:message")
            .unwrap()
            .map(str::to_owned)
    };
    let in_channel = |a: &Headless, channel: &str| {
        nodes(a)
            .iter()
            .any(|n| n.role == Some(AccessibilityRole::Button) && n.name == channel && n.selected)
    };
    let held = |a: &Headless| named(a, ONLINE).is_some();
    until(&mut app, "the room", |a| held(a) && sends(a));

    // A message on its way as the link drops, and a draft.
    pipe.hold();
    app.type_text("id:message", "路上的话").unwrap();
    app.submit("id:message").unwrap();
    until(&mut app, "the message on its way", |a| {
        row(a, "路上的话").is_some_and(|r| r.ends_with("，发送中"))
            && draft(a).as_deref() == Some("")
    });
    app.type_text("id:message", "草稿").unwrap();
    // The next link hangs, so the window holds the call for all its grace.
    pipe.cut(false);
    pipe.hold();
    until(&mut app, "the link down", |a| !sends(a));
    assert!(held(&app), "the window holds the call online");
    let failed = row(&app, "路上的话").unwrap();
    assert!(failed.ends_with("，未发送"), "{failed}");
    let _ = app.submit("id:message");
    assert!(
        row(&app, "草稿").is_none(),
        "nothing went out on the dead link"
    );
    app.right_click(&format!("role:button[{failed}]")).unwrap();
    let menu = app.menu().expect("the failed message's menu");
    let resend = menu.iter().find(|e| e.label == "重新发送").unwrap();
    assert!(resend.disabled, "no resend on the dead link");
    app.close_menu().unwrap();
    let join = nodes(&app)
        .into_iter()
        .find(|n| n.role == Some(AccessibilityRole::Button) && n.name == "游戏开黑");
    assert!(join.is_some_and(|j| j.disabled), "no join on the dead link");
    let _ = app.press("role:button[游戏开黑]");
    assert!(
        held(&app),
        "all of it while the window held the call online"
    );

    pipe.cut(false);
    until(&mut app, "the link back", sends);
    app.wait(Duration::from_millis(300)).unwrap();
    assert!(
        in_channel(&app, "大厅") && held(&app),
        "a join on the dead link is not kept"
    );
    assert_eq!(draft(&app).as_deref(), Some("草稿"), "the draft stays");
    app.submit("id:message").unwrap();
    until(&mut app, "the draft delivered", |a| {
        row(a, "草稿").is_some_and(|r| r.ends_with("：草稿"))
    });
    app.right_click(&format!("role:button[{failed}]")).unwrap();
    app.choose_menu_item("重新发送").unwrap();
    until(&mut app, "the failed message delivered", |a| {
        row(a, "路上的话").is_some_and(|r| r.ends_with("：路上的话"))
    });
}
