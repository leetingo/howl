//! A first invite stays editable until the user joins.

use crate::support::drive::{named, place, start, until};
use crate::support::server;
use howl_desktop::Invite;
use nsh_core::Checked;

#[test]
fn first_launch_checks_the_form_and_joins_muted_on_enter() {
    crate::support::drives(&[howl_ui::flows::FIRST_LAUNCH]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::first_launch(dirs.path().join("me")));
    app.wait_id("role:button[加入]");
    app.wait_id("role:header[欢迎来到 Howl]");
    for absent in ["id:add", "id:call", "id:key", "id:voice-line"] {
        assert_eq!(app.count(absent), 0, "{absent}");
    }
    let (left, _, width, _) = place(&app, "id:welcome-art");
    assert!(width > 0.0);
    assert!(place(&app, "id:name-row").0 > left + width);
    assert!(app.named("加入").unwrap().disabled);

    app.type_text("id:name", "林舟").unwrap();
    app.submit("id:name").unwrap();
    app.type_text("id:address", &addr.to_string()).unwrap();
    app.wait_id("id:key");
    assert!(!app.named("加入").unwrap().disabled);
    app.type_text("id:key", "abc").unwrap();
    app.wait_id("text:密钥无效");
    assert!(app.named("加入").unwrap().disabled);
    app.clear("id:address").unwrap();
    app.type_text("id:address", "voice.example.org").unwrap();
    assert_eq!(app.screen().input_text("id:key").unwrap(), Some(""));

    let invite = Invite {
        addr: addr.to_string(),
        key,
        token: Some(crate::support::invite(addr)),
        channel: Some("大厅".into()),
    };
    app.set_clipboard(Some(invite.link()));
    app.press("id:paste").unwrap();
    app.wait_id("text:语音频道 · 大厅");
    assert_eq!(
        app.screen().input_text("id:address").unwrap(),
        Some(addr.to_string().as_str())
    );
    app.type_text("id:address", "").unwrap();
    assert_eq!(
        app.screen().input_text("id:address").unwrap(),
        Some(invite.link().as_str())
    );
    assert_eq!(app.count("id:key"), 0);
    app.clear("id:name").unwrap();
    app.type_text("id:name", &"长".repeat(33)).unwrap();
    app.wait_id("text:名字不可用");
    assert!(app.named("加入").unwrap().disabled);
    assert_eq!(app.count("id:add"), 0);
    app.clear("id:name").unwrap();
    assert!(app.named("名字不可用").is_none());
    app.type_text("id:name", "林舟").unwrap();
    app.press("role:switch[加入时闭麦]").unwrap();
    until(&mut app, "muted before joining", |a| {
        named(a, "加入时闭麦").is_some_and(|n| n.checked == Some(Checked::True))
    });
    app.submit("id:address").unwrap();
    until(&mut app, "in the room with the microphone muted", |a| {
        named(a, "大厅").is_some() && named(a, "取消闭麦").is_some()
    });
    assert_eq!(app.count("id:welcome"), 0);
    assert_eq!(app.count("id:add"), 1);
}
