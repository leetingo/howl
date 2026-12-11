//! This user's one share and one watch, on any server, the shares each
//! room runs, and what each session's plane was told of them.

use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use howl_proto::{ServerMsg, ShareEnd, ShareId, ShareInfo, ShareKind, ShareRefusal};
use tokio::time::Instant;

use super::fx::Fx;
use super::media::Voices;
use super::{Out, RoomState};
use crate::share::{self, PlaneEvent};
use crate::store::Prefs;
use crate::view::{
    ChannelId, Color, Playback, ServerKey, ShareLayer, ShareProblem, ShareSource, Sharing, Started,
    Update, UserId, Volume, WatchGoal, WatchLayers,
};

/// Why a share or a watch ended, and that a watched share stopped, show
/// this long.
const SHARE_NOTE_LIFETIME: Duration = Duration::from_secs(3);
/// How long a watch waits for a share the server says is lost with its
/// sharer's link, or that the list after this user's own drop lacks. A
/// sharer whose link drops retries after 0.5, 1, 2, 4 and 8 s
/// (`BACKOFF_MS`), so one back within those tries, as after a server's
/// restart, shares it again inside the wait. A server stops a lost share
/// sooner, after `howl_proto::SHARE_GRACE`, once its sharer is not back.
const SHARE_HOLD: Duration = Duration::from_secs(20);
/// The most share starts a server's entry keeps; older ones fall off.
const KEPT_STARTS: usize = 100;

/// This user's share and watch. One of each at most, on any server.
pub(super) struct Shares {
    /// What the user chose to share in their channel, sent again after a
    /// dropped link once back there. Leaving the channel ends it.
    mine: Option<(ServerKey, Shared)>,
    /// The share the user chose to watch, until it stops, or until the
    /// wait for one lost with its sharer's link is over.
    watch: Option<(ServerKey, Watched)>,
    /// The id of the next share this user starts. It counts on from a
    /// random start, so no other client's share takes it.
    next: ShareId,
    /// Whether the device's screen shows this user's own share.
    pub(super) preview: bool,
    /// Whether the front end shows the shares' stats.
    show_stats: bool,
    /// The app is in the background, where a camera share pauses.
    background: bool,
}

struct Shared {
    /// The share's id on the server: the same while the user shares this
    /// kind in this channel, also over a dropped link, so its watchers
    /// keep it.
    id: ShareId,
    source: ShareSource,
    /// The channel the user shared to, where alone it goes out. A new
    /// session starts in the first channel, which may be another.
    channel: ChannelId,
}

pub(super) struct Watched {
    share: ShareId,
    sharer: UserId,
    kind: ShareKind,
    /// The layer this user chose of the share; `None` is the largest the
    /// path carries.
    layer: Option<u8>,
    /// As the room showed them when the watch began, for the notice that
    /// the share stopped and the watch's title while the sharer is away.
    name: String,
    color: Color,
    /// Until when the watch waits for its share to run again, once it
    /// was lost with its sharer's link: `SHARE_HOLD` from then.
    until: Option<Instant>,
}

impl Watched {
    fn target(&self) -> share::Target {
        share::Target {
            share: self.share,
            sharer: self.sharer,
        }
    }

    /// A watch of `share`, while it runs in this user's channel and is
    /// another person's.
    fn of(room: &RoomState, share: ShareId) -> Option<Self> {
        let s = (room.shares.list.iter()).find(|s| s.id == share && watchable(room, s))?;
        let m = room.members.iter().find(|m| m.user.id == s.user)?;
        Some(Self {
            share,
            sharer: s.user,
            kind: s.kind,
            layer: None,
            name: m.user.name.clone(),
            color: m.user.color,
            until: None,
        })
    }

    /// Tells the room's user that the share they watched stopped.
    pub(super) fn stopped(self, room: &mut RoomState, id: u64, now: Instant) {
        let until = now + SHARE_NOTE_LIFETIME;
        room.stopped_sharing(self.sharer, self.name, self.color, id, until);
    }
}

fn watchable(room: &RoomState, s: &ShareInfo) -> bool {
    s.channel == room.here() && s.user != room.me_id()
}

impl Shares {
    pub(super) fn new() -> Self {
        Self {
            mine: None,
            watch: None,
            next: ShareId::generate(),
            preview: false,
            show_stats: false,
            background: false,
        }
    }

    #[cfg(test)]
    pub(super) fn number_from(&mut self, next: ShareId) {
        self.next = next;
    }

    pub(super) fn set_preview(&mut self, on: bool) {
        self.preview = on;
    }

    pub(super) fn set_show_stats(&mut self, on: bool) {
        self.show_stats = on;
    }

    pub(super) fn set_background(&mut self, on: bool) {
        self.background = on;
    }

    fn mine_on(&self, key: ServerKey) -> Option<&Shared> {
        (self.mine.as_ref())
            .filter(|(k, _)| *k == key)
            .map(|(_, s)| s)
    }

    fn watch_on(&self, key: ServerKey) -> Option<&Watched> {
        (self.watch.as_ref())
            .filter(|(k, _)| *k == key)
            .map(|(_, w)| w)
    }

    /// The one source this user shares, on any server, from the request
    /// to its end, also while its link is down.
    pub(super) fn goal(&self) -> Option<&ShareSource> {
        self.mine.as_ref().map(|(_, s)| &s.source)
    }

    /// Shares `source` in `channel` on `key`, in place of any other share.
    /// Another source of the same kind there changes the share, which its
    /// watchers keep.
    pub(super) fn start(
        &mut self,
        key: ServerKey,
        channel: ChannelId,
        source: ShareSource,
        room: Option<&mut RoomState>,
    ) {
        let id = match self.mine_on(key) {
            Some(s) if s.channel == channel && s.source.kind() == source.kind() => s.id,
            _ => self.next,
        };
        self.mine = Some((
            key,
            Shared {
                id,
                source,
                channel,
            },
        ));
        clear_problem(room);
        if id == self.next {
            self.next = ShareId(id.0.wrapping_add(1));
        }
    }

    pub(super) fn stop(&mut self, key: ServerKey, room: Option<&mut RoomState>) {
        self.mine.take_if(|(k, _)| *k == key);
        clear_problem(room);
    }

    /// Watches `share` on `key`, in place of any other watch, or stops
    /// watching there; `None` for a share that ended as the user asked.
    pub(super) fn watch(
        &mut self,
        key: ServerKey,
        share: Option<ShareId>,
        mut room: Option<&mut RoomState>,
    ) -> Option<()> {
        match share {
            Some(share) => {
                let watched = Watched::of(room.as_deref()?, share)?;
                self.watch = Some((key, watched));
            }
            None => {
                self.watch.take_if(|(k, _)| *k == key);
            }
        }
        clear_problem(room.take());
        Some(())
    }

    /// Whether the layer chosen of the watch on `key` changed.
    pub(super) fn watch_layer(&mut self, key: ServerKey, layer: Option<u8>) -> bool {
        match &mut self.watch {
            Some((k, w)) if *k == key && w.layer != layer => {
                w.layer = layer;
                true
            }
            _ => false,
        }
    }

    /// Ends the share and the watch on `key`.
    pub(super) fn end(&mut self, key: ServerKey) {
        self.mine.take_if(|(k, _)| *k == key);
        self.watch.take_if(|(k, _)| *k == key);
    }

    /// A move of this user's to `to`: a share and a watch belong to their
    /// channel, so going to another ends them, and going back to a share's
    /// channel after a dropped link keeps it.
    pub(super) fn going(&mut self, key: ServerKey, here: Option<ChannelId>, to: Option<ChannelId>) {
        let of_share = self.mine_on(key).map(|s| s.channel);
        if of_share.or(here) != to {
            self.mine.take_if(|(k, _)| *k == key);
        }
        if here != to {
            self.watch.take_if(|(k, _)| *k == key);
        }
    }

    /// The device ended the capture of `source`; the server it was
    /// shared on.
    pub(super) fn hold_stopped(&mut self, source: &ShareSource) -> Option<ServerKey> {
        let (key, _) = self.mine.take_if(|(_, s)| s.source == *source)?;
        Some(key)
    }

    /// The watch whose sharer did not come back in time, which ends.
    pub(super) fn wait_over(&mut self, now: Instant) -> Option<(ServerKey, Watched)> {
        let waited = |(_, w): &mut (ServerKey, Watched)| w.until.is_some_and(|until| until <= now);
        self.watch.take_if(waited)
    }

    pub(super) fn wait_until(&self) -> Option<Instant> {
        self.watch.as_ref()?.1.until
    }

    /// A share event of the server's, with notice `id` for a watched
    /// share that stopped; whether that showed.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_msg(
        &mut self,
        key: ServerKey,
        msg: ServerMsg,
        room: &mut RoomState,
        started: &mut Starts,
        sent: &mut Sent,
        id: u64,
        now: Instant,
    ) -> bool {
        // The share the server says stopped for good.
        let mut stopped = None;
        match msg {
            ServerMsg::ShareStarted(info) => {
                let sharer = (room.members.iter()).find(|m| m.user.id == info.user);
                let new = started.known.insert(info.id);
                if let Some(m) = sharer.filter(|m| m.user.id != room.me_id())
                    && info.channel == room.here()
                    && new
                {
                    started.list.push_back(Started {
                        share: info.id,
                        channel: info.channel,
                        sharer: info.user,
                        name: m.user.name.clone(),
                        color: m.user.color,
                        kind: info.kind,
                        at_ms: info.started,
                        read: false,
                    });
                    if started.list.len() > KEPT_STARTS {
                        started.list.pop_front();
                    }
                }
                let list = &mut room.shares.list;
                list.retain(|s| s.user != info.user && s.id != info.id);
                list.push(info);
            }
            ServerMsg::ShareChanged { id, paused, full } => {
                let list = &mut room.shares.list;
                if let Some(s) = list.iter_mut().find(|s| s.id == id) {
                    (s.paused, s.full) = (paused, full);
                }
            }
            // The server ends this user's share only on their stop or a
            // move, and the `Moved` after it settles what was sent.
            ServerMsg::ShareEnded { id, end } => {
                stopped = (end == ShareEnd::Stopped).then_some(id);
                room.shares.list.retain(|s| s.id != id);
            }
            // What ran as this session began, which ends what an earlier
            // session knew.
            ServerMsg::Shares(all) => {
                started.known.extend(all.iter().map(|s| s.id));
                let lanes = &mut room.shares;
                lanes.list = all;
                lanes.known = true;
            }
            // The link gives the plane the refusals of a watch.
            ServerMsg::ShareRefused(ShareRefusal::TooManyShares) => {
                self.mine.take_if(|(k, _)| *k == key);
                sent.share = None;
                room.shares.problem(ShareProblem::TooManyShares, now);
                return false;
            }
            _ => return false,
        }
        // The watch ends with its share, and the user hears whose; a
        // share lost with its sharer's link, or missing from the list,
        // may run again with its sharer back, so the watch waits for it.
        let Some((_, w)) = (self.watch.as_mut()).filter(|(k, _)| *k == key && room.shares.known)
        else {
            return false;
        };
        let ended = match room.shares.list.iter().find(|s| s.user == w.sharer) {
            Some(s) if s.id == w.share => {
                w.until = None;
                false
            }
            Some(_) => true,
            None if stopped == Some(w.share) => true,
            None => {
                w.until.get_or_insert(now + SHARE_HOLD);
                false
            }
        };
        if ended {
            let (_, gone) = self.watch.take().unwrap();
            gone.stopped(room, id, now);
        }
        ended
    }

    /// What the link's plane did.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_plane(
        &mut self,
        key: ServerKey,
        event: PlaneEvent,
        room: &mut RoomState,
        sent: &mut Sent,
        voices: &mut Voices,
        share_volume: Volume,
        now: Instant,
        fx: &mut Fx,
    ) {
        match event {
            PlaneEvent::ShareEnded { problem, request } => {
                // The user may have chosen another source since.
                if sent.share_request == request {
                    self.mine.take_if(|(k, _)| *k == key);
                    room.shares.problem(problem, now);
                }
            }
            PlaneEvent::WatchRefused { why, request } => {
                if sent.watch_request != request {
                    return;
                }
                // The plane went back to the lane the server kept.
                let lanes = &room.shares;
                let kept = lanes.watching.and_then(|(u, _)| lanes.sharing(u));
                let kept = kept.and_then(|s| Watched::of(room, s.id));
                sent.watch = kept.as_ref().map(Watched::target);
                self.watch.take_if(|(k, _)| *k == key);
                if let Some(w) = kept {
                    self.watch = Some((key, w));
                }
                let problem = match why {
                    ShareRefusal::TooManyWatchers(_) => ShareProblem::TooManyWatchers,
                    ShareRefusal::CannotDecode(_) => ShareProblem::Unsupported,
                    _ => ShareProblem::NotSharing,
                };
                room.shares.problem(problem, now);
            }
            PlaneEvent::WatchEnded { sharer, problem } => {
                let mine = |(k, w): &mut (ServerKey, Watched)| *k == key && w.sharer == sharer;
                if self.watch.take_if(mine).is_some() {
                    room.shares.problem(problem, now);
                }
            }
            // A new lane's sharer offers its own, and its sound plays in a
            // new track; the same lane that found its path keeps both.
            PlaneEvent::Watching(feed) => {
                let sharer = feed.map(|(u, _)| u);
                let lanes = &mut room.shares;
                let new = lanes.watching.map(|(u, _)| u) != sharer;
                let speaker =
                    (new && sharer.is_some()).then(|| voices.new_speaker(share_volume, fx));
                lanes.watching = feed;
                if new {
                    lanes.offer = (Vec::new(), None);
                    lanes.playback = Playback::Live;
                    let old = std::mem::replace(&mut lanes.sound, speaker);
                    fx.extend(old.map(Out::Forget));
                }
            }
            PlaneEvent::Watchers(users) => room.shares.watchers = users,
            PlaneEvent::Previewing(on) => room.shares.previewing = on,
            PlaneEvent::Offer { layers, on } => {
                room.shares.offer = (layers, on);
                fx.server_changed();
            }
            PlaneEvent::Playback(playback) => {
                room.shares.playback = playback;
                fx.server_changed();
            }
            PlaneEvent::Stats(stats) => {
                if self.show_stats {
                    fx.answer(Update::Stats { server: key, stats });
                }
            }
        }
    }

    /// Tells the link's plane what differs from what it was told: the
    /// share, once the user is back in its channel, the watch, while its
    /// share runs here, and the switches.
    pub(super) fn reconcile(
        &self,
        key: ServerKey,
        sent: &mut Sent,
        room: Option<&RoomState>,
        want: Option<ChannelId>,
        prefs: &Prefs,
        fx: &mut Fx,
    ) {
        let shape = share::Shape {
            quality: prefs.share_quality,
            fps: prefs.share_fps,
            bitrate: prefs.share_bitrate,
        };
        // A link back from a drop starts in the first channel: the share
        // waits until the user is back in the one it went out in.
        let here = room.map(RoomState::here);
        let mine = self.mine_on(key);
        let ready = want == here && mine.is_some_and(|s| Some(s.channel) == here);
        // The system stops the camera of an app in the background.
        let share = mine.map(|s| {
            let camera = matches!(s.source, ShareSource::Camera(_));
            (s.id, s.source.clone(), shape, camera && self.background)
        });
        if share != sent.share && (ready || share.is_none()) {
            sent.share_request += 1;
            fx.out(Out::Plane(
                key,
                share::ToPlane::Share {
                    paused: share.as_ref().is_some_and(|(.., paused)| *paused),
                    share: share.clone().map(|(id, source, ..)| (id, source)),
                    shape,
                    request: sent.share_request,
                },
            ));
            sent.share = share;
        }
        let watch = (self.watch_on(key))
            .filter(|w| room.is_some_and(|r| Watched::of(r, w.share).is_some()))
            .map(Watched::target);
        if watch != sent.watch {
            sent.watch = watch;
            sent.watch_request += 1;
            fx.out(Out::Plane(
                key,
                share::ToPlane::Watch {
                    watch,
                    request: sent.watch_request,
                },
            ));
        }
        if prefs.share_sound != sent.sound {
            sent.sound = prefs.share_sound;
            fx.out(Out::Plane(key, share::ToPlane::Sound(prefs.share_sound)));
        }
        if self.preview != sent.preview {
            sent.preview = self.preview;
            fx.out(Out::Plane(key, share::ToPlane::Preview(self.preview)));
        }
        let layer = self.watch_on(key).and_then(|w| w.layer);
        if layer != sent.layer {
            sent.layer = layer;
            fx.out(Out::Plane(key, share::ToPlane::Layer(layer)));
        }
        if self.show_stats != sent.stats {
            sent.stats = self.show_stats;
            fx.out(Out::Plane(key, share::ToPlane::Stats(self.show_stats)));
        }
    }

    pub(super) fn share_view(&self, key: ServerKey) -> Option<ShareSource> {
        self.mine_on(key).map(|s| s.source.clone())
    }

    pub(super) fn watch_view(&self, key: ServerKey, room: &RoomState) -> Option<WatchGoal> {
        self.watch_on(key).map(|w| WatchGoal {
            share: w.share,
            sharer: w.sharer,
            kind: w.kind,
            name: w.name.clone(),
            suffix: room.suffix(w.sharer, &w.name),
        })
    }

    pub(super) fn layers_view(&self, key: ServerKey, room: &RoomState) -> WatchLayers {
        let offer = &room.shares.offer;
        WatchLayers {
            offered: (offer.0.iter())
                .map(|&(width, height)| ShareLayer { width, height })
                .collect(),
            getting: offer.1,
            chosen: self.watch_on(key).and_then(|w| w.layer),
        }
    }
}

fn clear_problem(room: Option<&mut RoomState>) {
    if let Some(room) = room {
        room.shares.problem = None;
    }
}

/// What a room's session knows of the server's shares and its lanes.
#[derive(Default)]
pub(super) struct Lanes {
    /// Every share that runs on the server, as it states them.
    list: Vec<ShareInfo>,
    /// The server listed the shares to this session.
    pub(super) known: bool,
    /// The sharer whose lane the link holds, and whether a path carries
    /// its pictures.
    pub(super) watching: Option<(UserId, bool)>,
    /// Who has a lane to this user's share.
    pub(super) watchers: Vec<UserId>,
    /// Whether the device's screen shows this user's share.
    pub(super) previewing: bool,
    /// The layers the watched share is sent in, and the one this user
    /// gets.
    offer: (Vec<(u32, u32)>, Option<u8>),
    /// Where the watched share plays.
    pub(super) playback: Playback,
    /// The media's speaker for the sound of that share: a new one for each
    /// watch, so no sound of an earlier one plays in its track.
    pub(super) sound: Option<u32>,
    /// With when it expires.
    pub(super) problem: Option<(ShareProblem, Instant)>,
}

impl Lanes {
    pub(super) fn problem(&mut self, problem: ShareProblem, now: Instant) {
        self.problem = Some((problem, now + SHARE_NOTE_LIFETIME));
    }

    /// Drops the problem once it expired; whether it did.
    pub(super) fn expire(&mut self, now: Instant) -> bool {
        self.problem.take_if(|(_, until)| *until <= now).is_some()
    }

    pub(super) fn sharing(&self, id: UserId) -> Option<Sharing> {
        let s = self.list.iter().find(|s| s.user == id)?;
        Some(Sharing {
            id: s.id,
            channel: s.channel,
            kind: s.kind,
            started_ms: s.started,
            paused: s.paused,
            full: s.full,
        })
    }

    /// The link ended: its lanes and the sound of the watch went with it.
    pub(super) fn drop_lanes(&mut self, fx: &mut Fx) {
        self.watching = None;
        self.playback = Playback::Live;
        self.watchers.clear();
        fx.extend(self.sound.take().map(Out::Forget));
    }
}

/// What a session's plane was told of this user's share and watch.
pub(super) struct Sent {
    /// The share the server holds for this user once it reads what
    /// was sent, with the plane's quality for it and whether it is
    /// paused; a move or its end clears it.
    share: Option<(ShareId, ShareSource, share::Shape, bool)>,
    /// The number of the last `ToPlane::Share` to this link.
    share_request: u64,
    /// The share last asked of the link's plane, which puts it to the
    /// server and closes what the server holds past it.
    watch: Option<share::Target>,
    /// The number of the last `ToPlane::Watch` to this link.
    watch_request: u64,
    /// Whether the link's share carries its sound, as last told; a link
    /// starts with it.
    sound: bool,
    /// Whether the link's share shows on the device's screen, as last
    /// told; a link starts without it.
    preview: bool,
    /// The layer the link's plane was last told this user chose; a link
    /// starts with none.
    layer: Option<u8>,
    /// Whether the link reads its shares' stats, as last told.
    stats: bool,
}

impl Default for Sent {
    fn default() -> Self {
        Self {
            share: None,
            share_request: 0,
            watch: None,
            watch_request: 0,
            sound: true,
            preview: false,
            layer: None,
            stats: false,
        }
    }
}

impl Sent {
    /// The server ended the share this session held.
    pub(super) fn ended(&mut self) {
        self.share = None;
    }
}

/// The shares others started in this user's channel while this user was
/// there, oldest first, the newest `KEPT_STARTS`.
#[derive(Default)]
pub(super) struct Starts {
    list: VecDeque<Started>,
    /// Every share the server listed or said started, so one that starts
    /// again, as its sharer is back from a drop, is no news.
    known: HashSet<ShareId>,
}

impl Starts {
    /// Whether an unread start of `share` turned read.
    pub(super) fn read(&mut self, share: ShareId) -> bool {
        let unread = self.list.iter_mut().find(|s| s.share == share && !s.read);
        unread.map(|s| s.read = true).is_some()
    }

    pub(super) fn view(&self) -> Vec<Started> {
        self.list.iter().rev().cloned().collect()
    }
}
