//! NotifyIpInterfaceChange, which calls back on a thread of the system's.

use std::ffi::c_void;

use windows::Win32::Foundation::{HANDLE, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE, NotifyIpInterfaceChange,
};
use windows::Win32::Networking::WinSock::AF_UNSPEC;

type Changed = Box<dyn Fn() + Send + Sync>;

pub(super) struct Watch {
    handle: HANDLE,
    // Read by the callback until the cancel returns.
    changed: *mut Changed,
}

// SAFETY: the handle is only cancelled, once, and `changed` is Sync;
// a shared watch offers no call.
unsafe impl Send for Watch {}
unsafe impl Sync for Watch {}

impl Watch {
    pub(super) fn start(changed: Changed) -> Option<Self> {
        let changed = Box::into_raw(Box::new(changed));
        let mut handle = HANDLE::default();
        // SAFETY: `changed` lives until the watch drops, after the
        // cancel, which waits for a callback that runs.
        let status = unsafe {
            NotifyIpInterfaceChange(
                AF_UNSPEC,
                Some(call),
                Some(changed.cast_const().cast()),
                0,
                &mut handle,
            )
        };
        if status != NO_ERROR {
            // SAFETY: the system took no reference to it.
            drop(unsafe { Box::from_raw(changed) });
            return None;
        }
        Some(Self { handle, changed })
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: the handle is this watch's; the cancel returns once
        // no callback runs, so `changed` is free to go.
        unsafe {
            let _ = CancelMibChangeNotify2(self.handle);
            drop(Box::from_raw(self.changed));
        }
    }
}

unsafe extern "system" fn call(
    context: *const c_void,
    _: *const MIB_IPINTERFACE_ROW,
    _: MIB_NOTIFICATION_TYPE,
) {
    // SAFETY: the context is the watch's `changed`, alive until the
    // cancel returns.
    let changed = unsafe { &*context.cast::<Changed>() };
    // The client's code must not unwind into the system.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(changed));
}
