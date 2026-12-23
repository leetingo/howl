//! What Android's audio focus means for a call. Another app that takes
//! focus for a while, such as a phone call, pauses the call. One that takes
//! it for good, such as a game or a music player, does not: Android never
//! gives that focus back, so the call goes on beside the app, as on iOS.

/// AudioManager's AUDIOFOCUS_REQUEST_GRANTED and AUDIOFOCUS_REQUEST_DELAYED.
const GRANTED: i32 = 1;
const DELAYED: i32 = 2;
/// AudioManager's AUDIOFOCUS_GAIN, AUDIOFOCUS_LOSS and
/// AUDIOFOCUS_LOSS_TRANSIENT.
const GAIN: i32 = 1;
const LOSS: i32 = -1;
const LOSS_TRANSIENT: i32 = -2;

/// The audio focus of one call session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Focus {
    #[default]
    Unasked,
    /// Android said no and will not say more, so the next look asks again.
    Refused,
    Held,
    /// Another app has it for a while. Android says when it is back.
    Waiting,
    /// Another app has it for good. Asking again would stop that app.
    Yielded,
}

impl Focus {
    /// A look of the call: asks for focus if it must, with `ask`, which
    /// gives requestAudioFocus's answer or `None` outside an app. Returns
    /// whether the call has to pause. After a loss for good Android reports
    /// no phone call to the listener any more, so `phone_call` tells.
    pub(crate) fn look(
        &mut self,
        ask: impl FnOnce() -> Option<i32>,
        phone_call: impl FnOnce() -> bool,
    ) -> bool {
        if matches!(self, Focus::Unasked | Focus::Refused) {
            *self = match ask() {
                None => Focus::Unasked,
                Some(GRANTED) => Focus::Held,
                Some(DELAYED) => Focus::Waiting,
                Some(_) => Focus::Refused,
            };
        }
        match self {
            Focus::Unasked | Focus::Held => false,
            Focus::Refused | Focus::Waiting => true,
            Focus::Yielded => phone_call(),
        }
    }

    /// Takes a change that onAudioFocusChange reports. Other changes, such
    /// as a loss that lets the call go on more quietly, mean nothing here.
    pub(crate) fn change(&mut self, change: i32) {
        // A late report to a request given back.
        if matches!(self, Focus::Unasked | Focus::Refused) {
            return;
        }
        match change {
            GAIN => *self = Focus::Held,
            LOSS_TRANSIENT => *self = Focus::Waiting,
            LOSS => *self = Focus::Yielded,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFUSED: i32 = 0;
    const LOSS_CAN_DUCK: i32 = -3;

    /// An Android whose requests get `answer`.
    struct Phone {
        focus: Focus,
        answer: i32,
        asked: u32,
        phone_call: bool,
    }

    impl Phone {
        fn new(answer: i32) -> Self {
            Self {
                focus: Focus::default(),
                answer,
                asked: 0,
                phone_call: false,
            }
        }

        fn paused(&mut self) -> bool {
            let asked = &mut self.asked;
            let answer = self.answer;
            let ask = || {
                *asked += 1;
                Some(answer)
            };
            self.focus.look(ask, || self.phone_call)
        }
    }

    #[test]
    fn a_call_goes_on_beside_an_app_that_takes_focus_for_good() {
        let mut phone = Phone::new(GRANTED);
        assert!(!phone.paused());
        phone.focus.change(LOSS);
        assert!(!phone.paused());
        assert!(!phone.paused());
        assert_eq!(phone.asked, 1, "a second request would stop the other app");
    }

    #[test]
    fn a_loss_for_a_while_pauses_the_call_until_focus_is_back() {
        let mut phone = Phone::new(GRANTED);
        assert!(!phone.paused());
        phone.focus.change(LOSS_CAN_DUCK);
        assert!(!phone.paused());
        phone.focus.change(LOSS_TRANSIENT);
        assert!(phone.paused());
        assert!(phone.paused());
        phone.focus.change(GAIN);
        assert!(!phone.paused());
        assert_eq!(phone.asked, 1);
    }

    #[test]
    fn a_loss_for_good_ends_the_pause_of_one_for_a_while() {
        let mut phone = Phone::new(GRANTED);
        assert!(!phone.paused());
        phone.focus.change(LOSS_TRANSIENT);
        assert!(phone.paused());
        phone.focus.change(LOSS);
        assert!(!phone.paused());
    }

    #[test]
    fn a_phone_call_pauses_a_call_that_lost_focus_for_good() {
        let mut phone = Phone::new(GRANTED);
        assert!(!phone.paused());
        phone.focus.change(LOSS);
        phone.phone_call = true;
        assert!(phone.paused());
        phone.phone_call = false;
        assert!(!phone.paused());
    }

    #[test]
    fn a_call_joined_during_a_phone_call_waits_for_focus() {
        let mut phone = Phone::new(DELAYED);
        assert!(phone.paused());
        assert!(phone.paused());
        assert_eq!(phone.asked, 1);
        phone.focus.change(GAIN);
        assert!(!phone.paused());
    }

    #[test]
    fn a_refused_call_asks_again_at_each_look() {
        let mut phone = Phone::new(REFUSED);
        assert!(phone.paused());
        phone.answer = GRANTED;
        assert!(!phone.paused());
        assert_eq!(phone.asked, 2);
    }

    #[test]
    fn a_new_session_asks_and_ignores_reports_to_the_last_one() {
        let mut phone = Phone::new(GRANTED);
        phone.focus.change(LOSS_TRANSIENT);
        assert!(!phone.paused());
        assert_eq!(phone.asked, 1);
    }
}
