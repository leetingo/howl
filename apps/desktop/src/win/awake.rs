//! Keeps the display on through a power request, which Windows also ends
//! with the process. Each hold has its own: a thread's execution state
//! would end every hold with the first.

use std::any::Any;

use nsh_platform_windows::windows::Win32::Foundation::{CloseHandle, HANDLE};
use nsh_platform_windows::windows::Win32::System::Power::{
    PowerCreateRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired, PowerSetRequest,
};
use nsh_platform_windows::windows::Win32::System::SystemServices::POWER_REQUEST_CONTEXT_VERSION;
use nsh_platform_windows::windows::Win32::System::Threading::{
    POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
};
use nsh_platform_windows::windows::core::{PWSTR, w};

struct Request(HANDLE);

pub fn hold() -> Box<dyn Any> {
    Box::new(request())
}

/// `None` where Windows refuses: the display then sleeps as usual.
fn request() -> Option<Request> {
    let context = REASON_CONTEXT {
        Version: POWER_REQUEST_CONTEXT_VERSION,
        Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
        Reason: REASON_CONTEXT_0 {
            // Only read, whatever its type says.
            SimpleReasonString: PWSTR(w!("Watching a share").0.cast_mut()),
        },
    };
    // SAFETY: a context whose string lives as long as the program, and the
    // live handle it gives.
    unsafe {
        let request = Request(PowerCreateRequest(&context).ok()?);
        PowerSetRequest(request.0, PowerRequestDisplayRequired).ok()?;
        // A display kept on does not stop the system's own idle sleep.
        PowerSetRequest(request.0, PowerRequestSystemRequired).ok()?;
        Some(request)
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        // SAFETY: this request's own handle, closed once. Its close clears
        // what it asked for.
        let _ = unsafe { CloseHandle(self.0) };
    }
}
