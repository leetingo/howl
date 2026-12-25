use std::time::Duration;

use crate::gate::PRE_ROLL;
use crate::{FRAME, MAX_PACKET, SAMPLE_RATE};

const F: i64 = FRAME as i64;
/// Frames held around the play position. An old packet this far behind it
/// is long past. One this far ahead leaves frames between that the slots
/// cannot hold, so the stream starts over there.
const SLOTS: i64 = 32;
/// About 10 s of packets: long enough to hold a 1 % tail, short enough to
/// follow a network that calms down.
const DELAYS: usize = 500;
/// About 2 s of packets. The least delay among them is the floor of the
/// route they came by: a spike holds a few back, never all of them. A route
/// with fewer has a floor that is still a guess.
const FLOOR: usize = 100;
// The delays share the cursor of the 500 measured over the floor.
const _: () = assert!(DELAYS.is_multiple_of(FLOOR));
/// The most delay to hold over the route's floor: 200 ms, past which a talk
/// is no longer a talk.
const MAX_DELAY: i64 = SAMPLE_RATE as i64 / 5;
/// The most a share's sound waits for its picture over the floor: the
/// owner's cap, set without a measurement. Past it, the sound plays ahead
/// of a late picture rather than lag behind the room's voices.
pub const SHARE_HOLD: Duration = Duration::from_millis(80);
const SHARE_MOST: i64 = SHARE_HOLD.as_millis() as i64 * SAMPLE_RATE as i64 / 1000;
/// Frames of a voice worth concealing. Measured at 461 losses in recorded
/// speech: `Decoder::conceal_speech` is 7 dB down in the fifth frame, 13 dB
/// in the sixth and 23 dB in the seventh. On links that lose bursts, a
/// seventh added at most 0.007 to the mean PESQ score.
const CONCEAL: u32 = 6;
/// Frames of a share's sound worth concealing, which `Decoder::conceal`
/// does: in the fifth it is 25 dB down.
const SHARE_CONCEAL: u32 = 4;

/// The records a talk's first frames make: its pre-roll, the frame that
/// opened it, and the one before them, which the first carries as FEC.
const LEAD: usize = PRE_ROLL + 2;

/// What a track's delay over the floor of its route follows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pace {
    /// A talk: the jitter that 99 % of recent frames met.
    #[default]
    Voice,
    /// A share's sound, whose picture shows this long after the first of
    /// its packets came: the sound waits for it too, up to `SHARE_HOLD`.
    Share { picture: Duration },
}

/// The delay over the floor that a share's sound holds: what the `sound`
/// needs, or the `picture`'s delay where that is longer, so the sound does
/// not run ahead of the picture; never past `SHARE_MOST`. In samples.
fn share_hold(sound: i64, picture: i64) -> i64 {
    sound.max(picture).min(SHARE_MOST)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Playout<'a> {
    Packet(&'a [u8]),
    /// The frame is lost; this is the packet after it, which carries the
    /// frame as FEC.
    Fec(&'a [u8]),
    Conceal,
}

/// The last `N` values of a measurement. Nothing allocates after `new`.
pub(crate) struct Window<T, const N: usize> {
    values: Box<[T; N]>,
    scratch: Box<[T; N]>,
    len: usize,
    at: usize,
}

impl<T: Copy + Default + Ord, const N: usize> Window<T, N> {
    pub(crate) fn new() -> Self {
        Self {
            values: Box::new([T::default(); N]),
            scratch: Box::new([T::default(); N]),
            len: 0,
            at: 0,
        }
    }

    pub(crate) fn push(&mut self, value: T) {
        self.values[self.at] = value;
        self.at = (self.at + 1) % N;
        self.len = (self.len + 1).min(N);
    }

    /// The smallest value that `percent` % of the window does not exceed.
    pub(crate) fn quantile(&mut self, percent: usize) -> Option<T> {
        let n = self.len;
        let k = n.checked_sub(1)?.saturating_sub(n * (100 - percent) / 100);
        let values = &mut self.scratch[..n];
        values.copy_from_slice(&self.values[..n]);
        Some(*values.select_nth_unstable(k).1)
    }

    pub(crate) fn clear(&mut self) {
        self.len = 0;
        self.at = 0;
    }
}

#[derive(Clone)]
struct Slot {
    /// The frame this slot last saw, counted from the stream's first.
    seq: i64,
    /// 0 when the frame is known but not held: it belongs to a stream that
    /// is over, or came only as FEC inside the packet after it.
    len: usize,
    /// The packet held also carries the frame before it as FEC.
    fec: bool,
    data: [u8; MAX_PACKET],
}

/// A jitter buffer for one speaker. The sender numbers a frame every
/// 20 ms, so `now - seq * FRAME` measures that frame's delay on the
/// playback clock, drift included. A frame plays once the floor of its
/// route has passed, and the jitter over it that 99 % of recent frames met.
pub struct JitterBuffer {
    slots: Box<[Slot]>,
    /// How far each recent arrival is over the floor of its route, so
    /// jitter learned on one route holds on the next. A route that slows
    /// lifts the floor only once it fills the last `FLOOR`, so each of those
    /// counts from the highest floor seen, not twice its slowing.
    over: Window<i64, DELAYS>,
    /// The delays of the last `FLOOR` arrivals, in step with `over`.
    delays: Box<[i64; FLOOR]>,
    /// How many of the last arrivals came by the current route, up to
    /// `FLOOR`.
    route: usize,
    /// How many of the last arrivals belong to the first `LEAD` of a talk;
    /// `LEAD` once it has them.
    led: usize,
    floor: i64,
    target: i64,
    /// The playback clock at the next pop, never ahead of the true one:
    /// pops advance it a frame and a push raises it to its `now`.
    clock: i64,
    /// Concealment frames played since the last frame of sound.
    concealed: u32,
    /// The first frame not yet played; None until the first packet.
    next: Option<i64>,
    /// The first frame after the last that played its own sound, or where
    /// the route starts, if later. The ones from here to `next` were
    /// concealed.
    heard: i64,
    /// The newest frame held with its own packet.
    newest: i64,
    pace: Pace,
    /// The picture's delay that a share's sound waits for, in samples: the
    /// longest told, until one is a frame or more under it.
    picture: i64,
}

impl Default for JitterBuffer {
    fn default() -> Self {
        let empty = Slot {
            seq: 0,
            len: 0,
            fec: false,
            data: [0; MAX_PACKET],
        };
        Self {
            slots: vec![empty; SLOTS as usize].into_boxed_slice(),
            over: Window::new(),
            delays: Box::new([0; FLOOR]),
            route: 0,
            led: LEAD,
            floor: 0,
            target: 0,
            clock: 0,
            concealed: 0,
            next: None,
            heard: 0,
            newest: 0,
            pace: Pace::Voice,
            picture: 0,
        }
    }
}

fn index(seq: i64) -> usize {
    seq.rem_euclid(SLOTS) as usize
}

fn held(slots: &[Slot], seq: i64) -> Option<&[u8]> {
    let slot = &slots[index(seq)];
    (slot.seq == seq && slot.len > 0).then(|| &slot.data[..slot.len])
}

/// The packet after `seq`, if it carries `seq` as FEC.
fn held_fec(slots: &[Slot], seq: i64) -> Option<&[u8]> {
    held(slots, seq + 1).filter(|_| slots[index(seq + 1)].fec)
}

impl JitterBuffer {
    /// Discards every buffered packet and resets stream timing without allocating.
    pub fn reset(&mut self) {
        // By name, so a new field does not compile until it has its place.
        let Self {
            slots,
            over,
            // `route` counts those that hold.
            delays: _,
            route,
            led,
            floor,
            target,
            clock,
            concealed,
            next,
            heard,
            newest,
            // Each packet sets it.
            pace: _,
            picture,
        } = self;
        for slot in slots {
            slot.seq = 0;
            slot.len = 0;
            slot.fec = false;
        }
        over.clear();
        (*route, *led) = (0, LEAD);
        (*floor, *target, *clock) = (0, 0, 0);
        (*concealed, *next) = (0, None);
        (*heard, *newest, *picture) = (0, 0, 0);
    }

    /// Holds from the next packet on, as the target follows each arrival.
    pub fn set_pace(&mut self, pace: Pace) {
        self.pace = pace;
    }

    /// The most frames in a row that it conceals.
    fn most(&self) -> u32 {
        match self.pace {
            Pace::Voice => CONCEAL,
            Pace::Share { .. } => SHARE_CONCEAL,
        }
    }

    /// `now` is the playback clock in samples when the packet is handed
    /// over. It must never decrease, and `pop` runs once per `FRAME` of it.
    pub fn push(&mut self, now: u64, seq: u32, packet: &[u8], fec: bool) {
        if packet.is_empty() || packet.len() > MAX_PACKET {
            return;
        }
        let now = now as i64;
        self.clock = self.clock.max(now);
        let Some(next) = self.next else {
            let first = self.start(now, i64::from(seq));
            return self.store(now, first, packet, fec);
        };
        // A silent track has played nothing since `next`, so its stream
        // goes on wherever the schedule now stands.
        let fading = self.concealed >= self.most();
        let at = if fading {
            next.max(self.due(self.clock))
        } else {
            next
        };
        let ahead = i64::from(seq.wrapping_sub(at as u32) as i32);
        // A speaker never numbers back, and a new speaker gets a new track,
        // so a packet this far behind and no newer than all before it is a
        // copy or a straggler. Starting over at it would replay old frames
        // and lose the newer ones. A newer one came by a slower route.
        let newer = seq.wrapping_sub(self.newest as u32) as i32 > 0;
        if ahead <= -SLOTS && !newer {
            return;
        }
        let frame = match ahead < SLOTS {
            true => at + ahead,
            false => self.start(now, i64::from(seq)),
        };
        self.store(now, frame, packet, fec);
    }

    /// The frame for the next `FRAME` samples; None while the speaker has
    /// nothing to play.
    pub fn pop(&mut self) -> Option<Playout<'_>> {
        let clock = self.clock;
        self.clock += F;
        let next = self.next?;
        // The frame whose play time, `target` after the sender made it,
        // has come. Behind it, concealment stretches playback to follow a
        // target that grew or a sender whose clock runs slow.
        let due = self.due(clock);
        let oldest = self.oldest(clock);
        let fading = self.concealed >= self.most();
        self.concealed = (self.concealed + 1).min(self.most());
        // A frame more than `MAX_DELAY` over the floor never plays: one the
        // schedule fell that far behind, as when a held-up frame started a
        // route and the frames after it pulled the floor back down, is
        // dropped, as a talk resumes past it.
        let next = match fading {
            true => self.resume(next, oldest, due),
            false => self.late(next, oldest).unwrap_or(next.max(oldest)),
        };
        if due < next {
            return (!fading).then_some(Playout::Conceal);
        }
        if let Some(packet) = held(&self.slots, next) {
            self.concealed = 0;
            self.next = Some(next + 1);
            self.heard = next + 1;
            return Some(Playout::Packet(packet));
        }
        if let Some(packet) = held_fec(&self.slots, next) {
            self.concealed = 0;
            self.next = Some(next + 1);
            self.heard = next + 1;
            return Some(Playout::Fec(packet));
        }
        // The frame is lost. A silent track keeps waiting where it stopped.
        if !fading {
            self.next = Some(next + 1);
        }
        (!fading).then_some(Playout::Conceal)
    }

    /// While the delay is a frame or more above target, returns the frame
    /// after the one just popped, for the player to give that delay back.
    pub fn skip(&mut self) -> Option<&[u8]> {
        let next = self.next?;
        if self.clock - (next + 1) * F < self.target {
            return None;
        }
        let packet = held(&self.slots, next)?;
        // The frame plays, so the next loss has concealment to work with.
        self.concealed = 0;
        self.next = Some(next + 1);
        self.heard = next + 1;
        Some(packet)
    }

    /// The frame whose play time has come at `clock`.
    fn due(&self, clock: i64) -> i64 {
        (clock - self.target).div_euclid(F)
    }

    /// The oldest frame that plays at `clock` within `MAX_DELAY` of the
    /// floor.
    fn oldest(&self, clock: i64) -> i64 {
        -(self.floor + MAX_DELAY - clock).div_euclid(F)
    }

    /// The oldest frame held that came only after it was concealed, with
    /// nothing played since. The next talk's pre-roll comes this late after
    /// a pause of 320 to 480 ms, and it holds the start of a word, so a
    /// voice plays from there and catches up. A share's sound does not, as
    /// it catches up only where it is quiet.
    fn late(&self, next: i64, oldest: i64) -> Option<i64> {
        let from = match self.pace {
            Pace::Voice => self.heard,
            Pace::Share { .. } => next,
        };
        (from.max(oldest)..next).find(|&seq| held(&self.slots, seq).is_some())
    }

    /// The frame a silent track picks up at. Nothing is left to conceal
    /// with, and silence costs nothing to stretch, so it starts at the
    /// oldest due frame it can play: the first frames of a talk on a slower
    /// route play, and the ones after them come in time. One later than
    /// `MAX_DELAY` over the floor does not, as after a long stall. Failing
    /// that, it waits, or plays the newest frame held when even that one is
    /// late.
    fn resume(&self, next: i64, oldest: i64, due: i64) -> i64 {
        self.late(next, oldest)
            .or_else(|| {
                (next.max(oldest)..=due).find(|&seq| {
                    held(&self.slots, seq).is_some() || held_fec(&self.slots, seq).is_some()
                })
            })
            .unwrap_or(next.max(due.min(self.newest)))
    }

    /// Holds the frame, and records when it and the frame it repairs
    /// became playable.
    fn store(&mut self, now: i64, seq: i64, packet: &[u8], fec: bool) {
        let silent = self.concealed >= self.most();
        let slot = &mut self.slots[index(seq)];
        // A newer frame in the slot puts this one a whole window behind: it
        // can never play, and as the slot keeps the newer number, each copy
        // of it would count as a new arrival.
        if slot.seq > seq || slot.seq == seq && slot.len > 0 {
            return;
        }
        let delay = now - seq * F;
        let late = delay > self.floor + MAX_DELAY;
        // A newer frame came first by a faster route, and this one is later
        // than the floor allows: its route is gone, and neither delay the
        // packet shows says anything of the next.
        let gone = late && seq <= self.newest;
        // After a pause the numbers skip what was not sent. After a stall of
        // the network they do not. A loss among the first frames is no pause.
        if silent && seq > self.newest + 1 && self.led == LEAD {
            self.led = 0;
        }
        if slot.seq != seq && !gone {
            // A silent track's first new frame, later than the floor
            // allows: the talk resumed on a slower route, or the frame was
            // held up. A route starts here with the frame due, and frames
            // on time after it pull its floor back. It starts past what was
            // concealed: one frame from long ago would only be a blip.
            if late && silent {
                self.heard = self.next.unwrap_or(seq);
                let jitter = (self.target - self.floor).max(F);
                self.route = 0;
                self.floor = delay - jitter;
            }
            self.record(delay);
        }
        // A packet with FEC makes the frame before it playable now, unless
        // its own packet came first.
        let prev = &mut self.slots[index(seq - 1)];
        if fec && prev.seq < seq - 1 {
            prev.seq = seq - 1;
            prev.len = 0;
            if !gone {
                self.record(delay + F);
            }
        }
        if let Some(q) = self.over.quantile(99) {
            // A route not yet measured, a new stream's or a resumed talk's,
            // need not have shown its quickest packet. A frame of margin
            // covers the quiet jitter measured on a real link and a callback
            // up to a frame long. A frame plays at the first pop after its
            // target, up to a frame less a sample later, so the target stays
            // that far under the cap: the frame due is never past it.
            let q = q.max(F * i64::from(self.route < FLOOR));
            let q = match self.pace {
                Pace::Voice => q.min(MAX_DELAY - F + 1),
                Pace::Share { picture } => {
                    let picture = picture.as_micros() as i64 * i64::from(SAMPLE_RATE) / 1_000_000;
                    // It moves a little with each picture. A target that
                    // followed it over the edge of a frame and back would
                    // stretch playout by a frame and then delete one.
                    if picture > self.picture || self.picture - picture >= F {
                        self.picture = picture;
                    }
                    share_hold(q, self.picture)
                }
            };
            self.target = self.floor + q;
        }
        let slot = &mut self.slots[index(seq)];
        slot.seq = seq;
        slot.len = packet.len();
        slot.fec = fec;
        slot.data[..packet.len()].copy_from_slice(packet);
        self.newest = self.newest.max(seq);
    }

    /// Records a delay, and measures each one on the route over its floor.
    fn record(&mut self, delay: i64) {
        self.over.push(i64::MAX);
        let at = self.over.at;
        let recent = move |i| (at + DELAYS - 1 - i) % DELAYS;
        self.delays[recent(0) % FLOOR] = delay;
        // A talk's first frames waited in the sender's pre-roll for the one
        // that opened it, and left with it. That wait is no jitter: no later
        // frame has it, and a delay that covered it would hold for the whole
        // talk. So each counts no more than the ones after it. One that a
        // jump of the network held back counts too little, at a talk's start
        // alone.
        if self.led < LEAD {
            self.led += 1;
            for i in (1..self.led).map(recent) {
                let waited = &mut self.delays[i % FLOOR];
                *waited = delay.min(*waited);
            }
        }
        let young = self.route < FLOOR;
        self.route = (self.route + 1).min(FLOOR);
        let least = (0..self.route)
            .map(|i| self.delays[recent(i) % FLOOR])
            .fold(delay, i64::min);
        // A young route's floor only falls, as its quickest frames come in,
        // and each delay counts from the floor now. It may start lower than
        // any, so the route's first frame is due; at its `FLOOR`th arrival
        // it is what the route measured. A full route's floor rises when
        // the route slows, and each delay keeps the least it counted. A rise
        // under a frame is jitter, which the target follows anyway:
        // callbacks of mixed sizes hand packets over at times that move the
        // least of the last `FLOOR` by a few samples, and a target that
        // followed them would stretch playout by a frame.
        let measured = young && self.route == FLOOR;
        if measured || least < self.floor || !young && least - self.floor >= F {
            self.floor = least;
        }
        for i in (0..self.route).map(recent) {
            let over = self.delays[i % FLOOR] - self.floor;
            self.over.values[i] = match young {
                true => over,
                false => self.over.values[i].min(over),
            };
        }
    }

    /// Starts a stream at `first`, barring the frames before it. The
    /// stream's delay is measured from its first frame on: what the one
    /// before learned says nothing of the new sender or its route. That
    /// frame's delay is the floor, so it is on time, and the store after
    /// this sets the target from it alone.
    fn start(&mut self, now: i64, first: i64) -> i64 {
        for seq in first - SLOTS..first {
            let slot = &mut self.slots[index(seq)];
            slot.seq = seq;
            slot.len = 0;
        }
        self.over.clear();
        self.route = 0;
        self.led = 0;
        self.picture = 0;
        self.floor = now - first * F;
        // Nothing has played, so there is nothing to conceal with: until
        // the first frame is due the track is silent, and a late first frame
        // is waited for. Concealing here would make libopus fade the first
        // word in.
        self.concealed = self.most();
        self.next = Some(first);
        self.heard = first;
        self.newest = first;
        first
    }
}

#[cfg(test)]
#[path = "jitter_cases.rs"]
mod cases;

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = SAMPLE_RATE as i64 / 1000;

    #[test]
    fn a_share_holds_what_its_sound_or_its_picture_needs_whichever_is_longer() {
        assert_eq!(
            share_hold(30 * MS, 10 * MS),
            30 * MS,
            "the sound needs more"
        );
        assert_eq!(
            share_hold(10 * MS, 45 * MS),
            45 * MS,
            "the picture lags more"
        );
        assert_eq!(share_hold(20 * MS, 0), 20 * MS, "a picture on time");
    }

    #[test]
    fn a_share_never_holds_past_80_ms() {
        assert_eq!(share_hold(10 * MS, 300 * MS), 80 * MS, "a late picture");
        assert_eq!(share_hold(150 * MS, 0), 80 * MS, "a sound with much jitter");
        assert_eq!(share_hold(80 * MS, 80 * MS), 80 * MS);
    }

    /// The tick at which the first frame plays, of a stream whose every
    /// frame comes on time.
    fn first_played(pace: Pace) -> usize {
        let mut jitter = JitterBuffer::default();
        jitter.set_pace(pace);
        for k in 0..40 {
            jitter.push((k * FRAME) as u64, k as u32, &[1], false);
            if let Some(Playout::Packet(_)) = jitter.pop() {
                return k;
            }
        }
        panic!("nothing played");
    }

    #[test]
    fn a_shares_sound_waits_for_its_picture_up_to_the_cap() {
        let voice = first_played(Pace::Voice);
        let on_time = first_played(Pace::Share {
            picture: Duration::ZERO,
        });
        assert_eq!(on_time, voice, "a picture on time adds nothing");
        let lagging = first_played(Pace::Share {
            picture: Duration::from_millis(60),
        });
        assert_eq!(lagging, 3, "60 ms, three frames, after the first came");
        let late = first_played(Pace::Share {
            picture: Duration::from_millis(500),
        });
        assert_eq!(late, 4, "no more than 80 ms");
    }

    /// The delay over the floor, in frames, that five minutes of talks
    /// teach: a second each, a second apart, on a link with no jitter. Of
    /// each talk, `waited` frames come with the one after them, as a
    /// sender's pre-roll does.
    fn taught(waited: usize, lost: impl Fn(usize) -> bool) -> i64 {
        let mut jitter = JitterBuffer::default();
        for k in 0..15_000 {
            let (talk, at) = (k / 100 * 100, k % 100);
            let came = match at {
                ..50 if at < waited => talk..talk,
                ..50 if at == waited => talk..k + 1,
                ..50 => k..k + 1,
                _ => k..k,
            };
            for seq in came.filter(|&seq| !lost(seq)) {
                jitter.push((k * FRAME) as u64, seq as u32, &[1], true);
            }
            jitter.pop();
            jitter.skip();
        }
        (jitter.target - jitter.floor + F - 1) / F
    }

    /// What a talk's first frames waited for the frame that opened it is
    /// no jitter, also where some of them are lost.
    #[test]
    fn a_pre_roll_teaches_no_delay() {
        for waited in 0..=PRE_ROLL {
            assert_eq!(taught(waited, |_| false), 0, "{waited} frames waited");
            // One in ten lost: the FEC of the frame after repairs it.
            let lost = |seq: usize| seq % 10 == 3;
            assert_eq!(taught(waited, lost), 1, "{waited} waited, some lost");
        }
        assert!(
            taught(PRE_ROLL + 4, |_| false) > 0,
            "the network's hold counts"
        );
    }

    /// How many frames a minute of a share's sound conceals and deletes. It
    /// comes on time, and its picture's delay is each of `pictures`, in ms,
    /// for half a second in turn.
    fn glitches(pictures: [u64; 2]) -> (usize, usize) {
        let mut jitter = JitterBuffer::default();
        let (mut concealed, mut deleted) = (0, 0);
        for k in 0..3000 {
            let picture = Duration::from_millis(pictures[k / 25 % 2]);
            jitter.set_pace(Pace::Share { picture });
            jitter.push((k * FRAME) as u64, k as u32, &[1], false);
            concealed += usize::from(jitter.pop() == Some(Playout::Conceal));
            deleted += usize::from(jitter.skip().is_some());
        }
        (concealed, deleted)
    }

    #[test]
    fn a_shares_sound_plays_on_while_its_pictures_delay_wobbles() {
        assert_eq!(glitches([21, 21]), (0, 0), "a steady delay");
        // The first rise alone moves the sound.
        assert_eq!(glitches([19, 21]), (1, 0), "around a frame");
        assert_eq!(glitches([39, 41]), (1, 0), "around two frames");
        let (concealed, deleted) = glitches([20, 60]);
        assert!(concealed > 50 && deleted > 50, "a real change is followed");
    }
}
