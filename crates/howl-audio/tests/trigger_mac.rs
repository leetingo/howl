//! Posts key and mouse events through a real event tap. Ignored by
//! default, as the events also reach the app in front. It runs only where
//! Input Monitoring and event posting are granted already, and never asks
//! for either.

#![cfg(target_os = "macos")]

use std::sync::mpsc::{self, Receiver};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use howl_audio::trigger::{Access, Button, Key, Listener, Report, Trigger};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton,
    CGPreflightPostEventAccess,
};
use objc2_io_kit::{IOHIDAccessType, IOHIDCheckAccess, IOHIDRequestType};

const WAIT: Duration = Duration::from_secs(2);
/// Long enough for a report the tap should not make to show.
const QUIET: Duration = Duration::from_millis(300);

/// Carbon virtual key codes, and their HID usages.
const F17: (u16, u16) = (0x40, 0x6C);
const F18: (u16, u16) = (0x4F, 0x6D);
const RIGHT_OPTION: (u16, u16) = (0x3D, 0xE6);
/// The Right Option bit of IOKit's device flags, and the Option flag.
const RIGHT_OPTION_DOWN: u64 = 0x40 | 0x80000;

fn key((_, usage): (u16, u16)) -> Trigger {
    Trigger::Key(Key::from_usage(usage).unwrap())
}

fn post(event: Option<objc2_core_foundation::CFRetained<CGEvent>>) {
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event.unwrap()));
}

fn post_key((code, _): (u16, u16), down: bool, repeat: bool) {
    let event = CGEvent::new_keyboard_event(None, code, down);
    if repeat {
        CGEvent::set_integer_value_field(
            event.as_deref(),
            CGEventField::KeyboardEventAutorepeat,
            1,
        );
    }
    post(event);
}

/// A modifier's flags change, as a keyboard sends it.
fn post_flags((code, _): (u16, u16), flags: u64) {
    let event = CGEvent::new_keyboard_event(None, code, flags != 0);
    CGEvent::set_type(event.as_deref(), CGEventType::FlagsChanged);
    CGEvent::set_flags(event.as_deref(), CGEventFlags(flags));
    post(event);
}

fn post_button(button: Button, down: bool) {
    let here = CGEvent::location(CGEvent::new(None).as_deref());
    let kind = if down {
        CGEventType::OtherMouseDown
    } else {
        CGEventType::OtherMouseUp
    };
    // CoreGraphics counts buttons from 0.
    let number = u32::from(button.number() - 1);
    let event = CGEvent::new_mouse_event(None, kind, here, CGMouseButton(number));
    CGEvent::set_integer_value_field(
        event.as_deref(),
        CGEventField::MouseEventButtonNumber,
        i64::from(number),
    );
    post(event);
}

/// Why a key test may see nothing.
const SECURE: &str =
    "keys never reach an event tap while secure input is on, as on a locked screen";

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

/// Tests take turns: a process runs one listener at a time.
static TURN: Mutex<()> = Mutex::new(());

/// A listener that has access, or `None` where this Mac has not granted
/// Input Monitoring and event posting.
fn listener() -> Option<(MutexGuard<'static, ()>, Listener, Receiver<Report>)> {
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let listen = IOHIDCheckAccess(IOHIDRequestType::ListenEvent);
    if listen != IOHIDAccessType::Granted || !CGPreflightPostEventAccess() {
        eprintln!("skipped: Input Monitoring {listen:?}, or posting events not granted");
        return None;
    }
    let (sink, reports) = mpsc::channel();
    let listener = Listener::start(move |report| {
        let _ = sink.send(report);
    })
    .unwrap();
    expect(&reports, &[Report::Access(Access::Ready)], "access");
    Some((turn, listener, reports))
}

#[test]
#[ignore = "posts key events to the app in front"]
fn key_repeat_reports_one_press() {
    let Some((_turn, listener, reports)) = listener() else {
        return;
    };
    listener.bind(Some(key(F18)));
    post_key(F18, true, false);
    post_key(F18, true, true);
    post_key(F18, true, true);
    post_key(F18, false, false);
    expect(&reports, &[Report::Down, Report::Up], SECURE);
}

#[test]
#[ignore = "posts clicks to the app in front"]
fn a_side_button_reports() {
    let Some((_turn, listener, reports)) = listener() else {
        return;
    };
    listener.bind(Some(Trigger::Button(Button::Back)));
    post_button(Button::Back, true);
    post_button(Button::Forward, true);
    post_button(Button::Forward, false);
    post_button(Button::Back, false);
    expect(&reports, &[Report::Down, Report::Up], "mouse button 4");
}

#[test]
#[ignore = "posts key events to the app in front"]
fn a_modifier_alone_reports() {
    let Some((_turn, listener, reports)) = listener() else {
        return;
    };
    listener.bind(Some(key(RIGHT_OPTION)));
    post_flags(RIGHT_OPTION, RIGHT_OPTION_DOWN);
    post_flags(RIGHT_OPTION, 0);
    expect(&reports, &[Report::Down, Report::Up], "Right Option alone");
}

#[test]
#[ignore = "posts key events to the app in front"]
fn capture_reports_the_next_key() {
    let Some((_turn, listener, reports)) = listener() else {
        return;
    };
    listener.capture(Some(1));
    post_key(F17, true, false);
    post_key(F17, true, true);
    post_key(F17, false, false);
    expect(
        &reports,
        &[Report::Captured {
            request: 1,
            trigger: key(F17),
        }],
        SECURE,
    );
}

#[test]
#[ignore = "posts clicks to the app in front"]
fn dropping_releases_a_held_button() {
    let Some((_turn, listener, reports)) = listener() else {
        return;
    };
    listener.bind(Some(Trigger::Button(Button::Forward)));
    post_button(Button::Forward, true);
    expect(&reports, &[Report::Down], "a held button");
    drop(listener);
    post_button(Button::Forward, false);
    assert_eq!(reports.try_iter().collect::<Vec<_>>(), [Report::Up]);
    assert!(reports.recv_timeout(QUIET).is_err(), "the sink is gone");
}
