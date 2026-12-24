//! The macOS backend: a listen-only event tap on its own thread. Seeing
//! keys pressed in other apps takes the Input Monitoring permission, and
//! the tap is made only once it is granted, so no prompt appears unless
//! the user asks for one.

#![warn(clippy::undocumented_unsafe_blocks)]

use std::cell::OnceCell;
use std::ffi::c_void;
use std::mem;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, CFRunLoopMode, CFRunLoopRunResult, kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventMask, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType, CGMouseButton,
    CGRequestListenEventAccess,
};
use objc2_io_kit::{IOHIDAccessType, IOHIDCheckAccess, IOHIDRequestType};

use super::{Access, Button, Key, Shared, Trigger};
use crate::lock;

/// How long the thread runs the tap, or waits for access, between looks
/// at the permission, at secure input and at a stop.
const LOOK: Duration = Duration::from_secs(1);
/// How often the thread reads the system's state of what is pressed, as a
/// release may come as no event: while secure input hides it, or while
/// the system has the tap off.
const POLL: Duration = Duration::from_millis(100);

/// Carbon's virtual key codes (`kVK_*`) as HID usages. Caps Lock and Fn
/// are left out: macOS reports when their state flips, not their press and
/// release.
const KEYS: &[(u16, u16)] = &[
    (0x00, 0x04), // A
    (0x01, 0x16), // S
    (0x02, 0x07), // D
    (0x03, 0x09), // F
    (0x04, 0x0B), // H
    (0x05, 0x0A), // G
    (0x06, 0x1D), // Z
    (0x07, 0x1B), // X
    (0x08, 0x06), // C
    (0x09, 0x19), // V
    (0x0A, 0x64), // the key beside Left Shift on ISO keyboards
    (0x0B, 0x05), // B
    (0x0C, 0x14), // Q
    (0x0D, 0x1A), // W
    (0x0E, 0x08), // E
    (0x0F, 0x15), // R
    (0x10, 0x1C), // Y
    (0x11, 0x17), // T
    (0x12, 0x1E), // 1
    (0x13, 0x1F), // 2
    (0x14, 0x20), // 3
    (0x15, 0x21), // 4
    (0x16, 0x23), // 6
    (0x17, 0x22), // 5
    (0x18, 0x2E), // =
    (0x19, 0x26), // 9
    (0x1A, 0x24), // 7
    (0x1B, 0x2D), // -
    (0x1C, 0x25), // 8
    (0x1D, 0x27), // 0
    (0x1E, 0x30), // ]
    (0x1F, 0x12), // O
    (0x20, 0x18), // U
    (0x21, 0x2F), // [
    (0x22, 0x0C), // I
    (0x23, 0x13), // P
    (0x24, 0x28), // Return
    (0x25, 0x0F), // L
    (0x26, 0x0D), // J
    (0x27, 0x34), // '
    (0x28, 0x0E), // K
    (0x29, 0x33), // ;
    (0x2A, 0x31), // \
    (0x2B, 0x36), // ,
    (0x2C, 0x38), // /
    (0x2D, 0x11), // N
    (0x2E, 0x10), // M
    (0x2F, 0x37), // .
    (0x30, 0x2B), // Tab
    (0x31, 0x2C), // Space
    (0x32, 0x35), // `
    (0x33, 0x2A), // Delete
    (0x35, 0x29), // Escape
    (0x36, 0xE7), // Right Command
    (0x37, 0xE3), // Left Command
    (0x38, 0xE1), // Left Shift
    (0x3A, 0xE2), // Left Option
    (0x3B, 0xE0), // Left Control
    (0x3C, 0xE5), // Right Shift
    (0x3D, 0xE6), // Right Option
    (0x3E, 0xE4), // Right Control
    (0x40, 0x6C), // F17
    (0x41, 0x63), // keypad .
    (0x43, 0x55), // keypad *
    (0x45, 0x57), // keypad +
    (0x47, 0x53), // keypad Clear, where other keyboards have Num Lock
    (0x4B, 0x54), // keypad /
    (0x4C, 0x58), // keypad Enter
    (0x4E, 0x56), // keypad -
    (0x4F, 0x6D), // F18
    (0x50, 0x6E), // F19
    (0x51, 0x67), // keypad =
    (0x52, 0x62), // keypad 0
    (0x53, 0x59), // keypad 1
    (0x54, 0x5A), // keypad 2
    (0x55, 0x5B), // keypad 3
    (0x56, 0x5C), // keypad 4
    (0x57, 0x5D), // keypad 5
    (0x58, 0x5E), // keypad 6
    (0x59, 0x5F), // keypad 7
    (0x5A, 0x6F), // F20
    (0x5B, 0x60), // keypad 8
    (0x5C, 0x61), // keypad 9
    (0x5D, 0x89), // Yen
    (0x5E, 0x87), // Ro
    (0x5F, 0x85), // keypad , (JIS)
    (0x60, 0x3E), // F5
    (0x61, 0x3F), // F6
    (0x62, 0x40), // F7
    (0x63, 0x3C), // F3
    (0x64, 0x41), // F8
    (0x65, 0x42), // F9
    (0x66, 0x91), // Eisu
    (0x67, 0x44), // F11
    (0x68, 0x90), // Kana
    (0x69, 0x68), // F13
    (0x6A, 0x6B), // F16
    (0x6B, 0x69), // F14
    (0x6D, 0x43), // F10
    (0x6E, 0x65), // context menu
    (0x6F, 0x45), // F12
    (0x71, 0x6A), // F15
    (0x72, 0x49), // Help, where other keyboards have Insert
    (0x73, 0x4A), // Home
    (0x74, 0x4B), // Page Up
    (0x75, 0x4C), // Forward Delete
    (0x76, 0x3D), // F4
    (0x77, 0x4D), // End
    (0x78, 0x3B), // F2
    (0x79, 0x4E), // Page Down
    (0x7A, 0x3A), // F1
    (0x7B, 0x50), // Left
    (0x7C, 0x4F), // Right
    (0x7D, 0x51), // Down
    (0x7E, 0x52), // Up
];

/// IOKit's `NX_DEVICE*KEYMASK` event flags: one bit per side of each
/// modifier, so a flags change tells which key went down or came up.
const SIDES: [(u16, u64); 8] = [
    (0xE0, 0x0001), // Left Control
    (0xE1, 0x0002), // Left Shift
    (0xE5, 0x0004), // Right Shift
    (0xE3, 0x0008), // Left Command
    (0xE7, 0x0010), // Right Command
    (0xE2, 0x0020), // Left Option
    (0xE6, 0x0040), // Right Option
    (0xE4, 0x2000), // Right Control
];

fn key(code: i64) -> Option<Key> {
    KEYS.iter()
        .find(|(mac, _)| i64::from(*mac) == code)
        .map(|(_, usage)| Key(*usage))
}

fn code(key: Key) -> Option<u16> {
    KEYS.iter()
        .find(|(_, usage)| *usage == key.0)
        .map(|(mac, _)| *mac)
}

/// The flag bit of a modifier's side; `None` for any other key.
fn side(key: Key) -> Option<u64> {
    SIDES
        .iter()
        .find(|(usage, _)| *usage == key.0)
        .map(|(_, bit)| *bit)
}

/// Whether a modifier is down after a flags change; `None` for any other
/// key.
fn modifier_down(key: Key, flags: u64) -> Option<bool> {
    side(key).map(|bit| flags & bit != 0)
}

// Carbon's HIToolbox, which no objc2 crate in the tree covers.
#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    /// Whether an app, such as the lock screen, a password field or a
    /// terminal's secure keyboard entry, keeps key presses from event taps.
    safe fn IsSecureEventInputEnabled() -> u8;
}

/// Input Monitoring: `None` once granted, else why not.
/// CGPreflightListenEventAccess only says granted or not; IOHIDCheckAccess
/// reads the same permission and also tells a refusal from no answer.
fn refusal() -> Option<Access> {
    match IOHIDCheckAccess(IOHIDRequestType::ListenEvent) {
        IOHIDAccessType::Granted => None,
        IOHIDAccessType::Denied => Some(Access::Denied),
        _ => Some(Access::Undetermined),
    }
}

/// What the listener sees. Secure input hides keys from a listen-only
/// tap; measured with events posted while the lock screen held it, key
/// presses never came, while a modifier's flags changes and side buttons
/// did.
fn status(refusal: Option<Access>, tap: bool, secure: bool) -> Access {
    match refusal {
        Some(why) => why,
        None if !tap => Access::Failed,
        None if secure => Access::KeysHidden,
        None => Access::Ready,
    }
}

/// Where the thread reads what is down: the state of every source that
/// posts to this login session, the keyboard and the mouse among them.
const STATE: CGEventSourceStateID = CGEventSourceStateID::CombinedSessionState;

/// Whether the system's own state has the trigger up. A modifier counts as
/// down by its key or by its side's flag.
fn is_up(trigger: Trigger) -> bool {
    match trigger {
        Trigger::Key(key) => {
            let flag = side(key).is_some_and(|bit| CGEventSource::flags_state(STATE).0 & bit != 0);
            !flag && code(key).is_some_and(|code| !CGEventSource::key_state(STATE, code))
        }
        // CoreGraphics counts buttons from 0.
        Trigger::Button(button) => {
            let number = CGMouseButton(u32::from(button.number() - 1));
            !CGEventSource::button_state(STATE, number)
        }
    }
}

#[derive(Default)]
struct Flags {
    stop: bool,
    ask: bool,
}

#[derive(Default)]
struct Control {
    flags: Mutex<Flags>,
    wake: Condvar,
}

pub(super) struct Backend(Arc<Control>);

impl Backend {
    pub(super) fn start(shared: Arc<Shared>) -> Self {
        let control = Arc::<Control>::default();
        let theirs = Arc::clone(&control);
        thread::Builder::new()
            .name("howl-trigger".into())
            .spawn(move || run(&shared, &theirs))
            .expect("the OS starts a thread");
        Self(control)
    }

    pub(super) fn request_access(&self) {
        lock(&self.0.flags).ask = true;
        self.0.wake.notify_one();
    }

    /// The tap's mask holds the buttons without the moves, so it stays.
    pub(super) fn changed(&self) {}
}

impl Drop for Backend {
    /// Does not wait for the thread, which sees the stop within `LOOK`:
    /// the listener reports nothing more once it closed, and a second
    /// tap beside a stopping one is harmless.
    fn drop(&mut self) {
        lock(&self.0.flags).stop = true;
        self.0.wake.notify_one();
    }
}

fn run(shared: &Arc<Shared>, control: &Control) {
    let mut tap = None;
    let mut refused = None;
    let mut next_look = Instant::now();
    let mut next_poll = None;
    loop {
        let ask = {
            let mut flags = lock(&control.flags);
            if flags.stop {
                break;
            }
            mem::take(&mut flags.ask)
        };
        if ask {
            CGRequestListenEventAccess();
        }
        let now = Instant::now();
        if ask || now >= next_look {
            next_look = now + LOOK;
            refused = refusal();
            if refused.is_some() && tap.take().is_some() {
                shared.stopped();
            }
            if refused.is_none() && tap.is_none() {
                tap = Tap::new(shared);
            }
            // After the tap, so that once a sink hears "ready", input counts.
            shared.access(status(
                refused,
                tap.is_some(),
                IsSecureEventInputEnabled() != 0,
            ));
        }
        next_poll = match next_poll {
            Some(at) if now >= at => shared.look(is_up).then_some(now + POLL),
            None if shared.watching() => Some(now + POLL),
            later => later,
        };
        let wait = next_poll
            .map_or(next_look, |at: Instant| at.min(next_look))
            .saturating_duration_since(now);
        if let Some(running) = &tap {
            // Back after each event, so that a press starts the looks.
            let ran = CFRunLoop::run_in_mode(mode(), wait.as_secs_f64(), true);
            if ran == CFRunLoopRunResult::Finished || !running.port.is_valid() {
                // The system took the tap away; make it again at the next look.
                tap = None;
                shared.stopped();
                shared.access(status(refused, false, false));
            }
            continue;
        }
        let flags = lock(&control.flags);
        if !flags.stop && !flags.ask {
            drop(control.wake.wait_timeout(flags, wait));
        }
    }
    if tap.take().is_some() {
        shared.stopped();
    }
}

fn mode() -> Option<&'static CFRunLoopMode> {
    // SAFETY: CoreFoundation sets the constant before any code runs and
    // never changes it.
    unsafe { kCFRunLoopDefaultMode }
}

const EVENTS: [CGEventType; 5] = [
    CGEventType::KeyDown,
    CGEventType::KeyUp,
    CGEventType::FlagsChanged,
    CGEventType::OtherMouseDown,
    CGEventType::OtherMouseUp,
];

/// What the tap's callback reads. Only the thread that runs the tap
/// touches it.
struct Context {
    shared: Arc<Shared>,
    /// For the callback to turn the tap back on.
    port: OnceCell<CFRetained<CFMachPort>>,
}

/// A tap on this thread's run loop, until dropped.
struct Tap {
    port: CFRetained<CFMachPort>,
    /// Dropped after the port is invalid.
    _context: Rc<Context>,
}

impl Tap {
    fn new(shared: &Arc<Shared>) -> Option<Self> {
        let context = Rc::new(Context {
            shared: Arc::clone(shared),
            port: OnceCell::new(),
        });
        let mask = EVENTS
            .iter()
            .fold(0, |mask: CGEventMask, kind| mask | 1 << kind.0);
        // SAFETY: `callback` is a CGEventTapCallBack, and `Tap` keeps the
        // context alive until it has invalidated the port, after which no
        // callback runs.
        let port = unsafe {
            CGEvent::tap_create(
                CGEventTapLocation::SessionEventTap,
                CGEventTapPlacement::HeadInsertEventTap,
                CGEventTapOptions::ListenOnly,
                mask,
                Some(callback),
                Rc::as_ptr(&context).cast_mut().cast(),
            )
        }?;
        let _ = context.port.set(port.clone());
        let tap = Self {
            port,
            _context: context,
        };
        let source = CFMachPort::new_run_loop_source(None, Some(&tap.port), 0)?;
        CFRunLoop::current()?.add_source(Some(&source), mode());
        Some(tap)
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        // Also takes the tap's source off the run loop: no callback runs
        // after this.
        self.port.invalidate();
    }
}

unsafe extern "C-unwind" fn callback(
    _: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    info: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: `info` is the `Context` that the tap's `Tap` keeps alive, and
    // the tap calls back on the thread that owns it.
    let context = unsafe { &*info.cast::<Context>() };
    if EVENTS.contains(&kind) {
        // SAFETY: with an input event the tap passes that event, valid for
        // the call.
        input(&context.shared, kind, unsafe { event.as_ref() });
    } else if kind == CGEventType::TapDisabledByTimeout
        || kind == CGEventType::TapDisabledByUserInput
    {
        // The system turned the tap off. A release meanwhile went unseen;
        // the looks at the system's state catch it.
        if let Some(port) = context.port.get() {
            CGEvent::tap_enable(port, true);
        }
    }
    event.as_ptr()
}

fn input(shared: &Shared, kind: CGEventType, event: &CGEvent) {
    let field = |field| CGEvent::integer_value_field(Some(event), field);
    match kind {
        CGEventType::KeyDown | CGEventType::KeyUp => {
            if let Some(key) = key(field(CGEventField::KeyboardEventKeycode)) {
                let repeat = field(CGEventField::KeyboardEventAutorepeat) != 0;
                shared.input(Trigger::Key(key), kind == CGEventType::KeyDown, repeat);
            }
        }
        CGEventType::FlagsChanged => {
            let flags = CGEvent::flags(Some(event)).0;
            if let Some(key) = key(field(CGEventField::KeyboardEventKeycode))
                && let Some(down) = modifier_down(key, flags)
            {
                shared.input(Trigger::Key(key), down, false);
            }
        }
        _ => {
            // CoreGraphics counts buttons from 0.
            let number = field(CGEventField::MouseEventButtonNumber) + 1;
            if let Some(button) = u8::try_from(number).ok().and_then(Button::from_number) {
                shared.input(
                    Trigger::Button(button),
                    kind == CGEventType::OtherMouseDown,
                    false,
                );
            }
        }
    }
}

pub(super) fn sees(trigger: Trigger) -> bool {
    match trigger {
        Trigger::Key(key) => code(key).is_some(),
        Trigger::Button(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn every_key_code_is_one_keyboard_page_key() {
        let codes: HashSet<_> = KEYS.iter().map(|(code, _)| code).collect();
        let usages: HashSet<_> = KEYS.iter().map(|(_, usage)| usage).collect();
        assert_eq!(codes.len(), KEYS.len(), "a key code listed twice");
        assert_eq!(usages.len(), KEYS.len(), "two key codes for one key");
        for (code, usage) in KEYS {
            assert_eq!(Key::from_usage(*usage), Some(Key(*usage)));
            assert_eq!(super::code(Key(*usage)), Some(*code));
        }
        assert_eq!(key(0x39), None, "Caps Lock");
        assert!(!sees(Trigger::Key(Key(0x39))), "Caps Lock");
        assert!(sees(Trigger::Key(Key(0xE6))), "Right Option");
        assert_eq!(key(0x3F), None, "Fn");
        assert_eq!(key(-1), None);
    }

    #[test]
    fn the_status_tells_why_input_is_unseen() {
        let denied = Some(Access::Denied);
        assert_eq!(status(denied, false, true), Access::Denied);
        let asked = Some(Access::Undetermined);
        assert_eq!(status(asked, false, false), Access::Undetermined);
        assert_eq!(status(None, false, false), Access::Failed);
        assert_eq!(status(None, false, true), Access::Failed);
        assert_eq!(status(None, true, true), Access::KeysHidden);
        assert_eq!(status(None, true, false), Access::Ready);
    }

    #[test]
    fn a_flags_change_tells_the_side() {
        let right_option = key(0x3D).unwrap();
        let left_option = key(0x3A).unwrap();
        // Right Option down while Left Option stays up, then the reverse.
        assert_eq!(modifier_down(right_option, 0x40 | 0x80000), Some(true));
        assert_eq!(modifier_down(left_option, 0x40 | 0x80000), Some(false));
        assert_eq!(modifier_down(right_option, 0x20 | 0x80000), Some(false));
        assert_eq!(modifier_down(key(0x3E).unwrap(), 0x2000), Some(true));
        assert_eq!(modifier_down(key(0x00).unwrap(), u64::MAX), None, "A");
        let sides: HashSet<_> = SIDES.iter().map(|(_, bit)| bit).collect();
        assert_eq!(sides.len(), SIDES.len());
        for (usage, _) in SIDES {
            assert!(KEYS.iter().any(|(_, u)| *u == usage));
        }
    }
}
