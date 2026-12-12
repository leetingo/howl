//! The welcome page offers settings before a call.

use crate::support::drive::{place, start, until};

#[test]
fn the_settings_avatar_follows_the_name_on_the_welcome_page() {
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::first_launch(dirs.path().join("me")));
    app.wait_id("id:name");
    let shown = |a: &nsh_testing::Headless, name: &str| {
        a.screen()
            .layout(&format!("id:own >> role:button[{name}，设置]"))
            .is_ok_and(|l| l.is_some())
    };
    until(&mut app, "名字 on the avatar", |a| shown(a, "名字"));
    assert!(app.screen().layout("id:call").unwrap().is_none());
    assert!(app.screen().layout("id:mic").unwrap().is_none());
    assert!(app.screen().layout("id:voice-line").unwrap().is_none());

    app.type_text("id:name", " 林舟").unwrap();
    until(&mut app, "the typed name on the avatar", |a| {
        shown(a, "林舟")
    });
    assert_eq!(app.screen().count("text:林").unwrap(), 1);

    assert_eq!(app.count("id:key-row"), 0);
    app.type_text("id:address", "voice.example.org").unwrap();
    let width = |at: &str| place(&app, at).2;
    for at in ["id:address-row", "id:key-row", "id:join"] {
        assert_eq!(width(at), width("id:name-row"), "{at} as wide as the name");
    }

    app.press("id:settings").unwrap();
    app.wait_id("role:tab[语音]");
}
