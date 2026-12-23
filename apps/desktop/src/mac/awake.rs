//! Keeps the display on through an activity of the process, which macOS
//! also ends with the process.

use std::any::Any;

use nsh_platform_macos::objc2::rc::Retained;
use nsh_platform_macos::objc2::runtime::{NSObjectProtocol, ProtocolObject};
use nsh_platform_macos::objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

struct Activity(Retained<ProtocolObject<dyn NSObjectProtocol>>);

pub fn hold() -> Box<dyn Any> {
    let reason = NSString::from_str("Watching a share");
    Box::new(Activity(
        NSProcessInfo::processInfo()
            .beginActivityWithOptions_reason(NSActivityOptions::IdleDisplaySleepDisabled, &reason),
    ))
}

impl Drop for Activity {
    fn drop(&mut self) {
        // SAFETY: the token `beginActivityWithOptions_reason` gave, ended
        // once.
        unsafe { NSProcessInfo::processInfo().endActivity(&self.0) };
    }
}

#[cfg(test)]
mod tests {
    /// What this process asks of the system's power management.
    fn asked() -> Vec<String> {
        let out = std::process::Command::new("/usr/bin/pmset")
            .args(["-g", "assertions"])
            .output()
            .unwrap();
        let pid = format!("pid {}(", std::process::id());
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| l.contains(&pid))
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn the_display_stays_on_until_every_hold_is_dropped() {
        // No `use`: the appkit test loads this file without its tests.
        let holds = || {
            let asked = asked();
            asked
                .iter()
                .any(|l| l.contains("PreventUserIdleDisplaySleep"))
        };
        let (first, second) = (super::hold(), super::hold());
        assert!(holds());
        drop(first);
        assert!(holds(), "the second still holds it");
        drop(second);
        assert!(!holds());
    }
}
