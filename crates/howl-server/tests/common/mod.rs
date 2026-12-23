//! Helpers for more than one test binary; each uses its own share.
#![allow(dead_code)]

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use howl_proto::{
    BlobReply, BlobReq, ChannelId, ChannelRead, Chat, ClientMsg, CloseReason, ExtAct, ExtEvent,
    Hash, Hello, Keypair, Link, MAX_DATAGRAM, Open, Opener, PART, Posted, Presence, PublicKey,
    STICKERS_REV, Scopes, Sealer, ServerInfo, ServerMsg, ShareInfo, Sticker, Token, User, UserId,
    VoiceId, VoiceSetup, Wants, parse_downlink, uplink,
};
use howl_server::Server;
use howl_server::testing::run_or_exit;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpStream, UdpSocket};

/// Runs `test` on the paused clock with auto-advance held off, so that only
/// `advance` moves time. Auto-advance also jumps while loopback data is in
/// flight; tokio holds it off while a blocking task runs.
pub async fn held(test: impl Future<Output = ()>) {
    let (_running, done) = std::sync::mpsc::channel::<()>();
    let watchdog = tokio::task::spawn_blocking(move || done.recv_timeout(Duration::from_secs(10)));
    tokio::select! {
        () = test => {}
        _ = watchdog => panic!("the test hung"),
    }
}

/// Some writes, such as read marks, go to the disk after their news goes
/// out, so a test waits for them.
pub async fn wait_for(db: &Path, sql: &str) {
    let file = rusqlite::Connection::open(db).unwrap();
    for _ in 0..500 {
        let n: i64 = file.query_row(sql, [], |row| row.get(0)).unwrap();
        if n > 0 {
            return;
        }
        // The writer is a thread of its own, so this waits on the wall
        // clock: a paused clock that `held` keeps from advancing would never
        // end a `tokio::time::sleep`.
        let pause = || std::thread::sleep(Duration::from_millis(10));
        tokio::task::spawn_blocking(pause).await.unwrap();
    }
    panic!("the database never answered {sql}");
}

/// A members-only server and its startup admin invite.
pub async fn start() -> (SocketAddr, PublicKey, Token) {
    start_with(&["Lobby"]).await
}

pub async fn start_with(channels: &[&str]) -> (SocketAddr, PublicKey, Token) {
    start_at(channels, Path::new(":memory:")).await
}

pub async fn start_at(channels: &[&str], db: &Path) -> (SocketAddr, PublicKey, Token) {
    let mut server = bind(channels, db).await;
    let admin = server.admin_invite(true).unwrap().unwrap();
    let (addr, key) = serve(server);
    (addr, key, admin)
}

pub async fn bind(channels: &[&str], db: &Path) -> Server {
    let channels = channels.iter().map(|c| c.to_string()).collect();
    Server::bind("127.0.0.1:0", Keypair::generate(), channels, db)
        .await
        .unwrap()
}

/// Runs a server until the test ends, on the test's runtime, so that a
/// paused clock reaches its timers.
pub fn serve(server: Server) -> (SocketAddr, PublicKey) {
    let addr = server.local_addr().unwrap();
    let key = server.public_key();
    tokio::spawn(run_or_exit(server, std::future::pending()));
    (addr, key)
}

/// A server that a test stops.
pub struct Running {
    stop: tokio::sync::oneshot::Sender<()>,
    run: tokio::task::JoinHandle<io::Result<()>>,
}

impl Running {
    /// Returns once the server has stopped, with what it reported.
    pub async fn stop(self) -> io::Result<()> {
        self.stop.send(()).unwrap();
        self.run.await.unwrap()
    }
}

/// A members-only server that a test stops, with an admin invite.
pub async fn start_running(
    channels: &[&str],
    db: &Path,
) -> (SocketAddr, PublicKey, Token, Running) {
    let mut server = bind(channels, db).await;
    let admin = server.admin_invite(true).unwrap().unwrap();
    let (addr, key, running) = run(server);
    (addr, key, admin, running)
}

pub fn run(server: Server) -> (SocketAddr, PublicKey, Running) {
    let addr = server.local_addr().unwrap();
    let key = server.public_key();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let run = tokio::spawn(server.run(async {
        let _ = stopped.await;
    }));
    (addr, key, Running { stop, run })
}

pub fn open(name: &str, invite: Option<Token>) -> Open {
    Open::Session {
        name: name.to_owned(),
        avatar: None,
        invite,
        off: false,
        channel: None,
        recalled: 0,
    }
}

pub async fn handshake(server: SocketAddr, key: &PublicKey, me: &Keypair) -> Link<TcpStream> {
    handshake_as(server, key, me, Hello::ours()).await
}

/// As `handshake`, as a build that says `hello`.
pub async fn handshake_as(
    server: SocketAddr,
    key: &PublicKey,
    me: &Keypair,
    hello: Hello,
) -> Link<TcpStream> {
    let stream = TcpStream::connect(server).await.unwrap();
    howl_proto::connect_as(stream, me, key, hello)
        .await
        .unwrap()
}

/// The hello of the last release of wire revision `rev`, as it says it.
pub fn released(rev: u16) -> Hello {
    let release = (howl_proto::RELEASES.iter().rev())
        .find(|r| r.rev == rev)
        .expect("a release of that revision");
    let first = howl_proto::RELEASES.iter().find(|r| r.rev == rev).unwrap();
    Hello {
        rev,
        min_rev: rev,
        version: release.version,
        min_version: first.version,
    }
}

/// A stream that holds back what is sent while `cork` is set and writes it
/// all at the next send after, so the server reads those messages together.
/// Over loopback, messages sent one by one may reach the server one by one.
pub struct Corked {
    stream: TcpStream,
    cork: Arc<AtomicBool>,
    held: Vec<u8>,
}

pub struct CorkedLink {
    pub link: Link<Corked>,
    cork: Arc<AtomicBool>,
}

pub async fn corked(server: SocketAddr, key: &PublicKey, me: &Keypair) -> CorkedLink {
    let cork = Arc::new(AtomicBool::new(false));
    let stream = Corked {
        stream: TcpStream::connect(server).await.unwrap(),
        cork: cork.clone(),
        held: Vec::new(),
    };
    let link = howl_proto::connect(stream, me, key).await.unwrap();
    CorkedLink { link, cork }
}

impl CorkedLink {
    /// Sends `open` and then `msgs` so that the server reads them together.
    pub async fn send_together(&mut self, open: &Open, msgs: &[ClientMsg]) {
        self.cork.store(true, Ordering::Relaxed);
        self.link.send(open).await.unwrap();
        for (n, msg) in msgs.iter().enumerate() {
            if n + 1 == msgs.len() {
                self.cork.store(false, Ordering::Relaxed);
            }
            self.link.send(msg).await.unwrap();
        }
    }
}

impl AsyncRead for Corked {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for Corked {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.get_mut().held.extend_from_slice(data);
        Poll::Ready(Ok(data.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let me = self.get_mut();
        if me.cork.load(Ordering::Relaxed) {
            return Poll::Ready(Ok(()));
        }
        while !me.held.is_empty() {
            let n = ready!(Pin::new(&mut me.stream).poll_write(cx, &me.held))?;
            me.held.drain(..n);
        }
        Pin::new(&mut me.stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(cx)
    }
}

pub fn id(key: &Keypair) -> UserId {
    UserId(*key.public())
}

/// One session's voice, on its own socket, so each datagram shows which
/// address the relay sent it to.
pub struct Voice {
    pub id: VoiceId,
    seal: Sealer,
    open: Opener,
    udp: UdpSocket,
}

impl Voice {
    pub async fn new(server: SocketAddr, setup: &VoiceSetup) -> Self {
        let local = if server.is_ipv4() {
            "127.0.0.1:0"
        } else {
            "[::1]:0"
        };
        let udp = UdpSocket::bind(local).await.unwrap();
        udp.connect(server).await.unwrap();
        Self {
            id: setup.id,
            seal: Sealer::new(setup.id, &setup.c2s),
            open: Opener::new(&setup.s2c),
            udp,
        }
    }

    /// Tells the relay where this session is.
    pub async fn keepalive(&mut self) {
        self.udp.send(&self.seal.seal(&[])).await.unwrap();
    }

    pub async fn say(&mut self, text: &str) {
        let datagram = self.seal.seal(&uplink(0, text.as_bytes()));
        self.udp.send(&datagram).await.unwrap();
    }

    /// The next datagram, which must be for this session.
    pub async fn hear(&mut self) -> (VoiceId, String) {
        let mut buf = [0; MAX_DATAGRAM];
        let n = self.udp.recv(&mut buf).await.unwrap();
        let (plain, _) = self
            .open
            .open(&buf[..n])
            .expect("a datagram for another session");
        let (speaker, _, text) = parse_downlink(&plain).unwrap();
        (speaker, String::from_utf8(text.to_vec()).unwrap())
    }
}

/// A session the server let in, with its voice on a socket of its own.
pub struct Session {
    pub id: UserId,
    pub link: Link<TcpStream>,
    /// Every user online, this one included.
    pub users: Vec<User>,
    pub server: ServerInfo,
    /// The `Recalled` before the first history, if one came.
    pub recalled: Option<ServerMsg>,
    /// The first channel's history, as the session entered it.
    pub history: Vec<Chat>,
    /// What this user read in each channel, and the mentions they did
    /// not, as the login told it.
    pub reads: Vec<ChannelRead>,
    pub mentions: Vec<Posted>,
    /// The shares that ran as this session began.
    pub shares: Vec<ShareInfo>,
    /// How many members were admins as the session began.
    pub admins: u16,
    /// The server's set as the session began; none before `STICKERS_REV`.
    pub stickers: Vec<Sticker>,
    /// The relay knows its address.
    pub voice: Voice,
}

impl Session {
    /// A new user named `name`, let in with `invite`.
    pub async fn join(server: SocketAddr, key: &PublicKey, name: &str, invite: Token) -> Self {
        let me = Keypair::generate();
        let open = open(name, Some(invite));
        Self::log_in(server, key, &me, &open).await.unwrap()
    }

    /// A session of `me`, or why the server closed the link.
    pub async fn log_in(
        server: SocketAddr,
        key: &PublicKey,
        me: &Keypair,
        open: &Open,
    ) -> Result<Self, CloseReason> {
        Self::log_in_as(server, key, me, open, Hello::ours()).await
    }

    /// As `log_in`, from a build that says `hello`.
    pub async fn log_in_as(
        server: SocketAddr,
        key: &PublicKey,
        me: &Keypair,
        open: &Open,
        hello: Hello,
    ) -> Result<Self, CloseReason> {
        let mut link = handshake_as(server, key, me, hello).await;
        link.send(open).await.unwrap();
        let (users, info, setup) = match link.recv().await.unwrap() {
            ServerMsg::Welcome {
                users,
                server,
                voice,
                ..
            } => (users, server, voice),
            ServerMsg::Closed(reason) => return Err(reason),
            other => panic!("{other:?}"),
        };
        assert_eq!(users.iter().filter(|u| u.id == id(me)).count(), 1);
        let mut first = link.recv().await.unwrap();
        let recalled = match first {
            ServerMsg::Recalled { .. } => {
                Some(std::mem::replace(&mut first, link.recv().await.unwrap()))
            }
            _ => None,
        };
        let ServerMsg::History { channel, chats, .. } = first else {
            panic!("no History")
        };
        assert_eq!(channel, info.channels[0].id, "the first channel's");
        let ServerMsg::Unread {
            channels: reads,
            mut mentions,
        } = link.recv().await.unwrap()
        else {
            panic!("no Unread")
        };
        let shares = loop {
            match link.recv().await.unwrap() {
                ServerMsg::Unread {
                    channels,
                    mentions: more,
                } => {
                    assert_eq!(channels, reads, "each Unread names every channel");
                    mentions.extend(more);
                }
                ServerMsg::Shares(shares) => break shares,
                other => panic!("no Shares: {other:?}"),
            }
        };
        let ServerMsg::Admins(admins) = link.recv().await.unwrap() else {
            panic!("no Admins")
        };
        let stickers = match link.rev() >= STICKERS_REV {
            true => match link.recv().await.unwrap() {
                ServerMsg::Stickers(stickers) => stickers,
                other => panic!("no Stickers: {other:?}"),
            },
            false => Vec::new(),
        };
        let mut voice = Voice::new(server, &setup).await;
        voice.keepalive().await;
        Ok(Self {
            id: id(me),
            link,
            users,
            server: info,
            recalled,
            history: chats,
            reads,
            mentions,
            shares,
            admins,
            stickers,
            voice,
        })
    }

    pub async fn send(&mut self, msg: ClientMsg) {
        self.link.send(&msg).await.unwrap();
    }

    /// The next message but a presence line: those come once the disk
    /// keeps them, between any others. `line` reads them.
    pub async fn next(&mut self) -> ServerMsg {
        loop {
            match self.link.recv().await.unwrap() {
                ServerMsg::Presence { .. } => {}
                msg => return msg,
            }
        }
    }

    /// The next presence line, and its channel; the messages before it go.
    pub async fn line(&mut self) -> (ChannelId, Presence) {
        loop {
            if let ServerMsg::Presence { channel, presence } = self.link.recv().await.unwrap() {
                return (channel, presence);
            }
        }
    }

    /// Reads up to the `ShareStarted` of `user`'s share, and gives it.
    pub async fn started(&mut self, user: UserId) -> ShareInfo {
        loop {
            if let ServerMsg::ShareStarted(s) = self.next().await
                && s.user == user
            {
                return s;
            }
        }
    }

    /// Reads up to and including `msg`.
    pub async fn until(&mut self, msg: &ServerMsg) {
        while self.next().await != *msg {}
    }

    /// The next message that is not news of someone joining or leaving.
    pub async fn answer(&mut self) -> ServerMsg {
        loop {
            match self.next().await {
                ServerMsg::Joined(_) | ServerMsg::Left(_) => {}
                msg => return msg,
            }
        }
    }

    /// Reads until the server closes the link, and says why.
    pub async fn closed(&mut self) -> CloseReason {
        loop {
            if let ServerMsg::Closed(reason) = self.next().await {
                return reason;
            }
        }
    }

    pub async fn invite(&mut self, admin: bool) -> Token {
        self.send(ClientMsg::Invite { days: 1, admin }).await;
        loop {
            if let ServerMsg::Invite { token, .. } = self.next().await {
                return token;
            }
        }
    }

    /// Whether this session saw `id` online as an admin when it logged in.
    pub fn admin(&self, id: UserId) -> bool {
        self.users.iter().any(|u| u.id == id && u.admin)
    }
}

/// A gray JPEG of `size` bytes with these sides, which a decoder shows:
/// comments of bytes from `seed` fill it out. Each 8x8 block holds only
/// zeros, which the one-code Huffman tables write in 6 bits.
pub fn jpeg(width: u16, height: u16, size: usize, seed: u8) -> Vec<u8> {
    let mut head = vec![0xFF, 0xDB, 0x00, 0x43, 0x00];
    head.extend([1; 64]);
    head.extend([0xFF, 0xC0, 0x00, 0x0B, 0x08]);
    head.extend(height.to_be_bytes());
    head.extend(width.to_be_bytes());
    head.extend([0x01, 0x01, 0x11, 0x00]);
    // DC table 0: one code of 2 bits, for a difference of 0. AC table 0:
    // one code of 4 bits, for the end of the block.
    for (class, bits) in [(0x00, 2), (0x10, 4)] {
        head.extend([0xFF, 0xC4, 0x00, 0x14, class]);
        head.extend((1..=16).map(|n| u8::from(n == bits)));
        head.push(0x00);
    }
    head.extend([0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
    let blocks = usize::from(width).div_ceil(8) * usize::from(height).div_ceil(8);
    let mut scan = vec![0; (6 * blocks).div_ceil(8)];
    // The bits after the last block are ones.
    let used = (6 * blocks - 1) % 8 + 1;
    *scan.last_mut().unwrap() |= 0xFF_u8.checked_shr(used as u32).unwrap_or(0);
    let mut out = vec![0xFF, 0xD8];
    let mut fill = size
        .checked_sub(2 + head.len() + scan.len() + 2)
        .expect("too small for these sides");
    while fill > 0 {
        // A comment takes 4 to 0x10001 bytes, its marker and length too.
        let mut take = fill.min(0x1_0001);
        if (1..4).contains(&(fill - take)) {
            take -= 4;
        }
        assert!(take >= 4, "too small for these sides");
        out.extend([0xFF, 0xFE]);
        out.extend(u16::try_from(take - 2).unwrap().to_be_bytes());
        out.resize(out.len() + take - 4, seed);
        fill -= take;
    }
    out.extend(head);
    out.extend(scan);
    out.extend([0xFF, 0xD9]);
    assert_eq!(out.len(), size);
    out
}

/// A still lossy WebP of `size` bytes with these sides, as its headers say;
/// bytes from `seed` fill it out, which no decoder shows.
pub fn webp(width: u16, height: u16, size: usize, seed: u8) -> Vec<u8> {
    let picture = size.checked_sub(20).expect("too small");
    assert!(picture > 10 && picture.is_multiple_of(2), "{size}");
    let mut out = b"RIFF".to_vec();
    out.extend((size as u32 - 8).to_le_bytes());
    out.extend(b"WEBPVP8 ");
    out.extend((picture as u32).to_le_bytes());
    out.extend([0x10, 0, 0, 0x9D, 0x01, 0x2A]);
    out.extend(width.to_le_bytes());
    out.extend(height.to_le_bytes());
    out.resize(size, seed);
    out
}

/// A link opened for blobs, which the server keeps only while `me` has a
/// session.
pub async fn blob_link(server: SocketAddr, key: &PublicKey, me: &Keypair) -> Link<TcpStream> {
    let mut link = handshake(server, key, me).await;
    link.send(&Open::Blobs).await.unwrap();
    link
}

/// Sends the bytes as the blob `hash`, in parts as a client must.
pub async fn put_as(link: &mut Link<TcpStream>, hash: Hash, bytes: &[u8]) -> BlobReply {
    let size = bytes.len() as u32;
    link.send(&BlobReq::Put { hash, size }).await.unwrap();
    for part in bytes.chunks(PART) {
        link.send(&BlobReq::Data(part.to_vec())).await.unwrap();
    }
    link.recv().await.unwrap()
}

pub async fn put(link: &mut Link<TcpStream>, bytes: &[u8]) -> BlobReply {
    put_as(link, Hash::of(bytes), bytes).await
}

/// The blob's bytes, or `None` for `Missing`.
pub async fn get(link: &mut Link<TcpStream>, hash: Hash) -> Option<Vec<u8>> {
    link.send(&BlobReq::Get(hash)).await.unwrap();
    let size = match link.recv().await.unwrap() {
        BlobReply::Found { size } => size as usize,
        BlobReply::Missing => return None,
        other => panic!("{other:?}"),
    };
    let mut bytes = Vec::new();
    while bytes.len() < size {
        let Ok(BlobReply::Data(part)) = link.recv().await else {
            panic!("no Data")
        };
        bytes.extend(part);
    }
    Some(bytes)
}

/// An extension's link the server let in.
pub struct Bot {
    pub id: UserId,
    pub link: Link<TcpStream>,
    /// Its scopes as the link began.
    pub grant: Scopes,
    /// Every user shown online as the link began, the bot too while it has
    /// `PRESENCE`.
    pub users: Vec<User>,
    pub server: ServerInfo,
}

impl Bot {
    /// The link of `me`, named `name`, that wants `scopes`, or why the
    /// server closed it.
    pub async fn connect(
        server: SocketAddr,
        key: &PublicKey,
        me: &Keypair,
        name: &str,
        link: Option<Token>,
        scopes: Scopes,
    ) -> Result<Self, CloseReason> {
        let wants = Wants {
            api: 1,
            version: "0.1.0".into(),
            scopes,
            about: String::new(),
            commands: Vec::new(),
        };
        Self::connect_with(server, key, me, name, link, wants).await
    }

    /// As `connect`, with all its link asks for.
    pub async fn connect_with(
        server: SocketAddr,
        key: &PublicKey,
        me: &Keypair,
        name: &str,
        link: Option<Token>,
        wants: Wants,
    ) -> Result<Self, CloseReason> {
        Self::connect_as(server, key, me, name, link, wants, Hello::ours()).await
    }

    /// As `connect_with`, by a bot of another build.
    pub async fn connect_as(
        server: SocketAddr,
        key: &PublicKey,
        me: &Keypair,
        name: &str,
        link: Option<Token>,
        wants: Wants,
        hello: Hello,
    ) -> Result<Self, CloseReason> {
        let mut conn = handshake_as(server, key, me, hello).await;
        let open = Open::Extension {
            name: name.into(),
            avatar: None,
            link,
            wants,
        };
        conn.send(&open).await.unwrap();
        let (grant, info, mut users, more) = match conn.recv().await.unwrap() {
            ExtEvent::Welcome {
                me: id,
                grant,
                server,
                users,
                more,
            } => {
                assert_eq!(id, self::id(me));
                (grant, server, users, more)
            }
            ExtEvent::Closed(reason) => return Err(reason),
            other => panic!("{other:?}"),
        };
        for _ in 0..more {
            let ExtEvent::Online(more) = conn.recv().await.unwrap() else {
                panic!("no Online")
            };
            users.extend(more);
        }
        Ok(Self {
            id: id(me),
            link: conn,
            grant,
            users,
            server: info,
        })
    }

    pub async fn act(&mut self, act: ExtAct) {
        self.link.send(&act).await.unwrap();
    }

    pub async fn next(&mut self) -> ExtEvent {
        self.link.recv().await.unwrap()
    }

    /// The next event that is not news of the online list, nor the list
    /// again after a grant.
    pub async fn answer(&mut self) -> ExtEvent {
        loop {
            match self.next().await {
                ExtEvent::Welcome { .. }
                | ExtEvent::Online(_)
                | ExtEvent::Joined(..)
                | ExtEvent::Left(..)
                | ExtEvent::Moved { .. }
                | ExtEvent::Voice { .. } => {}
                event => return event,
            }
        }
    }

    /// Reads until the server closes the link, and says why.
    pub async fn closed(&mut self) -> CloseReason {
        loop {
            if let ExtEvent::Closed(reason) = self.next().await {
                return reason;
            }
        }
    }
}

impl Session {
    /// An extension link, which this session must be an admin's to get.
    pub async fn extension_link(&mut self) -> Token {
        self.send(ClientMsg::ExtensionLink).await;
        loop {
            if let ServerMsg::ExtensionLink { token, .. } = self.next().await {
                return token;
            }
        }
    }

    /// Grants the extension `id` `scopes` as an admin, and reads up to the
    /// news that the list shows it.
    pub async fn grant(&mut self, id: UserId, scopes: Scopes) {
        let set = ClientMsg::SetExtension {
            id,
            scopes,
            enabled: true,
            wants: Scopes::ALL,
            name: String::new(),
        };
        self.send(set).await;
        loop {
            if let ServerMsg::Extensions(list) = self.next().await
                && list
                    .iter()
                    .any(|e| e.id == id && e.by == Some(self.id) && e.grant == e.wants & scopes)
            {
                return;
            }
        }
    }
}
