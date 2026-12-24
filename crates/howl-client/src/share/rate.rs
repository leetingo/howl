//! How fast a sharer may send to one watcher: a delay-based estimate after
//! Google Congestion Control (draft-ietf-rmcat-gcc-02, as libwebrtc runs
//! it), held under a loss-based bound. A path whose queue grows shows it in
//! the one-way delay before it drops anything, so the trend of the delay
//! between groups of datagrams leads, and loss only backs it up.

use std::collections::VecDeque;
use std::time::Duration;

use howl_video::LEAST_BITRATE;
use tokio::time::Instant;

/// Where every estimate starts: a 1080p60 share. A path that cannot carry
/// it shows so within a few reports, and the estimate falls to what came.
pub const START: f64 = 8_000_000.0;
const LOWEST: f64 = 100_000.0;
/// A decrease takes the estimate to this share of what came.
const BETA: f64 = 0.85;
/// A round trip this much over the path's shortest waits in a long queue. A
/// long path alone, as by satellite, says nothing of one.
const DEEP: Duration = Duration::from_millis(300);
/// Datagrams sent within this of a group's first belong to the group.
const GROUP: Duration = Duration::from_millis(5);
/// The trend is the slope over this many group delays.
const WINDOW: usize = 20;
const SMOOTHING: f64 = 0.9;
const GAIN: f64 = 4.0;
/// What the estimate rises by in a second. A fall that came of a short
/// dip, as a burst of other traffic makes, takes some seconds to make up.
const RISE: f64 = 1.3;
/// What came when the estimate last fell is the path's rate for this long:
/// a dip's rate must not hold the estimate down once the dip passed.
const FORGET: Duration = Duration::from_secs(3);
/// What came over this long gives the rate that came.
const RECEIVED: i64 = 500_000;
/// The most datagrams that count as having come over `RECEIVED`: almost
/// four times what the highest bitrate sends in it. That time goes by the
/// watcher's clock, and one that stands still would let none go.
const MOST_CAME: usize = 8192;
/// A loss above this cuts the estimate; one above `LOSS_HOLD` stops its
/// rise.
const LOSS_CUT: f64 = 0.10;
const LOSS_HOLD: f64 = 0.02;
/// Loss counts over at least this many datagrams.
const LOSS_SAMPLE: u32 = 200;

/// One datagram a report covers.
pub struct Report {
    pub sent: Instant,
    pub size: usize,
    /// When it came by the watcher's clock, in microseconds, or `None`.
    pub came: Option<i64>,
    /// It went twice, so when it came says nothing of the delay.
    pub resent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Signal {
    Normal,
    Overusing,
    Underusing,
}

#[derive(Clone, Copy)]
struct Group {
    first_sent: Instant,
    last_sent: Instant,
    came: i64,
}

pub struct Rate {
    estimate: f64,
    /// A relayed lane's bound.
    cap: f64,
    group: Option<Group>,
    prev: Option<Group>,
    first_came: Option<i64>,
    accumulated: f64,
    smoothed: f64,
    deltas: u32,
    samples: VecDeque<(f64, f64)>,
    threshold: f64,
    threshold_at: Option<Instant>,
    /// For how long, in ms, the trend has stayed over the threshold.
    over_for: Option<f64>,
    over_count: u32,
    prev_trend: f64,
    signal: Signal,
    changed_at: Option<Instant>,
    decreased_at: Option<Instant>,
    /// What came when the estimate last fell: near it, the estimate rises
    /// slowly.
    capacity: Option<f64>,
    /// When each datagram came, by the watcher's clock, and its size.
    came: VecDeque<(i64, usize)>,
    lost: u32,
    counted: u32,
    loss_holds: bool,
    loss_cut_at: Option<Instant>,
    /// The estimate before it first halved for want of reports, until one
    /// comes.
    before: Option<f64>,
    /// The shortest round trip so far.
    least_rtt: Duration,
}

impl Rate {
    pub fn new() -> Self {
        Self {
            estimate: START,
            cap: f64::MAX,
            group: None,
            prev: None,
            first_came: None,
            accumulated: 0.0,
            smoothed: 0.0,
            deltas: 0,
            samples: VecDeque::new(),
            threshold: 12.5,
            threshold_at: None,
            over_for: None,
            over_count: 0,
            prev_trend: 0.0,
            signal: Signal::Normal,
            changed_at: None,
            decreased_at: None,
            capacity: None,
            came: VecDeque::new(),
            lost: 0,
            counted: 0,
            loss_holds: false,
            loss_cut_at: None,
            before: None,
            least_rtt: Duration::MAX,
        }
    }

    /// Bits per second.
    pub fn target(&self) -> u32 {
        self.estimate.min(self.cap) as u32
    }

    pub fn start_at(&mut self, bps: u32) {
        self.estimate = self.estimate.min(f64::from(bps)).max(LOWEST);
    }

    pub fn cap(&mut self, bps: u32) {
        self.cap = f64::from(bps);
        self.estimate = self.estimate.min(self.cap);
    }

    /// Whether a share that sent this many bits per second is quiet, as
    /// typing in a still window is: it sends under half of what any encoder
    /// makes of a moving picture. How fast that comes, or that none does,
    /// says nothing of what the path carries, but its loss still counts.
    fn quiet(&self, sent: f64) -> bool {
        sent < f64::from(LEAST_BITRATE.min(self.target())) / 2.0
    }

    /// Takes a report's datagrams, oldest first. As the newest of them went,
    /// the share `sent` that many bits per second.
    pub fn report(&mut self, reports: &[Report], sent: f64, rtt: Option<Duration>, now: Instant) {
        let deltas = self.deltas;
        for r in reports {
            self.counted += 1;
            let Some(came) = r.came else {
                self.lost += 1;
                continue;
            };
            self.came.push_back((came, r.size));
            if !r.resent {
                self.delay(r.sent, came, now);
            }
        }
        // The path is back. Of the halvings while it was silent, each a
        // guess, one stands: a new path would start higher. It counts for
        // what was lost meanwhile too.
        if let Some(before) = self.before.take() {
            self.estimate = self.estimate.max(before / 2.0);
            (self.lost, self.counted) = (0, 0);
        }
        if let Some(&(newest, _)) = self.came.iter().max_by_key(|(at, _)| *at) {
            self.came.retain(|(at, _)| *at > newest - RECEIVED);
        }
        let over = self.came.len().saturating_sub(MOST_CAME);
        self.came.drain(..over);
        let came = self.received();
        self.least_rtt = rtt.map_or(self.least_rtt, |rtt| rtt.min(self.least_rtt));
        let rtt = rtt.unwrap_or(Duration::from_millis(100));
        self.by_loss(rtt, now);
        // The signal is what the delay said when it was last measured. A
        // report that measured none, as of keepalives while the picture
        // stands still, holds the estimate, as does one of a quiet share.
        let measured = self.deltas > deltas && !self.quiet(sent);
        match self.signal {
            _ if !measured => self.changed_at = Some(now),
            Signal::Overusing => self.decrease(came, sent, rtt, now),
            Signal::Underusing => self.changed_at = Some(now),
            Signal::Normal if !self.loss_holds => self.increase(came, rtt, now),
            Signal::Normal => self.changed_at = Some(now),
        }
        self.estimate = self.estimate.clamp(LOWEST, self.cap);
    }

    /// No report came of what went, `sent` bits per second of it: the path
    /// may be gone or full.
    pub fn halve(&mut self, sent: f64, now: Instant) {
        if self.quiet(sent) {
            return;
        }
        self.before.get_or_insert(self.estimate);
        self.estimate = (self.estimate / 2.0).max(LOWEST);
        self.changed_at = Some(now);
    }

    /// The bits per second that came over the last `RECEIVED`, once it
    /// spans that long.
    fn received(&self) -> Option<f64> {
        let first = self.came.iter().map(|(at, _)| *at).min()?;
        let last = self.came.iter().map(|(at, _)| *at).max()?;
        let span = last - first;
        let bytes: usize = self.came.iter().map(|(_, size)| size).sum();
        (span >= RECEIVED / 2).then(|| bytes as f64 * 8.0 * 1e6 / span as f64)
    }

    /// Groups datagrams by when they were sent, and feeds the delay
    /// between each two groups to the trend.
    fn delay(&mut self, sent: Instant, came: i64, now: Instant) {
        let Some(mut g) = self.group else {
            self.group = Some(Group {
                first_sent: sent,
                last_sent: sent,
                came,
            });
            return;
        };
        if sent < g.first_sent {
            return;
        }
        if sent.duration_since(g.first_sent) <= GROUP {
            g.last_sent = g.last_sent.max(sent);
            g.came = g.came.max(came);
            self.group = Some(g);
            return;
        }
        if let Some(p) = self.prev {
            let sent_ms = g.last_sent.duration_since(p.last_sent).as_secs_f64() * 1e3;
            let came_ms = (g.came - p.came) as f64 / 1e3;
            self.trend(came_ms - sent_ms, sent_ms, g.came, now);
        }
        self.prev = Some(g);
        self.group = Some(Group {
            first_sent: sent,
            last_sent: sent,
            came,
        });
    }

    fn trend(&mut self, delta_ms: f64, sent_ms: f64, came: i64, now: Instant) {
        let first = *self.first_came.get_or_insert(came);
        self.deltas += 1;
        self.accumulated += delta_ms;
        self.smoothed = SMOOTHING * self.smoothed + (1.0 - SMOOTHING) * self.accumulated;
        self.samples
            .push_back(((came - first) as f64 / 1e3, self.smoothed));
        if self.samples.len() > WINDOW {
            self.samples.pop_front();
        }
        let trend = if self.samples.len() == WINDOW {
            slope(&self.samples).unwrap_or(self.prev_trend)
        } else {
            self.prev_trend
        };
        let modified = f64::from(self.deltas.min(60)) * trend * GAIN;
        if modified > self.threshold {
            let over = self.over_for.map_or(sent_ms / 2.0, |t| t + sent_ms);
            self.over_for = Some(over);
            self.over_count += 1;
            if over > 10.0 && self.over_count > 1 && trend >= self.prev_trend {
                self.over_for = Some(0.0);
                self.over_count = 0;
                self.signal = Signal::Overusing;
            }
        } else {
            self.over_for = None;
            self.over_count = 0;
            self.signal = if modified < -self.threshold {
                Signal::Underusing
            } else {
                Signal::Normal
            };
        }
        self.prev_trend = trend;
        self.adapt(modified, now);
    }

    /// The threshold follows the trend, slowly up and faster down, so a
    /// queue that other traffic holds up does not starve this lane.
    fn adapt(&mut self, modified: f64, now: Instant) {
        let since = self.threshold_at.replace(now);
        let gap = modified.abs() - self.threshold;
        if gap > 15.0 {
            return;
        }
        let k = if gap < 0.0 { 0.039 } else { 0.0087 };
        let ms = since.map_or(0.0, |at| {
            (now.duration_since(at).as_secs_f64() * 1e3).min(100.0)
        });
        self.threshold = (self.threshold + k * gap * ms).clamp(6.0, 600.0);
    }

    fn by_loss(&mut self, rtt: Duration, now: Instant) {
        if self.counted < LOSS_SAMPLE {
            return;
        }
        let loss = f64::from(self.lost) / f64::from(self.counted);
        (self.lost, self.counted) = (0, 0);
        self.loss_holds = loss >= LOSS_HOLD;
        let due = (self.loss_cut_at).is_none_or(|at| now >= at + Duration::from_millis(300) + rtt);
        if loss > LOSS_CUT && due {
            self.estimate *= 1.0 - 0.5 * loss;
            self.loss_cut_at = Some(now);
            self.changed_at = Some(now);
        }
    }

    fn decrease(&mut self, came: Option<f64>, sent: f64, rtt: Duration, now: Instant) {
        let wait = rtt.clamp(Duration::from_millis(10), Duration::from_millis(200));
        if self
            .decreased_at
            .is_some_and(|at| now < at + wait + Duration::from_millis(100))
        {
            return;
        }
        // What came says what the path carries only when the share filled
        // the estimate; a still window sends far less. Where less than half
        // of the estimate comes, it falls in steps, as a dip may pass,
        // unless the share filled a long queue: nothing shows until that
        // has drained.
        let deep = rtt.saturating_sub(self.least_rtt) >= DEEP;
        let full = deep && sent >= self.estimate / 2.0;
        let base = came
            .filter(|&c| full || c >= self.estimate / 2.0)
            .unwrap_or(self.estimate);
        self.estimate = self.estimate.min(BETA * base);
        self.capacity = Some(base);
        self.decreased_at = Some(now);
        self.changed_at = Some(now);
    }

    /// Rises by `RISE` a second, but for `FORGET` after a fall only up to
    /// what came then, and past it by a datagram a round trip. It rises
    /// only while the share fills the estimate, so a still window does not
    /// leave it far above what the path was shown to carry.
    fn increase(&mut self, came: Option<f64>, rtt: Duration, now: Instant) {
        let since = self.changed_at.replace(now);
        if came.is_none_or(|c| c < self.estimate / 2.0) {
            return;
        }
        let secs = since.map_or(0.0, |at| now.duration_since(at).as_secs_f64().min(1.0));
        if self.decreased_at.is_some_and(|at| now >= at + FORGET) {
            self.capacity = None;
        }
        match self.capacity {
            Some(c) if self.estimate >= c => {
                let per_rtt = 1200.0 * 8.0 / (rtt.as_secs_f64() + 0.1);
                self.estimate += per_rtt.max(4_000.0) * secs;
            }
            Some(c) => self.estimate = (self.estimate * RISE.powf(secs)).min(c),
            None => self.estimate *= RISE.powf(secs),
        }
    }
}

/// The least-squares slope of `y` over `x`.
fn slope(points: &VecDeque<(f64, f64)>) -> Option<f64> {
    let n = points.len() as f64;
    let (sx, sy) = points
        .iter()
        .fold((0.0, 0.0), |(a, b), (x, y)| (a + x, b + y));
    let (mx, my) = (sx / n, sy / n);
    let (num, den) = points.iter().fold((0.0, 0.0), |(num, den), (x, y)| {
        (num + (x - mx) * (y - my), den + (x - mx) * (x - mx))
    });
    (den > 0.0).then(|| num / den)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// Sends `bps` for `secs` through a path that carries `link` bits per
    /// second, a datagram of 1200 bytes at a time, and reports every 50 ms.
    fn run(rate: &mut Rate, t: &mut Instant, link: f64, secs: u64, loss_every: Option<u32>) {
        let end = *t + Duration::from_secs(secs);
        let mut free = 0i64;
        let mut pending = Vec::new();
        let mut next_report = *t + 50 * MS;
        let mut n = 0u32;
        let start = *t;
        while *t < end {
            let bps = f64::from(rate.target());
            let gap = Duration::from_secs_f64(1200.0 * 8.0 / bps);
            let sent_us = t.duration_since(start).as_micros() as i64;
            let serve = (1200.0 * 8.0 / link * 1e6) as i64;
            free = free.max(sent_us) + serve;
            n += 1;
            let lost = loss_every.is_some_and(|k| n.is_multiple_of(k));
            pending.push(Report {
                sent: *t,
                size: 1200,
                came: (!lost).then_some(free + 20_000),
                resent: false,
            });
            *t += gap;
            if *t >= next_report {
                let now_us = t.duration_since(start).as_micros() as i64;
                let (ready, later): (Vec<_>, Vec<_>) = pending
                    .drain(..)
                    .partition(|r| r.came.is_none_or(|c| c <= now_us));
                pending = later;
                rate.report(&ready, bps, Some(40 * MS), *t);
                next_report = *t + 50 * MS;
            }
        }
    }

    #[test]
    fn the_estimate_falls_to_a_path_that_carries_less_and_stays_near_it() {
        let (mut t, mut seen) = (Instant::now(), Vec::new());
        let mut rate = Rate::new();
        run(&mut rate, &mut t, 5e6, 5, None);
        for _ in 0..20 {
            run(&mut rate, &mut t, 5e6, 1, None);
            seen.push(rate.target());
        }
        let (low, high) = (seen.iter().min().unwrap(), seen.iter().max().unwrap());
        assert!(*low >= 3_500_000 && *high <= 5_500_000, "{seen:?}");
    }

    #[test]
    fn a_free_path_keeps_the_estimate_and_heavy_loss_cuts_it() {
        let mut t = Instant::now();
        let mut rate = Rate::new();
        run(&mut rate, &mut t, 100e6, 3, None);
        let before = rate.target();
        assert!(before > 8_000_000, "{before}");
        run(&mut rate, &mut t, 100e6, 2, Some(5));
        // Each cut takes a tenth, at most once in 300 ms and an RTT.
        let after = rate.target();
        assert!(
            f64::from(after) < f64::from(before) * 0.7,
            "{before} to {after}"
        );
    }

    /// Where a round trip takes 650 ms and an eighth of the estimate comes: on
    /// a path that took 50 ms the share fills a long queue, and one that
    /// always took 600 ms, as by satellite, had a short stall.
    #[test]
    fn only_a_long_queue_takes_the_estimate_to_what_comes_at_once() {
        for (least, target) in [(50, 850_000), (600, 6_800_000)] {
            let (now, mut rate) = (Instant::now(), Rate::new());
            rate.report(&[], START, Some(least * MS), now);
            rate.decrease(Some(1e6), START, 650 * MS, now);
            assert_eq!(rate.target(), target, "{least} ms");
        }
    }

    /// The watcher's clock says what came of late. One that stands still,
    /// or a report that comes again and again, makes this end keep no more
    /// than the fastest share needs.
    #[test]
    fn reports_on_a_clock_that_stands_still_keep_a_bounded_number() {
        let (now, mut rate) = (Instant::now(), Rate::new());
        for _ in 0..100 {
            let again = [(); 579].map(|()| Report {
                sent: now,
                size: 1200,
                came: Some(0),
                resent: false,
            });
            rate.report(&again, START, None, now);
        }
        assert!(rate.came.len() <= 10_000, "{}", rate.came.len());
    }

    #[test]
    fn a_cap_holds_the_estimate() {
        let mut rate = Rate::new();
        rate.cap(2_000_000);
        assert_eq!(rate.target(), 2_000_000);
        rate.halve(START, Instant::now());
        assert_eq!(rate.target(), 1_000_000);
    }
}
