//! The budgets of what clients send. A request beyond its budget waits;
//! a voice datagram beyond its own is dropped.

use std::collections::VecDeque;
use std::time::Duration;

use tokio::time::Instant;

/// At most `limit` in any `window`: requests, or the bytes they cost.
/// Unlike a bucket, which refills while it lends, it never lets more than
/// `limit` go within one window.
pub struct Window {
    limit: usize,
    window: Duration,
    /// What was spent and when, oldest first; only the last window's count.
    spent: VecDeque<(Instant, usize)>,
    total: usize,
}

impl Window {
    pub fn new(limit: usize, window: Duration) -> Self {
        Self {
            limit,
            window,
            spent: VecDeque::new(),
            total: 0,
        }
    }

    /// The first time `cost` fits, after every spend before; `None` when
    /// that is `now`.
    pub fn wait(&self, cost: usize, now: Instant) -> Option<Instant> {
        let cost = cost.min(self.limit);
        let mut at = self.spent.back().map_or(now, |(last, _)| now.max(*last));
        let mut counts = self.total;
        for &(t, n) in &self.spent {
            if t + self.window > at {
                if counts + cost <= self.limit {
                    break;
                }
                at = t + self.window;
            }
            counts -= n;
        }
        (at > now).then_some(at)
    }

    /// Spends `cost` at `at`, which is no earlier than any spend before.
    pub fn spend(&mut self, cost: usize, at: Instant) {
        while let Some(&(t, n)) = self.spent.front()
            && t + self.window <= at
        {
            self.spent.pop_front();
            self.total -= n;
        }
        let cost = cost.min(self.limit);
        self.spent.push_back((at, cost));
        self.total += cost;
    }
}

/// A token bucket, kept as the time at which it is full again, so a take
/// costs one comparison. It holds `burst`: what it lends may run that far
/// ahead of the clock.
pub struct Bucket {
    burst: Duration,
    /// `None` before the first take.
    full: Option<Instant>,
}

impl Bucket {
    pub fn new(burst: Duration) -> Self {
        Self { burst, full: None }
    }

    /// When the bucket is full again once it lends `cost` at `now`.
    fn after(&self, cost: Duration, now: Instant) -> Instant {
        self.full.map_or(now, |at| at.max(now)) + cost
    }

    /// Takes `cost` and returns when it may go: now, or once the bucket
    /// has refilled that far, after all it lent before.
    pub fn take(&mut self, cost: Duration, now: Instant) -> Instant {
        let full = self.after(cost, now);
        self.full = Some(full);
        if full <= now + self.burst {
            now
        } else {
            full - self.burst
        }
    }

    /// Whether the bucket is full at `now`: it has lent nothing that
    /// counts any more.
    pub fn full(&self, now: Instant) -> bool {
        self.full.is_none_or(|at| at <= now)
    }

    /// Takes `cost` if it fits now; false, taking nothing, when it would
    /// overdraw.
    pub fn try_take(&mut self, cost: Duration, now: Instant) -> bool {
        let full = self.after(cost, now);
        let fits = full <= now + self.burst;
        if fits {
            self.full = Some(full);
        }
        fits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Window {
        /// Spends `cost` at the first time it fits, and returns it.
        fn reserve(&mut self, cost: usize, now: Instant) -> Instant {
            let at = self.wait(cost, now).unwrap_or(now);
            self.spend(cost, at);
            at
        }
    }

    #[test]
    fn a_reserve_beyond_the_burst_waits_for_the_window() {
        let now = Instant::now();
        let window = Duration::from_secs(60);
        let mut pace = Window::new(2, window);
        assert_eq!(pace.reserve(1, now), now);
        assert_eq!(pace.wait(1, now), None);
        assert_eq!(pace.reserve(1, now), now);
        assert_eq!(pace.wait(1, now), Some(now + window));
        assert_eq!(pace.reserve(1, now), now + window);
        assert_eq!(pace.reserve(1, now), now + window);
        assert_eq!(pace.reserve(1, now), now + 2 * window);
    }

    #[test]
    fn a_window_never_lets_more_than_its_limit_go_within_one_window() {
        let now = Instant::now();
        let window = Duration::from_secs(60);
        let mut gets = Window::new(100, window);
        assert_eq!(gets.reserve(100, now), now);
        // Half the window later, a refilling bucket would let half go.
        let half = now + window / 2;
        assert_eq!(gets.reserve(50, half), now + window);
        assert_eq!(gets.reserve(50, half), now + window);
        assert_eq!(gets.reserve(1, half), now + window + window);
    }

    #[test]
    fn a_bucket_lets_its_burst_go_and_then_its_rate() {
        let now = Instant::now();
        let secs = Duration::from_secs;
        let mut bucket = Bucket::new(secs(10));
        assert_eq!(bucket.take(secs(10), now), now);
        assert!(!bucket.try_take(secs(1), now), "it would overdraw");
        assert_eq!(bucket.take(secs(1), now), now + secs(1));
        assert_eq!(bucket.take(secs(1), now), now + secs(2));
        assert!(!bucket.full(now + secs(11)));
        let later = now + secs(30);
        assert!(bucket.full(later));
        assert!(bucket.try_take(secs(10), later), "refilled to the burst");
        assert_eq!(bucket.take(secs(1), later), later + secs(1));
    }
}
