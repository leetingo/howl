//! The watcher's end of a lane: what it tells the sharer of the datagrams
//! that came and those it misses, and the frames it puts back together.

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use howl_proto::{
    Codec, Feedback, Fragment, MAX_FRAGMENT, MAX_NACK, MAX_REPORT, Nack, Packet, TICK,
    feedback_entry, nack_entry,
};
use tokio::time::Instant;

use crate::video::VideoFrame;

/// A frame still missing fragments this long after its newest one came is
/// lost: what a resend has not brought by then comes too late to show.
pub const FRAME_DEADLINE: Duration = Duration::from_millis(200);
/// A frame whose fragments keep coming, as a large keyframe's do at the
/// pacer's rate, is lost this long after its first all the same.
const FRAME_LONGEST: Duration = Duration::from_secs(1);
/// How often the watcher reports while datagrams come.
const REPORT_EVERY: Duration = Duration::from_millis(50);
/// How often a missing datagram is asked for again, and how often at most.
const NACK_AGAIN: Duration = Duration::from_millis(50);
const NACK_TRIES: u8 = 3;
/// The most datagrams a jump in sequence numbers counts as missing: past
/// it, the frames they held are past their deadline anyway.
const MOST_MISSING: u64 = 512;
/// The most datagrams the reports of one turn cover, the newest ones. The
/// sharer picks the numbers, so a jump must not make a report of each in
/// between. At the highest bitrate fewer go between two reports.
const MOST_REPORTED: u64 = 16 * MAX_REPORT as u64;
/// The most frames held at once, as fragments of each come: more than come
/// in `FRAME_DEADLINE` at 120 fps, so a frame has that long for a resend.
const MOST_FRAMES: usize = 32;
const _: () = assert!(MOST_FRAMES as u128 * 1000 > FRAME_DEADLINE.as_millis() * 120);
/// The frames whose time to come whole measures how late the picture is:
/// half a second at 60 fps.
const LAGS: usize = 30;

/// What came of the sharer's datagrams, for its reports and its NACKs.
pub struct Arrivals {
    /// Time zero of the reports' clock.
    epoch: Instant,
    /// The first sequence number the next report covers.
    first: Option<u64>,
    got: BTreeMap<u64, Instant>,
    /// When the next report goes, while there is something to report.
    report_at: Option<Instant>,
    newest: Option<u64>,
    missing: BTreeMap<u64, Miss>,
    /// Since the stats last read them: the datagrams that came, and those
    /// that never came, asked for again or not.
    pub came: u32,
    pub gone: u32,
}

struct Miss {
    since: Instant,
    asked: u8,
    next: Instant,
}

impl Arrivals {
    pub fn new(now: Instant) -> Self {
        Self {
            epoch: now,
            first: None,
            got: BTreeMap::new(),
            report_at: None,
            newest: None,
            missing: BTreeMap::new(),
            came: 0,
            gone: 0,
        }
    }

    /// Notes the datagram `seq`, which opened at `now`.
    pub fn arrived(&mut self, seq: u64, now: Instant) {
        self.came = self.came.saturating_add(1);
        let first = *self.first.get_or_insert(seq);
        if seq >= first {
            self.got.insert(seq, now);
            self.report_at.get_or_insert(now + REPORT_EVERY);
        }
        self.missing.remove(&seq);
        if self.newest.is_none_or(|n| seq > n) {
            let from = self
                .newest
                .map_or(seq, |n| (n + 1).max(seq.saturating_sub(MOST_MISSING)));
            for gone in from..seq {
                let miss = Miss {
                    since: now,
                    asked: 0,
                    next: now,
                };
                self.missing.insert(gone, miss);
            }
            self.newest = Some(seq);
        }
    }

    /// Whether a datagram the sharer sent may still come, after a resend.
    pub fn awaiting(&self, now: Instant) -> bool {
        self.missing
            .values()
            .any(|m| now < m.since + FRAME_DEADLINE)
    }

    pub fn deadline(&self) -> Option<Instant> {
        let asks = self.missing.values().filter(|m| m.asked < NACK_TRIES);
        asks.map(|m| m.next).chain(self.report_at).min()
    }

    /// The reports due at `now`, as plaintexts.
    pub fn reports(&mut self, now: Instant) -> Vec<Vec<u8>> {
        if self.report_at.is_none_or(|at| now < at) {
            return Vec::new();
        }
        self.report_at = None;
        let (Some(first), Some((&last, _))) = (self.first, self.got.last_key_value()) else {
            return Vec::new();
        };
        // The reports' clock runs for 12 days before it wraps, which the
        // sharer allows for: it reads only differences.
        let clock = (now.duration_since(self.epoch).as_micros() / TICK.as_micros()) as u32;
        let got = std::mem::take(&mut self.got);
        self.first = Some(last + 1);
        let mut out = Vec::new();
        let mut from = first.max(last.saturating_sub(MOST_REPORTED - 1));
        while from <= last {
            let to = last.min(from.saturating_add(MAX_REPORT as u64 - 1));
            let ago: Vec<u8> = (from..=to)
                .flat_map(|seq| feedback_entry(got.get(&seq).map(|at| now.duration_since(*at))))
                .collect();
            out.push(written(Packet::Feedback(Feedback::new(from, clock, &ago))));
            from = to + 1;
        }
        out
    }

    /// The NACK due at `now`, if any, as a plaintext. A datagram is asked
    /// for a few times, while its frame may still be shown.
    pub fn nack(&mut self, now: Instant) -> Option<Vec<u8>> {
        let before = self.missing.len();
        self.missing.retain(|_, m| now < m.since + FRAME_DEADLINE);
        let gone = before - self.missing.len();
        self.gone = self.gone.saturating_add(gone as u32);
        let mut seqs = Vec::new();
        for (&seq, m) in &mut self.missing {
            if m.asked < NACK_TRIES && m.next <= now && seqs.len() < 8 * MAX_NACK {
                m.asked += 1;
                m.next = now + NACK_AGAIN;
                seqs.extend(nack_entry(seq));
            }
        }
        (!seqs.is_empty()).then(|| written(Packet::Nack(Nack::new(&seqs))))
    }
}

fn written(packet: Packet) -> Vec<u8> {
    let mut plain = Vec::new();
    packet.write(&mut plain);
    plain
}

/// Puts frames back together from their fragments, which may come in any
/// order and some only after a resend, and gives them out in order.
#[derive(Default)]
pub struct Reassembly {
    frames: BTreeMap<u32, Building>,
    /// The newest frame given out or given up.
    last: Option<u32>,
    /// A frame was given up since the last one given out.
    lost: bool,
    /// How long each recent frame took from its first fragment to its
    /// last, newest last.
    lags: VecDeque<Duration>,
}

struct Building {
    /// When its first fragment came.
    since: Instant,
    /// When its newest fragment came.
    newest: Instant,
    count: u16,
    keyframe: bool,
    codec: Codec,
    got: Vec<bool>,
    have: u16,
    data: Vec<u8>,
    len: usize,
}

impl Building {
    fn whole(&self) -> bool {
        self.have == self.count
    }

    /// When it is lost if it is still not whole, or when a whole frame
    /// behind a missing one goes.
    fn deadline(&self) -> Instant {
        (self.newest + FRAME_DEADLINE).min(self.since + FRAME_LONGEST)
    }
}

impl Reassembly {
    /// How late the picture is against what comes in one datagram, as the
    /// share's sound does: the median time its recent frames took to come
    /// whole. Unverified: decoding and showing add about as much to the
    /// picture as the audio device adds to the sound, so neither counts.
    pub fn lag(&self) -> Duration {
        let mut lags: Vec<Duration> = self.lags.iter().copied().collect();
        lags.sort_unstable();
        lags.get(lags.len() / 2).copied().unwrap_or_default()
    }

    /// When the oldest frame held is lost if it is still not whole.
    pub fn deadline(&self) -> Option<Instant> {
        let (_, b) = self.frames.first_key_value()?;
        Some(b.deadline())
    }

    /// Whether a keyframe is on its way: its fragments come, and its time
    /// is not over.
    pub fn keyframe_coming(&self) -> bool {
        self.frames.values().any(|b| b.keyframe && !b.whole())
    }

    /// Gives up the oldest frames still not whole when their time is over.
    /// True if it did, as the decoder then needs a keyframe.
    pub fn expire(&mut self, now: Instant) -> bool {
        let mut gave_up = false;
        while let Some(entry) = self.frames.first_entry()
            && !entry.get().whole()
            && now >= entry.get().deadline()
        {
            self.last = Some(*entry.key());
            entry.remove();
            self.lost = true;
            gave_up = true;
        }
        gave_up
    }

    /// Places one fragment.
    pub fn add(&mut self, f: &Fragment, now: Instant) {
        if self.last.is_some_and(|last| f.frame <= last) {
            return;
        }
        if !self.frames.contains_key(&f.frame) && self.frames.len() >= MOST_FRAMES {
            if let Some((oldest, _)) = self.frames.pop_first() {
                self.last = Some(oldest);
                self.lost = true;
            }
            if self.last.is_some_and(|last| f.frame <= last) {
                return;
            }
        }
        let b = self.frames.entry(f.frame).or_insert_with(|| Building {
            since: now,
            newest: now,
            count: f.count,
            keyframe: f.keyframe,
            codec: f.codec,
            got: vec![false; usize::from(f.count)],
            have: 0,
            data: vec![0; usize::from(f.count) * MAX_FRAGMENT],
            len: 0,
        });
        let index = usize::from(f.index);
        if (b.count, b.keyframe, b.codec) != (f.count, f.keyframe, f.codec) || b.got[index] {
            return;
        }
        let at = index * MAX_FRAGMENT;
        b.data[at..at + f.data.len()].copy_from_slice(f.data);
        b.got[index] = true;
        b.have += 1;
        b.newest = now;
        b.len = b.len.max(at + f.data.len());
        if b.whole() {
            if self.lags.len() == LAGS {
                self.lags.pop_front();
            }
            self.lags.push_back(now - b.since);
        }
    }

    /// The next frame to decode, and whether a frame before it was lost. A
    /// whole keyframe goes at once, ahead of all before it. Another frame
    /// waits for the one before it while a resend may still bring that
    /// one, and at most until its own deadline.
    pub fn next(&mut self, now: Instant, awaiting: bool) -> Option<(VideoFrame, bool)> {
        let key = (self.frames.iter()).find_map(|(&n, b)| (b.keyframe && b.whole()).then_some(n));
        let (n, gap) = match key {
            Some(n) => {
                self.frames.retain(|&k, _| k >= n);
                (n, false)
            }
            None => {
                let (&n, b) = self.frames.first_key_value()?;
                let in_order = self.last.is_none_or(|l| n == l.wrapping_add(1));
                let given_up = !awaiting || now >= b.deadline();
                if !b.whole() || !(in_order || given_up) {
                    return None;
                }
                (n, self.lost || !in_order)
            }
        };
        let mut b = self.frames.remove(&n)?;
        self.last = Some(n);
        self.lost = false;
        // A watch may keep a minute of frames: each holds only its bytes.
        b.data.truncate(b.len);
        b.data.shrink_to_fit();
        let frame = VideoFrame {
            codec: b.codec,
            keyframe: b.keyframe,
            data: b.data,
        };
        Some((frame, gap))
    }
}

#[cfg(test)]
mod tests {
    use howl_proto::fragments;

    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn pieces(frame: u32, keyframe: bool, data: &[u8]) -> Vec<Fragment<'_>> {
        fragments(frame, Codec::H264, keyframe, data)
            .unwrap()
            .collect()
    }

    fn data(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31) ^ seed)
            .collect()
    }

    #[test]
    fn the_picture_lags_by_the_median_time_its_recent_frames_took_to_come_whole() {
        let (mut r, t) = (Reassembly::default(), Instant::now());
        assert_eq!(r.lag(), Duration::ZERO, "no frame yet");
        let a = data(2 * MAX_FRAGMENT, 6);
        // Frames that take 10, 30 and 20 ms, then one keyframe of 200 ms.
        for (n, took) in [10, 30, 20, 200].into_iter().enumerate() {
            let first = t + n as u32 * 300 * MS;
            let parts = pieces(n as u32, false, &a);
            r.add(&parts[0], first);
            r.add(&parts[1], first + took * MS);
            assert!(r.next(first + took * MS, false).is_some());
        }
        assert_eq!(r.lag(), 30 * MS, "one slow frame moves it little");
        for n in 4..4 + LAGS as u32 {
            let first = t + n * 300 * MS;
            let parts = pieces(n, false, &a);
            r.add(&parts[0], first);
            r.add(&parts[1], first + 5 * MS);
            r.next(first + 5 * MS, false);
        }
        assert_eq!(r.lag(), 5 * MS, "only the recent frames count");
    }

    #[test]
    fn fragments_in_any_order_rebuild_the_frame() {
        let (mut r, t) = (Reassembly::default(), Instant::now());
        let sent = data(3 * MAX_FRAGMENT + 17, 1);
        let mut parts = pieces(0, true, &sent);
        parts.swap(0, 3);
        let (last, rest) = parts.split_last().unwrap();
        for p in rest {
            r.add(p, t);
            assert_eq!(r.next(t, false), None);
        }
        r.add(last, t);
        let (frame, gap) = r.next(t, false).unwrap();
        assert_eq!((frame.data, frame.keyframe, gap), (sent, true, false));
    }

    /// A frame missing a fragment waits while a resend may bring it; the
    /// frames after it wait in turn, and go in order once it comes.
    #[test]
    fn a_frame_waits_for_a_resend_and_those_after_it_wait_in_line() {
        let (mut r, t) = (Reassembly::default(), Instant::now());
        let (a, b) = (data(2 * MAX_FRAGMENT, 2), data(10, 3));
        r.add(&pieces(0, true, &a)[0], t);
        r.add(&pieces(1, false, &b)[0], t);
        assert_eq!(r.next(t, true), None, "frame 0 is not whole");
        r.add(&pieces(0, true, &a)[1], t + 30 * MS);
        let (first, gap) = r.next(t + 30 * MS, true).unwrap();
        assert_eq!((first.data, gap), (a, false));
        let (second, gap) = r.next(t + 30 * MS, true).unwrap();
        assert_eq!((second.data, gap), (b.clone(), false));

        r.add(&pieces(3, false, &b)[0], t + 40 * MS);
        assert_eq!(r.next(t + 40 * MS, true), None, "frame 2 may come");
        let (_, gap) = r.next(t + 40 * MS, false).unwrap();
        assert!(gap, "nothing more can come, so frame 2 was never sent");
    }

    #[test]
    fn a_whole_keyframe_goes_ahead_of_all_before_it() {
        let (mut r, t) = (Reassembly::default(), Instant::now());
        let a = data(2 * MAX_FRAGMENT, 4);
        r.add(&pieces(0, false, &a)[0], t);
        r.add(&pieces(2, false, &a)[0], t);
        r.add(&pieces(3, true, b"key")[0], t);
        let (frame, gap) = r.next(t, true).unwrap();
        assert_eq!((frame.data, gap), (b"key".to_vec(), false));
        r.add(&pieces(2, false, &a)[1], t);
        assert_eq!(r.next(t, false), None, "older than the keyframe");
    }

    #[test]
    fn a_repeated_or_inconsistent_fragment_is_ignored() {
        let (mut r, t) = (Reassembly::default(), Instant::now());
        let a = data(2 * MAX_FRAGMENT, 4);
        let parts = pieces(5, false, &a);
        r.add(&parts[0], t);
        r.add(&parts[0], t);
        let mut key = parts[1];
        key.keyframe = true;
        let mut codec = parts[1];
        codec.codec = Codec::H265;
        let (mut count, more) = (parts[1], pieces(5, false, &[0; 3 * MAX_FRAGMENT]));
        count.count = more[1].count;
        for odd in [key, codec, count] {
            r.add(&odd, t);
            assert_eq!(r.next(t, false), None, "{odd:?}");
        }
        r.add(&parts[1], t);
        assert_eq!(r.next(t, false).unwrap().0.data, a);
    }

    #[test]
    fn a_frame_not_whole_in_200_ms_is_lost() {
        let (mut r, t) = (Reassembly::default(), Instant::now());
        let a = data(2 * MAX_FRAGMENT, 5);
        r.add(&pieces(0, true, &a)[0], t);
        assert_eq!(r.deadline(), Some(t + 200 * MS));
        assert!(!r.expire(t + 199 * MS));
        assert!(r.expire(t + 200 * MS));
        assert_eq!(r.deadline(), None);
        assert!(!r.expire(t + 400 * MS), "once");
        r.add(&pieces(0, true, &a)[1], t);
        assert_eq!(r.next(t, false), None, "given up");
        r.add(&pieces(1, false, &a[..9])[0], t);
        let (_, gap) = r.next(t, true).unwrap();
        assert!(gap);
    }

    /// A large keyframe comes at the pacer's rate: it waits while its
    /// fragments come, 200 ms past the newest, and 1 s at most.
    #[test]
    fn a_frame_whose_fragments_keep_coming_waits_up_to_1_s() {
        let (mut r, t) = (Reassembly::default(), Instant::now());
        let a = data(4 * MAX_FRAGMENT, 7);
        let parts = pieces(0, true, &a);
        for (k, p) in parts[..3].iter().enumerate() {
            r.add(p, t + k as u32 * 150 * MS);
        }
        assert!(!r.expire(t + 499 * MS), "the newest came at 300 ms");
        r.add(&parts[3], t + 450 * MS);
        assert_eq!(r.next(t + 450 * MS, true).unwrap().0.data, a);

        let b = data(8 * MAX_FRAGMENT, 8);
        let parts = pieces(1, true, &b);
        let start = t + 500 * MS;
        for (k, p) in parts[..7].iter().enumerate() {
            r.add(p, start + k as u32 * 150 * MS);
        }
        assert_eq!(r.deadline(), Some(start + 1000 * MS));
        assert!(r.expire(start + 1000 * MS), "the most it waits");
    }

    #[test]
    fn a_whole_frame_behind_a_missing_one_goes_at_its_own_deadline() {
        let (mut r, t) = (Reassembly::default(), Instant::now());
        r.add(&pieces(0, true, b"k")[0], t);
        r.next(t, true).unwrap();
        r.add(&pieces(2, false, b"p")[0], t + 10 * MS);
        assert_eq!(r.next(t + 209 * MS, true), None);
        let (_, gap) = r.next(t + 210 * MS, true).unwrap();
        assert!(gap);
    }

    /// At the highest frame rate a share has, a frame still waits its whole
    /// `FRAME_DEADLINE` for a resend, with the frames after it in line.
    #[test]
    fn a_frame_at_120_fps_waits_for_a_resend_as_long_as_any() {
        let (mut r, t) = (Reassembly::default(), Instant::now());
        r.add(&pieces(0, true, b"k")[0], t);
        r.next(t, true).unwrap();
        let whole = 199 * 120 / 1000;
        for n in 1..=whole {
            r.add(&pieces(1 + n, false, b"p")[0], t + n * 1000 * MS / 120);
        }
        let late = t + 199 * MS;
        assert_eq!(r.next(late, true), None, "frame 1 may come");
        r.add(&pieces(1, false, b"late")[0], late);
        let (frame, gap) = r.next(late, true).unwrap();
        assert_eq!((frame.data, gap), (b"late".to_vec(), false));
        for _ in 0..whole {
            assert!(!r.next(late, true).unwrap().1, "in order");
        }
    }

    fn reported(plain: &[u8]) -> (u64, Vec<Option<u16>>) {
        let Some(Packet::Feedback(f)) = Packet::parse(plain) else {
            panic!("no report")
        };
        (f.first, f.arrivals().map(|(_, ago)| ago).collect())
    }

    fn nacked(plain: Option<Vec<u8>>) -> Vec<u64> {
        let Some(Packet::Nack(n)) = plain.as_deref().and_then(Packet::parse) else {
            return Vec::new();
        };
        n.seqs().collect()
    }

    #[test]
    fn a_report_every_50_ms_says_when_each_datagram_came_or_that_it_did_not() {
        let t = Instant::now();
        let mut a = Arrivals::new(t);
        assert_eq!(a.deadline(), None);
        a.arrived(10, t);
        a.arrived(12, t + 2 * MS);
        assert!(a.reports(t + 49 * MS).is_empty());
        let reports = a.reports(t + 50 * MS);
        let ticks = |ms: u16| ms * 4;
        assert_eq!(
            reported(&reports[0]),
            (10, vec![Some(ticks(50)), None, Some(ticks(48))])
        );
        assert!(a.reports(t + 100 * MS).is_empty(), "nothing came since");
        a.arrived(11, t + 101 * MS);
        a.arrived(13, t + 102 * MS);
        let (first, ago) = reported(&a.reports(t + 152 * MS)[0]);
        assert_eq!(
            (first, ago.len()),
            (13, 1),
            "a late one is not reported again"
        );
    }

    /// The sharer picks its numbers: however far they jump, a few reports
    /// cover the newest, and nothing overflows at the largest.
    #[test]
    fn a_jump_in_the_numbers_makes_few_reports() {
        let t = Instant::now();
        for to in [1 << 22, 1 << 40, u64::MAX - 1] {
            let mut a = Arrivals::new(t);
            a.arrived(0, t);
            a.arrived(to, t);
            let reports = a.reports(t + 50 * MS);
            assert!(reports.len() <= 20, "{to}: {}", reports.len());
            let (first, ago) = reported(reports.last().unwrap());
            assert_eq!(first + (ago.len() as u64 - 1), to);
            assert!(ago.last().unwrap().is_some(), "{to} came");
        }
    }

    #[test]
    fn a_missing_datagram_is_asked_for_at_once_and_then_twice_more() {
        let t = Instant::now();
        let mut a = Arrivals::new(t);
        a.arrived(1, t);
        a.arrived(4, t);
        assert!(a.awaiting(t));
        assert_eq!(nacked(a.nack(t)), [2, 3]);
        assert!(nacked(a.nack(t + 49 * MS)).is_empty());
        a.arrived(2, t + 49 * MS);
        assert_eq!(nacked(a.nack(t + 50 * MS)), [3]);
        assert_eq!(nacked(a.nack(t + 100 * MS)), [3]);
        assert!(
            nacked(a.nack(t + 150 * MS)).is_empty(),
            "three times at most"
        );
        assert!(a.awaiting(t + 199 * MS));
        assert!(!a.awaiting(t + 200 * MS), "past its frame's deadline");
    }
}
