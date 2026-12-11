//! The dock before a call: it shows the name as the user types it on the
//! card, and 名字 before there is one; with no call there is no call bar
//! and no voice line, and the dock's name opens the settings. The card's
//! fields and 加入 are one width.

use crate::support::drive::{place, start, until};

#[test]
fn the_dock_shows_the_name_as_it_is_typed_on_the_card() {
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::first_launch(dirs.path().join("me")));
    app.wait_id("id:name");
    let shown = |a: &nsh_testing::Headless, name: &str| {
        a.screen()
            .layout(&format!("id:own >> role:button[{name}，设置]"))
            .is_ok_and(|l| l.is_some())
    };
    until(&mut app, "名字 on the dock", |a| shown(a, "名字"));
    assert!(app.screen().layout("id:call").unwrap().is_none());
    assert!(app.screen().layout("id:mic").unwrap().is_none());
    assert!(app.screen().layout("id:voice-line").unwrap().is_none());

    app.type_text("id:name", " 林舟").unwrap();
    until(&mut app, "the typed name on the dock", |a| shown(a, "林舟"));
    // The initial on the dock's avatar; the card shows the server's mark.
    assert_eq!(app.screen().count("text:林").unwrap(), 1);

    let width = |at: &str| place(&app, at).2;
    for at in ["id:address", "id:key", "id:join"] {
        assert_eq!(width(at), width("id:name"), "{at} as wide as the name");
    }

    app.press("id:settings").unwrap();
    app.wait_id("role:tab[语音]");
}
