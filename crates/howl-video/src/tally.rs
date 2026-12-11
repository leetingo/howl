//! What a watch showed, counted by the pictures' stamps, one report for
//! each stretch of time.

use std::time::Instant;

use crate::Stamp;

/// What a tally counted over one stretch of time.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub seconds: f64,
    /// Pictures that showed.
    pub shown: u64,
    /// Frame numbers that never showed, between ones that did.
    pub skipped: u64,
    /// Pictures that showed with no stamp.
    pub unstamped: u64,
    /// From each picture's stamp to when it showed.
    pub latency_ms: Vec<f64>,
}

impl Report {
    pub fn fps(&self) -> f64 {
        self.shown as f64 / self.seconds.max(f64::EPSILON)
    }

    /// The `p`th latency, `p` from 0 to 1.
    pub fn latency(&self, p: f64) -> f64 {
        let mut sorted = self.latency_ms.clone();
        sorted.sort_by(f64::total_cmp);
        let at = ((sorted.len().max(1) - 1) as f64 * p).round() as usize;
        sorted.get(at).copied().unwrap_or(f64::NAN)
    }
}

/// Counts the pictures that show, and reports them in stretches of time.
pub struct Tally {
    started: Instant,
    /// The last stamped frame that showed. It outlives a report, so a gap
    /// that spans two reports counts in the second.
    last_frame: Option<u32>,
    report: Report,
}

impl Default for Tally {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            last_frame: None,
            report: Report::default(),
        }
    }
}

impl Tally {
    /// A picture with `stamp` showed at `at`, in microseconds since the
    /// Unix epoch, as a stamp's time is.
    pub fn shown(&mut self, stamp: Option<Stamp>, at: u64) {
        let report = &mut self.report;
        report.shown += 1;
        let Some(Stamp { frame, micros }) = stamp else {
            report.unstamped += 1;
            return;
        };
        if let Some(last) = self.last_frame {
            report.skipped += u64::from(frame.saturating_sub(last).saturating_sub(1));
        }
        self.last_frame = Some(frame);
        report
            .latency_ms
            .push(at.saturating_sub(micros) as f64 / 1000.0);
    }

    /// What showed since the last report.
    pub fn take(&mut self) -> Report {
        let mut report = std::mem::take(&mut self.report);
        report.seconds = self.started.elapsed().as_secs_f64();
        self.started = Instant::now();
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(frame: u32) -> Option<Stamp> {
        Some(Stamp {
            frame,
            micros: 1_000,
        })
    }

    #[test]
    fn a_gap_that_spans_two_reports_counts_in_the_second() {
        let mut tally = Tally::default();
        tally.shown(frame(1), 3_000);
        tally.shown(frame(2), 3_000);
        let first = tally.take();
        tally.shown(frame(5), 4_000);
        tally.shown(None, 4_000);
        let second = tally.take();
        assert_eq!((first.shown, first.skipped, first.unstamped), (2, 0, 0));
        assert_eq!((second.shown, second.skipped, second.unstamped), (2, 2, 1));
        assert_eq!(second.latency_ms, [3.0]);
    }
}
