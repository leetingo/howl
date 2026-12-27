//! NotifyIpInterfaceChange, which says nothing of a new address on an
//! interface that stays, and NotifyUnicastIpAddressChange, which does. Both
//! call back on a thread of the system's.

use std::ffi::c_void;

use windows::Win32::Foundation::{HANDLE, NO_ERROR, WIN32_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW,
    NotifyIpInterfaceChange, NotifyUnicastIpAddressChange,
};
use windows::Win32::Networking::WinSock::AF_UNSPEC;

type Changed = Box<dyn Fn() + Send + Sync>;

pub(super) struct Watch {
    handles: Vec<HANDLE>,
    // Read by the callbacks until the last cancel returns.
    changed: *mut Changed,
}

// SAFETY: each handle is only cancelled, once, and `changed` is Sync;
// a shared watch offers no call.
unsafe impl Send for Watch {}
unsafe impl Sync for Watch {}

impl Watch {
    pub(super) fn start(changed: Changed) -> Option<Self> {
        // Dropped at a refusal, it cancels what was registered before.
        let mut watch = Self {
            handles: Vec::new(),
            changed: Box::into_raw(Box::new(changed)),
        };
        let context = Some(watch.changed.cast_const().cast());
        // SAFETY: `changed` lives until the watch drops, after the
        // cancels, which wait for a callback that runs.
        watch.register(|handle| unsafe {
            NotifyIpInterfaceChange(AF_UNSPEC, Some(interface), context, 0, handle)
        })?;
        // SAFETY: as above.
        watch.register(|handle| unsafe {
            NotifyUnicastIpAddressChange(AF_UNSPEC, Some(address), context, 0, handle)
        })?;
        Some(watch)
    }

    fn register(&mut self, notify: impl FnOnce(*mut HANDLE) -> WIN32_ERROR) -> Option<()> {
        let mut handle = HANDLE::default();
        (notify(&mut handle) == NO_ERROR).then(|| self.handles.push(handle))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let mut quiet = true;
        for handle in self.handles.drain(..) {
            // SAFETY: the handle is this watch's, and goes once.
            quiet &= unsafe { CancelMibChangeNotify2(handle) } == NO_ERROR;
        }
        // A callback that was not cancelled may still read `changed`.
        if quiet {
            // SAFETY: each cancel returned once no callback of its ran, so
            // `changed` is free to go.
            drop(unsafe { Box::from_raw(self.changed) });
        }
    }
}

unsafe extern "system" fn interface(
    context: *const c_void,
    _: *const MIB_IPINTERFACE_ROW,
    _: MIB_NOTIFICATION_TYPE,
) {
    // SAFETY: the system passes the context on.
    unsafe { call(context) };
}

unsafe extern "system" fn address(
    context: *const c_void,
    _: *const MIB_UNICASTIPADDRESS_ROW,
    _: MIB_NOTIFICATION_TYPE,
) {
    // SAFETY: the system passes the context on.
    unsafe { call(context) };
}

/// # Safety
/// `context` is a watch's `changed`, alive until its last cancel returns.
unsafe fn call(context: *const c_void) {
    // SAFETY: as the caller promises.
    let changed = unsafe { &*context.cast::<Changed>() };
    // The client's code must not unwind into the system.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(changed));
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    /// An address no host has: the loopback interface alone takes it.
    const NEW: &str = "127.77.0.1";

    fn netsh(change: &[&str]) {
        let args = ["interface", "ipv4"].iter().chain(change);
        let done = Command::new("netsh").args(args).output().unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    struct Added;

    impl Drop for Added {
        fn drop(&mut self) {
            netsh(&["delete", "address", "1", NEW]);
        }
    }

    #[test]
    #[ignore = "needs an administrator: it adds an address to the loopback interface"]
    fn a_new_address_on_an_interface_that_stays_is_a_change() {
        let (tx, rx) = mpsc::channel();
        let watch = Watch::start(Box::new(move || {
            let _ = tx.send(());
        }))
        .unwrap();
        let wait = |what: &str| {
            let told = rx.recv_timeout(Duration::from_secs(10));
            assert!(told.is_ok(), "nothing told of the address {what}");
            // What else comes of the same change.
            while rx.recv_timeout(Duration::from_secs(3)).is_ok() {}
        };
        netsh(&[
            "add",
            "address",
            "1",
            NEW,
            "255.255.255.255",
            "store=active",
        ]);
        let added = Added;
        wait("added");
        drop(added);
        wait("removed");
        drop(watch);
    }
}
