//! Platforms without global input: phones, where the call view holds the
//! talk button instead, and Linux.

use std::sync::Arc;

use super::{Access, Shared, Trigger};

pub(super) struct Backend;

impl Backend {
    pub(super) fn start(shared: Arc<Shared>) -> Self {
        shared.access(Access::Unsupported);
        Self
    }

    pub(super) fn request_access(&self) {}

    pub(super) fn changed(&self) {}
}

#[allow(dead_code, reason = "a simulated trigger answers for itself")]
pub(super) fn sees(_: Trigger) -> bool {
    false
}
