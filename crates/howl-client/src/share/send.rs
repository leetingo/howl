//! The sharer's end of a lane to one watcher: the rate it may send at,
//! the pacer that holds it to that, and the datagrams it keeps to send
//! again.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use howl_proto::{Codecs, Feedback, LaneKeys, Nack, RELAY_BURST, TICK, lane_seq};
use tokio::time::Instant;

use super::PATH_TIMEOUT;
use super::rate::{Rate, Report};
use super::receive::FRAME_DEADLINE;

/// The pacer sends this much faster than the estimate, so a keyframe of
/// some nine frames goes in about four frame times, not all at once.
const PACE: f64 = 2.5;
/// How far behind the clock an idle pacer starts when work comes.
const SLACK: Duration = Duration::from_millis(2);
/// How long a sent fragment is kept to send again. The newest frame's
/// are kept until the next frame's go: a still picture shows that frame
/// until then, and only a keepalive, seconds later, may show its loss.
const HISTORY: Duration = Duration::from_millis(500);
/// How long when it went is kept, for the report of it. The queue of a full
/// uplink may hold seconds, and only those late reports say that it is
/// full: a sharer that forgot their datagrams would never slow down.
const REPORTED: Duration = PATH_TIMEOUT;
/// A frame is dropped rather than queued behind this much at the estimate:
/// it would come too late to show.
const MOST_QUEUED: Duration = Duration::from_millis(200);
/// With no report this long after a fragment went, the path may be gone
/// or full: the estimate halves, and the next fragment starts the wait
/// again. A picture that stands still sends none, and the silence after
/// says nothing of the path.
const SILENCE: Duration = Duration::from_secs(1);

pub struct Sending {
    /// The watcher decodes these.
    pub decodes: Codecs,
    /// The watcher's path is too slow, so it gets no more frames.
    pub dropped: bool,
    /// Since when the estimate has stayed under the smallest layer's
    /// floor.
    pub slow_since: Option<Instant>,
    rate: Rate,
    queue: VecDeque<Out>,
    /// The bytes of the new fragments in `queue`.
    queued: usize,
    /// The bytes of them that belong to the newest keyframe, which go
    /// first.
    key_left: usize,
    /// When the pacer sends next.
    next: Instant,
    history: VecDeque<Sent>,
    /// The number of the newest frame's first datagram.
    newest: Option<u64>,
    /// The number of the newest keyframe's first datagram.
    key: u64,
    rtt: Option<Duration>,
    /// The watcher's clock at its first report.
    clock: Option<u32>,
    /// When the first fragment went since the last report, or since the
    /// estimate halved for want of one.
    unreported: Option<Instant>,
    /// On a relayed lane, the relay's budget as this end spends it: when
    /// it is full again. The server drops what goes past its budget, and
    /// a keyframe that loses a fragment there is lost.
    relay: Option<Instant>,
    /// On a relayed lane, the rate it spends the budget at: under the
    /// relay's bound, so the watcher's reports and NACKs fit in what is
    /// left.
    relay_target: u32,
}

enum Out {
    /// A fragment, sealed as it goes, and, for its frame's first, whether
    /// that is a keyframe.
    Fresh(Arc<[u8]>, Option<bool>),
    /// A datagram sent before, which goes again as it was.
    Again(u64),
}

struct Sent {
    seq: u64,
    at: Instant,
    size: usize,
    /// Empty once it is too old to go again.
    datagram: Vec<u8>,
    resent: bool,
}

impl Sending {
    /// A lane's sending on a new path; through the relay, held under
    /// its target.
    pub fn new(decodes: Codecs, relay_target: Option<u32>, now: Instant) -> Self {
        let mut rate = Rate::new();
        if let Some(target) = relay_target {
            rate.cap(target);
        }
        Self {
            decodes,
            dropped: false,
            slow_since: None,
            rate,
            queue: VecDeque::new(),
            queued: 0,
            key_left: 0,
            next: now,
            history: VecDeque::new(),
            newest: None,
            key: 0,
            rtt: None,
            clock: None,
            unreported: None,
            relay: relay_target.map(|_| now),
            relay_target: relay_target.unwrap_or(0),
        }
    }

    /// A relayed lane holds to the new target from now; a lane straight
    /// to its watcher keeps its own estimate.
    pub fn relay_target(&mut self, target: u32) {
        if self.relay.is_some() {
            self.relay_target = target;
            self.rate.cap(target);
        }
    }

    /// Starts the estimate at `bps`, if that is less: it rises from there
    /// as the path shows room.
    pub fn start_at(&mut self, bps: u32) {
        self.rate.start_at(bps);
    }

    /// Holds the estimate under `bps`, as a slow path would.
    #[cfg(test)]
    pub fn cap(&mut self, bps: u32) {
        self.rate.cap(bps);
    }

    /// The estimate, in bits per second.
    pub fn target(&self) -> u32 {
        self.rate.target()
    }

    /// The round trip, smoothed, once a report showed it.
    pub fn rtt(&self) -> Option<Duration> {
        self.rtt
    }

    /// Starts over on a new path: what the old one showed of its rate
    /// says nothing of this one, and what waited for it is stale.
    pub fn new_path(&mut self, relay_target: Option<u32>, now: Instant) {
        *self = Self {
            dropped: self.dropped,
            ..Self::new(self.decodes, relay_target, now)
        };
    }

    /// Goes on along a better path, which an upgrade never finds through
    /// the relay: what waits, what went and the estimate carry on, as the
    /// watcher takes datagrams along either path, and the relay's cap
    /// lifts.
    pub fn moved(&mut self) {
        self.rate.cap(u32::MAX);
        (self.relay, self.relay_target) = (None, 0);
    }

    /// Counts a datagram of `bytes` that went on the lane at `now`
    /// outside the pacer, such as sound, against the relay's budget. A
    /// spent budget holds the pacer back until it refills.
    pub fn spent(&mut self, bytes: usize, now: Instant) {
        if let Some(full) = &mut self.relay {
            let target = f64::from(self.relay_target);
            let cost = Duration::from_secs_f64(bytes as f64 * 8.0 / target);
            *full = (*full).max(now) + cost;
            if let Some(refilled) = full.checked_sub(RELAY_BURST) {
                self.next = self.next.max(refilled);
            }
        }
    }

    /// Queues the fragments of a frame; false when it drops the frame. A
    /// keyframe makes the frames queued before it useless, and always
    /// goes. The frames after it wait behind it, as each needs it: a large
    /// keyframe takes longer than `MOST_QUEUED` to send, and dropping them
    /// would only bring on another keyframe.
    pub fn frame(&mut self, pieces: &[Arc<[u8]>], keyframe: bool, now: Instant) -> bool {
        let bytes: usize = pieces.iter().map(|p| p.len()).sum();
        self.wake(now);
        if keyframe {
            self.queue.retain(|o| matches!(o, Out::Again(_)));
            self.queued = 0;
            self.key_left = bytes;
        } else {
            let most = f64::from(self.target()) / 8.0 * MOST_QUEUED.as_secs_f64();
            if (self.queued - self.key_left + bytes) as f64 > most.max(bytes as f64) {
                return false;
            }
        }
        self.queued += bytes;
        let fresh = pieces.iter().enumerate();
        (self.queue)
            .extend(fresh.map(|(i, p)| Out::Fresh(p.clone(), (i == 0).then_some(keyframe))));
        true
    }

    /// A pacer with nothing to send earns no time to send in at once
    /// later. One whose timer woke late does: Windows wakes a timer up to
    /// 16 ms late, and a pacer that forgot that time would fall behind
    /// the estimate and drop frames.
    fn wake(&mut self, now: Instant) {
        if self.queue.is_empty() {
            self.next = self.next.max(now.checked_sub(SLACK).unwrap_or(now));
        }
    }

    /// Stops sending: what waits is dropped.
    pub fn drop_queue(&mut self) {
        self.queue.clear();
        self.queued = 0;
        self.key_left = 0;
    }

    /// When the pacer or the estimate has work next.
    pub fn deadline(&self) -> Option<Instant> {
        let silent = self.unreported.map(|at| at + SILENCE);
        let paced = (!self.queue.is_empty()).then_some(self.next);
        silent.into_iter().chain(paced).min()
    }

    /// Sends what is due at `now` to `to`, sealed with `keys`. The plane
    /// queues nothing before they are ready.
    pub fn pace(
        &mut self,
        now: Instant,
        keys: &mut LaneKeys,
        to: SocketAddr,
        out: &mut Vec<(SocketAddr, Vec<u8>)>,
    ) {
        if self.unreported.is_some_and(|at| now >= at + SILENCE) {
            self.rate.halve(self.sent(now), now);
            self.unreported = None;
        }
        self.forget(now);
        let bps = f64::from(self.target()) * PACE;
        while self.next <= now
            && let Some(item) = self.queue.pop_front()
        {
            let datagram = match item {
                Out::Fresh(plain, starts) => {
                    self.queued -= plain.len();
                    self.key_left = self.key_left.saturating_sub(plain.len());
                    let mut datagram = Vec::new();
                    if !keys.seal(&plain, &mut datagram) {
                        continue;
                    }
                    let seq = lane_seq(&datagram).expect("a sealed datagram has a number");
                    if let Some(keyframe) = starts {
                        self.newest = Some(seq);
                        if keyframe {
                            self.key = seq;
                        }
                    }
                    self.unreported.get_or_insert(now);
                    self.history.push_back(Sent {
                        seq,
                        at: now,
                        size: datagram.len(),
                        datagram: datagram.clone(),
                        resent: false,
                    });
                    datagram
                }
                Out::Again(seq) => match self.kept(seq) {
                    Some(at) => {
                        self.history[at].resent = true;
                        self.history[at].datagram.clone()
                    }
                    None => continue,
                },
            };
            self.next += Duration::from_secs_f64(datagram.len() as f64 * 8.0 / bps);
            self.spent(datagram.len(), now);
            out.push((to, datagram));
        }
    }

    /// Takes the watcher's report of what came.
    pub fn report(&mut self, feedback: &Feedback, now: Instant) {
        let first = *self.clock.get_or_insert(feedback.now);
        let clock = i64::from(feedback.now.wrapping_sub(first)) * TICK.as_micros() as i64;
        let mut reports = Vec::new();
        let mut newest = None;
        for (seq, ago) in feedback.arrivals() {
            let Some(at) = self.find(seq) else { continue };
            let sent = &self.history[at];
            let ago = ago.map(|t| Duration::from_micros(u64::from(t) * TICK.as_micros() as u64));
            // A resend's arrival says nothing of the round trip: it went
            // long after the time kept.
            if let Some(ago) = ago.filter(|_| !sent.resent) {
                newest = Some((sent.at, ago));
            }
            reports.push(Report {
                sent: sent.at,
                size: sent.size,
                came: ago.map(|ago| clock - ago.as_micros() as i64),
                resent: sent.resent,
            });
        }
        self.unreported = None;
        if let Some((sent, ago)) = newest {
            let sample = now.duration_since(sent).saturating_sub(ago);
            self.rtt = Some(self.rtt.map_or(sample, |rtt| (rtt * 7 + sample) / 8));
        }
        let sent = reports.last().map_or(0.0, |r| self.sent(r.sent));
        self.rate.report(&reports, sent, self.rtt, now);
    }

    /// The bits per second of the fragments that went in the `SILENCE` up
    /// to `at`.
    fn sent(&self, at: Instant) -> f64 {
        let until = self.history.partition_point(|s| s.at <= at);
        let recent = self.history.range(..until).rev();
        let recent = recent.take_while(|s| at < s.at + SILENCE);
        let bytes: usize = recent.map(|s| s.size).sum();
        bytes as f64 * 8.0 / SILENCE.as_secs_f64()
    }

    /// Forgets the bytes of what is too old to go again, and later when it
    /// went.
    fn forget(&mut self, now: Instant) {
        let newest = self.newest.unwrap_or(0);
        let older = |s: &Sent, age| s.seq < newest && s.at + age < now;
        while self.history.front().is_some_and(|s| older(s, REPORTED)) {
            self.history.pop_front();
        }
        let old = self.history.partition_point(|s| older(s, HISTORY));
        for sent in self.history.range_mut(..old).rev() {
            if sent.datagram.is_empty() {
                break;
            }
            sent.datagram = Vec::new();
        }
    }

    /// Takes the watcher's NACK: the fragments it names go again first, as
    /// the pacer allows. False when the round trip is so long that a
    /// resend comes after the watcher gave its frame up, so the watcher
    /// needs a keyframe, unless one went since. It names every number that
    /// did not come, and a lost punch or sound is part of no frame.
    pub fn nack(&mut self, nack: &Nack, now: Instant) -> bool {
        if self.rtt.is_some_and(|rtt| rtt >= FRAME_DEADLINE) {
            let mut since = nack.seqs().filter(|seq| *seq >= self.key);
            return !since.any(|seq| self.find(seq).is_some());
        }
        let again: Vec<u64> = (nack.seqs())
            .filter(|seq| self.kept(*seq).is_some())
            .filter(|seq| {
                !self
                    .queue
                    .iter()
                    .any(|o| matches!(o, Out::Again(s) if s == seq))
            })
            .collect();
        self.wake(now);
        for seq in again.into_iter().rev() {
            self.queue.push_front(Out::Again(seq));
        }
        true
    }

    /// The datagram `seq`, while it may go again.
    fn kept(&self, seq: u64) -> Option<usize> {
        self.find(seq)
            .filter(|&at| !self.history[at].datagram.is_empty())
    }

    fn find(&self, seq: u64) -> Option<usize> {
        self.history.binary_search_by_key(&seq, |s| s.seq).ok()
    }
}
