//! 网络: the link of a server over the last 10 minutes or hour, as its
//! panel draws it, with the numbers under the chart. Points, numbers and
//! times follow this device's clock, so a drop takes the time it took and
//! a sleep shows as time with no data.

use std::ops::Range;

use howl_client::LinkMark;

use crate::language::Word;
use crate::scene::{Loss, poor_latency};
use crate::{scene, strings};

/// Points on the chart, whatever its span.
pub const POINTS: usize = 60;
/// The top of the latency scale at most. One ping can take seconds, as
/// when TCP sends it again or the server stops reading for a while;
/// a scale that high would flatten every other point to the bottom, so
/// a point above draws at the top and its tip tells the value.
pub const LATENCY_CAP_MS: u32 = 1000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Span {
    /// A point per 10 s: per ping.
    #[default]
    TenMinutes,
    /// A point per minute.
    Hour,
}

impl Span {
    /// The time one point covers.
    pub fn step_ms(self) -> u64 {
        match self {
            Span::TenMinutes => 10_000,
            Span::Hour => 60_000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Point {
    /// No round trip and no drop: before the history, or while this
    /// device slept.
    Unknown,
    /// No round trip: the link was down.
    Down,
    /// The mean of the round trips, and of the voice due, the share lost;
    /// no loss under `LOSS_MIN_DUE` due.
    Up { rtt_ms: u32, loss: Option<Loss> },
}

impl Point {
    pub fn rtt_ms(self) -> Option<u32> {
        match self {
            Point::Up { rtt_ms, .. } => Some(rtt_ms),
            _ => None,
        }
    }

    pub fn loss(self) -> Option<Loss> {
        match self {
            Point::Up { loss, .. } => loss,
            _ => None,
        }
    }

    /// The loss to show, rounded.
    pub fn loss_permille(self) -> Option<u32> {
        self.loss().map(Loss::permille)
    }
}

/// What the network panel draws for one span. The numbers cover the
/// span's marks: a round trip's are `None` without a round trip, the
/// loss under `LOSS_MIN_DUE` due in all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkTrend {
    pub span: Span,
    /// When the oldest point starts, by this device's clock. Each point
    /// covers `span.step_ms()`. The newest holds the last round trip, or
    /// the time a ping is missed since; now, while the link is down.
    pub start_ms: u64,
    /// `POINTS` of them, oldest first.
    pub points: Vec<Point>,
    /// Each time the link was down within the span, by this device's
    /// clock; one still down lasts to the span's end.
    pub downs: Vec<Range<u64>>,
    /// The last ping's round trip; `None` while the link is down or before
    /// the first ping.
    pub now_ms: Option<u32>,
    pub avg_ms: Option<u32>,
    pub peak_ms: Option<u32>,
    /// The mean change between round trips one after the other.
    pub jitter_ms: Option<u32>,
    /// Of the voice due over the span, the share lost, rounded: `None`
    /// under `LOSS_MIN_DUE` due, though each point has less.
    pub loss_avg_permille: Option<u32>,
    /// Each time the link was down.
    pub reconnects: u32,
    /// The top of the latency scale: 200 ms, or the highest point rounded
    /// up to `grid_ms`, at most `LATENCY_CAP_MS`.
    pub ceiling_ms: u32,
    /// Between two lines of the latency grid: 100 ms, or 200 ms over a
    /// scale of 400 ms, so the lines never crowd.
    pub grid_ms: u32,
    /// The top of the loss scale: 10 %, or the highest point rounded up
    /// to 5 %.
    pub loss_ceiling_permille: u32,
}

/// One point's round trips and voice.
#[derive(Clone, Copy, Default)]
struct Bucket {
    rtt_sum: u64,
    rtts: u64,
    due: u64,
    lost: u64,
}

impl LinkTrend {
    /// The trend of `marks`, oldest first, at `now_ms`.
    pub fn of(marks: &[LinkMark], span: Span, now_ms: u64) -> LinkTrend {
        let step = span.step_ms();
        // The newest point centres on the newest round trip. A ping comes
        // once a point in the 10 minutes, so none falls on a point's edge
        // and leaves a point empty; while none comes, the points move on
        // by whole points: on a link that is up, only once the time of a
        // whole point passed with none, so the wait for the next ping
        // leaves the newest point in place; on one that is down, at once,
        // to hold the drop.
        let newest = marks.iter().rev().find(|m| m.rtt_ms().is_some());
        let anchor = newest.map_or(now_ms, |m| m.at_ms()) + step / 2;
        let late = now_ms.saturating_sub(anchor);
        let moved = match marks.last() {
            Some(LinkMark::Dropped { .. }) => late.div_ceil(step),
            _ => late / step,
        };
        let end = anchor + moved * step;
        let start = end.saturating_sub(POINTS as u64 * step);
        let within = |at: u64| (start..end).contains(&at);

        let mut buckets = [Bucket::default(); POINTS];
        let (mut rtts, mut changes, mut due, mut lost) = (Vec::new(), Vec::new(), 0u64, 0u64);
        let mut downs: Vec<Range<u64>> = Vec::new();
        let mut down_from = None;
        let mut before = None;
        for mark in marks {
            let at = mark.at_ms();
            match *mark {
                LinkMark::Pong {
                    rtt_ms,
                    due: d,
                    lost: l,
                    ..
                } => {
                    if let Some(from) = down_from.take() {
                        downs.push(from..at);
                    }
                    if within(at) {
                        let b = &mut buckets[((at - start) / step) as usize];
                        b.rtt_sum += u64::from(rtt_ms);
                        b.rtts += 1;
                        (b.due, b.lost) = (b.due + u64::from(d), b.lost + u64::from(l));
                        (due, lost) = (due + u64::from(d), lost + u64::from(l));
                        rtts.push(u32::from(rtt_ms));
                        if let Some(was) = before {
                            changes.push(rtt_ms.abs_diff(was).into());
                        }
                    }
                    before = within(at).then_some(rtt_ms);
                }
                LinkMark::Dropped { .. } => {
                    down_from = down_from.or(Some(at));
                    before = None;
                }
            }
        }
        downs.extend(down_from.map(|from| from..end));
        let downs: Vec<_> = (downs.into_iter())
            .filter(|d| d.start < end && d.end > start)
            .map(|d| d.start.max(start)..d.end.min(end))
            .collect();

        let points: Vec<_> = (buckets.iter().enumerate())
            .map(|(i, b)| {
                let from = start + i as u64 * step;
                match b.rtts {
                    0 if downs.iter().any(|d| d.start < from + step && d.end > from) => Point::Down,
                    0 => Point::Unknown,
                    n => Point::Up {
                        rtt_ms: ((b.rtt_sum + n / 2) / n) as u32,
                        loss: Loss::of(b.lost, b.due),
                    },
                }
            })
            .collect();
        let top = |of: fn(Point) -> Option<u32>| points.iter().filter_map(|p| of(*p)).max();
        let rtt_top = top(Point::rtt_ms).unwrap_or(0).clamp(200, LATENCY_CAP_MS);
        let grid_ms = if rtt_top <= 400 { 100 } else { 200 };
        let loss_ceiling = top(Point::loss_permille).unwrap_or(0).div_ceil(50) * 50;
        LinkTrend {
            span,
            start_ms: start,
            now_ms: marks.last().and_then(|m| m.rtt_ms()).map(u32::from),
            avg_ms: mean(rtts.iter().copied()),
            peak_ms: rtts.iter().copied().max(),
            jitter_ms: mean(changes.into_iter()),
            loss_avg_permille: Loss::of(lost, due).map(Loss::permille),
            reconnects: downs.len() as u32,
            ceiling_ms: rtt_top.div_ceil(grid_ms) * grid_ms,
            grid_ms,
            loss_ceiling_permille: loss_ceiling.max(100),
            downs,
            points,
        }
    }
}

/// One of the numbers under the chart: its name, its value and its unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stat {
    pub label: Word,
    pub value: String,
    pub unit: String,
}

/// The lines of the tip over a point: its round trip, its loss, and
/// when it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tip {
    pub value: String,
    pub loss: String,
    pub time: String,
    pub poor: bool,
}

impl LinkTrend {
    /// The round trip now, as the panel's large number.
    pub fn now(&self) -> String {
        known(self.now_ms.map(|ms| ms.to_string()))
    }

    /// 平均延迟, 抖动, 丢包 and 重连, in that order.
    pub fn stats(&self) -> [Stat; 4] {
        let stat = |label, value, unit: &str| Stat {
            label,
            value,
            unit: unit.to_owned(),
        };
        let ms = |v: Option<u32>| known(v.map(|v| v.to_string()));
        [
            stat(strings::AVG_LATENCY, ms(self.avg_ms), strings::MS),
            stat(strings::JITTER, ms(self.jitter_ms), strings::MS),
            stat(
                strings::PACKET_LOSS,
                known(self.loss_avg_permille.map(strings::tenths)),
                strings::PERCENT,
            ),
            stat(
                strings::RECONNECTS,
                self.reconnects.to_string(),
                &strings::times(self.reconnects),
            ),
        ]
    }

    /// The chart for a screen reader: the stats with the peak.
    pub fn summary(&self) -> String {
        let ms = |v: Option<u32>| known(v.map(strings::round_trip));
        let loss = self.loss_avg_permille.map(strings::percent);
        strings::link_summary(
            &ms(self.avg_ms),
            &ms(self.peak_ms),
            &known(loss),
            self.reconnects,
        )
    }

    /// The tip over point `index`, at its middle by this device's clock,
    /// or at `now_ms` if that is earlier.
    pub fn tip(&self, index: usize, now_ms: u64) -> Tip {
        let point = self.points.get(index).copied().unwrap_or(Point::Unknown);
        let value = match (point, self.span) {
            (Point::Up { rtt_ms, .. }, Span::TenMinutes) => strings::round_trip(rtt_ms),
            (Point::Up { rtt_ms, .. }, Span::Hour) => strings::mean_round_trip(rtt_ms),
            (Point::Down, _) => strings::GAP_POINT.get().to_owned(),
            (Point::Unknown, _) => strings::NOT_KNOWN.to_owned(),
        };
        let step = self.span.step_ms();
        let at = (self.start_ms + index as u64 * step + step / 2).min(now_ms);
        Tip {
            value,
            loss: strings::loss_of(&known(point.loss_permille().map(strings::percent))),
            time: match self.span {
                Span::TenMinutes => scene::clock_seconds(at),
                Span::Hour => scene::clock(at),
            },
            poor: point.rtt_ms().is_some_and(poor_latency),
        }
    }
}

fn known(value: Option<String>) -> String {
    value.unwrap_or_else(|| strings::NOT_KNOWN.to_owned())
}

/// Rounded to the nearest.
fn mean(values: impl Iterator<Item = u32>) -> Option<u32> {
    let (sum, n) = values.fold((0u64, 0u64), |(sum, n), v| (sum + u64::from(v), n + 1));
    (n > 0).then(|| ((sum + n / 2) / n) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::PoorBy;

    /// Some time by this device's clock.
    const T0: u64 = 1_765_000_000_000;

    fn at(s: u64) -> u64 {
        T0 + s * 1000
    }

    fn pong(s: u64, rtt_ms: u16) -> LinkMark {
        heard(s, rtt_ms, 0, 0)
    }

    fn heard(s: u64, rtt_ms: u16, due: u32, lost: u32) -> LinkMark {
        LinkMark::Pong {
            at_ms: at(s),
            rtt_ms,
            due,
            lost,
        }
    }

    fn dropped(s: u64) -> LinkMark {
        LinkMark::Dropped { at_ms: at(s) }
    }

    fn up(rtt_ms: u32, loss: Option<Loss>) -> Point {
        Point::Up { rtt_ms, loss }
    }

    #[test]
    fn ten_minutes_are_a_point_per_10_s_with_the_newest_round_trip_last() {
        let marks: Vec<_> = (0..100).map(|i| pong(i * 10, i as u16)).collect();
        let t = LinkTrend::of(&marks, Span::TenMinutes, at(990) + 300);
        assert_eq!(t.points.len(), POINTS);
        assert_eq!(t.points[0].rtt_ms(), Some(40));
        assert_eq!(t.points[59].rtt_ms(), Some(99));
        assert_eq!(t.avg_ms, Some(70), "40 to 99");
        assert_eq!(
            t.start_ms + 60 * 10_000,
            at(995),
            "the newest in the middle of the last"
        );
        let young = LinkTrend::of(&marks[..3], Span::TenMinutes, at(20));
        assert!(young.points[..57].iter().all(|p| *p == Point::Unknown));
        assert_eq!(young.points[57..], [up(0, None), up(1, None), up(2, None)]);
    }

    /// A drop of 2 s is one reconnect that takes 2 s: the round trips
    /// around it keep their times, and the first stays in the 10 minutes
    /// for 10 minutes.
    #[test]
    fn a_short_drop_keeps_real_time() {
        let mut marks = vec![pong(0, 260), dropped(1)];
        marks.extend((0..59).map(|i| pong(3 + i * 10, 30)));
        let t = LinkTrend::of(&marks, Span::TenMinutes, at(583));
        assert_eq!((t.peak_ms, t.reconnects), (Some(260), 1));
        assert_eq!((t.downs.len(), &t.downs[0]), (1, &(at(1)..at(3))));
        let ups = t.points.iter().filter(|p| p.rtt_ms().is_some()).count();
        assert_eq!(ups, 59, "the round trips at 0 s and 3 s share a point");
        let first = t.points.iter().position(|p| p.rtt_ms().is_some()).unwrap();
        assert_eq!(t.points[first], up(145, None));
        assert_eq!(t.tip(first, at(583)).time, scene::clock_seconds(at(3)));
        marks.push(pong(593, 30));
        let later = LinkTrend::of(&marks, Span::TenMinutes, at(593));
        assert_eq!(
            later.points[0],
            up(145, None),
            "the points move by whole points"
        );
        assert_eq!((later.peak_ms, later.reconnects), (Some(260), 1));
        marks.push(pong(603, 30));
        let gone = LinkTrend::of(&marks, Span::TenMinutes, at(603));
        assert_eq!((gone.peak_ms, gone.reconnects), (Some(30), 0));
    }

    /// The last round trip stays the newest point until the next ping is
    /// missed, so the chart of a healthy link keeps its end; a drop moves
    /// it on at once.
    #[test]
    fn the_wait_for_the_next_ping_leaves_the_newest_point() {
        let mut marks = vec![pong(0, 20), pong(10, 30)];
        let last = |marks: &[LinkMark], s| {
            LinkTrend::of(marks, Span::TenMinutes, at(s)).points[POINTS - 1]
        };
        for s in [10, 17, 20, 24] {
            assert_eq!(last(&marks, s), up(30, None), "{s} s");
        }
        assert_eq!(last(&marks, 25), Point::Unknown, "a ping is missed");
        marks.push(dropped(16));
        assert_eq!(last(&marks, 17), Point::Down);
    }

    /// While this device sleeps nothing is marked: that time has no data,
    /// and the round trips after it keep their own times.
    #[test]
    fn a_sleep_is_time_with_no_data() {
        let mut marks: Vec<_> = (0..10).map(|i| pong(i * 10, 20)).collect();
        marks.extend((0..10).map(|i| pong(400 + i * 10, 40)));
        let t = LinkTrend::of(&marks, Span::TenMinutes, at(490));
        let known: Vec<_> = (t.points.iter().enumerate())
            .filter(|(_, p)| **p != Point::Unknown)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            known,
            [(10..20).collect::<Vec<_>>(), (50..60).collect()].concat()
        );
        assert_eq!(
            (t.reconnects, t.jitter_ms),
            (0, Some(1)),
            "20 to 40 once in 19"
        );
    }

    #[test]
    fn an_hour_is_60_minutes_with_the_loss_of_all_voice_due() {
        let mut marks: Vec<_> = (0..358).map(|i| pong(i * 10, 10)).collect();
        marks[0] = heard(0, 100, 20, 1);
        marks[1] = heard(10, 10, 500, 0);
        let t = LinkTrend::of(&marks, Span::Hour, at(3570));
        assert_eq!(t.points.len(), POINTS);
        assert_eq!(
            t.points[0],
            up(25, Loss::of(1, 520)),
            "(100 + 5 × 10) / 6 in the first minute; 1 of 520"
        );
        assert_eq!(t.points[30], up(10, None));
        assert_eq!(t.loss_avg_permille, Some(2), "not the mean of 50 and 0");
        assert_eq!(Span::Hour.step_ms(), 60_000);
    }

    /// The link down now: no round trip now, and the time down reaches the
    /// span's end, in the hour as in the 10 minutes.
    #[test]
    fn a_link_down_now_is_down_to_the_end_in_both_spans() {
        let marks = [pong(0, 28), dropped(5)];
        for span in [Span::TenMinutes, Span::Hour] {
            let t = LinkTrend::of(&marks, span, at(20));
            let end = t.start_ms + 60 * span.step_ms();
            assert_eq!((t.now_ms, t.reconnects), (None, 1), "{span:?}");
            assert_eq!((t.downs.len(), &t.downs[0]), (1, &(at(5)..end)), "{span:?}");
        }
        let t = LinkTrend::of(&marks, Span::TenMinutes, at(40));
        assert_eq!(
            t.points[55..],
            [
                up(28, None),
                Point::Down,
                Point::Down,
                Point::Down,
                Point::Down
            ]
        );
        assert_eq!(t.tip(58, at(40)).value, "重连中");
    }

    #[test]
    fn the_numbers_cover_the_span_and_skip_what_is_missing() {
        let marks = [
            heard(0, 30, 100, 0),
            pong(10, 50),
            dropped(15),
            heard(40, 40, 100, 10),
            dropped(45),
            heard(60, 10, 100, 5),
        ];
        let t = LinkTrend::of(&marks, Span::TenMinutes, at(60));
        assert_eq!(t.now_ms, Some(10));
        assert_eq!(t.avg_ms, Some(33), "130 / 4");
        assert_eq!(t.peak_ms, Some(50));
        assert_eq!(
            t.jitter_ms,
            Some(20),
            "only 30 to 50 are one after the other"
        );
        assert_eq!(t.loss_avg_permille, Some(50), "15 of 300");
        assert_eq!(t.reconnects, 2);
        assert_eq!(t.downs, [at(15)..at(40), at(45)..at(60)]);
    }

    #[test]
    fn an_empty_history_has_no_numbers_and_the_least_scales() {
        let t = LinkTrend::of(&[], Span::Hour, T0);
        assert!(t.points.iter().all(|p| *p == Point::Unknown));
        assert_eq!(
            (
                t.now_ms,
                t.avg_ms,
                t.peak_ms,
                t.jitter_ms,
                t.loss_avg_permille
            ),
            (None, None, None, None, None)
        );
        assert_eq!(
            (
                t.reconnects,
                t.ceiling_ms,
                t.grid_ms,
                t.loss_ceiling_permille
            ),
            (0, 200, 100, 100)
        );
        assert!(t.downs.is_empty());
    }

    /// The latency scale rounds the highest point up, its grid widens over
    /// 400 ms, and it stops at a second: a slow ping of 3 or 10 s leaves the
    /// scale readable.
    #[test]
    fn the_scales_round_the_highest_point_up_to_a_cap() {
        let scale = |rtt: u16, loss: u32| {
            let t = LinkTrend::of(
                &[heard(0, rtt, 1000, loss), pong(10, 30)],
                Span::TenMinutes,
                at(10),
            );
            (t.ceiling_ms, t.grid_ms, t.loss_ceiling_permille)
        };
        assert_eq!(scale(201, 101), (300, 100, 150));
        assert_eq!(scale(400, 150), (400, 100, 150));
        assert_eq!(scale(401, 0), (600, 200, 100));
        assert_eq!(scale(3000, 0), (1000, 200, 100));
        assert_eq!(scale(10_000, 0), (1000, 200, 100));
    }

    #[test]
    fn the_numbers_read_with_their_units_and_a_dash_when_unknown() {
        let marks = [heard(0, 30, 1000, 12), dropped(5), heard(10, 34, 1000, 0)];
        let t = LinkTrend::of(&marks, Span::TenMinutes, at(10));
        let stats = t.stats().map(|s| (s.label.get(), s.value, s.unit));
        assert_eq!(
            stats,
            [
                ("平均延迟", "32".to_owned(), "ms".to_owned()),
                ("抖动", "—".to_owned(), "ms".to_owned()),
                ("丢包", "0.6".to_owned(), "%".to_owned()),
                ("重连", "1".to_owned(), "次".to_owned()),
            ]
        );
        assert_eq!(t.now(), "34");
        let empty = LinkTrend::of(&[], Span::Hour, T0);
        assert_eq!(empty.now(), "—");
        assert_eq!(
            empty.summary(),
            "近期：平均延迟 —，最高 —，平均丢包 —，重连 0 次"
        );
    }

    #[test]
    fn a_tip_reads_the_point_its_loss_and_its_time() {
        let marks = [heard(0, 160, 1000, 12), dropped(5), pong(20, 28)];
        let t = LinkTrend::of(&marks, Span::TenMinutes, at(20));
        let tip = t.tip(57, at(20));
        assert_eq!(
            (tip.value.as_str(), tip.loss.as_str(), tip.poor),
            ("160 ms", "丢包 1.2%", true)
        );
        assert_eq!(tip.time, scene::clock_seconds(at(0)));
        let gap = t.tip(58, at(20));
        assert_eq!(
            (gap.value.as_str(), gap.loss.as_str()),
            ("重连中", "丢包 —")
        );
        assert_eq!(t.tip(59, at(20)).time, scene::clock_seconds(at(20)));
        assert_eq!(t.tip(0, at(20)).value, "—", "before the history");
        let hour = LinkTrend::of(&[pong(0, 28)], Span::Hour, at(0));
        let tip = hour.tip(59, at(0));
        assert_eq!(
            (tip.value.as_str(), tip.time),
            ("平均 28 ms", scene::clock(at(0)))
        );
    }

    #[test]
    fn poor_is_above_150_ms_and_above_5_percent() {
        assert!(!poor_latency(150) && poor_latency(151));
        let loss = |lost| Loss::of(lost, 1000);
        assert_eq!(PoorBy::of(150, loss(50)), None);
        assert_eq!(PoorBy::of(150, None), None);
        assert_eq!(PoorBy::of(151, loss(0)), Some(PoorBy::Latency));
        assert_eq!(PoorBy::of(30, loss(51)), Some(PoorBy::Loss(51)));
        assert_eq!(
            PoorBy::of(151, loss(51)),
            Some(PoorBy::Latency),
            "latency first"
        );
        // Over 5 % by a hair is poor, though it shows as 5.0 %.
        for due in [495, 496] {
            assert!(Loss::of(25, due).is_some_and(Loss::poor), "25 of {due}");
        }
        assert!(!Loss::of(25, 500).is_some_and(Loss::poor));
    }

    /// A few datagrams in a point, as in a call that is mostly silence,
    /// tell no loss: one lost of 4 is no 25 % loss. Together the points
    /// may have enough.
    #[test]
    fn a_loss_needs_a_second_of_voice() {
        let marks: Vec<_> = (0..30).map(|i| heard(i * 10, 30, 4, 1)).collect();
        let t = LinkTrend::of(&marks, Span::TenMinutes, at(290));
        assert!(t.points.iter().all(|p| p.loss_permille().is_none()));
        assert_eq!(t.loss_avg_permille, Some(250), "30 of 120");
        assert_eq!(t.tip(59, at(290)).loss, "丢包 —");
        let few = LinkTrend::of(&marks[..12], Span::TenMinutes, at(110));
        assert_eq!(few.loss_avg_permille, None, "12 of 48");
        let enough = LinkTrend::of(&[heard(0, 30, 50, 3)], Span::TenMinutes, at(0));
        assert_eq!(enough.points[59].loss_permille(), Some(60));
        assert_eq!(Loss::of(0, 49), None);
    }
}
