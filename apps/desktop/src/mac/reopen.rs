//! Keeps NSH's host window off the screen. The host is a blank window that
//! holds the app and is never meant to show; the user's windows are others.
//! NSH 0.11.0 shows it all the same when a Dock click finds no window
//! visible: `applicationShouldHandleReopen:hasVisibleWindows:` of its
//! application delegate orders the host front before it reports the click.
//! So that method is always told that a window is visible. Then it only
//! reports the click, and `on_reopen` opens the main window.

use std::mem::transmute;
use std::sync::OnceLock;

use nsh_platform_macos::objc2::runtime::{AnyObject, Bool, Imp, Sel};
use nsh_platform_macos::objc2::{MainThreadMarker, sel};
use nsh_platform_macos::objc2_app_kit::NSApplication;

type Reopen = extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, Bool) -> Bool;

/// NSH's own method.
static NSH: OnceLock<Reopen> = OnceLock::new();

extern "C-unwind" fn reopen(this: &AnyObject, cmd: Sel, app: &AnyObject, _visible: Bool) -> Bool {
    let nsh = NSH.get().expect("set before this method");
    nsh(this, cmd, app, Bool::YES)
}

/// Called before `run_app`, which sets the delegate; no Dock click comes
/// before the launch finished.
pub fn keep_host_hidden() {
    super::login::on_launched(|| {
        let mtm = MainThreadMarker::new().expect("AppKit posts on the main thread");
        let app = NSApplication::sharedApplication(mtm);
        let method = app.delegate().and_then(|d| {
            let delegate: &AnyObject = (*d).as_ref();
            let method = sel!(applicationShouldHandleReopen:hasVisibleWindows:);
            delegate.class().instance_method(method)
        });
        let Some(method) = method else {
            return;
        };
        // SAFETY: both functions have the signature AppKit's header gives
        // this method, and `reopen` only hands its arguments on. NSH's is
        // kept before `reopen` can run, on this same thread.
        unsafe {
            let _ = NSH.set(transmute::<Imp, Reopen>(method.implementation()));
            method.set_implementation(transmute::<Reopen, Imp>(reopen));
        }
    });
}
