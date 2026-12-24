//! What a watch keeps of its share to play again, and where it plays:
//! up to the last minute of whole frames and sound as they came, from a
//! keyframe on, and a playhead that is live, plays behind, or holds still.

use std::collections::VecDeque;
use std::time::Duration;

use tokio::time::Instant;

use crate::video::VideoFrame;
use crate::view::{MAX_REACH, Playback, Transport};

/// How far behind live a watch may play.
pub const WINDOW: Duration = Duration::from_secs(MAX_REACH as u64);
/// How far back and on a step goes.
pub const STEP: Duration = Duration::from_secs(10);
/// A watch that would play less than this behind live plays live: a
/// step forward then reaches live, and a short pause costs no way back.
const NEAR_LIVE: Duration = Duration::from_secs(1);

/// A frame as it came whole.
pub struct Kept {
    pub at: Instant,
    pub frame: VideoFrame,
    /// A frame before it was lost, so it decodes only after a keyframe.
    pub gap: bool,
}

/// A packet of the share's sound as it came.
pub struct Heard {
    pub at: Instant,
    pub frame: u32,
    pub packet: Vec<u8>,
}

impl Kept {
    /// What it holds in memory.
    fn cost(&self) -> usize {
        size_of::<Self>() + self.frame.data.capacity()
    }
}

impl Heard {
    fn cost(&self) -> usize {
        size_of::<Self>() + self.packet.capacity()
    }
}

/// The frames and sound kept, each numbered on from the first a watch
/// kept, so a number stays the same thing as the oldest go.
pub struct Rewind {
    /// The most it keeps, frames and sound with what holds them. A trim
    /// cuts at keyframes, which a watch asks for each 12 s, or sooner as
    /// the frames since the newest reach half of the cap, so the way back
    /// is up to that much shorter than what the cap holds.
    cap: usize,
    frames: VecDeque<Kept>,
    /// The number of the oldest frame kept.
    first: u64,
    /// The numbers of the keyframes kept, oldest first.
    keys: VecDeque<u64>,
    sounds: VecDeque<Heard>,
    first_sound: u64,
    bytes: usize,
    /// What the frames after the newest keyframe hold.
    since_key: usize,
    /// The newest frames decode only after a keyframe that has not come:
    /// one was lost since the last, or none came yet.
    broken: bool,
}

impl Rewind {
    pub fn new(cap: usize) -> Self {
        Self {
            cap,
            frames: VecDeque::new(),
            first: 0,
            keys: VecDeque::new(),
            sounds: VecDeque::new(),
            first_sound: 0,
            bytes: 0,
            since_key: 0,
            broken: true,
        }
    }

    pub fn push(&mut self, frame: VideoFrame, gap: bool, at: Instant) {
        let kept = Kept { at, frame, gap };
        if kept.frame.keyframe {
            self.keys.push_back(self.end());
            self.broken = false;
            self.since_key = 0;
        } else {
            self.broken |= gap;
            self.since_key += kept.cost();
        }
        self.bytes += kept.cost();
        self.frames.push_back(kept);
    }

    pub fn hear(&mut self, frame: u32, packet: Vec<u8>, at: Instant) {
        let heard = Heard { at, frame, packet };
        self.bytes += heard.cost();
        self.sounds.push_back(heard);
    }

    /// Lets go of the oldest frames, a keyframe and those up to the next
    /// at a time, while the next still reaches `WINDOW` back from `now`
    /// or the whole is over the cap; and of the sound older than any frame,
    /// or over the cap alone. `live` is the frame and the sound a live
    /// playhead takes next. No sound it has yet to take goes, nor a frame
    /// but one before a newer keyframe kept, so the live picture and sound
    /// go on while a keyframe is late.
    pub fn trim(&mut self, now: Instant, live: Option<(u64, u64)>) {
        let edge = now.checked_sub(WINDOW);
        let (live, live_sound) = live.unwrap_or((self.end(), self.sound_end()));
        loop {
            let next = self.keys.iter().copied().find(|&k| k > self.first);
            let over = self.bytes > self.cap;
            match next {
                Some(next) if over || edge.is_some_and(|e| self.at(next) <= e) => {
                    for kept in self.frames.drain(..(next - self.first) as usize) {
                        self.bytes -= kept.cost();
                    }
                    self.keys.retain(|&k| k >= next);
                    self.first = next;
                }
                // One keyframe's frames alone over the cap: none left can
                // be played back to without the rest.
                None if over && self.first < live => {
                    let gone = (live - self.first).min(self.frames.len() as u64);
                    for kept in self.frames.drain(..gone as usize) {
                        self.bytes -= kept.cost();
                    }
                    self.first += gone;
                    self.keys.clear();
                    self.broken = true;
                }
                None if over && !self.sounds.is_empty() => self.drop_sound(),
                _ => break,
            }
        }
        let oldest = self.frames.front().map(|k| k.at);
        let edge = now.checked_sub(WINDOW + STEP);
        while let Some(s) = self.sounds.front()
            && self.first_sound < live_sound
            && (oldest.is_some_and(|o| s.at < o) || edge.is_some_and(|e| s.at < e))
        {
            self.drop_sound();
        }
    }

    /// Lets go of the frames before `n` and the sound before `s`, as a
    /// watch that keeps nothing to go back in plays them. With its
    /// keyframes gone, it never asks for one to bound a seek.
    pub fn forget(&mut self, n: u64, s: u64) {
        let played = n.saturating_sub(self.first).min(self.frames.len() as u64);
        for kept in self.frames.drain(..played as usize) {
            self.bytes -= kept.cost();
        }
        self.first += played;
        self.keys.retain(|&k| k >= self.first);
        while self.first_sound < s && !self.sounds.is_empty() {
            self.drop_sound();
        }
    }

    fn drop_sound(&mut self) {
        if let Some(s) = self.sounds.pop_front() {
            self.bytes -= s.cost();
            self.first_sound += 1;
        }
    }

    fn at(&self, n: u64) -> Instant {
        self.frames[(n - self.first) as usize].at
    }

    pub fn first(&self) -> u64 {
        self.first
    }

    /// Whether frame `n` and sound `s` on are kept: a trim lets go of
    /// what a playhead that holds still or plays behind was at.
    pub fn holds(&self, n: u64, s: u64) -> bool {
        n >= self.first && s >= self.first_sound
    }

    /// The number the next frame gets.
    pub fn end(&self) -> u64 {
        self.first + self.frames.len() as u64
    }

    fn sound_end(&self) -> u64 {
        self.first_sound + self.sounds.len() as u64
    }

    /// Whether the frames after the newest keyframe kept hold half of the
    /// cap; `None` with no keyframe kept.
    pub fn half_since_key(&self) -> Option<bool> {
        self.keys.back().map(|_| self.since_key >= self.cap / 2)
    }

    pub fn frame(&self, n: u64) -> Option<&Kept> {
        self.frames
            .get(usize::try_from(n.checked_sub(self.first)?).ok()?)
    }

    pub fn sound(&self, n: u64) -> Option<&Heard> {
        self.sounds
            .get(usize::try_from(n.checked_sub(self.first_sound)?).ok()?)
    }

    /// The number after the newest frame that came by `at`; after all of
    /// them for `None`.
    pub fn upto(&self, at: Option<Instant>) -> u64 {
        self.first
            + at.map_or(self.frames.len(), |at| {
                self.frames.partition_point(|k| k.at <= at)
            }) as u64
    }

    /// As `upto`, of the sound.
    pub fn sound_upto(&self, at: Option<Instant>) -> u64 {
        self.first_sound
            + at.map_or(self.sounds.len(), |at| {
                self.sounds.partition_point(|s| s.at <= at)
            }) as u64
    }

    /// The newest keyframe numbered below `n`.
    pub fn key_before(&self, n: u64) -> Option<u64> {
        let i = self.keys.partition_point(|&k| k < n);
        i.checked_sub(1).map(|i| self.keys[i])
    }

    /// The oldest keyframe numbered `n` or above.
    pub fn key_from(&self, n: u64) -> Option<u64> {
        self.keys.iter().copied().find(|&k| k >= n)
    }

    /// The oldest place a playhead may go at `now`: `WINDOW` back, or the
    /// oldest keyframe kept where that is newer. `None` with no keyframe.
    pub fn floor(&self, now: Instant) -> Option<Instant> {
        let key = self.at(*self.keys.front()?);
        Some(now.checked_sub(WINDOW).map_or(key, |edge| edge.max(key)))
    }

    /// When the oldest keyframe kept came.
    pub fn oldest(&self) -> Option<Instant> {
        self.keys.front().map(|&k| self.at(k))
    }

    /// When the newest frame came.
    pub fn newest(&self) -> Option<Instant> {
        self.frames.back().map(|k| k.at)
    }

    /// When the newest frame or sound came: where live is, as a still
    /// picture sends no frames while its sound goes on.
    pub fn live(&self) -> Option<Instant> {
        self.newest().max(self.sounds.back().map(|s| s.at))
    }

    /// When the first frame after the newest keyframe came: a seek
    /// decodes the frames since.
    pub fn stale_from(&self) -> Option<Instant> {
        let after = *self.keys.back()? + 1;
        (after < self.end()).then(|| self.at(after))
    }

    /// A frame was lost: those after it decode only after a keyframe.
    pub fn lose(&mut self) {
        self.broken = true;
    }

    pub fn broken(&self) -> bool {
        self.broken
    }

    /// What the frames and sound kept hold in memory.
    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// A playhead that plays `lag` behind live, or live where that is near.
fn behind(lag: Duration) -> Playhead {
    match lag < NEAR_LIVE {
        true => Playhead::Live,
        false => Playhead::Playing { lag },
    }
}

/// Where a watch plays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Playhead {
    /// What comes, as it comes.
    #[default]
    Live,
    /// What came `lag` ago.
    Playing { lag: Duration },
    /// What came at `at`, held.
    Paused { at: Instant },
}

impl Playhead {
    /// What it shows the frames up to at `now`; `None` live, all of them.
    pub fn at(self, now: Instant) -> Option<Instant> {
        match self {
            Playhead::Live => None,
            Playhead::Playing { lag } => Some(now.checked_sub(lag).unwrap_or(now)),
            Playhead::Paused { at } => Some(at),
        }
    }

    /// Where `t` takes it at `now`, with `floor` the oldest place it may
    /// go and `live` when the newest frame or sound came.
    pub fn after(
        self,
        t: Transport,
        now: Instant,
        floor: Option<Instant>,
        live: Option<Instant>,
    ) -> Self {
        let paused = matches!(self, Playhead::Paused { .. });
        let at = self.at(now).unwrap_or(now);
        let playing = |from: Instant| behind(now.saturating_duration_since(from));
        let to = |at: Instant| match paused {
            true => Playhead::Paused { at },
            false => playing(at),
        };
        match t {
            Transport::Pause => Playhead::Paused { at },
            Transport::Play if paused => playing(floor.map_or(at, |f| at.max(f))),
            Transport::Play => self,
            Transport::Back => match floor {
                Some(floor) => to(at.checked_sub(STEP).map_or(floor, |b| b.max(floor))),
                None => self,
            },
            Transport::Forward if self == Playhead::Live => self,
            Transport::Forward => {
                // A pause may hold a place no longer kept.
                let on = floor.map_or(at, |f| at.max(f)) + STEP;
                match live {
                    Some(live) if on < live => to(on),
                    _ => Playhead::Live,
                }
            }
            Transport::Live | Transport::To(0) => Playhead::Live,
            Transport::To(seconds) => {
                let back = Duration::from_secs(seconds.into());
                match floor {
                    Some(floor) => to(now.checked_sub(back).map_or(floor, |b| b.max(floor))),
                    None => self,
                }
            }
        }
    }

    /// A playhead that plays behind `floor` moves up to it, as what it
    /// would play is no longer kept, and plays live once that is near
    /// live. A paused one moves only as it plays or steps.
    pub fn clamp(self, now: Instant, floor: Option<Instant>) -> Self {
        match (self, floor) {
            (Playhead::Playing { lag }, Some(floor)) if now.checked_sub(lag) < Some(floor) => {
                behind(now.saturating_duration_since(floor))
            }
            _ => self,
        }
    }

    /// How the user sees it at `now`.
    pub fn playback(self, now: Instant, floor: Option<Instant>) -> Playback {
        // Up, so a watch any time behind never reads as live.
        let seconds = |d: Duration| d.as_secs_f64().ceil() as u32;
        let behind = |at: Instant| {
            let at = floor.map_or(at, |f| at.max(f));
            seconds(now.saturating_duration_since(at))
        };
        match self {
            Playhead::Live => Playback::Live,
            Playhead::Playing { lag } => Playback::Behind {
                seconds: seconds(lag),
                paused: false,
            },
            Playhead::Paused { at } => Playback::Behind {
                seconds: behind(at),
                paused: true,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use howl_proto::Codec;

    use super::*;

    const S: Duration = Duration::from_secs(1);
    const MS: Duration = Duration::from_millis(1);
    const CAP: usize = 16 << 20;

    fn frame(keyframe: bool, len: usize) -> VideoFrame {
        VideoFrame {
            codec: Codec::H264,
            keyframe,
            data: vec![0; len],
        }
    }

    /// A store of `secs` seconds of frames at 10 a second from `t`, with a
    /// keyframe every `key` seconds.
    fn kept(t: Instant, secs: u64, key: u64) -> Rewind {
        let mut r = Rewind::new(CAP);
        for n in 0..secs * 10 {
            r.push(
                frame(n.is_multiple_of(key * 10), 100),
                false,
                t + Duration::from_millis(n * 100),
            );
        }
        r
    }

    #[test]
    fn it_keeps_a_minute_back_from_a_keyframe_and_lets_go_a_keyframe_at_a_time() {
        let t = Instant::now();
        let mut r = kept(t, 75, 10);
        let now = t + 75 * S;
        r.trim(now, None);
        // The keyframe at 10 s is the newest at or before 15 s.
        assert_eq!(r.frame(r.first()).map(|k| k.at), Some(t + 10 * S));
        assert!(r.frame(r.first()).unwrap().frame.keyframe);
        assert_eq!(r.floor(now), Some(t + 15 * S), "a minute back");
        let mut r = kept(t, 75, 10);
        r.trim(t + 69 * S, None);
        assert_eq!(r.frame(r.first()).map(|k| k.at), Some(t), "not yet");
    }

    #[test]
    fn it_keeps_at_most_the_cap_cutting_at_keyframes() {
        let t = Instant::now();
        let mut r = Rewind::new(CAP);
        // The cap holds 12 s, so 10 s from a keyframe.
        let len = CAP / 120;
        for n in 0..300u64 {
            r.push(
                frame(n.is_multiple_of(100), len),
                false,
                t + Duration::from_millis(n * 100),
            );
        }
        let now = t + 30 * S;
        r.trim(now, None);
        assert_eq!(r.first(), 200);
        assert_eq!(r.floor(now), Some(t + 20 * S));
        // One keyframe's frames alone past the cap: nothing kept plays.
        let mut r = Rewind::new(CAP);
        for n in 0..150 {
            r.push(
                frame(n == 0, len),
                false,
                t + Duration::from_millis(n * 100),
            );
        }
        r.trim(t + 15 * S, None);
        assert_eq!((r.first(), r.end()), (150, 150));
        assert_eq!(r.floor(t + 15 * S), None);
        assert!(r.broken(), "it needs a keyframe");
        // What a live playhead has yet to take stays.
        let mut r = Rewind::new(CAP);
        for n in 0..150 {
            r.push(
                frame(n == 0, len),
                false,
                t + Duration::from_millis(n * 100),
            );
        }
        r.trim(t + 15 * S, Some((140, 0)));
        assert_eq!((r.first(), r.end()), (140, 150));
        assert!(r.broken());
    }

    /// What the frames and sound kept hold in memory.
    fn held(r: &Rewind) -> usize {
        let frames = r.frames.iter().map(|k| k.frame.data.capacity());
        let sounds = r.sounds.iter().map(|s| s.packet.capacity());
        frames.chain(sounds).sum()
    }

    #[test]
    fn the_cap_counts_what_frames_and_sound_hold() {
        let t = Instant::now();
        let mut r = Rewind::new(CAP);
        // 60 frames a second of 13,980 bytes, each in a buffer with room
        // for 12 whole fragments, and a keyframe every 10 s.
        for n in 0..3600u64 {
            let mut data = Vec::with_capacity(12 * 1258);
            data.resize(13_980, 0);
            let keyframe = n.is_multiple_of(600);
            let at = t + Duration::from_micros(n * 16_667);
            let frame = VideoFrame {
                codec: Codec::H264,
                keyframe,
                data,
            };
            r.push(frame, false, at);
            if n % 3 == 0 {
                r.hear(n as u32, vec![0; 1164], at);
            }
            r.trim(at, None);
            assert!(held(&r) <= CAP, "{} at frame {n}", held(&r));
        }
    }

    #[test]
    fn sound_alone_over_the_cap_goes_oldest_first() {
        let t = Instant::now();
        let mut r = Rewind::new(CAP);
        r.push(frame(true, 100), false, t);
        for n in 0..50 {
            r.hear(n, vec![0; 1 << 20], t + MS * n);
        }
        r.trim(t + S, None);
        assert!(held(&r) <= CAP);
        assert_eq!(r.sound(49).map(|s| s.frame), Some(49), "the newest stays");
        assert_eq!(r.sound(0).map(|s| s.frame), None);
    }

    #[test]
    fn a_lost_frame_marks_the_frames_after_it_until_a_keyframe() {
        let t = Instant::now();
        let mut r = Rewind::new(CAP);
        assert!(r.broken(), "no keyframe yet");
        r.push(frame(true, 1), false, t);
        assert!(!r.broken());
        r.push(frame(false, 1), true, t + MS);
        assert!(r.broken());
        assert!(r.frame(1).unwrap().gap);
        r.push(frame(true, 1), false, t + 2 * MS);
        assert!(!r.broken());
        assert_eq!(r.key_before(2), Some(0));
        assert_eq!(r.key_before(3), Some(2));
    }

    #[test]
    fn sound_older_than_every_frame_goes() {
        let t = Instant::now();
        let mut r = kept(t, 75, 10);
        for n in 0..75 * 50 {
            r.hear(n, vec![0; 10], t + Duration::from_millis(u64::from(n) * 20));
        }
        r.trim(t + 75 * S, None);
        assert_eq!(
            r.sound(r.sound_upto(Some(t))).map(|s| s.at),
            Some(t + 10 * S)
        );
    }

    fn after(p: Playhead, t: Transport, now: Instant, r: &Rewind) -> Playhead {
        p.after(t, now, r.floor(now), r.live())
    }

    #[test]
    fn a_pause_at_live_falls_behind_as_time_goes_and_plays_on_from_there() {
        let t = Instant::now();
        let r = kept(t, 30, 10);
        let now = t + 30 * S;
        let paused = after(Playhead::Live, Transport::Pause, now, &r);
        assert_eq!(paused, Playhead::Paused { at: now });
        let later = now + 5 * S;
        let seen = paused.playback(later, r.floor(later));
        assert_eq!(
            seen,
            Playback::Behind {
                seconds: 5,
                paused: true
            }
        );
        let playing = after(paused, Transport::Play, later, &r);
        assert_eq!(playing, Playhead::Playing { lag: 5 * S });
        assert_eq!(playing.at(later + S), Some(now + S));
    }

    #[test]
    fn back_steps_10_s_down_to_the_oldest_place_kept() {
        let t = Instant::now();
        let r = kept(t, 25, 10);
        let now = t + 25 * S;
        let back = after(Playhead::Live, Transport::Back, now, &r);
        assert_eq!(back, Playhead::Playing { lag: 10 * S });
        let back = after(back, Transport::Back, now, &r);
        assert_eq!(back, Playhead::Playing { lag: 20 * S });
        let back = after(back, Transport::Back, now, &r);
        assert_eq!(
            back,
            Playhead::Playing { lag: 25 * S },
            "the first keyframe"
        );
        let held = after(Playhead::Paused { at: now }, Transport::Back, now, &r);
        assert_eq!(held, Playhead::Paused { at: now - 10 * S }, "still paused");
        let none = Rewind::new(CAP);
        assert_eq!(
            after(Playhead::Live, Transport::Back, now, &none),
            Playhead::Live,
            "nothing to go back to"
        );
    }

    #[test]
    fn a_seek_goes_where_asked_within_what_is_kept() {
        let t = Instant::now();
        let r = kept(t, 25, 10);
        let now = t + 25 * S;
        let to = |p, seconds| after(p, Transport::To(seconds), now, &r);
        let held = Playhead::Paused { at: now - 3 * S };
        for (asked, lag) in [
            (1, S),
            (7, 7 * S),
            (24, 24 * S),
            (60, 25 * S),
            (999, 25 * S),
        ] {
            let playing = Playhead::Playing { lag };
            assert_eq!(to(Playhead::Live, asked), playing);
            assert_eq!(to(Playhead::Playing { lag: 12 * S }, asked), playing);
            let still = Playhead::Paused { at: now - lag };
            assert_eq!(to(held, asked), still, "still paused");
        }
        assert_eq!(to(held, 0), Playhead::Live);
        assert_eq!(to(Playhead::Playing { lag: 5 * S }, 0), Playhead::Live);
        let none = Rewind::new(CAP);
        let live = after(Playhead::Live, Transport::To(20), now, &none);
        assert_eq!(live, Playhead::Live, "nothing to go back to");
    }

    #[test]
    fn forward_steps_10_s_and_past_the_newest_frame_goes_live() {
        let t = Instant::now();
        let r = kept(t, 60, 10);
        let now = t + 60 * S;
        let behind = Playhead::Playing { lag: 25 * S };
        let on = after(behind, Transport::Forward, now, &r);
        assert_eq!(on, Playhead::Playing { lag: 15 * S });
        let on = after(on, Transport::Forward, now, &r);
        assert_eq!(on, Playhead::Playing { lag: 5 * S });
        assert_eq!(after(on, Transport::Forward, now, &r), Playhead::Live);
        let held = Playhead::Paused { at: now - 20 * S };
        let on = after(held, Transport::Forward, now, &r);
        assert_eq!(on, Playhead::Paused { at: now - 10 * S });
        assert_eq!(
            after(Playhead::Live, Transport::Forward, now, &r),
            Playhead::Live
        );
        assert_eq!(after(held, Transport::Live, now, &r), Playhead::Live);
    }

    /// A pause keeps its place while what is kept moves on past it: a step
    /// then goes on from the oldest place kept, and never past now.
    #[test]
    fn a_step_on_from_a_place_no_longer_kept_never_passes_the_newest_frame() {
        let t = Instant::now();
        let r = kept(t, 60, 10);
        let now = t + 60 * S;
        let held = Playhead::Paused { at: now - 40 * S };
        let on = |kept: Duration| held.after(Transport::Forward, now, Some(now - kept), r.live());
        assert_eq!(on(4 * S), Playhead::Live);
        assert_eq!(on(25 * S), Playhead::Paused { at: now - 15 * S });
    }

    #[test]
    fn forward_on_a_still_picture_with_sound_steps_10_s() {
        let t = Instant::now();
        let mut r = Rewind::new(CAP);
        r.push(frame(true, 100), false, t);
        for n in 0..60 * 50 {
            r.hear(n, vec![0; 10], t + Duration::from_millis(u64::from(n) * 20));
        }
        let now = t + 60 * S;
        let behind = Playhead::Playing { lag: 30 * S };
        let on = after(behind, Transport::Forward, now, &r);
        assert_eq!(on, Playhead::Playing { lag: 20 * S });
    }

    #[test]
    fn a_watch_that_would_play_under_a_second_behind_plays_live() {
        let t = Instant::now();
        let r = kept(t, 60, 10);
        let now = t + 60 * S;
        let behind = Playhead::Playing {
            lag: 10 * S + 400 * MS,
        };
        assert_eq!(after(behind, Transport::Forward, now, &r), Playhead::Live);
        let paused = after(Playhead::Live, Transport::Pause, now, &r);
        let soon = now + 600 * MS;
        assert_eq!(after(paused, Transport::Play, soon, &r), Playhead::Live);
        assert_eq!(
            paused.playback(soon, r.floor(soon)),
            Playback::Behind {
                seconds: 1,
                paused: true
            },
            "a part of a second counts"
        );
        let later = now + S + 200 * MS;
        assert_eq!(
            after(paused, Transport::Play, later, &r),
            Playhead::Playing { lag: S + 200 * MS }
        );
    }

    #[test]
    fn a_long_pause_plays_on_from_a_minute_back() {
        let t = Instant::now();
        let mut r = kept(t, 200, 10);
        let now = t + 200 * S;
        r.trim(now, None);
        let held = Playhead::Paused { at: t + 30 * S };
        let seen = held.playback(now, r.floor(now));
        assert_eq!(
            seen,
            Playback::Behind {
                seconds: 60,
                paused: true
            }
        );
        let playing = after(held, Transport::Play, now, &r);
        assert_eq!(playing, Playhead::Playing { lag: WINDOW });
    }

    #[test]
    fn a_playhead_behind_what_is_kept_moves_up_to_it() {
        let t = Instant::now();
        let now = t + 100 * S;
        let playing = Playhead::Playing { lag: 50 * S };
        let floor = Some(t + 70 * S);
        assert_eq!(playing.clamp(now, floor), Playhead::Playing { lag: 30 * S });
        assert_eq!(playing.clamp(now, Some(t + 40 * S)), playing);
        let held = Playhead::Paused { at: t };
        assert_eq!(held.clamp(now, floor), held);
    }

    /// A trim of what it played behind takes it up to live: it then shows
    /// as live, not as 0 s behind.
    #[test]
    fn a_playhead_moved_up_near_live_plays_live() {
        let t = Instant::now();
        let now = t + 100 * S;
        let playing = Playhead::Playing { lag: 5 * S };
        assert_eq!(playing.clamp(now, Some(now)), Playhead::Live);
        assert_eq!(playing.clamp(now, Some(now - 400 * MS)), Playhead::Live);
        assert_eq!(
            playing.clamp(now, Some(now - 2 * S)),
            Playhead::Playing { lag: 2 * S }
        );
    }

    /// Back with nothing kept before live, as just after a trim of a fast
    /// share, stays live.
    #[test]
    fn back_with_nothing_to_go_back_to_stays_live() {
        let t = Instant::now();
        let mut r = Rewind::new(CAP);
        r.push(frame(true, 100), false, t);
        let now = t + 300 * MS;
        assert_eq!(
            after(Playhead::Live, Transport::Back, now, &r),
            Playhead::Live
        );
        assert_eq!(
            after(Playhead::Live, Transport::Back, now, &Rewind::new(CAP)),
            Playhead::Live
        );
    }
}
