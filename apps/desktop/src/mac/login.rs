//! Whether macOS opened the app as the user logged in. The open event of
//! such a launch carries `keyAELaunchedAsLogInItem` (`AERegistry.h`), the
//! login item of `SMAppService.mainApp` included; AppKit handles that
//! event as it finishes launching, so it is read then, while the app
//! already runs on its own thread.

use std::ptr::NonNull;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Poll, Waker};

use block2::RcBlock;
use howl_desktop::AtLogin;
use nsh_platform_macos::objc2::msg_send;
use nsh_platform_macos::objc2::rc::Retained;
use nsh_platform_macos::objc2::runtime::{AnyClass, AnyObject};
use nsh_platform_macos::objc2_foundation::{NSNotification, NSNotificationCenter, NSString};

/// `kAEOpenApplication`, `keyAEPropData` and `keyAELaunchedAsLogInItem`.
const OPEN_APPLICATION: u32 = u32::from_be_bytes(*b"oapp");
const PROP_DATA: u32 = u32::from_be_bytes(*b"prdt");
const LAUNCHED_AS_LOGIN_ITEM: u32 = u32::from_be_bytes(*b"lgit");

#[derive(Default)]
struct Launch {
    at_login: Option<bool>,
    waits: Option<Waker>,
}

/// Runs `run` on the main thread once the launch finished. Called before
/// `run_app`, or the launch would finish unheard.
pub fn on_launched(run: impl Fn() + 'static) {
    let block = RcBlock::new(move |_: NonNull<NSNotification>| run());
    let name = NSString::from_str("NSApplicationDidFinishLaunchingNotification");
    // SAFETY: no object filters the notification; without a queue the
    // block runs where AppKit posts it, on the main thread, which also
    // calls this, so what the block holds stays there. The center keeps
    // the observer for the app's life.
    let _ = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(&name),
            None,
            None,
            &block,
        )
    };
}

/// Reads the launch once it finished. Called before `run_app`.
pub fn listen() -> AtLogin {
    let launch = Arc::new(Mutex::new(Launch::default()));
    let finished = launch.clone();
    on_launched(move || {
        let waits = {
            let mut launch = finished.lock().unwrap_or_else(PoisonError::into_inner);
            launch.at_login = Some(launched_at_login());
            launch.waits.take()
        };
        if let Some(waits) = waits {
            waits.wake();
        }
    });
    Box::pin(std::future::poll_fn(move |cx| {
        let mut launch = launch.lock().unwrap_or_else(PoisonError::into_inner);
        match launch.at_login {
            Some(at_login) => Poll::Ready(at_login),
            None => {
                launch.waits = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }))
}

fn launched_at_login() -> bool {
    let Some(manager) = AnyClass::get(c"NSAppleEventManager") else {
        return false;
    };
    // SAFETY: NSAppleEventManager's `sharedAppleEventManager` and
    // `currentAppleEvent`, and NSAppleEventDescriptor's `eventID`,
    // `paramDescriptorForKeyword:` and `enumCodeValue`, with the types
    // their headers give, on the main thread.
    unsafe {
        let manager: Retained<AnyObject> = msg_send![manager, sharedAppleEventManager];
        let event: Option<Retained<AnyObject>> = msg_send![&manager, currentAppleEvent];
        let Some(event) = event else {
            return false;
        };
        let id: u32 = msg_send![&event, eventID];
        let launch: Option<Retained<AnyObject>> =
            msg_send![&event, paramDescriptorForKeyword: PROP_DATA];
        let kind = |d: &AnyObject| -> u32 { msg_send![d, enumCodeValue] };
        id == OPEN_APPLICATION && launch.is_some_and(|d| kind(&d) == LAUNCHED_AS_LOGIN_ITEM)
    }
}
