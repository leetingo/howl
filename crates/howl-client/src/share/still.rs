//! When this user's share takes a picture of itself for the members of its
//! channel who do not watch it, and the thread that makes it.
//!
//! A picture is a keyframe of the share's own encoder, decoded on this
//! device. While someone watches, only a keyframe that the encoder makes
//! anyway counts: each watcher pays for one more. While no one does, or
//! each only hears the share, the plane asks the encoder for one, as `due`
//! says.

use std::sync::Arc;
use std::time::Duration;

use howl_proto::{ClientMsg, STILL_SIDE, ShareId};
use tokio::sync::{Notify, oneshot};
use tokio::task::spawn_blocking;
use tokio::time::Instant;

use crate::prepare;
use crate::video::{Video, VideoFrame};
use crate::view::UserId;

/// A share takes at most one picture in this long.
const EVERY: Duration = Duration::from_secs(60);
/// How long after its last picture a share whose picture no one watches
/// runs its encoder for the next one.
const IDLE_EVERY: Duration = Duration::from_secs(5 * 60);
/// How long a keyframe waits for one of a smaller layer: each layer's
/// first frame is one, and an encoder may start them a few frames apart.
const SETTLE: Duration = Duration::from_millis(500);

pub struct Stills {
    /// The share now; `None` while this user shares nothing.
    share: Option<ShareId>,
    /// The members in the share's channel besides this user.
    viewers: Vec<UserId>,
    /// When the newest picture of this share's source was taken.
    taken: Option<Instant>,
    /// When the encoder may next run for a picture alone.
    next: Instant,
    /// The keyframe to take, its layer, and until when it waits for one of
    /// a smaller layer.
    best: Option<(u8, VideoFrame, Instant)>,
    making: Option<Making>,
}

/// A picture on its way from the thread that makes it. A thread that found
/// none, or panicked, drops its end.
struct Making {
    jpeg: oneshot::Receiver<Vec<u8>>,
    /// The share it shows, while that runs with the same source.
    of: Option<ShareId>,
}

impl Stills {
    pub fn new() -> Self {
        Self {
            share: None,
            viewers: Vec::new(),
            taken: None,
            next: Instant::now(),
            best: None,
            making: None,
        }
    }

    /// `share` starts, shows another source, or ends: no picture of what
    /// it showed before goes out. The message that takes back the one the
    /// server may have, for after the news of the share.
    pub fn restart(&mut self, share: Option<ShareId>, now: Instant) -> Option<ClientMsg> {
        let stale = share.filter(|s| self.share == Some(*s) && self.taken.is_some());
        self.share = share;
        (self.taken, self.next, self.best) = (None, now, None);
        if let Some(making) = &mut self.making {
            making.of = None;
        }
        stale.map(|share| ClientMsg::Still { share, jpeg: None })
    }

    pub fn share(&self) -> Option<ShareId> {
        self.share
    }

    /// Someone who enters may see the newest picture, which the server has,
    /// unless it is older than `EVERY`.
    pub fn viewers(&mut self, viewers: Vec<UserId>, now: Instant) {
        let entered = viewers.iter().any(|v| !self.viewers.contains(v));
        if entered && self.may_take(now) {
            self.next = now;
        }
        self.viewers = viewers;
    }

    fn may_take(&self, now: Instant) -> bool {
        self.taken.is_none_or(|at| now >= at + EVERY)
    }

    /// When the encoder of a share whose picture no one watches should make
    /// one keyframe; never while no one could see the picture.
    pub fn due(&self) -> Option<Instant> {
        (self.share.is_some() && !self.viewers.is_empty()).then_some(self.next)
    }

    /// The encoder runs for a picture at `now`, whether or not it makes
    /// one.
    pub fn tried(&mut self, now: Instant) {
        self.next = now + IDLE_EVERY;
    }

    /// The encoder made the keyframe `frame` of `layer`; `last` when no
    /// smaller layer runs.
    pub fn keyframe(&mut self, layer: u8, frame: &VideoFrame, last: bool, now: Instant) {
        if self.share.is_none() || self.viewers.is_empty() || !self.may_take(now) {
            return;
        }
        let until = match &self.best {
            Some((best, ..)) if *best > layer => return,
            Some((.., until)) => *until,
            None => now + SETTLE,
        };
        let until = if last { now } else { until };
        self.best = Some((layer, frame.clone(), until));
    }

    /// The encoder stopped: what it made goes with it.
    pub fn stopped(&mut self) {
        self.best = None;
    }

    /// When `take` has work next.
    pub fn deadline(&self) -> Option<Instant> {
        let (.., until) = self.best.as_ref().filter(|_| self.making.is_none())?;
        Some(*until)
    }

    /// Starts making the picture of the keyframe that waited long enough,
    /// on a thread of its own, one at a time; whether it did. `wake` hears
    /// once it is made.
    pub fn take(&mut self, video: &Arc<dyn Video>, wake: &Arc<Notify>, now: Instant) -> bool {
        if self.deadline().is_none_or(|at| now < at) {
            return false;
        }
        let Some((_, frame, _)) = self.best.take() else {
            return false;
        };
        self.taken = Some(now);
        self.next = now + IDLE_EVERY;
        let (made, jpeg) = oneshot::channel();
        let (video, wake) = (video.clone(), wake.clone());
        spawn_blocking(move || {
            let largest = u32::from(STILL_SIDE);
            let still = video.still_of(&frame, (largest, largest));
            match still.and_then(|s| prepare::still(&s)) {
                Some(jpeg) => drop(made.send(jpeg)),
                None => drop(made),
            }
            wake.notify_one();
        });
        let of = self.share;
        self.making = Some(Making { jpeg, of });
        true
    }

    /// The picture for the server, once it is made and its share still
    /// runs.
    pub fn made(&mut self) -> Option<ClientMsg> {
        let making = self.making.as_mut()?;
        let jpeg = match making.jpeg.try_recv() {
            Ok(jpeg) => Some(jpeg),
            Err(oneshot::error::TryRecvError::Closed) => None,
            Err(oneshot::error::TryRecvError::Empty) => return None,
        };
        let share = self.making.take()?.of?;
        Some(ClientMsg::Still {
            share,
            jpeg: Some(jpeg?),
        })
    }
}
