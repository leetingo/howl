//! The Windows backend: Raw Input on its own thread, into a message-only
//! window. Raw Input reads beside the app in front and holds nothing
//! back. No low-level hook, which anti-cheat software flags, and no
//! RegisterHotKey, which takes the key from the game.

#![warn(clippy::undocumented_unsafe_blocks)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
    RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE, KillTimer, MSG,
    PostMessageW, SetTimer, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_INPUT, WM_TIMER,
};
use windows::core::w;

use super::{Access, Key, Shared, Trigger, raw};
use crate::lock;

/// Posted to the window to end the thread's message loop.
const STOP: u32 = WM_APP + 1;

/// Posted to the window when the rules changed, so that the thread looks
/// whether it needs the mouse.
const CHANGED: u32 = WM_APP + 2;

/// How often, in milliseconds, the thread reads the state of what is
/// pressed, as a release may come as no record: while the secure desktop,
/// another session or an elevated app in front holds the input.
const POLL: u32 = 100;

/// The generic desktop usages of a keyboard and a mouse.
const KEYBOARD: u16 = 6;
const MOUSE: u16 = 2;

#[derive(Default)]
struct Window {
    stop: bool,
    /// The window's handle once its loop runs. HWND is not Send.
    handle: Option<isize>,
}

pub(super) struct Backend {
    window: Arc<Mutex<Window>>,
    thread: Option<JoinHandle<()>>,
}

impl Backend {
    pub(super) fn start(shared: Arc<Shared>) -> Self {
        let window = Arc::<Mutex<Window>>::default();
        let theirs = Arc::clone(&window);
        let thread = thread::Builder::new()
            .name("howl-trigger".into())
            .spawn(move || run(&shared, &theirs))
            .expect("the OS starts a thread");
        Self {
            window,
            thread: Some(thread),
        }
    }

    /// Raw Input needs no permission.
    pub(super) fn request_access(&self) {}

    /// The bindings or the capture changed. A thread without its window yet
    /// reads them as its loop starts.
    pub(super) fn changed(&self) {
        if let Some(handle) = lock(&self.window).handle {
            // SAFETY: posting to a window that may be gone is harmless.
            let _ = unsafe { PostMessageW(Some(HWND(handle as _)), CHANGED, WPARAM(0), LPARAM(0)) };
        }
    }
}

impl Drop for Backend {
    /// Waits for the thread, which takes the process's raw input
    /// registration with it, so that a next listener's stays. The posted
    /// stop wakes the thread at once.
    fn drop(&mut self) {
        let mut window = lock(&self.window);
        window.stop = true;
        // SAFETY: posting to a window that may be gone is harmless; the
        // thread destroys it only after it saw the stop or failed.
        let posted = window.handle.is_none_or(|handle| unsafe {
            PostMessageW(Some(HWND(handle as _)), STOP, WPARAM(0), LPARAM(0)).is_ok()
        });
        drop(window);
        // A post fails when the thread has ended already, or when its queue
        // is full as it is stuck: then waiting would hang the owner.
        if let Some(thread) = self.thread.take().filter(|_| posted) {
            let _ = thread.join();
        }
    }
}

/// Sends the raw input of the devices of `usage` to `target`, or to no one
/// if that is `None`; whether Windows took it.
fn register(usage: u16, target: Option<HWND>) -> bool {
    let device = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: usage,
        dwFlags: match target {
            // Also while another app is in front.
            Some(_) => RIDEV_INPUTSINK,
            None => RIDEV_REMOVE,
        },
        hwndTarget: target.unwrap_or_default(),
    };
    // SAFETY: the slice and the size describe a valid RAWINPUTDEVICE.
    unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) }.is_ok()
}

fn run(shared: &Shared, window: &Mutex<Window>) {
    // A message-only window of a built-in class: it is never shown and
    // needs no window procedure of its own.
    // SAFETY: every pointer argument is null or a static string.
    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            None,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
    }) else {
        shared.access(Access::Failed);
        return;
    };
    let registered = register(KEYBOARD, Some(hwnd));
    let stopped = {
        let mut window = lock(window);
        window.handle = Some(hwnd.0 as isize);
        window.stop
    };
    if registered && !stopped {
        shared.access(Access::Ready);
        pump(shared, hwnd);
    }
    // After a stop the listener reports nothing; otherwise Windows failed
    // the registration or the loop.
    shared.stopped();
    shared.access(Access::Failed);
    if registered {
        register(KEYBOARD, None);
    }
    // SAFETY: the window belongs to this thread.
    let _ = unsafe { DestroyWindow(hwnd) };
}

fn pump(shared: &Shared, hwnd: HWND) {
    // The virtual key of each key's last press record: the one Windows
    // keeps the key's state under, by the layout in front.
    let mut seen = HashMap::new();
    let mut timer = 0;
    // Raw Input reports every move of a mouse along with its buttons, so
    // it is registered only while a button counts.
    let mut mouse = false;
    let mut msg = MSG::default();
    loop {
        timer = looks(timer, shared.watching());
        let needs = shared.needs_mouse();
        if needs != mouse && !register(MOUSE, needs.then_some(hwnd)) && needs {
            break;
        }
        mouse = needs;
        // SAFETY: `msg` is valid for writes.
        let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        // 0 is WM_QUIT and -1 an error.
        if got.0 <= 0 || msg.message == STOP {
            break;
        }
        match msg.message {
            WM_INPUT => read(shared, HRAWINPUT(msg.lParam.0 as _), &mut seen),
            WM_TIMER => {
                shared.look(|trigger| is_up(trigger, &seen));
            }
            _ => {}
        }
        // In the foreground, WM_INPUT needs DefWindowProc to free the input;
        // the static control's procedure passes it on.
        // SAFETY: `msg` came from GetMessageW.
        unsafe { DispatchMessageW(&msg) };
    }
    looks(timer, false);
    if mouse {
        register(MOUSE, None);
    }
}

/// Runs the thread's timer for the looks while `on`; the timer's id, or 0.
fn looks(timer: usize, on: bool) -> usize {
    match (timer, on) {
        // SAFETY: a thread timer with no procedure: it posts WM_TIMER.
        (0, true) => unsafe { SetTimer(None, 0, POLL, None) },
        (0, false) => 0,
        (timer, true) => timer,
        (timer, false) => {
            // SAFETY: this thread set the timer.
            let _ = unsafe { KillTimer(None, timer) };
            0
        }
    }
}

/// Whether Windows has the trigger up. A key counts as down by any virtual
/// key it may go by; one with none known never reads up.
fn is_up(trigger: Trigger, seen: &HashMap<Key, u16>) -> bool {
    // SAFETY: reads a state; any key code is valid.
    let down = |vkey: u16| unsafe { GetAsyncKeyState(i32::from(vkey)) } < 0;
    match trigger {
        Trigger::Key(key) => {
            let vkeys = [seen.get(&key).copied(), raw::keypad(key)];
            let mut known = vkeys.into_iter().flatten().filter(|&vkey| vkey != 0);
            let first = known.next();
            first.is_some_and(|vkey| !down(vkey)) && !known.any(down)
        }
        Trigger::Button(button) => !down(raw::button_vkey(button)),
    }
}

fn read(shared: &Shared, input: HRAWINPUT, seen: &mut HashMap<Key, u16>) {
    let mut record = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: `record` has room for `size` bytes, enough for a keyboard or
    // a mouse record, the only kinds registered.
    let read = unsafe {
        GetRawInputData(
            input,
            RID_INPUT,
            Some((&raw mut record).cast::<c_void>()),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if read == 0 || read == u32::MAX {
        return;
    }
    if record.header.dwType == RIM_TYPEKEYBOARD.0 {
        // SAFETY: a keyboard record holds the keyboard member.
        let keyboard = unsafe { record.data.keyboard };
        if let Some((key, down)) = raw::key(keyboard.MakeCode, keyboard.Flags, keyboard.VKey) {
            if down {
                seen.insert(key, keyboard.VKey);
            }
            // Raw Input does not flag a key repeat; the rules tell it.
            shared.input(Trigger::Key(key), down, false);
        }
    } else if record.header.dwType == RIM_TYPEMOUSE.0 {
        // SAFETY: a mouse record holds the mouse member, whose button
        // flags every record sets.
        let flags = unsafe { record.data.mouse.Anonymous.Anonymous.usButtonFlags };
        for (button, down) in raw::buttons(flags) {
            shared.input(Trigger::Button(button), down, false);
        }
    }
}

pub(super) fn sees(trigger: Trigger) -> bool {
    match trigger {
        Trigger::Key(key) => raw::sees(key),
        Trigger::Button(_) => true,
    }
}
