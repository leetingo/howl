//! Sends key and mouse input with SendInput and reads it back through Raw
//! Input. Ignored by default, as the keys also reach the window in front:
//! run it in an idle desktop session, one test at a time, since a process
//! has one raw input registration.

#![cfg(windows)]
#![warn(clippy::undocumented_unsafe_blocks)]
#![allow(unsafe_code)]

use std::mem::size_of;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use howl_audio::trigger::{Access, Bindings, Button, Hotkey, Key, Listener, Report, Trigger};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, SendInput,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetCursorPos, WINDOW_STYLE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE, XBUTTON1, XBUTTON2,
};
use windows::core::w;

const WAIT: Duration = Duration::from_secs(2);
/// Long enough for a report the listener should not make to show.
const QUIET: Duration = Duration::from_millis(300);

/// Set 1 scan codes, whether they take the E0 prefix, and HID usages.
const F13: (u16, bool, u16) = (0x64, false, 0x68);
const F14: (u16, bool, u16) = (0x65, false, 0x69);
const RIGHT_CTRL: (u16, bool, u16) = (0x1D, true, 0xE4);

/// The shield's side in pixels: room for the pointer to drift a little.
const SHIELD: i32 = 48;

/// A static control takes clicks only with this style.
const SS_NOTIFY: WINDOW_STYLE = WINDOW_STYLE(0x100);

fn key((_, _, usage): (u16, bool, u16)) -> Trigger {
    Trigger::Key(Key::from_usage(usage).unwrap())
}

fn send(input: INPUT) {
    // SAFETY: one INPUT and its size.
    let sent = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    assert_eq!(sent, 1, "SendInput: {}", std::io::Error::last_os_error());
}

fn send_key((scan, extended, _): (u16, bool, u16), down: bool) {
    let mut flags = KEYEVENTF_SCANCODE;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    send(INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wScan: scan,
                dwFlags: flags,
                ..Default::default()
            },
        },
    });
}

fn send_button(button: Button, down: bool) {
    let (flags, data): (MOUSE_EVENT_FLAGS, u16) = match (button, down) {
        (Button::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (Button::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (Button::Back, true) => (MOUSEEVENTF_XDOWN, XBUTTON1),
        (Button::Back, false) => (MOUSEEVENTF_XUP, XBUTTON1),
        (Button::Forward, true) => (MOUSEEVENTF_XDOWN, XBUTTON2),
        (Button::Forward, false) => (MOUSEEVENTF_XUP, XBUTTON2),
    };
    send(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                mouseData: data.into(),
                dwFlags: flags,
                ..Default::default()
            },
        },
    });
}

/// A small topmost window under the pointer that takes the test's clicks,
/// so that no app beneath goes back a page or opens a link. It never takes
/// focus, and its thread never reads the clicks.
struct Shield(HWND);

impl Shield {
    fn new() -> Self {
        let mut at = POINT::default();
        // SAFETY: `at` is valid for writes.
        unsafe { GetCursorPos(&mut at) }.unwrap();
        // SAFETY: every pointer argument is null or a static string.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                None,
                WS_POPUP | WS_VISIBLE | SS_NOTIFY,
                at.x - SHIELD / 2,
                at.y - SHIELD / 2,
                SHIELD,
                SHIELD,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        Self(hwnd)
    }
}

impl Drop for Shield {
    fn drop(&mut self) {
        // SAFETY: this thread made the window.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// The next reports are exactly `want`.
fn expect(reports: &Receiver<Report>, want: &[Report], what: &str) {
    let mut got = Vec::new();
    while got.len() < want.len() {
        match reports.recv_timeout(WAIT) {
            Ok(report) => got.push(report),
            Err(_) => break,
        }
    }
    got.extend(reports.recv_timeout(QUIET));
    assert_eq!(got, want, "{what}");
}

/// The talk key alone.
fn talk(trigger: Trigger) -> Bindings {
    let mut bound = Bindings::default();
    bound.set(Hotkey::Talk, Some(trigger));
    bound
}

#[test]
#[ignore = "sends keys and clicks into the desktop session"]
fn raw_input_reports_sent_input() {
    let (sink, reports) = mpsc::channel();
    let listener = Listener::start(move |report| {
        let _ = sink.send(report);
    })
    .unwrap();
    expect(&reports, &[Report::Access(Access::Ready)], "access");

    listener.bind(talk(key(F13)));
    send_key(F13, true);
    send_key(F13, true);
    send_key(F13, true);
    send_key(F13, false);
    expect(
        &reports,
        &[Report::Down(Hotkey::Talk), Report::Up(Hotkey::Talk)],
        "a key, with repeat",
    );

    listener.bind(talk(key(RIGHT_CTRL)));
    send_key(RIGHT_CTRL, true);
    send_key(RIGHT_CTRL, false);
    expect(
        &reports,
        &[Report::Down(Hotkey::Talk), Report::Up(Hotkey::Talk)],
        "Right Ctrl alone",
    );

    let shield = Shield::new();
    listener.bind(talk(Trigger::Button(Button::Back)));
    // The thread takes the mouse only after `bind` returned.
    expect(&reports, &[], "a bind");
    send_button(Button::Back, true);
    send_button(Button::Forward, true);
    send_button(Button::Forward, false);
    send_button(Button::Back, false);
    expect(
        &reports,
        &[Report::Down(Hotkey::Talk), Report::Up(Hotkey::Talk)],
        "mouse button 4",
    );
    listener.bind(talk(Trigger::Button(Button::Middle)));
    send_button(Button::Middle, true);
    send_button(Button::Middle, false);
    expect(
        &reports,
        &[Report::Down(Hotkey::Talk), Report::Up(Hotkey::Talk)],
        "the middle button",
    );
    drop(shield);

    listener.capture(Some(1));
    send_key(F14, true);
    send_key(F14, true);
    send_key(F14, false);
    expect(
        &reports,
        &[Report::Captured {
            request: 1,
            trigger: key(F14),
        }],
        "capture",
    );

    listener.bind(talk(key(F13)));
    send_key(F13, true);
    expect(&reports, &[Report::Down(Hotkey::Talk)], "a held key");
    let dropped = Instant::now();
    drop(listener);
    eprintln!("the listener stopped in {:?}", dropped.elapsed());
    send_key(F13, false);
    assert_eq!(
        reports.try_iter().collect::<Vec<_>>(),
        [Report::Up(Hotkey::Talk)]
    );
    assert!(reports.recv_timeout(QUIET).is_err(), "the sink is gone");
}
