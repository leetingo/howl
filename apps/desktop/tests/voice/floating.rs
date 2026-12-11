//! The floating controls at the window's foot, the dock, the call bar and
//! the chat's composer, never overlap: at the narrowest window the app
//! asks for, and narrower, as a window maximized or snapped on a small
//! display is, on macOS and on Windows. The call bar stays inside the
//! stage.

use crate::support::drive::{HEIGHT, named, open_chat, place, start_on, until};
use nsh_core::platform::Os;
use nsh_core::prelude::*;

type Frame = (f32, f32, f32, f32);

fn meet(a: Frame, b: Frame) -> bool {
    a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
}

#[test]
fn the_dock_the_call_bar_and_the_composer_never_overlap() {
    let narrowest = howl_ui::theme::SIDEBAR_WIDTH
        + howl_ui::theme::STAGE_MIN
        + howl_ui::theme::CHAT_WIDTH
        + howl_ui::theme::CARD_INSET;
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
        until(&mut app, "the call", |a| named(a, "离开").is_some());
        open_chat(&mut app);
        // 853: about the window in the report, measured on its screenshot.
        for width in [narrowest, 853.0, 720.0] {
            app.set_viewport(size(px(width), px(HEIGHT))).unwrap();
            app.wait(std::time::Duration::from_millis(50)).unwrap();
            let (dock, bar, composer, stage) = (
                place(&app, "id:own"),
                place(&app, "id:call"),
                place(&app, "id:composer"),
                place(&app, "id:stage"),
            );
            let at = format!("{os:?} at {width}");
            assert!(!meet(dock, bar), "{at}: the dock {dock:?}, the bar {bar:?}");
            assert!(
                !meet(bar, composer),
                "{at}: the bar {bar:?}, the composer {composer:?}"
            );
            assert!(
                !meet(dock, composer),
                "{at}: the dock {dock:?}, the composer {composer:?}"
            );
            assert!(
                bar.0 >= stage.0 && bar.0 + bar.2 <= stage.0 + stage.2,
                "{at}: the bar {bar:?} inside the stage {stage:?}"
            );
            assert!(
                composer.0 + composer.2 <= width,
                "{at}: the composer {composer:?} inside the window"
            );
        }
    }
}
