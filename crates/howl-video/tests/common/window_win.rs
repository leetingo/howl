//! A real window of a test's own, in a process of its own: this test
//! program again, running its `window_of_its_own_process` alone.
#![warn(clippy::undocumented_unsafe_blocks)]

use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use howl_video::{Source, sources};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, GetMessageW, IsWindow, MSG, PostMessageW, SHOW_WINDOW_CMD,
    ShowWindowAsync, WM_CLOSE, WS_EX_NOACTIVATE, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{HSTRING, w};

/// Holds the window's title in its process's environment.
const TITLE: &str = "HOWL_TEST_WINDOW";

/// Its process ends as this drops. One at a time: an NVIDIA GPU runs only
/// so many encoders at once, and the other tests run beside.
pub struct Window {
    process: Child,
    id: u32,
    _turn: MutexGuard<'static, ()>,
}

impl Window {
    pub fn open() -> Self {
        static TURN: Mutex<()> = Mutex::new(());
        let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let title = format!("howl-video test {}", std::process::id());
        let process = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "window_of_its_own_process"])
            .env(TITLE, &title)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut window = Self {
            process,
            id: 0,
            _turn: turn,
        };
        let asked = Instant::now();
        while window.id == 0 {
            assert!(asked.elapsed() < Duration::from_secs(5), "no window");
            // The first listing that names it, so that a share may show it.
            let ours = (sources().unwrap().into_iter()).find(|s| s.title == title);
            if let Some(Source::Window(id)) = ours.map(|s| s.source) {
                window.id = id;
            }
        }
        window
    }

    pub fn source(&self) -> Source {
        Source::Window(self.id)
    }

    fn hwnd(&self) -> HWND {
        HWND(self.id as i32 as isize as _)
    }

    /// Closes it as its close button does.
    pub fn close(&self) {
        self.closer()();
    }

    /// What closes it, for another thread to call.
    pub fn closer(&self) -> impl FnOnce() + Send + 'static {
        let hwnd = self.hwnd().0 as isize;
        // SAFETY: the message carries no pointer.
        move || unsafe {
            PostMessageW(Some(HWND(hwnd as _)), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
        }
    }

    pub fn show(&self, how: SHOW_WINDOW_CMD) {
        // SAFETY: a plain call on a handle, which waits for no one.
        let _ = unsafe { ShowWindowAsync(self.hwnd(), how) };
    }

    pub fn end_process(&mut self) {
        self.process.kill().unwrap();
        self.process.wait().unwrap();
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// Shows the window until it closes.
pub fn run() {
    let Ok(title) = std::env::var(TITLE) else {
        return;
    };
    // SAFETY: every pointer argument is null, a static string or `title`,
    // which lives for the call.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE,
            w!("STATIC"),
            &HSTRING::from(title),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            200,
            200,
            640,
            480,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap();
    let mut msg = MSG::default();
    // SAFETY: `msg` is valid for writes, and the handle is only asked
    // whether it names a window.
    unsafe {
        while IsWindow(Some(hwnd)).as_bool() && GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
    }
}
