//! The user's answer on the microphone, which only the phones tell.

use std::mem;

use crate::DeviceEvent;

/// What a Duplex last reported of the microphone. It starts allowed, so
/// only a change is reported, and an answer the system cannot give
/// changes nothing.
#[derive(Default)]
pub(crate) struct Permission {
    denied: bool,
}

impl Permission {
    /// The event that reports `allowed`, if it changed.
    pub(crate) fn report(&mut self, allowed: Option<bool>) -> Option<DeviceEvent> {
        let allowed = allowed?;
        (mem::replace(&mut self.denied, !allowed) == allowed)
            .then_some(DeviceEvent::Microphone { allowed })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_change_of_the_answer_is_reported() {
        let mut permission = Permission::default();
        let mic = |allowed| Some(DeviceEvent::Microphone { allowed });
        assert_eq!(permission.report(Some(true)), None, "it starts allowed");
        assert_eq!(permission.report(Some(false)), mic(false));
        assert_eq!(permission.report(Some(false)), None);
        assert_eq!(permission.report(None), None, "no answer keeps it");
        assert_eq!(permission.report(Some(true)), mic(true));
        assert_eq!(permission.report(None), None);
    }
}
