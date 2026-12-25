//! The welcome page offers the bell and the gear before a call.

use crate::support::drive::{named, place, start};

#[test]
fn the_welcome_page_has_the_docks_keys() {
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(crate::support::first_launch(dirs.path().join("me")));
    app.wait_id("id:name");
    for absent in ["id:call", "id:mic", "id:dock-call", "id:dock-avatar"] {
        assert_eq!(app.count(absent), 0, "{absent}");
    }
    let (bell, gear) = (
        place(&app, "id:own >> id:bell"),
        place(&app, "id:own >> id:settings"),
    );
    assert_eq!((bell.2, bell.3), (gear.2, gear.3), "keys of one size");
    assert!(named(&app, "通知").is_some() && named(&app, "设置").is_some());

    app.type_text("id:name", " 林舟").unwrap();
    assert_eq!(app.count("id:key-row"), 0);
    app.type_text("id:address", "voice.example.org").unwrap();
    let width = |at: &str| place(&app, at).2;
    for at in ["id:address-row", "id:key-row", "id:join"] {
        assert_eq!(width(at), width("id:name-row"), "{at} as wide as the name");
    }

    app.press("id:settings").unwrap();
    app.wait_id("role:tab[语音]");
}
