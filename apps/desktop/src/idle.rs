//! 在线 shows as 暂离 while no one uses the device: every `POLL` the app
//! reads a mark of the system's last input, and tells the core once the
//! mark has not changed for `AWAY_AFTER`, and again as it changes.

use std::time::Duration;

use howl_ui::live::core;
use howl_ui::task;
use nsh_core::prelude::*;

use crate::host::host;

/// How long without input makes 在线 show as 暂离.
const AWAY_AFTER: Duration = Duration::from_secs(10 * 60);
/// How often the mark is read: input brings 在线 back within it.
const POLL: Duration = Duration::from_secs(30);

/// Reads the mark while the app runs. Call it once, from the app's root.
pub fn watch() {
    let Some(read) = host().input_mark else {
        return;
    };
    let mut quiet = Quiet::default();
    task::owned(async move {
        loop {
            if let Some(idle) = read().and_then(|mark| quiet.read(mark)) {
                core(|c| c.set_idle(idle));
            }
            timer(POLL).await;
        }
    });
}

/// Whether the device is idle, from marks read `POLL` apart.
#[derive(Default)]
struct Quiet {
    last: Option<u32>,
    /// Reads since the mark last changed.
    same: u32,
    idle: bool,
}

impl Quiet {
    /// Takes the next mark: `Some` as the device goes idle or comes back.
    fn read(&mut self, mark: u32) -> Option<bool> {
        if self.last.replace(mark) == Some(mark) {
            self.same = self.same.saturating_add(1);
        } else {
            self.same = 0;
        }
        let idle = POLL * self.same >= AWAY_AFTER;
        (std::mem::replace(&mut self.idle, idle) != idle).then_some(idle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ten minutes of the same mark make the device idle, told once; a new
    /// mark brings it back at the next read.
    #[test]
    fn the_same_mark_for_ten_minutes_is_idle_and_a_new_one_ends_it() {
        let mut quiet = Quiet::default();
        let reads = (AWAY_AFTER.as_secs() / POLL.as_secs()) as usize;
        let told: Vec<_> = (0..=reads).map(|_| quiet.read(7)).collect();
        assert_eq!(told[..reads], vec![None; reads], "not yet");
        assert_eq!(told[reads], Some(true), "ten minutes on");
        assert_eq!(quiet.read(7), None, "told once");
        assert_eq!(quiet.read(8), Some(false), "input");
        assert_eq!(quiet.read(9), None, "still in use");
        assert_eq!(quiet.read(9), None);
    }
}
