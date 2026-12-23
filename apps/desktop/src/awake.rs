//! Keeps the display on while the user watches a share: a watch takes no
//! input, so the system would dim the display and turn it off.

use std::any::Any;
use std::cell::RefCell;
use std::sync::OnceLock;

use nsh_core::prelude::*;

static HOLD: OnceLock<fn() -> Box<dyn Any>> = OnceLock::new();

/// The platform entry calls it before the app runs: `hold` keeps the
/// display on until what it returns is dropped, on the same thread. More
/// than one may be held at once. Without it the display sleeps as usual.
pub fn use_display_hold(hold: fn() -> Box<dyn Any>) {
    let _ = HOLD.set(hold);
}

/// Keeps the display on while the calling view is mounted and `needed`
/// holds.
pub fn hold_display(needed: impl Fn() -> bool + 'static) {
    let Some(&hold) = HOLD.get() else {
        return;
    };
    let needed = computed(needed);
    let held = RefCell::new(None);
    effect(move || {
        held.replace(needed.get().then(hold));
    });
}
