//! One link's share plane: a lane to each watcher of this user's share and
//! to the sharer this user watches, on the link's media sockets, apart
//! from the voice socket. The plane owns no socket: the link sends what it
//! puts in `out`.
//!
//! A lane takes the best path that opens, in the order of `Via`, best
//! first: IPv6 straight, the LAN, IPv4 through both ends' NATs, and the
//! server's relay last. Both ends punch toward the other's candidates:
//! the addresses each end states, which the server passes on with the
//! class their range has, so IPv6 needs no IPv6 at the server. Every class
//! follows the same rules below; only the order differs. The sharer takes the path of the first
//! answer and tells the watcher, and the watcher follows the newest path
//! it hears of. While the candidates offer a better class than the path's,
//! the sharer punches for it every `RETRY`, and at once when new
//! candidates come. It tells the watcher to punch too (`Upgrade`), and
//! moves the lane once a better class answers; the lane keeps its
//! estimate and queue, so the move leaves no gap. A path lives while the other end
//! answers along it: the sharer's `Path` packets, the watcher's answers
//! and reports. When it dies, the lane punches again, takes the first
//! class that answers, and climbs from there. When no path opens, the sharer asks the server to
//! relay the lane, and both ends punch the server too. A relayed lane that
//! moves to a straight path gives the relay back. A lane whose straight
//! path stays slower than the relay tries the relay as well, if the server
//! relays any lane, and keeps it only if it carries more (`route`). The
//! share stops going to a watcher only if neither path carries the
//! smallest layer.
//!
//! The two ends of a lane make the keys of the share themselves
//! (`LaneKeys`), from the messages of a `Watch` and its answer; the server
//! holds only those of the packets that find and keep the path. Each end
//! punches at once, while the answer is on its way. The sharer sends
//! nothing of the share before the watcher's first packet of that layer
//! shows that it has the keys: what came earlier would count as lost. A
//! watch whose answer is false ends.
//!
//! On a path, the sharer paces each lane at its own estimate of what the
//! path carries, from the watcher's reports; each layer's encoder runs at
//! the lowest estimate of the lanes that get it, but not below the
//! layer's floor, less what it made over that, as of a keyframe. The
//! watcher asks for what it misses again, and the sharer sends it again
//! while the round trip is short enough for that to help.
//!
//! A device that can encodes the share in up to three layers, each a
//! smaller picture of the same capture. Each lane gets one layer: the one
//! its watcher chose, or the largest its estimate carries, and through
//! the relay only one that fits the relay's quality. Each layer has its
//! own budget, keyframes and debt, from the lanes that get it; a layer no
//! lane gets pauses. A lane numbers the frames it carries on from layer
//! to layer, and moves at a keyframe of the new one.
//!
//! Members who do not watch the share see a still of it (`still`). While no
//! one watches and no preview runs, the encoder runs for one keyframe for
//! that alone, silent, and a watcher that comes meanwhile keeps it.
//!
//! A watcher whose app shows the picture nowhere wants only the sound
//! (`Want::Nothing`): its lane gets no layer, and it stays a watcher. Its
//! own end lets go of the decoder and keeps the sound's place.
//!
//! While the user previews their own share, the plane decodes its frames
//! on this device as a watcher would, and keeps the encoder and its top
//! layer running for it as for a watcher.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use std::ops::{Deref, DerefMut};

use howl_proto::{
    Candidate, ClientMsg, Codec, Codecs, DEFAULT_RELAY_BITRATE, E2E_REV, Keypair, LaneAsk,
    LaneEnds, LaneHello, LaneId, LaneKeys, LaneSetup, MAX_LAYERS, MAX_WATCHERS, NO_PICTURE_REV,
    Offer, Packet, RELAY_BURST, Reach, Role, ServerKey, ShareId, ShareRefusal, Sound, Via, Want,
    choose, fragments, lane_id, lane_seq, renumber,
};
use howl_video::LEAST_BITRATE;
use tokio::net::UdpSocket;
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::video::{Decoding, LayerFrame, Layout, Video, VideoFrame, size_of};
use crate::view::{
    LayerStats, MAX_REACH, Playback, SendStats, ShareBitrate, ShareFps, ShareLayer, ShareProblem,
    ShareQuality, ShareSource, ShareStats, Transport, UserId, WatchStats, WatcherStats, fits,
};

mod layer;
#[cfg(test)]
mod plane_tests;
mod rate;
mod receive;
mod rewind;
mod route;
mod send;
#[cfg(test)]
mod sim_tests;
mod stats;
mod still;
mod worker;

use layer::{Choice, Weighed};
use receive::{Arrivals, Reassembly};
use rewind::{Playhead, Rewind};
use route::{Act, Route};
use send::Sending;
use stats::{History, Meter, permille};
use still::Stills;
pub use worker::{Captured, Item};
use worker::{Frames, Numbers, Worker, queue};

/// How often a lane with no path punches each candidate.
const PUNCH_INTERVAL: Duration = Duration::from_millis(20);
/// How long a lane punches before it gives up: where a NAT lets a path
/// open at all, it opens within a few round trips.
const PROBE: Duration = Duration::from_millis(1500);
/// How often each end sends along its path, so the other end knows it
/// works and any NAT on the way keeps its mapping.
const KEEPALIVE: Duration = Duration::from_secs(2);
/// A path with no answer for three keepalives is gone: the lane punches
/// for a new one.
const PATH_TIMEOUT: Duration = KEEPALIVE.saturating_mul(3);
/// How often a sharer that punches for a better path tells the watcher to
/// punch too: a port-restricted NAT lets a punch in only while its own
/// host punches back.
const UPGRADE_EVERY: Duration = Duration::from_millis(250);
/// How long a lane on a worse path than the watcher offers waits before it
/// punches for the better one again: a punch that failed mostly fails
/// again, and this bounds how long a short failure keeps a lane there.
const RETRY: Duration = Duration::from_secs(30);
/// How long a watcher whose lane found no path waits for the server to
/// answer the sharer's `Relay`: the sharer's punching may end a little
/// later than its own.
const RELAY_WAIT: Duration = Duration::from_secs(5);
/// What a relayed lane's estimate stays under at the relay's `bitrate`:
/// the bound, less room for the watcher's reports, so the server drops
/// none.
pub(crate) fn relay_target(bitrate: u32) -> u32 {
    bitrate / 10 * 9
}
/// What the share's sound costs a lane: Opus at `SHARE_BITRATE`, and at
/// most 64 bytes of datagram around each 20 ms of it.
const SOUND_COST: u32 = howl_audio::SHARE_BITRATE as u32 + 50 * 8 * 64;
/// The largest keyframe Howl's H.264 encoder made of a scrolling 4K
/// terminal at each quality, largest first.
const KEYFRAMES: [(ShareQuality, u32); 3] = [
    (ShareQuality::Original, 662_000),
    (ShareQuality::P1080, 220_000),
    (ShareQuality::P720, 105_000),
];

/// The largest picture a share sends while one watches through a relay of
/// `bitrate`: the largest whose keyframes fit the burst the sharer spends
/// at its target. A larger keyframe goes past the burst at the target's
/// pace, and the frames queued behind it come too late: they drop, and
/// the watcher asks for keyframe after keyframe. 720p fits from the least
/// bitrate a server takes.
pub fn relay_quality(bitrate: u32) -> ShareQuality {
    let burst = f64::from(relay_target(bitrate)) / 8.0 * RELAY_BURST.as_secs_f64();
    let fits = KEYFRAMES
        .iter()
        .find(|(_, bytes)| f64::from(*bytes) <= burst);
    fits.map_or(ShareQuality::P720, |(quality, _)| *quality)
}
/// How long a watcher waits for the keyframe it asked for before it asks
/// again: the request or the keyframe may be lost.
const KEY_RETRY: Duration = Duration::from_millis(250);
/// How long of frames since its newest keyframe a watcher that keeps the
/// share lets come before it wants the next, unless they reach half of
/// what it may keep sooner: a seek in what it keeps decodes at most about
/// this much, and a still picture costs none.
const KEY_EVERY: Duration = Duration::from_secs(10);
/// How much longer that watcher waits before it asks: a sharer before
/// 0.1.4 makes one unasked at `KEY_EVERY`, and an ask that crossed it
/// would make a second.
const KEY_LATE: Duration = Duration::from_secs(2);
/// The most a watch that keeps nothing to go back in holds of what it has
/// yet to play.
const BACKLOG: usize = 16 << 20;
/// The most frames a watch decodes without showing at a time, before the
/// link's task does what else is due: a seek may pass hundreds.
const SKIMS: usize = 16;
/// How soon a decoder too busy for the next frame of a seek gets it again.
const BUSY: Duration = Duration::from_millis(4);
/// How often a decoder that fails behind live goes back to the keyframe
/// before its place: a frame that always fails would seek again and again.
const RESEEK: Duration = Duration::from_secs(1);
/// The share's sound numbers its packets in 20 ms of time.
const SOUND_FRAME: Duration = Duration::from_millis(20);
/// A keyframe costs some nine ordinary frames, so a layer makes at most one
/// per this long, however many watchers ask; later requests wait for it.
const KEY_GAP: Duration = Duration::from_millis(500);
/// How long the encoder runs on after the last watcher leaves: a watcher
/// that comes back, or the next one, finds it running, and a capture is
/// slow to start.
const LINGER: Duration = Duration::from_secs(2);
/// How long the encoder of a share that no one watches runs for a keyframe
/// at most: a capture may take seconds to start, and a hidden window may
/// give no frame at all.
const GLIMPSE: Duration = Duration::from_secs(10);
/// A watcher lane and one to each watcher of this user's share.
const MAX_LANES: usize = MAX_WATCHERS + 1;
/// The lowest budget a layer gets, however slow a watcher's path, unless
/// a quarter of its ceiling is less: `floor`.
pub const FLOOR: u32 = 1_500_000;
const _: () = assert!(LEAST_BITRATE <= FLOOR);

/// The lowest budget of a layer whose encoder is given at most `ceiling`:
/// no encoder makes less than `LEAST_BITRATE`.
fn floor(ceiling: u32) -> u32 {
    (ceiling / 4).clamp(LEAST_BITRATE, FLOOR)
}
/// How long a watcher's estimate may stay under the floor of the
/// smallest layer it may get before the share stops going to it, unless
/// its lane tries the relay: one slow path must not hold every watcher's
/// picture down for long, but a dip of a few seconds, and the climb after
/// it, must not end a watch.
const TOO_SLOW: Duration = Duration::from_secs(10);
/// The boxes of the layers below the top one, which each shrinks to fit:
/// 1080p and 720p.
const LOWER: [(u32, u32); MAX_LAYERS - 1] = [(1920, 1080), (1280, 720)];
/// How often the stats are read while shown.
const STATS_EVERY: Duration = Duration::from_secs(1);
/// The encoder's bitrate changes only by more than this share of it.
const RETARGET: u32 = 20;
/// The encoder pays back what it made over the budget, a keyframe above
/// all, within this long.
const REPAY: Duration = Duration::from_secs(1);

/// How this user's share looks: what the user chose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shape {
    pub quality: ShareQuality,
    pub fps: ShareFps,
    pub bitrate: ShareBitrate,
}

/// What the core asks of a link's plane. Each request of a kind has the
/// next number on the link, which the plane's answer names: the core may
/// have asked again since.
#[derive(Debug, PartialEq, Eq)]
pub enum ToPlane {
    /// A paused share keeps its watchers and runs no encoder. The id is
    /// the one the core gave the share.
    Share {
        share: Option<(ShareId, ShareSource)>,
        shape: Shape,
        paused: bool,
        request: u64,
    },
    Watch {
        watch: Option<Target>,
        request: u64,
    },
    /// The members in the share's channel besides this user, who see
    /// pictures of it; none on a server that takes none.
    Viewers(Vec<UserId>),
    /// Whether the share carries its sound, now and from its next start.
    Sound(bool),
    /// Whether this user's own share shows on the device's screen, as it
    /// goes to its watchers.
    Preview(bool),
    /// The layer of the watched share this user chose, by its place in
    /// the sharer's offer; `None` is the largest the path carries.
    Layer(Option<u8>),
    /// Whether the app shows the watched share's picture anywhere. The
    /// sound comes either way.
    Picture(bool),
    /// Whether `PlaneEvent::Stats` comes, once a second.
    Stats(bool),
    /// Moves where the watch plays.
    Transport(Transport),
}

/// A share to watch, and its sharer, whose lane it comes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub share: ShareId,
    pub sharer: UserId,
}

/// One packet of the watched share's sound, for the client's media.
#[derive(Debug, PartialEq, Eq)]
pub struct SoundPacket {
    pub frame: u32,
    pub packet: Vec<u8>,
    /// How long the picture takes to come whole after its first fragment.
    pub picture: Duration,
}

/// What the plane tells the core.
#[derive(Debug, PartialEq, Eq)]
pub enum PlaneEvent {
    /// The share that `request` started ended on this device.
    ShareEnded { problem: ShareProblem, request: u64 },
    /// The sharer whose lane this user watches now, if any, and whether a
    /// path carries its pictures and this end can open them.
    Watching(Option<(UserId, bool)>),
    /// The lane to this sharer closed on this end: no path reached it, the
    /// relay is full, or the path is too slow for the share.
    WatchEnded {
        sharer: UserId,
        problem: ShareProblem,
    },
    /// Who sees this user's share now, by id: each lane to a watcher
    /// that has a path or still looks for one.
    Watchers(Vec<UserId>),
    /// The server refused the watch of `request`. It keeps the lane it
    /// had, and the plane went back to it.
    WatchRefused { why: ShareRefusal, request: u64 },
    /// Whether the device's screen shows this user's own share now: the
    /// user asked for it, and its encoder runs.
    Previewing(bool),
    /// The layers the watched share is sent in, largest first, and the
    /// one this user gets. The end of the watch ends them, unsaid.
    Offer {
        layers: Vec<(u32, u32)>,
        on: Option<u8>,
    },
    /// The shares this user sends and watches on the link, over the last
    /// second, while the core asked for them.
    Stats(ShareStats),
    /// Where the watch plays now.
    Playback(Playback),
    /// How many whole seconds behind live the watch can go now.
    Reach(u32),
    /// The size of the picture the watch shows, once its shape is known
    /// and each time that changes.
    Size(u32, u32),
}

pub struct Plane {
    /// The encoder of this user's share, while it runs.
    pub encoder: Option<Encoder>,
    /// For the core, oldest first.
    pub events: Vec<PlaneEvent>,
    /// For the server, oldest first.
    pub msgs: Vec<ClientMsg>,
    /// The watched share's sound, for the client's media, oldest first.
    pub heard: Vec<SoundPacket>,
    /// Wakes the link's task to `tick` from another thread: when a decoder
    /// needs a keyframe, as a still window sends no next frame, and when a
    /// picture of the share is made.
    pub wake: Arc<Notify>,
    wire: Wire,
    /// This user's key, and the server's: a lane's two ends make its
    /// content keys with them.
    me: Keypair,
    key: ServerKey,
    /// The server's UDP port, which relays a lane the sharer asks it to.
    server: SocketAddr,
    video: Arc<dyn Video>,
    worker: Worker,
    source: Option<ShareSource>,
    shape: Shape,
    /// The share runs no encoder, so its watchers get nothing.
    paused: bool,
    /// The sizes of the layers the source has at the quality the user
    /// chose, once each showed a frame: they say whether one fits the
    /// relay. They stay while the top layer is smaller for the relay, as
    /// the layers below it may then start and must not lift it again.
    sizes: Option<Vec<(u32, u32)>>,
    share_request: u64,
    /// The share the core last asked to watch.
    watch: Option<Target>,
    watch_request: u64,
    /// The `Watch` the server has not answered yet. The server answers
    /// with a lane, a refusal, or nothing when it holds that lane already,
    /// so only one may be on its way: then each answer is that one's. With
    /// it, this end of the handshake its message began.
    asked: Option<(Target, LaneAsk)>,
    /// The watcher lane the server holds for this user, and its share,
    /// whether or not the plane still keeps it.
    held: Option<(LaneId, Target)>,
    /// What the core last heard of the watcher lane.
    watching: Option<(UserId, bool)>,
    /// What the core last heard of this user's watchers.
    watchers: Vec<UserId>,
    /// When the encoder stops, as no one watches.
    linger: Option<Instant>,
    /// While the encoder runs for a picture alone, with no sound: when it
    /// stops, with or without one.
    glimpse: Option<Instant>,
    stills: Stills,
    /// Every encoder of the share numbers its frames and sound on from
    /// here.
    numbers: Numbers,
    /// Whether the share carries its sound.
    sound: bool,
    /// Whether the user asked to see their own share.
    preview: bool,
    /// Decodes the top layer's frames on this device while the encoder
    /// runs and the user asked for it.
    previewer: Option<Preview>,
    /// Each relayed lane's bound, as the server's admins set it.
    relay_bitrate: u32,
    /// Whether the server's relay takes a lane at all: a lane with a
    /// straight path tries it only then.
    relays: bool,
    wants: Wants,
    /// While the core shows the stats.
    shown: Option<Shown>,
    lanes: HashMap<LaneId, Lane>,
}

/// What this user takes of the watched share's picture.
#[derive(Clone, Copy)]
struct Wants {
    /// The layer they chose; `None` is the largest the path carries.
    layer: Option<u8>,
    /// Whether the app shows the picture.
    picture: bool,
}

impl Wants {
    /// What the sharer hears on a lane of revision `rev`. One too old for
    /// `Want::Nothing` is asked for its smallest layer, which it sends for
    /// the last place whatever it offers.
    fn on(self, rev: u16) -> Want {
        match (self.picture, self.layer) {
            (true, Some(layer)) => Want::Layer(layer),
            (true, None) => Want::Auto,
            (false, _) if rev >= NO_PICTURE_REV => Want::Nothing,
            (false, _) => Want::Layer(MAX_LAYERS as u8 - 1),
        }
    }
}

/// The stats while shown: when they are read next and last, and the
/// samples of the share sent and the one watched.
struct Shown {
    next: Instant,
    last: Instant,
    sent: History,
    watched: History,
}

/// What the plane sends: each datagram and where it goes, oldest first.
struct Wire {
    plain: Vec<u8>,
    out: Vec<(SocketAddr, Vec<u8>)>,
}

/// One encoder, as the plane sees it; the worker holds the encoder itself.
pub struct Encoder {
    look: Look,
    frames: Frames,
    /// Each one it may run, largest first.
    layers: Vec<Run>,
}

/// What an encoder is started with; a change needs a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Look {
    codec: Codec,
    top: ShareQuality,
    fps: u32,
    bitrate: Option<u32>,
}

/// One layer of the encoder, as the plane sees it.
struct Run {
    /// Its picture's size, once a frame showed it; until then it runs.
    size: Option<(u32, u32)>,
    running: bool,
    keys: KeyPace,
    /// The bitrate it was last given.
    bitrate: Option<u32>,
    /// The bits it made over its budget, and when it made its last frame.
    owed: f64,
    made_at: Option<Instant>,
    meter: Meter,
}

/// A lane to a watcher: its pacer, and its layer.
struct ToWatcher {
    send: Sending,
    choice: Choice,
    /// What the watcher last heard.
    told: Option<Told>,
    route: Route,
}

/// The sizes of the layers offered, and the one a lane gets.
type Told = (Vec<(u32, u32)>, Option<u8>);

impl Deref for ToWatcher {
    type Target = Sending;
    fn deref(&self) -> &Sending {
        &self.send
    }
}

impl DerefMut for ToWatcher {
    fn deref_mut(&mut self) -> &mut Sending {
        &mut self.send
    }
}

struct Lane {
    peer: UserId,
    /// `LaneSetup::rev`.
    rev: u16,
    keys: LaneKeys,
    /// Where the other end may be, as the server passed it on.
    candidates: Vec<Candidate>,
    /// Where it sends: the sharer takes it from an answer, the watcher
    /// from the sharer's newest `Path`.
    path: Option<Path>,
    /// The sequence number of the newest `Path` taken. Other packets do
    /// not count: a fragment may overtake a `Path`.
    newest_path: Option<u64>,
    /// When the other end last answered along the path.
    heard: Instant,
    /// While it punches: when it stops. With a path, it punches only the
    /// candidates better than that, and moves to the first that answers.
    probe_until: Option<Instant>,
    /// When it next punches, while it does.
    punch_at: Instant,
    /// When it next keeps its path, while it has one.
    keep_at: Instant,
    /// A sharer's lane on a worse path than the watcher offers: when it
    /// punches for a better one again.
    retry_at: Option<Instant>,
    /// While a sharer's lane with a path punches: when it next tells the
    /// watcher to punch too.
    upgrade_at: Option<Instant>,
    /// What the server said of relaying the lane. The relay is a lane's
    /// last resort, never a candidate: a lane punches it only with no
    /// path, or with one slower than the relay.
    relay: Relay,
    end: End,
}

/// Where a lane sends, and how that reaches the other end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Path {
    at: SocketAddr,
    via: Via,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Relay {
    /// Straight between the two ends.
    Direct,
    /// The sharer asked the server to relay the lane, as no path opened or
    /// its path is slower than the relay. With no path the watcher waits
    /// for the answer until then.
    Asked(Instant),
    /// Through the server.
    Relayed,
}

impl Relay {
    /// The sharer's lane `id` goes straight, or asks no more: it gives back
    /// a relay it was granted, and may ask again.
    fn leave(&mut self, id: LaneId, msgs: &mut Vec<ClientMsg>) {
        if *self == Relay::Relayed {
            msgs.push(ClientMsg::Unrelay(id));
        }
        *self = Relay::Direct;
    }
}

enum End {
    Sharer(Box<ToWatcher>),
    Watcher(Box<Watch>),
}

/// This user's own share's top layer as it goes out, on this device.
struct Preview {
    decoder: Box<dyn Decoding>,
    /// Raised by the decoder, from any thread, when a frame fails.
    failed: Arc<AtomicBool>,
    /// The decoder takes only a keyframe until one comes.
    need_key: bool,
}

/// A watch: the decoder takes its frames from those kept, where the
/// playhead is, and the client its sound.
struct Watch {
    /// None while the app shows the picture nowhere. Then the frames that
    /// come are dropped, and no keyframe is asked for.
    decoder: Option<Box<dyn Decoding>>,
    /// Raised by the decoder, from any thread, when a frame fails.
    failed: Arc<AtomicBool>,
    frames: Reassembly,
    arrivals: Arrivals,
    /// The decoder takes only a keyframe until one comes.
    need_key: bool,
    /// When it may ask for a keyframe again.
    ask_at: Instant,
    /// What the sharer offers, as it last said.
    offer: Option<Offer>,
    /// What came and what was shown, for the stats.
    meter: Meter,
    /// Whether the app lets the user move where it plays: else it keeps
    /// only what it has yet to play.
    rewinds: bool,
    rewind: Rewind,
    playhead: Playhead,
    /// The number of the next frame kept that the decoder takes.
    cursor: u64,
    /// The number of the next packet kept that the client plays.
    sound_cursor: u64,
    numbers: Renumber,
    /// When the decoder takes more of the frames due, which were too many
    /// at once or found it busy.
    more_at: Option<Instant>,
    /// The end of the frames kept when the picture last came back. From the
    /// next keyframe on they go, unless a paused watch shows one, so the
    /// watch never plays through the gap.
    cut: Option<u64>,
    /// When a paused playhead shows the next second behind, or what is
    /// kept reaches back the next.
    tell_at: Option<Instant>,
    /// When a decoder that fails behind live may seek its place again.
    reseek_at: Instant,
    /// What the core last heard of the playhead, and of how far behind
    /// live it can go.
    told: Playback,
    told_reach: u32,
    /// The size of the picture the decoder shows, as its keyframes name
    /// it, and what the core last heard of it. The frames say it, not the
    /// sharer's offer: a watch behind live shows what came before a turn.
    size: Option<(u32, u32)>,
    told_size: Option<(u32, u32)>,
}

/// Whether two sizes are of one picture, scaled: the layers of a share
/// shrink it to whole even pixels, so each side is up to 2 off.
fn same_shape(a: (u32, u32), b: (u32, u32)) -> bool {
    let across = |(w, _): (u32, u32), (_, h): (u32, u32)| u64::from(w) * u64::from(h);
    let sides = |(w, h): (u32, u32)| u64::from(w) + u64::from(h);
    across(a, b).abs_diff(across(b, a)) <= 2 * sides(a).max(sides(b))
}

/// Numbers the sound the client plays as one stream that goes on in time
/// across pauses and seeks: the client's jitter buffer plays a packet by
/// its number, and drops one that numbers back.
#[derive(Default)]
struct Renumber {
    shift: u32,
    /// The number and time of the last packet given.
    last: Option<(u32, Instant)>,
    /// The next packet comes after a pause or a seek.
    fresh: bool,
}

impl Plane {
    /// The plane of `me`'s link to the server of `key`, whose UDP port is
    /// at `server`.
    pub fn new(me: Keypair, key: ServerKey, server: SocketAddr, video: Arc<dyn Video>) -> Self {
        Self {
            encoder: None,
            events: Vec::new(),
            msgs: Vec::new(),
            heard: Vec::new(),
            wake: Arc::default(),
            wire: Wire {
                plain: Vec::new(),
                out: Vec::new(),
            },
            me,
            key,
            server,
            worker: Worker::spawn(video.clone()),
            video,
            source: None,
            shape: Shape::default(),
            paused: false,
            sizes: None,
            share_request: 0,
            watch: None,
            watch_request: 0,
            asked: None,
            held: None,
            watching: None,
            watchers: Vec::new(),
            linger: None,
            glimpse: None,
            stills: Stills::new(),
            numbers: Numbers::default(),
            sound: true,
            preview: false,
            previewer: None,
            relay_bitrate: DEFAULT_RELAY_BITRATE,
            relays: true,
            wants: Wants {
                layer: None,
                picture: true,
            },
            shown: None,
            lanes: HashMap::new(),
        }
    }

    /// The datagrams to send, and where, oldest first.
    pub fn sent(&mut self) -> std::vec::Drain<'_, (SocketAddr, Vec<u8>)> {
        self.wire.out.drain(..)
    }

    /// Takes the core's request; what the server must hear of it goes to
    /// `msgs`.
    pub fn command(&mut self, cmd: ToPlane) {
        match cmd {
            ToPlane::Share {
                share: Some((id, source)),
                shape,
                paused,
                request,
            } => {
                if self.source.as_ref() != Some(&source) || self.shape != shape {
                    // A new source or look needs a new encoder, whose
                    // first frames are keyframes.
                    self.stop_encoder();
                    self.sizes = None;
                }
                let mut stale = None;
                if self.source.as_ref() != Some(&source) || self.stills.share() != Some(id) {
                    stale = self.stills.restart(Some(id), Instant::now());
                }
                self.shape = shape;
                let kind = source.kind();
                self.source = Some(source);
                self.paused = paused;
                self.share_request = request;
                self.refresh();
                (self.msgs).push(ClientMsg::Share {
                    id,
                    kind,
                    encodes: self.video.encodes(),
                    paused,
                });
                self.msgs.extend(stale);
            }
            ToPlane::Share {
                share: None,
                request,
                ..
            } => {
                self.source = None;
                self.stills.restart(None, Instant::now());
                self.paused = false;
                self.sizes = None;
                self.share_request = request;
                self.refresh();
                self.msgs.push(ClientMsg::StopShare);
            }
            ToPlane::Watch { watch, request } => {
                // An unwatched lane's frames are not wanted while the
                // server closes it. A lane open to another sharer stays:
                // the server keeps it if it refuses the new watch.
                self.watch = watch;
                self.watch_request = request;
                if watch.is_none() {
                    (self.lanes).retain(|_, l| matches!(l.end, End::Sharer(_)));
                }
                self.tell_watching();
                self.ask();
            }
            ToPlane::Viewers(viewers) => self.stills.viewers(viewers, Instant::now()),
            ToPlane::Sound(on) => {
                if self.sound != on {
                    self.sound = on;
                    if self.encoder.is_some() && self.glimpse.is_none() {
                        self.worker.sound(on);
                    }
                }
            }
            ToPlane::Preview(on) => {
                if self.preview != on {
                    self.preview = on;
                    self.refresh();
                }
            }
            ToPlane::Layer(want) => {
                self.wants.layer = want.filter(|w| usize::from(*w) < MAX_LAYERS);
                self.tell_want();
            }
            ToPlane::Picture(on) => {
                if self.wants.picture == on {
                    return;
                }
                self.wants.picture = on;
                for lane in self.lanes.values_mut() {
                    if let End::Watcher(watch) = &mut lane.end {
                        if on {
                            let (failed, wake) = failed_signal(&self.wake);
                            let decoder = self.video.watch(lane.peer, wake);
                            watch.show(decoder, failed, Instant::now());
                        } else {
                            watch.hide();
                        }
                    }
                }
                self.tell_want();
            }
            ToPlane::Stats(on) => {
                let now = Instant::now();
                self.shown = on.then(|| Shown {
                    next: now + STATS_EVERY,
                    last: now,
                    sent: History::default(),
                    watched: History::default(),
                });
                // The first sample covers only what comes from now.
                self.clear_meters();
            }
            ToPlane::Transport(t) => {
                let now = Instant::now();
                for lane in self.lanes.values_mut() {
                    if let End::Watcher(watch) = &mut lane.end {
                        watch.transport(t, now, &mut self.heard);
                    }
                }
                self.tell_playback(now);
            }
        }
    }

    /// Tells the sharer this user watches what they want now.
    fn tell_want(&mut self) {
        for lane in self.lanes.values_mut() {
            if let (End::Watcher(_), Some(path)) = (&lane.end, lane.at()) {
                let want = self.wants.on(lane.rev);
                self.wire.send(&mut lane.keys, Packet::Want(want), path);
            }
        }
    }

    /// Tells the core where the watch plays and how far behind live it can
    /// go, when that changed.
    fn tell_playback(&mut self, now: Instant) {
        for lane in self.lanes.values_mut() {
            if let End::Watcher(watch) = &mut lane.end {
                let seen = watch.playback(now);
                if seen != watch.told {
                    watch.told = seen;
                    self.events.push(PlaneEvent::Playback(seen));
                }
                let reach = watch.reach(now);
                if reach != watch.told_reach {
                    watch.told_reach = reach;
                    self.events.push(PlaneEvent::Reach(reach));
                }
                if watch.size != watch.told_size {
                    watch.told_size = watch.size;
                    self.events
                        .extend(watch.size.map(|(w, h)| PlaneEvent::Size(w, h)));
                }
            }
        }
    }

    /// Asks the server for the watch the core wants, once no `Watch` is
    /// on its way. A lane the server holds that this end gave up, or the
    /// core no longer wants, is closed first; one to another sharer stays
    /// until the server answers the new watch.
    fn ask(&mut self) {
        if self.asked.is_some() {
            return;
        }
        if let Some((id, _)) = self.held
            && (self.watch.is_none() || !self.lanes.contains_key(&id))
        {
            self.held = None;
            self.msgs.push(ClientMsg::Unwatch);
        }
        if let Some(target) = self.watch
            && self.held.map(|(_, held)| held) != Some(target)
        {
            let (ask, hello) = LaneAsk::new(&self.ends(target.sharer, target.share));
            self.asked = Some((target, ask));
            self.msgs.push(ClientMsg::Watch {
                share: target.share,
                decodes: self.video.decodes(),
                hello: Some(hello),
            });
        }
    }

    /// The two ends of a lane that carries `share` between this user and
    /// `peer`.
    fn ends(&self, peer: UserId, share: ShareId) -> LaneEnds<'_> {
        LaneEnds {
            me: &self.me,
            peer,
            server: self.key,
            share,
        }
    }

    /// The server refused the `Watch` on its way, and keeps the lane it
    /// held. The core hears of it only if it still wants that share.
    pub fn refused(&mut self, why: ShareRefusal) {
        let (ShareRefusal::TooManyWatchers(share)
        | ShareRefusal::NotSharing(share)
        | ShareRefusal::CannotDecode(share)) = why
        else {
            return;
        };
        let Some((asked, _)) = self.asked.take_if(|(t, _)| t.share == share) else {
            return;
        };
        if self.watch == Some(asked) {
            let kept = self.held.filter(|(id, _)| self.lanes.contains_key(id));
            self.watch = kept.map(|(_, held)| held);
            let request = self.watch_request;
            self.events.push(PlaneEvent::WatchRefused { why, request });
        }
        self.ask();
    }

    /// Whether to take a lane the server opens. A server may err or lie,
    /// so a lane must be one this client asked for, and keys once given
    /// are never given again: a lane rebuilt would seal anew from its
    /// first nonce with the same path key.
    fn wants(&self, id: LaneId, peer: UserId, role: &Role) -> bool {
        let watching = |l: &Lane| matches!(l.end, End::Watcher(_));
        let fits = match role {
            Role::Sharer { .. } => self.source.is_some(),
            // The answer to the `Watch` on its way; the server closed any
            // lane it replaces before.
            Role::Watcher => {
                (self.asked.as_ref()).is_some_and(|(t, _)| t.sharer == peer)
                    && !self.lanes.values().any(watching)
            }
        };
        fits && !self.lanes.contains_key(&id) && self.lanes.len() < MAX_LANES
    }

    pub fn open(
        &mut self,
        setup: &LaneSetup,
        peer: UserId,
        role: Role,
        candidates: Vec<Candidate>,
        now: Instant,
    ) {
        if !self.wants(setup.id, peer, &role) {
            return;
        }
        let (keys, end) = match role {
            Role::Sharer { decodes, hello } => {
                let Some(share) = self.stills.share() else {
                    return;
                };
                // This end stays silent on a lane whose handshake fails, so
                // the watcher finds no path, and its watch ends.
                let keys = LaneKeys::sharer(setup, &self.ends(peer, share), hello.as_ref());
                let Some((keys, answer)) = keys else {
                    return;
                };
                let lane = setup.id;
                self.msgs
                    .extend(answer.map(|hello| ClientMsg::AnswerLane { lane, hello }));
                let end = End::Sharer(Box::new(ToWatcher {
                    send: Sending::new(decodes, None, now),
                    choice: Choice::new(),
                    told: None,
                    route: Route::new(now),
                }));
                (keys, end)
            }
            Role::Watcher => {
                let Some((asked, ask)) = self.asked.take() else {
                    return;
                };
                self.held = Some((setup.id, asked));
                // The server's lane is the user's watch until a newer
                // request replaces it, unless the user stopped watching
                // meanwhile.
                if self.watch.is_none() {
                    self.ask();
                    return;
                }
                let mut watch = Watch::new(self.video.as_ref(), peer, &self.wake, now);
                if !self.wants.picture {
                    watch.hide();
                }
                let end = End::Watcher(Box::new(watch));
                (LaneKeys::watcher(setup, ask), end)
            }
        };
        let lane = Lane {
            peer,
            rev: setup.rev,
            keys,
            candidates,
            path: None,
            newest_path: None,
            heard: now,
            probe_until: Some(now + PROBE),
            punch_at: now,
            keep_at: now,
            retry_at: None,
            upgrade_at: None,
            relay: Relay::Direct,
            end,
        };
        self.lanes.insert(setup.id, lane);
        self.tell_watching();
        self.refresh();
        if role == Role::Watcher {
            self.ask();
        }
    }

    /// The sharer of the watched lane `id` answered this end's `Watch`: from
    /// now on this end opens the share, and says so along the path, if one
    /// opened meanwhile. A false answer ends the watch, as the server's
    /// keys are never enough for the share.
    pub fn answered(&mut self, id: LaneId, hello: &LaneHello) {
        let Some(lane) = self.lanes.get_mut(&id).filter(|l| l.keys.asked()) else {
            return;
        };
        if lane.keys.answered(hello) {
            self.tell_want();
            self.tell_watching();
        } else {
            self.end_watch(id, ShareProblem::Unreachable);
        }
    }

    pub fn close(&mut self, id: LaneId) {
        self.lanes.remove(&id);
        if self.held.is_some_and(|(held, _)| held == id) {
            self.held = None;
        }
        self.tell_watching();
        self.refresh();
    }

    /// The server relays the lane: both ends punch it, with the
    /// candidates, for a path through it. A sharer whose lane found a
    /// path meanwhile keeps it and gives the relay back, unless it asked
    /// to try the relay; a watcher with a path punches the server too, as
    /// its sharer may move the lane there.
    pub fn relayed(&mut self, id: LaneId, now: Instant) {
        let Some(lane) = self.lanes.get_mut(&id) else {
            return;
        };
        if lane.relay == Relay::Relayed {
            return;
        }
        if lane.path.is_some() && matches!(&lane.end, End::Sharer(s) if !s.route.asked()) {
            self.msgs.push(ClientMsg::Unrelay(id));
            lane.relay = Relay::Direct;
            return;
        }
        lane.relay = Relay::Relayed;
        lane.probe(now);
        self.refresh();
    }

    /// This end is now at other candidates, which the server passes on:
    /// each lane to a watcher punches at once for a better path.
    pub fn moved(&mut self, now: Instant) {
        for lane in self.lanes.values_mut() {
            lane.upgrade(now);
        }
    }

    /// The other end of lane `id` is now at `candidates`: a sharer's lane
    /// punches at once for a better path among them.
    pub fn candidates(&mut self, id: LaneId, candidates: Vec<Candidate>, now: Instant) {
        if let Some(lane) = self.lanes.get_mut(&id) {
            lane.candidates = candidates;
            lane.upgrade(now);
        }
    }

    /// The server's relay: each relayed lane's bound, which an admin
    /// sets, and the most it lets one take, `ServerInfo::relay_ceiling`.
    /// The lanes relayed already hold to the bound from now, and the
    /// share's quality follows it.
    pub fn set_relay(&mut self, bitrate: u32, ceiling: u32) {
        self.relays = ceiling >= bitrate;
        if bitrate == self.relay_bitrate {
            return;
        }
        self.relay_bitrate = bitrate;
        for lane in self.lanes.values_mut() {
            if let End::Sharer(s) = &mut lane.end {
                s.relay_target(relay_target(bitrate));
                s.route.forget_relay();
            }
        }
        self.refresh();
    }

    /// The server relays as many lanes as it may, so no path reaches the
    /// sharer this user watches on lane `id`, unless it has one already.
    pub fn relay_full(&mut self, id: LaneId) {
        if (self.lanes.get(&id))
            .is_some_and(|l| matches!(l.end, End::Watcher(_)) && l.path.is_none())
        {
            self.end_watch(id, ShareProblem::RelayFull);
        }
    }

    /// Closes a watcher lane on this end, and says why.
    fn end_watch(&mut self, id: LaneId, problem: ShareProblem) {
        if let Some(lane) = self.lanes.remove(&id) {
            let sharer = lane.peer;
            self.events.push(PlaneEvent::WatchEnded { sharer, problem });
        }
        self.tell_watching();
    }

    fn tell_watching(&mut self) {
        let watching = (self.lanes.values())
            .find(|l| matches!(l.end, End::Watcher(_)))
            .map(|l| (l.peer, l.path.is_some() && !l.keys.asked()));
        if watching != self.watching {
            self.watching = watching;
            self.events.push(PlaneEvent::Watching(watching));
        }
    }

    /// Runs the encoder while this user shares, not paused, and someone
    /// watches or the user previews it, or for a glimpse, in the best codec
    /// that it encodes and every watcher, and this device for the preview
    /// or the glimpse, decodes. While one watches through the relay and no
    /// layer fits it, the top one is no larger than `relay_quality`. A
    /// lane that found no path, or that is too slow, watches nothing.
    fn refresh(&mut self) {
        let watching: Vec<_> = (self.lanes.values())
            .filter_map(|l| match &l.end {
                End::Sharer(s) if l.watches() => Some((l.peer, s.decodes, l.through_relay())),
                _ => None,
            })
            .collect();
        let relayed = watching.iter().any(|w| w.2);
        let (mut ids, mut watchers): (Vec<UserId>, Vec<Codecs>) =
            watching.into_iter().map(|w| (w.0, w.1)).unzip();
        ids.sort_unstable_by_key(|u| u.0);
        if ids != self.watchers {
            self.watchers.clone_from(&ids);
            self.events.push(PlaneEvent::Watchers(ids));
        }
        // A pause stops the capture at once: on a phone it is the camera
        // the app may not use in the background.
        let Some(source) = self.source.clone().filter(|_| !self.paused) else {
            self.stop_encoder();
            return;
        };
        if self.preview {
            watchers.push(self.video.decodes());
        }
        let glimpse = self.glimpse.filter(|_| watchers.is_empty());
        if watchers.is_empty() {
            if glimpse.is_none() {
                if self.encoder.is_some() {
                    self.linger.get_or_insert_with(|| Instant::now() + LINGER);
                }
                self.show_preview();
                return;
            }
            watchers.push(self.video.decodes());
        }
        self.linger = None;
        // The one who came for a share that ran silent hears it.
        let hears = self.glimpse.is_some() && glimpse.is_none() && self.sound;
        self.glimpse = glimpse;
        let codec = choose(self.video.encodes(), watchers);
        let layers = self.video.layers().clamp(1, MAX_LAYERS);
        let quality = self.shape.quality;
        if let Some(e) = self.encoder.as_ref().filter(|e| e.look.top == quality)
            && let Some(sizes) = e.layers.iter().map(|l| l.size).collect()
        {
            self.sizes = Some(sizes);
        }
        let relay = relay_quality(self.relay_bitrate);
        let one_fits = match (&self.sizes, relay.largest()) {
            (_, None) => true,
            (Some(sizes), Some(most)) => sizes.iter().any(|size| fits(*size, most)),
            // The lowest of several layers is made to fit.
            (None, Some(_)) => layers > 1,
        };
        let top = if relayed && !one_fits {
            quality.at_most(relay)
        } else {
            quality
        };
        let look = Look {
            codec,
            top,
            fps: self.shape.fps.fps().min(self.video.most_fps()),
            bitrate: self.shape.bitrate.bps(),
        };
        if self.encoder.as_ref().is_none_or(|e| e.look != look) {
            self.stop_encoder();
            self.glimpse = glimpse;
            let sound = self.sound && glimpse.is_none();
            let (queue, frames) = queue(&self.numbers);
            let boxes: Vec<_> = [top.largest()]
                .into_iter()
                .chain(
                    LOWER
                        .into_iter()
                        .filter(|&(w, h)| top.largest().is_none_or(|(tw, th)| w < tw && h < th))
                        .map(Some),
                )
                .take(layers)
                .collect();
            let count = boxes.len();
            let layout = Layout {
                fps: look.fps,
                bitrate: look.bitrate,
                boxes,
            };
            self.worker.start(source, layout, codec, queue, sound);
            let layers = (0..count).map(|_| Run::new()).collect();
            self.encoder = Some(Encoder {
                look,
                frames,
                layers,
            });
            // Each lane waits for a keyframe of the new encoder.
            for lane in self.lanes.values_mut() {
                if let End::Sharer(s) = &mut lane.end {
                    s.choice.restart();
                }
            }
        } else if hears {
            self.worker.sound(true);
        }
        self.show_preview();
        self.weigh(Instant::now());
    }

    /// Its frames on the way are dropped with it.
    fn stop_encoder(&mut self) {
        (self.linger, self.glimpse) = (None, None);
        self.stills.stopped();
        if self.encoder.take().is_some() {
            self.worker.stop();
        }
        self.show_preview();
    }

    /// Decodes the share on this device while the user asks to see it and
    /// the encoder runs, and tells the core when that changes. It takes
    /// a keyframe first: a new encoder's first frame, or else one asked
    /// for at once, as a still source may make no next frame for long.
    fn show_preview(&mut self) {
        let shows = self.preview && self.encoder.is_some();
        if shows == self.previewer.is_some() {
            return;
        }
        self.previewer = shows.then(|| Preview::new(self.video.as_ref(), &self.wake));
        let top = self.encoder.as_mut().and_then(|e| e.layers.first_mut());
        if shows && let Some(top) = top {
            top.keys.wanted = true;
        }
        self.events.push(PlaneEvent::Previewing(shows));
    }

    /// What each layer of the encoder weighs, for the lanes' choice:
    /// `None` until its first frame shows its size, and below a layer
    /// that is `None`, as `offered` leaves those out.
    fn weighed(&self) -> Vec<Option<Weighed>> {
        let Some(e) = &self.encoder else {
            return Vec::new();
        };
        let top = e.layers.first().and_then(|l| l.size);
        let mut known = true;
        (e.layers.iter())
            .map(|l| {
                known &= l.size.is_some();
                let size = l.size.filter(|_| known)?;
                let ceiling =
                    howl_video::ceiling(size, top.unwrap_or(size), e.look.fps, e.look.bitrate);
                Some(Weighed { size, ceiling })
            })
            .collect()
    }

    /// A lane's estimate, less the sound through the relay: else the
    /// relay's budget never refills for the next keyframe.
    fn estimate(&self, lane: &Lane) -> Option<u32> {
        let End::Sharer(s) = &lane.end else {
            return None;
        };
        if s.dropped || lane.carries().is_none() {
            return None;
        }
        Some(if lane.through_relay() {
            let sound = if self.sound { SOUND_COST } else { 0 };
            s.target()
                .min(relay_target(self.relay_bitrate).saturating_sub(sound))
        } else {
            s.target()
        })
    }

    /// Weighs again which layer each lane gets, runs the layers some lane
    /// gets or moves to and pauses the rest, asks for the keyframe each
    /// move waits for, tells each watcher what changed, and gives each
    /// layer its budget.
    fn weigh(&mut self, now: Instant) {
        if self.encoder.is_none() {
            return;
        }
        let weighed = self.weighed();
        let relay = relay_quality(self.relay_bitrate).largest();
        let estimates: HashMap<LaneId, u32> = (self.lanes.iter())
            .filter_map(|(id, l)| Some((*id, self.estimate(l)?)))
            .collect();
        // A lane that moves waits for a keyframe of its new layer, also
        // one that moved before it had a path or as a new encoder started.
        let mut waiting = Vec::new();
        for (id, lane) in &mut self.lanes {
            let relay = relay.filter(|_| lane.through_relay());
            let (End::Sharer(s), Some(&estimate)) = (&mut lane.end, estimates.get(id)) else {
                continue;
            };
            s.choice.weigh(&weighed, estimate, relay, now);
            waiting.extend(s.choice.next);
        }
        let wanted: Vec<u8> = (self.lanes.iter())
            .filter(|(id, _)| estimates.contains_key(id))
            .filter_map(|(_, l)| match &l.end {
                End::Sharer(s) => Some([s.choice.on, s.choice.next]),
                End::Watcher(_) => None,
            })
            .flatten()
            .flatten()
            .collect();
        let preview = self.preview;
        let unseen = self.unseen();
        let encoder = self.encoder.as_mut().expect("checked above");
        for (n, layer) in encoder.layers.iter_mut().enumerate() {
            let n = n as u8;
            // While its lanes still look for a path, the top layer runs:
            // the first to find one starts on it. The preview shows it.
            let first = (wanted.is_empty() && !unseen || preview) && n == 0;
            let run = layer.size.is_none() || wanted.contains(&n) || first;
            if run != layer.running {
                layer.running = run;
                self.worker.pause(n, !run);
                (layer.bitrate, layer.owed, layer.made_at) = (None, 0.0, None);
            }
            if waiting.contains(&n) {
                layer.keys.wanted = true;
            }
        }
        self.key_if_due(now);
        self.offer_all();
        self.retarget();
    }

    /// Whether this user's share has watchers, and each wants only its
    /// sound.
    fn unseen(&self) -> bool {
        let mut wants = (self.lanes.values()).filter_map(|l| match &l.end {
            End::Sharer(s) if l.watches() => Some(s.choice.want),
            _ => None,
        });
        wants.next() == Some(Want::Nothing) && wants.all(|w| w == Want::Nothing)
    }

    /// Tells each watcher the layers and the one it gets, if either
    /// changed since it last heard.
    fn offer_all(&mut self) {
        let ids: Vec<LaneId> = self.lanes.keys().copied().collect();
        for id in ids {
            self.offer(id, false);
        }
    }

    /// The layers whose size is known, largest first: once one is not,
    /// none below it is offered either, as a watcher chooses by place.
    fn offered(&self) -> Vec<(u32, u32)> {
        let layers = self.encoder.iter().flat_map(|e| &e.layers);
        layers.map_while(|l| l.size).collect()
    }

    /// Sends lane `id` its offer if it changed, or `always`.
    fn offer(&mut self, id: LaneId, always: bool) {
        let layers = self.offered();
        let Some(lane) = self.lanes.get_mut(&id) else {
            return;
        };
        let at = lane.carries();
        let (End::Sharer(s), Some(path)) = (&mut lane.end, at) else {
            return;
        };
        if layers.is_empty() {
            return;
        }
        let told = (layers, s.choice.on);
        if !always && s.told.as_ref() == Some(&told) {
            return;
        }
        let rtt = s
            .rtt()
            .map(|r| r.as_millis().min(u128::from(u16::MAX - 1)) as u16);
        let offer = Offer::new(told.1, rtt, &told.0);
        s.told = Some(told);
        self.wire.send(&mut lane.keys, Packet::Offer(offer), path);
    }

    /// The budget of layer `n`: the lowest estimate of the lanes that get
    /// it or move to it, but not below its floor, as one encoding goes to
    /// all of them. The preview gets the top layer on this device, with
    /// no path to hold it under the ceiling.
    fn budget(&self, n: u8, ceiling: u32) -> Option<u32> {
        let preview = (n == 0 && self.previewer.is_some()).then_some(ceiling);
        let lowest = (self.lanes.values())
            .filter(|l| match &l.end {
                End::Sharer(s) => s.choice.on == Some(n) || s.choice.next == Some(n),
                End::Watcher(_) => false,
            })
            .filter_map(|l| self.estimate(l))
            .chain(preview)
            .min()?;
        Some(lowest.max(floor(ceiling)))
    }

    /// Gives each layer its budget less what it owes, at most its
    /// ceiling: a keyframe can be most of a second of a relayed lane's
    /// bound, so the frames after it pay for it.
    fn retarget(&mut self) {
        let weighed = self.weighed();
        let budgets: Vec<Option<u32>> = (weighed.iter().enumerate())
            .map(|(n, w)| {
                self.budget(n as u8, w.as_ref()?.ceiling)
                    .zip(w.map(|w| w.ceiling))
            })
            .map(|b| b.map(|(budget, ceiling)| budget.min(ceiling)))
            .collect();
        let Some(e) = self.encoder.as_mut() else {
            return;
        };
        for (n, (layer, budget)) in e.layers.iter_mut().zip(budgets).enumerate() {
            let Some(budget) = budget.filter(|_| layer.running) else {
                continue;
            };
            let repay = layer.owed / REPAY.as_secs_f64();
            let bps = (f64::from(budget) - repay).max(f64::from(LEAST_BITRATE)) as u32;
            if layer.bitrate.is_none_or(|b| b.abs_diff(bps) > b / RETARGET) {
                layer.bitrate = Some(bps);
                self.worker.bitrate(n as u8, bps);
            }
        }
    }

    /// Takes what the encoder sent at `now`: a frame, sound, how many
    /// layers it runs, that it starts again, or the end of the share.
    pub fn captured(&mut self, item: Captured, now: Instant) {
        match item {
            Ok(Item::Layers(n)) => self.ran(n),
            Ok(Item::Again) => self.again(now),
            Ok(Item::Frame(number, frame)) => self.frame(number, frame, now),
            // The capture may still hand on what it heard before the user
            // turned the sound off.
            Ok(Item::Sound(..)) if !self.sound => {}
            Ok(Item::Sound(frame, data)) => {
                let sound = Packet::Sound(Sound { frame, data: &data });
                for lane in self.lanes.values_mut() {
                    let at = lane.carries();
                    if let (End::Sharer(s), Some(path)) = (&mut lane.end, at)
                        && !s.dropped
                    {
                        s.spent(self.wire.send(&mut lane.keys, sound, path), now);
                    }
                }
            }
            // No one waited for it, and the device may only be busy: the
            // next run tells whether the share works, as if this one had
            // not been. A source that is gone stays gone.
            Err(ShareProblem::Failed | ShareProblem::Unsupported) if self.glimpse.is_some() => {
                self.stop_encoder();
            }
            Err(problem) => {
                self.source = None;
                self.stop_encoder();
                let request = self.share_request;
                self.events
                    .push(PlaneEvent::ShareEnded { problem, request });
            }
        }
    }

    /// The encoder runs `n` layers, the top one first: the layers below
    /// make no frame, and no lane may get one. A share through the relay
    /// may now need a smaller top layer.
    fn ran(&mut self, n: usize) {
        let Some(e) = self.encoder.as_mut() else {
            return;
        };
        e.layers.truncate(n.max(1));
        self.refresh();
    }

    /// The encoder started again: each layer starts over, running, and
    /// each lane and the preview wait for a keyframe, as of a new encoder.
    /// The layers are told to run, as one paused for the old encoder may
    /// have reached the new one.
    fn again(&mut self, now: Instant) {
        let layers = self.video.layers().clamp(1, MAX_LAYERS);
        let Some(e) = self.encoder.as_mut() else {
            return;
        };
        e.layers = (0..layers).map(|_| Run::new()).collect();
        // The source has another size. While the top layer is smaller for
        // the relay, no frame tells the new sizes at the user's quality,
        // and to learn them would start the encoder twice more.
        if e.look.top == self.shape.quality {
            self.sizes = None;
        }
        for n in 0..layers {
            self.worker.pause(n as u8, false);
        }
        for lane in self.lanes.values_mut() {
            if let End::Sharer(s) = &mut lane.end {
                s.choice.restart();
            }
        }
        self.weigh(now);
    }

    /// Queues one frame of a layer of this user's share on each lane with
    /// a path that gets that layer, under the lane's own number, and sends
    /// what each lane's pacer lets go now.
    fn frame(&mut self, number: u32, f: LayerFrame, now: Instant) {
        let n = usize::from(f.layer);
        let Some(layer) = (self.encoder.as_mut()).and_then(|e| e.layers.get_mut(n)) else {
            return;
        };
        let (frame, sized) = (f.frame, layer.size != Some(f.size));
        layer.size = Some(f.size);
        layer.meter.add(frame.data.len(), 1);
        if frame.keyframe && !layer.keys.pending {
            // One made unasked, as a layer's first frame, costs as much.
            layer.keys.next = layer.keys.next.max(now + KEY_GAP);
        }
        if sized {
            self.weigh(now);
        }
        let ceiling = self.weighed().get(n).copied().flatten().map(|w| w.ceiling);
        let budget = ceiling.and_then(|c| self.budget(f.layer, c)).map(f64::from);
        let e = self.encoder.as_mut().expect("found above");
        let (fps, layer) = (e.look.fps, &mut e.layers[n]);
        match budget {
            Some(budget) => {
                // Each frame may spend the time since the one before; the
                // first, a frame's time. A frame at the budget owes nothing.
                let since = (layer.made_at.replace(now))
                    .map_or(1.0 / f64::from(fps), |at| (now - at).as_secs_f64());
                let owed = (layer.owed + frame.data.len() as f64 * 8.0 - budget * since).max(0.0);
                // A debt it cannot pay back within `REPAY` would hold the
                // picture at `LEAST_BITRATE` long after the keyframe came
                // through.
                layer.owed = owed.min(budget * REPAY.as_secs_f64());
            }
            None => (layer.owed, layer.made_at) = (0.0, None),
        }
        if frame.keyframe {
            // It answers everyone who waited for one.
            (layer.keys.wanted, layer.keys.pending) = (false, false);
            let last = !e.layers[n + 1..].iter().any(|l| l.running);
            self.stills.keyframe(f.layer, &frame, last, now);
        }
        let layer = &mut e.layers[n];
        // The preview shows the top layer, the one closest to the source.
        if n == 0
            && let Some(preview) = &mut self.previewer
            && preview.take(&frame)
        {
            layer.keys.wanted = true;
        }
        let Some(pieces) = fragments(number, frame.codec, frame.keyframe, &frame.data) else {
            return;
        };
        let pieces: Vec<Vec<u8>> = (pieces.map(Packet::Fragment))
            .map(|p| {
                let mut plain = Vec::new();
                p.write(&mut plain);
                plain
            })
            .collect();
        // Lanes that number the frame alike share its fragments.
        let mut numbered: Vec<(u32, Vec<Arc<[u8]>>)> = Vec::new();
        let (mut moved, mut dropped) = (Vec::new(), false);
        let (mut went, mut early) = (false, false);
        for (&id, lane) in &mut self.lanes {
            let at = lane.carries();
            early |= at.is_none() && lane.path.is_some() && matches!(lane.end, End::Sharer(_));
            let (End::Sharer(s), Some(path)) = (&mut lane.end, at) else {
                continue;
            };
            let was = s.choice.on;
            let Some(ours) = s
                .choice
                .carry(f.layer, number, frame.keyframe)
                .filter(|_| !s.dropped)
            else {
                continue;
            };
            went = true;
            if s.choice.on != was {
                moved.push(id);
            }
            let at = match numbered.iter().position(|(n, _)| *n == ours) {
                Some(at) => at,
                None => {
                    let mine = (pieces.iter())
                        .map(|p| {
                            let mut p = p.clone();
                            renumber(&mut p, ours);
                            p.into()
                        })
                        .collect();
                    numbered.push((ours, mine));
                    numbered.len() - 1
                }
            };
            dropped |= !s.frame(&numbered[at].1, frame.keyframe, now);
            s.pace(now, &mut lane.keys, path, &mut self.wire.out);
        }
        // A lane whose watcher cannot open the share yet would wait out the
        // whole gap for a keyframe that went to no one, and cost no lane
        // anything.
        if frame.keyframe
            && early
            && !went
            && let Some(l) = (self.encoder.as_mut()).and_then(|e| e.layers.get_mut(n))
        {
            l.keys.next = now;
        }
        // A dropped frame shows the watcher no gap until a later frame
        // comes, and none may, as when the picture stands still. A
        // keyframe already asked for comes after it.
        if dropped
            && let Some(l) = (self.encoder.as_mut()).and_then(|e| e.layers.get_mut(n))
            && !l.keys.pending
        {
            l.keys.wanted = true;
        }
        if !moved.is_empty() {
            // The layer a lane left may pause.
            self.weigh(now);
        } else {
            self.retarget();
        }
        if sized {
            // The top layer may be too large for the relay, and none fit.
            self.refresh();
        }
    }

    /// Takes one datagram from the media socket: the sound of the watched
    /// share goes to `heard` as it plays.
    pub fn datagram(&mut self, datagram: &mut [u8], from: SocketAddr, now: Instant) {
        let (Some(id), Some(seq)) = (lane_id(datagram), lane_seq(datagram)) else {
            return;
        };
        let Some(lane) = self.lanes.get_mut(&id) else {
            return;
        };
        let ready = lane.keys.ready();
        let Some(packet) = lane.keys.open(datagram) else {
            return;
        };
        // The watcher's first content shows that it can open the share: the
        // lane carries it from now, as from a path just found.
        let mut found = lane.keys.ready() != ready;
        let (mut ended, mut retarget) = (None, false);
        let mut key = None;
        let takes = matches!(packet, Packet::Answer(via) if lane.takes(via, now));
        match (packet, &mut lane.end) {
            (_, End::Watcher(watch)) => {
                watch.arrivals.arrived(seq, now);
                match packet {
                    // The sharer chooses, so the ends never take two paths.
                    Packet::Path(via) => {
                        if lane.newest_path.is_none_or(|n| seq > n) {
                            if lane.path.is_none() {
                                let want = self.wants.on(lane.rev);
                                self.wire.send(&mut lane.keys, Packet::Want(want), from);
                            }
                            lane.newest_path = Some(seq);
                            lane.found(Path { at: from, via }, now);
                            found = true;
                            // A sharer that moves off the relay gives it back.
                            lane.relay = match via {
                                Via::Relay => Relay::Relayed,
                                Via::Direct(_) => Relay::Direct,
                            };
                        }
                        self.wire.send(&mut lane.keys, Packet::Answer(via), from);
                    }
                    Packet::Punch(via) => {
                        self.wire.send(&mut lane.keys, Packet::Answer(via), from);
                        // With the answer that gives the sharer its path, so
                        // that the share waits for no round trip more.
                        if lane.path.is_none() && lane.rev >= E2E_REV {
                            let want = self.wants.on(lane.rev);
                            self.wire.send(&mut lane.keys, Packet::Want(want), from);
                        }
                    }
                    Packet::Upgrade if lane.path.is_some() => lane.probe(now),
                    Packet::Fragment(f) => {
                        watch.meter.add(f.data.len(), 0);
                        if watch.decoder.is_some() {
                            watch.frames.add(&f, now);
                        }
                        if watch.give(now, &mut self.heard)
                            && let Some(path) = lane.at()
                        {
                            let want = self.wants.on(lane.rev);
                            self.wire.ask_key(&mut lane.keys, want, path);
                        }
                    }
                    Packet::TooSlow => ended = Some(ShareProblem::TooSlow),
                    Packet::Sound(s) => {
                        (watch.rewind).hear(s.frame, s.data.to_vec(), now);
                        watch.play(now, &mut self.heard);
                    }
                    Packet::Offer(offer) => {
                        let changed = watch
                            .offer
                            .is_none_or(|o| (o.layers(), o.on) != (offer.layers(), offer.on));
                        watch.offer = Some(offer);
                        if changed {
                            let layers = (offer.layers().iter())
                                .map(|&(w, h)| (u32::from(w), u32::from(h)))
                                .collect();
                            let on = offer.on;
                            self.events.push(PlaneEvent::Offer { layers, on });
                        }
                    }
                    _ => {}
                }
            }
            // A watcher too slow for the share hears so whenever it asks.
            (Packet::Punch(_) | Packet::Keyframe | Packet::Nack(_), End::Sharer(s))
                if s.dropped =>
            {
                self.wire.send(&mut lane.keys, Packet::TooSlow, from);
            }
            (Packet::Answer(via), End::Sharer(sending)) => match lane.path {
                Some(path) if !takes => {
                    if path.at == from {
                        lane.heard = now;
                    }
                }
                was => {
                    let carried = sending.route.carried();
                    match was {
                        // What waits, went and was measured carries on, so
                        // the picture goes on with no gap.
                        Some(_) if via != Via::Relay => sending.moved(),
                        // The sharer holds a relayed lane under the relay's
                        // bound itself, so the server drops nothing.
                        _ => {
                            let relayed = via == Via::Relay;
                            let target = relay_target(self.relay_bitrate);
                            sending.new_path(relayed.then_some(target), now);
                            sending.told = None;
                            sending.choice.renew();
                        }
                    }
                    if let Some(carried) = carried {
                        sending.start_at(carried);
                    }
                    if via == Via::Relay {
                        sending.route.moved_to_relay(now);
                    } else {
                        sending.route.moved_straight(now);
                    }
                    lane.found(Path { at: from, via }, now);
                    found = true;
                    self.wire.send(&mut lane.keys, Packet::Path(via), from);
                    // A lane that tries the relay punches no straight path
                    // until it weighed the two.
                    if via == Via::Relay && was.is_some() {
                        (lane.probe_until, lane.upgrade_at, lane.retry_at) = (None, None, None);
                    }
                    if via != Via::Relay {
                        lane.relay.leave(id, &mut self.msgs);
                    }
                }
            },
            (Packet::Punch(via), End::Sharer(s)) => match lane.path {
                // Along the chosen path, so the two ends never split, but
                // for a punch that tries a better one, or the relay the
                // lane tries.
                Some(path) if via <= path.via && !(via == Via::Relay && s.route.asked()) => {
                    self.wire
                        .send(&mut lane.keys, Packet::Path(path.via), path.at);
                }
                // The source may be no candidate, such as when the
                // watcher's own address is stale or its NAT maps a port
                // for each destination: an answer to this punch proves the
                // way back too.
                _ => {
                    self.wire.send(&mut lane.keys, Packet::Answer(via), from);
                    self.wire.send(&mut lane.keys, Packet::Punch(via), from);
                }
            },
            // An ask that comes within a round trip of the layer's last
            // keyframe went before that keyframe reached the watcher, as
            // when another watcher's ask made it. `KEY_RETRY` more allows
            // for the encoder; a watcher still in need asks again.
            (Packet::Keyframe, End::Sharer(s)) => {
                let fresh = KEY_RETRY + s.rtt().unwrap_or_default();
                key = s.choice.target().map(|layer| (layer, fresh));
            }
            (Packet::Feedback(f), End::Sharer(sending)) => {
                // A report says what came of this end's datagrams, so it
                // proves the way there and back as an answer does: on an
                // uplink the share fills, the keepalives may all be lost.
                if lane.path.is_some_and(|p| p.at == from) {
                    lane.heard = now;
                }
                sending.report(&f, now);
                retarget = true;
            }
            (Packet::Nack(n), End::Sharer(s)) => {
                if !s.nack(&n, now) {
                    key = s.choice.target().map(|layer| (layer, Duration::ZERO));
                }
            }
            (Packet::Want(want), End::Sharer(s)) if s.choice.want != want => {
                s.choice.want = want;
                if want == Want::Nothing {
                    s.drop_queue();
                }
                retarget = true;
            }
            _ => {}
        }
        if let Some((layer, fresh)) = key
            && let Some(l) =
                (self.encoder.as_mut()).and_then(|e| e.layers.get_mut(usize::from(layer)))
            && !l.keys.asked_within(fresh, now)
        {
            l.keys.wanted = true;
        }
        self.lane_due(id, now);
        if let Some(problem) = ended {
            self.end_watch(id, problem);
        }
        self.key_if_due(now);
        if found {
            self.refresh();
            self.offer(id, true);
            self.tell_watching();
        } else if retarget {
            self.weigh(now);
        }
    }

    /// Sends what lane `id` has due: the pacer's datagrams on a sharer's
    /// lane, reports and NACKs on a watcher's.
    fn lane_due(&mut self, id: LaneId, now: Instant) {
        let Some(lane) = self.lanes.get_mut(&id) else {
            return;
        };
        let Some(path) = lane.at() else {
            return;
        };
        match &mut lane.end {
            End::Sharer(sending) => sending.pace(now, &mut lane.keys, path, &mut self.wire.out),
            End::Watcher(watch) => {
                let plains = watch.arrivals.reports(now).into_iter();
                for plain in plains.chain(watch.arrivals.nack(now)) {
                    self.wire.seal_to(&mut lane.keys, &plain, path);
                }
            }
        }
    }

    /// When `tick` has work next.
    pub fn deadline(&self) -> Option<Instant> {
        let layers = self.encoder.iter().flat_map(|e| &e.layers);
        let keys = layers.filter_map(Run::key_at);
        let lanes = self.lanes.values();
        lanes
            .filter_map(Lane::deadline)
            .chain(keys)
            .chain(self.linger)
            .chain(self.glimpse)
            .chain(self.stills.deadline())
            .chain(self.glimpse_at())
            .chain(self.shown.as_ref().map(|s| s.next))
            .min()
    }

    /// When a share whose picture no one watches needs a keyframe for a
    /// still. A camera never starts for one: its light would tell the user
    /// that someone looks.
    fn glimpse_at(&self) -> Option<Instant> {
        let source = self.source.as_ref().filter(|_| !self.paused)?;
        let starts = !matches!(source, ShareSource::Camera(_));
        let unwatched = self.watchers.is_empty() || self.unseen();
        let idle = unwatched && self.linger.is_none() && self.glimpse.is_none();
        (idle && (starts || self.encoder.is_some())).then(|| self.stills.due())?
    }

    /// Takes and sends the share's pictures as they come due.
    fn show_stills(&mut self, now: Instant) {
        self.msgs.extend(self.stills.made());
        let took = self.stills.take(&self.video, &self.wake, now);
        if self.glimpse.is_some_and(|until| took || until <= now) {
            self.stop_encoder();
        }
        if self.glimpse_at().is_some_and(|at| at <= now) {
            self.stills.tried(now);
            match self.encoder.as_mut().and_then(|e| e.layers.first_mut()) {
                // The preview keeps it running, in this layer, or those who
                // only hear it do. A paused layer makes a keyframe of its
                // last picture.
                Some(top) => top.keys.wanted = true,
                None => {
                    self.glimpse = Some(now + GLIMPSE);
                    self.refresh();
                }
            }
        }
    }

    /// Asks each layer for the keyframe its watchers want, unless one
    /// went too recently. A watcher that keeps the share to go back in
    /// asks for the keyframes that bound its seeks.
    fn key_if_due(&mut self, now: Instant) {
        let Some(e) = self.encoder.as_mut() else {
            return;
        };
        for (n, layer) in e.layers.iter_mut().enumerate() {
            if layer.key_at().is_some_and(|at| now >= at) {
                layer.keys = KeyPace {
                    wanted: false,
                    pending: true,
                    next: now + KEY_GAP,
                };
                self.worker.keyframe(n as u8);
            }
        }
    }

    fn clear_meters(&mut self) {
        let layers = self.encoder.iter_mut().flat_map(|e| &mut e.layers);
        for layer in layers {
            layer.meter = Meter::default();
        }
        for lane in self.lanes.values_mut() {
            if let End::Watcher(w) = &mut lane.end {
                w.meter = Meter::default();
                (w.arrivals.came, w.arrivals.gone) = (0, 0);
            }
        }
    }

    /// Reads the stats, once due while shown, and clears what they count.
    fn stats(&mut self, now: Instant) {
        let Some(shown) = self.shown.as_mut() else {
            return;
        };
        let took = now.saturating_duration_since(shown.last);
        if now < shown.next {
            return;
        }
        (shown.last, shown.next) = (now, now + STATS_EVERY);
        let ms = |d: Duration| d.as_millis().min(u128::from(u32::MAX)) as u32;
        let send = self.encoder.as_mut().map(|e| {
            let layers: Vec<LayerStats> = (e.layers.iter_mut())
                .map_while(|l| {
                    let sample = l.meter.take(took);
                    let (width, height) = l.size?;
                    Some(LayerStats {
                        size: ShareLayer { width, height },
                        running: l.running,
                        fps: sample.fps,
                        bitrate: sample.bitrate,
                    })
                })
                .collect();
            let fps = layers.iter().map(|l| l.fps).max().unwrap_or(0);
            let bitrate = layers.iter().map(|l| l.bitrate).sum();
            (layers, crate::view::Sample { fps, bitrate })
        });
        // The watchers `PlaneEvent::Watchers` names, so the stats count
        // the people the room shows.
        let watchers = (self.lanes.values())
            .filter_map(|l| match &l.end {
                End::Sharer(s) if l.watches() => Some(WatcherStats {
                    user: l.peer,
                    layer: s.choice.on,
                    estimate: s.target(),
                    rtt_ms: s.rtt().map(ms),
                    via: l.path.map(|p| p.via),
                    offered: l.offered(),
                }),
                _ => None,
            })
            .collect();
        let shown = self.shown.as_mut().expect("checked above");
        let send = send.map(|(layers, sample)| SendStats {
            fps: sample.fps,
            bitrate: sample.bitrate,
            layers,
            watchers,
            history: shown.sent.push(sample),
        });
        let watch = (self.lanes.values_mut()).find_map(|l| {
            let (via, offered) = (l.path.map(|p| p.via), l.offered());
            let End::Watcher(w) = &mut l.end else {
                return None;
            };
            let sample = w.meter.take(took);
            let loss = permille(w.arrivals.came, w.arrivals.gone);
            (w.arrivals.came, w.arrivals.gone) = (0, 0);
            let on = w.offer.and_then(|o| o.on);
            let size = (w.offer.zip(on))
                .and_then(|(o, on)| o.layers().get(usize::from(on)).copied())
                .map(|(w, h)| ShareLayer {
                    width: w.into(),
                    height: h.into(),
                });
            Some(WatchStats {
                sharer: l.peer,
                layer: on,
                size,
                fps: sample.fps,
                bitrate: sample.bitrate,
                loss_permille: loss,
                rtt_ms: w.offer.and_then(|o| o.rtt).map(u32::from),
                via,
                offered,
                history: shown.watched.push(sample),
            })
        });
        if send.is_some() || watch.is_some() {
            self.events
                .push(PlaneEvent::Stats(ShareStats { watch, send }));
        }
    }

    /// Punches, keeps paths, asks for a relay, paces, reports, gives up
    /// half frames, asks for keyframes, and stops sending to a watcher
    /// too slow for the share, as each is due.
    pub fn tick(&mut self, now: Instant) {
        if let Some(preview) = &mut self.previewer
            && preview.failed()
            && let Some(top) = self.encoder.as_mut().and_then(|e| e.layers.first_mut())
        {
            top.keys.wanted = true;
        }
        if self.linger.is_some_and(|at| at <= now) {
            self.stop_encoder();
        }
        self.show_stills(now);
        self.key_if_due(now);
        self.stats(now);
        let (mut ended, mut failed, mut slow) = (Vec::new(), false, false);
        let mut offers = Vec::new();
        // Under the floor of the smallest layer, a lane is too slow for
        // any. With no layer encoding, as while the share pauses, there
        // is nothing to be too slow for.
        let weighed = self.weighed();
        let least = (weighed.iter().rev().flatten().next()).map(|w| floor(w.ceiling));
        // What the relay would carry of the share: its bound, but no more
        // than the largest layer that fits it takes, nor than where each
        // estimate starts. One rises only as the share fills it, so a
        // still share on a good path stays there.
        let relay = relay_quality(self.relay_bitrate).largest();
        let ceiling = (weighed.iter().flatten())
            .find(|w| relay.is_none_or(|most| fits(w.size, most)))
            .map_or(u32::MAX, |w| w.ceiling);
        let relay_carries = relay_target(self.relay_bitrate)
            .min(ceiling)
            .min(rate::START as u32);
        for (&id, lane) in &mut self.lanes {
            if lane.path.is_some() && now >= lane.heard + PATH_TIMEOUT {
                lane.path = None;
                (lane.retry_at, lane.upgrade_at) = (None, None);
                lane.probe(now);
            }
            if lane.probe_until.is_some_and(|until| now >= until) {
                (lane.probe_until, lane.upgrade_at) = (None, None);
                match (lane.path, lane.relay, &lane.end) {
                    (Some(_), _, End::Sharer(s)) => {
                        let held = s.route.holds_until();
                        lane.retry_at =
                            (lane.below_best()).then(|| (now + RETRY).max(held.unwrap_or(now)));
                    }
                    (Some(_), _, End::Watcher(_)) => {}
                    // A sharer's lane stays to answer the watcher's
                    // punches, but no longer keeps the encoder running.
                    (None, Relay::Direct, End::Sharer(_)) => {
                        self.msgs.push(ClientMsg::Relay(id));
                        lane.relay = Relay::Asked(now + RELAY_WAIT);
                        failed = true;
                    }
                    (None, Relay::Direct, End::Watcher(_)) => {
                        lane.relay = Relay::Asked(now + RELAY_WAIT);
                    }
                    (None, _, End::Sharer(_)) => failed = true,
                    (None, _, End::Watcher(_)) => ended.push((id, ShareProblem::Unreachable)),
                }
            }
            if lane.retry_at.is_some_and(|at| now >= at) {
                lane.retry_at = None;
                lane.upgrade(now);
            }
            if lane.probe_until.is_some() && now >= lane.punch_at {
                for (to, via) in lane.targets(self.server) {
                    self.wire.send(&mut lane.keys, Packet::Punch(via), to);
                }
                lane.punch_at = now + PUNCH_INTERVAL;
            }
            if let (Some(at), Some(path)) = (lane.upgrade_at, lane.path)
                && now >= at
            {
                self.wire.send(&mut lane.keys, Packet::Upgrade, path.at);
                lane.upgrade_at = Some(now + UPGRADE_EVERY);
            }
            if let Some(Path { at, via }) = lane.path
                && now >= lane.keep_at
            {
                let keepalive = match lane.end {
                    End::Sharer(_) => Packet::Path(via),
                    End::Watcher(_) => Packet::Punch(via),
                };
                self.wire.send(&mut lane.keys, keepalive, at);
                match &mut lane.end {
                    End::Sharer(_) => offers.push(id),
                    End::Watcher(_) => {
                        let want = self.wants.on(lane.rev);
                        self.wire.send(&mut lane.keys, Packet::Want(want), at);
                    }
                }
                lane.keep_at = now + KEEPALIVE;
            }
            if let (Relay::Asked(until), End::Watcher(_)) = (lane.relay, &lane.end)
                && lane.path.is_none()
                && lane.probe_until.is_none()
                && now >= until
            {
                ended.push((id, ShareProblem::Unreachable));
            }
            let path = lane.at();
            match &mut lane.end {
                End::Watcher(watch) => {
                    if watch.frames.expire(now) {
                        watch.rewind.lose();
                    }
                    let ask = watch.give(now, &mut self.heard);
                    if let Some(path) = path
                        && ask
                    {
                        let want = self.wants.on(lane.rev);
                        self.wire.ask_key(&mut lane.keys, want, path);
                    }
                }
                End::Sharer(sending) if path.is_some() && !sending.dropped => {
                    // Nor is a lane too slow for a picture it does not get.
                    let least = least.filter(|_| sending.choice.want != Want::Nothing);
                    if least.is_none_or(|least| sending.target() >= least) {
                        sending.slow_since = None;
                    } else {
                        sending.slow_since.get_or_insert(now);
                    }
                    let straight = lane.path.is_some_and(|p| p.via != Via::Relay);
                    let carry = (least.filter(|_| self.relays)).map(|least| (relay_carries, least));
                    match sending.route.tick(now, sending.target(), straight, carry) {
                        Some(Act::Ask) => {
                            self.msgs.push(ClientMsg::Relay(id));
                            lane.relay = Relay::Asked(now + RELAY_WAIT);
                        }
                        Some(Act::Unask) => lane.relay.leave(id, &mut self.msgs),
                        Some(Act::Keep(until)) => lane.retry_at = Some(until),
                        // The straight path gets its own time to carry
                        // the share.
                        Some(Act::GiveBack) => {
                            sending.slow_since = None;
                            lane.upgrade(now);
                        }
                        None => {}
                    }
                    let End::Sharer(sending) = &mut lane.end else {
                        unreachable!("matched above")
                    };
                    let tries = sending.route.tries();
                    if (sending.slow_since).is_some_and(|since| now >= since + TOO_SLOW) && !tries {
                        sending.dropped = true;
                        sending.drop_queue();
                        slow = true;
                        if let Some(path) = path {
                            self.wire.send(&mut lane.keys, Packet::TooSlow, path);
                        }
                        if !lane.through_relay() {
                            lane.relay.leave(id, &mut self.msgs);
                        }
                    }
                }
                End::Sharer(_) => {}
            }
        }
        let ids: Vec<LaneId> = self.lanes.keys().copied().collect();
        for id in ids {
            self.lane_due(id, now);
        }
        for (id, problem) in ended {
            self.end_watch(id, problem);
        }
        if failed || slow {
            self.refresh();
        } else {
            self.weigh(now);
        }
        for id in offers {
            self.offer(id, true);
        }
        self.tell_watching();
        self.tell_playback(now);
    }
}

impl Wire {
    /// The size of the datagram: 0 when none goes, as `seal_to` says.
    fn send(&mut self, keys: &mut LaneKeys, packet: Packet, to: SocketAddr) -> usize {
        packet.write(&mut self.plain);
        let plain = std::mem::take(&mut self.plain);
        let len = self.seal_to(keys, &plain, to);
        self.plain = plain;
        len
    }

    /// A watcher asks for a keyframe. The `Want` goes with it, as the one
    /// that turned the picture on may be lost, and a sharer that sends no
    /// picture makes no keyframe.
    fn ask_key(&mut self, keys: &mut LaneKeys, want: Want, to: SocketAddr) {
        self.send(keys, Packet::Want(want), to);
        self.send(keys, Packet::Keyframe, to);
    }

    /// Nothing goes while the lane's keys cannot seal it: a watcher asks
    /// again once the sharer answered.
    fn seal_to(&mut self, keys: &mut LaneKeys, plain: &[u8], to: SocketAddr) -> usize {
        let mut datagram = Vec::new();
        if !keys.seal(plain, &mut datagram) {
            return 0;
        }
        let len = datagram.len();
        self.out.push((to, datagram));
        len
    }
}

/// When a layer may make its next keyframe, whether a watcher wants one,
/// and whether the encoder has yet to give the one asked for.
#[derive(Clone, Copy)]
struct KeyPace {
    wanted: bool,
    pending: bool,
    next: Instant,
}

impl KeyPace {
    /// Whether the encoder was asked for its newest keyframe, or made it
    /// unasked, less than `span` before `now`.
    fn asked_within(&self, span: Duration, now: Instant) -> bool {
        now + KEY_GAP < self.next + span
    }
}

impl Default for KeyPace {
    fn default() -> Self {
        Self {
            wanted: false,
            pending: false,
            next: Instant::now(),
        }
    }
}

impl Run {
    fn new() -> Self {
        Self {
            size: None,
            running: true,
            keys: KeyPace::default(),
            bitrate: None,
            owed: 0.0,
            made_at: None,
            meter: Meter::default(),
        }
    }

    /// When the encoder is asked for the keyframe that someone waits for.
    /// Not before the layer's first frame, which is a keyframe unasked.
    fn key_at(&self) -> Option<Instant> {
        (self.keys.wanted && self.size.is_some()).then_some(self.keys.next)
    }
}

impl Lane {
    /// Whether the watcher at this lane's other end watches this user's
    /// share: its lane has a path or still looks for one, and is not too
    /// slow for the share.
    fn watches(&self) -> bool {
        let End::Sharer(s) = &self.end else {
            return false;
        };
        (self.path.is_some() || self.probe_until.is_some()) && !s.dropped
    }

    fn at(&self) -> Option<SocketAddr> {
        self.path.map(|p| p.at)
    }

    /// Where a sharer's lane sends the share: along its path, once the
    /// watcher can open it.
    fn carries(&self) -> Option<SocketAddr> {
        self.at().filter(|_| self.keys.ready())
    }

    /// The best path the other end's candidates offer.
    fn offered(&self) -> Option<Reach> {
        self.candidates.iter().map(|c| c.reach).max()
    }

    /// Takes `path`, where the other end proved it is. Punching goes on
    /// for a better path until the probe ends, if one is offered.
    fn found(&mut self, path: Path, now: Instant) {
        self.path = Some(path);
        self.heard = now;
        self.keep_at = now + KEEPALIVE;
        if !self.below_best() {
            (self.probe_until, self.upgrade_at) = (None, None);
        }
    }

    /// Punches for `PROBE` from now: each candidate, or with a path each
    /// better one, if one is offered, and the server while it relays the
    /// lane and the path does not go through it.
    fn probe(&mut self, now: Instant) {
        if self.path.is_some() && !self.below_best() && !self.seeks_relay() {
            return;
        }
        if self.probe_until.is_none() {
            self.punch_at = now;
        }
        self.probe_until = Some(now + PROBE);
    }

    /// Whether the server relays the lane, which has a straight path.
    fn seeks_relay(&self) -> bool {
        self.relay == Relay::Relayed && self.path.is_some_and(|p| p.via != Via::Relay)
    }

    /// Whether a sharer's lane moves to a path along `via` that answered:
    /// with no path, to any; to the relay only while it asked to try it;
    /// to a better straight path unless it holds the relay.
    fn takes(&self, via: Via, now: Instant) -> bool {
        let (End::Sharer(s), Some(path)) = (&self.end, self.path) else {
            return true;
        };
        match via {
            Via::Relay => path.via != Via::Relay && s.route.asked(),
            Via::Direct(_) => {
                via > path.via && (s.route.holds_until()).is_none_or(|until| now >= until)
            }
        }
    }

    /// Whether the other end offers a better path than the lane's.
    fn below_best(&self) -> bool {
        let best = self.offered().map(Via::Direct);
        self.path.is_some_and(|p| best > Some(p.via))
    }

    /// A sharer's lane below the best path the watcher offers punches for
    /// it, and has the watcher punch too.
    fn upgrade(&mut self, now: Instant) {
        if matches!(self.end, End::Sharer(_)) && self.probe_until.is_none() && self.below_best() {
            self.probe(now);
            (self.upgrade_at, self.retry_at) = (Some(now), None);
        }
    }

    /// Where it punches, as each would reach the other end: with no path,
    /// each candidate; with one, each better candidate; and the server
    /// once it relays the lane, unless the path goes through it.
    fn targets(&self, server: SocketAddr) -> Vec<(SocketAddr, Via)> {
        let on = self.path.map(|p| p.via);
        let relay = (self.relay == Relay::Relayed && on != Some(Via::Relay))
            .then_some((server, Via::Relay));
        (self.candidates.iter())
            .map(|c| (c.at, Via::Direct(c.reach)))
            .filter(|(_, via)| on.is_none_or(|on| *via > on))
            .chain(relay)
            .collect()
    }

    /// Whether the share goes through the relay, or will once the path
    /// through it opens.
    fn through_relay(&self) -> bool {
        (self.path).map_or(self.relay == Relay::Relayed, |p| p.via == Via::Relay)
    }

    fn deadline(&self) -> Option<Instant> {
        let relay_wait = matches!((self.relay, &self.end), (Relay::Asked(_), End::Watcher(_)))
            && self.path.is_none()
            && self.probe_until.is_none();
        let relay_at = match self.relay {
            Relay::Asked(until) if relay_wait => Some(until),
            _ => None,
        };
        let end_dates: [Option<Instant>; 4] = match &self.end {
            End::Watcher(w) => [
                w.asks_at().filter(|_| self.path.is_some()),
                w.frames.deadline(),
                w.due(),
                w.arrivals.deadline().filter(|_| self.path.is_some()),
            ],
            End::Sharer(s) if self.path.is_some() && !s.dropped => [
                s.deadline(),
                s.slow_since
                    .filter(|_| !s.route.tries())
                    .map(|since| since + TOO_SLOW),
                s.route.deadline(),
                None,
            ],
            End::Sharer(_) => [None; 4],
        };
        [
            self.probe_until,
            self.probe_until.map(|_| self.punch_at),
            self.path.map(|_| self.keep_at),
            self.path.map(|_| self.heard + PATH_TIMEOUT),
            self.retry_at,
            self.upgrade_at,
            relay_at,
        ]
        .into_iter()
        .chain(end_dates)
        .flatten()
        .min()
    }
}

fn failed_signal(wake: &Arc<Notify>) -> (Arc<AtomicBool>, Box<dyn Fn() + Send + Sync>) {
    let failed = Arc::new(AtomicBool::new(false));
    let (raise, wake) = (failed.clone(), wake.clone());
    let signal = Box::new(move || {
        raise.store(true, Ordering::Relaxed);
        wake.notify_one();
    });
    (failed, signal)
}

impl Preview {
    /// A preview whose decoder wakes `wake` as it needs a
    /// keyframe.
    fn new(video: &dyn Video, wake: &Arc<Notify>) -> Self {
        let (failed, wake) = failed_signal(wake);
        Self {
            decoder: video.preview(wake),
            failed,
            need_key: true,
        }
    }

    /// Whether a frame failed since it last asked; it then waits for a
    /// keyframe.
    fn failed(&mut self) -> bool {
        let failed = self.failed.swap(false, Ordering::Relaxed);
        self.need_key |= failed;
        failed
    }

    /// Decodes the encoder's next frame, or drops it while the decoder
    /// waits for a keyframe. `true` when it waits for one.
    fn take(&mut self, frame: &VideoFrame) -> bool {
        self.failed();
        if frame.keyframe {
            self.need_key = false;
        }
        if !self.need_key {
            self.decoder.decode(frame.clone());
        }
        self.need_key
    }
}

impl Watch {
    /// A watch of `sharer` whose decoder wakes `wake` as it needs
    /// a keyframe.
    fn new(video: &dyn Video, sharer: UserId, wake: &Arc<Notify>, now: Instant) -> Self {
        let (failed, wake) = failed_signal(wake);
        Self {
            decoder: Some(video.watch(sharer, wake)),
            failed,
            frames: Reassembly::default(),
            arrivals: Arrivals::new(now),
            need_key: true,
            ask_at: now,
            offer: None,
            meter: Meter::default(),
            rewinds: video.rewinds().is_some(),
            rewind: Rewind::new(video.rewinds().unwrap_or(BACKLOG)),
            playhead: Playhead::Live,
            cursor: 0,
            sound_cursor: 0,
            numbers: Renumber::default(),
            more_at: None,
            cut: None,
            tell_at: None,
            reseek_at: now,
            told: Playback::Live,
            told_reach: 0,
            size: None,
            told_size: None,
        }
    }

    /// The app shows the picture nowhere: the watch lets go of its decoder,
    /// which clears the screen, and its sound goes on where it plays. Of
    /// the frames kept, only a paused watch needs any later, to show its
    /// place again.
    fn hide(&mut self) {
        self.decoder = None;
        self.need_key = true;
        self.more_at = None;
        self.rewind.lose();
        if !matches!(self.playhead, Playhead::Paused { .. }) {
            self.cursor = self.rewind.end();
            self.rewind.forget(self.cursor, 0);
        }
    }

    /// The app shows the picture again, on `decoder`, which raises
    /// `failed`: from the next keyframe on, which it asks for at once. A
    /// paused watch shows its place from what it kept.
    fn show(&mut self, decoder: Box<dyn Decoding>, failed: Arc<AtomicBool>, now: Instant) {
        (self.decoder, self.failed) = (Some(decoder), failed);
        self.ask_at = now;
        self.cut = Some(self.rewind.end());
        if let Playhead::Paused { at } = self.playhead {
            self.seek(Some(at));
            self.more_at = Some(now);
        }
    }

    /// Keeps each frame now whole and plays what is due. `true` when it is
    /// time to ask for a keyframe.
    fn give(&mut self, now: Instant, heard: &mut Vec<SoundPacket>) -> bool {
        let awaiting = self.arrivals.awaiting(now);
        while let Some((frame, gap)) = self.frames.next(now, awaiting) {
            if self.decoder.is_some() {
                self.rewind.push(frame, gap, now);
            }
        }
        self.play(now, heard);
        self.ask(now)
    }

    /// Gives the decoder the frames due at `now`, the newest to show and
    /// those before it only to decode, and `heard` the sound due.
    fn play(&mut self, now: Instant, heard: &mut Vec<SoundPacket>) {
        if !matches!(self.playhead, Playhead::Paused { .. })
            && let Some(key) = self.cut.and_then(|end| self.rewind.key_from(end))
        {
            self.cut = None;
            self.rewind.forget(key, 0);
        }
        let live = (self.playhead == Playhead::Live).then_some((self.cursor, self.sound_cursor));
        self.rewind.trim(now, live);
        // A paused place that is no longer kept stays on the screen of the
        // decoder that showed it. A decoder with no picture yet shows the
        // oldest one kept in its stead.
        if self.need_key
            && let (Playhead::Paused { at }, Some(oldest)) = (self.playhead, self.rewind.oldest())
            && at < oldest
        {
            self.playhead = Playhead::Paused { at: oldest };
            self.seek(Some(oldest));
        }
        let floor = self.rewind.floor(now);
        let clamped = self.playhead.clamp(now, floor);
        let until = clamped.at(now);
        // A decoder that failed behind live, as its screen came new, shows
        // its place again from the keyframe before it.
        let failed =
            until.is_some() && now >= self.reseek_at && self.failed.swap(false, Ordering::Relaxed);
        if failed {
            self.need_key = true;
            self.reseek_at = now + RESEEK;
        }
        if failed || clamped != self.playhead || !self.rewind.holds(self.cursor, self.sound_cursor)
        {
            self.playhead = clamped;
            self.seek(until);
        }
        if self.decoder.is_some() && self.more_at.is_none_or(|at| now >= at) {
            self.more_at = None;
            let end = self.rewind.upto(until);
            let mut skims = SKIMS;
            while self.cursor < end {
                let show = self.cursor + 1 == end;
                if !show && skims == 0 {
                    self.more_at = Some(now);
                    break;
                }
                if !self.take(self.cursor, show) {
                    self.more_at = Some(now + BUSY);
                    break;
                }
                skims -= usize::from(!show);
                self.cursor += 1;
            }
        }
        let end = self.rewind.sound_upto(until);
        while let Some(s) = self.rewind.sound(self.sound_cursor)
            && self.sound_cursor < end
        {
            heard.push(SoundPacket {
                frame: self.numbers.number(s.frame, now),
                packet: s.packet.clone(),
                picture: self.frames.lag(),
            });
            self.sound_cursor += 1;
        }
        if !self.rewinds {
            self.rewind.forget(self.cursor, self.sound_cursor);
        }
        // When the time since `at` is the next whole second.
        let next = |at: Instant| {
            let gone = now.saturating_duration_since(at).subsec_nanos();
            now + Duration::from_secs(1) - Duration::from_nanos(gone.into())
        };
        let held = match self.playhead {
            Playhead::Paused { at } => Some(floor.map_or(at, |f| at.max(f))),
            _ => None,
        };
        let growing = floor.filter(|_| self.rewinds && self.reach(now) < MAX_REACH);
        self.tell_at = held.into_iter().chain(growing).map(next).min();
    }

    /// Moves the playhead as the user asked, and plays from there.
    fn transport(&mut self, t: Transport, now: Instant, heard: &mut Vec<SoundPacket>) {
        if !self.rewinds {
            return;
        }
        let floor = self.rewind.floor(now);
        let next = self.playhead.after(t, now, floor, self.rewind.live());
        if next != self.playhead {
            self.playhead = next;
            self.seek(next.at(now));
            self.play(now, heard);
        }
    }

    /// Takes the decoder to the place that shows the frames up to
    /// `until`: from the keyframe before it, or on from where it is while
    /// that is on the way. The sound goes on from there.
    fn seek(&mut self, until: Option<Instant>) {
        let r = &self.rewind;
        let to = r.upto(until);
        let on_the_way = !self.need_key && r.first() <= self.cursor && self.cursor <= to;
        self.cursor = match r.key_before(to) {
            Some(key) if !on_the_way || key >= self.cursor => key,
            None if !on_the_way => {
                self.need_key = true;
                to
            }
            _ => self.cursor,
        };
        self.sound_cursor = r.sound_upto(until);
        self.numbers.fresh = true;
    }

    /// Gives the decoder frame `n` to show or only to decode, or drops it
    /// while the decoder waits for a keyframe. `false` when the decoder is
    /// too busy to take it now.
    fn take(&mut self, n: u64, show: bool) -> bool {
        let (Some(kept), Some(decoder)) = (self.rewind.frame(n), &mut self.decoder) else {
            return true;
        };
        if kept.frame.keyframe {
            // A keyframe starts the picture over, so a frame that failed
            // before it no longer counts.
            self.failed.store(false, Ordering::Relaxed);
            self.need_key = false;
            // Another layer of the same picture keeps the size it had, as
            // a nearly square one may be square once it shrinks.
            if let Some(size) = size_of(&kept.frame)
                && self.size.is_none_or(|had| !same_shape(had, size))
            {
                self.size = Some(size);
            }
        } else {
            // A failure the decoder raised meanwhile counts before this
            // frame, which needs what failed.
            self.need_key |= kept.gap | self.failed.swap(false, Ordering::Relaxed);
        }
        if self.need_key {
            return true;
        }
        let frame = kept.frame.clone();
        if show {
            self.meter.add(0, 1);
            decoder.decode(frame);
            true
        } else {
            decoder.skim(frame)
        }
    }

    /// When it plays on: the next frame or sound due behind live, the
    /// frames the decoder had no room for, or the next second paused.
    /// Frames due wait for a decoder that had no room.
    fn due(&self) -> Option<Instant> {
        let behind = |at: Instant| match self.playhead {
            Playhead::Playing { lag } => Some(at + lag),
            _ => None,
        };
        let frame = (self.more_at)
            .or_else(|| (self.rewind.frame(self.cursor)).and_then(|k| behind(k.at)))
            .filter(|_| self.decoder.is_some());
        let sound = (self.rewind.sound(self.sound_cursor)).and_then(|s| behind(s.at));
        [frame, sound, self.tell_at].into_iter().flatten().min()
    }

    /// Where it plays, as the user sees it.
    fn playback(&self, now: Instant) -> Playback {
        self.playhead.playback(now, self.rewind.floor(now))
    }

    /// How many whole seconds behind live it can go.
    fn reach(&self, now: Instant) -> u32 {
        let floor = self.rewind.floor(now).filter(|_| self.rewinds);
        floor.map_or(0, |f| now.saturating_duration_since(f).as_secs() as u32)
    }

    /// When it asks for a keyframe: at once while the decoder needs one
    /// live or what is kept does, else as a frame comes `KEY_EVERY` and
    /// `KEY_LATE` after the first since its newest, or as the frames since
    /// reach half of what it may keep: the next keyframe then comes before
    /// they alone pass it, and a trim keeps those. A share that sends no
    /// frame, paused or still, needs no keyframe to seek, and would make
    /// none.
    /// Not while one is on its way: a newer one would take the sharer's
    /// queue from it. Nor with no decoder to show it.
    fn asks_at(&self) -> Option<Instant> {
        if self.decoder.is_none() || self.frames.keyframe_coming() {
            return None;
        }
        if self.rewind.broken() || self.need_key && self.playhead == Playhead::Live {
            return Some(self.ask_at);
        }
        let at = match self.rewind.half_since_key()? {
            true => self.ask_at,
            false => (self.rewind.stale_from()? + KEY_EVERY + KEY_LATE).max(self.ask_at),
        };
        (self.rewind.newest()? >= at).then_some(at)
    }

    /// Whether to ask for a keyframe now; if so, the next ask waits. A
    /// request answered is no reason to ask sooner: a decoder that fails
    /// each keyframe would ask at the frame rate.
    fn ask(&mut self, now: Instant) -> bool {
        if self.playhead == Playhead::Live {
            self.need_key |= self.failed.swap(false, Ordering::Relaxed);
        }
        let due = self.asks_at().is_some_and(|at| now >= at);
        if due {
            self.ask_at = now + KEY_RETRY;
        }
        due
    }
}

impl Renumber {
    /// The number the client plays packet `frame` by, given at `now`. The
    /// first after a pause or a seek follows the last given by the time
    /// between them, so the stream keeps its delay.
    fn number(&mut self, frame: u32, now: Instant) -> u32 {
        if std::mem::take(&mut self.fresh)
            && let Some((last, at)) = self.last
        {
            let gone = now.saturating_duration_since(at).as_millis() + SOUND_FRAME.as_millis() / 2;
            let ahead = (gone / SOUND_FRAME.as_millis()).max(1) as u32;
            self.shift = last.wrapping_add(ahead).wrapping_sub(frame);
        }
        let number = frame.wrapping_add(self.shift);
        self.last = Some((number, now));
        number
    }
}

/// The next thing the encoder sends; never while none runs.
pub async fn captured(encoder: &mut Option<Encoder>) -> Captured {
    match encoder {
        Some(encoder) => encoder.frames.next().await,
        None => std::future::pending().await,
    }
}

/// A socket on any local address of `peer`'s family.
pub async fn any_socket(peer: SocketAddr) -> io::Result<UdpSocket> {
    let any: IpAddr = if peer.is_ipv4() {
        Ipv4Addr::UNSPECIFIED.into()
    } else {
        Ipv6Addr::UNSPECIFIED.into()
    };
    UdpSocket::bind((any, 0)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);
    const S: Duration = Duration::from_secs(1);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn frame(keyframe: bool, data: &[u8]) -> VideoFrame {
        VideoFrame {
            codec: Codec::H264,
            keyframe,
            data: data.to_vec(),
        }
    }

    /// Keeps `frame` as if it came whole at `now`, and plays what is due:
    /// whether the watch asks for a keyframe.
    fn came(w: &mut Watch, frame: VideoFrame, gap: bool, now: Instant) -> bool {
        w.rewind.push(frame, gap, now);
        w.play(now, &mut Vec::new());
        w.ask(now)
    }

    #[test]
    fn a_watcher_drops_frames_until_a_keyframe_and_asks_at_most_every_250_ms() {
        let t = Instant::now();
        let mut w = Watch::new(&plane_tests::Accepting, UserId([2; 32]), &Arc::default(), t);
        assert!(came(&mut w, frame(false, b"p"), false, t), "asks at once");
        assert!(!came(&mut w, frame(false, b"p"), false, t + 125 * MS));
        assert!(
            came(&mut w, frame(false, b"p"), false, t + 250 * MS),
            "again"
        );
        assert!(!came(&mut w, frame(true, b"i"), false, t + 260 * MS));
        assert!(!came(&mut w, frame(false, b"p"), false, t + 270 * MS));
        assert!(
            !came(&mut w, frame(false, b"p"), true, t + 280 * MS),
            "a gap"
        );
        assert!(
            came(&mut w, frame(false, b"p"), false, t + 500 * MS),
            "waited"
        );
        for n in 0..10 {
            let failed = came(&mut w, frame(true, b"bad"), false, t + (510 + n) * MS);
            assert!(!failed, "a keyframe that fails asks no sooner");
        }
        assert!(w.need_key);
        assert!(w.ask(t + 750 * MS));
    }

    /// Each frame a decoder took, and whether it showed.
    type Took = Arc<std::sync::Mutex<Vec<(Vec<u8>, bool)>>>;

    /// Notes each frame its decoder takes, and whether it shows, and keeps
    /// the decoder's way to say a frame failed.
    struct Noted {
        frames: Took,
        failed: Arc<std::sync::Mutex<Option<crate::video::Failed>>>,
        /// While some, the decoder has no room for a frame to skim, and
        /// counts each it refused.
        busy: Arc<std::sync::Mutex<Option<usize>>>,
        rewinds: Option<usize>,
    }

    /// What a phone and the desktop keep.
    const PHONE: usize = 16 << 20;
    const DESKTOP: usize = 64 << 20;

    impl Default for Noted {
        fn default() -> Self {
            Self {
                frames: Took::default(),
                failed: Arc::default(),
                busy: Arc::default(),
                rewinds: Some(PHONE),
            }
        }
    }

    impl Noted {
        /// What the decoder took since the last call, and whether each
        /// showed.
        fn took(&self) -> Vec<(Vec<u8>, bool)> {
            std::mem::take(&mut *self.frames.lock().unwrap())
        }

        fn shown(&self) -> Vec<Vec<u8>> {
            let took = self.took().into_iter();
            took.filter_map(|(data, shown)| shown.then_some(data))
                .collect()
        }

        fn fail(&self) {
            (self.failed.lock().unwrap().as_ref().unwrap())();
        }
    }

    impl Video for Noted {
        fn watch(&self, _: UserId, failed: crate::video::Failed) -> Box<dyn Decoding> {
            struct Takes(Took, Arc<std::sync::Mutex<Option<usize>>>);
            impl Decoding for Takes {
                fn decode(&mut self, frame: VideoFrame) {
                    self.0.lock().unwrap().push((frame.data, true));
                }

                fn skim(&mut self, frame: VideoFrame) -> bool {
                    if let Some(refused) = self.1.lock().unwrap().as_mut() {
                        *refused += 1;
                        return false;
                    }
                    self.0.lock().unwrap().push((frame.data, false));
                    true
                }
            }
            *self.failed.lock().unwrap() = Some(failed);
            Box::new(Takes(self.frames.clone(), self.busy.clone()))
        }

        fn rewinds(&self) -> Option<usize> {
            self.rewinds
        }
    }

    /// A decoder that failed on a thread of its own, or a screen that
    /// came new, takes no frame until the keyframe it needs.
    #[test]
    fn a_watcher_whose_decoder_failed_gives_it_only_a_keyframe() {
        let t = Instant::now();
        let video = Noted::default();
        let mut w = Watch::new(&video, UserId([2; 32]), &Arc::default(), t);
        came(&mut w, frame(true, b"i"), false, t);
        came(&mut w, frame(false, b"p"), false, t);
        video.fail();
        came(&mut w, frame(false, b"p2"), false, t + MS);
        came(&mut w, frame(true, b"i2"), false, t + 2 * MS);
        assert_eq!(video.shown(), [&b"i"[..], b"p", b"i2"]);
    }

    /// Frame `n` of a share that sends 10 a second, a keyframe each 10 s.
    fn nth(n: u64) -> VideoFrame {
        frame(n.is_multiple_of(100), &n.to_be_bytes())
    }

    /// The numbers of frames the decoder took, and whether each showed.
    fn numbers(took: Vec<(Vec<u8>, bool)>) -> Vec<(u64, bool)> {
        let number = |d: Vec<u8>| u64::from_be_bytes(d.try_into().unwrap());
        took.into_iter().map(|(d, s)| (number(d), s)).collect()
    }

    /// A watch of `secs` of frames from `t`, live, and what its decoder
    /// took.
    fn watched(t: Instant, secs: u64) -> (Watch, Noted) {
        let video = Noted::default();
        let mut w = Watch::new(&video, UserId([2; 32]), &Arc::default(), t);
        for n in 0..secs * 10 {
            came(&mut w, nth(n), false, t + ms(n * 100));
        }
        video.took();
        (w, video)
    }

    /// Plays what is due at `now`, as the plane does while the watch says
    /// it has more.
    fn settle(w: &mut Watch, now: Instant) {
        for _ in 0..1000 {
            if w.more_at.is_none_or(|at| at > now) {
                return;
            }
            w.play(now, &mut Vec::new());
        }
        panic!("it never settled");
    }

    #[test]
    fn a_step_back_decodes_from_the_keyframe_before_its_place_and_shows_only_that() {
        let t = Instant::now();
        let (mut w, video) = watched(t, 25);
        let now = t + 25_050 * MS;
        w.transport(Transport::Back, now, &mut Vec::new());
        settle(&mut w, now);
        assert_eq!(
            w.playback(now),
            Playback::Behind {
                seconds: 10,
                paused: false
            }
        );
        // The place is 15.05 s in: frame 150, after the keyframe at 10 s.
        let skimmed: Vec<_> = (100..150).map(|n| (n, false)).collect();
        assert_eq!(numbers(video.took()), [skimmed, vec![(150, true)]].concat());
        // It plays on at the frames' own pace.
        assert_eq!(w.due(), Some(t + 25_100 * MS));
        w.play(now + 120 * MS, &mut Vec::new());
        assert_eq!(numbers(video.took()), [(151, true)]);
    }

    #[test]
    fn a_busy_decoder_gets_the_frames_due_again_after_a_wait_while_the_sound_plays() {
        let t = Instant::now();
        let (mut w, video) = watched(t, 25);
        let now = t + 25 * S;
        for n in 0..2 {
            w.rewind
                .hear(n, vec![n as u8], t + 15 * S + ms(u64::from(n) * 2));
        }
        *video.busy.lock().unwrap() = Some(0);
        let mut heard = Vec::new();
        w.transport(Transport::Back, now, &mut heard);
        assert_eq!(*video.busy.lock().unwrap(), Some(1));
        assert_eq!(w.due(), Some(now + 2 * MS), "the next sound");
        heard.clear();
        w.play(now + 2 * MS, &mut heard);
        assert_eq!(heard.len(), 1, "the sound due plays");
        assert_eq!(*video.busy.lock().unwrap(), Some(1), "the decoder waits");
        assert_eq!(w.due(), Some(now + BUSY));
        *video.busy.lock().unwrap() = None;
        w.play(now + BUSY, &mut heard);
        settle(&mut w, now + BUSY);
        assert_eq!(numbers(video.took()).last(), Some(&(150, true)));
    }

    #[test]
    fn a_step_on_decodes_from_the_newest_keyframe_on_its_way() {
        let t = Instant::now();
        let (mut w, video) = watched(t, 60);
        let now = t + 60 * S;
        for _ in 0..4 {
            w.transport(Transport::Back, now, &mut Vec::new());
        }
        settle(&mut w, now);
        let took = numbers(video.took());
        assert_eq!(took.last(), Some(&(200, true)), "the keyframe 20 s in");
        w.play(now + 5 * S, &mut Vec::new());
        settle(&mut w, now + 5 * S);
        assert_eq!(numbers(video.took()).last(), Some(&(250, true)));
        w.transport(Transport::Forward, now + 5 * S, &mut Vec::new());
        settle(&mut w, now + 5 * S);
        let skimmed: Vec<_> = (300..350).map(|n| (n, false)).collect();
        assert_eq!(numbers(video.took()), [skimmed, vec![(350, true)]].concat());
    }

    #[test]
    fn past_the_newest_frame_a_step_on_goes_live_and_shows_the_newest() {
        let t = Instant::now();
        let (mut w, video) = watched(t, 30);
        let now = t + 30 * S;
        w.transport(Transport::Back, now, &mut Vec::new());
        settle(&mut w, now);
        video.took();
        w.transport(Transport::Forward, now, &mut Vec::new());
        settle(&mut w, now);
        assert_eq!(w.playhead, Playhead::Live);
        assert_eq!(numbers(video.took()).last(), Some(&(299, true)));
        came(&mut w, nth(300), false, now + 50 * MS);
        assert_eq!(numbers(video.took()), [(300, true)], "as it comes again");
    }

    #[test]
    fn a_pause_holds_the_picture_and_the_sound_and_play_goes_on_from_there() {
        let t = Instant::now();
        let (mut w, video) = watched(t, 20);
        let mut heard = Vec::new();
        let hear = |w: &mut Watch, frame: u32, at: Instant, heard: &mut Vec<SoundPacket>| {
            w.rewind.hear(frame, vec![frame as u8], at);
            w.play(at, heard);
        };
        let start = t + 20 * S;
        hear(&mut w, 1000, start, &mut heard);
        assert_eq!(heard.iter().map(|h| h.frame).collect::<Vec<_>>(), [1000]);
        heard.clear();
        w.transport(Transport::Pause, start + 10 * MS, &mut heard);
        for n in 1..=150 {
            let at = start + ms(n * 20);
            hear(&mut w, 1000 + n as u32, at, &mut heard);
            if n % 5 == 0 {
                came(&mut w, nth(200 + n / 5), false, at);
            }
        }
        assert_eq!(heard, [], "no sound while paused");
        assert_eq!(video.shown(), Vec::<Vec<u8>>::new(), "no new picture");
        let later = start + 3 * S;
        assert_eq!(
            w.playback(later),
            Playback::Behind {
                seconds: 3,
                paused: true
            }
        );
        w.transport(Transport::Play, later, &mut heard);
        assert_eq!(
            w.playback(later),
            Playback::Behind {
                seconds: 3,
                paused: false
            }
        );
        w.play(later + 100 * MS, &mut heard);
        // What came after the pause plays 2.99 s later, numbered on in
        // time from the last packet that played, 3.1 s before.
        let numbered: Vec<_> = heard.iter().map(|h| h.frame).collect();
        assert_eq!(numbered, (1155..1160).collect::<Vec<_>>());
        assert_eq!(heard[0].packet, [1001u32 as u8]);
        assert_eq!(numbers(video.took()), [(201, true)]);
    }

    /// A held picture moves to where the user seeks and stays held there,
    /// with no sound, until play goes on from it.
    #[test]
    fn a_seek_while_paused_shows_the_new_place_and_stays_paused() {
        let t = Instant::now();
        let (mut w, video) = watched(t, 25);
        let now = t + 25_050 * MS;
        w.rewind.hear(7, vec![7], t + 18_100 * MS);
        let mut heard = Vec::new();
        w.transport(Transport::Pause, now, &mut heard);
        w.transport(Transport::To(7), now, &mut heard);
        settle(&mut w, now);
        let behind = |paused| Playback::Behind { seconds: 7, paused };
        assert_eq!(w.playback(now), behind(true));
        // The place is 18.05 s in.
        assert_eq!(numbers(video.took()).last(), Some(&(180, true)));
        let later = now + 900 * MS;
        w.play(later, &mut heard);
        assert_eq!((video.took(), heard.len()), (vec![], 0), "held");
        w.transport(Transport::Play, now, &mut heard);
        assert_eq!(w.playback(now), behind(false));
        w.play(now + 60 * MS, &mut heard);
        assert_eq!(numbers(video.took()), [(181, true)]);
        assert_eq!(heard.iter().map(|h| h.packet[0]).collect::<Vec<_>>(), [7]);
        w.transport(Transport::Pause, now, &mut heard);
        w.transport(Transport::To(0), now, &mut heard);
        assert_eq!(w.playback(now), Playback::Live, "plays");
    }

    /// Paused 75 s on a share that sends sound every 20 ms and frames 10 a
    /// second with a keyframe each `key_ms`, or one still picture: what
    /// the pause held is no longer kept, and play goes on from what is.
    fn a_long_pause_of(key_ms: Option<u64>) {
        let t = Instant::now();
        let video = Noted::default();
        let mut w = Watch::new(&video, UserId([2; 32]), &Arc::default(), t);
        let mut heard = Vec::new();
        for n in 0..95 * 50u64 {
            let at = t + ms(n * 20);
            w.rewind.hear(n as u32, vec![n as u8], at);
            w.play(at, &mut heard);
            if n == 20 * 50 {
                w.transport(Transport::Pause, at, &mut heard);
                heard.clear();
            }
            let still = n == 0 && key_ms.is_none();
            if n % 5 == 0 && (still || key_ms.is_some()) {
                let key = key_ms.is_some_and(|k| (n * 20).is_multiple_of(k)) || still;
                came(&mut w, frame(key, b"f"), false, at);
            }
        }
        assert_eq!(heard, [], "no sound while paused");
        let now = t + 95 * S;
        w.transport(Transport::Play, now, &mut heard);
        w.play(now + 100 * MS, &mut heard);
        assert!(!heard.is_empty(), "it plays on");
        assert!(
            matches!(w.playback(now), Playback::Behind { seconds, paused: false } if seconds <= 60),
            "{:?}",
            w.playback(now)
        );
    }

    #[test]
    fn a_pause_past_what_is_kept_plays_on_from_what_is() {
        a_long_pause_of(Some(10_000));
        a_long_pause_of(Some(10_100));
        a_long_pause_of(Some(12_000));
        a_long_pause_of(None);
    }

    #[test]
    fn live_sound_plays_as_it_comes_with_its_own_numbers() {
        let t = Instant::now();
        let (mut w, _) = watched(t, 1);
        let mut heard = Vec::new();
        for n in 0..3 {
            w.rewind.hear(70 + n, vec![], t + ms(u64::from(n) * 20));
            w.play(t + ms(u64::from(n) * 20), &mut heard);
        }
        let numbers: Vec<_> = heard.iter().map(|h| h.frame).collect();
        assert_eq!(numbers, [70, 71, 72]);
    }

    /// A watcher asks for a keyframe as a frame comes 12 s into the frames
    /// since its newest. A still picture costs none.
    #[test]
    fn a_watcher_asks_for_the_keyframe_a_sharer_is_late_with() {
        let t = Instant::now();
        let video = Noted::default();
        let mut w = Watch::new(&video, UserId([2; 32]), &Arc::default(), t);
        assert!(!came(&mut w, nth(0), false, t));
        assert_eq!(w.asks_at(), None, "a still picture");
        for n in 1..121 {
            let at = t + 5 * S + ms(n * 100);
            assert!(!came(&mut w, frame(false, b"p"), false, at));
        }
        assert!(came(&mut w, frame(false, b"p"), false, t + 17_100 * MS));
        assert!(!came(&mut w, nth(100), false, t + 17_200 * MS), "it came");
        assert_eq!(w.asks_at(), None);
        came(&mut w, frame(false, b"p"), false, t + 17_300 * MS);
        assert!(!came(&mut w, frame(false, b"p"), false, t + 29_200 * MS));
        assert!(came(&mut w, frame(false, b"p"), false, t + 29_300 * MS));
    }

    /// What a minute of a live watch did.
    struct LiveRun {
        /// Frames that came and were not shown as they came.
        unshown: u64,
        asks: u64,
        /// The most the frames and sound kept held after a frame played.
        most: usize,
        /// The frames the sharer sent, in bytes.
        sent: usize,
        /// Frames after which the watch read as 0 s behind.
        at_zero: u64,
        /// How far back it could go after each frame, in seconds.
        reach: Vec<u32>,
    }

    /// A minute of a live watch that keeps `cap` bytes, at 60 frames a
    /// second of `mbit` and sound each 20 ms, from a sharer that makes a
    /// keyframe nine frames large `answer` frames after an ask, and none
    /// unasked; the user steps back after frame `back`, if any.
    fn live_run(cap: usize, mbit: u64, answer: u64, back: Option<u64>) -> LiveRun {
        let t = Instant::now();
        let video = Noted {
            rewinds: Some(cap),
            ..Noted::default()
        };
        let mut w = Watch::new(&video, UserId([2; 32]), &Arc::default(), t);
        let per = (mbit * 1_000_000 / 8 / 60) as usize;
        let mut key_at = Some(0);
        let mut run = LiveRun {
            unshown: 0,
            asks: 0,
            most: 0,
            sent: 0,
            at_zero: 0,
            reach: Vec::new(),
        };
        for n in 0..60 * 60u64 {
            let at = t + Duration::from_micros(n * 1_000_000 / 60);
            if n % 3 == 0 {
                w.rewind.hear(n as u32, vec![0; 320], at);
            }
            let key = key_at.take_if(|k| n >= *k).is_some();
            let len = if key { per * 9 } else { per };
            run.sent += len;
            let f = VideoFrame {
                codec: Codec::H264,
                keyframe: key,
                data: vec![0; len],
            };
            if came(&mut w, f, false, at) {
                run.asks += 1;
                key_at.get_or_insert(n + answer);
            }
            run.unshown += u64::from(video.shown().is_empty());
            run.most = run.most.max(w.rewind.bytes());
            if back == Some(n) {
                w.transport(Transport::Back, at, &mut Vec::new());
            }
            let zero = Playback::Behind {
                seconds: 0,
                paused: false,
            };
            run.at_zero += u64::from(w.playback(at) == zero);
            run.reach.push(w.reach(at));
        }
        run
    }

    /// A watch keeps at most its cap to go back in, yet shows each frame
    /// live, also of a share whose frames between keyframes pass it: it
    /// asks for a keyframe as they reach half of it, and a keyframe late
    /// stops no live frame.
    #[test]
    fn a_live_watch_shows_every_frame_at_any_bitrate() {
        let rates = [(8, 6), (12, 6), (16, 6), (30, 6), (30, 300)];
        for (cap, (mbit, answer)) in [PHONE, DESKTOP]
            .into_iter()
            .flat_map(|cap| rates.map(|r| (cap, r)))
        {
            let run = live_run(cap, mbit, answer, None);
            eprintln!(
                "cap {cap}, {mbit} Mbit/s, keyframe {answer} frames after an ask: {} asks a minute, {} frames unshown, at most {:.1} MiB kept",
                run.asks,
                run.unshown,
                run.most as f64 / f64::from(1 << 20)
            );
            assert_eq!(run.unshown, 0, "{mbit} Mbit/s, answered after {answer}");
            // Answered at once, one ask each half of the cap, besides the
            // 12 s timer's. Unanswered, it asks again each `KEY_RETRY`.
            assert!(
                answer > 6 || run.asks <= (run.sent / (cap / 2)) as u64 + 6,
                "{} asks at {mbit} Mbit/s",
                run.asks
            );
            // What came since the last play, at most a keyframe, on top.
            assert!(run.most <= cap + mbit as usize * 1_000_000 / 8 / 60 * 10);
        }
    }

    /// At the 8 Mbit/s a 1080p60 share is given, the desktop's cap reaches
    /// back about a minute, and a phone's 8 to 17 s: up as time goes, and
    /// down as a trim lets go of the oldest.
    #[test]
    fn a_larger_cap_reaches_further_back() {
        let reach = |cap| live_run(cap, 8, 6, None).reach;
        assert!(reach(DESKTOP).ends_with(&[59]));
        let phone = reach(PHONE);
        let full = &phone[20 * 60..];
        assert!(full.iter().all(|r| (7..=17).contains(r)), "{full:?}");
        let (up, down) = (|p: &[u32]| p[1] == p[0] + 1, |p: &[u32]| p[1] < p[0]);
        assert!(full.windows(2).any(up) && full.windows(2).any(down));
    }

    /// A watch stepped back on a share whose frames since a late keyframe
    /// pass the cap loses all it kept; as the keyframe comes, it plays
    /// live again, and never reads as 0 s behind.
    #[test]
    fn a_watch_a_trim_moves_up_to_live_plays_live() {
        for mbit in [16, 30] {
            let run = live_run(PHONE, mbit, 600, Some(180));
            assert_eq!(run.at_zero, 0, "{mbit} Mbit/s");
        }
    }

    /// With no way for the user to move where it plays, a watch keeps
    /// nothing played, and asks for no keyframe to bound a seek.
    #[test]
    fn a_watch_with_no_way_back_keeps_only_what_it_has_yet_to_play() {
        let t = Instant::now();
        let video = Noted {
            rewinds: None,
            ..Noted::default()
        };
        let mut w = Watch::new(&video, UserId([2; 32]), &Arc::default(), t);
        let mut heard = Vec::new();
        // A sharer that makes no keyframe unasked.
        for n in 0..70 * 10 {
            let at = t + ms(n * 100);
            w.rewind.hear(n as u32, vec![n as u8], at);
            w.play(at, &mut heard);
            let f = if n == 0 { nth(0) } else { frame(false, b"p") };
            assert!(!came(&mut w, f, false, at), "no keyframe asked at {n}");
        }
        assert_eq!(heard.len(), 700, "the sound played");
        assert_eq!(video.shown().len(), 700, "the frames showed");
        assert_eq!(w.rewind.first(), w.rewind.end(), "no frame kept");
        assert_eq!(w.rewind.sound(w.sound_cursor - 1).map(|s| s.frame), None);
        let now = t + 70 * S;
        w.transport(Transport::Back, now, &mut heard);
        w.transport(Transport::Pause, now, &mut heard);
        assert_eq!((w.playback(now), w.reach(now)), (Playback::Live, 0));
    }

    /// A paused share, as a phone's camera in the background, sends no
    /// frame: no keyframe would come of an ask.
    #[test]
    fn a_watcher_asks_no_keyframe_while_no_frames_come() {
        let t = Instant::now();
        let video = Noted::default();
        let mut w = Watch::new(&video, UserId([2; 32]), &Arc::default(), t);
        came(&mut w, nth(0), false, t);
        for n in 1..100 {
            came(&mut w, frame(false, b"p"), false, t + ms(n * 100));
        }
        let asks = (100..400).filter(|n| w.give(t + ms(n * 100), &mut Vec::new()));
        assert_eq!(asks.count(), 0);
        assert_eq!(w.asks_at(), None, "no wake to ask");
        assert!(
            came(&mut w, frame(false, b"p"), false, t + 40 * S),
            "frames came again"
        );
    }

    /// The app shows the picture of `w` again, on a new decoder of `video`.
    fn shows(w: &mut Watch, video: &Noted, now: Instant) {
        let (failed, wake) = failed_signal(&Arc::default());
        w.show(video.watch(UserId([2; 32]), wake), failed, now);
    }

    /// A watch 10 s behind live whose picture goes off plays its sound on
    /// from the same place, and asks for no keyframe. The picture comes
    /// back live, with the first keyframe.
    #[test]
    fn a_watch_behind_live_keeps_its_place_in_the_sound_with_no_picture() {
        let t = Instant::now();
        let (mut w, video) = watched(t, 15);
        let mut heard = Vec::new();
        for n in 0..15 * 50 {
            w.rewind.hear(n, vec![], t + ms(u64::from(n) * 20));
        }
        let now = t + 15 * S;
        w.transport(Transport::Back, now, &mut heard);
        settle(&mut w, now);
        video.took();
        heard.clear();
        w.hide();
        for n in 1..=100 {
            assert!(!w.give(now + ms(n * 20), &mut heard), "asks for none");
        }
        assert_eq!(heard.len(), 100, "2 s of sound");
        assert_eq!(video.took(), [], "no picture");
        let behind = Playback::Behind {
            seconds: 10,
            paused: false,
        };
        let now = now + 2 * S;
        assert_eq!((w.playback(now), w.reach(now)), (behind, 0));

        shows(&mut w, &video, now);
        assert!(w.give(now, &mut heard), "asks at once");
        came(&mut w, frame(false, b"p"), true, now + 50 * MS);
        assert_eq!(video.took(), [], "nothing before the keyframe");
        came(&mut w, frame(true, b"i"), false, now + 100 * MS);
        assert_eq!(video.shown(), [b"i"]);
        assert_eq!(w.playback(now + 100 * MS), Playback::Live);
    }

    /// A paused watch stays paused and silent with no picture. It shows its
    /// place again, also once newer frames come, and plays on from what
    /// came since, not through the gap.
    #[test]
    fn a_paused_watch_shows_its_place_again_as_the_picture_comes_back() {
        let t = Instant::now();
        let (mut w, video) = watched(t, 15);
        let mut heard = Vec::new();
        let now = t + 15 * S;
        w.transport(Transport::Back, now, &mut heard);
        w.transport(Transport::Pause, now, &mut heard);
        settle(&mut w, now);
        video.took();
        w.hide();
        let now = now + 20 * S;
        w.rewind.hear(0, vec![], now);
        assert!(!w.give(now, &mut heard));
        assert_eq!((video.took().len(), heard.len()), (0, 0));

        shows(&mut w, &video, now);
        assert!(w.give(now, &mut heard), "asks for what comes next");
        // The keyframe comes before the decoder reached the place.
        assert!(w.more_at.is_some());
        came(&mut w, frame(true, b"i"), false, now + MS);
        settle(&mut w, now + MS);
        assert_eq!(video.shown(), [50u64.to_be_bytes()], "its place");
        let now = now + 5 * S;
        w.transport(Transport::Play, now, &mut heard);
        settle(&mut w, now);
        assert_eq!(video.shown(), [b"i"]);
        let behind = Playback::Behind {
            seconds: 5,
            paused: false,
        };
        assert_eq!(w.playback(now), behind);
    }

    /// Paused with no picture for longer than the rewind keeps its place:
    /// the picture comes back with the oldest one kept, still paused.
    #[test]
    fn a_paused_watch_whose_place_is_gone_shows_the_oldest_picture_kept() {
        for secs in [20, 54, 55, 65, 120, 600] {
            let t = Instant::now();
            let (mut w, video) = watched(t, 15);
            let mut heard = Vec::new();
            let now = t + 15 * S;
            w.transport(Transport::Back, now, &mut heard);
            w.transport(Transport::Pause, now, &mut heard);
            settle(&mut w, now);
            video.took();
            w.hide();
            for n in 1..=secs {
                w.give(now + n * S, &mut heard);
            }
            let now = now + secs * S;
            shows(&mut w, &video, now);
            w.give(now, &mut heard);
            settle(&mut w, now);
            assert_eq!(video.shown().len(), 1, "after {secs} s");
            assert!(matches!(
                w.playback(now),
                Playback::Behind { paused: true, .. }
            ));
            assert_eq!(heard, [], "silent");
        }
    }

    #[test]
    fn a_paused_decoder_that_fails_shows_its_place_again() {
        let t = Instant::now();
        let (mut w, video) = watched(t, 15);
        let now = t + 15 * S;
        w.transport(Transport::Back, now, &mut Vec::new());
        w.transport(Transport::Pause, now, &mut Vec::new());
        settle(&mut w, now);
        let place = numbers(video.took()).last().copied();
        assert_eq!(place, Some((50, true)));
        video.fail();
        w.play(now + 10 * MS, &mut Vec::new());
        settle(&mut w, now + 10 * MS);
        let again = numbers(video.took());
        assert_eq!(again.first(), Some(&(0, false)));
        assert_eq!(again.last(), Some(&(50, true)));
    }
}
