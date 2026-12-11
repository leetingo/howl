//! The main window's views stack by their layers (`layer.rs`) on macOS
//! and on Windows: the rail and the card, then the dock, then the
//! picture viewer.

use crate::support::drive::{open_chat, sends, start_on, until};
use crate::support::pictures::{pictures, png};
use howl_ui::strings;
use nsh_core::PasteEvent;
use nsh_core::PastedFile;
use nsh_core::platform::Os;
use nsh_testing::Headless;

/// The `testID`s of the window's views, bottom to top; the card's, which
/// macOS insets in a view with none, as `card`.
fn stacked(app: &Headless) -> Vec<String> {
    let nodes = app.screen().layout_nodes();
    let rail = nodes
        .iter()
        .find(|n| n.test_id.as_deref() == Some("rail"))
        .expect("the rail");
    nodes
        .iter()
        .filter(|n| n.parent == rail.parent)
        .map(|n| n.test_id.as_deref().unwrap_or("card").to_owned())
        .collect()
}

#[test]
fn the_windows_views_stack_by_their_layers() {
    for os in [Os::MacOs, Os::Windows] {
        let (addr, key) = crate::support::server();
        let dirs = tempfile::tempdir().unwrap();
        let mut app = start_on(
            os,
            crate::support::config(
                dirs.path().join("me"),
                addr,
                key,
                Some(crate::support::invite(addr)),
            ),
        );
        open_chat(&mut app);
        until(&mut app, "online", sends);
        assert_eq!(stacked(&app), ["rail", "card", "own"], "{os:?}");

        let mut paste = PasteEvent::new("");
        paste.files.push(PastedFile::image(png(64, 64)));
        app.paste("id:message", &paste).unwrap();
        until(&mut app, "the picture", |a| pictures(a) == 1);
        app.press(&format!("role:button[{}] >> nth=0", strings::OPEN_IMAGE))
            .unwrap();
        app.wait_id("id:viewer");
        assert_eq!(
            stacked(&app),
            ["rail", "card", "own", "viewer"],
            "{os:?}: the viewer over all"
        );
    }
}
