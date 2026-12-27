//! Windows raw input records as triggers. Plain data, apart from the
//! Windows backend, so that every host's tests check it.

use super::{Button, Key};

/// `RAWKEYBOARD::Flags`.
const BREAK: u16 = 0x01;
const E0: u16 = 0x02;
const E1: u16 = 0x04;
/// `RAWKEYBOARD::VKey` of the extra records in an escaped sequence, such
/// as the second half of Pause.
const FAKE: u16 = 0xFF;

/// Scan code set 1 without a prefix, as HID usages.
const PLAIN: &[(u16, u16)] = &[
    (0x01, 0x29), // Escape
    (0x02, 0x1E), // 1
    (0x03, 0x1F), // 2
    (0x04, 0x20), // 3
    (0x05, 0x21), // 4
    (0x06, 0x22), // 5
    (0x07, 0x23), // 6
    (0x08, 0x24), // 7
    (0x09, 0x25), // 8
    (0x0A, 0x26), // 9
    (0x0B, 0x27), // 0
    (0x0C, 0x2D), // -
    (0x0D, 0x2E), // =
    (0x0E, 0x2A), // Backspace
    (0x0F, 0x2B), // Tab
    (0x10, 0x14), // Q
    (0x11, 0x1A), // W
    (0x12, 0x08), // E
    (0x13, 0x15), // R
    (0x14, 0x17), // T
    (0x15, 0x1C), // Y
    (0x16, 0x18), // U
    (0x17, 0x0C), // I
    (0x18, 0x12), // O
    (0x19, 0x13), // P
    (0x1A, 0x2F), // [
    (0x1B, 0x30), // ]
    (0x1C, 0x28), // Enter
    (0x1D, 0xE0), // Left Ctrl
    (0x1E, 0x04), // A
    (0x1F, 0x16), // S
    (0x20, 0x07), // D
    (0x21, 0x09), // F
    (0x22, 0x0A), // G
    (0x23, 0x0B), // H
    (0x24, 0x0D), // J
    (0x25, 0x0E), // K
    (0x26, 0x0F), // L
    (0x27, 0x33), // ;
    (0x28, 0x34), // '
    (0x29, 0x35), // `
    (0x2A, 0xE1), // Left Shift
    (0x2B, 0x31), // \
    (0x2C, 0x1D), // Z
    (0x2D, 0x1B), // X
    (0x2E, 0x06), // C
    (0x2F, 0x19), // V
    (0x30, 0x05), // B
    (0x31, 0x11), // N
    (0x32, 0x10), // M
    (0x33, 0x36), // ,
    (0x34, 0x37), // .
    (0x35, 0x38), // /
    (0x36, 0xE5), // Right Shift
    (0x37, 0x55), // keypad *
    (0x38, 0xE2), // Left Alt
    (0x39, 0x2C), // Space
    (0x3A, 0x39), // Caps Lock
    (0x3B, 0x3A), // F1
    (0x3C, 0x3B), // F2
    (0x3D, 0x3C), // F3
    (0x3E, 0x3D), // F4
    (0x3F, 0x3E), // F5
    (0x40, 0x3F), // F6
    (0x41, 0x40), // F7
    (0x42, 0x41), // F8
    (0x43, 0x42), // F9
    (0x44, 0x43), // F10
    (0x45, 0x53), // Num Lock
    (0x46, 0x47), // Scroll Lock
    (0x47, 0x5F), // keypad 7
    (0x48, 0x60), // keypad 8
    (0x49, 0x61), // keypad 9
    (0x4A, 0x56), // keypad -
    (0x4B, 0x5C), // keypad 4
    (0x4C, 0x5D), // keypad 5
    (0x4D, 0x5E), // keypad 6
    (0x4E, 0x57), // keypad +
    (0x4F, 0x59), // keypad 1
    (0x50, 0x5A), // keypad 2
    (0x51, 0x5B), // keypad 3
    (0x52, 0x62), // keypad 0
    (0x53, 0x63), // keypad .
    (0x56, 0x64), // the key beside Left Shift on ISO keyboards
    (0x57, 0x44), // F11
    (0x58, 0x45), // F12
    (0x59, 0x67), // keypad =
    (0x64, 0x68), // F13
    (0x65, 0x69), // F14
    (0x66, 0x6A), // F15
    (0x67, 0x6B), // F16
    (0x68, 0x6C), // F17
    (0x69, 0x6D), // F18
    (0x6A, 0x6E), // F19
    (0x6B, 0x6F), // F20
    (0x6C, 0x70), // F21
    (0x6D, 0x71), // F22
    (0x6E, 0x72), // F23
    (0x70, 0x88), // Katakana/Hiragana
    (0x73, 0x87), // Ro
    (0x76, 0x73), // F24
    (0x79, 0x8A), // Henkan
    (0x7B, 0x8B), // Muhenkan
    (0x7D, 0x89), // Yen
    (0x7E, 0x85), // keypad , (Brazil)
];

/// Scan codes after an E0 prefix. E0 2A and E0 36 are left out: Windows
/// sends them as fake Shift presses around navigation keys while Num Lock
/// is on, and a bound Shift must not see them.
const EXTENDED: &[(u16, u16)] = &[
    (0x1C, 0x58), // keypad Enter
    (0x1D, 0xE4), // Right Ctrl
    (0x35, 0x54), // keypad /
    (0x37, 0x46), // Print Screen
    (0x38, 0xE6), // Right Alt
    (0x46, 0x48), // Break, that is Ctrl+Pause
    (0x47, 0x4A), // Home
    (0x48, 0x52), // Up
    (0x49, 0x4B), // Page Up
    (0x4B, 0x50), // Left
    (0x4D, 0x4F), // Right
    (0x4F, 0x4D), // End
    (0x50, 0x51), // Down
    (0x51, 0x4E), // Page Down
    (0x52, 0x49), // Insert
    (0x53, 0x4C), // Delete
    (0x5B, 0xE3), // Left Windows
    (0x5C, 0xE7), // Right Windows
    (0x5D, 0x65), // Menu
];

const PAUSE: u16 = Key::PAUSE.usage();

/// The key of a `RAWKEYBOARD` and whether it went down. Records of no
/// keyboard-page key, and the fake records in escaped sequences, give
/// `None`.
pub(super) fn key(make: u16, flags: u16, vkey: u16) -> Option<(Key, bool)> {
    let usage = if vkey == FAKE {
        return None;
    } else if flags & E1 != 0 {
        PAUSE
    } else {
        let table = if flags & E0 != 0 { EXTENDED } else { PLAIN };
        table.iter().find(|(code, _)| *code == make)?.1
    };
    Some((Key(usage), flags & BREAK == 0))
}

/// Whether some record gives this key.
pub(super) fn sees(key: Key) -> bool {
    key.0 == PAUSE
        || [PLAIN, EXTENDED]
            .iter()
            .any(|t| t.iter().any(|(_, u)| *u == key.0))
}

/// The virtual key of a keypad digit or point while Num Lock is on. With
/// it off, the press record's own virtual key is that of the arrow or
/// other key it stands for.
pub(super) fn keypad(key: Key) -> Option<u16> {
    match key.0 {
        // keypad 1 to 9: VK_NUMPAD1 to VK_NUMPAD9
        0x59..=0x61 => Some(key.0 - 0x59 + 0x61),
        0x62 => Some(0x60), // VK_NUMPAD0
        0x63 => Some(0x6E), // VK_DECIMAL
        _ => None,
    }
}

/// `RAWMOUSE::usButtonFlags` bits per button, down then up, and the
/// button's virtual key.
const BUTTONS: [(Button, u16, u16, u16); 3] = [
    (Button::Middle, 0x0010, 0x0020, 0x04),
    (Button::Back, 0x0040, 0x0080, 0x05),
    (Button::Forward, 0x0100, 0x0200, 0x06),
];

pub(super) fn button_vkey(button: Button) -> u16 {
    BUTTONS
        .iter()
        .find(|(b, ..)| *b == button)
        .map_or(0, |(.., vkey)| *vkey)
}

/// The button changes in one `RAWMOUSE` record. One record can hold
/// several, and a down comes before an up of the same button.
pub(super) fn buttons(flags: u16) -> impl Iterator<Item = (Button, bool)> {
    BUTTONS.into_iter().flat_map(move |(button, down, up, _)| {
        [
            (flags & down != 0).then_some((button, true)),
            (flags & up != 0).then_some((button, false)),
        ]
        .into_iter()
        .flatten()
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    const VK_PAUSE: u16 = 0x13;

    fn usage(make: u16, flags: u16) -> Option<u16> {
        key(make, flags, 0x01).map(|(k, _)| k.usage())
    }

    #[test]
    fn the_prefix_picks_the_key() {
        assert_eq!(usage(0x1D, 0), Some(0xE0), "Left Ctrl");
        assert_eq!(usage(0x1D, E0), Some(0xE4), "Right Ctrl");
        assert_eq!(usage(0x38, E0), Some(0xE6), "Right Alt");
        assert_eq!(usage(0x1C, E0), Some(0x58), "keypad Enter");
        assert_eq!(usage(0x47, 0), Some(0x5F), "keypad 7");
        assert_eq!(usage(0x47, E0), Some(0x4A), "Home");
        assert_eq!(usage(0x64, 0), Some(0x68), "F13");
        assert_eq!(usage(0x76, 0), Some(0x73), "F24");
    }

    #[test]
    fn break_is_the_release() {
        assert_eq!(key(0x2A, 0, 0x10), Some((Key(0xE1), true)));
        assert_eq!(key(0x2A, BREAK, 0x10), Some((Key(0xE1), false)));
        assert_eq!(key(0x1D, E0 | BREAK, 0x11), Some((Key(0xE4), false)));
    }

    #[test]
    fn fake_shifts_and_escape_records_are_no_key() {
        assert_eq!(usage(0x2A, E0), None);
        assert_eq!(usage(0x36, E0), None);
        assert_eq!(key(0x45, 0, FAKE), None);
        assert_eq!(key(0x2A, E0, FAKE), None);
    }

    #[test]
    fn pause_comes_as_an_e1_sequence() {
        assert_eq!(key(0x1D, E1, VK_PAUSE), Some((Key(PAUSE), true)));
        assert_eq!(key(0x1D, E1 | BREAK, VK_PAUSE), Some((Key(PAUSE), false)));
        assert_eq!(usage(0x45, 0), Some(0x53), "Num Lock");
    }

    /// Every key that some record gives is seen, and no other key is.
    #[test]
    fn every_key_a_record_gives_is_seen() {
        let given: HashSet<u16> = [0, E0, E1]
            .into_iter()
            .flat_map(|flags| (0..=0xFF).filter_map(move |make| usage(make, flags)))
            .collect();
        for key in [0x39, 0xE6, PAUSE] {
            assert!(given.contains(&key), "{key:#04x}");
        }
        for key in 0..=0xFF {
            assert_eq!(sees(Key(key)), given.contains(&key), "{key:#04x}");
        }
    }

    #[test]
    fn unknown_codes_are_no_key() {
        assert_eq!(usage(0x00, 0), None);
        assert_eq!(usage(0xFF, 0), None, "keyboard overrun");
        assert_eq!(usage(0x10, E0), None);
    }

    #[test]
    fn every_code_is_one_keyboard_page_key() {
        for table in [PLAIN, EXTENDED] {
            let codes: HashSet<_> = table.iter().map(|(code, _)| code).collect();
            assert_eq!(codes.len(), table.len(), "a scan code listed twice");
            for (_, usage) in table {
                assert_eq!(Key::from_usage(*usage), Some(Key(*usage)));
            }
        }
        let plain: HashSet<_> = PLAIN.iter().map(|(_, usage)| usage).collect();
        assert_eq!(plain.len(), PLAIN.len(), "two plain codes for one key");
    }

    #[test]
    fn keypad_keys_and_buttons_have_their_virtual_keys() {
        assert_eq!(keypad(Key(0x59)), Some(0x61), "keypad 1");
        assert_eq!(keypad(Key(0x61)), Some(0x69), "keypad 9");
        assert_eq!(keypad(Key(0x62)), Some(0x60), "keypad 0");
        assert_eq!(keypad(Key(0x63)), Some(0x6E), "keypad .");
        assert_eq!(keypad(Key(0x4A)), None, "Home");
        let vkeys = [Button::Middle, Button::Back, Button::Forward].map(button_vkey);
        assert_eq!(vkeys, [0x04, 0x05, 0x06]);
    }

    #[test]
    fn one_record_can_carry_several_buttons() {
        assert_eq!(buttons(0).count(), 0);
        assert_eq!(buttons(0x0001 | 0x0002).count(), 0, "the main buttons");
        assert_eq!(buttons(0x0040).collect::<Vec<_>>(), [(Button::Back, true)]);
        assert_eq!(
            buttons(0x0020 | 0x0100 | 0x0200).collect::<Vec<_>>(),
            [
                (Button::Middle, false),
                (Button::Forward, true),
                (Button::Forward, false),
            ]
        );
    }
}
