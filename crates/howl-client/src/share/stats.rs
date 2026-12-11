//! What a share's stats count as frames and datagrams go: a few adds
//! each, so they count always. Only while the stats are shown does the
//! plane read and clear them, once a second.

use std::collections::VecDeque;
use std::time::Duration;

use crate::view::{STATS_HISTORY, Sample};

/// Frames and bytes since the last sample.
#[derive(Clone, Copy, Debug, Default)]
pub struct Meter {
    frames: u32,
    bytes: u64,
}

impl Meter {
    pub fn add(&mut self, bytes: usize, frames: u32) {
        self.bytes += bytes as u64;
        self.frames += frames;
    }

    /// What it counted, a second at a time over `took`; it starts again.
    pub fn take(&mut self, took: Duration) -> Sample {
        let secs = took.as_secs_f64().max(0.001);
        let Meter { frames, bytes } = std::mem::take(self);
        Sample {
            fps: (f64::from(frames) / secs).round() as u32,
            bitrate: (bytes as f64 * 8.0 / secs).round() as u32,
        }
    }
}

/// The newest samples, oldest first.
#[derive(Debug, Default)]
pub struct History(VecDeque<Sample>);

impl History {
    /// Adds `sample`, and gives all it holds.
    pub fn push(&mut self, sample: Sample) -> Vec<Sample> {
        if self.0.len() == STATS_HISTORY {
            self.0.pop_front();
        }
        self.0.push_back(sample);
        self.0.iter().copied().collect()
    }
}

/// Of `came` and `gone`, the share that never came, per thousand.
pub fn permille(came: u32, gone: u32) -> u32 {
    let all = u64::from(came) + u64::from(gone);
    if all == 0 {
        return 0;
    }
    (u64::from(gone) * 1000 / all) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_meter_counts_a_second_at_a_time_and_starts_again() {
        let mut m = Meter::default();
        m.add(1000, 1);
        m.add(500, 2);
        let s = m.take(Duration::from_millis(500));
        assert_eq!((s.fps, s.bitrate), (6, 24_000));
        assert_eq!(m.take(Duration::from_secs(1)), Sample::default());
    }

    #[test]
    fn a_history_keeps_the_newest_minute() {
        let mut h = History::default();
        for fps in 0..=STATS_HISTORY as u32 {
            h.push(Sample { fps, bitrate: 0 });
        }
        let all = h.push(Sample::default());
        assert_eq!(all.len(), STATS_HISTORY);
        assert_eq!(all[0].fps, 2);
        assert_eq!((permille(0, 0), permille(990, 10)), (0, 10));
    }
}
