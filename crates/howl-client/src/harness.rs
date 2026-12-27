//! Shared headless test harness types (`Talking`, `Pipe`, `Peer`,
//! `Extension`, `FakeVideo`, and `bootstrap_invites`) used by desktop and
//! mobile UI tests. Compiled only with the `testing` feature or for this
//! crate's own unit tests.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::{
    Action, AdminChange, CanShare, Captured, ChannelId, Client, Codec, Codecs, Decoding, Delivery,
    Encoding, Failed, Game, Heard, LayerFrame, Layout, Lens, Made, Media, Member, Message,
    NewSticker, Pick, Picked, Playing, ServerKey, ShareProblem, ShareQuality, ShareSource,
    Shareable, Sharing, Source, Status, Sticker, Still, Stopped, Token, Update, UserId, Video,
    VideoFrame,
};

/// What an extension's link asks for, which `Extension::open_with` takes:
/// the apps' tests reach the wire only through this crate.
pub use howl_proto::{Command, Wants};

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

/// Media that panics on the client's own thread once told to.
#[derive(Clone, Default)]
pub struct Dying(Arc<AtomicBool>);

impl Dying {
    pub fn die(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl Media for Dying {
    fn idle(&self) -> bool {
        let dies = self.0.load(Ordering::Relaxed);
        assert!(!dies, "the fake device's own panic");
        true
    }
}

/// A round face of `side` pixels, clear around it, its color and look by
/// `seed`; `tilt` moves its eyes.
fn drawn_face(seed: u8, side: u32, tilt: f32) -> image::RgbaImage {
    // Three prime ranges, so that no two seeds have one color.
    let part = |by: u32, range: u32| 120 + (u32::from(seed) * by % range) as u8;
    let skin = image::Rgba([part(47, 127), part(29, 113), part(83, 109), 255]);
    let ink = image::Rgba([40, 36, 48, 255]);
    image::RgbaImage::from_fn(side, side, |x, y| {
        let at = |n: u32| (n as f32 + 0.5) / side as f32 * 2.0 - 1.0;
        let (x, y) = (at(x), at(y));
        let within = |cx: f32, cy: f32, r: f32| (x - cx).hypot(y - cy) < r;
        let eye = within(-0.35 + tilt, -0.2, 0.12) || within(0.35 + tilt, -0.2, 0.12);
        let mouth = within(tilt, 0.15, 0.5) && !within(tilt, 0.02, 0.5) && y > 0.2;
        match (within(0.0, 0.0, 0.95), eye || mouth) {
            (false, _) => image::Rgba([0, 0, 0, 0]),
            (true, true) => ink,
            (true, false) => skin,
        }
    })
}

/// `drawn_face` as a PNG.
pub fn face(seed: u8, side: u32) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let face = drawn_face(seed, side, 0.0);
    face.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// `drawn_face` looking left and right, as a GIF of `frames`, 50 ms each.
pub fn moving_face(seed: u8, side: u32, frames: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut gif = image::codecs::gif::GifEncoder::new_with_speed(&mut out, 30);
    gif.set_repeat(image::codecs::gif::Repeat::Infinite)
        .unwrap();
    for n in 0..frames {
        let tilt = (n as f32 / 20.0 * std::f32::consts::TAU).sin() * 0.25;
        let delay = image::Delay::from_numer_denom_ms(50, 1);
        let face = drawn_face(seed, side, tilt);
        gif.encode_frame(image::Frame::from_parts(face, 0, 0, delay))
            .unwrap();
    }
    drop(gif);
    out
}

/// `game` with an icon and a wide picture of this device's, their color by
/// `seed`, dark on the left and light on the right.
pub fn with_art(game: Game, seed: u8) -> Game {
    let jpeg = |width: u32, height: u32| {
        let part = |by: u32, at: f32| ((u32::from(seed) * by % 156 + 100) as f32 * at) as u8;
        let image = image::RgbImage::from_fn(width, height, |x, y| {
            let at = (x + y) as f32 / (width + height) as f32;
            image::Rgb([part(47, at), part(29, at), part(83, at)])
        });
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut out)
            .encode_image(&image)
            .unwrap();
        Some(out.into())
    };
    Game {
        icon: jpeg(32, 32),
        wide: jpeg(460, 215),
        ..game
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
    chat: Arc<Mutex<Vec<Message>>>,
    mentioned: Arc<Mutex<Vec<String>>>,
    stickers: Arc<Mutex<Vec<Sticker>>>,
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
        let shown = Arc::new(Mutex::new(Vec::new()));
        let chat_of = shown.clone();
        let mentioned = Arc::new(Mutex::new(Vec::new()));
        let mentions = mentioned.clone();
        let stickers = Arc::new(Mutex::new(Vec::new()));
        let set = stickers.clone();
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
                        *chat_of.lock().unwrap() = chat.messages.clone();
                        let _ = tx.send(());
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
                        *mentions.lock().unwrap() =
                            room.mentions.iter().map(|m| m.text.clone()).collect();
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
                    Update::Stickers {
                        server: Some(s),
                        stickers,
                    } if *s == server => {
                        *set.lock().unwrap() = stickers.iter().map(|s| s.sticker).collect();
                        let _ = tx.send(());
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
            chat: shown,
            mentioned,
            stickers,
        }
    }

    pub fn invite(&self) -> Token {
        self.new_invite(false)
    }

    /// An invite that makes whoever uses it an admin, from an admin.
    pub fn admin_invite(&self) -> Token {
        self.new_invite(true)
    }

    fn new_invite(&self, admin: bool) -> Token {
        self.client.act(Action::CreateInvite {
            server: self.server,
            days: 1,
            admin,
            request: 0,
        });
        self.invites
            .recv_timeout(Duration::from_secs(10))
            .expect("peer invite")
    }

    pub fn sent(&self) -> usize {
        self.sent.load(Ordering::SeqCst)
    }

    /// The texts of the messages that mention this peer, newest first.
    pub fn mentioned(&self) -> Vec<String> {
        self.mentioned.lock().unwrap().clone()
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

    pub fn sees_in_voice(&self, name: &str) -> Option<bool> {
        self.member(name, |m| m.in_voice)
    }

    pub fn sees_name(&self, name: &str) -> bool {
        self.user(name).is_some()
    }

    pub fn sees_sharing(&self, name: &str) -> Option<Sharing> {
        self.member(name, |m| m.sharing).flatten()
    }

    pub fn sees_playing(&self, name: &str) -> Option<Playing> {
        self.member(name, |m| m.playing.clone()).flatten()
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
        drop(
            self.client
                .say(self.server, self.channel, text.into(), None, None),
        );
    }

    /// The message `text` of the chat this peer sees, once the server
    /// numbered it.
    fn said(&self, text: &str) -> Message {
        self.sees(text, |m| m.text == text)
    }

    /// The first message of the chat this peer sees that `is` it, once the
    /// server numbered it.
    fn sees(&self, what: &str, is: impl Fn(&Message) -> bool) -> Message {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let chat = self.chat.lock().unwrap();
            let said = chat.iter().find(|m| is(m) && m.seq.is_some());
            if let Some(m) = said {
                return m.clone();
            }
            drop(chat);
            let left = deadline.saturating_duration_since(Instant::now());
            let saw = self.saw.lock().unwrap().recv_timeout(left);
            assert!(saw.is_ok(), "never saw {what}");
        }
    }

    /// Replies `text` to the message `to` of the chat this peer sees.
    pub fn reply(&self, to: &str, text: &str) {
        self.reply_to(self.said(to).seq.unwrap(), text);
    }

    /// Replies `text` to the message `seq` of this peer's channel.
    pub fn reply_to(&self, seq: u64, text: &str) {
        drop((self.client).say(self.server, self.channel, text.into(), None, Some(seq)));
    }

    /// Adds the image file `image` to the server's set, as an admin, and
    /// returns its sticker once the server has it.
    pub fn add_sticker(&self, image: Vec<u8>) -> Sticker {
        let held = self.stickers.lock().unwrap().clone();
        let image = NewSticker::Image(Source::Bytes(image));
        drop(self.client.add_sticker(Some(self.server), image));
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let new = |s: &&Sticker| !held.contains(s);
            if let Some(new) = self.stickers.lock().unwrap().iter().find(new) {
                return *new;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let saw = self.saw.lock().unwrap().recv_timeout(left);
            assert!(saw.is_ok(), "the sticker never joined the set");
        }
    }

    /// The server's set, as this peer sees it, in its order.
    pub fn stickers(&self) -> Vec<Sticker> {
        self.stickers.lock().unwrap().clone()
    }

    /// Sends `sticker` to this peer's channel.
    pub fn say_sticker(&self, sticker: Sticker) {
        drop((self.client).say_sticker(self.server, self.channel, sticker, None));
    }

    /// Replies `text` to the message of `sticker` in the chat this peer sees.
    pub fn reply_to_sticker(&self, sticker: Sticker, text: &str) {
        let is = |m: &Message| m.sticker.as_ref().is_some_and(|s| s.sticker == sticker);
        self.reply_to(self.sees("the sticker", is).seq.unwrap(), text);
    }

    /// Recalls the message `text`, as its author or as an admin.
    pub fn recall(&self, text: &str) {
        self.client.act(Action::Recall(self.said(text).id));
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

/// An extension's program on its link, as `howl-bot` runs one, for the
/// apps' UI tests: they reach the wire only through this crate. It acts
/// only as told and keeps the link alive until it is dropped or the
/// server ends the link, as when an admin disables or removes it.
pub struct Extension {
    acts: tokio::sync::mpsc::UnboundedSender<howl_proto::ExtAct>,
    /// Each command it hears: the name and the whole text.
    commands: Mutex<mpsc::Receiver<(String, String)>>,
}

impl Extension {
    /// Opens the link of `me` to `server` at `addr` as the extension
    /// `name`, which asks for `scopes`, with the extension link `link`, or
    /// none for a key the server's operator granted. Returns once the
    /// server welcomed it.
    pub fn open(
        addr: SocketAddr,
        server: ServerKey,
        me: howl_proto::Keypair,
        link: Option<Token>,
        name: &str,
        scopes: crate::Scopes,
    ) -> Extension {
        let wants = howl_proto::Wants {
            api: 1,
            version: "1.0".into(),
            scopes,
            about: String::new(),
            commands: Vec::new(),
        };
        Self::open_with(addr, server, me, link, name, wants)
    }

    /// As `open`, with all its link asks for: what it says it does and
    /// its commands, too.
    pub fn open_with(
        addr: SocketAddr,
        server: ServerKey,
        me: howl_proto::Keypair,
        link: Option<Token>,
        name: &str,
        wants: howl_proto::Wants,
    ) -> Extension {
        use howl_proto::{ExtAct, ExtEvent, LinkError, Open};
        let (acts, mut told) = tokio::sync::mpsc::unbounded_channel::<ExtAct>();
        let (welcome_tx, welcome_rx) = mpsc::channel();
        let (command_tx, commands) = mpsc::channel();
        let open = Open::Extension {
            name: name.into(),
            avatar: None,
            link,
            wants,
        };
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
                let mut link = howl_proto::connect(stream, &me, &server.0).await.unwrap();
                link.send(&open).await.unwrap();
                let welcomed = match link.recv::<ExtEvent>().await {
                    Ok(ExtEvent::Welcome { .. }) => Ok(()),
                    other => Err(format!("{other:?}")),
                };
                let _ = welcome_tx.send(welcomed.clone());
                if welcomed.is_err() {
                    return;
                }
                // The server ends a link it hears nothing on.
                let mut alive = tokio::time::interval(howl_proto::PING_INTERVAL);
                loop {
                    let act = tokio::select! {
                        act = told.recv() => match act {
                            Some(act) => act,
                            None => break,
                        },
                        heard = link.recv::<ExtEvent>() => match heard {
                            Ok(ExtEvent::Chat { chat, .. }) => {
                                if let Some(c) = chat.command {
                                    let _ = command_tx.send((c.name, chat.text));
                                }
                                continue;
                            }
                            Ok(_) | Err(LinkError::Unknown(_)) => continue,
                            Err(_) => break,
                        },
                        _ = alive.tick() => ExtAct::Ping,
                    };
                    if link.send(&act).await.is_err() {
                        break;
                    }
                }
            });
        });
        let welcomed = welcome_rx.recv_timeout(Duration::from_secs(10));
        if let Err(why) = welcomed.expect("the server's answer") {
            panic!("{name} not welcomed: {why}");
        }
        Extension {
            acts,
            commands: Mutex::new(commands),
        }
    }

    /// The next command it hears within 10 s, as its name and the
    /// message's text; `None` when none comes.
    pub fn command(&self) -> Option<(String, String)> {
        let commands = self.commands.lock().unwrap();
        commands.recv_timeout(Duration::from_secs(10)).ok()
    }

    /// Says `text` in `channel`, as `CHAT_WRITE` lets it.
    pub fn say(&self, channel: ChannelId, text: &str) {
        self.say_with(channel, text, Vec::new());
    }

    /// Says `text` in `channel`, its `@name` naming `user`.
    pub fn mention(&self, channel: ChannelId, text: &str, user: UserId, name: &str) {
        let at = text.find(&format!("@{name}")).expect("the text names them");
        let mention = howl_proto::Mention {
            user,
            start: u16::try_from(at).unwrap(),
            end: u16::try_from(at + 1 + name.len()).unwrap(),
        };
        self.say_with(channel, text, vec![mention]);
    }

    fn say_with(&self, channel: ChannelId, text: &str, mentions: Vec<howl_proto::Mention>) {
        let _ = self.acts.send(howl_proto::ExtAct::Say {
            re: 0,
            channel,
            say_id: howl_proto::SayId::generate(),
            text: text.into(),
            mentions,
        });
    }
}

/// A TCP pipe to a server that can drop outbound client bytes and cut links.
pub struct Pipe {
    pub addr: SocketAddr,
    held: Arc<AtomicBool>,
    blocked: Arc<AtomicBool>,
    links: Arc<Mutex<Vec<TcpStream>>>,
    accepted: Arc<AtomicUsize>,
}

impl Pipe {
    /// An address no server answers at, for as long as this lives. It keeps
    /// its port: one that a test let go of may go to another test's server.
    pub fn dead() -> Pipe {
        let pipe = Pipe::to(SocketAddr::from(([127, 0, 0, 1], 0)));
        pipe.cut(true);
        pipe
    }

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
                // Held from the look at `blocked` on: a cut meanwhile would
                // miss a link that is not listed yet.
                let mut all = l.lock().unwrap();
                if b.load(Ordering::SeqCst) {
                    let _ = client.shutdown(Shutdown::Both);
                    continue;
                }
                let Ok(upstream) = TcpStream::connect(server) else {
                    continue;
                };
                a.fetch_add(1, Ordering::SeqCst);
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
    no_encoder: Arc<AtomicBool>,
    system_too_old: bool,
    pub watches: Arc<AtomicUsize>,
    watching: Arc<AtomicUsize>,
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
    turned: Arc<AtomicBool>,
    still: Option<(u32, u32)>,
}

impl FakeVideo {
    /// Turns the phone it shares from: the picture of a share, also of
    /// one that runs, changes between upright and lying.
    pub fn turn(&self) {
        self.turned.fetch_xor(true, Ordering::Relaxed);
    }

    /// Gives a picture of this size for each keyframe, not one of 480 by
    /// 270.
    pub fn with_still(self, width: u32, height: u32) -> Self {
        let still = Some((width, height));
        Self { still, ..self }
    }

    /// Gives no picture, as a device whose decoder fails.
    pub fn without_still(self) -> Self {
        self.with_still(0, 0)
    }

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
            no_encoder: Arc::new(true.into()),
            ..Self::default()
        }
    }

    /// The encoder of a device made `without_encoder` was only busy.
    pub fn encoder_is_free(&self) {
        self.no_encoder.store(false, Ordering::Relaxed);
    }

    pub fn on_old_windows() -> Self {
        Self {
            no_encoder: Arc::new(true.into()),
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

    /// Whether a decoder of a watched share is there.
    pub fn watching(&self) -> bool {
        self.watching.load(Ordering::Relaxed) > 0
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

/// A decoder for the screen of a watch or of the preview.
struct FakeScreen {
    decoder: FakeDecoder,
    held: Arc<AtomicUsize>,
}

impl Decoding for FakeScreen {
    fn decode(&mut self, frame: VideoFrame) {
        self.decoder.decode(frame);
    }

    fn skim(&mut self, frame: VideoFrame) -> bool {
        self.decoder.skim(frame)
    }
}

impl Drop for FakeScreen {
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

    fn still_of(&self, _: &VideoFrame, _: (u32, u32)) -> Option<Still> {
        let (width, height) = self.still.unwrap_or((480, 270));
        (width > 0).then(|| Still {
            width,
            height,
            rgba: vec![128; (width * height * 4) as usize].into(),
        })
    }

    fn encodes(&self) -> Codecs {
        if self.no_encoder.load(Ordering::Relaxed) {
            return Codecs::default();
        }
        [Codec::H264].into_iter().collect()
    }

    fn decodes(&self) -> Codecs {
        [Codec::H264].into_iter().collect()
    }

    fn can_share(&self) -> CanShare {
        CanShare {
            screen: !self.no_encoder.load(Ordering::Relaxed),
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

    /// As the apps keep.
    fn rewinds(&self) -> Option<usize> {
        Some(if self.mobile { 16 << 20 } else { 64 << 20 })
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
        let turned = self.turned.clone();
        std::thread::spawn(move || {
            let mut lies = false;
            while !done.load(Ordering::Relaxed) {
                if turned.load(Ordering::Relaxed) != lies {
                    lies = !lies;
                    keyed.store(true, Ordering::Relaxed);
                    out(Ok(Made::Again));
                }
                let keyframe = keyed.swap(false, Ordering::Relaxed);
                for (layer, &(w, h)) in sizes.iter().enumerate() {
                    let size = if lies { (h, w) } else { (w, h) };
                    let data = match keyframe {
                        true => keyframe_of(size, 4_000),
                        false => vec![7; 800],
                    };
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
        self.watching.fetch_add(1, Ordering::Relaxed);
        Box::new(FakeScreen {
            decoder: FakeDecoder(self.decoded.clone()),
            held: self.watching.clone(),
        })
    }

    fn preview(&self, _: Failed) -> Box<dyn Decoding> {
        self.previews.fetch_add(1, Ordering::Relaxed);
        Box::new(FakeScreen {
            decoder: FakeDecoder(self.previewed.clone()),
            held: self.previews.clone(),
        })
    }

    fn hear(&self, _: &ShareSource, _: Heard) -> Option<Box<dyn Send>> {
        self.hearing.fetch_add(1, Ordering::Relaxed);
        Some(Box::new(FakeHearing(self.hearing.clone())))
    }
}

/// A keyframe of `len` bytes or a little more that no decoder can show,
/// but that names its picture's `size`, each side even, in a real H.264
/// sequence parameter set.
pub fn keyframe_of(size: (u32, u32), len: usize) -> Vec<u8> {
    let mut bits = Vec::new();
    // Exp-Golomb, unsigned.
    let ue = |bits: &mut Vec<bool>, v: u32| {
        let len = (v + 1).ilog2();
        bits.extend((0..len).map(|_| false));
        bits.extend((0..=len).rev().map(|n| (v + 1) >> n & 1 == 1));
    };
    // The id, the frame number's length, the picture order's kind, the
    // reference frames.
    for v in [0, 0, 2, 1] {
        ue(&mut bits, v);
    }
    bits.push(false);
    let blocks = |side: u32| side.div_ceil(16);
    ue(&mut bits, blocks(size.0) - 1);
    ue(&mut bits, blocks(size.1) - 1);
    // Whole frames, no inference, cropped.
    bits.extend([true, false, true]);
    for v in [
        0,
        (blocks(size.0) * 16 - size.0) / 2,
        0,
        (blocks(size.1) * 16 - size.1) / 2,
    ] {
        ue(&mut bits, v);
    }
    // No usability information, and the stop bit.
    bits.extend([false, true]);
    let mut data = vec![0, 0, 0, 1, 0x67, 66, 0, 40];
    data.extend(bits.chunks(8).map(|byte| {
        let at = |n: usize| u8::from(byte.get(n) == Some(&true)) << (7 - n);
        (0..8).map(at).sum::<u8>()
    }));
    data.extend([0, 0, 0, 1, 0x65]);
    data.resize(len.max(data.len()), 7);
    data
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
