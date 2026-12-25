//! Hosts without global input, as a Linux build machine: a listener that
//! hears nothing, for a keyboard and mouse as Windows reads them.

use super::{Trigger, raw};

pub(super) use super::none::Backend;

pub(super) fn sees(trigger: Trigger) -> bool {
    match trigger {
        Trigger::Key(key) => raw::sees(key),
        Trigger::Button(_) => true,
    }
}
