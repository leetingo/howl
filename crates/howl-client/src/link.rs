//! One server's link: the encrypted TCP link, the voice socket and the
//! share plane. Each link has its own task on the core's thread, so pings,
//! keepalives, voice and video go on between the core's steps, which never
//! wait on the disk.

use std::collections::{HashSet, VecDeque};
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use howl_proto::probe;
use howl_proto::{
    ChannelId, Chat, ClientMsg, CloseReason, Game, Hash, IDLE_TIMEOUT, KEEPALIVE_INTERVAL,
    KEPT_RECALLS, Keypair, Link, LinkError, MAX_BANS, MAX_CANDIDATES, MAX_DATAGRAM, MAX_EXTENSIONS,
    MAX_INVITES, MAX_MEMBERS, MAX_ONLINE, MAX_STICKERS, MAX_VOICE, Open, Opener, PAGE,
    PING_INTERVAL, PRESENCE_LINES, Presence, PublicKey, Sealer, ServerInfo, ServerMsg,
    ShareRefusal, Sticker, Token, UNREAD_MENTIONS, User, UserId, VoiceId, VoiceSetup,
    benchmarking_v4, datagram_seq, global_v6, host_of, parse_downlink, uplink, valid_mentions,
    valid_name, valid_say, valid_still,
};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until, timeout};

use crate::model::LinkEvent;
use crate::share::{Plane, SoundPacket, ToPlane, any_socket, captured};
use crate::survive::survive;
use crate::video::Video;
use crate::view::{Failure, ServerKey};
use gather::{Gather, QUICK, QUICK_FOR};
use reach::Reach;

/// Covers the TCP connect, the handshake and the `Welcome`.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a link that said `Bye` waits for the server to close it, and
/// how long a client that stops waits for its links' goodbyes.
pub const BYE_WAIT: Duration = Duration::from_secs(1);
/// How long a link that `Handle::check` asked has to answer, from the last
/// change of the network or the last message. A link that still works
/// answers within a round trip, or a few where the change lost a packet.
const CHECK_WAIT: Duration = Duration::from_secs(3);
/// Packets waiting for the socket: 640 ms of voice, as much as a
/// receiver's jitter buffer holds. One that finds the queue full would be
/// too late to play, so it is dropped.
const VOICE_QUEUE: usize = 32;

pub enum LinkFailure {
    Link(LinkError),
    Io,
    Timeout,
    Refused(CloseReason),
    Protocol,
}

impl From<LinkError> for LinkFailure {
    fn from(e: LinkError) -> Self {
        Self::Link(e)
    }
}

impl From<std::io::Error> for LinkFailure {
    fn from(_: std::io::Error) -> Self {
        Self::Io
    }
}

impl LinkFailure {
    fn failure(self, online: bool) -> Failure {
        match self {
            Self::Io | Self::Link(LinkError::Io(_) | LinkError::Closed) if online => {
                Failure::Dropped
            }
            Self::Io | Self::Link(LinkError::Io(_) | LinkError::Closed) => Failure::Unreachable,
            Self::Timeout => Failure::Timeout,
            Self::Link(_) | Self::Refused(_) | Self::Protocol => Failure::Protocol,
        }
    }
}

#[derive(Clone)]
pub struct Dial {
    pub addr: String,
    pub me: Keypair,
    pub server: PublicKey,
    pub name: String,
    pub avatar: Option<Hash>,
    pub invite: Option<Token>,
    /// The session opens out of voice.
    pub off: bool,
    /// The channel the session opens in; the server's first for `None`, or
    /// for one it lacks.
    pub channel: Option<ChannelId>,
    /// The newest recall this device knows, as `Open::Session` tells it.
    pub recalled: u64,
}

pub enum FromLink {
    /// Boxed, so the voice that fills the channel moves no room for one.
    Event(Box<LinkEvent>),
    Voice {
        /// The server's number for this datagram to this session.
        seq: u64,
        speaker: VoiceId,
        frame: u32,
        packet: Vec<u8>,
    },
    /// The sound of the share this link watches.
    Sound(SoundPacket),
}

/// A packet of voice in the queue, of the epoch it was queued in.
struct Queued {
    epoch: u64,
    frame: u32,
    packet: Vec<u8>,
}

pub type Events = mpsc::UnboundedSender<(ServerKey, u64, FromLink)>;

/// The core's end of a link. Dropping it ends the link at once.
pub struct Handle {
    msgs: mpsc::UnboundedSender<ClientMsg>,
    voice: mpsc::Sender<Queued>,
    /// Counts `drop_voice`.
    epoch: Arc<AtomicU64>,
    plane: mpsc::UnboundedSender<ToPlane>,
    check: Arc<Notify>,
    /// `None` once `bye` lets the task end by itself.
    task: Option<JoinHandle<()>>,
}

impl Handle {
    pub fn spawn(
        dial: Dial,
        key: ServerKey,
        link: u64,
        events: Events,
        video: Arc<dyn Video>,
    ) -> Self {
        let (msgs, msgs_rx) = mpsc::unbounded_channel();
        let (voice, voice_rx) = mpsc::channel(VOICE_QUEUE);
        let (plane, plane_rx) = mpsc::unbounded_channel();
        let check = Arc::new(Notify::new());
        let epoch = Arc::new(AtomicU64::new(0));
        let tell = move |from| {
            let _ = events.send((key, link, from));
        };
        let queues = Queues {
            msgs: msgs_rx,
            voice: voice_rx,
            epoch: epoch.clone(),
            plane: plane_rx,
            check: check.clone(),
        };
        let task = tokio::spawn(async move {
            if survive(run(dial, queues, video, &tell)).await.is_none() {
                let lost = LinkEvent::Lost(Failure::Dropped);
                tell(FromLink::Event(Box::new(lost)));
            }
        });
        Self {
            msgs,
            voice,
            epoch,
            plane,
            check,
            task: Some(task),
        }
    }

    pub fn send(&self, msg: ClientMsg) {
        let _ = self.msgs.send(msg);
    }

    /// The network changed, so the server must answer now: the link ends as
    /// lost if it does not within `CHECK_WAIT`, and goes on unbroken if it
    /// does. A change while the link waits for an answer gives it more time.
    pub fn check(&self) {
        self.check.notify_one();
    }

    /// Ends the link after what is queued and a `Bye`, so the server knows
    /// the user is not coming back. The task ends once the server closes
    /// the link, or after `BYE_WAIT`. Only for a link online: one still
    /// logging in would log in first.
    pub fn bye(mut self) -> JoinHandle<()> {
        self.send(ClientMsg::Bye);
        self.task.take().unwrap()
    }

    pub fn plane(&self, cmd: ToPlane) {
        let _ = self.plane.send(cmd);
    }

    pub fn voice(&self, frame: u32, packet: &[u8]) {
        let _ = self.voice.try_send(Queued {
            epoch: self.epoch.load(Ordering::Relaxed),
            frame,
            packet: packet.to_vec(),
        });
    }

    /// Drops the voice still queued: the people it was said to are no longer
    /// those the server would relay it to. A write to a slow server holds up
    /// the link's task, and the queue with it.
    pub fn drop_voice(&self) {
        self.epoch.fetch_add(1, Ordering::Release);
    }

    /// Sends a frame a second time. Not while others wait: after a stall
    /// it would take the place of one never sent, here and in the budget
    /// the server holds the session's voice to.
    pub fn repeat(&self, frame: u32, packet: Vec<u8>) {
        if self.voice.capacity() > VOICE_QUEUE / 2 {
            let _ = self.voice.try_send(Queued {
                epoch: self.epoch.load(Ordering::Relaxed),
                frame,
                packet,
            });
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// What the core sends a link.
struct Queues {
    msgs: mpsc::UnboundedReceiver<ClientMsg>,
    voice: mpsc::Receiver<Queued>,
    /// The epoch whose voice goes out.
    epoch: Arc<AtomicU64>,
    plane: mpsc::UnboundedReceiver<ToPlane>,
    check: Arc<Notify>,
}

/// When the next keepalive is due, which tells the server where to send
/// this link's voice, as voice sent does too. No answer says that one came,
/// so they go as often as the probes at first.
struct Keepalive {
    next: Instant,
    quick_until: Instant,
}

impl Keepalive {
    /// The server does not know the address yet, as after a login, or may
    /// know an old one, as after a change of the network.
    fn afresh(now: Instant) -> Self {
        Self {
            next: now,
            quick_until: now + QUICK_FOR,
        }
    }

    fn sent(&mut self, now: Instant) {
        self.next = now
            + match now < self.quick_until {
                true => QUICK,
                false => KEEPALIVE_INTERVAL,
            };
    }
}

/// A check of the link on its way: the first ping sent since `asked`
/// answers it, by `until`.
struct Check {
    asked: Instant,
    until: Instant,
}

async fn run(dial: Dial, queues: Queues, video: Arc<dyn Video>, tell: impl Fn(FromLink)) {
    let (end, online) = match timeout(CONNECT_TIMEOUT, login(&dial)).await {
        Err(_) => (LinkFailure::Timeout, false),
        Ok(Err(e)) => (e, false),
        Ok(Ok(welcome)) => {
            let Welcome {
                link,
                udp,
                media,
                from,
                own,
                relay,
                users,
                server,
                setup,
                rules,
            } = welcome;
            let (relay_bitrate, relay_ceiling) = (server.relay_bitrate, server.relay_ceiling);
            let (version, rev) = (link.peer().version, link.rev());
            tell(FromLink::Event(Box::new(LinkEvent::Welcome {
                users,
                server,
                version,
                rev,
            })));
            let key = ServerKey(dial.server);
            let mut plane = Plane::new(dial.me.clone(), key, relay, video);
            plane.set_relay(relay_bitrate, relay_ceiling);
            let online = Online {
                link,
                udp,
                media,
                from,
                gather: Gather::new(relay, own, Instant::now()),
                setup,
                queues,
                plane,
                rules,
            };
            match online.run(&tell).await {
                Some(end) => (end, true),
                // The user ended the session; the core has moved on.
                None => return,
            }
        }
    };
    tell(FromLink::Event(Box::new(match end {
        LinkFailure::Refused(reason) => LinkEvent::Closed(reason),
        LinkFailure::Link(LinkError::WrongServerKey) => LinkEvent::KeyChanged,
        LinkFailure::Link(LinkError::Window(out)) => LinkEvent::Window(out),
        e => LinkEvent::Lost(e.failure(online)),
    })));
}

/// The key of the server at `addr`, which it proved it holds, learned
/// without logging in.
pub async fn probe(addr: &str) -> Result<ServerKey, Failure> {
    let learn = async {
        let stream = howl_proto::dial(addr).await?;
        Ok::<_, LinkFailure>(howl_proto::server_key(stream).await?)
    };
    match timeout(CONNECT_TIMEOUT, learn).await {
        Ok(Ok(key)) => Ok(ServerKey(key)),
        Ok(Err(e)) => Err(e.failure(false)),
        Err(_) => Err(Failure::Timeout),
    }
}

struct Welcome {
    link: Link<TcpStream>,
    udp: UdpSocket,
    media: Media,
    /// This end's IP on the link.
    from: IpAddr,
    /// The media sockets' own addresses.
    own: Vec<SocketAddr>,
    /// The server's UDP port, which relays a lane the sharer asks it to.
    relay: SocketAddr,
    users: Vec<User>,
    server: ServerInfo,
    setup: VoiceSetup,
    rules: Rules,
}

/// The encrypted link to the server, its address and this end's.
pub async fn connect(
    dial: &Dial,
) -> Result<(Link<TcpStream>, SocketAddr, SocketAddr), LinkFailure> {
    let stream = howl_proto::dial(&dial.addr).await?;
    stream.set_nodelay(true)?;
    let peer = stream.peer_addr()?;
    let from = stream.local_addr()?;
    let link = howl_proto::connect(stream, &dial.me, &dial.server).await?;
    Ok((link, peer, from))
}

async fn login(dial: &Dial) -> Result<Welcome, LinkFailure> {
    let (mut link, peer, from) = connect(dial).await?;
    let name = dial.name.clone();
    let (avatar, invite, off, channel) = (dial.avatar, dial.invite, dial.off, dial.channel);
    link.send(&Open::Session {
        name,
        avatar,
        invite,
        off,
        channel,
        recalled: dial.recalled,
    })
    .await?;
    match link.recv().await? {
        ServerMsg::Welcome {
            mut users,
            server,
            voice,
            more,
        } => {
            for _ in 0..more {
                let ServerMsg::Online(rest) = link.recv().await? else {
                    return Err(LinkFailure::Protocol);
                };
                users.extend(rest);
            }
            let rules = Rules {
                me: UserId(*dial.me.public()),
                channels: server.channels.iter().map(|c| c.id).collect(),
            };
            let me = users.iter().filter(|u| u.id == rules.me).count();
            let valid = users.iter().all(|u| rules.allow_user(u));
            if me != 1 || !valid || !rules.allow_info(&server) {
                return Err(LinkFailure::Protocol);
            }
            let udp = any_socket(peer).await?;
            udp.connect(peer).await?;
            let mut media = Media::bind(from.ip())?;
            let own = media.own(from.ip(), |v6| route_for(from.ip(), v6));
            Ok(Welcome {
                link,
                udp,
                media,
                from: from.ip(),
                own,
                relay: peer,
                users,
                server,
                setup: voice,
                rules,
            })
        }
        ServerMsg::Closed(reason) => Err(LinkFailure::Refused(reason)),
        _ => Err(LinkFailure::Protocol),
    }
}

/// What the core may trust of a server's messages once this link checked
/// them: anyone can run a server.
struct Rules {
    me: UserId,
    /// The server's channels, as it last listed them.
    channels: Vec<ChannelId>,
}

impl Rules {
    /// Another user, as this one is the link itself.
    fn allow_other(&self, user: &User) -> bool {
        user.id != self.me && self.allow_user(user)
    }

    /// A user, with a name a member list takes too.
    fn allow_user(&self, user: &User) -> bool {
        self.allow_channel(user.channel)
            && valid_name(&user.name)
            && user.note.as_deref().is_none_or(valid_name)
            && user.playing.as_ref().is_none_or(Game::valid)
    }

    fn allow_channel(&self, channel: ChannelId) -> bool {
        self.channels.contains(&channel)
    }

    fn allow_info(&self, info: &ServerInfo) -> bool {
        info.fits()
    }

    /// Whether the message holds, and so goes on to the core; one that
    /// lists the channels anew says which ones the next ones may name.
    fn allow(&mut self, msg: &ServerMsg) -> bool {
        let valid = self.valid(msg);
        if let ServerMsg::Server(info) = msg
            && valid
        {
            self.channels = info.channels.iter().map(|c| c.id).collect();
        }
        valid
    }

    /// A picture's sides lay out its box before it arrives, and a file's
    /// name is one this device saves under.
    fn allow_chat(&self, channel: ChannelId, chat: &Chat) -> bool {
        self.allow_channel(channel) && Self::allow_said(chat)
    }

    fn allow_events(events: &[Presence], before: u64) -> bool {
        events.len() <= PRESENCE_LINES
            && events.is_sorted_by_key(|e| e.seq)
            && (events.iter()).all(|e| e.seq < before && valid_name(&e.name))
    }

    /// Names every field, so that a new one does not compile until it says
    /// here what it may hold.
    fn allow_said(chat: &Chat) -> bool {
        let Chat {
            name,
            text,
            mentions,
            image,
            file,
            sticker,
            reply,
            recalled,
            // Any value will do: a command shows only where the text starts
            // with its name.
            seq: _,
            from: _,
            say_id: _,
            color: _,
            at: _,
            bot: _,
            command: _,
        } = chat;
        let said = valid_say(text, image.is_some(), file.as_ref(), sticker.as_ref())
            && valid_mentions(text, mentions);
        let quoted = reply.as_ref().and_then(|q| q.said.as_ref());
        (said || recalled.is_some())
            && chat.whole()
            && valid_name(name)
            && quoted.is_none_or(|q| valid_name(&q.name))
            && image.as_ref().is_none_or(howl_proto::Picture::valid)
    }

    /// This user's own session is the link itself: the server never
    /// reports it joining or leaving.
    fn valid(&self, msg: &ServerMsg) -> bool {
        match msg {
            ServerMsg::Joined(user) => self.allow_other(user),
            ServerMsg::Left(id) | ServerMsg::Removed(id) => *id != self.me,
            ServerMsg::Moved { channel, .. } => self.allow_channel(*channel),
            ServerMsg::Availability { note, .. } => note.as_deref().is_none_or(valid_name),
            ServerMsg::Playing { playing, .. } => playing.as_ref().is_none_or(Game::valid),
            ServerMsg::Still { jpeg, .. } => jpeg.as_deref().is_none_or(valid_still),
            ServerMsg::Chat { channel, chat } => self.allow_chat(*channel, chat),
            ServerMsg::History {
                channel,
                chats,
                events,
            } => {
                self.allow_channel(*channel)
                    && chats.iter().all(|c| self.allow_chat(*channel, c))
                    && Self::allow_events(events, u64::MAX)
            }
            // The channel is the one asked for, which an admin may have
            // deleted since.
            ServerMsg::Page {
                before,
                chats,
                events,
                ..
            } => {
                chats.len() <= PAGE
                    && chats.is_sorted_by_key(|c| c.seq)
                    && chats.iter().all(|c| c.seq < *before && Self::allow_said(c))
                    && Self::allow_events(events, *before)
            }
            // A spot may name a channel deleted since.
            ServerMsg::Presence { channel, presence } => {
                self.allow_channel(*channel) && valid_name(&presence.name)
            }
            ServerMsg::Unread { channels, mentions } => {
                mentions.len() <= UNREAD_MENTIONS
                    && channels.iter().all(|c| self.allow_channel(c.channel))
                    && (mentions.iter()).all(|p| self.allow_chat(p.channel, &p.chat))
            }
            ServerMsg::Welcome { .. } | ServerMsg::Online(_) => false,
            ServerMsg::Server(info) => self.allow_info(info),
            ServerMsg::Invite { addr, .. } | ServerMsg::ExtensionLink { addr, .. } => {
                addr.as_deref().is_none_or(|a| host_of(a).is_some())
            }
            ServerMsg::Members(list) => {
                unique_within(list, MAX_MEMBERS, |m| m.id)
                    && list.iter().all(|m| valid_name(&m.name))
            }
            ServerMsg::Bans(list) => {
                unique_within(list, MAX_BANS, |b| b.target)
                    && list.iter().all(|b| valid_name(&b.name))
            }
            // One share for each user online at most.
            ServerMsg::Shares(list) => unique_within(list, MAX_ONLINE, |s| s.user),
            ServerMsg::Invites(list) => unique_within(list, MAX_INVITES, |i| i.token),
            ServerMsg::Stickers(list) => {
                unique_within(list, MAX_STICKERS, |s| s.hash) && list.iter().all(Sticker::valid)
            }
            // An extension the operator granted at the server has no
            // version until its runner connects.
            ServerMsg::Extensions(list) => {
                unique_within(list, MAX_EXTENSIONS, |e| e.id)
                    && (list.iter()).all(|e| {
                        valid_name(&e.name)
                            && e.new_name.as_deref().is_none_or(valid_name)
                            && (e.version.is_empty() || valid_name(&e.version))
                    })
            }
            ServerMsg::Renamed { name, .. } => valid_name(name),
            ServerMsg::Lane {
                peer, candidates, ..
            } => *peer != self.me && candidates.len() <= MAX_CANDIDATES,
            ServerMsg::Candidates { candidates, .. } => candidates.len() <= MAX_CANDIDATES,
            // One may name a channel deleted since.
            ServerMsg::Recalled { recalls, .. } => recalls.len() <= KEPT_RECALLS,
            ServerMsg::State { .. }
            | ServerMsg::Admins(_)
            | ServerMsg::Avatar { .. }
            | ServerMsg::Admin { .. }
            | ServerMsg::Silenced { .. }
            | ServerMsg::InviteDenied(_)
            | ServerMsg::Denied(_)
            | ServerMsg::Redeemed { .. }
            | ServerMsg::NotSaid(_)
            | ServerMsg::SayBusy(_)
            | ServerMsg::Pong
            | ServerMsg::Closed(_)
            | ServerMsg::ShareStarted(_)
            | ServerMsg::ShareChanged { .. }
            | ServerMsg::ShareEnded { .. }
            | ServerMsg::LaneAnswered { .. }
            | ServerMsg::LaneClosed(_)
            | ServerMsg::Relayed(_)
            | ServerMsg::RelayFull(_)
            | ServerMsg::ShareRefused(_) => true,
        }
    }
}

fn unique_within<T, K: Eq + std::hash::Hash>(
    list: &[T],
    max: usize,
    key: impl Fn(&T) -> K,
) -> bool {
    let mut seen = HashSet::with_capacity(list.len());
    list.len() <= max && list.iter().all(|item| seen.insert(key(item)))
}

struct Online {
    link: Link<TcpStream>,
    udp: UdpSocket,
    media: Media,
    /// This end's IP on the link.
    from: IpAddr,
    gather: Gather,
    setup: VoiceSetup,
    queues: Queues,
    plane: Plane,
    rules: Rules,
}

impl Online {
    /// Runs until the server closes or the link fails, and says why, or
    /// until it said `Bye`.
    async fn run(mut self, tell: &impl Fn(FromLink)) -> Option<LinkFailure> {
        let mut seal = Sealer::new(self.setup.id, &self.setup.c2s);
        let mut open = Opener::new(&self.setup.s2c);
        let mut buf = vec![0u8; MAX_DATAGRAM + 1];
        let mut media4 = vec![0u8; MAX_DATAGRAM + 1];
        let mut media6 = vec![0u8; MAX_DATAGRAM + 1];
        let now = Instant::now();
        let mut idle = now + IDLE_TIMEOUT;
        // The first ping measures the latency at once.
        let mut next_ping = now;
        let mut keepalive = Keepalive::afresh(now);
        let mut reach = Reach::new(now);
        // A Pong answers the oldest ping unanswered, so a late one does not
        // read as the round trip of a newer ping.
        let mut pings = VecDeque::new();
        let mut check: Option<Check> = None;
        loop {
            // The own addresses go at once, before any share or watch.
            if let Some(claims) = self.gather.claims() {
                if let Err(e) = send(&mut self.link, &ClientMsg::Candidates(claims)).await {
                    return Some(e);
                }
                self.plane.moved(Instant::now());
            }
            let lanes = self.plane.deadline();
            let silent = check.as_ref().map_or(idle, |c| c.until.min(idle));
            tokio::select! {
                msg = self.link.recv::<ServerMsg>() => {
                    idle = Instant::now() + IDLE_TIMEOUT;
                    // A `Pong` may wait behind much else on a slow link.
                    if let Some(check) = &mut check {
                        check.until = Instant::now() + CHECK_WAIT;
                    }
                    match msg {
                        Ok(msg) if !self.rules.allow(&msg) => return Some(LinkFailure::Protocol),
                        Ok(ServerMsg::Pong) => {
                            if let Some(at) = pings.pop_front() {
                                // One sent before the change may have been
                                // answered before it too.
                                check.take_if(|c| c.asked <= at);
                                tell(FromLink::Event(Box::new(LinkEvent::Rtt(Instant::now() - at))));
                            }
                        }
                        Ok(ServerMsg::Closed(reason)) => return Some(LinkFailure::Refused(reason)),
                        Ok(ServerMsg::Lane { lane, peer, role, candidates }) => {
                            self.plane.open(&lane, peer, role, candidates, Instant::now());
                        }
                        Ok(ServerMsg::Candidates { lane, candidates }) => {
                            self.plane.candidates(lane, candidates, Instant::now());
                        }
                        Ok(ServerMsg::LaneAnswered { lane, hello }) => {
                            self.plane.answered(lane, &hello);
                        }
                        Ok(ServerMsg::LaneClosed(id)) => self.plane.close(id),
                        Ok(ServerMsg::Relayed(id)) => self.plane.relayed(id, Instant::now()),
                        Ok(ServerMsg::RelayFull(id)) => self.plane.relay_full(id),
                        Ok(ServerMsg::Server(info)) => {
                            self.plane.set_relay(info.relay_bitrate, info.relay_ceiling);
                            tell(FromLink::Event(Box::new(LinkEvent::Msg(ServerMsg::Server(info)))));
                        }
                        // The plane asked for the watch, so it learns which
                        // request a refusal answers.
                        Ok(ServerMsg::ShareRefused(why)) if why != ShareRefusal::TooManyShares => {
                            self.plane.refused(why);
                        }
                        Ok(msg) => tell(FromLink::Event(Box::new(LinkEvent::Msg(msg)))),
                        // A server sends no message this client's revision
                        // lacks; one that does loses that message, not the link.
                        Err(LinkError::Unknown(e)) => {
                            howl_proto::log(format_args!("howl: dropped a message: {e}"));
                        }
                        Err(e) => return Some(e.into()),
                    }
                }
                Some(msg) = self.queues.msgs.recv() => {
                    if let Err(e) = send(&mut self.link, &msg).await {
                        return Some(e);
                    }
                    if msg == ClientMsg::Bye {
                        // A close with messages unread would reset the
                        // link, which may drop the `Bye` unread.
                        let closed = async {
                            while let Ok(_) | Err(LinkError::Unknown(_)) =
                                self.link.recv::<ServerMsg>().await
                            {}
                        };
                        let _ = timeout(BYE_WAIT, closed).await;
                        return None;
                    }
                }
                Some(cmd) = self.queues.plane.recv() => self.plane.command(cmd),
                item = captured(&mut self.plane.encoder) => {
                    self.plane.captured(item, Instant::now());
                }
                got = recv_on(self.media.v4.as_ref(), &mut media4) => {
                    if let Ok((n, from)) = got {
                        self.media_in(&mut media4[..n], from);
                    }
                }
                got = recv_on(self.media.v6.as_ref(), &mut media6) => {
                    if let Ok((n, from)) = got {
                        self.media_in(&mut media6[..n], from);
                    }
                }
                () = sleep_until(self.gather.deadline()) => {
                    let own = self.media.own(self.from, |v6| route_for(self.from, v6));
                    if let Some(server) = self.gather.due(Instant::now(), own) {
                        self.media.send(&probe::probe(), server);
                    }
                }
                () = sleep_until(lanes.unwrap_or_else(Instant::now)), if lanes.is_some() => {
                    self.plane.tick(Instant::now());
                }
                () = self.plane.wake.notified() => self.plane.tick(Instant::now()),
                Some(Queued { epoch, frame, packet }) = self.queues.voice.recv() => {
                    if epoch != self.queues.epoch.load(Ordering::Acquire) {
                        continue;
                    }
                    // Empty voice is no voice: the server relays none. A
                    // packet the socket cannot take now is late anyway.
                    if (1..=MAX_VOICE).contains(&packet.len())
                        && self.udp.try_send(&seal.seal(&uplink(frame, &packet))).is_ok()
                    {
                        keepalive.sent(Instant::now());
                    }
                }
                got = self.udp.recv(&mut buf) => {
                    let Ok(n) = got else { continue };
                    let voice = open.open(&buf[..n]).zip(datagram_seq(&buf[..n]));
                    if voice.is_none() && probe::parse_answer(&buf[..n]).is_none() {
                        continue;
                    }
                    let now = Instant::now();
                    if reach.heard(now) {
                        // The server may have let the address go, and then
                        // sends no voice until a keepalive comes.
                        keepalive = Keepalive::afresh(now);
                        tell(FromLink::Event(Box::new(LinkEvent::VoiceBlocked(false))));
                    }
                    if let Some(((plain, _), seq)) = voice
                        && let Some((speaker, frame, packet)) = parse_downlink(&plain)
                    {
                        let packet = packet.to_vec();
                        tell(FromLink::Voice { seq, speaker, frame, packet });
                    }
                }
                ready = writable_after(&self.udp, keepalive.next) => {
                    // WouldBlock withdraws the reactor's writable report, so
                    // keeping the deadline waits for the next report. Any
                    // other error leaves the report standing, so moving the
                    // deadline avoids a busy loop.
                    match ready.and_then(|()| self.udp.try_send(&seal.seal(&[]))) {
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                        _ => keepalive.sent(Instant::now()),
                    }
                }
                () = sleep_until(reach.deadline()) => {
                    // One the socket cannot take now is lost, as on the path.
                    let _ = self.udp.try_send(&probe::probe());
                    if reach.probed(Instant::now()) {
                        tell(FromLink::Event(Box::new(LinkEvent::VoiceBlocked(true))));
                    }
                }
                () = sleep_until(next_ping) => {
                    // From now, so a process that slept sends one ping, not many.
                    next_ping = Instant::now() + PING_INTERVAL;
                    if let Err(e) = send(&mut self.link, &ClientMsg::Ping).await {
                        return Some(e);
                    }
                    pings.push_back(Instant::now());
                }
                () = self.queues.check.notified() => {
                    let now = Instant::now();
                    // One ping at a time, however often the network changes.
                    let asked = match check {
                        Some(c) => c.asked,
                        None => {
                            next_ping = now;
                            now
                        }
                    };
                    check = Some(Check { asked, until: now + CHECK_WAIT });
                    // The answer says nothing of the voice's way or a lane's:
                    // a NAT may give either a new port now, which the server
                    // learns from the next datagram.
                    keepalive = Keepalive::afresh(now);
                    reach.afresh(now);
                    self.gather.afresh(now);
                }
                () = sleep_until(silent) => return Some(LinkFailure::Timeout),
            }
            // What the socket cannot take now is lost, as on the path: the
            // watcher asks for it again or for a keyframe.
            for (to, datagram) in self.plane.sent() {
                self.media.send(&datagram, to);
            }
            for msg in std::mem::take(&mut self.plane.msgs) {
                if let Err(e) = send(&mut self.link, &msg).await {
                    return Some(e);
                }
            }
            for event in self.plane.events.drain(..) {
                tell(FromLink::Event(Box::new(LinkEvent::Plane(event))));
            }
            for heard in self.plane.heard.drain(..) {
                tell(FromLink::Sound(heard));
            }
        }
    }
}

impl Online {
    /// A datagram on a media socket: an answer to a probe, or a lane's.
    fn media_in(&mut self, datagram: &mut [u8], from: SocketAddr) {
        if self.gather.answer(from, datagram) {
            return;
        }
        self.plane.datagram(datagram, from, Instant::now());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Route {
    ip: IpAddr,
    iface: Option<NonZeroU32>,
}

/// The share plane's sockets, one for each family, so that each datagram
/// leaves on its destination's family; either may be missing. Each is not
/// connected: the plane sends to the server's port and to each lane's path.
struct Media {
    v4: Option<UdpSocket>,
    v6: Option<UdpSocket>,
    /// The interface `v6` is currently bound to when the default IPv6 route
    /// is hijacked or interface-scoped (e.g. behind a proxy TUN).
    v6_if: Option<NonZeroU32>,
}

impl Media {
    /// The sockets of a link whose own IP is `link`. The server relays a
    /// lane only from that IP. On any address, the system picks the source
    /// anew for each datagram, and from IPv6's temporary ones it picks the
    /// newest, which changes about once a day while the link stays: so on
    /// an IPv6 link the socket takes the link's own.
    fn bind(link: IpAddr) -> std::io::Result<Self> {
        let v4 = bind_media(Ipv4Addr::UNSPECIFIED.into());
        let own = Some(link.to_canonical()).filter(|ip| global_v6(*ip));
        let v6 = (own.and_then(|ip| bind_media(ip).ok()))
            .map_or_else(|| bind_media(Ipv6Addr::UNSPECIFIED.into()), Ok);
        match (v4, v6) {
            (Err(e), Err(_)) => Err(e),
            (v4, v6) => Ok(Self {
                v4: v4.ok(),
                v6: v6.ok(),
                v6_if: None,
            }),
        }
    }

    fn set_v6_if(&mut self, iface: Option<NonZeroU32>) {
        if self.v6_if == iface {
            return;
        }
        if let Some(socket) = &self.v6
            && crate::platform::bind_v6_interface(&socket2::SockRef::from(socket), iface).is_ok()
        {
            self.v6_if = iface;
        }
    }

    /// What the socket of `to`'s family cannot take now is lost, as on
    /// the path: the watcher asks for it again or for a keyframe.
    fn send(&self, datagram: &[u8], to: SocketAddr) {
        let socket = if to.is_ipv6() { &self.v6 } else { &self.v4 };
        if let Some(socket) = socket {
            let _ = socket.try_send_to(datagram, to);
        }
    }

    /// Each socket's own address: on a link from loopback, loopback in
    /// the socket's family, as the other clients on this host reach it;
    /// else the link's own IP for its family (skipping benchmarking TUN
    /// addresses), and the route's for the other or when the link's
    /// address is a TUN/ULA address. The server rules which of them a peer
    /// may punch.
    fn own(&mut self, link: IpAddr, route: impl Fn(bool) -> Option<Route>) -> Vec<SocketAddr> {
        let link = link.to_canonical();
        let port =
            |socket: &Option<UdpSocket>| socket.as_ref()?.local_addr().ok().map(|a| a.port());
        let mut own = Vec::new();
        if link.is_loopback() {
            self.set_v6_if(None);
            if let Some(port) = port(&self.v4) {
                own.push(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port));
            }
            if let Some(port) = port(&self.v6) {
                own.push(SocketAddr::new(Ipv6Addr::LOCALHOST.into(), port));
            }
            return own;
        }
        if let Some(port) = port(&self.v4) {
            let ip = if !link.is_ipv6() && !benchmarking_v4(link) {
                Some(link)
            } else {
                route(false)
                    .map(|r| r.ip)
                    .filter(|ip| ip.is_ipv4() && !benchmarking_v4(*ip))
            };
            if let Some(ip) = ip {
                own.push(SocketAddr::new(ip, port));
            }
        }
        if let Some(port) = port(&self.v6) {
            if link.is_ipv6() && global_v6(link) {
                self.set_v6_if(None);
                own.push(SocketAddr::new(link, port));
            } else if let Some(r) = route(true).filter(|r| global_v6(r.ip)) {
                self.set_v6_if(r.iface);
                own.push(SocketAddr::new(r.ip, port));
            } else if link.is_ipv6() {
                self.set_v6_if(None);
                own.push(SocketAddr::new(link, port));
            } else {
                self.set_v6_if(None);
            }
        }
        own
    }
}

/// A socket on the local address `ip`, any port: IPv6 alone on an IPv6
/// one, as Windows has it by default and others do not.
fn bind_media(ip: IpAddr) -> std::io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let at = SocketAddr::new(ip, 0);
    let socket = Socket::new(Domain::for_address(at), Type::DGRAM, Some(Protocol::UDP))?;
    if ip.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    socket.set_nonblocking(true)?;
    socket.bind(&at.into())?;
    UdpSocket::from_std(socket.into())
}

#[derive(Clone, Copy, Debug)]
struct IfEntry {
    ip: IpAddr,
    index: Option<NonZeroU32>,
    up: bool,
    loopback: bool,
    p2p: bool,
}

fn if_entries() -> Vec<IfEntry> {
    let Ok(addrs) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    addrs
        .into_iter()
        .map(|iface| IfEntry {
            ip: iface.ip(),
            index: iface.index.and_then(NonZeroU32::new),
            up: iface.is_oper_up(),
            loopback: iface.is_loopback(),
            p2p: iface.is_p2p(),
        })
        .collect()
}

fn v6_ifaces(entries: &[IfEntry], link: IpAddr) -> Vec<(NonZeroU32, Ipv6Addr)> {
    let link = link.to_canonical();
    let link_if = entries
        .iter()
        .find(|e| e.up && e.ip.to_canonical() == link)
        .and_then(|e| e.index);
    let mut candidates: Vec<(bool, bool, NonZeroU32, Ipv6Addr)> = Vec::new();
    for e in entries {
        let IpAddr::V6(v6) = e.ip else {
            continue;
        };
        let Some(idx) = e.index else {
            continue;
        };
        if !e.up || e.loopback || !global_v6(IpAddr::V6(v6)) {
            continue;
        }
        if candidates.iter().any(|(_, _, seen, _)| *seen == idx) {
            continue;
        }
        let owns_link = link_if == Some(idx);
        candidates.push((!owns_link, e.p2p, idx, v6));
    }
    candidates.sort_by_key(|&(not_link, p2p, idx, _)| (not_link, p2p, idx));
    candidates
        .into_iter()
        .map(|(_, _, idx, v6)| (idx, v6))
        .collect()
}

fn v4_fallback(entries: &[IfEntry]) -> Option<Ipv4Addr> {
    let mut candidates: Vec<(bool, u32, Ipv4Addr)> = entries
        .iter()
        .filter_map(|e| {
            let IpAddr::V4(v4) = e.ip else {
                return None;
            };
            if !e.up
                || e.loopback
                || v4.is_unspecified()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_documentation()
                || benchmarking_v4(IpAddr::V4(v4))
            {
                return None;
            }
            let idx = e.index.map_or(u32::MAX, NonZeroU32::get);
            Some((e.p2p, idx, v4))
        })
        .collect();
    candidates.sort_by_key(|&(p2p, idx, _)| (p2p, idx));
    candidates.first().map(|&(_, _, v4)| v4)
}

fn probe_v4() -> Option<IpAddr> {
    let any: SocketAddr = (Ipv4Addr::UNSPECIFIED, 0).into();
    let far: SocketAddr = (Ipv4Addr::new(192, 0, 2, 1), 9).into();
    let socket = std::net::UdpSocket::bind(any).ok()?;
    socket.connect(far).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !benchmarking_v4(ip)).then_some(ip)
}

fn probe_v6(iface: Option<NonZeroU32>) -> std::io::Result<Option<IpAddr>> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_only_v6(true)?;
    if let Some(iface) = iface {
        crate::platform::bind_v6_interface(&socket, Some(iface))?;
    }
    socket.bind(&SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0).into())?;
    let far: SocketAddr = (Ipv6Addr::new(0x2000, 0, 0, 0, 0, 0, 0, 1), 9).into();
    if socket.connect(&far.into()).is_err() {
        return Ok(None);
    }
    let ip = socket.local_addr()?.as_socket().map(|a| a.ip());
    Ok(ip.filter(|ip| global_v6(*ip)))
}

/// The address this device sends from toward the internet on IPv6 or
/// IPv4, as its routes pick it; falling back to physical interfaces when
/// a proxy TUN hijacks or scopes the default route. Connecting a UDP
/// socket sends nothing.
fn route_for(link: IpAddr, v6: bool) -> Option<Route> {
    if !v6 {
        if let Some(ip) = probe_v4() {
            return Some(Route { ip, iface: None });
        }
        let entries = if_entries();
        return v4_fallback(&entries).map(|ip| Route {
            ip: IpAddr::V4(ip),
            iface: None,
        });
    }
    if let Ok(Some(ip)) = probe_v6(None) {
        return Some(Route { ip, iface: None });
    }
    let entries = if_entries();
    for (idx, addr) in v6_ifaces(&entries, link) {
        if let Some((ip, iface)) = crate::platform::probe_v6_iface(idx, addr, probe_v6) {
            return Some(Route { ip, iface });
        }
    }
    None
}

/// The next datagram on `socket`; never while there is none.
async fn recv_on(
    socket: Option<&UdpSocket>,
    buf: &mut [u8],
) -> std::io::Result<(usize, SocketAddr)> {
    match socket {
        Some(socket) => socket.recv_from(buf).await,
        None => std::future::pending().await,
    }
}

async fn send(link: &mut Link<TcpStream>, msg: &ClientMsg) -> Result<(), LinkFailure> {
    match timeout(WRITE_TIMEOUT, link.send(msg)).await {
        Ok(sent) => Ok(sent?),
        Err(_) => Err(LinkFailure::Timeout),
    }
}

/// Ready once `at` has passed and the reactor reports `udp` writable. Waiting
/// in a branch, not before a send, leaves the loop free meanwhile.
async fn writable_after(udp: &UdpSocket, at: Instant) -> std::io::Result<()> {
    sleep_until(at).await;
    udp.writable().await
}

mod gather;
mod reach;
#[cfg(test)]
mod tests;
