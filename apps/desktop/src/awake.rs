//! Keeps the display on while the user watches a share: a watch takes no
//! input, so the system would dim the display and turn it off.

use std::cell::RefCell;

use nsh_core::prelude::*;

use crate::host::host;

/// Keeps the display on while the calling view is mounted and `needed`
/// holds.
pub fn hold_display(needed: impl Fn() -> bool + 'static) {
    let Some(hold) = host().hold_display else {
        return;
    };
    let needed = computed(needed);
    let held = RefCell::new(None);
    effect(move || {
        held.replace(needed.get().then(hold));
    });
}
