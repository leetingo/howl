//! This user's one share and one watch, on any server, the shares each
//! room runs, and what each session's plane was told of them.

use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use howl_proto::{
    Codecs, MAX_LAYERS, ServerMsg, ShareEnd, ShareId, ShareInfo, ShareKind, ShareRefusal,
};
use tokio::time::Instant;

use super::fx::Fx;
use super::media::Voices;
use super::{Out, RoomState};
use crate::prepare;
use crate::share::{self, PlaneEvent};
use crate::store::Prefs;
use crate::view::{
    ChannelId, Color, Playback, ServerKey, ShareLayer, ShareProblem, ShareSource, Sharing, Started,
    Still, Update, UserId, Volume, WatchGoal, WatchLayers,
};

/// Why a share or a watch ended, and that a watched share stopped, show
/// this long.
const SHARE_NOTE_LIFETIME: Duration = Duration::from_secs(3);
/// How long a watch waits for a share the server says is lost with its
/// sharer's link, or that the list after this user's own drop lacks, or
/// that runs while no path reaches its sharer, as their network drops
/// for a moment. A sharer whose link drops retries after 0.5, 1, 2, 4 and
/// 8 s (`BACKOFF_MS`), so one back within those tries, as after a
/// server's restart, shares it again inside the wait. A server stops a
/// lost share sooner, after `howl_proto::SHARE_GRACE`, once its sharer is
/// not back.
const SHARE_HOLD: Duration = Duration::from_secs(20);
/// The most share starts a server's entry keeps; older ones fall off.
const KEPT_STARTS: usize = 100;

/// This user's share and watch. One of each at most, on any server.
pub(super) struct Shares {
    /// What the user chose to share in their channel, sent again after a
    /// dropped link once back there. Leaving the channel ends it.
    mine: Option<(ServerKey, Shared)>,
    /// The share the user chose to watch, until it stops, or until the
    /// wait for a sharer lost with their link or path is over.
    watch: Option<(ServerKey, Watched)>,
    /// The id of the next share this user starts. It counts on from a
    /// random start, so no other client's share takes it.
    next: ShareId,
    /// Whether the device's screen shows this user's own share.
    pub(super) preview: bool,
    /// Whether the front end shows the shares' stats.
    show_stats: bool,
    /// Whether the front end shows the watched share's picture.
    picture: bool,
    /// The app is in the background, where a camera share pauses.
    background: bool,
    /// What this device encodes, learned as its first share began. No
    /// share goes to a plane before: the plane asks `Video::encodes` on
    /// the link's task, which a first probe would hold up, voice too.
    encodes: Option<Codecs>,
}

struct Shared {
    /// The share's id on the server: the same while the user shares this
    /// kind in this channel, also over a dropped link, so its watchers
    /// keep it.
    id: ShareId,
    source: ShareSource,
    /// The channel the user shared to, where alone it goes out. A new
    /// session may start in another: a server before wire revision 5
    /// starts it in the first channel, and one of 5 on in the channel the
    /// user chose last.
    channel: ChannelId,
}

pub(super) struct Watched {
    share: ShareId,
    sharer: UserId,
    kind: ShareKind,
    /// The layer this user chose of the share; `None` is the largest the
    /// path carries.
    layer: Option<Chosen>,
    /// As the room showed them when the watch began, for the notice that
    /// the share stopped and the watch's title while the sharer is away.
    name: String,
    color: Color,
    /// Until when the watch waits for its sharer to come back, once its
    /// share was lost with their link or no path reached them:
    /// `SHARE_HOLD` from then.
    until: Option<Instant>,
    /// A path carried the share, so its sharer was reachable: a lane
    /// that then finds no path waits for them.
    carried: bool,
    /// The size of its picture, once one came.
    size: Option<ShareLayer>,
    /// The watch this one replaced, whose lane the plane keeps until the
    /// server takes this one, and goes back to if it refuses.
    replaced: Option<Box<Watched>>,
}

/// A layer chosen of a watched share. The user chooses a size, while the
/// sharer hears a place in its offer, which another quality of the share
/// or another size of its source moves.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Chosen {
    place: u8,
    /// Its lines, as the menu names it: 720 of 720p. `None` until the
    /// sharer offers a layer at that place.
    lines: Option<u32>,
}

impl Chosen {
    fn at(place: u8, offer: &[(u32, u32)]) -> Self {
        let lines = offer.get(usize::from(place)).copied().map(lines);
        Self { place, lines }
    }

    /// The same choice in the sharer's new `offer`: its size, or the
    /// largest below it. With none so small, the last place there may be,
    /// where a sharer sends its smallest: the first offers of an encoder
    /// list only the largest layers.
    fn follow(self, offer: &[(u32, u32)]) -> Self {
        let Some(chosen) = self.lines else {
            return Self::at(self.place, offer);
        };
        let place = (offer.iter()).position(|size| lines(*size) <= chosen);
        Self {
            place: place.unwrap_or(MAX_LAYERS - 1) as u8,
            ..self
        }
    }
}

/// The lines of a picture, either way up.
fn lines((width, height): (u32, u32)) -> u32 {
    width.min(height)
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
            carried: false,
            size: None,
            replaced: None,
        })
    }

    /// Tells the room's user that the share they watched stopped.
    pub(super) fn stopped(self, room: &mut RoomState, id: u64, now: Instant) {
        let until = now + SHARE_NOTE_LIFETIME;
        room.stopped_sharing(self.sharer, self.name, self.color, id, until);
    }

    /// Tells the room's user why the wait for the sharer ended the watch:
    /// a share that still runs had no path to it, else it stopped.
    pub(super) fn gave_up(self, room: &mut RoomState, id: u64, now: Instant) {
        if Self::of(room, self.share).is_some() {
            room.shares.problem(ShareProblem::Unreachable, now);
        } else {
            self.stopped(room, id, now);
        }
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
            picture: true,
            background: false,
            encodes: None,
        }
    }

    /// Whether a share waits to learn what this device encodes.
    pub(super) fn wants_encodes(&self) -> bool {
        self.mine.is_some() && self.encodes.is_none()
    }

    /// What this device encodes. A device that found none ends the share,
    /// whose server this gives, and learns again as the next begins: the
    /// hardware may have been busy for a moment.
    pub(super) fn learned(&mut self, encodes: Codecs) -> Option<ServerKey> {
        if encodes == Codecs::default() {
            return self.mine.take().map(|(key, _)| key);
        }
        self.encodes = Some(encodes);
        None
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

    pub(super) fn set_picture(&mut self, on: bool) {
        self.picture = on;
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
    /// A watch of the share already held, also the one the plane's lane
    /// still serves, goes on as it was: no new lane tells of its path.
    pub(super) fn watch(
        &mut self,
        key: ServerKey,
        share: Option<ShareId>,
        mut room: Option<&mut RoomState>,
    ) -> Option<()> {
        match share {
            Some(share) => {
                let r = room.as_deref()?;
                let fresh = Watched::of(r, share)?;
                let lane = r.shares.on_link.watching.map(|(u, _)| u);
                let mut held = match self.watch.take_if(|(k, _)| *k == key) {
                    Some((_, mut w)) => {
                        let replaced = w.replaced.take().map(|w| *w);
                        [Some(w), replaced]
                    }
                    None => [None, None],
                };
                let mut take = |f: &dyn Fn(&Watched) -> bool| {
                    held.iter_mut().find(|w| w.as_ref().is_some_and(f))?.take()
                };
                let mut watched = take(&|w| w.share == share).unwrap_or(fresh);
                watched.replaced = take(&|w| Some(w.sharer) == lane).map(Box::new);
                self.watch = Some((key, watched));
            }
            None => {
                self.watch.take_if(|(k, _)| *k == key);
            }
        }
        clear_problem(room.take());
        Some(())
    }

    /// The user chose the layer at this place of the offer in `room`, for
    /// the watch on `key`; whether that changed the choice.
    pub(super) fn watch_layer(
        &mut self,
        key: ServerKey,
        layer: Option<u8>,
        room: Option<&RoomState>,
    ) -> bool {
        let offer = room.map_or(&[][..], |r| &r.shares.on_link.offer.0);
        let layer = layer.map(|place| Chosen::at(place, offer));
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

    /// A share whose channel `room` lacks ends: it would wait for ever for
    /// the user to be back there. With the link up, the server moves the
    /// user out of a channel it deletes, which ends the share before.
    pub(super) fn forget_gone(&mut self, key: ServerKey, room: &mut RoomState, now: Instant) {
        let gone =
            |(k, s): &mut (ServerKey, Shared)| *k == key && room.channel(s.channel).is_none();
        if self.mine.take_if(gone).is_some() {
            room.shares.problem(ShareProblem::NoChannel, now);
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
        id: u64,
        now: Instant,
    ) -> bool {
        // The share the server says stopped for good.
        let mut stopped = None;
        let listed =
            (self.watch_on(key)).is_some_and(|w| room.shares.list.iter().any(|s| s.id == w.share));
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
                lanes.on_link.stills.clear();
                lanes.list = all;
                lanes.known = true;
            }
            ServerMsg::Still { share, jpeg } => {
                let shows = |s: &ShareInfo| s.id == share && watchable(room, s);
                if room.shares.list.iter().any(shows) {
                    let still = jpeg.map(|j| prepare::shown(&j));
                    let stills = &mut room.shares.on_link.stills;
                    // One that does not decode leaves the one before.
                    if !matches!(still, Some(None)) {
                        stills.retain(|(s, _)| *s != share);
                    }
                    stills.extend(still.flatten().map(|still| (share, still)));
                }
                return false;
            }
            // The link gives the plane the refusals of a watch.
            ServerMsg::ShareRefused(ShareRefusal::TooManyShares) => {
                // `reconcile` stops the plane, which would go on to take
                // pictures of the source.
                self.mine.take_if(|(k, _)| *k == key);
                room.shares.problem(ShareProblem::TooManyShares, now);
                return false;
            }
            _ => return false,
        }
        room.shares.keep_stills();
        // The watch ends with its share, and the user hears whose; a
        // share lost with its sharer's link, or missing from the list,
        // may run again with its sharer back, so the watch waits for it
        // until it is listed again.
        let Some((_, w)) = (self.watch.as_mut()).filter(|(k, _)| *k == key && room.shares.known)
        else {
            return false;
        };
        let ended = match room.shares.list.iter().find(|s| s.user == w.sharer) {
            Some(s) if s.id == w.share => {
                if !listed {
                    w.until = None;
                }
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
                // The plane went back to the lane the server kept, and the
                // watch it served goes on as it was.
                let lanes = &room.shares;
                let kept = lanes.on_link.watching.and_then(|(u, _)| lanes.sharing(u));
                let replaced = (self.watch.take_if(|(k, _)| *k == key))
                    .and_then(|(_, w)| w.replaced)
                    .map(|w| *w);
                let kept = kept.and_then(|s| {
                    let fresh = Watched::of(room, s.id)?;
                    Some(replaced.filter(|w| w.share == s.id).unwrap_or(fresh))
                });
                sent.watch = kept.as_ref().map(Watched::target);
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
                let Some((_, w)) =
                    (self.watch.as_mut()).filter(|(k, w)| *k == key && w.sharer == sharer)
                else {
                    return;
                };
                // A sharer who was reachable and whose share still runs
                // may be back soon: the plane gets a new lane meanwhile.
                if problem == ShareProblem::Unreachable
                    && w.carried
                    && Watched::of(room, w.share).is_some()
                {
                    w.until.get_or_insert(now + SHARE_HOLD);
                    sent.watch = None;
                } else {
                    self.watch = None;
                    room.shares.problem(problem, now);
                }
            }
            // A new lane's sharer offers its own, and its sound plays in a
            // new track; the same lane that found its path keeps both.
            PlaneEvent::Watching(feed) => {
                if let Some((u, true)) = feed
                    && let Some((_, w)) =
                        (self.watch.as_mut()).filter(|(k, w)| *k == key && w.sharer == u)
                {
                    w.carried = true;
                    if Watched::of(room, w.share).is_some() {
                        w.until = None;
                    }
                }
                let sharer = feed.map(|(u, _)| u);
                let lanes = &mut room.shares.on_link;
                let new = lanes.watching.map(|(u, _)| u) != sharer;
                let speaker =
                    (new && sharer.is_some()).then(|| voices.new_speaker(share_volume, fx));
                lanes.watching = feed;
                if new {
                    lanes.offer = (Vec::new(), None);
                    lanes.playback = Playback::Live;
                    lanes.reach = 0;
                    let old = std::mem::replace(&mut lanes.sound, speaker);
                    fx.extend(old.map(Out::Forget));
                }
            }
            PlaneEvent::Watchers(users) => room.shares.on_link.watchers = users,
            PlaneEvent::Previewing(on) => room.shares.on_link.previewing = on,
            PlaneEvent::Offer { layers, on } => {
                let sharer = room.shares.on_link.watching.map(|(u, _)| u);
                if let Some((_, w)) =
                    (self.watch.as_mut()).filter(|(k, w)| *k == key && Some(w.sharer) == sharer)
                {
                    w.layer = w.layer.map(|chosen| chosen.follow(&layers));
                }
                room.shares.on_link.offer = (layers, on);
                fx.server_changed();
            }
            PlaneEvent::Playback(playback) => {
                room.shares.on_link.playback = playback;
                fx.server_changed();
            }
            PlaneEvent::Reach(seconds) => {
                room.shares.on_link.reach = seconds;
                fx.server_changed();
            }
            PlaneEvent::Size(width, height) => {
                let shows = room.shares.on_link.watching.map(|(u, _)| u);
                if let Some((_, w)) =
                    (self.watch.as_mut()).filter(|(k, w)| *k == key && Some(w.sharer) == shows)
                {
                    w.size = Some(ShareLayer { width, height });
                    fx.server_changed();
                }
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
        // A link back from a drop may start in another channel: the share
        // waits until the user is back in the one it went out in.
        let here = room.map(RoomState::here);
        let mine = self.mine_on(key);
        let ready =
            self.encodes.is_some() && want == here && mine.is_some_and(|s| Some(s.channel) == here);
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
        if let Some(room) = room.filter(|r| sent.share.is_some() && r.stills()) {
            let mut viewers = room.others_here();
            viewers.sort_unstable_by_key(|u| u.0);
            if viewers != sent.viewers {
                sent.viewers.clone_from(&viewers);
                fx.out(Out::Plane(key, share::ToPlane::Viewers(viewers)));
            }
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
        let layer = self.watch_on(key).and_then(|w| w.layer).map(|c| c.place);
        if layer != sent.layer {
            sent.layer = layer;
            fx.out(Out::Plane(key, share::ToPlane::Layer(layer)));
        }
        if self.picture != sent.picture {
            sent.picture = self.picture;
            fx.out(Out::Plane(key, share::ToPlane::Picture(self.picture)));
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
            size: w.size,
        })
    }

    pub(super) fn layers_view(&self, key: ServerKey, room: &RoomState) -> WatchLayers {
        let offer = &room.shares.on_link.offer;
        let last = offer.0.len().checked_sub(1).map_or(u8::MAX, |n| n as u8);
        WatchLayers {
            offered: (offer.0.iter())
                .map(|&(width, height)| ShareLayer { width, height })
                .collect(),
            getting: offer.1,
            chosen: (self.watch_on(key).and_then(|w| w.layer)).map(|c| c.place.min(last)),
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
    /// With when it expires.
    pub(super) problem: Option<(ShareProblem, Instant)>,
    pub(super) on_link: OnLink,
}

/// What the shares have of one link. It ends with the link, though the
/// room stays on the screen while the link is dialed again.
#[derive(Default)]
pub(super) struct OnLink {
    /// The newest still of each share in this user's channel that has one.
    stills: Vec<(ShareId, Still)>,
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
    /// How many seconds behind live it can go.
    pub(super) reach: u32,
    /// The media's speaker for the sound of that share: a new one for each
    /// watch, so no sound of an earlier one plays in its track.
    pub(super) sound: Option<u32>,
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

    pub(super) fn still(&self, id: UserId) -> Option<Still> {
        let s = self.list.iter().find(|s| s.user == id)?;
        let mut stills = self.on_link.stills.iter();
        let (_, still) = stills.find(|(share, _)| *share == s.id)?;
        Some(still.clone())
    }

    /// Drops the stills of the shares that ended.
    fn keep_stills(&mut self) {
        let list = &self.list;
        let stills = &mut self.on_link.stills;
        stills.retain(|(share, _)| list.iter().any(|s| s.id == *share));
    }

    /// This user left the channel of every still here.
    pub(super) fn left_channel(&mut self) {
        self.on_link.stills.clear();
    }

    /// The link ended: its lanes, the preview and the sound of the watch
    /// went with it, and no one tells of a share that ends or shows
    /// something else, so the stills go too. The server sends them again.
    pub(super) fn drop_lanes(&mut self, fx: &mut Fx) {
        let ended = std::mem::take(&mut self.on_link);
        fx.extend(ended.sound.map(Out::Forget));
    }
}

/// What a session's plane was told of this user's share and watch.
pub(super) struct Sent {
    /// The share the server holds for this user once it reads what
    /// was sent, with the plane's quality for it and whether it is
    /// paused; a move or its end clears it.
    share: Option<(ShareId, ShareSource, share::Shape, bool)>,
    /// The others in the share's channel, by id, as the link's plane was
    /// last told while this user shares; a link starts with none.
    viewers: Vec<UserId>,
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
    /// Whether the link's watch shows its picture, as last told; a link
    /// starts with it.
    picture: bool,
    /// Whether the link reads its shares' stats, as last told.
    stats: bool,
}

impl Default for Sent {
    fn default() -> Self {
        Self {
            share: None,
            viewers: Vec::new(),
            share_request: 0,
            watch: None,
            watch_request: 0,
            sound: true,
            preview: false,
            layer: None,
            picture: true,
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
