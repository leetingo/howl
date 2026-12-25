//! Every window the main one opens over itself: each has a least size,
//! where all of its controls still show.

use crate::support::drive::{Driver, engine, least_window, named, place, speak, until};
use crate::support::members_only_server_with;
use howl_client::harness::FakeVideo;
use howl_client::{ShareSource, Shareable};
use nsh_core::Command;
use nsh_core::desktop::{DesktopCommand, WindowKind};
use nsh_core::platform::Os;

#[test]
fn every_dialog_has_a_least_size_that_holds_its_controls() {
    let (addr, key, admin, _) = members_only_server_with(1);
    let dirs = tempfile::tempdir().unwrap();
    let video = FakeVideo::listing(vec![Shareable {
        source: ShareSource::Screen(2),
        app: String::new(),
        title: String::new(),
        width: 2560,
        height: 1440,
        main: true,
    }]);
    let config = howl_desktop::Config {
        video: Some(std::sync::Arc::new(video)),
        ..crate::support::config(dirs.path().join("me"), addr, key, Some(admin))
    };
    // Windows has the app's own picker, and English the longer words.
    let mut engine = engine(Os::Windows, config);
    speak(&mut engine, "en-US");
    let mut app = Driver::launch(engine);
    until(&mut app, "the room", |a| {
        named(a, "Share screen").is_some_and(|n| !n.disabled)
    });
    app.press("id:settings").unwrap();
    app.press("id:server").unwrap();
    app.choose_menu_item("Server settings…").unwrap();
    app.press("id:server").unwrap();
    app.choose_menu_item("Invite links…").unwrap();
    app.wait_id("id:invite-row >> nth=0");
    holds(
        &mut app,
        "invites",
        &["id:invite-row >> nth=0 >> role:button[Revoke]"],
    );
    app.press("id:share").unwrap();
    app.press("id:start-share").unwrap();
    app.wait_id("id:share-picker");
    holds(
        &mut app,
        "share-picker",
        &[
            "id:share-picker >> role:radio >> nth=0",
            "id:share-picker >> role:radio >> nth=2",
            "id:share-picker >> role:button[Cancel]",
            "id:share-picker >> role:button[Share]",
        ],
    );

    let mut dialogs = Vec::new();
    for (_, command) in app.screen().commands() {
        if let Command::Desktop(d) = command
            && let DesktopCommand::OpenWindow(o) = &**d
            && o.options.kind == WindowKind::Dialog
        {
            dialogs.push(o.options.id.to_string());
        }
    }
    dialogs.sort();
    assert_eq!(
        dialogs,
        ["invites", "server-settings", "settings", "share-picker"]
    );
    for id in &dialogs {
        assert!(least_window(&app, id).is_some(), "{id} has no least size");
    }
}

/// The window `id`, in front, shows each of `controls` whole at its least
/// size. The settings windows' own tests measure theirs.
fn holds(app: &mut Driver, id: &str, controls: &[&str]) {
    let least = least_window(app, id).expect("a least size");
    app.set_viewport(least).unwrap();
    app.settle();
    for control in controls {
        let (x, y, w, h) = place(app, control);
        let inside = x >= 0.0 && x + w <= least.width.0 && y >= 0.0 && y + h <= least.height.0;
        assert!(inside, "{control} at {x}, {y}, {w} × {h}");
    }
}
