//! Screen sharing between two clients of one server, with a fake video
//! device: the lanes, the codec choice and the frames, on real sockets.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::gate::Gate;
use common::{TestServer, User, WAIT};
use howl_client::{
    Action, Captured, Codec, Codecs, Decoding, Delivery, Encoding, Failed, Feed, LayerFrame,
    Layout, Lens, Made, NoticeKind, Reach, ServerKey, ShareBitrate, ShareFps, ShareProblem,
    ShareQuality, ShareSource, Status, Stopped, UserId, Via, Video, VideoFrame,
};
use howl_proto::SHARE_GRACE;

/// What a fake device did.
#[derive(Default)]
struct Log {
    /// The codec of each encoder started.
    started: Vec<Codec>,
    /// The layout of each encoder started.
    layouts: Vec<Layout>,
    stopped: usize,
    keyframes_asked: usize,
    /// Each bitrate asked of a layer, oldest first.
    bitrates: Vec<(u8, u32)>,
    /// Each layer paused or not, oldest first.
    paused: Vec<(u8, bool)>,
    decoded: Vec<VideoFrame>,
    /// What the preview of this user's own share decoded.
    previewed: Vec<VideoFrame>,
    /// Set when `share` begins, before any delay.
    starting: bool,
    /// Each share goal the device was told to hold a capture for.
    goals: Vec<Option<ShareSource>>,
    /// Ends the capture held for the newest goal.
    end_hold: Option<Stopped>,
    /// How many times it was asked what it encodes.
    asked_encodes: usize,
    /// How many watches it was asked to decode.
    asked_watches: usize,
}

/// How a fake device behaves beyond its codecs.
#[derive(Clone, Copy, Default)]
struct Quirks {
    /// `share` blocks this long, as a capture that is slow to start.
    start_delay: Duration,
    /// `share` fails with this.
    refuse: Option<ShareProblem>,
    /// After this many frames, the capture ends with the problem.
    end_after: Option<(u32, ShareProblem)>,
    /// Frames still come this long after the encoder is dropped, marked.
    late: Duration,
    /// A frame comes only as a keyframe asked for, as from a still window.
    still: bool,
    /// Every frame fails to decode, on a thread of the decoder's own as
    /// on a hardware decoder.
    bad_decoder: bool,
    /// How many layers it encodes at most; 0 is 1.
    layers: usize,
    /// The first `encodes` takes this long, as a device that starts an
    /// encoder of each codec to learn which it has.
    probe: Duration,
    /// The first `encodes` finds none, as a device whose hardware is
    /// busy for a moment.
    none_at_first: bool,
    /// The first `encodes` panics, as the code of a vendor's driver may.
    encodes_panics: bool,
    /// The first this many `watch`es panic.
    watches_panic: usize,
}

/// Encodes made-up frames at the layout's frame rate, in each of its
/// layers that is not paused: a keyframe of 20,000 bytes first and when
/// asked, else 3,000 bytes; each starts with its number in its layer, then
/// 1 if it came after its encoder was dropped, then its layer.
#[derive(Clone)]
struct FakeVideo {
    encodes: Codecs,
    decodes: Codecs,
    quirks: Quirks,
    log: Arc<Mutex<Log>>,
}

impl FakeVideo {
    fn new(encodes: &[Codec], decodes: &[Codec]) -> Self {
        Self {
            encodes: encodes.iter().copied().collect(),
            decodes: decodes.iter().copied().collect(),
            quirks: Quirks::default(),
            log: Arc::default(),
        }
    }

    fn with(self, quirks: Quirks) -> Self {
        Self { quirks, ..self }
    }

    fn log<T>(&self, read: impl FnOnce(&Log) -> T) -> T {
        read(&self.log.lock().unwrap())
    }

    /// Waits until the encoder of a share that no one watches has run for
    /// its picture, and forgets that run: the log tells of those for a
    /// watcher.
    fn forget_picture(&self) {
        until("the run for a picture", || self.log(|l| l.stopped == 1));
        let mut log = self.log.lock().unwrap();
        log.started.clear();
        log.layouts.clear();
        log.paused.clear();
        log.bitrates.clear();
        log.stopped = 0;
    }
}

fn made(n: u32, keyframe: bool, late: bool) -> Vec<u8> {
    made_in(0, n, keyframe, late)
}

fn made_in(layer: u8, n: u32, keyframe: bool, late: bool) -> Vec<u8> {
    let len = if keyframe { 20_000 } else { 3_000 };
    let mut data: Vec<u8> = (0..len).map(|i| (i as u32 ^ n) as u8).collect();
    data[..4].copy_from_slice(&n.to_be_bytes());
    data[4] = u8::from(late);
    data[5] = layer;
    data
}

/// The layer a made-up frame belongs to.
fn layer_of(frame: &VideoFrame) -> u8 {
    frame.data[5]
}

struct FakeEncoder {
    stopped_at: Arc<Mutex<Option<Instant>>>,
    keys: Arc<[AtomicBool; 3]>,
    paused: Arc<[AtomicBool; 3]>,
    log: Arc<Mutex<Log>>,
}

impl Encoding for FakeEncoder {
    fn keyframe(&self, layer: u8) {
        self.keys[usize::from(layer)].store(true, Ordering::Relaxed);
        self.log.lock().unwrap().keyframes_asked += 1;
    }

    fn bitrate(&self, layer: u8, bps: u32) {
        self.log.lock().unwrap().bitrates.push((layer, bps));
    }

    fn pause(&self, layer: u8, paused: bool) {
        self.paused[usize::from(layer)].store(paused, Ordering::Relaxed);
        self.log.lock().unwrap().paused.push((layer, paused));
    }
}

impl Drop for FakeEncoder {
    fn drop(&mut self) {
        *self.stopped_at.lock().unwrap() = Some(Instant::now());
        self.log.lock().unwrap().stopped += 1;
    }
}

struct FakeDecoder {
    log: Arc<Mutex<Log>>,
    /// Set when every frame fails.
    fails: Option<Arc<Failed>>,
}

impl Decoding for FakeDecoder {
    fn decode(&mut self, frame: VideoFrame) {
        self.log.lock().unwrap().decoded.push(frame);
        if let Some(failed) = self.fails.clone() {
            std::thread::spawn(move || failed());
        }
    }

    fn skim(&mut self, frame: VideoFrame) -> bool {
        self.decode(frame);
        true
    }
}

impl Video for FakeVideo {
    fn encodes(&self) -> Codecs {
        let mut log = self.log.lock().unwrap();
        log.asked_encodes += 1;
        let first = log.asked_encodes == 1;
        drop(log);
        if first {
            std::thread::sleep(self.quirks.probe);
            assert!(!self.quirks.encodes_panics, "the fake encoder's own panic");
        }
        match first && self.quirks.none_at_first {
            true => Codecs::default(),
            false => self.encodes,
        }
    }

    fn decodes(&self) -> Codecs {
        self.decodes
    }

    fn layers(&self) -> usize {
        self.quirks.layers.max(1)
    }

    fn most_fps(&self) -> u32 {
        120
    }

    fn share(
        &self,
        _: &ShareSource,
        layout: &Layout,
        codec: Codec,
        mut out: Captured,
    ) -> Result<Box<dyn Encoding>, ShareProblem> {
        self.log.lock().unwrap().starting = true;
        std::thread::sleep(self.quirks.start_delay);
        if let Some(problem) = self.quirks.refuse {
            return Err(problem);
        }
        let mut log = self.log.lock().unwrap();
        log.started.push(codec);
        log.layouts.push(layout.clone());
        drop(log);
        // Each box shrinks a 2560 x 1440 source; a smaller one is left
        // out, as a device leaves it out.
        let mut sizes: Vec<(u32, u32)> = Vec::new();
        for b in layout.boxes.iter().take(self.layers()) {
            let size = b.map_or((2560, 1440), |(w, h)| (w.min(2560), h.min(1440)));
            if sizes.last().is_none_or(|s| size.0 < s.0) {
                sizes.push(size);
            }
        }
        let stopped_at = Arc::new(Mutex::new(None::<Instant>));
        let keys = Arc::new([true; 3].map(AtomicBool::new));
        let paused = Arc::new([false; 3].map(AtomicBool::new));
        let (stopped, keyed, held, quirks) = (
            stopped_at.clone(),
            keys.clone(),
            paused.clone(),
            self.quirks,
        );
        let every = Duration::from_secs(1) / layout.fps;
        std::thread::spawn(move || {
            let mut numbers = [0u32; 3];
            for n in 0u32.. {
                let stop = *stopped.lock().unwrap();
                if stop.is_some_and(|at| at.elapsed() >= quirks.late) {
                    return;
                }
                if let Some((after, problem)) = quirks.end_after
                    && n == after
                {
                    return out(Err(problem));
                }
                for (layer, &size) in sizes.iter().enumerate() {
                    if held[layer].load(Ordering::Relaxed) {
                        continue;
                    }
                    let keyframe = keyed[layer].swap(false, Ordering::Relaxed);
                    if keyframe || !quirks.still {
                        let number = numbers[layer];
                        numbers[layer] += 1;
                        let data = made_in(layer as u8, number, keyframe, stop.is_some());
                        out(Ok(Made::Frame(LayerFrame {
                            layer: layer as u8,
                            size,
                            frame: VideoFrame {
                                codec,
                                keyframe,
                                data,
                            },
                        })));
                    }
                }
                std::thread::sleep(every);
            }
        });
        let log = self.log.clone();
        Ok(Box::new(FakeEncoder {
            stopped_at,
            keys,
            paused,
            log,
        }))
    }

    fn hold(&self, goal: Option<&ShareSource>, stopped: Stopped) {
        let mut log = self.log.lock().unwrap();
        log.goals.push(goal.cloned());
        log.end_hold = Some(stopped);
    }

    fn watch(&self, _: UserId, failed: Failed) -> Box<dyn Decoding> {
        let mut log = self.log.lock().unwrap();
        log.asked_watches += 1;
        let panics = log.asked_watches <= self.quirks.watches_panic;
        drop(log);
        assert!(!panics, "the fake decoder's own panic");
        Box::new(FakeDecoder {
            log: self.log.clone(),
            fails: self.quirks.bad_decoder.then(|| Arc::new(failed)),
        })
    }

    fn preview(&self, _: Failed) -> Box<dyn Decoding> {
        struct Previews(Arc<Mutex<Log>>);
        impl Decoding for Previews {
            fn decode(&mut self, frame: VideoFrame) {
                self.0.lock().unwrap().previewed.push(frame);
            }

            fn skim(&mut self, _: VideoFrame) -> bool {
                unreachable!("a preview shows each frame")
            }
        }
        Box::new(Previews(self.log.clone()))
    }
}

const WINDOW: ShareSource = ShareSource::Window(7);

/// Ann and Bob on one server, each with a fake device, Bob seeing Ann.
struct Two {
    _server: TestServer,
    _dirs: [tempfile::TempDir; 2],
    key: ServerKey,
    ann: User,
    bob: User,
    ann_id: UserId,
}

fn two(ann_video: &FakeVideo, bob_video: &FakeVideo) -> Two {
    let server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let mut ann = User::start_with(dirs[0].path(), "Ann", &[&server], ann_video.clone());
    let mut bob = User::start_with(dirs[1].path(), "Bob", &[&server], bob_video.clone());
    let ann_id = ann.me();
    for user in [&ann, &bob] {
        user.act(Action::Connect(key));
    }
    ann.until("Ann online", |u| u.online(key));
    bob.until("Bob sees Ann", |u| u.member(key, ann_id).is_some());
    Two {
        _server: server,
        _dirs: dirs,
        key,
        ann,
        bob,
        ann_id,
    }
}

impl Two {
    /// Ann shares, and Bob sees it.
    fn share(&mut self) {
        let (key, ann_id) = (self.key, self.ann_id);
        self.ann.share(key, WINDOW);
        self.bob.until("Ann shares", |u| {
            u.member(key, ann_id).is_some_and(|m| m.sharing.is_some())
        });
    }

    /// Ann shares, and Bob watches once he sees it.
    fn share_and_watch(&mut self) {
        self.share();
        self.bob.watch(self.key, self.ann_id);
    }

    /// As `share_and_watch`, once `ann_video` has run for the picture.
    fn share_and_watch_after_picture(&mut self, ann_video: &FakeVideo) {
        self.share();
        ann_video.forget_picture();
        self.bob.watch(self.key, self.ann_id);
    }
}

fn until(what: &str, holds: impl Fn() -> bool) {
    howl_client::harness::until(what, WAIT, holds);
}

#[test]
fn a_watcher_gets_whole_frames_straight_from_the_sharer_in_a_codec_both_have() {
    let server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let ann_video = FakeVideo::new(&[Codec::H264, Codec::H265], &Codec::BEST_FIRST);
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut ann = User::start_with(dir_a.path(), "Ann", &[&server], ann_video.clone());
    let mut bob = User::start_with(dir_b.path(), "Bob", &[&server], bob_video.clone());
    let ann_id = ann.me();
    for user in [&ann, &bob] {
        user.act(Action::Connect(key));
    }
    ann.until("Ann online", |u| u.online(key));
    bob.until("Bob sees Ann", |u| u.member(key, ann_id).is_some());

    ann.share(key, WINDOW);
    bob.until("Ann shares", |u| {
        u.member(key, ann_id).is_some_and(|m| m.sharing.is_some())
    });
    ann_video.forget_picture();

    bob.watch(key, ann_id);
    bob.until("Bob watches", |u| {
        u.room(key).unwrap().watching
            == Some(Feed {
                sharer: ann_id,
                ready: true,
            })
    });
    until("60 frames", || bob_video.log(|l| l.decoded.len() >= 60));
    assert_eq!(
        ann_video.log(|l| l.started.clone()),
        [Codec::H264],
        "Bob decodes only H.264"
    );
    bob_video.log(|l| {
        assert!(l.decoded[0].keyframe, "a watcher starts on a keyframe");
        let numbers: Vec<u32> = (l.decoded.iter())
            .map(|f| u32::from_be_bytes(f.data[..4].try_into().unwrap()))
            .collect();
        for f in &l.decoded {
            assert_eq!(f.codec, Codec::H264);
            let n = u32::from_be_bytes(f.data[..4].try_into().unwrap());
            assert_eq!(f.data, made(n, f.keyframe, false));
        }
        assert!(
            numbers.windows(2).all(|w| w[1] > w[0]),
            "in order: {numbers:?}"
        );
    });

    bob.act(Action::Watch {
        server: key,
        share: None,
    });
    until("Ann's encoder stops with no watcher", || {
        ann_video.log(|l| l.stopped == 1)
    });
    ann.act(Action::StopShare(key));
    bob.until("Ann no longer shares", |u| {
        u.member(key, ann_id).is_some_and(|m| m.sharing.is_none())
    });
}

/// The sharer sees their own share as it goes out, before anyone watches:
/// the preview runs the encoder, decodes its frames from a keyframe on,
/// and goes on beside a watcher. Without it and with no watcher, the
/// encoder stops.
#[test]
fn a_sharer_previews_their_share_with_or_without_watchers() {
    let ann_video = FakeVideo::new(&[Codec::H264, Codec::H265], &[Codec::H264]);
    let bob_video = FakeVideo::new(&[], &Codec::BEST_FIRST);
    let mut t = two(&ann_video, &bob_video);
    let (key, ann_id) = (t.key, t.ann_id);
    t.ann.act(Action::Preview(true));
    t.ann.share(key, WINDOW);
    t.ann
        .until("Ann previews", |u| u.room(key).unwrap().previewing);
    until("previewed frames", || {
        ann_video.log(|l| l.previewed.len() >= 10)
    });
    ann_video.log(|l| {
        assert!(l.previewed[0].keyframe, "starts on a keyframe");
        assert_eq!(l.started, [Codec::H264], "a codec this device decodes");
    });

    t.bob.until("Ann shares", |u| {
        u.member(key, ann_id).is_some_and(|m| m.sharing.is_some())
    });
    t.bob.watch(key, ann_id);
    until("Bob's frames", || bob_video.log(|l| l.decoded.len() >= 10));
    let now = ann_video.log(|l| l.previewed.len());
    until("the preview goes on", || {
        ann_video.log(|l| l.previewed.len() >= now + 10)
    });
    assert_eq!(
        ann_video.log(|l| l.started.len()),
        1,
        "one encoder for both"
    );

    t.ann.act(Action::Preview(false));
    t.ann.until("Ann no longer previews", |u| {
        !u.room(key).unwrap().previewing
    });
    t.bob.act(Action::Watch {
        server: key,
        share: None,
    });
    until("the encoder stops", || ann_video.log(|l| l.stopped == 1));
}

/// The sharer sees who watches. A new quality during the share starts the
/// encoder again at that size, its first frame a keyframe, and the watch
/// goes on.
#[test]
fn the_sharer_sees_its_watchers_and_a_new_quality_restarts_the_encoder() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]);
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut t = two(&ann_video, &bob_video);
    let (key, bob_id) = (t.key, t.bob.me());
    t.share_and_watch_after_picture(&ann_video);
    t.ann.until("Bob listed as a watcher", |u| {
        u.room(key).unwrap().watchers == [bob_id]
    });
    until("frames", || bob_video.log(|l| l.decoded.len() >= 10));

    t.ann.act(Action::ShareQuality(ShareQuality::P720));
    until("a second encoder", || {
        ann_video.log(|l| l.layouts.len() == 2)
    });
    assert_eq!(
        ann_video.log(|l| l.layouts.iter().map(|l| l.boxes[0]).collect::<Vec<_>>()),
        [ShareQuality::P1080.largest(), ShareQuality::P720.largest()]
    );
    let now = bob_video.log(|l| l.decoded.len());
    until("frames at the new size", || {
        bob_video.log(|l| l.decoded.len() >= now + 10)
    });
    bob_video.log(|l| {
        let keys = l.decoded.iter().filter(|f| f.keyframe).count();
        assert!(keys >= 2, "the new encoder starts on a keyframe");
    });
    let room = t.ann.room(key).unwrap();
    assert_eq!(room.watchers, [bob_id], "the watch went on");

    t.bob.act(Action::Watch {
        server: key,
        share: None,
    });
    t.ann.until("no one watches", |u| {
        u.room(key).unwrap().watchers.is_empty()
    });
}

/// A device may take seconds to start a capture; the link's voice, pings
/// and chat go on meanwhile.
#[test]
fn a_capture_slow_to_start_holds_up_nothing_else_on_the_link() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]).with(Quirks {
        start_delay: Duration::from_secs(3),
        ..Quirks::default()
    });
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut t = two(&ann_video, &bob_video);
    t.share_and_watch();
    until("Ann's capture starting", || ann_video.log(|l| l.starting));
    let said = Instant::now();
    drop(
        t.ann
            .client
            .say(t.key, howl_client::ChannelId(1), "hi".into(), None, None),
    );
    let key = t.key;
    t.ann.until("the server has it", |u| {
        u.said(key) == [("hi".to_owned(), Delivery::Sent)]
    });
    assert!(
        said.elapsed() < Duration::from_secs(1),
        "{:?}",
        said.elapsed()
    );
}

/// The first share learns what the device encodes, which takes a while,
/// on a thread of its own: the client collects the mic's voice on time
/// meanwhile.
#[test]
fn a_first_share_holds_up_no_voice() {
    let probe = Duration::from_millis(600);
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]).with(Quirks {
        probe,
        ..Quirks::default()
    });
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut t = two(&ann_video, &bob_video);
    t.ann.media.0.lock().unwrap().longest_wait = Duration::ZERO;
    t.share_and_watch();
    let key = t.key;
    t.bob.until("Bob watches Ann", |u| {
        u.room(key).unwrap().watching.is_some()
    });
    let waited = t.ann.media.device(|d| d.longest_wait);
    assert!(waited < probe / 2, "{waited:?} between two collects");
}

/// A device that finds no encoder as a share begins publishes no share:
/// the sharer is told it cannot share, and may try again.
#[test]
fn a_share_the_device_cannot_encode_is_never_published() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]).with(Quirks {
        none_at_first: true,
        ..Quirks::default()
    });
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut t = two(&ann_video, &bob_video);
    let (key, ann_id) = (t.key, t.ann_id);
    t.ann.share(key, WINDOW);
    t.ann.until("Ann is told", |u| {
        u.room(key).unwrap().share_problem == Some(ShareProblem::Unsupported)
    });
    assert_eq!(t.ann.room(key).unwrap().share, None, "the share ended");
    t.bob.stays("no share", Duration::from_millis(300), |u| {
        u.member(key, ann_id).is_some_and(|m| m.sharing.is_none())
    });
    t.share_and_watch();
    t.bob.until("Bob watches Ann", |u| {
        u.room(key).unwrap().watching.is_some()
    });
}

/// A device that panics as it is asked what it encodes ends that share as
/// one that finds no encoder does, and the next one runs.
#[test]
fn a_panic_as_a_share_begins_ends_that_share_alone() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]).with(Quirks {
        encodes_panics: true,
        ..Quirks::default()
    });
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut t = two(&ann_video, &bob_video);
    let key = t.key;
    t.ann.share(key, WINDOW);
    t.ann.until("Ann is told", |u| {
        u.room(key).unwrap().share_problem == Some(ShareProblem::Unsupported)
    });
    t.share_and_watch();
}

/// A panic on a link's task drops the link, which comes back as any other.
/// One that comes again after each login, here of the decoder of a watch
/// that resumes, waits longer each time.
#[test]
fn a_link_that_panics_drops_and_comes_back() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]);
    let bob_video = FakeVideo::new(&[], &[Codec::H264]).with(Quirks {
        watches_panic: 2,
        ..Quirks::default()
    });
    let mut t = two(&ann_video, &bob_video);
    let (key, ann_id) = (t.key, t.ann_id);
    t.share();
    t.bob.watch(key, ann_id);
    for tries in 1..=2 {
        t.bob.until("the drop shows", |u| {
            matches!(u.status(key), Some(Status::Retrying { attempt, .. }) if *attempt == tries)
        });
    }
    t.bob.until("Bob is back and watches", |u| {
        u.online(key) && u.room(key).unwrap().watching.is_some()
    });
    until("a frame", || bob_video.log(|l| !l.decoded.is_empty()));
}

/// A capture may go on for a while after its encoder is dropped; none of
/// what it makes then reaches a watcher.
#[test]
fn frames_an_encoder_makes_after_it_is_dropped_reach_no_one() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]).with(Quirks {
        late: Duration::from_millis(500),
        ..Quirks::default()
    });
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut t = two(&ann_video, &bob_video);
    t.share_and_watch_after_picture(&ann_video);
    until("frames", || bob_video.log(|l| l.decoded.len() >= 10));
    t.ann.share(t.key, ShareSource::Window(8));
    until("a second encoder", || {
        ann_video.log(|l| l.started.len() == 2)
    });
    let now = bob_video.log(|l| l.decoded.len());
    until("frames of the new window", || {
        bob_video.log(|l| l.decoded.len() >= now + 40)
    });
    t.ann.act(Action::StopShare(t.key));
    std::thread::sleep(Duration::from_millis(600));
    bob_video.log(|l| {
        let late: Vec<_> = (l.decoded.iter()).filter(|f| f.data[4] == 1).collect();
        assert!(late.is_empty(), "{} late frames", late.len());
    });
}

/// A camera pauses in the background: the capture stops at once and the
/// watcher sees it paused. Back in front a new capture starts, whose
/// first frame is a keyframe.
#[test]
fn a_camera_in_the_background_sends_nothing_until_it_is_back() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]);
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut t = two(&ann_video, &bob_video);
    let (key, ann_id) = (t.key, t.ann_id);
    t.ann.share(key, ShareSource::Camera(Lens::Front));
    t.bob.until("Ann shares", |u| {
        u.member(key, ann_id).is_some_and(|m| m.sharing.is_some())
    });
    t.bob.watch(key, ann_id);
    until("frames", || bob_video.log(|l| l.decoded.len() >= 10));
    let paused = |paused| {
        move |u: &User| {
            (u.member(key, ann_id)).is_some_and(|m| m.sharing.is_some_and(|s| s.paused == paused))
        }
    };
    t.ann.act(Action::Background(true));
    until("the capture stops", || ann_video.log(|l| l.stopped == 1));
    t.bob.until("Ann's share paused", paused(true));
    let before = bob_video.log(|l| l.decoded.len());
    t.ann.act(Action::Background(false));
    t.bob.until("Ann's share resumed", paused(false));
    until("frames again", || {
        bob_video.log(|l| l.decoded.len() >= before + 10)
    });
    assert_eq!(ann_video.log(|l| l.started.len()), 2);
    // A frame on its way at the pause may still come; the first of the
    // new capture is a keyframe.
    bob_video.log(|l| {
        let after: Vec<_> = l.decoded[before..].iter().map(|f| f.keyframe).collect();
        assert!(after.iter().take(2).any(|k| *k), "{after:?}");
    });
}

/// The device holds a capture for the share goal from the request on, and
/// a capture the system ends ends the share and says why.
#[test]
fn the_device_holds_the_share_goal_and_its_end_ends_the_share() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]);
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut t = two(&ann_video, &bob_video);
    assert_eq!(ann_video.log(|l| l.goals.clone()), []);
    t.share_and_watch();
    until("the goal", || ann_video.log(|l| l.goals == [Some(WINDOW)]));
    let stopped = ann_video.log.lock().unwrap().end_hold.take().unwrap();
    stopped(ShareProblem::Stopped);
    let (key, ann_id) = (t.key, t.ann_id);
    t.ann.until("the problem", |u| {
        let room = u.room(key).unwrap();
        room.share.is_none() && room.share_problem == Some(ShareProblem::Stopped)
    });
    until("the goal ends", || {
        ann_video.log(|l| l.goals == [Some(WINDOW), None])
    });
    t.bob.until("Ann no longer shares", |u| {
        u.member(key, ann_id).is_some_and(|m| m.sharing.is_none())
    });
}

/// A client that stops lets go of the capture it held, as Android's
/// screen recording, which would else outlive the call.
#[test]
fn a_client_that_stops_lets_go_of_the_held_capture() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]);
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut t = two(&ann_video, &bob_video);
    t.share_and_watch();
    until("the goal", || ann_video.log(|l| l.goals == [Some(WINDOW)]));
    drop(t.ann);
    assert_eq!(ann_video.log(|l| l.goals.clone()), [Some(WINDOW), None]);
}

/// A client that panics lets go of it too.
#[test]
fn a_client_that_panics_lets_go_of_the_held_capture() {
    let video = FakeVideo::new(&[Codec::H264], &[Codec::H264]);
    let bob_video = FakeVideo::new(&[], &[]);
    let mut t = two(&video, &bob_video);
    t.share();
    t.ann.media.die();
    until("the capture's end", || {
        video.log(|l| l.goals.last() == Some(&None))
    });
}

/// A sharer who disconnects or quits says so to the server, so the watch
/// ends at once, with the word whose share stopped: before `SHARE_GRACE`,
/// the least that a sharer whose link dropped is waited for.
#[test]
fn a_sharer_who_disconnects_or_quits_ends_the_watch_at_once() {
    for quit in [false, true] {
        let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]);
        let bob_video = FakeVideo::new(&[], &[Codec::H264]);
        let mut t = two(&ann_video, &bob_video);
        let (key, ann_id) = (t.key, t.ann_id);
        t.share_and_watch();
        t.bob.until("Bob watches", |u| {
            u.room(key).unwrap().watching.is_some_and(|f| f.ready)
        });
        let gone = Instant::now();
        if quit {
            drop(t.ann);
        } else {
            t.ann.act(Action::Disconnect(key));
        }
        t.bob.until("Ann's share stopped", |u| {
            let room = u.room(key).unwrap();
            let notice = room.notice.as_ref();
            room.watching.is_none()
                && notice.is_some_and(|n| n.kind == NoticeKind::StoppedSharing && n.user == ann_id)
        });
        let waited = gone.elapsed();
        assert!(waited < SHARE_GRACE, "quit: {quit}, {waited:?}");
    }
}

/// Ann shares through `gate`, a path a test can break, and Bob watches.
fn through_gate(server: &TestServer, ann: &mut User, bob: &mut User) -> (Gate, UserId) {
    let key = server.key();
    let gate = Gate::start(server.addr);
    ann.act(Action::AddServer {
        key,
        addr: gate.addr.to_string(),
        invite: server.invite(),
        channel: None,
    });
    let ann_id = ann.me();
    for user in [&*ann, &*bob] {
        user.act(Action::Connect(key));
    }
    ann.until("Ann online", |u| u.online(key));
    ann.share(key, WINDOW);
    bob.until("Ann shares", |u| {
        u.member(key, ann_id).is_some_and(|m| m.sharing.is_some())
    });
    bob.watch(key, ann_id);
    bob.until("Bob watches", |u| {
        u.room(key).unwrap().watching.is_some_and(|f| f.ready)
    });
    (gate, ann_id)
}

/// A sharer gone without a word, as when the system killed their app, is
/// gone for good once not back within `SHARE_GRACE`: the watch waits that
/// long, not the client's own longer wait, and ends with the word whose
/// share stopped.
#[test]
fn a_sharer_gone_without_a_bye_ends_the_watch_after_the_grace() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]);
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let mut ann = User::start_with(dirs[0].path(), "Ann", &[], ann_video);
    let mut bob = User::start_with(dirs[1].path(), "Bob", &[&server], bob_video);
    let (gate, ann_id) = through_gate(&server, &mut ann, &mut bob);
    gate.set_open(false);
    gate.cut();
    let gone = Instant::now();
    bob.until("Ann's share stopped", |u| {
        let room = u.room(key).unwrap();
        let notice = room.notice.as_ref();
        room.watch.is_none()
            && notice.is_some_and(|n| n.kind == NoticeKind::StoppedSharing && n.user == ann_id)
    });
    let waited = gone.elapsed();
    assert!(
        (SHARE_GRACE..SHARE_GRACE + Duration::from_secs(2)).contains(&waited),
        "{waited:?}"
    );
}

/// A sharer whose link drops and who is back within `SHARE_GRACE`, as
/// after a short network drop, keeps the watch: it waits through the
/// drop and goes on with the same share.
#[test]
fn a_sharer_back_from_a_short_drop_keeps_the_watch() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]);
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let mut ann = User::start_with(dirs[0].path(), "Ann", &[], ann_video);
    let mut bob = User::start_with(dirs[1].path(), "Bob", &[&server], bob_video);
    let (gate, ann_id) = through_gate(&server, &mut ann, &mut bob);
    let share = bob.share_of(key, ann_id);
    gate.cut();
    bob.until("the drop", |u| u.share_of(key, ann_id).is_none());
    bob.until("Ann's share again", |u| {
        assert!(u.room(key).unwrap().watch.is_some(), "the watch ended");
        u.share_of(key, ann_id) == share
    });
    bob.stays("watching", SHARE_GRACE, |u| {
        u.room(key).unwrap().watch.is_some()
    });
    bob.until("Bob watches again", |u| {
        u.room(key).unwrap().watching.is_some_and(|f| f.ready)
    });
}

/// A capture that fails to start, or stops by itself, ends the share for
/// everyone and tells the user why.
#[test]
fn a_capture_that_fails_ends_the_share_and_says_why() {
    for (quirks, problem) in [
        (
            Quirks {
                refuse: Some(ShareProblem::NoPermission),
                ..Quirks::default()
            },
            ShareProblem::NoPermission,
        ),
        (
            Quirks {
                end_after: Some((5, ShareProblem::NoWindow)),
                ..Quirks::default()
            },
            ShareProblem::NoWindow,
        ),
    ] {
        let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]).with(quirks);
        let bob_video = FakeVideo::new(&[], &[Codec::H264]);
        let mut t = two(&ann_video, &bob_video);
        t.share_and_watch();
        let (key, ann_id) = (t.key, t.ann_id);
        t.ann.until("the problem", |u| {
            u.room(key).unwrap().share_problem == Some(problem)
        });
        t.bob.until("Ann no longer shares", |u| {
            u.member(key, ann_id).is_some_and(|m| m.sharing.is_none())
        });
        t.ann.share(key, WINDOW);
        t.ann.until("a new try clears it", |u| {
            u.room(key).unwrap().share_problem.is_none()
        });
    }
}

/// Every sharer can send H.264, so a watcher must decode it; one with no
/// decoder hears why it sees nothing.
#[test]
fn a_watcher_with_no_decoder_is_told_it_cannot_watch() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]);
    let mut t = two(&ann_video, &FakeVideo::new(&[], &[]));
    t.share_and_watch_after_picture(&ann_video);
    let key = t.key;
    t.bob.until("the refusal", |u| {
        u.room(key).unwrap().share_problem == Some(ShareProblem::Unsupported)
    });
    assert_eq!(t.bob.room(key).unwrap().watching, None);
    assert!(
        ann_video.log(|l| l.started.is_empty()),
        "no capture for no one"
    );
}

/// A watcher whose decoder fails every frame asks for a keyframe every
/// 250 ms; the sharer makes at most one per 500 ms.
#[test]
fn a_share_makes_at_most_one_keyframe_per_half_second() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]);
    let bob_video = FakeVideo::new(&[], &[Codec::H264]).with(Quirks {
        bad_decoder: true,
        ..Quirks::default()
    });
    let mut t = two(&ann_video, &bob_video);
    t.share_and_watch();
    until("a keyframe asked", || {
        ann_video.log(|l| l.keyframes_asked > 0)
    });
    let before = ann_video.log(|l| l.keyframes_asked);
    std::thread::sleep(Duration::from_millis(2000));
    let asked = ann_video.log(|l| l.keyframes_asked) - before;
    assert!((3..=5).contains(&asked), "{asked} keyframes in 2 s");
}

/// A still window sends a frame only as a keyframe asked for. When each
/// fails in the decoder after `decode` returned, the failure itself makes
/// the watcher ask again: no next frame comes, and no 2 s keepalive has
/// to wake it. So the sharer makes one per 500 ms, its fastest.
#[test]
fn a_still_share_whose_keyframes_fail_is_asked_again_at_once() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]).with(Quirks {
        still: true,
        ..Quirks::default()
    });
    let bob_video = FakeVideo::new(&[], &[Codec::H264]).with(Quirks {
        bad_decoder: true,
        ..Quirks::default()
    });
    let mut t = two(&ann_video, &bob_video);
    t.share_and_watch();
    until("a keyframe asked", || {
        ann_video.log(|l| l.keyframes_asked > 0)
    });
    let (before, since) = (ann_video.log(|l| l.keyframes_asked), Instant::now());
    until("two more", || {
        ann_video.log(|l| l.keyframes_asked >= before + 2)
    });
    let took = since.elapsed();
    assert!(took < Duration::from_millis(1900), "{took:?}");
}

/// A watcher who leaves and comes back within 2 s finds the capture still
/// running; with no one back by then, it stops.
#[test]
fn the_capture_runs_on_for_2_s_after_the_last_watcher_leaves() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]);
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut t = two(&ann_video, &bob_video);
    t.share_and_watch_after_picture(&ann_video);
    until("frames", || bob_video.log(|l| !l.decoded.is_empty()));
    let share = t.bob.share_of(t.key, t.ann_id);
    let watch = |share| Action::Watch {
        server: t.key,
        share,
    };
    t.bob.act(watch(None));
    std::thread::sleep(Duration::from_millis(1000));
    t.bob.act(watch(share));
    let decoded = bob_video.log(|l| l.decoded.len());
    until("frames again", || {
        bob_video.log(|l| l.decoded.len() > decoded)
    });
    ann_video.log(|l| assert_eq!((l.started.len(), l.stopped), (1, 0)));
    t.bob.act(watch(None));
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(ann_video.log(|l| l.stopped), 0, "still within 2 s");
    until("the capture stops", || ann_video.log(|l| l.stopped == 1));
}

/// Frames decoded a second over the next two seconds.
fn decode_rate(video: &FakeVideo) -> usize {
    let before = video.log(|l| l.decoded.len());
    std::thread::sleep(Duration::from_secs(2));
    (video.log(|l| l.decoded.len()) - before) / 2
}

/// The frame rate the sharer chose is the one its device makes and its
/// watcher gets; a new one starts the encoder again.
#[test]
fn a_chosen_frame_rate_is_the_rate_the_watcher_gets() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]);
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut t = two(&ann_video, &bob_video);
    t.ann.act(Action::ShareFps(ShareFps::F30));
    t.share_and_watch_after_picture(&ann_video);
    until("frames", || bob_video.log(|l| l.decoded.len() >= 10));
    assert_eq!(ann_video.log(|l| l.layouts[0].fps), 30);
    let at_30 = decode_rate(&bob_video);
    assert!((20..=32).contains(&at_30), "{at_30}");

    t.ann.act(Action::ShareFps(ShareFps::F60));
    until("a second encoder", || {
        ann_video.log(|l| l.layouts.len() == 2)
    });
    assert_eq!(ann_video.log(|l| l.layouts[1].fps), 60);
    let now = bob_video.log(|l| l.decoded.len());
    until("frames again", || {
        bob_video.log(|l| l.decoded.len() >= now + 10)
    });
    let at_60 = decode_rate(&bob_video);
    assert!(at_60 * 2 >= at_30 * 3, "{at_30} then {at_60}");
}

/// The bitrate the sharer chose is the most the top layer is given, on a
/// path that carries far more, and each layer below gets less.
#[test]
fn a_chosen_bitrate_is_the_most_each_layer_is_given() {
    let quirks = Quirks {
        layers: 3,
        ..Quirks::default()
    };
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]).with(quirks);
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut t = two(&ann_video, &bob_video);
    t.ann.act(Action::ShareBitrate(ShareBitrate::M2));
    t.share_and_watch_after_picture(&ann_video);
    until("a second of frames", || {
        bob_video.log(|l| l.decoded.len() >= 60)
    });
    assert_eq!(ann_video.log(|l| l.layouts[0].bitrate), Some(2_000_000));
    let asked = ann_video.log(|l| l.bitrates.clone());
    assert!(asked.iter().any(|&(layer, _)| layer == 0), "{asked:?}");
    for (layer, bps) in asked {
        let most = if layer == 0 { 2_000_000 } else { 1_000_000 };
        assert!(bps <= most, "layer {layer} at {bps}");
    }
}

/// Ann, Bob and Cat on one server, Bob and Cat each with a fake device
/// of their own, Ann's sending in three layers.
struct Three {
    two: Two,
    _dir: tempfile::TempDir,
    cat: User,
    cat_video: FakeVideo,
}

fn three(ann_video: &FakeVideo, bob_video: &FakeVideo) -> Three {
    let two = two(ann_video, bob_video);
    let dir = tempfile::tempdir().unwrap();
    let cat_video = FakeVideo::new(&[], &[Codec::H264]);
    let server = &two._server;
    let mut cat = User::start_with(dir.path(), "Cat", &[server], cat_video.clone());
    cat.act(Action::Connect(two.key));
    let ann_id = two.ann_id;
    cat.until("Cat sees Ann", |u| u.member(two.key, ann_id).is_some());
    Three {
        two,
        _dir: dir,
        cat,
        cat_video,
    }
}

/// Two watchers of one share each get their own layer: the one chosen,
/// and under 自动 the largest a fast path carries. Each sees what it is
/// offered and what it gets; the layer no one gets pauses.
#[test]
fn two_watchers_on_different_layers_each_get_their_own() {
    let quirks = Quirks {
        layers: 3,
        ..Quirks::default()
    };
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]).with(quirks);
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut t = three(&ann_video, &bob_video);
    let (key, ann_id) = (t.two.key, t.two.ann_id);
    t.two.ann.act(Action::ShareQuality(ShareQuality::Original));
    t.two.ann.act(Action::ShareBitrate(ShareBitrate::M8));
    t.two.share_and_watch_after_picture(&ann_video);
    t.cat.until("Ann shares", |u| {
        u.member(key, ann_id).is_some_and(|m| m.sharing.is_some())
    });
    t.cat.watch(key, ann_id);
    t.two.bob.until("Bob is offered three layers", |u| {
        u.room(key).unwrap().watch_layers.offered.len() == 3
    });
    t.two.bob.act(Action::WatchLayer {
        server: key,
        layer: Some(1),
    });
    t.two.bob.until("Bob gets 1080p", |u| {
        let layers = &u.room(key).unwrap().watch_layers;
        layers.getting == Some(1) && layers.chosen == Some(1)
    });
    let (bob_now, cat_now) = (
        bob_video.log(|l| l.decoded.len()),
        t.cat_video.log(|l| l.decoded.len()),
    );
    until("frames to each", || {
        bob_video.log(|l| l.decoded.len() >= bob_now + 30)
            && t.cat_video.log(|l| l.decoded.len() >= cat_now + 30)
    });
    let layers = |video: &FakeVideo, from: usize| {
        video.log(|l| l.decoded[from..].iter().map(layer_of).collect::<Vec<_>>())
    };
    let bob_got = layers(&bob_video, bob_now);
    assert!(bob_got.iter().all(|&l| l == 1), "{bob_got:?}");
    let cat_got = layers(&t.cat_video, cat_now);
    assert!(cat_got.iter().all(|&l| l == 0), "{cat_got:?}");
    // The sharer offers a layer once its size is known, so Cat can get the
    // top layer before its offer lists all three.
    t.cat.until("Cat gets the top layer of three", |u| {
        let layers = &u.room(key).unwrap().watch_layers;
        layers.getting == Some(0) && layers.offered.len() == 3
    });
    let cat_layers = t.cat.room(key).unwrap().watch_layers.clone();
    assert_eq!(cat_layers.chosen, None);
    let offered = &cat_layers.offered;
    assert_eq!(
        (offered[0].width, offered[1].width, offered[2].width),
        (2560, 1920, 1280)
    );
    let paused = ann_video.log(|l| l.paused.clone());
    let last = |layer| paused.iter().rev().find(|p| p.0 == layer).map(|p| p.1);
    let running = [
        last(0) != Some(true),
        last(1) != Some(true),
        last(2) == Some(true),
    ];
    assert_eq!(running, [true; 3], "{paused:?}");
}

/// While shown, the stats of the share sent and the one watched come once
/// a second, and move as the share runs.
#[test]
fn the_stats_of_both_ends_move_while_shown() {
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]);
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut t = two(&ann_video, &bob_video);
    let (key, bob_id) = (t.key, t.bob.me());
    t.share_and_watch();
    until("frames", || bob_video.log(|l| l.decoded.len() >= 10));
    for user in [&t.ann, &t.bob] {
        user.act(Action::ShowStats(true));
    }
    t.bob.until("Bob's watch stats, twice", |u| {
        u.stats
            .get(&key)
            .and_then(|s| s.watch.as_ref())
            .is_some_and(|w| w.history.len() >= 2)
    });
    let watch = t.bob.stats[&key].watch.clone().unwrap();
    assert_eq!(watch.sharer, t.ann_id);
    assert!(watch.fps >= 30 && watch.bitrate > 100_000, "{watch:?}");
    assert_eq!(watch.layer, Some(0));
    assert!(matches!(watch.via, Some(Via::Direct(_))), "{watch:?}");
    assert!(watch.size.is_some() && watch.rtt_ms.is_some(), "{watch:?}");
    assert!(watch.loss_permille <= 10, "{watch:?}");
    t.ann.until("Ann's send stats", |u| {
        u.stats
            .get(&key)
            .and_then(|s| s.send.as_ref())
            .is_some_and(|s| s.fps > 0)
    });
    let send = t.ann.stats[&key].send.clone().unwrap();
    assert_eq!(send.layers.len(), 1);
    assert_eq!(send.watchers.len(), 1);
    assert_eq!(
        (send.watchers[0].user, send.watchers[0].layer),
        (bob_id, Some(0))
    );
    assert!(send.bitrate > 100_000, "{send:?}");
}

/// Both clients, on links from loopback to a server on IPv4 alone, state
/// ::1 for their IPv6 media sockets, and the server passes it on as IPv6:
/// the lane takes IPv6, the best class, though the server has none.
#[test]
fn a_lane_takes_ipv6_from_a_server_on_ipv4_alone() {
    if std::net::UdpSocket::bind(("::1", 0)).is_err() {
        eprintln!("skipped: this host has no ::1");
        return;
    }
    let ann_video = FakeVideo::new(&[Codec::H264], &[Codec::H264]);
    let bob_video = FakeVideo::new(&[], &[Codec::H264]);
    let mut t = two(&ann_video, &bob_video);
    let key = t.key;
    t.share_and_watch();
    until("frames", || bob_video.log(|l| l.decoded.len() >= 10));
    t.bob.act(Action::ShowStats(true));
    t.bob.until("IPv6", |u| {
        let watch = u.stats.get(&key).and_then(|s| s.watch.as_ref());
        watch.and_then(|w| w.via) == Some(Via::Direct(Reach::V6))
    });
}
