//! Whether a sharer's lane goes straight to its watcher or through the
//! server's relay, by what each carried. A lane whose straight estimate
//! stays under what the relay carries tries the relay, and keeps it only
//! if it carries more, or the straight path carried less than the share's
//! floor. A lane on a relay it kept tries the straight path again after a
//! wait. The wait doubles each time a trial fails: the relay never opened,
//! as to a v0.2.0 watcher that punches no relay while it has a path, it
//! carried no more, or the straight path did not hold. So a path that
//! stays bad does not swing the picture back and forth.

use std::time::Duration;

use tokio::time::Instant;

use super::{RELAY_WAIT, RETRY};

/// How long a straight estimate stays under what the relay carries before
/// the lane tries the relay, and how long it tries the relay before it
/// weighs the two: a dip of a few seconds, and the climb after it, is no
/// path that stays slow.
const WEIGH: Duration = Duration::from_secs(10);
/// The longest a lane keeps a relay that carried more before it tries
/// the straight path again.
const MOST_WAIT: Duration = Duration::from_secs(300);
/// What each path carried is its estimate, smoothed over about this long.
const SMOOTHING: Duration = Duration::from_secs(2);
/// An estimate this far over its smoothed value climbs after a fall, as
/// a path with room lets it: it shows nothing of what the path carries.
const CLIMB: f64 = 1.3;

/// What the plane does for a lane's route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Ask the server to relay the lane.
    Ask,
    /// No path through the relay opened: give the relay back.
    Unask,
    /// Keep the relay: try the straight path again at this time.
    Keep(Instant),
    /// The relay carried no more: go back to the straight path.
    GiveBack,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    /// No trial under way: it may try the relay from `from`.
    Idle { from: Instant },
    /// It asked for the relay as the straight path carried `straight`,
    /// under the floor of the smallest layer if `slow`, and moves there
    /// once a path through it opens, by `until`.
    Asked {
        straight: f64,
        slow: bool,
        until: Instant,
    },
    /// On the relay since `since`, after the straight path carried
    /// `straight`, under the floor if `slow`.
    Trying {
        straight: f64,
        slow: bool,
        since: Instant,
    },
    /// On the relay it kept, as the straight path carried less: `straight`.
    /// It tries the straight path again at `until`.
    Kept { straight: f64, until: Instant },
    /// Back on the straight path since `since`, from a relay it kept. If
    /// it tries the relay again within `RETRY`, the straight path did not
    /// hold.
    Returned { since: Instant },
}

pub struct Route {
    stage: Stage,
    /// Since when the straight estimate has stayed under what the relay
    /// carries.
    under: Option<Instant>,
    /// The estimate, smoothed, and when it was last taken in.
    smooth: Option<(f64, Instant)>,
    /// What the relay carried when the lane last tried it.
    relay: Option<f64>,
    /// How long it stays where a trial left it: on a relay it kept, or
    /// straight after one that failed. `RETRY`, doubled for each trial
    /// that failed, up to `MOST_WAIT`.
    wait: Duration,
}

impl Route {
    pub fn new(now: Instant) -> Self {
        Self {
            stage: Stage::Idle { from: now },
            under: None,
            smooth: None,
            relay: None,
            wait: RETRY,
        }
    }

    /// Takes in the lane's `estimate` at `now`, on a straight path or the
    /// relay. `carry` is what the relay would carry of the share and the
    /// floor of the smallest layer, or `None` while no layer encodes or
    /// the server relays none.
    pub fn tick(
        &mut self,
        now: Instant,
        estimate: u32,
        straight: bool,
        carry: Option<(u32, u32)>,
    ) -> Option<Act> {
        let estimate = f64::from(estimate);
        let (smooth, at) = self.smooth.get_or_insert((estimate, now));
        let k = 1.0 - (-(now - *at).as_secs_f64() / SMOOTHING.as_secs_f64()).exp();
        (*smooth, *at) = (*smooth + k * (estimate - *smooth), now);
        let smooth = *smooth;
        if let Stage::Returned { since } = self.stage
            && now >= since + RETRY
        {
            (self.stage, self.wait) = (Stage::Idle { from: now }, RETRY);
        }
        match self.stage {
            Stage::Idle { .. } | Stage::Returned { .. } => {
                // Under the floor, a lane asks before the share would stop
                // going to it, climbing or not.
                let under = carry.is_some_and(|(target, least)| {
                    let target = f64::from(target);
                    let relay = self.relay.map_or(target, |r| r.min(target));
                    estimate < f64::from(least) || estimate < relay && estimate <= smooth * CLIMB
                });
                let under = straight && under;
                if !under {
                    self.under = None;
                    return None;
                }
                let since = *self.under.get_or_insert(now);
                if now < self.asks_at(since) {
                    return None;
                }
                if matches!(self.stage, Stage::Returned { .. }) {
                    self.wait = (self.wait * 2).min(MOST_WAIT);
                }
                let until = now + RELAY_WAIT;
                let slow = carry.is_some_and(|(_, least)| smooth < f64::from(least));
                self.stage = Stage::Asked {
                    straight: smooth,
                    slow,
                    until,
                };
                Some(Act::Ask)
            }
            Stage::Asked { until, .. } if now >= until => {
                self.stage = Stage::Idle {
                    from: self.failed(now),
                };
                self.under = None;
                Some(Act::Unask)
            }
            Stage::Trying {
                straight,
                slow,
                since,
            } if now >= since + WEIGH => {
                self.relay = Some(smooth);
                // A straight path under the floor carries no share, and
                // through the relay a share of one layer shrinks, as does
                // its floor: the relay stays, and the share stops going to
                // the watcher only if the relay too stays under the floor.
                if smooth > straight || slow {
                    let until = now + self.wait;
                    self.stage = Stage::Kept { straight, until };
                    Some(Act::Keep(until))
                } else {
                    self.stage = Stage::Idle {
                        from: self.failed(now),
                    };
                    Some(Act::GiveBack)
                }
            }
            _ => None,
        }
    }

    /// A trial failed at `now`: when the lane may try again. The next
    /// that fails waits twice as long.
    fn failed(&mut self, now: Instant) -> Instant {
        let from = now + self.wait;
        self.wait = (self.wait * 2).min(MOST_WAIT);
        from
    }

    /// When an estimate under what the relay carries since `since` has
    /// it ask.
    fn asks_at(&self, since: Instant) -> Instant {
        match self.stage {
            Stage::Idle { from } => (since + WEIGH).max(from),
            _ => since + WEIGH,
        }
    }

    /// The lane moved onto the relay.
    pub fn moved_to_relay(&mut self, now: Instant) {
        (self.under, self.smooth) = (None, None);
        if let Stage::Asked { straight, slow, .. } = self.stage {
            self.stage = Stage::Trying {
                straight,
                slow,
                since: now,
            };
        }
    }

    /// The lane moved onto a straight path.
    pub fn moved_straight(&mut self, now: Instant) {
        (self.under, self.smooth) = (None, None);
        self.stage = match self.stage {
            Stage::Kept { .. } => Stage::Returned { since: now },
            Stage::Asked { .. } | Stage::Trying { .. } => Stage::Idle { from: now },
            stage => stage,
        };
    }

    /// The relay's bitrate changed: what it carried says nothing of it.
    pub fn forget_relay(&mut self) {
        self.relay = None;
    }

    /// What the straight path carried, while the lane asks for the relay
    /// or keeps it: a move between the two starts its estimate there, so
    /// a path that carries less loses no keyframes while it falls.
    pub fn carried(&self) -> Option<u32> {
        match self.stage {
            Stage::Asked { straight, .. } | Stage::Kept { straight, .. } => Some(straight as u32),
            _ => None,
        }
    }

    /// Whether it waits for a path through the relay it asked for.
    pub fn asked(&self) -> bool {
        matches!(self.stage, Stage::Asked { .. })
    }

    /// Whether it tries the relay: a lane too slow for the share stays
    /// until it weighed the two paths.
    pub fn tries(&self) -> bool {
        matches!(self.stage, Stage::Asked { .. } | Stage::Trying { .. })
    }

    /// Until when it stays on the relay, while it does.
    pub fn holds_until(&self) -> Option<Instant> {
        match self.stage {
            Stage::Trying { since, .. } => Some(since + WEIGH),
            Stage::Kept { until, .. } => Some(until),
            _ => None,
        }
    }

    /// When it has work next.
    pub fn deadline(&self) -> Option<Instant> {
        match self.stage {
            Stage::Idle { .. } | Stage::Returned { .. } => self.under.map(|s| self.asks_at(s)),
            Stage::Asked { until, .. } => Some(until),
            Stage::Trying { since, .. } => Some(since + WEIGH),
            Stage::Kept { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: Duration = Duration::from_millis(100);
    const CARRY: Option<(u32, u32)> = Some((2_250_000, 222_000));

    /// Ticks every 100 ms for `secs` at `estimate`, and gives each act.
    fn run(r: &mut Route, t: &mut Instant, secs: u64, estimate: u32, straight: bool) -> Vec<Act> {
        let mut acts = Vec::new();
        for _ in 0..secs * 10 {
            *t += TICK;
            acts.extend(r.tick(*t, estimate, straight, CARRY));
        }
        acts
    }

    #[test]
    fn a_straight_path_at_what_the_relay_carries_never_asks() {
        let mut t = Instant::now();
        let mut r = Route::new(t);
        assert_eq!(run(&mut r, &mut t, 600, 2_250_000, true), []);
        assert_eq!(run(&mut r, &mut t, 600, 2_250_000, true), []);
    }

    #[test]
    fn a_slow_straight_path_asks_after_10_s_and_keeps_a_relay_that_carries_more() {
        let mut t = Instant::now();
        let mut r = Route::new(t);
        assert_eq!(run(&mut r, &mut t, 10, 1_000_000, true), []);
        assert_eq!(run(&mut r, &mut t, 1, 1_000_000, true), [Act::Ask]);
        r.moved_to_relay(t);
        assert_eq!(r.holds_until(), Some(t + WEIGH));
        assert_eq!(
            run(&mut r, &mut t, 10, 2_250_000, false),
            [Act::Keep(t + RETRY)]
        );
    }

    #[test]
    fn a_relay_that_carries_less_goes_back_and_is_not_asked_again_above_it() {
        let mut t = Instant::now();
        let mut r = Route::new(t);
        assert_eq!(run(&mut r, &mut t, 11, 1_500_000, true), [Act::Ask]);
        r.moved_to_relay(t);
        assert_eq!(run(&mut r, &mut t, 10, 1_000_000, false), [Act::GiveBack]);
        r.moved_straight(t);
        assert_eq!(run(&mut r, &mut t, 600, 1_500_000, true), []);
        let acts = run(&mut r, &mut t, 11, 900_000, true);
        assert_eq!(acts, [Act::Ask], "slower than the relay was");
    }

    /// A share of one layer at 1080p has a floor of 1.5 Mbit/s; through
    /// the relay it shrinks to 720p, whose floor is 0.89 Mbit/s.
    #[test]
    fn a_relay_is_kept_for_a_straight_path_under_the_floor() {
        let mut t = Instant::now();
        let mut r = Route::new(t);
        let run = |r: &mut Route, t: &mut Instant, secs, estimate, straight, least| {
            let mut acts = Vec::new();
            for _ in 0..secs * 10 {
                *t += TICK;
                acts.extend(r.tick(*t, estimate, straight, Some((2_250_000, least))));
            }
            acts
        };
        assert_eq!(
            run(&mut r, &mut t, 11, 1_300_000, true, 1_500_000),
            [Act::Ask]
        );
        r.moved_to_relay(t);
        let acts = run(&mut r, &mut t, 10, 1_000_000, false, 890_000);
        assert_eq!(acts, [Act::Keep(t + RETRY)]);
    }

    /// As with a v0.2.0 watcher, which punches no relay while it has a
    /// path: each trial fails, and the next waits twice as long.
    #[test]
    fn no_path_through_the_relay_gives_it_back_and_asks_again_ever_more_rarely() {
        let mut t = Instant::now();
        let mut r = Route::new(t);
        let mut acts = Vec::new();
        for _ in 0..1200 * 10 {
            t += TICK;
            acts.extend(r.tick(t, 1_000_000, true, CARRY).map(|a| (a, t)));
        }
        let waits: Vec<_> = (acts.windows(2))
            .filter_map(|w| match w {
                [(Act::Unask, from), (Act::Ask, to)] => Some((*to - *from).as_secs()),
                [(Act::Ask, from), (Act::Unask, to)] => {
                    assert_eq!(*to - *from, RELAY_WAIT);
                    None
                }
                _ => panic!("{w:?}"),
            })
            .collect();
        assert_eq!(waits, [30, 60, 120, 240, 300, 300]);
    }

    #[test]
    fn each_relay_given_back_doubles_the_wait_for_the_next_trial() {
        let mut t = Instant::now();
        let mut r = Route::new(t);
        assert_eq!(run(&mut r, &mut t, 11, 1_000_000, true), [Act::Ask]);
        // Each relay carries less than the straight path, which then
        // falls under what the relay carried.
        for (wait, relay, straight) in [(30, 900, 800), (60, 700, 600), (120, 500, 400)] {
            r.moved_to_relay(t);
            let acts = run(&mut r, &mut t, 10, relay * 1000, false);
            assert_eq!(acts, [Act::GiveBack], "{wait}");
            r.moved_straight(t);
            let straight = straight * 1000;
            assert_eq!(run(&mut r, &mut t, wait - 1, straight, true), [], "{wait}");
            assert_eq!(run(&mut r, &mut t, 2, straight, true), [Act::Ask], "{wait}");
        }
    }

    /// A straight path that stays bad: each return to it fails, and the
    /// relay is kept twice as long each time, up to 5 min.
    #[test]
    fn the_wait_doubles_while_the_straight_path_fails_and_resets_once_it_holds() {
        let mut t = Instant::now();
        let mut r = Route::new(t);
        let mut kept = Vec::new();
        run(&mut r, &mut t, 11, 1_000_000, true);
        for _ in 0..6 {
            r.moved_to_relay(t);
            let acts = run(&mut r, &mut t, 10, 2_250_000, false);
            let [Act::Keep(until)] = acts[..] else {
                panic!("{acts:?}")
            };
            kept.push((until - t).as_secs());
            t = until;
            r.moved_straight(t);
            assert_eq!(run(&mut r, &mut t, 11, 1_000_000, true), [Act::Ask]);
        }
        assert_eq!(kept, [30, 60, 120, 240, 300, 300]);
        r.moved_to_relay(t);
        let acts = run(&mut r, &mut t, 10, 2_250_000, false);
        let [Act::Keep(until)] = acts[..] else {
            panic!("{acts:?}")
        };
        t = until;
        r.moved_straight(t);
        assert_eq!(run(&mut r, &mut t, 30, 8_000_000, true), [], "it holds");
        assert_eq!(run(&mut r, &mut t, 11, 1_000_000, true), [Act::Ask]);
        r.moved_to_relay(t);
        let acts = run(&mut r, &mut t, 10, 2_250_000, false);
        assert_eq!(acts, [Act::Keep(t + RETRY)], "the wait starts over");
    }

    /// An estimate that climbs back after a deep dip of 4 s, and 3 s held
    /// at what came in it, stays under what the relay carries for 13 s:
    /// no sign the path stays slow.
    #[test]
    fn a_climb_after_a_dip_asks_for_no_relay() {
        let mut t = Instant::now();
        let mut r = Route::new(t);
        run(&mut r, &mut t, 10, 8_000_000, true);
        assert_eq!(run(&mut r, &mut t, 7, 400_000, true), []);
        let mut estimate = 400_000.0;
        let mut acts = Vec::new();
        while estimate < 8e6 {
            estimate *= 1.3f64.powf(TICK.as_secs_f64());
            t += TICK;
            acts.extend(r.tick(t, estimate as u32, true, CARRY));
        }
        assert_eq!(acts, []);
    }

    #[test]
    fn no_layer_no_trial() {
        let mut t = Instant::now();
        let mut r = Route::new(t);
        for _ in 0..600 {
            t += TICK;
            assert_eq!(r.tick(t, 100_000, true, None), None);
        }
    }
}
