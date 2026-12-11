//! Push to talk: the talk key's name, what the 按键说话 rows show, and the
//! line under this user's name.

use howl_client::trigger::{Access, Button, Trigger};
use howl_client::{Settings, Talk, Transmit};

use crate::language::Word;
use crate::strings;

pub const TRANSMITS: [Transmit; 2] = [Transmit::Voice, Transmit::Key];

/// Whether keys go by Apple's names: Option and Command, Return and Delete.
const APPLE_KEYS: bool = cfg!(any(target_os = "macos", target_os = "ios"));

pub fn transmit_label(transmit: Transmit) -> Word {
    match transmit {
        Transmit::Voice => strings::VOICE_ACTIVITY,
        Transmit::Key => strings::PUSH_TO_TALK,
    }
}

/// The name on the key's cap, or the mouse button's.
fn key_name_for(key: Trigger, apple: bool) -> String {
    let usage = match key {
        Trigger::Button(Button::Middle) => return strings::MOUSE_MIDDLE.get().to_owned(),
        Trigger::Button(button) => return strings::mouse_button(button.number()),
        Trigger::Key(key) => key.usage(),
    };
    let pick = |windows: &'static str, mac: &'static str| if apple { mac } else { windows };
    let side = |left: bool, name: &str| strings::side(left, name);
    // HID usages, page 7.
    match usage {
        0x04..=0x1D => char::from(b'A' + (usage - 0x04) as u8).to_string(),
        0x1E..=0x26 => char::from(b'1' + (usage - 0x1E) as u8).to_string(),
        0x27 => "0".into(),
        0x28 => pick("Enter", "Return").into(),
        0x29 => "Esc".into(),
        0x2A => pick("Backspace", "Delete").into(),
        0x2B => "Tab".into(),
        0x2C => "Space".into(),
        0x2D..=0x38 => {
            let marks = ["-", "=", "[", "]", "\\", "#", ";", "'", "`", ",", ".", "/"];
            marks[usize::from(usage - 0x2D)].into()
        }
        0x39 => "Caps Lock".into(),
        0x3A..=0x45 => format!("F{}", usage - 0x3A + 1),
        0x46 => "Print Screen".into(),
        0x47 => "Scroll Lock".into(),
        0x48 => "Pause".into(),
        0x49 => "Insert".into(),
        0x4A => "Home".into(),
        0x4B => "Page Up".into(),
        0x4C => pick("Delete", "Forward Delete").into(),
        0x4D => "End".into(),
        0x4E => "Page Down".into(),
        0x4F => "→".into(),
        0x50 => "←".into(),
        0x51 => "↓".into(),
        0x52 => "↑".into(),
        0x53 => pick("Num Lock", "Clear").into(),
        0x54..=0x63 | 0x67 => {
            let cap = match usage {
                0x54 => "/".into(),
                0x55 => "*".into(),
                0x56 => "-".into(),
                0x57 => "+".into(),
                0x58 => "Enter".into(),
                0x59..=0x61 => char::from(b'1' + (usage - 0x59) as u8).to_string(),
                0x62 => "0".into(),
                0x63 => ".".into(),
                _ => "=".into(),
            };
            strings::keypad(&cap)
        }
        0x65 => "Menu".into(),
        0x68..=0x73 => format!("F{}", usage - 0x68 + 13),
        0xE0 | 0xE4 => side(usage == 0xE0, pick("Ctrl", "Control")),
        0xE1 | 0xE5 => side(usage == 0xE1, "Shift"),
        0xE2 | 0xE6 => side(usage == 0xE2, pick("Alt", "Option")),
        0xE3 | 0xE7 => side(usage == 0xE3, pick("Win", "Command")),
        _ => strings::unnamed_key(usage),
    }
}

/// What the 按键说话 rows of the 语音 settings show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TalkSettings {
    pub transmit: Transmit,
    /// The talk key's row, in the key mode only.
    pub key: Option<KeyRow>,
    /// Why the talk key does not talk now, in the key mode only.
    pub problem: Option<TalkProblem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyRow {
    /// The key's name, 未设置, or what to do while a capture waits.
    pub value: String,
    /// A press of the row ends the capture.
    pub capturing: bool,
    /// A capture can see the next press now; else the row does nothing.
    pub can_bind: bool,
    /// A key is bound and no capture waits: 清除 unbinds it.
    pub can_clear: bool,
    /// The capture waits while secure input hides keys from the listener:
    /// only a modifier or a mouse button binds, and only the window sees
    /// Esc, so the window ends the capture on it.
    pub keys_hidden: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TalkProblem {
    pub line: Word,
    /// The line has a button that asks the system for access.
    pub ask: bool,
}

pub fn talk_settings(settings: Option<&Settings>, talk: &Talk) -> TalkSettings {
    talk_settings_for(settings, talk, APPLE_KEYS)
}

fn talk_settings_for(settings: Option<&Settings>, talk: &Talk, apple: bool) -> TalkSettings {
    let transmit = settings.map_or_else(Transmit::default, |s| s.transmit);
    let bound = settings.and_then(|s| s.talk_key);
    let keys_hidden = talk.capturing && talk.access == Some(Access::KeysHidden);
    let key = (transmit == Transmit::Key).then(|| KeyRow {
        value: match bound {
            _ if keys_hidden => strings::PRESS_A_MODIFIER.get().to_owned(),
            _ if talk.capturing => strings::PRESS_A_KEY.get().to_owned(),
            Some(key) => key_name_for(key, apple),
            None => strings::NO_TALK_KEY.get().to_owned(),
        },
        capturing: talk.capturing,
        can_bind: matches!(talk.access, Some(Access::Ready | Access::KeysHidden)),
        can_clear: bound.is_some() && !talk.capturing,
        keys_hidden,
    });
    TalkSettings {
        transmit,
        key,
        problem: (transmit == Transmit::Key)
            .then(|| problem(bound, talk))
            .flatten(),
    }
}

/// The first reason, in the order the user can act on them: what the
/// system refuses, then the key.
fn problem(key: Option<Trigger>, talk: &Talk) -> Option<TalkProblem> {
    let line = |line| Some(TalkProblem { line, ask: false });
    match talk.access {
        Some(Access::Unsupported) => return line(strings::KEYS_UNSUPPORTED),
        Some(Access::Busy) => return line(strings::KEYS_BUSY),
        Some(Access::Denied) => return line(strings::KEYS_DENIED),
        Some(Access::Undetermined) => {
            return Some(TalkProblem {
                line: strings::KEYS_UNDETERMINED,
                ask: true,
            });
        }
        Some(Access::Failed) => return line(strings::KEYS_FAILED),
        Some(Access::Ready | Access::KeysHidden) | None => {}
    }
    match key {
        _ if talk.capturing && talk.access == Some(Access::KeysHidden) => {
            line(strings::KEYS_HIDDEN_CAPTURE)
        }
        None => line(strings::NEED_TALK_KEY),
        Some(_) if talk.unseen => line(strings::KEY_UNSEEN),
        // Secure input hides keys only: modifiers and buttons still count.
        Some(Trigger::Key(key))
            if talk.access == Some(Access::KeysHidden) && !key.is_modifier() =>
        {
            line(strings::KEYS_HIDDEN)
        }
        Some(_) => None,
    }
}

/// The line under this user's name in a call, in the key mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TalkLine {
    /// Which key talks.
    Hint(String),
    Talking,
    /// The talk key does not talk now; the settings say why.
    Problem(Word),
}

impl TalkLine {
    pub fn text(&self) -> &str {
        match self {
            TalkLine::Hint(hint) => hint,
            TalkLine::Talking => strings::TALKING.get(),
            TalkLine::Problem(line) => line.get(),
        }
    }
}

pub fn talk_line(settings: Option<&Settings>, talk: &Talk) -> Option<TalkLine> {
    talk_line_for(settings, talk, APPLE_KEYS)
}

fn talk_line_for(settings: Option<&Settings>, talk: &Talk, apple: bool) -> Option<TalkLine> {
    let shown = talk_settings_for(settings, talk, apple);
    shown.key.as_ref()?;
    if talk.held {
        return Some(TalkLine::Talking);
    }
    Some(match (shown.problem, settings.and_then(|s| s.talk_key)) {
        (None, Some(key)) => TalkLine::Hint(strings::hold_to_talk(&key_name_for(key, apple))),
        (Some(p), _) if p.line != strings::NEED_TALK_KEY => {
            TalkLine::Problem(strings::KEY_UNAVAILABLE)
        }
        _ => TalkLine::Problem(strings::NEED_TALK_KEY),
    })
}

/// The phone's 按住说话 button shows in the key mode.
pub fn shows_talk_button(settings: Option<&Settings>) -> bool {
    settings.is_some_and(|s| s.transmit == Transmit::Key)
}

#[cfg(test)]
mod tests {
    use howl_client::trigger::Key;

    use super::*;

    const fn key(usage: u16) -> Trigger {
        Trigger::Key(Key::from_usage(usage).unwrap())
    }

    const F13: Trigger = key(0x68);
    const RIGHT_ALT: Trigger = key(0xE6);
    const BACK: Trigger = Trigger::Button(Button::Back);

    fn settings(transmit: Transmit, talk_key: Option<Trigger>) -> Settings {
        Settings {
            transmit,
            talk_key,
            ..crate::fixture::settings()
        }
    }

    fn talk(access: Option<Access>) -> Talk {
        Talk {
            access,
            ..Talk::default()
        }
    }

    #[test]
    fn keys_go_by_the_names_on_their_caps() {
        let names = |key, apple| key_name_for(key, apple);
        let both = |key| (names(key, false), names(key, true));
        assert_eq!(both(RIGHT_ALT), ("右 Alt".into(), "右 Option".into()));
        assert_eq!(both(key(0xE3)), ("左 Win".into(), "左 Command".into()));
        assert_eq!(both(key(0xE0)), ("左 Ctrl".into(), "左 Control".into()));
        assert_eq!(both(key(0x28)), ("Enter".into(), "Return".into()));
        assert_eq!(both(key(0x2A)), ("Backspace".into(), "Delete".into()));
        assert_eq!(names(key(0xE5), false), "右 Shift");
        assert_eq!(names(key(0x04), false), "A");
        assert_eq!(names(key(0x1D), false), "Z");
        assert_eq!(names(key(0x1E), false), "1");
        assert_eq!(names(key(0x27), false), "0");
        assert_eq!(names(key(0x38), false), "/");
        assert_eq!(names(key(0x3A), false), "F1");
        assert_eq!(names(key(0x45), false), "F12");
        assert_eq!(names(F13, false), "F13");
        assert_eq!(names(key(0x73), false), "F24");
        assert_eq!(names(key(0x59), false), "小键盘 1");
        assert_eq!(names(key(0x62), false), "小键盘 0");
        assert_eq!(names(key(0x67), false), "小键盘 =");
        assert_eq!(names(key(0x74), false), "按键 0x74");
        assert_eq!(names(Trigger::Button(Button::Middle), false), "鼠标中键");
        assert_eq!(names(BACK, true), "鼠标 4");
        assert_eq!(names(Trigger::Button(Button::Forward), true), "鼠标 5");
    }

    #[test]
    fn the_voice_mode_shows_no_key_row_and_no_problem() {
        let voice = settings(Transmit::Voice, Some(F13));
        let shown = talk_settings_for(Some(&voice), &talk(None), false);
        assert_eq!((shown.key, shown.problem), (None, None));
        assert_eq!(
            talk_settings_for(None, &talk(None), false).transmit,
            Transmit::Voice
        );
        assert_eq!(talk_line_for(Some(&voice), &talk(None), false), None);
        assert!(!shows_talk_button(Some(&voice)) && !shows_talk_button(None));
        assert!(shows_talk_button(Some(&settings(Transmit::Key, None))));
    }

    /// A capture sees a press only once the listener runs with access:
    /// on macOS, none comes before the user allows Input Monitoring.
    #[test]
    fn the_key_row_binds_only_while_the_listener_sees_keys() {
        let key = settings(Transmit::Key, Some(F13));
        let row = |access| {
            talk_settings_for(Some(&key), &talk(access), false)
                .key
                .unwrap()
        };
        for access in [Some(Access::Ready), Some(Access::KeysHidden)] {
            assert!(row(access).can_bind, "{access:?}");
        }
        for access in [
            None,
            Some(Access::Undetermined),
            Some(Access::Denied),
            Some(Access::Failed),
            Some(Access::Busy),
            Some(Access::Unsupported),
        ] {
            assert!(!row(access).can_bind, "{access:?}");
        }
        assert_eq!(row(Some(Access::Ready)).value, "F13");
        // A bound key clears, whatever the listener sees.
        assert!(row(None).can_clear);
        let none = settings(Transmit::Key, None);
        let shown = talk_settings_for(Some(&none), &talk(Some(Access::Ready)), false);
        let shown = shown.key.unwrap();
        assert_eq!(shown.value, strings::NO_TALK_KEY);
        assert!(!shown.can_clear, "nothing to clear");
        let capturing = Talk {
            capturing: true,
            ..talk(Some(Access::Ready))
        };
        let row = talk_settings_for(Some(&key), &capturing, false)
            .key
            .unwrap();
        assert_eq!(
            (row.value.as_str(), row.capturing, row.can_clear),
            (strings::PRESS_A_KEY.get(), true, false)
        );
    }

    /// While secure input hides keys, a capture asks for what the listener
    /// still sees, says why, and leaves Esc to the window; with keys seen,
    /// or with no capture, nothing changes.
    #[test]
    fn a_capture_under_secure_input_says_why_and_leaves_esc_to_the_window() {
        let capturing = |access| Talk {
            capturing: true,
            ..talk(Some(access))
        };
        for bound in [None, Some(F13), Some(RIGHT_ALT)] {
            let s = settings(Transmit::Key, bound);
            let shown = talk_settings_for(Some(&s), &capturing(Access::KeysHidden), false);
            let row = shown.key.unwrap();
            assert_eq!(
                (row.value.as_str(), row.keys_hidden),
                (strings::PRESS_A_MODIFIER.get(), true),
                "{bound:?}"
            );
            let line = shown.problem.map(|p| p.line);
            assert_eq!(line, Some(strings::KEYS_HIDDEN_CAPTURE), "{bound:?}");
        }
        let s = settings(Transmit::Key, Some(F13));
        let ready = talk_settings_for(Some(&s), &capturing(Access::Ready), false);
        assert_eq!(ready.problem, None);
        assert!(!ready.key.unwrap().keys_hidden);
        let idle = talk_settings_for(Some(&s), &talk(Some(Access::KeysHidden)), false);
        assert_eq!(idle.problem.map(|p| p.line), Some(strings::KEYS_HIDDEN));
        assert!(!idle.key.unwrap().keys_hidden);
    }

    #[test]
    fn the_problem_line_names_the_first_thing_to_fix() {
        let problem = |key, talk: Talk| {
            let s = settings(Transmit::Key, key);
            talk_settings_for(Some(&s), &talk, false).problem
        };
        let line = |key, talk| problem(key, talk).map(|p| p.line);
        let ready = Some(Access::Ready);
        assert_eq!(line(Some(F13), talk(ready)), None);
        assert_eq!(line(Some(F13), talk(None)), None);
        assert_eq!(line(None, talk(ready)), Some(strings::NEED_TALK_KEY));
        let asked = problem(None, talk(Some(Access::Undetermined)));
        assert_eq!(
            asked,
            Some(TalkProblem {
                line: strings::KEYS_UNDETERMINED,
                ask: true
            })
        );
        for (access, expected) in [
            (Access::Unsupported, strings::KEYS_UNSUPPORTED),
            (Access::Busy, strings::KEYS_BUSY),
            (Access::Denied, strings::KEYS_DENIED),
            (Access::Failed, strings::KEYS_FAILED),
        ] {
            let p = problem(None, talk(Some(access))).unwrap();
            assert_eq!((p.line, p.ask), (expected, false), "{access:?}");
        }
        let unseen = Talk {
            unseen: true,
            ..talk(ready)
        };
        assert_eq!(line(Some(key(0x39)), unseen), Some(strings::KEY_UNSEEN));
        let hidden = talk(Some(Access::KeysHidden));
        assert_eq!(line(Some(F13), hidden), Some(strings::KEYS_HIDDEN));
        assert_eq!(
            line(Some(RIGHT_ALT), hidden),
            None,
            "a modifier still counts"
        );
        assert_eq!(line(Some(BACK), hidden), None, "a button still counts");
    }

    #[test]
    fn the_line_under_the_name_says_how_to_talk_or_that_it_cannot() {
        let key = settings(Transmit::Key, Some(RIGHT_ALT));
        let ready = talk(Some(Access::Ready));
        let line =
            |s: &Settings, t: &Talk| talk_line_for(Some(s), t, true).map(|l| l.text().to_owned());
        assert_eq!(line(&key, &ready).as_deref(), Some("按住 右 Option 说话"));
        let held = Talk {
            held: true,
            ..ready
        };
        assert_eq!(line(&key, &held).as_deref(), Some(strings::TALKING.get()));
        let denied = talk(Some(Access::Denied));
        assert_eq!(
            line(&key, &denied).as_deref(),
            Some(strings::KEY_UNAVAILABLE.get())
        );
        let unsupported = talk(Some(Access::Unsupported));
        let none = settings(Transmit::Key, None);
        assert_eq!(
            line(&none, &unsupported).as_deref(),
            Some(strings::KEY_UNAVAILABLE.get())
        );
        assert_eq!(
            line(&none, &ready).as_deref(),
            Some(strings::NEED_TALK_KEY.get())
        );
    }
}
