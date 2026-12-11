//! Whether macOS opened the app as the user logged in. The open event of
//! such a launch carries `keyAELaunchedAsLogInItem` (`AERegistry.h`), the
//! login item of `SMAppService.mainApp` included; AppKit handles that
//! event as it finishes launching, so the app reads it then.

use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};

use block2::RcBlock;
use nsh_platform_macos::objc2::msg_send;
use nsh_platform_macos::objc2::rc::Retained;
use nsh_platform_macos::objc2::runtime::{AnyClass, AnyObject};
use nsh_platform_macos::objc2_foundation::{NSNotification, NSNotificationCenter, NSString};

/// `kAEOpenApplication`, `keyAEPropData` and `keyAELaunchedAsLogInItem`.
const OPEN_APPLICATION: u32 = u32::from_be_bytes(*b"oapp");
const PROP_DATA: u32 = u32::from_be_bytes(*b"prdt");
const LAUNCHED_AS_LOGIN_ITEM: u32 = u32::from_be_bytes(*b"lgit");

static AT_LOGIN: AtomicBool = AtomicBool::new(false);

/// Reads the launch once it finished. Called before `run_app`, so this
/// observer comes before the delegate NSH sets there, which starts the app
/// as the launch finishes.
pub fn listen() {
    let block = RcBlock::new(|_: NonNull<NSNotification>| {
        AT_LOGIN.store(launched_at_login(), Ordering::Relaxed);
    });
    let name = NSString::from_str("NSApplicationDidFinishLaunchingNotification");
    // SAFETY: no object filters the notification; without a queue the
    // block runs where AppKit posts it, on the main thread, and it only
    // stores a flag. The center keeps the observer for the app's life.
    let _ = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(&name),
            None,
            None,
            &block,
        )
    };
}

pub fn at_login() -> bool {
    AT_LOGIN.load(Ordering::Relaxed)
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
