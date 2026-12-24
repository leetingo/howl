//! A local server and scripted peers, so the UI tests run the app against
//! real state.

#![allow(dead_code)]

pub mod drive;
pub mod keys;
pub mod notes;
pub mod path;
pub mod pictures;
pub mod steam;
pub mod tray;
pub mod video;

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use howl_client::harness::{Peer as InnerPeer, bootstrap_invites};
#[allow(unused_imports)]
pub use howl_client::harness::{Pipe, Talking};
use howl_client::{Action, ChannelId, Media, ServerKey, ShareSource, Token, Video};
use howl_desktop::{Config, Host, Invite};
use howl_server::Keypair;

pub fn drives(flows: &[&str]) {
    assert!(!flows.is_empty(), "drives() requires at least one flow");
    for flow in flows {
        assert!(
            howl_ui::flows::FLOWS.contains(flow),
            "unknown UI flow: {flow}"
        );
    }
}

static INVITES: OnceLock<Mutex<HashMap<SocketAddr, VecDeque<Token>>>> = OnceLock::new();

fn pool() -> &'static Mutex<HashMap<SocketAddr, VecDeque<Token>>> {
    INVITES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Pops one pre-minted member invite for a server started via
/// `server`, `stoppable_server`, or `server_on`.
pub fn invite(addr: SocketAddr) -> Token {
    pool()
        .lock()
        .unwrap()
        .get_mut(&addr)
        .and_then(VecDeque::pop_front)
        .expect("server has a pre-minted member invite")
}

/// Keeps `tokens` for [`invite`] to give out.
pub fn keep_invites(addr: SocketAddr, tokens: Vec<Token>) {
    pool().lock().unwrap().insert(addr, tokens.into());
}

/// The app as 林舟, joining the server at `addr` with `token`, its files
/// in `dir`.
pub fn config(
    dir: impl Into<PathBuf>,
    addr: SocketAddr,
    key: ServerKey,
    token: Option<Token>,
) -> Config {
    Config {
        host: Host::NONE,
        dir: dir.into(),
        name: Some("林舟".into()),
        server: Some(Invite {
            addr: addr.to_string(),
            key,
            token,
            channel: None,
        }),
        media: None,
        video: None,
        at_login: Box::pin(std::future::ready(false)),
        check_updates: false,
    }
}

/// The app on its first launch: no name and no server yet.
pub fn first_launch(dir: impl Into<PathBuf>) -> Config {
    Config {
        host: Host::NONE,
        dir: dir.into(),
        name: None,
        server: None,
        media: None,
        video: None,
        at_login: Box::pin(std::future::ready(false)),
        check_updates: false,
    }
}

fn set_up(addr: SocketAddr, key: ServerKey, admin: Token, name: &str, count: usize) {
    let dir = tempfile::tempdir().unwrap();
    let tokens = bootstrap_invites(dir.path(), addr, key, admin, name, count);
    pool().lock().unwrap().insert(addr, tokens);
}

pub const CHANNELS: [&str; 4] = ["大厅", "游戏开黑", "自习室", "闲聊"];

/// The id of `CHANNELS[at]`: a new server numbers the channels it is
/// given from 1, in their order.
pub fn id_of(at: u16) -> ChannelId {
    ChannelId(u32::from(at) + 1)
}

/// The name each test server's first admin gives it, unless a test asks
/// for another.
const NAME: &str = "杭州";

/// Starts a server named 杭州 on a free local port, on a thread of its
/// own, and returns where it listens and its key.
pub fn server() -> (SocketAddr, ServerKey) {
    named_server(NAME)
}

/// `server`, named `name`.
pub fn named_server(name: &str) -> (SocketAddr, ServerKey) {
    let (addr, keys, stop, _) = serve(
        "127.0.0.1:0",
        Keypair::generate(),
        Path::new(":memory:"),
        Some(name),
    );
    std::mem::forget(stop);
    (addr, ServerKey(*keys.public()))
}

/// A server that stops, its sockets closed, when the sender is used or
/// dropped.
pub fn stoppable_server() -> (SocketAddr, ServerKey, tokio::sync::oneshot::Sender<()>) {
    let (addr, keys, stop) = server_on("127.0.0.1:0", Keypair::generate(), Path::new(":memory:"));
    (addr, ServerKey(*keys.public()), stop)
}

/// A server whose 大厅 already holds `said`, oldest first: who, when in
/// Unix ms, and what, as if they wrote it before the app started. The
/// server stops as `stoppable_server`'s does; the database lives as long
/// as the returned folder.
pub fn server_with_history(
    said: &[(&str, u64, &str)],
) -> (
    SocketAddr,
    ServerKey,
    tokio::sync::oneshot::Sender<()>,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    // The server makes the schema; the rows go in while it is down, and
    // it loads them as it starts again.
    // The database's lock holds until the first server is gone.
    let (_, keys, stop, first) = serve("127.0.0.1:0", Keypair::generate(), &db, None);
    drop(stop);
    first.join().unwrap();
    let mut store = rusqlite::Connection::open(&db).unwrap();
    store.busy_timeout(Duration::from_secs(5)).unwrap();
    let rows = store.transaction().unwrap();
    for (seq, (name, at, text)) in (1_i64..).zip(said) {
        let sender = [name.len() as u8; 32];
        // As the server stamps a member's message: one color per sender,
        // so the seeded authors do not all wear the first color.
        let color = u8::from(howl_client::Color::of(&sender));
        rows.execute(
            "INSERT INTO chat (id, channel, sender, name, color, at, text, say_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                seq,
                id_of(0).0,
                &sender[..],
                name,
                color,
                *at as i64,
                text,
                &[seq as u8; 6][..]
            ],
        )
        .unwrap();
    }
    rows.commit().unwrap();
    drop(store);
    let (addr, keys, stop) = server_on("127.0.0.1:0", keys, &db);
    (addr, ServerKey(*keys.public()), stop, dir)
}

/// Starts a closed (members-only) server on a free local port and returns
/// its address, key, and one-time startup admin invite token.
pub fn members_only_server() -> (SocketAddr, ServerKey, Token) {
    let (addr, key, admin, _) = members_only_server_with(0);
    (addr, key, admin)
}

/// `members_only_server`, with `invites` member invites the
/// server made itself, so no admin request of the app's goes to them: a
/// link passes on only `MANAGE_BURST` such requests at once, and then one
/// in each `MANAGE_REFILL`.
pub fn members_only_server_with(invites: usize) -> (SocketAddr, ServerKey, Token, Vec<Token>) {
    members_only_server_granting(invites, None)
}

/// An extension the server's operator registers before it starts: its
/// key, its name and what it may do. Its link needs no extension link,
/// and members see it as no admin approved it.
pub type Granted = (howl_server::PublicKey, &'static str, howl_client::Scopes);

/// `members_only_server_with`, with `granted` registered.
pub fn members_only_server_granting(
    invites: usize,
    granted: Option<Granted>,
) -> (SocketAddr, ServerKey, Token, Vec<Token>) {
    let (addr, key, admin, members, _) =
        members_only_server_linking(invites, granted.into_iter().collect(), 0);
    (addr, key, admin, members)
}

/// `members_only_server_granting`, with each of `granted` registered and
/// `links` extension links the
/// server's operator made, each of which registers one extension that
/// waits for an admin.
pub fn members_only_server_linking(
    invites: usize,
    granted: Vec<Granted>,
    links: usize,
) -> (SocketAddr, ServerKey, Token, Vec<Token>, Vec<Token>) {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    std::mem::forget(stop);
    let keys = Keypair::generate();
    let pubkey = ServerKey(*keys.public());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async move {
            let channels = CHANNELS.iter().map(|c| c.to_string()).collect();
            let mut server =
                howl_server::Server::bind("127.0.0.1:0", keys, channels, ":memory:".as_ref())
                    .await
                    .unwrap();
            let admin = server.admin_invite(false).unwrap().unwrap();
            let members = server.member_invites(invites).unwrap();
            for (id, name, scopes) in granted {
                server.grant_extension(id, name, scopes).unwrap();
            }
            let links = (0..links)
                .map(|_| server.extension_link().unwrap())
                .collect::<Vec<_>>();
            tx.send((server.local_addr().unwrap(), admin, members, links))
                .unwrap();
            run_or_exit(server, async {
                let _ = stopped.await;
            })
            .await;
        });
    });
    let (addr, admin, members, links) = rx.recv().unwrap();
    (addr, pubkey, admin, members, links)
}

/// Starts an open server, one anyone with its address joins without an
/// invite, on a free local port, and returns where it listens and its
/// key. No admin names it, so it goes by its host.
pub fn open_server() -> (SocketAddr, ServerKey) {
    open_server_on("127.0.0.1:0")
}

/// `open_server` on `addr`, with a key of its own: at the address of a
/// server gone, another server.
pub fn open_server_on(addr: &str) -> (SocketAddr, ServerKey) {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    std::mem::forget(stop);
    let keys = Keypair::generate();
    let key = ServerKey(*keys.public());
    let addr = addr.to_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async move {
            let channels = CHANNELS.iter().map(|c| c.to_string()).collect();
            let mut server = howl_server::Server::bind(&addr, keys, channels, ":memory:".as_ref())
                .await
                .unwrap();
            server.set_open(true).unwrap();
            tx.send(server.local_addr().unwrap()).unwrap();
            run_or_exit(server, async {
                let _ = stopped.await;
            })
            .await;
        });
    });
    (rx.recv().unwrap(), key)
}

/// A server named 杭州 on `addr` with `keys` and its chat in `db`, with
/// member invites for `invite(addr)`: the same server again after a stop.
pub fn server_on(
    addr: &str,
    keys: Keypair,
    db: &Path,
) -> (SocketAddr, Keypair, tokio::sync::oneshot::Sender<()>) {
    server_on_db(addr, keys, db, true)
}

/// Like `server_on`; only with `mint` does a bootstrap admin name the
/// server and make the invites, so a restart on the same `db` adds no
/// member.
pub fn server_on_db(
    addr: &str,
    keys: Keypair,
    db: &Path,
    mint: bool,
) -> (SocketAddr, Keypair, tokio::sync::oneshot::Sender<()>) {
    let (addr, keys, stop, _) = serve(addr, keys, db, mint.then_some(NAME));
    (addr, keys, stop)
}

/// `server_on_db`, with the thread that ends once the server stopped and
/// let go of `db`. With `name`, a bootstrap admin names the server and
/// makes the invites.
fn serve(
    addr: &str,
    keys: Keypair,
    db: &Path,
    name: Option<&str>,
) -> (
    SocketAddr,
    Keypair,
    tokio::sync::oneshot::Sender<()>,
    std::thread::JoinHandle<()>,
) {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (addr, kept, db) = (addr.to_owned(), keys.clone(), db.to_path_buf());
    let mint = name.is_some();
    let (tx, rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async move {
            let channels = CHANNELS.iter().map(|c| c.to_string()).collect();
            let mut server = howl_server::Server::bind(&addr, keys, channels, &db)
                .await
                .unwrap();
            let admin = if mint {
                server.admin_invite(true).unwrap()
            } else {
                None
            };
            tx.send((server.local_addr().unwrap(), admin)).unwrap();
            run_or_exit(server, async {
                let _ = stopped.await;
            })
            .await;
        });
    });
    let (bound, admin) = rx.recv().unwrap();
    if let (Some(admin), Some(name)) = (admin, name) {
        // Stay below RATE_BURST, the name, Ping and SetState included,
        // so EOF is read immediately on disconnect.
        set_up(bound, ServerKey(*kept.public()), admin, name, 6);
    }
    (bound, kept, stop, thread)
}

/// Runs `server` and ends the test process when it fails.
async fn run_or_exit(server: howl_server::Server, stop: impl Future<Output = ()>) {
    if let Err(e) = server.run(stop).await {
        let _ = writeln!(std::io::stderr(), "the test server failed: {e}");
        std::process::exit(101);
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
    pub fn join(
        dir: &Path,
        addr: SocketAddr,
        server: ServerKey,
        name: &str,
        channel: u16,
        talking: bool,
    ) -> Peer {
        Self::join_with_invite(
            dir,
            addr,
            server,
            name,
            channel,
            talking,
            Some(invite(addr)),
        )
    }

    pub fn join_with_invite(
        dir: &Path,
        addr: SocketAddr,
        server: ServerKey,
        name: &str,
        channel: u16,
        talking: bool,
        invite: Option<Token>,
    ) -> Peer {
        if talking {
            Self::start_with(
                dir,
                addr,
                server,
                name,
                channel,
                Talking::default(),
                None,
                invite,
            )
        } else {
            Self::start_with(dir, addr, server, name, channel, (), None, invite)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start_with(
        dir: &Path,
        addr: SocketAddr,
        server: ServerKey,
        name: &str,
        channel: u16,
        media: impl Media,
        video: Option<video::FakeVideo>,
        invite: Option<Token>,
    ) -> Peer {
        let video: Option<Arc<dyn Video>> = video.map(|v| Arc::new(v) as Arc<dyn Video>);
        Peer(InnerPeer::start(
            dir,
            addr.to_string(),
            server,
            name,
            id_of(channel),
            media,
            video,
            invite,
            false,
        ))
    }

    pub fn join_with_video(
        dir: &Path,
        addr: SocketAddr,
        server: ServerKey,
        name: &str,
        channel: u16,
        video: video::FakeVideo,
    ) -> Peer {
        Self::start_with(
            dir,
            addr,
            server,
            name,
            channel,
            (),
            Some(video),
            Some(invite(addr)),
        )
    }

    pub fn sharing(
        dir: &Path,
        addr: SocketAddr,
        server: ServerKey,
        name: &str,
        channel: u16,
        video: video::FakeVideo,
        source: ShareSource,
    ) -> Peer {
        let peer = Self::join_with_video(dir, addr, server, name, channel, video);
        let channel = peer.channel;
        peer.client.act(Action::Share {
            server,
            channel,
            source,
        });
        peer
    }
}
