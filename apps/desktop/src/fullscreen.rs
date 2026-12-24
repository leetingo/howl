//! 全屏 of the watched share: its picture covers the window that holds it,
//! the main one or the share's own, in the system's full screen.

use nsh_core::desktop::WindowMode;
use nsh_core::element::desktop::WindowRef;
use nsh_core::prelude::*;

#[derive(Clone, Default, PartialEq)]
enum Mode {
    #[default]
    Off,
    /// The picture covers `window`, which goes back to the mode it had
    /// `before`: one in full screen by itself stays there.
    On {
        window: WindowRef,
        before: WindowMode,
    },
    /// The picture is back in its place, and `window` still leaves the
    /// system's full screen, which macOS animates. A mode read now is not
    /// the user's, so 全屏 waits for the end.
    Leaving { window: WindowRef },
}

#[derive(Clone, Copy)]
pub struct FullScreen(Signal<Mode>);

impl FullScreen {
    pub fn new() -> Self {
        Self(signal(Mode::Off))
    }

    /// The picture covers the window that holds it.
    pub fn on(self) -> bool {
        self.0.with(|m| matches!(m, Mode::On { .. }))
    }

    /// 全屏 and 退出全屏, for the picture in `window`.
    pub fn toggle(self, window: &WindowRef) {
        match self.0.get_untracked() {
            Mode::Off => {
                let before = untracked(|| window.state()).map_or(WindowMode::Normal, |s| s.mode);
                self.0.set(Mode::On {
                    window: window.clone(),
                    before,
                });
                window.set_mode(WindowMode::FullScreen);
            }
            Mode::On { .. } => self.leave(),
            Mode::Leaving { .. } => {}
        }
    }

    /// Also called as the picture leaves its window: one that closes on
    /// its way out of full screen never says that it left.
    pub fn leave(self) {
        let (window, stays) = match self.0.get_untracked() {
            Mode::Off => return,
            Mode::On { window, before } => {
                window.set_mode(before);
                (window, before == WindowMode::FullScreen)
            }
            Mode::Leaving { window } => (window, false),
        };
        let leaves = !stays && untracked(|| in_full_screen(&window));
        self.0.set(if leaves {
            Mode::Leaving { window }
        } else {
            Mode::Off
        });
    }

    /// Ends 全屏 as its window leaves the system's full screen, by the
    /// system's own control too, while the current owner lives, and with
    /// that owner.
    pub fn follow(self) {
        let entered = stored(false);
        effect(move || {
            let (window, on) = match self.0.get() {
                Mode::Off => {
                    entered.replace(false);
                    return;
                }
                Mode::On { window, .. } => (window, true),
                Mode::Leaving { window } => (window, false),
            };
            // Its state says so only once the system let it in.
            let now = in_full_screen(&window);
            let was = entered.replace(now);
            if !now && (was || !on) {
                self.0.set(Mode::Off);
            }
        });
        cleanup(move || self.0.set(Mode::Off));
    }
}

fn in_full_screen(window: &WindowRef) -> bool {
    window
        .state()
        .is_some_and(|s| s.mode == WindowMode::FullScreen)
}
