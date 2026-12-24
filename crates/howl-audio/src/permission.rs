//! The user's answer on the microphone.

use std::mem;

use crate::DeviceEvent;

/// What a Duplex last reported of the microphone. It starts allowed, and
/// an answer the system cannot give changes nothing.
#[derive(Default)]
pub(crate) struct Permission {
    denied: bool,
}

impl Permission {
    /// The event that reports `allowed`: when it changed, and a denial also
    /// when `chosen`, as an owner that let the device go and chose again
    /// counts the microphone as allowed.
    pub(crate) fn report(&mut self, allowed: Option<bool>, chosen: bool) -> Option<DeviceEvent> {
        let allowed = allowed?;
        let changed = mem::replace(&mut self.denied, !allowed) == allowed;
        (changed || chosen && !allowed).then_some(DeviceEvent::Microphone { allowed })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_of_the_answer_is_reported_and_a_denial_after_each_choice() {
        let mut permission = Permission::default();
        let mic = |allowed| Some(DeviceEvent::Microphone { allowed });
        let mut look = |allowed| permission.report(allowed, false);
        assert_eq!(look(Some(true)), None, "it starts allowed");
        assert_eq!(look(Some(false)), mic(false));
        assert_eq!(look(Some(false)), None);
        assert_eq!(look(None), None, "no answer keeps it");
        assert_eq!(permission.report(Some(false), true), mic(false), "a choice");
        assert_eq!(permission.report(None, true), None);
        assert_eq!(permission.report(Some(true), false), mic(true));
        assert_eq!(permission.report(Some(true), true), None, "still allowed");
    }
}
