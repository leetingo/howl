//! What measures a watch on this device: a picture's stamp, a meter that
//! reads the stamp of the picture a screen shows, and on a Mac a window to
//! show one in, for tools that have no app.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};

use crate::buffer::{Picture, surface_id};
use crate::display::Shown;
use crate::stamp::now_micros;
use crate::{Report, Stamp, Tally};

#[cfg(target_os = "macos")]
pub use window::run_window;

impl Picture {
    pub fn stamp(&self) -> Option<Stamp> {
        stamp_of(&self.0)
    }
}

/// Reads the stamp from the luma plane, locked for reading.
pub(crate) fn stamp_of(image: &CVPixelBuffer) -> Option<Stamp> {
    let read = CVPixelBufferLockFlags::ReadOnly;
    // SAFETY: the plane is read only while locked, within its rows.
    unsafe {
        if CVPixelBufferLockBaseAddress(image, read) != 0 {
            return None;
        }
        let base = CVPixelBufferGetBaseAddressOfPlane(image, 0).cast::<u8>();
        let stride = CVPixelBufferGetBytesPerRowOfPlane(image, 0);
        let (width, height) = (CVPixelBufferGetWidth(image), CVPixelBufferGetHeight(image));
        let stamp = (!base.is_null() && Stamp::height(width) <= height)
            .then(|| Stamp::read(width, |x, y| *base.add(y * stride + x)))
            .flatten();
        CVPixelBufferUnlockBaseAddress(image, read);
        stamp
    }
}

/// How often the meter asks: a fraction of a 120 Hz refresh, so a
/// latency reads at most this much late.
const POLL: Duration = Duration::from_millis(2);

struct Seen {
    tally: Tally,
    last_surface: Option<u32>,
}

/// Asks the screen, every 2 ms on its own thread, which picture it shows,
/// and reads that picture's stamp. A display link would ask only at each
/// refresh, and none runs while the screen is locked.
pub struct Meter {
    seen: Arc<Mutex<Seen>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Meter {
    pub fn start(shown: &Shown) -> Self {
        let seen = Arc::new(Mutex::new(Seen {
            tally: Tally::default(),
            last_surface: None,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let (shown, into, stopped) = (shown.clone(), seen.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                poll(&shown, &into);
                std::thread::sleep(POLL);
            }
        });
        Self {
            seen,
            stop,
            thread: Some(thread),
        }
    }

    /// What the screen showed since the last report.
    pub fn take(&self) -> Report {
        self.seen.lock().unwrap().tally.take()
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn poll(shown: &Shown, seen: &Mutex<Seen>) {
    let at = now_micros();
    // SAFETY: the renderer is alive; the buffer comes retained.
    let image = unsafe { shown.renderer().copyDisplayedPixelBuffer() };
    let Some(image) = image else {
        return;
    };
    let mut seen = seen.lock().unwrap();
    let surface = surface_id(&image);
    if surface == seen.last_surface {
        return;
    }
    seen.last_surface = surface;
    seen.tally.shown(stamp_of(&image), at);
}

#[cfg(target_os = "macos")]
mod window {
    use objc2::{MainThreadMarker, MainThreadOnly as _};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow,
        NSWindowStyleMask,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

    use crate::display::Screen;

    /// Runs a window that shows a screen, for tools that have no app. It must
    /// run on the main thread, and runs until the process ends, which closes
    /// the window. `ready` gets the screen and the window's number, which a
    /// share of it names.
    pub fn run_window(title: &str, width: f64, height: f64, ready: impl FnOnce(&Screen, u32)) {
        let mtm = MainThreadMarker::new().expect("AppKit runs on the main thread");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        let screen = Screen::new(mtm);
        let frame = NSRect::new(NSPoint::new(80.0, 80.0), NSSize::new(width, height));
        // No title bar: a capture of the window then starts at the picture's
        // top row, where its stamp is. The window closes with the process.
        let style = NSWindowStyleMask::Borderless;
        // SAFETY: a new window on the main thread.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: AppKit would release it on close while `window` still holds
        // it; this way `window` alone does.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(title));
        window.setContentView(Some(&screen.view()));
        window.makeKeyAndOrderFront(None);
        ready(&screen, window.windowNumber() as u32);
        app.run();
    }
}
