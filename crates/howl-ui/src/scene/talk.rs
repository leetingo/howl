//! The hotkeys: a key's name, what the 按键说话 and hotkey rows show, and
//! what the call bar says of the talk key.

use howl_client::trigger::{Access, Button, Hotkey, Key, Trigger};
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

/// The label of a hotkey's row.
pub fn key_label(hotkey: Hotkey) -> Word {
    match hotkey {
        Hotkey::Talk => strings::TALK_KEY,
        Hotkey::Mute => strings::MUTE_KEY,
        Hotkey::Deafen => strings::DEAFEN_KEY,
    }
}

/// Whether `key` acts as a hotkey now: the talk key does in the key mode
/// only. The listener takes no key from the window in front, so a window
/// that has a use of its own for the key gives that up.
pub fn is_hotkey(settings: Option<&Settings>, key: Key) -> bool {
    settings.is_some_and(|s| match s.keys.hotkey(Trigger::Key(key)) {
        Some(Hotkey::Talk) => s.transmit == Transmit::Key,
        Some(Hotkey::Mute | Hotkey::Deafen) => true,
        None => false,
    })
}

/// What the 按键说话 and hotkey rows of the 语音 settings show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TalkSettings {
    pub transmit: Transmit,
    /// The rows that bind a key, in order: 说话按键 in the key mode only,
    /// then 闭麦快捷键 and 关闭声音快捷键.
    pub keys: Vec<KeyRow>,
    /// Why no key can act or be bound now, or, in the key mode, why the
    /// talk key does not talk.
    pub problem: Option<TalkProblem>,
}

impl TalkSettings {
    pub fn row(&self, hotkey: Hotkey) -> Option<&KeyRow> {
        self.keys.iter().find(|row| row.hotkey == hotkey)
    }

    /// A capture waits while secure input hides keys: only the window
    /// sees Esc, so the window ends the capture on it.
    pub fn keys_hidden(&self) -> bool {
        self.keys.iter().any(|row| row.keys_hidden)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyRow {
    pub hotkey: Hotkey,
    /// The key's name, 未设置, or what to do while a capture waits.
    pub value: String,
    /// A press of the row ends the capture.
    pub capturing: bool,
    /// A press of the row starts a capture: no listener runs yet, or it
    /// sees the next press, or the system has yet to ask for access,
    /// which the capture asks for. Else the row does nothing.
    pub can_bind: bool,
    /// A key is bound and no capture waits: 清除 unbinds it.
    pub can_clear: bool,
    /// The capture waits while secure input hides keys from the listener:
    /// only a modifier or a mouse button binds.
    pub keys_hidden: bool,
    /// Why the bound key does not act now, once the listener has access.
    pub problem: Option<Word>,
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
    let bound = settings.map(|s| s.keys).unwrap_or_default();
    let key_mode = transmit == Transmit::Key;
    let access_problem = access_problem(talk.access);
    let row = |hotkey| {
        let key = bound.get(hotkey);
        let capturing = talk.capturing == Some(hotkey);
        let keys_hidden = capturing && talk.access == Some(Access::KeysHidden);
        KeyRow {
            hotkey,
            value: match key {
                _ if keys_hidden => strings::PRESS_A_MODIFIER.get().to_owned(),
                _ if capturing => strings::PRESS_A_KEY.get().to_owned(),
                Some(key) => key_name_for(key, apple),
                None => strings::NO_KEY.get().to_owned(),
            },
            capturing,
            can_bind: matches!(
                talk.access,
                None | Some(Access::Ready | Access::KeysHidden | Access::Undetermined)
            ),
            can_clear: key.is_some() && !capturing,
            keys_hidden,
            problem: key
                .filter(|_| !capturing && access_problem.is_none())
                .and_then(|key| key_problem(hotkey, key, talk)),
        }
    };
    let keys = (Hotkey::ALL.into_iter())
        .filter(|&h| h != Hotkey::Talk || key_mode)
        .map(row)
        .collect();
    let line = |line| Some(TalkProblem { line, ask: false });
    let problem = match () {
        _ if access_problem.is_some() => access_problem,
        _ if talk.capturing.is_some() && talk.access == Some(Access::KeysHidden) => {
            line(strings::KEYS_HIDDEN_CAPTURE)
        }
        _ if key_mode && bound.get(Hotkey::Talk).is_none() => line(strings::NEED_TALK_KEY),
        _ => None,
    };
    TalkSettings {
        transmit,
        keys,
        problem,
    }
}

/// What the system refuses, which no key can get past.
fn access_problem(access: Option<Access>) -> Option<TalkProblem> {
    let line = |line| Some(TalkProblem { line, ask: false });
    match access {
        Some(Access::Unsupported) => line(strings::KEYS_UNSUPPORTED),
        Some(Access::Busy) => line(strings::KEYS_BUSY),
        Some(Access::Denied) => line(strings::KEYS_DENIED),
        Some(Access::Undetermined) => Some(TalkProblem {
            line: strings::KEYS_UNDETERMINED,
            ask: true,
        }),
        Some(Access::Failed) => line(strings::KEYS_FAILED),
        Some(Access::Ready | Access::KeysHidden) | None => None,
    }
}

fn key_problem(hotkey: Hotkey, key: Trigger, talk: &Talk) -> Option<Word> {
    match key {
        _ if talk.unseen.get(hotkey).is_some() => Some(strings::KEY_UNSEEN),
        // Secure input hides keys only: modifiers and buttons still count.
        Trigger::Key(key) if talk.access == Some(Access::KeysHidden) && !key.is_modifier() => {
            Some(strings::KEYS_HIDDEN)
        }
        _ => None,
    }
}

/// What the call bar says of the talk key, in the key mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TalkLine {
    /// Which key talks: the talk button's label.
    Hint(String),
    /// The talk key does not talk now, a red line; the settings say why.
    Problem(Word),
}

pub fn talk_line(settings: Option<&Settings>, talk: &Talk) -> Option<TalkLine> {
    talk_line_for(settings, talk, APPLE_KEYS)
}

fn talk_line_for(settings: Option<&Settings>, talk: &Talk, apple: bool) -> Option<TalkLine> {
    let shown = talk_settings_for(settings, talk, apple);
    let row = shown.row(Hotkey::Talk)?;
    let bound = settings.and_then(|s| s.keys.get(Hotkey::Talk));
    Some(match (shown.problem, row.problem, bound) {
        (None, None, Some(key)) => TalkLine::Hint(strings::hold_to_talk(&key_name_for(key, apple))),
        (Some(p), ..) if p.line != strings::NEED_TALK_KEY => {
            TalkLine::Problem(strings::KEY_UNAVAILABLE)
        }
        (_, Some(_), _) => TalkLine::Problem(strings::KEY_UNAVAILABLE),
        _ => TalkLine::Problem(strings::NEED_TALK_KEY),
    })
}

/// The phone's 按住说话 button shows in the key mode.
pub fn shows_talk_button(settings: Option<&Settings>) -> bool {
    settings.is_some_and(|s| s.transmit == Transmit::Key)
}

#[cfg(test)]
mod tests {
    use howl_client::trigger::Bindings;

    use super::*;

    const fn key(usage: u16) -> Trigger {
        Trigger::Key(Key::from_usage(usage).unwrap())
    }

    const F13: Trigger = key(0x68);
    const RIGHT_ALT: Trigger = key(0xE6);
    const BACK: Trigger = Trigger::Button(Button::Back);

    fn bound(table: &[(Hotkey, Trigger)]) -> Bindings {
        let mut keys = Bindings::default();
        for &(hotkey, trigger) in table {
            keys.set(hotkey, Some(trigger));
        }
        keys
    }

    fn settings(transmit: Transmit, talk_key: Option<Trigger>) -> Settings {
        let talk: Vec<_> = talk_key.map(|k| (Hotkey::Talk, k)).into_iter().collect();
        Settings {
            transmit,
            keys: bound(&talk),
            ..crate::fixture::settings()
        }
    }

    fn talk_row(shown: &TalkSettings) -> KeyRow {
        shown.row(Hotkey::Talk).cloned().unwrap()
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
    fn the_talk_key_is_a_hotkey_in_the_key_mode_only() {
        let usage = |n| Key::from_usage(n).unwrap();
        let (space, m, f) = (usage(0x2C), usage(0x10), usage(0x09));
        let mut s = settings(Transmit::Key, Some(Trigger::Key(space)));
        s.keys.set(Hotkey::Mute, Some(Trigger::Key(m)));
        let are = |s: &Settings| [space, m, f].map(|k| is_hotkey(Some(s), k));
        assert_eq!(are(&s), [true, true, false]);
        s.transmit = Transmit::Voice;
        assert_eq!(are(&s), [false, true, false]);
        assert!(!is_hotkey(None, space));
    }

    /// The voice mode has no talk key row: the mute and deafen rows stay.
    #[test]
    fn the_voice_mode_shows_no_talk_key_row_and_no_problem() {
        let voice = settings(Transmit::Voice, Some(F13));
        let shown = talk_settings_for(Some(&voice), &talk(None), false);
        let rows: Vec<_> = shown.keys.iter().map(|r| r.hotkey).collect();
        assert_eq!(rows, [Hotkey::Mute, Hotkey::Deafen]);
        assert_eq!(shown.problem, None);
        let key = settings(Transmit::Key, None);
        let shown = talk_settings_for(Some(&key), &talk(None), false);
        let rows: Vec<_> = shown.keys.iter().map(|r| r.hotkey).collect();
        assert_eq!(rows, Hotkey::ALL);
        assert_eq!(
            talk_settings_for(None, &talk(None), false).transmit,
            Transmit::Voice
        );
        assert_eq!(talk_line_for(Some(&voice), &talk(None), false), None);
        assert!(!shows_talk_button(Some(&voice)) && !shows_talk_button(None));
        assert!(shows_talk_button(Some(&settings(Transmit::Key, None))));
    }

    /// A press of a row starts a capture unless the listener cannot see
    /// keys for good: before the listener runs, a press starts it, and
    /// before the user answered on macOS, the capture asks.
    #[test]
    fn a_key_row_binds_unless_the_system_refuses() {
        let key = settings(Transmit::Key, Some(F13));
        let row = |access| talk_row(&talk_settings_for(Some(&key), &talk(access), false));
        for access in [
            None,
            Some(Access::Ready),
            Some(Access::KeysHidden),
            Some(Access::Undetermined),
        ] {
            assert!(row(access).can_bind, "{access:?}");
        }
        for access in [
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
        let shown = talk_row(&shown);
        assert_eq!(shown.value, strings::NO_KEY);
        assert!(!shown.can_clear, "nothing to clear");
        let capturing = Talk {
            capturing: Some(Hotkey::Talk),
            ..talk(Some(Access::Ready))
        };
        let row = talk_row(&talk_settings_for(Some(&key), &capturing, false));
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
            capturing: Some(Hotkey::Talk),
            ..talk(Some(access))
        };
        for bound in [None, Some(F13), Some(RIGHT_ALT)] {
            let s = settings(Transmit::Key, bound);
            let shown = talk_settings_for(Some(&s), &capturing(Access::KeysHidden), false);
            assert!(shown.keys_hidden());
            let row = talk_row(&shown);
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
        assert!(!ready.keys_hidden());
        let idle = talk_settings_for(Some(&s), &talk(Some(Access::KeysHidden)), false);
        assert_eq!(idle.problem, None);
        assert_eq!(talk_row(&idle).problem, Some(strings::KEYS_HIDDEN));
        assert!(!idle.keys_hidden());
    }

    /// The section's line names what the system refuses, then a missing
    /// talk key; once the system lets the listener see keys, a row says
    /// why its own key does not act.
    #[test]
    fn the_problem_line_names_the_first_thing_to_fix() {
        let problem = |key, talk: Talk| {
            let s = settings(Transmit::Key, key);
            let shown = talk_settings_for(Some(&s), &talk, false);
            (shown.problem).or(talk_row(&shown)
                .problem
                .map(|line| TalkProblem { line, ask: false }))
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
        let caps_lock = key(0x39);
        let unseen = Talk {
            unseen: bound(&[(Hotkey::Talk, caps_lock)]),
            ..talk(ready)
        };
        assert_eq!(line(Some(caps_lock), unseen), Some(strings::KEY_UNSEEN));
        let denied = Talk {
            access: Some(Access::Denied),
            ..unseen
        };
        assert_eq!(line(Some(caps_lock), denied), Some(strings::KEYS_DENIED));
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
    fn the_call_bar_says_how_to_talk_or_that_the_key_cannot() {
        let key = settings(Transmit::Key, Some(RIGHT_ALT));
        let line = |s: &Settings, t: &Talk| talk_line_for(Some(s), t, true);
        let hint = Some(TalkLine::Hint("按住 右 Option 说话".into()));
        let problem = |line| Some(TalkLine::Problem(line));
        let ready = talk(Some(Access::Ready));
        assert_eq!(line(&key, &ready), hint);
        // The talk button works with no key, and changes no line.
        for held in [false, true] {
            let denied = Talk {
                held,
                ..talk(Some(Access::Denied))
            };
            assert_eq!(line(&key, &denied), problem(strings::KEY_UNAVAILABLE));
        }
        let unsupported = talk(Some(Access::Unsupported));
        let none = settings(Transmit::Key, None);
        assert_eq!(line(&none, &unsupported), problem(strings::KEY_UNAVAILABLE));
        assert_eq!(line(&none, &ready), problem(strings::NEED_TALK_KEY));
    }

    /// The mute and deafen rows bind as the talk key's does, each shows
    /// its own key and capture, and a key one of them cannot use says so
    /// on that row only.
    #[test]
    fn the_mute_and_deafen_rows_show_their_own_keys() {
        let s = Settings {
            keys: bound(&[(Hotkey::Mute, F13), (Hotkey::Deafen, BACK)]),
            ..settings(Transmit::Voice, None)
        };
        let rows = |talk: &Talk| talk_settings_for(Some(&s), talk, false).keys;
        let values =
            |talk: &Talk| -> Vec<String> { rows(talk).into_iter().map(|r| r.value).collect() };
        assert_eq!(values(&talk(Some(Access::Ready))), ["F13", "鼠标 4"]);
        let capturing = Talk {
            capturing: Some(Hotkey::Deafen),
            ..talk(Some(Access::Ready))
        };
        assert_eq!(values(&capturing), ["F13", strings::PRESS_A_KEY.get()]);
        let clear: Vec<_> = rows(&capturing).iter().map(|r| r.can_clear).collect();
        assert_eq!(clear, [true, false]);
        let hidden = talk(Some(Access::KeysHidden));
        let problems: Vec<_> = rows(&hidden).iter().map(|r| r.problem).collect();
        assert_eq!(
            problems,
            [Some(strings::KEYS_HIDDEN), None],
            "a button still counts"
        );
        let denied = talk_settings_for(Some(&s), &talk(Some(Access::Denied)), false);
        assert_eq!(denied.problem.map(|p| p.line), Some(strings::KEYS_DENIED));
        assert!(
            denied
                .keys
                .iter()
                .all(|r| !r.can_bind && r.problem.is_none())
        );
        assert_eq!(key_label(Hotkey::Mute), strings::MUTE_KEY);
        assert_eq!(key_label(Hotkey::Deafen), strings::DEAFEN_KEY);
    }
}
