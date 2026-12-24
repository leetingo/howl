//! Real servers in this process and clients the tests watch.
#![allow(dead_code)]

#[cfg(feature = "cli")]
pub mod cli;
pub mod gate;
pub mod shaper;

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use howl_client::trigger::{Bindings, Busy, Report};
use howl_client::{
    Action, Audio, AudioEvent, Ban, ChannelId, Chat, Choice, Client, Delivery, Denied, Draft,
    ExtensionInfo, Failure, Hash, ImageError, Invite, InviteInfo, KeySink, Media, Member,
    MemberInfo, MicLevel, Room, Server, ServerKey, Settings, ShareId, ShareSource, ShareStats,
    ShownSticker, Status, Talk, TalkKeys, Threshold, Token, Unfetched, Update, UserId, Video,
};
use howl_server::Keypair;
use image::codecs::jpeg::JpegEncoder;
use image::{Rgb, RgbImage};
use tempfile::TempDir;

pub const WAIT: Duration = Duration::from_secs(10);

/// A photo-like JPEG, which `seed` makes differ from others of its size.
pub fn photo(width: u32, height: u32, seed: u8) -> Vec<u8> {
    let image = RgbImage::from_fn(width, height, |x, y| {
        Rgb([(x / 7) as u8 ^ seed, (y / 5) as u8, ((x + y) / 9) as u8])
    });
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 90)
        .encode_image(&image)
        .unwrap();
    out
}

/// A server on its own runtime, so a test can stop it, sockets and all,
/// and start it again at the same address with the same key and chat.
pub struct TestServer {
    pub addr: SocketAddr,
    key: Keypair,
    channels: Vec<String>,
    db: PathBuf,
    _dir: TempDir,
    runtime: Option<tokio::runtime::Runtime>,
    /// From the first run of a server.
    pub admin: Option<Token>,
    /// Pre-minted member invites for tests that add peers without testing
    /// invite flows directly.
    invites: Mutex<VecDeque<Token>>,
    /// The bytes of blobs it keeps from its next `run`, if not its default.
    pub blob_quota: Option<u64>,
}

impl TestServer {
    /// A server with pre-minted member invites so `add()` admits test peers.
    pub fn start(channels: &[&str]) -> Self {
        Self::boot(channels, true)
    }

    /// A server that lets in only whom it invites, from `admin` on.
    pub fn members_only(channels: &[&str]) -> Self {
        Self::boot(channels, false)
    }

    fn boot(channels: &[&str], with_invites: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut server = Self {
            addr: "127.0.0.1:0".parse().unwrap(),
            key: Keypair::generate(),
            channels: channels.iter().map(|c| c.to_string()).collect(),
            db: dir.path().join("chat.db"),
            _dir: dir,
            runtime: None,
            admin: None,
            invites: Mutex::new(VecDeque::new()),
            blob_quota: None,
        };
        let mut minted = VecDeque::new();
        server.run_with(|s| {
            if with_invites {
                minted = s.member_invites(6)?.into();
            }
            s.admin_invite(false)
        });
        *server.invites.lock().unwrap() = minted;
        server
    }

    pub fn key(&self) -> ServerKey {
        ServerKey(*self.key.public())
    }

    pub fn add(&self) -> Action {
        self.add_with(self.invite())
    }

    /// One of its pre-minted member invites.
    pub fn invite(&self) -> Option<Token> {
        self.invites.lock().unwrap().pop_front()
    }

    /// Adds the server with an invite.
    pub fn add_with(&self, invite: Option<Token>) -> Action {
        let key = self.key();
        let addr = self.addr.to_string();
        Action::AddServer {
            key,
            addr,
            invite,
            channel: None,
        }
    }

    /// The channels it has from its next `run`.
    pub fn set_channels(&mut self, channels: &[&str]) {
        self.channels = channels.iter().map(|c| c.to_string()).collect();
    }

    pub fn stop(&mut self) {
        self.runtime.take().unwrap().shutdown_background();
    }

    /// Stops it and starts it on a copy of its database without blobs:
    /// it keeps its chat and members. The copy is a snapshot, so a write
    /// the stopped server still makes stays out of it.
    pub fn restart_without_blobs(&mut self) {
        self.stop();
        let copy = self.db.with_extension("copy.db");
        let db = rusqlite::Connection::open(&self.db).unwrap();
        db.execute("VACUUM INTO ?1", [copy.to_str().unwrap()])
            .unwrap();
        let db = rusqlite::Connection::open(&copy).unwrap();
        db.execute_batch("DELETE FROM blob; DELETE FROM blob_part")
            .unwrap();
        self.db = copy;
        self.run();
    }

    /// Stops it and starts it again at its address with a new key.
    pub fn rekey(&mut self) {
        self.stop();
        self.key = Keypair::generate();
        self.run();
    }

    /// Binds the address it had; the old sockets may take a moment to go.
    pub fn run(&mut self) {
        self.run_with(|_| Ok(None));
    }

    fn run_with(
        &mut self,
        first: impl FnOnce(&mut howl_server::Server) -> std::io::Result<Option<Token>>,
    ) {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let start = Instant::now();
        let mut server = loop {
            let bound = runtime.block_on(howl_server::Server::bind(
                self.addr,
                self.key.clone(),
                self.channels.clone(),
                &self.db,
            ));
            match bound {
                Ok(server) => break server,
                Err(_) if start.elapsed() < WAIT => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => panic!("cannot bind {}: {e}", self.addr),
            }
        };
        self.addr = server.local_addr().unwrap();
        if let Some(bytes) = self.blob_quota {
            server.set_blob_quota(bytes);
        }
        self.admin = first(&mut server).unwrap().or(self.admin);
        runtime.spawn(run_or_exit(server, std::future::pending()));
        self.runtime = Some(runtime);
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// Runs `server` and ends the test process when it fails: a failure on a
/// task or thread of its own fails no test, and a test may pass on what a
/// server that ended never sent. The test harness keeps `eprintln!` output
/// until a test fails, which an exit skips, so this writes to stderr
/// itself; 101 is the code of a failed test run.
async fn run_or_exit(server: howl_server::Server, stop: impl Future<Output = ()>) {
    if let Err(e) = server.run(stop).await {
        let _ = writeln!(std::io::stderr(), "the test server failed: {e}");
        std::process::exit(101);
    }
}

/// What a fake device was told and has heard.
#[derive(Default)]
pub struct Device {
    pub mic: bool,
    pub sound: bool,
    pub denoise: Option<bool>,
    pub threshold: Option<Threshold>,
    pub metering: Option<bool>,
    /// What the meter reads.
    pub level: MicLevel,
    pub choices: Vec<Choice>,
    pub events: Vec<AudioEvent>,
    /// Packets the user says, waiting for a collect.
    pub said: Vec<(u32, Vec<u8>)>,
    /// A packet whose sound the device still captures, so no collect takes
    /// it yet.
    pub begun: Option<(u32, Vec<u8>)>,
    pub heard: Vec<(u32, u32, Vec<u8>)>,
    pub gains: Vec<(u32, f32)>,
    pub forgotten: Vec<u32>,
    pub closes: usize,
    pub refreshes: usize,
    /// The talk switch, once told.
    pub talk: Option<Option<bool>>,
    /// The running talk key listener's sink.
    pub keys: Option<KeySink>,
    /// What the listener was told: each binding and capture request.
    pub told: Arc<Mutex<Vec<Told>>>,
    /// When the client last collected what the mic said.
    pub collected: Option<Instant>,
    /// The longest time between two collects.
    pub longest_wait: Duration,
    /// The next collect panics, on the client's own thread.
    pub dies: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Told {
    Bind(Bindings),
    Capture(Option<u64>),
}

struct FakeKeys(Arc<Mutex<Vec<Told>>>);

impl TalkKeys for FakeKeys {
    fn bind(&self, bindings: Bindings) {
        self.0.lock().unwrap().push(Told::Bind(bindings));
    }

    fn capture(&self, request: Option<u64>) {
        self.0.lock().unwrap().push(Told::Capture(request));
    }

    fn request_access(&self) {}
}

#[derive(Clone, Default)]
pub struct FakeMedia(pub Arc<Mutex<Device>>);

impl FakeMedia {
    pub fn say(&self, frame: u32, packet: &[u8]) {
        self.0.lock().unwrap().said.push((frame, packet.to_vec()));
    }

    /// Begins a packet, which goes out only once `finish` ends it.
    pub fn begin(&self, frame: u32, packet: &[u8]) {
        self.0.lock().unwrap().begun = Some((frame, packet.to_vec()));
    }

    /// Ends the packet begun, unless a reset dropped it.
    pub fn finish(&self) {
        let mut device = self.0.lock().unwrap();
        let begun = device.begun.take();
        device.said.extend(begun);
    }

    pub fn heard(&self) -> Vec<(u32, u32, Vec<u8>)> {
        self.0.lock().unwrap().heard.clone()
    }

    pub fn device<T>(&self, read: impl FnOnce(&Device) -> T) -> T {
        read(&self.0.lock().unwrap())
    }

    pub fn die(&self) {
        self.0.lock().unwrap().dies = true;
    }

    pub fn push_event(&self, event: AudioEvent) {
        self.0.lock().unwrap().events.push(event);
    }

    /// Reports as the hotkeys' listener; `false` while none runs.
    pub fn key(&self, report: Report) -> bool {
        let mut device = self.0.lock().unwrap();
        device.keys.as_mut().map(|sink| sink(report)).is_some()
    }
}

impl Media for FakeMedia {
    fn deliver(&mut self, speaker: u32, frame: u32, packet: &[u8]) {
        let mut device = self.0.lock().unwrap();
        device.heard.push((speaker, frame, packet.to_vec()));
    }

    /// Hands over what was said even while the mic is closed, as a device
    /// may for the frame it was encoding, so only the client's own rule
    /// keeps that voice from a server.
    fn collect(&mut self, send: &mut dyn FnMut(u32, &[u8])) {
        let mut device = self.0.lock().unwrap();
        let now = Instant::now();
        if let Some(last) = device.collected.replace(now) {
            device.longest_wait = device.longest_wait.max(now - last);
        }
        let said = std::mem::take(&mut device.said);
        let dies = device.dies;
        drop(device);
        assert!(!dies, "the fake device's own panic");
        for (frame, packet) in said {
            send(frame, &packet);
        }
    }

    fn set_mic(&mut self, open: bool) {
        self.0.lock().unwrap().mic = open;
    }

    fn set_sound(&mut self, on: bool) {
        self.0.lock().unwrap().sound = on;
    }

    fn set_gain(&mut self, speaker: u32, gain: f32) {
        self.0.lock().unwrap().gains.push((speaker, gain));
    }

    fn forget(&mut self, speaker: u32) {
        self.0.lock().unwrap().forgotten.push(speaker);
    }

    fn set_denoise(&mut self, on: bool) {
        self.0.lock().unwrap().denoise = Some(on);
    }

    fn set_threshold(&mut self, threshold: Threshold) {
        self.0.lock().unwrap().threshold = Some(threshold);
    }

    fn set_metering(&mut self, on: bool) {
        self.0.lock().unwrap().metering = Some(on);
    }

    fn level(&mut self) -> MicLevel {
        self.0.lock().unwrap().level
    }

    fn choose(&mut self, choice: &Choice) {
        self.0.lock().unwrap().choices.push(choice.clone());
    }

    fn events(&mut self, report: &mut dyn FnMut(AudioEvent)) {
        let events = std::mem::take(&mut self.0.lock().unwrap().events);
        for event in events {
            report(event);
        }
    }

    fn reset_capture(&mut self) {
        let mut device = self.0.lock().unwrap();
        device.said.clear();
        device.begun = None;
    }

    fn close_device(&mut self) {
        self.0.lock().unwrap().closes += 1;
    }

    fn refresh_devices(&mut self) {
        self.0.lock().unwrap().refreshes += 1;
    }

    fn set_talk(&mut self, key: Option<bool>) {
        self.0.lock().unwrap().talk = Some(key);
    }

    fn listen(&mut self, sink: KeySink) -> Result<Box<dyn TalkKeys>, Busy> {
        let mut device = self.0.lock().unwrap();
        device.keys = Some(sink);
        Ok(Box::new(FakeKeys(Arc::clone(&device.told))))
    }
}

/// A client and the last block of each kind it sent.
pub struct User {
    pub client: Client,
    pub media: FakeMedia,
    pub dir: PathBuf,
    updates: mpsc::Receiver<Vec<Update>>,
    pub servers: Vec<Server>,
    pub settings: Option<Settings>,
    pub chats: HashMap<ServerKey, Option<Chat>>,
    /// By server, `None` for 我的表情.
    pub stickers: HashMap<Option<ServerKey>, Vec<ShownSticker>>,
    pub audio: Audio,
    pub talk: Talk,
    /// The last `Update::Meter`.
    pub meter: Option<MicLevel>,
    /// The answers to `CreateInvite`, oldest first.
    pub invites: Vec<Invite>,
    /// The last answer to `ListMembers`.
    pub members: Option<Vec<MemberInfo>>,
    /// Each image the core could not use, oldest first.
    pub bad_images: Vec<ImageError>,
    /// The answers to `FetchFile`, oldest first.
    pub fetched: Vec<(Hash, Result<PathBuf, Unfetched>)>,
    /// The answers to `AddAddress`, by request.
    pub added: HashMap<u64, Result<ServerKey, Failure>>,
    /// The last answer to a ban request.
    pub bans: Option<Vec<Ban>>,
    /// The last answer to `ListInvites` or `RevokeInvite`.
    pub open_invites: Option<Vec<InviteInfo>>,
    /// The server's last word of its extensions.
    pub extensions: Option<Vec<ExtensionInfo>>,
    /// The answers to `CreateExtensionLink`, by request.
    pub extension_links: HashMap<u64, Result<Invite, Denied>>,
    /// The newest stats of each server's shares.
    pub stats: HashMap<ServerKey, ShareStats>,
    /// What the last run kept, as told at the start.
    pub drafts: Vec<(ServerKey, ChannelId, Draft)>,
}

impl User {
    /// A client with its config in `dir`, named `name`, with `servers`
    /// saved and the first chosen for the mic.
    pub fn start(dir: &Path, name: &str, servers: &[&TestServer]) -> Self {
        Self::start_with(dir, name, servers, ())
    }

    /// As `start`, with `video` to share and watch with.
    pub fn start_with(dir: &Path, name: &str, servers: &[&TestServer], video: impl Video) -> Self {
        let user = Self::open_with(dir, video);
        user.act(Action::SetName(name.into()));
        for server in servers {
            user.act(server.add());
        }
        if let Some(first) = servers.first() {
            user.act(Action::SetActive(first.key()));
        }
        user
    }

    /// A client on `dir` as it was left.
    pub fn open(dir: &Path) -> Self {
        Self::open_with(dir, ())
    }

    fn open_with(dir: &Path, video: impl Video) -> Self {
        let (tx, updates) = mpsc::channel();
        let media = FakeMedia::default();
        let sink = move |update| {
            let _ = tx.send(update);
        };
        let client = Client::start(dir, Box::new(media.clone()), Arc::new(video), sink).unwrap();
        Self {
            client,
            media,
            dir: dir.to_owned(),
            updates,
            servers: Vec::new(),
            settings: None,
            chats: HashMap::new(),
            stickers: HashMap::new(),
            audio: Audio::default(),
            talk: Talk::default(),
            meter: None,
            invites: Vec::new(),
            members: None,
            bad_images: Vec::new(),
            fetched: Vec::new(),
            added: HashMap::new(),
            bans: None,
            open_invites: None,
            extensions: None,
            extension_links: HashMap::new(),
            stats: HashMap::new(),
            drafts: Vec::new(),
        }
    }

    pub fn act(&self, action: Action) {
        self.client.act(action);
    }

    pub fn me(&self) -> UserId {
        let key = std::fs::read(self.dir.join(howl_client::IDENTITY_FILE)).unwrap();
        UserId(*Keypair::from_private(key.try_into().unwrap()).public())
    }

    /// Reads updates until `holds` is true of the client's state.
    pub fn until(&mut self, what: &str, holds: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !holds(self) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.updates.recv_timeout(left) {
                Ok(updates) => updates.into_iter().for_each(|u| self.apply(u)),
                Err(_) => panic!("waited in vain for {what}"),
            }
        }
    }

    /// Reads updates for `wait` and checks `holds` stays true throughout.
    pub fn stays(&mut self, what: &str, wait: Duration, holds: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + wait;
        loop {
            assert!(holds(self), "no longer {what}");
            let left = deadline.saturating_duration_since(Instant::now());
            match self.updates.recv_timeout(left) {
                Ok(updates) => updates.into_iter().for_each(|u| self.apply(u)),
                Err(_) => return,
            }
        }
    }

    /// Waits until the client lets go of its sink, as it does once its
    /// thread ended.
    pub fn ended(&self) {
        while self.updates.recv_timeout(WAIT).is_ok() {}
        let left = self.updates.try_recv();
        assert!(matches!(left, Err(mpsc::TryRecvError::Disconnected)));
    }

    fn apply(&mut self, update: Update) {
        match update {
            Update::Servers(servers) => self.servers = servers,
            Update::Settings(settings) => self.settings = Some(settings),
            Update::Chat { server, chat } => {
                self.chats.insert(server, chat);
            }
            Update::Stickers { server, stickers } => {
                self.stickers.insert(server, stickers);
            }
            Update::Recalled { .. } => {}
            Update::Drafts(drafts) => self.drafts = drafts,
            Update::Audio(audio) => self.audio = audio,
            Update::Talk(talk) => self.talk = talk,
            Update::Meter(level) => self.meter = Some(level),
            Update::Invite { invite, .. } => self.invites.extend(invite.ok()),
            Update::Members { members, .. } => self.members = Some(members),
            Update::Added { request, server } => {
                self.added.insert(request, server);
            }
            Update::Bans { bans, .. } => self.bans = Some(bans),
            Update::Invites { invites, .. } => self.open_invites = Some(invites),
            Update::Extensions { extensions, .. } => self.extensions = Some(extensions),
            Update::ExtensionLink { request, link, .. } => {
                self.extension_links.insert(request, link);
            }
            Update::BadImage(why) => self.bad_images.push(why),
            Update::Fetched { file, got, .. } => self.fetched.push((file, got)),
            Update::Stats { server, stats } => {
                self.stats.insert(server, stats);
            }
        }
    }

    pub fn server(&self, key: ServerKey) -> Option<&Server> {
        self.servers.iter().find(|s| s.key == key)
    }

    pub fn room(&self, key: ServerKey) -> Option<&Room> {
        self.server(key)?.room.as_ref()
    }

    pub fn member(&self, key: ServerKey, id: UserId) -> Option<&Member> {
        self.room(key)?.members.iter().find(|m| m.id == id)
    }

    /// The channel this user is in on `key`.
    pub fn here(&self, key: ServerKey) -> ChannelId {
        let room = self.room(key).unwrap();
        self.member(key, room.me).unwrap().channel
    }

    /// The share `sharer` runs on `key`, as this user sees it.
    pub fn share_of(&self, key: ServerKey, sharer: UserId) -> Option<ShareId> {
        Some(self.member(key, sharer)?.sharing?.id)
    }

    /// Shares `source` in the channel this user is in on `key`.
    pub fn share(&self, key: ServerKey, source: ShareSource) {
        self.act(Action::Share {
            server: key,
            channel: self.here(key),
            source,
        });
    }

    /// Watches the share `sharer` runs on `key`, as this user sees it.
    pub fn watch(&self, key: ServerKey, sharer: UserId) {
        let share = self.share_of(key, sharer);
        assert!(share.is_some(), "no share to watch");
        self.act(Action::Watch { server: key, share });
    }

    /// The texts in the chat shown for `key`, oldest first, with their
    /// delivery.
    pub fn said(&self, key: ServerKey) -> Vec<(String, Delivery)> {
        let chat = self.chats.get(&key).and_then(Option::as_ref);
        let messages = chat.into_iter().flat_map(|c| &c.messages);
        messages.map(|m| (m.text.clone(), m.delivery)).collect()
    }

    pub fn status(&self, key: ServerKey) -> Option<&Status> {
        self.server(key).map(|s| &s.status)
    }

    pub fn online(&self, key: ServerKey) -> bool {
        self.status(key) == Some(&Status::Online)
    }

    pub fn connect(&mut self, key: ServerKey) {
        self.act(Action::Connect(key));
        self.until("online", |u| u.online(key));
    }
}
