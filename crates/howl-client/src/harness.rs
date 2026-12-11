//! Shared headless test harness types (`Talking`, `Pipe`, `Peer`,
//! `FakeVideo`, and `bootstrap_invites`) used by desktop and mobile UI
//! tests. Compiled only with the `testing` feature.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::{
    Action, AdminChange, CanShare, Captured, ChannelId, Client, Codec, Codecs, Decoding, Delivery,
    Encoding, Failed, Heard, LayerFrame, Layout, Lens, Made, Media, Member, Pick, Picked,
    ServerKey, ShareProblem, ShareQuality, ShareSource, Shareable, Sharing, Status, Still, Stopped,
    Token, Update, UserId, Video, VideoFrame,
};

/// Media that sends an Opus silence-like frame every 20 ms, as a speaking peer.
#[derive(Default)]
pub struct Talking {
    next: Option<Instant>,
    frame: u32,
}

const FRAME: Duration = Duration::from_millis(20);

impl Media for Talking {
    fn collect(&mut self, send: &mut dyn FnMut(u32, &[u8])) {
        let now = Instant::now();
        let next = self.next.get_or_insert(now);
        while *next <= now {
            send(self.frame, &[0xF8, 0xFF, 0xFE]);
            self.frame = self.frame.wrapping_add(1);
            *next += FRAME;
        }
    }
}

/// Connects a short-lived bootstrap admin to name the server `name` and mint
/// `count` member invites, then disconnects so no extra member lingers.
pub fn bootstrap_invites(
    dir: &Path,
    addr: SocketAddr,
    key: ServerKey,
    admin: Token,
    name: &str,
    count: usize,
) -> VecDeque<Token> {
    let (online_tx, online_rx) = mpsc::channel();
    let (inv_tx, inv_rx) = mpsc::channel();
    let client = Client::start(dir, Box::new(()), Arc::new(()), move |blocks| {
        for b in blocks {
            match b {
                Update::Servers(all)
                    if all
                        .iter()
                        .any(|s| s.key == key && s.status == Status::Online) =>
                {
                    let _ = online_tx.send(());
                }
                Update::Invite {
                    invite: Ok(invite), ..
                } => {
                    if let Some(tok) = invite.token {
                        let _ = inv_tx.send(tok);
                    }
                }
                _ => {}
            }
        }
    })
    .unwrap();
    client.act(Action::SetName("Admin".into()));
    client.act(Action::AddServer {
        key,
        addr: addr.to_string(),
        invite: Some(admin),
        channel: None,
    });
    client.act(Action::Connect(key));
    online_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("bootstrap admin online");
    client.act(Action::Admin {
        server: key,
        change: AdminChange::ServerName(name.into()),
    });
    for request in 0..count as u64 {
        client.act(Action::CreateInvite {
            server: key,
            days: 1,
            admin: false,
            request,
        });
    }
    let mut tokens = VecDeque::with_capacity(count);
    for _ in 0..count {
        tokens.push_back(
            inv_rx
                .recv_timeout(Duration::from_secs(20))
                .expect("bootstrap invite"),
        );
    }
    drop(client);
    std::thread::sleep(Duration::from_millis(20));
    tokens
}

/// A scripted peer connected to one channel on a server.
pub struct Peer {
    pub client: Client,
    pub server: ServerKey,
    pub channel: ChannelId,
    seen: Arc<Mutex<Vec<Member>>>,
    saw: Mutex<mpsc::Receiver<()>>,
    open: Arc<AtomicBool>,
    invites: mpsc::Receiver<Token>,
    watchers: Arc<Mutex<Vec<UserId>>>,
    sent: Arc<AtomicUsize>,
}

impl Peer {
    #[expect(clippy::too_many_arguments)]
    pub fn start(
        dir: &Path,
        addr: String,
        server: ServerKey,
        name: &str,
        channel: ChannelId,
        media: impl Media,
        video: Option<Arc<dyn Video>>,
        invite: Option<Token>,
        wait_moved: bool,
    ) -> Peer {
        let (tx, rx) = mpsc::channel();
        let (moved_tx, moved_rx) = mpsc::channel();
        let (inv_tx, inv_rx) = mpsc::channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let saw = seen.clone();
        let open = Arc::new(AtomicBool::new(false));
        let saw_open = open.clone();
        let watchers = Arc::new(Mutex::new(Vec::new()));
        let watched = watchers.clone();
        let sent = Arc::new(AtomicUsize::new(0));
        let confirmed = sent.clone();
        let sink = move |blocks: Vec<Update>| {
            for b in &blocks {
                match b {
                    Update::Chat {
                        server: s,
                        chat: Some(chat),
                    } if *s == server => {
                        let count = chat
                            .messages
                            .iter()
                            .filter(|m| m.delivery == Delivery::Sent)
                            .count();
                        confirmed.store(count, Ordering::SeqCst);
                    }
                    Update::Servers(all) => {
                        let Some(room) = all
                            .iter()
                            .find(|s| s.key == server)
                            .and_then(|s| s.room.as_ref())
                        else {
                            continue;
                        };
                        *saw.lock().unwrap() = room.members.clone();
                        *watched.lock().unwrap() = room.watchers.clone();
                        saw_open.store(room.open, Ordering::SeqCst);
                        let _ = tx.send(());
                        if room
                            .members
                            .iter()
                            .any(|m| m.id == room.me && m.channel == channel)
                        {
                            let _ = moved_tx.send(());
                        }
                    }
                    Update::Invite {
                        invite: Ok(invite), ..
                    } => {
                        if let Some(tok) = invite.token {
                            let _ = inv_tx.send(tok);
                        }
                    }
                    _ => {}
                }
            }
        };
        let video: Arc<dyn Video> = video.unwrap_or_else(|| Arc::new(()));
        let client = Client::start(dir, Box::new(media), video, sink).unwrap();
        client.act(Action::SetName(name.into()));
        client.act(Action::AddServer {
            key: server,
            addr,
            invite,
            channel: None,
        });
        client.act(Action::Connect(server));
        client.act(Action::SetActive(server));
        rx.recv_timeout(Duration::from_secs(10))
            .expect("the peer's room");
        client.act(Action::Join { server, channel });
        if wait_moved {
            moved_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("the peer moved to its channel");
        }
        Peer {
            client,
            server,
            channel,
            seen,
            saw: Mutex::new(rx),
            open,
            invites: inv_rx,
            watchers,
            sent,
        }
    }

    pub fn invite(&self) -> Token {
        self.client.act(Action::CreateInvite {
            server: self.server,
            days: 1,
            admin: false,
            request: 0,
        });
        self.invites
            .recv_timeout(Duration::from_secs(10))
            .expect("peer invite")
    }

    pub fn sent(&self) -> usize {
        self.sent.load(Ordering::SeqCst)
    }

    fn member<R>(&self, name: &str, f: impl FnOnce(&Member) -> R) -> Option<R> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .find(|m| m.name == name)
            .map(f)
    }

    pub fn user(&self, name: &str) -> Option<UserId> {
        self.member(name, |m| m.id)
    }

    pub fn sees_muted(&self, name: &str) -> Option<bool> {
        self.member(name, |m| m.muted)
    }

    pub fn sees_silenced(&self, name: &str) -> Option<bool> {
        self.member(name, |m| m.silenced)
    }

    pub fn sees_in(&self, name: &str) -> Option<ChannelId> {
        self.member(name, |m| m.channel)
    }

    pub fn sees_name(&self, name: &str) -> bool {
        self.user(name).is_some()
    }

    pub fn sees_sharing(&self, name: &str) -> Option<Sharing> {
        self.member(name, |m| m.sharing).flatten()
    }

    pub fn sees_open(&self) -> bool {
        self.open.load(Ordering::SeqCst)
    }

    pub fn watchers(&self) -> usize {
        self.watchers.lock().unwrap().len()
    }

    pub fn watch(&self, sharer: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let share = loop {
            if let Some(s) = self.sees_sharing(sharer) {
                break s.id;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let saw = self.saw.lock().unwrap().recv_timeout(left);
            assert!(saw.is_ok(), "never saw {sharer} share");
        };
        self.client.act(Action::Watch {
            server: self.server,
            share: Some(share),
        });
    }

    pub fn say(&self, text: &str) {
        drop(self.client.say(self.server, self.channel, text.into()));
    }

    pub fn say_to(&self, name: &str, text: &str) {
        let until = Instant::now() + Duration::from_secs(10);
        while self.user(name).is_none() {
            assert!(Instant::now() < until, "never saw {name}");
            std::thread::sleep(Duration::from_millis(20));
        }
        self.say(text);
    }
}

/// A TCP pipe to a server that can hold outbound client bytes and cut links.
pub struct Pipe {
    pub addr: SocketAddr,
    held: Arc<AtomicBool>,
    blocked: Arc<AtomicBool>,
    links: Arc<Mutex<Vec<TcpStream>>>,
    accepted: Arc<AtomicUsize>,
}

impl Pipe {
    pub fn to(server: SocketAddr) -> Pipe {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let held = Arc::new(AtomicBool::new(false));
        let blocked = Arc::new(AtomicBool::new(false));
        let links = Arc::new(Mutex::new(Vec::new()));
        let accepted = Arc::new(AtomicUsize::new(0));
        let (h, b, l, a) = (
            held.clone(),
            blocked.clone(),
            links.clone(),
            accepted.clone(),
        );
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                if b.load(Ordering::SeqCst) {
                    let _ = client.shutdown(Shutdown::Both);
                    continue;
                }
                let Ok(upstream) = TcpStream::connect(server) else {
                    continue;
                };
                a.fetch_add(1, Ordering::SeqCst);
                let mut all = l.lock().unwrap();
                all.push(client.try_clone().unwrap());
                all.push(upstream.try_clone().unwrap());
                drop(all);
                pump(
                    client.try_clone().unwrap(),
                    upstream.try_clone().unwrap(),
                    Some(h.clone()),
                );
                pump(upstream, client, None);
            }
        });
        Pipe {
            addr,
            held,
            blocked,
            links,
            accepted,
        }
    }

    pub fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    pub fn hold(&self) {
        self.held.store(true, Ordering::SeqCst);
    }

    pub fn cut(&self, stay_down: bool) {
        self.blocked.store(stay_down, Ordering::SeqCst);
        for s in self.links.lock().unwrap().drain(..) {
            let _ = s.shutdown(Shutdown::Both);
        }
        self.held.store(false, Ordering::SeqCst);
    }

    pub fn resume(&self) {
        self.blocked.store(false, Ordering::SeqCst);
    }
}

fn pump(mut from: TcpStream, mut to: TcpStream, held: Option<Arc<AtomicBool>>) {
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = from.read(&mut buf) {
            if held.as_ref().is_some_and(|h| h.load(Ordering::SeqCst)) {
                continue;
            }
            if to.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        let _ = to.shutdown(Shutdown::Both);
    });
}

/// The size of what the desktop picker picks: a 1440p display.
pub const PICKED: (u32, u32) = (2560, 1440);

/// A share's frame rate and top layer bitrate.
pub type Rates = (u32, Option<u32>);

#[derive(Clone, Default)]
pub struct FakeVideo {
    sources: Option<Result<Vec<Shareable>, ShareProblem>>,
    open: Arc<Mutex<Option<Picked>>>,
    pub shared: Arc<Mutex<Vec<ShareSource>>>,
    pub qualities: Arc<Mutex<Vec<ShareQuality>>>,
    pub decoded: Arc<AtomicUsize>,
    no_encoder: bool,
    system_too_old: bool,
    pub watches: Arc<AtomicUsize>,
    hearing: Arc<AtomicUsize>,
    no_sound: bool,
    layers: usize,
    pub layouts: Arc<Mutex<Vec<Rates>>>,
    pub previewed: Arc<AtomicUsize>,
    previews: Arc<AtomicUsize>,
    starts: Arc<AtomicUsize>,
    goals: Arc<Mutex<Vec<Option<ShareSource>>>>,
    mobile: bool,
    one_camera: bool,
}

impl FakeVideo {
    pub fn phone() -> Self {
        Self {
            mobile: true,
            layers: 3,
            ..Self::default()
        }
    }

    pub fn one_camera() -> Self {
        Self {
            one_camera: true,
            ..Self::phone()
        }
    }

    pub fn without_encoder() -> Self {
        Self {
            no_encoder: true,
            ..Self::default()
        }
    }

    pub fn on_old_windows() -> Self {
        Self {
            no_encoder: true,
            system_too_old: true,
            ..Self::default()
        }
    }

    pub fn without_sound() -> Self {
        Self {
            no_sound: true,
            ..Self::default()
        }
    }

    pub fn with_layers(layers: usize) -> Self {
        Self {
            layers,
            ..Self::default()
        }
    }

    pub fn listing(sources: Vec<Shareable>) -> Self {
        Self {
            sources: Some(Ok(sources)),
            ..Self::default()
        }
    }

    pub fn unlisted(why: ShareProblem) -> Self {
        Self {
            sources: Some(Err(why)),
            ..Self::default()
        }
    }

    pub fn previewed(&self) -> usize {
        self.previewed.load(Ordering::Relaxed)
    }

    pub fn previewing(&self) -> bool {
        self.previews.load(Ordering::Relaxed) > 0
    }

    pub fn decoded(&self) -> usize {
        self.decoded.load(Ordering::Relaxed)
    }

    pub fn hearing(&self) -> usize {
        self.hearing.load(Ordering::Relaxed)
    }

    pub fn picking(&self) -> bool {
        self.open.lock().unwrap().is_some()
    }

    pub fn starts(&self) -> usize {
        self.starts.load(Ordering::Relaxed)
    }

    pub fn goals(&self) -> Vec<Option<ShareSource>> {
        self.goals.lock().unwrap().clone()
    }

    pub fn answer(&self, picked: Result<Option<ShareSource>, ShareProblem>) {
        let open = self.open.lock().unwrap().take();
        let (width, height) = PICKED;
        open.expect("an open picker")(picked.map(|p| {
            p.map(|source| Pick {
                source,
                width,
                height,
            })
        }));
    }
}

struct FakeEncoder {
    key: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
}

impl Encoding for FakeEncoder {
    fn keyframe(&self, _: u8) {
        self.key.store(true, Ordering::Relaxed);
    }
}

impl Drop for FakeEncoder {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

struct FakeDecoder(Arc<AtomicUsize>);

impl Decoding for FakeDecoder {
    fn decode(&mut self, _: VideoFrame) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    fn skim(&mut self, frame: VideoFrame) -> bool {
        self.decode(frame);
        true
    }
}

struct FakePreview {
    decoder: FakeDecoder,
    held: Arc<AtomicUsize>,
}

impl Decoding for FakePreview {
    fn decode(&mut self, frame: VideoFrame) {
        self.decoder.decode(frame);
    }

    fn skim(&mut self, _: VideoFrame) -> bool {
        unreachable!("a preview shows each frame")
    }
}

impl Drop for FakePreview {
    fn drop(&mut self) {
        self.held.fetch_sub(1, Ordering::Relaxed);
    }
}

struct FakeHearing(Arc<AtomicUsize>);

impl Drop for FakeHearing {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Video for FakeVideo {
    fn pick(&self, done: Picked) {
        if self.mobile {
            done(Ok(Some(Pick {
                source: ShareSource::Screen(0),
                width: 1206,
                height: 2622,
            })));
            return;
        }
        if let Some(older) = self.open.lock().unwrap().replace(done) {
            older(Ok(None));
        }
    }

    fn camera(&self, lens: Lens, done: Picked) {
        if self.mobile {
            done(Ok(Some(Pick {
                source: ShareSource::Camera(lens),
                width: 720,
                height: 1280,
            })));
            return;
        }
        done(Err(ShareProblem::Unsupported));
    }

    fn sources(&self) -> Option<Result<Vec<Shareable>, ShareProblem>> {
        self.sources.clone()
    }

    fn still(&self, source: &ShareSource, (width, height): (u32, u32)) -> Option<Still> {
        let listed = self.sources.as_ref()?.as_ref().ok()?;
        listed.iter().find(|s| s.source == *source)?;
        Some(Still {
            width,
            height,
            rgba: vec![128; (width * height * 4) as usize].into(),
        })
    }

    fn encodes(&self) -> Codecs {
        if self.no_encoder {
            return Codecs::default();
        }
        [Codec::H264].into_iter().collect()
    }

    fn decodes(&self) -> Codecs {
        [Codec::H264].into_iter().collect()
    }

    fn can_share(&self) -> CanShare {
        CanShare {
            screen: !self.no_encoder,
            sound: !self.no_sound,
            cameras: if !self.mobile {
                0
            } else if self.one_camera {
                1
            } else {
                2
            },
            system_too_old: self.system_too_old,
        }
    }

    fn layers(&self) -> usize {
        self.layers.max(1)
    }

    fn rewinds(&self) -> bool {
        self.mobile
    }

    fn hold(&self, goal: Option<&ShareSource>, _: Stopped) {
        if self.mobile {
            self.goals.lock().unwrap().push(goal.cloned());
        }
    }

    fn share(
        &self,
        source: &ShareSource,
        layout: &Layout,
        codec: Codec,
        mut out: Captured,
    ) -> Result<Box<dyn Encoding>, ShareProblem> {
        self.starts.fetch_add(1, Ordering::Relaxed);
        self.shared.lock().unwrap().push(source.clone());
        let quality = (ShareQuality::ALL.into_iter()).find(|q| q.largest() == layout.boxes[0]);
        self.qualities.lock().unwrap().extend(quality);
        (self.layouts.lock().unwrap()).push((layout.fps, layout.bitrate));
        let count = self.layers.max(1);
        let full = match source {
            ShareSource::Screen(_) => (1206, 2622),
            ShareSource::Camera(_) => (720, 1280),
            _ => (1920, 1080),
        };
        let sizes: Vec<(u32, u32)> = (layout.boxes.iter())
            .take(count)
            .enumerate()
            .map(|(n, b)| {
                if self.mobile {
                    b.map_or(full, |b| fit(full, b))
                } else {
                    b.unwrap_or((1280 >> n, 720 >> n))
                }
            })
            .collect();
        let key = Arc::new(AtomicBool::new(true));
        let stopped = Arc::new(AtomicBool::new(false));
        let (keyed, done) = (key.clone(), stopped.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                let keyframe = keyed.swap(false, Ordering::Relaxed);
                for (layer, &size) in sizes.iter().enumerate() {
                    let data = vec![7; if keyframe { 4_000 } else { 800 }];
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
                std::thread::sleep(Duration::from_millis(33));
            }
        });
        Ok(Box::new(FakeEncoder { key, stopped }))
    }

    fn watch(&self, _: UserId, _: Failed) -> Box<dyn Decoding> {
        self.watches.fetch_add(1, Ordering::Relaxed);
        Box::new(FakeDecoder(self.decoded.clone()))
    }

    fn preview(&self, _: Failed) -> Box<dyn Decoding> {
        self.previews.fetch_add(1, Ordering::Relaxed);
        Box::new(FakePreview {
            decoder: FakeDecoder(self.previewed.clone()),
            held: self.previews.clone(),
        })
    }

    fn hear(&self, _: &ShareSource, _: Heard) -> Option<Box<dyn Send>> {
        self.hearing.fetch_add(1, Ordering::Relaxed);
        Some(Box::new(FakeHearing(self.hearing.clone())))
    }
}

fn fit(size: (u32, u32), within: (u32, u32)) -> (u32, u32) {
    let scale = f64::min(
        f64::from(within.0) / f64::from(size.0),
        f64::from(within.1) / f64::from(size.1),
    )
    .min(1.0);
    let at = |n: u32| (f64::from(n) * scale).round() as u32;
    (at(size.0), at(size.1))
}

/// Runs `test` with a blocking 10 s watchdog so tokio's paused clock holds off
/// auto-advance and hangs panic cleanly.
pub async fn held(test: impl Future<Output = ()>) {
    let (_running, done) = mpsc::channel::<()>();
    let watchdog = tokio::task::spawn_blocking(move || done.recv_timeout(Duration::from_secs(10)));
    tokio::select! {
        () = test => {}
        _ = watchdog => panic!("the test hung"),
    }
}

/// Polls `holds` until it returns `true` or `timeout` elapses.
pub fn until(what: &str, timeout: Duration, holds: impl Fn() -> bool) {
    let end = Instant::now() + timeout;
    while !holds() {
        assert!(Instant::now() < end, "waited in vain for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}
