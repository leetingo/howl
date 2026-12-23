//! A link drops before the server confirms a message: the message, faded
//! while on its way, shows 未发送, and its menu, from a press or the
//! keyboard, sends it again or drops it; offline it cannot send it again.

use std::time::{Duration, Instant};

use crate::support::drive::{named, nodes, opacity, open_chat, start, until};
use crate::support::pictures::png;
use crate::support::{Pipe, stoppable_server};
use howl_ui::strings;
use nsh_core::{PasteEvent, PastedFile};

fn rows(app: &nsh_testing::Headless, text: &str) -> Vec<String> {
    nodes(app)
        .into_iter()
        .map(|n| n.name)
        .filter(|n| n.contains(text))
        .collect()
}

#[test]
fn a_message_the_server_never_confirmed_can_be_sent_again_or_dropped() {
    let (addr, key, stop) = stoppable_server();
    let pipe = Pipe::to(addr);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        pipe.addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    open_chat(&mut app);
    until(&mut app, "the room", |a| named(a, "离开语音").is_some());

    let fail = |app: &mut nsh_testing::Headless, text: &str| {
        pipe.hold();
        app.type_text("id:message", text).unwrap();
        app.submit("id:message").unwrap();
        until(app, "the message on its way", |a| {
            rows(a, text).iter().any(|r| r.ends_with("，发送中"))
        });
        let row = format!("label:{} >> id:body", rows(app, text).remove(0));
        let sending = opacity(app, &row);
        let (links, cut) = (pipe.accepted(), Instant::now());
        pipe.cut(false);
        until(app, "the message failed", |a| {
            rows(a, text).iter().any(|r| r.ends_with("，未发送"))
        });
        // A drop shows only after its grace: online past it, the link is
        // back.
        until(app, "the room again", |a| {
            pipe.accepted() > links
                && cut.elapsed() > Duration::from_millis(1200)
                && named(a, "已连接，大厅 / 杭州").is_some()
        });
        let row = format!("label:{} >> id:body", rows(app, text).remove(0));
        assert!(sending < opacity(app, &row), "faded while on its way");
    };

    // From the field, Shift+Tab reaches the failed message, the one
    // message that is a stop, and Return opens its menu.
    fail(&mut app, "第一条");
    app.clear("id:message").unwrap();
    app.press_key("shift+tab").unwrap();
    app.press_key("return").unwrap();
    let menu = app.menu().expect("the failed message's menu");
    let items: Vec<_> = menu.iter().map(|e| e.label.as_str()).collect();
    assert_eq!(items, ["复制", "重新发送", "删除"]);
    app.choose_menu_item("重新发送").unwrap();
    until(&mut app, "the message sent", |a| {
        rows(a, "第一条").iter().any(|r| !r.contains("，"))
    });
    assert_eq!(rows(&app, "第一条").len(), 1, "sent again, not twice");
    // A sent message's menu copies its words, and answers or recalls it.
    let row = rows(&app, "第一条").remove(0);
    app.right_click(&format!("label:{row}")).unwrap();
    let menu = app.menu().expect("the sent message's menu");
    let items: Vec<_> = menu.iter().map(|e| e.label.as_str()).collect();
    assert_eq!(items, ["回复", "复制", "撤回"]);
    app.choose_menu_item("复制").unwrap();
    assert_eq!(app.screen().clipboard().unwrap(), "第一条");

    fail(&mut app, "第二条");
    let row = rows(&app, "第二条").remove(0);
    app.press(&format!("role:button[{row}]")).unwrap();
    app.choose_menu_item("删除").unwrap();
    until(&mut app, "the message gone", |a| {
        rows(a, "第二条").is_empty()
    });

    // A failed picture says so, and its press opens the same menu.
    pipe.hold();
    let mut paste = PasteEvent::new("");
    paste.files.push(PastedFile::image(png(64, 48)));
    app.paste("id:message", &paste).unwrap();
    until(&mut app, "the picture on its way", |a| {
        rows(a, "：图片").iter().any(|r| r.ends_with("，发送中"))
    });
    let (links, cut) = (pipe.accepted(), Instant::now());
    pipe.cut(false);
    until(&mut app, "the picture failed", |a| {
        rows(a, "：图片").iter().any(|r| r.ends_with("，未发送"))
    });
    until(&mut app, "the room again", |a| {
        pipe.accepted() > links
            && cut.elapsed() > Duration::from_millis(1200)
            && named(a, "已连接，大厅 / 杭州").is_some()
    });
    assert!(
        named(&app, strings::IMAGE_EXPIRED.get()).is_none(),
        "not expired"
    );
    app.press("id:picture").unwrap();
    let menu = app.menu().expect("the failed picture's menu");
    let items: Vec<_> = menu.iter().map(|e| e.label.as_str()).collect();
    assert_eq!(items, ["重新发送", "删除"]);
    app.choose_menu_item("删除").unwrap();
    until(&mut app, "the picture gone", |a| {
        rows(a, "：图片").is_empty()
    });

    // The server is gone: the menu, opened by a right-click as on rows, cannot send it again.
    pipe.hold();
    app.type_text("id:message", "第三条").unwrap();
    app.submit("id:message").unwrap();
    until(&mut app, "the message on its way", |a| {
        rows(a, "第三条").iter().any(|r| r.ends_with("，发送中"))
    });
    drop(stop);
    pipe.cut(false);
    until(&mut app, "the message failed offline", |a| {
        rows(a, "第三条").iter().any(|r| r.ends_with("，未发送")) && named(a, "立即重试").is_some()
    });
    let row = rows(&app, "第三条").remove(0);
    app.right_click(&format!("role:button[{row}]")).unwrap();
    let menu = app.menu().expect("the menu");
    let resend = menu.iter().find(|e| e.label == "重新发送").unwrap();
    assert!(resend.disabled, "offline");
    app.close_menu().unwrap();
}
