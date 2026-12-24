//! A local server, scripted peers, and the phone's media as a test drives
//! it, so the app runs against real state.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub use howl_client::harness::Talking;
use howl_client::harness::{Peer as InnerPeer, Pipe as InnerPipe, bootstrap_invites};
use howl_client::{
    Action, AudioDevice, AudioEvent, AudioPlayback, ChannelId, Choice, Client, Cue, Media,
    MicLevel, ServerKey, ShareSource, Token, UserId, Video,
};
use howl_server::Keypair;
use howl_ui::media::Silent;
use nsh_core::platform::Os;

pub mod video {
    pub use howl_client::harness::FakeVideo;
}

/// Member invites each test server made at its start, for `invite`.
static INVITES: OnceLock<Mutex<HashMap<ServerKey, VecDeque<Token>>>> = OnceLock::new();

fn pool() -> &'static Mutex<HashMap<ServerKey, VecDeque<Token>>> {
    INVITES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// One member invite to a server that `server` or
/// `stoppable_server` started.
pub fn invite(key: ServerKey) -> Token {
    pool()
        .lock()
        .unwrap()
        .get_mut(&key)
        .and_then(VecDeque::pop_front)
        .expect("the server has a member invite left")
}

fn set_up(addr: SocketAddr, key: ServerKey, admin: Token, name: &str, count: usize) {
    let dir = tempfile::tempdir().unwrap();
    let tokens = bootstrap_invites(dir.path(), addr, key, admin, name, count);
    // The admin's link ends before a test user's room lists the members.
    pool().lock().unwrap().insert(key, tokens);
}

pub const CHANNELS: [&str; 4] = ["大厅", "游戏开黑", "自习室", "闲聊"];

/// The id of `CHANNELS[at]`: a new server numbers the channels it is
/// given from 1, in their order.
pub fn id_of(at: u16) -> ChannelId {
    ChannelId(u32::from(at) + 1)
}

/// Starts a server named `name` on a free local port, on a thread of its
/// own, and returns the invite link to it.
pub fn server(name: &str) -> (String, ServerKey) {
    let (link, key, stop) = stoppable_server(name);
    std::mem::forget(stop);
    (link, key)
}

/// The link to a server behind a network that blocks UDP: `link`, by way
/// of a port that passes TCP and drops every datagram.
#[allow(dead_code)]
pub fn without_udp(link: &str) -> String {
    use std::net::{TcpListener, TcpStream, UdpSocket};
    let mut invite = howl_ui::invite::Invite::parse(link).unwrap();
    let server = invite.addr.clone();
    let (port, udp) = loop {
        let port = TcpListener::bind("127.0.0.1:0").unwrap();
        // Another socket may hold this port number for UDP.
        if let Ok(udp) = UdpSocket::bind(port.local_addr().unwrap()) {
            break (port, udp);
        }
    };
    invite.addr = port.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        let _udp = udp;
        for app in port.incoming().flatten() {
            let up = TcpStream::connect(&server).unwrap();
            for (mut from, mut to) in [
                (app.try_clone().unwrap(), up.try_clone().unwrap()),
                (up, app),
            ] {
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut from, &mut to);
                    let _ = to.shutdown(std::net::Shutdown::Both);
                });
            }
        }
    });
    invite.link()
}

/// `server`, with `people` invites besides the link's, for a crowd larger
/// than a test's.
#[allow(dead_code)]
pub fn crowded_server(name: &str, people: usize) -> (String, ServerKey) {
    let (link, key, stop) = serve(name, people + 1);
    std::mem::forget(stop);
    (link, key)
}

/// A server that stops, its sockets closed, when the sender is used or
/// dropped. Its link carries a member invite.
pub fn stoppable_server(name: &str) -> (String, ServerKey, tokio::sync::oneshot::Sender<()>) {
    // Below the server's request burst, so the admin's link ends at once.
    serve(name, 6)
}

/// A server whose link makes the user who joins with it its one admin:
/// no one else holds an admin's rights or an invite, and no one named it.
#[allow(dead_code)]
pub fn admin_server() -> String {
    admin_granting(None).0
}

/// `admin_server`, with `granted` registered, so its program comes in
/// with `Extension::open` and no link; and its key.
#[allow(dead_code)]
pub fn admin_bot_server(granted: Granted) -> (String, ServerKey) {
    admin_granting(Some(granted))
}

fn admin_granting(granted: Option<Granted>) -> (String, ServerKey) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async move {
            let channels = CHANNELS.iter().map(|c| c.to_string()).collect();
            let mut server = howl_server::Server::bind(
                "127.0.0.1:0",
                Keypair::generate(),
                channels,
                ":memory:".as_ref(),
            )
            .await
            .unwrap();
            let admin = server.admin_invite(false).unwrap().unwrap();
            if let Some((id, name, scopes)) = granted {
                server.grant_extension(id, name, scopes).unwrap();
            }
            let key = ServerKey(server.public_key());
            tx.send((server.local_addr().unwrap(), key, admin)).unwrap();
            run_or_exit(server, std::future::pending()).await;
        });
    });
    let (addr, key, admin): (SocketAddr, ServerKey, Token) = rx.recv().unwrap();
    let link = howl_ui::invite::Invite {
        addr: addr.to_string(),
        key,
        token: Some(admin),
        channel: None,
    }
    .link();
    (link, key)
}

/// A server whose `admin` link makes the user who joins with it its one
/// admin, with a member's link for each of `people`. No one named it.
#[allow(dead_code)]
pub fn staffed_server(people: usize) -> (String, Vec<String>) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async move {
            let channels = CHANNELS.iter().map(|c| c.to_string()).collect();
            let mut server = howl_server::Server::bind(
                "127.0.0.1:0",
                Keypair::generate(),
                channels,
                ":memory:".as_ref(),
            )
            .await
            .unwrap();
            let admin = server.admin_invite(false).unwrap().unwrap();
            let members = server.member_invites(people).unwrap();
            let key = ServerKey(server.public_key());
            tx.send((server.local_addr().unwrap(), key, admin, members))
                .unwrap();
            run_or_exit(server, std::future::pending()).await;
        });
    });
    let (addr, key, admin, members) = rx.recv().unwrap();
    let link = |token| {
        howl_ui::invite::Invite {
            addr: addr.to_string(),
            key,
            token: Some(token),
            channel: None,
        }
        .link()
    };
    (link(admin), members.into_iter().map(link).collect())
}

/// A server whose operator registered the extension `name`, which no
/// admin approved and whose program never connected, and the link of one
/// member to it. No one named it.
#[allow(dead_code)]
pub fn extension_server(name: &str) -> String {
    let name = name.to_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async move {
            let channels = CHANNELS.iter().map(|c| c.to_string()).collect();
            let mut server = howl_server::Server::bind(
                "127.0.0.1:0",
                Keypair::generate(),
                channels,
                ":memory:".as_ref(),
            )
            .await
            .unwrap();
            let id = *Keypair::generate().public();
            let scopes = howl_server::Scopes::PRESENCE | howl_server::Scopes::CHAT_MENTIONS;
            server.grant_extension(id, &name, scopes).unwrap();
            let member = server.member_invites(1).unwrap().remove(0);
            let key = ServerKey(server.public_key());
            tx.send((server.local_addr().unwrap(), key, member))
                .unwrap();
            run_or_exit(server, std::future::pending()).await;
        });
    });
    let (addr, key, member): (SocketAddr, ServerKey, Token) = rx.recv().unwrap();
    howl_ui::invite::Invite {
        addr: addr.to_string(),
        key,
        token: Some(member),
        channel: None,
    }
    .link()
}

/// A server that lets anyone in by its address alone, on `addr`: a free
/// port for `127.0.0.1:0`, or one a stopped server let go of, which may
/// take a moment to come free. No one named it. Returns its address.
#[allow(dead_code)]
pub fn open_server(addr: &str) -> String {
    let addr = addr.to_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async move {
            let channels: Vec<String> = CHANNELS.iter().map(|c| c.to_string()).collect();
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut server = loop {
                let bound = howl_server::Server::bind(
                    addr.as_str(),
                    Keypair::generate(),
                    channels.clone(),
                    ":memory:".as_ref(),
                )
                .await;
                match bound {
                    Ok(server) => break server,
                    Err(e) if Instant::now() > deadline => panic!("{addr} stays taken: {e}"),
                    Err(_) => tokio::task::yield_now().await,
                }
            };
            server.set_open(true).unwrap();
            tx.send(server.local_addr().unwrap()).unwrap();
            run_or_exit(server, std::future::pending()).await;
        });
    });
    rx.recv().unwrap().to_string()
}

/// A person named `name` who joins the server at `addr` by its address
/// alone, as an open server lets them.
#[allow(dead_code)]
pub fn join_by_address(dir: &Path, addr: &str, name: &str) -> Client {
    let client = Client::start(dir, Box::new(()), Arc::new(()), |_| {}).unwrap();
    client.act(Action::SetName(name.into()));
    client.act(Action::AddAddress {
        addr: addr.into(),
        channel: None,
        name: None,
        request: 1,
    });
    client
}

/// An extension the server's operator registers before it starts: its
/// key, its name and what it may do. Its link needs no extension link.
pub type Granted = (howl_server::PublicKey, &'static str, howl_server::Scopes);

/// `server`, with each of `granted` registered, so its program comes in
/// with `Extension::open` and no link.
#[allow(dead_code)]
pub fn bot_server(name: &str, granted: Vec<Granted>) -> (String, ServerKey) {
    let (link, key, stop) = serve_granting(name, 6, granted, &CHANNELS);
    std::mem::forget(stop);
    (link, key)
}

/// `server`, with `channels` in place of `CHANNELS`.
#[allow(dead_code)]
pub fn server_of(name: &str, channels: &[&str]) -> (String, ServerKey) {
    let (link, key, stop) = serve_granting(name, 6, Vec::new(), channels);
    std::mem::forget(stop);
    (link, key)
}

/// A server named `name`, with `invites` member invites: the link's and
/// `invite`'s.
fn serve(name: &str, invites: usize) -> (String, ServerKey, tokio::sync::oneshot::Sender<()>) {
    serve_granting(name, invites, Vec::new(), &CHANNELS)
}

/// `serve`, with each of `granted` registered and `channels`.
fn serve_granting(
    name: &str,
    invites: usize,
    granted: Vec<Granted>,
    channels: &[&str],
) -> (String, ServerKey, tokio::sync::oneshot::Sender<()>) {
    let channels = channels.iter().map(|c| c.to_string()).collect();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async move {
            let mut server = howl_server::Server::bind(
                "127.0.0.1:0",
                Keypair::generate(),
                channels,
                ":memory:".as_ref(),
            )
            .await
            .unwrap();
            let admin = server.admin_invite(true).unwrap().unwrap();
            for (id, name, scopes) in granted {
                server.grant_extension(id, name, scopes).unwrap();
            }
            let key = ServerKey(server.public_key());
            tx.send((server.local_addr().unwrap(), key, admin)).unwrap();
            run_or_exit(server, async {
                let _ = stopped.await;
            })
            .await;
        });
    });
    let (addr, key, admin): (SocketAddr, ServerKey, Token) = rx.recv().unwrap();
    set_up(addr, key, admin, name, invites);
    let invite = howl_ui::invite::Invite {
        addr: addr.to_string(),
        key,
        token: Some(invite(key)),
        channel: None,
    };
    (invite.link(), key, stop)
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

/// Media that sends a packet every 20 ms frame, as a person who keeps
/// What a test makes the phone's system say, each choice the app opened
/// the microphone and speaker with, and the cues it played.
#[derive(Clone, Default)]
pub struct System {
    says: Arc<Mutex<VecDeque<AudioEvent>>>,
    choices: Arc<Mutex<Vec<Choice>>>,
    cues: Arc<Mutex<Vec<Cue>>>,
    metering: Arc<AtomicBool>,
    loopback: Arc<AtomicBool>,
}

#[allow(dead_code)]
impl System {
    /// The phone's media: it plays and records nothing, shows a peer's
    /// speech as `Silent` does, and opens on the system's route. On
    /// Android the output chosen carries the microphone, as there.
    pub fn media(&self, os: Os) -> Box<dyn Media> {
        self.media_where(os == Os::Android)
    }

    /// `media`, with an output that carries the microphone or not, on
    /// either system.
    pub fn media_where(&self, output_carries_mic: bool) -> Box<dyn Media> {
        Box::new(Phone {
            silent: Silent::default(),
            system: self.clone(),
            output_carries_mic,
        })
    }

    pub fn say(&self, event: AudioEvent) {
        self.says.lock().unwrap().push_back(event);
    }

    pub fn opens(&self) -> usize {
        self.choices.lock().unwrap().len()
    }

    /// The choice of the last open, if any.
    pub fn choice(&self) -> Option<Choice> {
        self.choices.lock().unwrap().last().cloned()
    }

    pub fn cues(&self) -> Vec<Cue> {
        self.cues.lock().unwrap().clone()
    }

    /// Whether the app rates the microphone for a meter.
    pub fn metering(&self) -> bool {
        self.metering.load(Ordering::SeqCst)
    }

    /// Whether 试音 plays the microphone back.
    pub fn loopback(&self) -> bool {
        self.loopback.load(Ordering::SeqCst)
    }

    /// The route a phone reports once its audio runs.
    pub fn running() -> AudioEvent {
        AudioEvent::Switched {
            input: device("mic", true),
            output: device("speaker", true),
        }
    }

    /// The route moved to the phone's own loudspeaker.
    pub fn on_loudspeaker() -> AudioEvent {
        AudioEvent::Switched {
            input: device("mic", true),
            output: AudioDevice {
                playback: AudioPlayback::Loudspeaker,
                ..device("speaker", true)
            },
        }
    }

    /// The route moved to a wired headset.
    pub fn on_headset() -> AudioEvent {
        AudioEvent::Switched {
            input: device("headset-mic", true),
            output: AudioDevice {
                playback: AudioPlayback::Ear,
                ..device("headset", true)
            },
        }
    }
}

/// A device whose type does not say where it plays.
fn device(uid: &str, default: bool) -> AudioDevice {
    AudioDevice {
        uid: uid.into(),
        name: howl_client::DeviceName::Given(uid.into()),
        default,
        playback: AudioPlayback::Unknown,
    }
}

struct Phone {
    silent: Silent,
    system: System,
    output_carries_mic: bool,
}

impl Media for Phone {
    fn deliver(&mut self, speaker: u32, frame: u32, packet: &[u8]) {
        self.silent.deliver(speaker, frame, packet);
    }

    fn forget(&mut self, speaker: u32) {
        self.silent.forget(speaker);
    }

    fn hush(&mut self, speaker: u32) {
        self.silent.hush(speaker);
    }

    fn speaking(&mut self, report: &mut dyn FnMut(u32, bool)) {
        self.silent.speaking(report);
    }

    /// Lists ports as the phone does, then runs.
    fn choose(&mut self, choice: &Choice) {
        self.system.choices.lock().unwrap().push(choice.clone());
        let inputs = match self.output_carries_mic {
            true => Vec::new(),
            false => vec![device("mic", true), device("headset-mic", false)],
        };
        self.system.say(AudioEvent::Devices {
            inputs,
            outputs: vec![device("speaker", true), device("headset", false)],
        });
        self.system.say(System::running());
    }

    fn output_carries_mic(&self) -> bool {
        self.output_carries_mic
    }

    fn outputs_without_input(&self) -> &'static [&'static str] {
        if self.output_carries_mic {
            &[]
        } else {
            &["receiver"]
        }
    }

    fn events(&mut self, report: &mut dyn FnMut(AudioEvent)) {
        let said: Vec<_> = self.system.says.lock().unwrap().drain(..).collect();
        said.into_iter().for_each(report);
    }

    fn cue(&mut self, cue: Cue) {
        self.system.cues.lock().unwrap().push(cue);
    }

    fn set_metering(&mut self, on: bool) {
        self.system.metering.store(on, Ordering::SeqCst);
    }

    fn set_loopback(&mut self, on: bool) {
        self.system.loopback.store(on, Ordering::SeqCst);
    }

    /// A voice near the microphone, over the gate, while it is rated.
    fn level(&mut self) -> MicLevel {
        match self.system.metering() {
            true => MicLevel {
                db: -15,
                open: true,
            },
            false => MicLevel::default(),
        }
    }
}

pub struct Peer(InnerPeer);

impl std::ops::Deref for Peer {
    type Target = InnerPeer;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Peer {
    /// Connects a person named `name` to `channel` of the server the
    /// invite link names, with an invite of their own, talking or silent.
    pub fn join(dir: &Path, link: &str, name: &str, channel: u16, talking: bool) -> Peer {
        let token = self::invite(howl_ui::invite::Invite::parse(link).unwrap().key);
        if talking {
            return Self::join_with(dir, link, name, channel, Talking::default(), None, token);
        }
        Self::join_with(dir, link, name, channel, (), None, token)
    }

    /// `join`, silent, then shares a window from a device that encodes
    /// H.264.
    #[allow(dead_code)]
    pub fn sharing(dir: &Path, link: &str, name: &str, channel: u16) -> Peer {
        Self::sharing_on(dir, link, name, channel, video::FakeVideo::phone())
    }

    /// As `sharing`, on a device with `video`.
    #[allow(dead_code)]
    pub fn sharing_on(
        dir: &Path,
        link: &str,
        name: &str,
        channel: u16,
        video: video::FakeVideo,
    ) -> Peer {
        Self::sharing_from(dir, link, name, channel, video, ShareSource::Window(7))
    }

    /// `join`, silent, then shares `source` from the device of `video`.
    #[allow(dead_code)]
    pub fn sharing_from(
        dir: &Path,
        link: &str,
        name: &str,
        channel: u16,
        video: video::FakeVideo,
        source: ShareSource,
    ) -> Peer {
        let token = self::invite(howl_ui::invite::Invite::parse(link).unwrap().key);
        let peer = Self::join_with(dir, link, name, channel, (), Some(video), token);
        peer.client.act(Action::Share {
            server: peer.server,
            channel: peer.channel,
            source,
        });
        peer
    }

    /// Connects a silent person named `name` to the first channel with the
    /// invite `link` carries, as someone this user sent it to.
    #[allow(dead_code)]
    pub fn join_by_link(dir: &Path, link: &str, name: &str) -> Peer {
        let token = howl_ui::invite::Invite::parse(link).unwrap().token;
        Peer::join_with(dir, link, name, 0, (), None, token.expect("an invite"))
    }

    fn join_with(
        dir: &Path,
        link: &str,
        name: &str,
        channel: u16,
        media: impl Media,
        video: Option<video::FakeVideo>,
        token: Token,
    ) -> Peer {
        let invite = howl_ui::invite::Invite::parse(link).unwrap();
        let video: Option<Arc<dyn Video>> = video.map(|v| Arc::new(v) as Arc<dyn Video>);
        Peer(InnerPeer::start(
            dir,
            invite.addr,
            invite.key,
            name,
            id_of(channel),
            media,
            video,
            Some(token),
            channel != 0,
        ))
    }

    #[allow(dead_code)]
    pub fn id_of(&self, name: &str) -> Option<UserId> {
        self.user(name)
    }
}

/// A TCP pipe to a server that can hold what the client sends and cut
/// every link, so a message is unconfirmed when its link drops.
#[allow(dead_code)]
pub struct Pipe {
    pub link: String,
    pub inner: InnerPipe,
}

#[allow(dead_code)]
impl Pipe {
    pub fn to(link: &str) -> Pipe {
        let mut invite = howl_ui::invite::Invite::parse(link).unwrap();
        let target: SocketAddr = invite.addr.parse().expect("socket addr");
        let inner = InnerPipe::to(target);
        invite.addr = inner.addr.to_string();
        Pipe {
            link: invite.link(),
            inner,
        }
    }

    pub fn hold(&self) {
        self.inner.hold();
    }

    pub fn cut(&self, stay_down: bool) {
        self.inner.cut(stay_down);
    }

    pub fn resume(&self) {
        self.inner.resume();
    }
}
