//! The one task that owns the users online, where each one is, each
//! channel's recent chat, the members, and what the server knows of its
//! blobs without their bytes.

use howl_proto::{
    BLOB_LINKS, BanTarget, Candidate, ChannelId, ChannelInfo, Chat, ChatFile, ClientMsg,
    CloseReason, Color, Denied, GET_BURST, GET_BYTES, GET_WINDOW, HISTORY, Hash, LaneId,
    MAX_CHANNELS, MAX_INVITES, MAX_ONLINE, MAX_PICTURE, PUT_BURST, PUT_REFILL, Picture, Posted,
    Purpose, RELAY_BITRATES, ServerInfo, ServerMsg, ShareEnd, Token, User, UserId, VoiceId,
    VoiceSetup, WELCOME_PARTS, WIRE_REV, now_ms,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until};

use crate::index::Index;
use crate::members::Book;
use crate::pace::Bucket;
use crate::reads::Reads;
use crate::share::{self, Shares, To};
use crate::store::{Put, Writes};
use crate::voice::{Place, ToVoice};

pub const INBOX: usize = 1024;
/// The blobs a session stored last that an eviction keeps: a picture
/// names two, its full one and its thumbnail.
const UNNAMED: usize = 2;

/// Messages waiting for one link. A link that falls this far behind is dropped
/// so that it cannot slow down the others.
pub const OUTBOX: usize = 256;

/// The addresses no new link may come from, which each link reads as it
/// starts.
pub type IpBans = watch::Sender<HashSet<BanTarget>>;

/// Why a session ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// The server closes its link, for this reason.
    Closed(CloseReason),
    /// The client said `Bye`: its user disconnected, removed the server or
    /// quit.
    HungUp,
    /// Its link closed without a `Bye`, failed or went silent, as when the
    /// client's network drops or a proxy on the path closes it. The client
    /// logs in again once it can.
    Lost,
}

impl Ending {
    /// A share ends for good unless its sharer may be back soon: a new
    /// login of theirs replaced the link, or their client logs in again,
    /// as it does after these ends.
    fn share_end(self) -> ShareEnd {
        use CloseReason::{BadMessage, Replaced, TooSlow};
        match self {
            Self::Lost | Self::Closed(Replaced | TooSlow | BadMessage) => ShareEnd::Lost,
            Self::HungUp | Self::Closed(_) => ShareEnd::Stopped,
        }
    }
}

pub enum ToHub {
    /// The server stops: the hub drops every session without a word, as no
    /// close reason fits.
    Stop,
    Join(Login),
    /// The link numbered `conn` ended.
    Leave {
        conn: u64,
        ending: Ending,
    },
    Act {
        id: UserId,
        conn: u64,
        act: Act,
    },
    /// A blob link of the user opens; `None` refuses it.
    Blobs {
        id: UserId,
        grant: oneshot::Sender<Option<Grant>>,
    },
    /// A request from a blob link of the session `conn`. A dropped answer
    /// means the session has ended.
    Blob {
        id: UserId,
        conn: u64,
        ask: Ask,
    },
}

/// What a blob link holds of the session it serves.
pub struct Grant {
    pub conn: u64,
    /// Changes never; fails once the session ends.
    pub end: watch::Receiver<()>,
}

pub enum Ask {
    /// When the link may send the blob, after what the user fetched
    /// before, and its size; `None` when the server has none.
    Get {
        hash: Hash,
        at: oneshot::Sender<Option<(Instant, u32)>>,
    },
    /// When the link may take the next `Put`, of `size` bytes, after the
    /// user's earlier ones; `None` when the blob could not fit the quota
    /// even after an eviction.
    Put {
        hash: Hash,
        size: usize,
        at: oneshot::Sender<Option<Instant>>,
    },
    /// A blob the link checked, for the index and then the disk, whether
    /// or not its session still lasts.
    Store(Put),
}

/// A request from a link, which has checked it against the protocol's
/// bounds.
pub enum Act {
    Msg(ClientMsg),
    /// Where the session's media sockets may be reached, as the link
    /// checked them.
    Candidates(Vec<Candidate>),
}

pub struct Login {
    pub id: UserId,
    pub name: String,
    pub avatar: Option<Hash>,
    pub invite: Option<Token>,
    /// The link's address, the only one voice may come from.
    pub ip: IpAddr,
    pub conn: u64,
    /// The link's session revision.
    pub rev: u16,
    pub out: Outbox,
    /// Hears once the login's membership write is on the disk; the link
    /// holds the `Welcome` until then.
    pub saved: oneshot::Sender<()>,
}

/// What the hub holds to reach one link. `close` goes past the queue, so a
/// link learns at once that it is dropped, even when its queue is full.
pub struct Outbox {
    pub tx: mpsc::Sender<ServerMsg>,
    pub close: oneshot::Sender<CloseReason>,
}

struct Session {
    name: String,
    /// The member's, which stays while they are one.
    color: Color,
    avatar: Option<Hash>,
    voice: VoiceId,
    conn: u64,
    rev: u16,
    /// Where the link comes from.
    ip: IpAddr,
    out: Outbox,
    place: Place,
    /// Where the other end of each of its lanes may punch it.
    candidates: Vec<Candidate>,
    /// Dropped with the session, which ends its blob links; its receivers
    /// count them.
    blobs: watch::Sender<()>,
    /// The last blobs this session stored, which it may be about to name:
    /// a picture names two. They stay through an eviction until it does.
    stored: VecDeque<Hash>,
}

/// What one user may still put and fetch. It outlasts the user's sessions,
/// so a new login starts with what the last one left.
struct Budget {
    puts: Bucket,
    gets: Bucket,
}

impl Budget {
    fn new() -> Self {
        Self {
            puts: Bucket::new(PUT_REFILL * PUT_BURST as u32),
            gets: Bucket::new(get_cost(GET_BURST)),
        }
    }

    /// When the `Put` of `size` bytes may go: each `MAX_PICTURE` it holds
    /// or begins costs one `PUT_REFILL`.
    fn put(&mut self, size: usize, now: Instant) -> Instant {
        let cost = PUT_REFILL * size.div_ceil(MAX_PICTURE) as u32;
        self.puts.take(cost, now)
    }

    fn get(&mut self, size: usize, now: Instant) -> Instant {
        self.gets.take(get_cost(size), now)
    }

    fn idle(&self, now: Instant) -> bool {
        self.puts.full(now) && self.gets.full(now)
    }
}

/// The time the gets budget takes to refill `bytes`.
fn get_cost(bytes: usize) -> std::time::Duration {
    GET_WINDOW.mul_f64(bytes as f64 / GET_BYTES as f64)
}

/// What the server kept on its disk, as it starts.
pub struct Kept {
    /// Each channel's last `HISTORY` chat messages, oldest first: the
    /// database's tail, kept here so that no one entering a channel waits
    /// for the disk.
    pub recent: HashMap<ChannelId, VecDeque<Chat>>,
    pub book: Book,
    pub index: Index,
    pub next_seq: u64,
    pub reads: Reads,
}

/// The most one relayed lane may take of the `relay_mbps` the server
/// relays together.
pub fn relay_ceiling(relay_mbps: u32) -> u32 {
    let total = u64::from(relay_mbps) * 1_000_000;
    total.min(u64::from(*RELAY_BITRATES.end())) as u32
}

struct Hub {
    recent: HashMap<ChannelId, VecDeque<Chat>>,
    reads: Reads,
    online: HashMap<UserId, Session>,
    /// By user, while online or while what they spent still counts.
    budgets: HashMap<UserId, Budget>,
    voice: mpsc::UnboundedSender<ToVoice>,
    writes: Writes,
    book: Book,
    index: Index,
    /// A blob may have lost what kept it through an eviction.
    pins_dropped: bool,
    address: Option<String>,
    last_id: u32,
    next_seq: u64,
    shares: Shares,
    /// Where each member's latest link since the start came from, for a
    /// ban of their address once they are gone.
    last_ips: HashMap<UserId, IpAddr>,
    ip_bans: IpBans,
    /// The admins everyone online last heard of.
    admins: u16,
}

pub async fn run(
    mut rx: mpsc::Receiver<ToHub>,
    voice: mpsc::UnboundedSender<ToVoice>,
    writes: Writes,
    kept: Kept,
    (address, relay_mbps): (Option<String>, u32),
    ip_bans: IpBans,
) {
    let mut hub = Hub::new(voice, writes, kept, (address, relay_mbps), ip_bans);
    // A quota made smaller since the last run applies at once.
    hub.evict();
    loop {
        let lost = hub.shares.lost_until();
        tokio::select! {
            msg = rx.recv() => match msg {
                None | Some(ToHub::Stop) => return,
                Some(ToHub::Join(login)) => hub.join(login),
                Some(ToHub::Leave { conn, ending }) => hub.leave(conn, ending),
                Some(ToHub::Act { id, conn, act }) => hub.act(id, conn, act),
                Some(ToHub::Blobs { id, grant }) => hub.grant(id, grant),
                Some(ToHub::Blob { id, conn, ask }) => hub.blob(id, conn, ask),
            },
            () = sleep_until(lost.unwrap_or_else(Instant::now)), if lost.is_some() => {
                let news = hub.shares.expire(Instant::now());
                hub.deliver(news);
            }
        }
        hub.settle();
    }
}

impl Hub {
    fn new(
        voice: mpsc::UnboundedSender<ToVoice>,
        writes: Writes,
        kept: Kept,
        (address, relay_mbps): (Option<String>, u32),
        ip_bans: IpBans,
    ) -> Self {
        let Kept {
            recent,
            mut book,
            index,
            next_seq,
            reads,
        } = kept;
        book.set_relay_ceiling(relay_ceiling(relay_mbps));
        let book_admins = book.admins();
        let hub = Self {
            recent,
            reads,
            online: HashMap::new(),
            budgets: HashMap::new(),
            voice,
            writes,
            book,
            index,
            pins_dropped: false,
            address,
            last_id: 0,
            next_seq,
            shares: Shares::new(relay_mbps),
            last_ips: HashMap::new(),
            ip_bans,
            admins: book_admins,
        };
        hub.tell_voice();
        hub.ip_bans.send_replace(hub.book.ip_bans());
        hub
    }

    /// What the voice task needs of the server's info.
    fn tell_voice(&self) {
        let info = &self.book.info;
        let _ = self.voice.send(ToVoice::Settings {
            quality: info.channels.iter().map(|c| (c.id, c.quality)).collect(),
            relay_bitrate: info.relay_bitrate,
        });
    }

    fn join(&mut self, login: Login) {
        let Login {
            id,
            name,
            avatar,
            invite,
            ip,
            conn,
            rev,
            out,
            saved,
        } = login;
        // A link that ended before the hub took its login has dropped its
        // queue. Such a login changes nothing, so no one hears of a user who
        // was never reachable.
        // The Welcome's parts, the History, the Unread, the Shares and the
        // Admins. A link's queue holds `OUTBOX`; a test may make one too
        // small for a split Welcome.
        let first = (WELCOME_PARTS + 4).min(out.tx.max_capacity());
        let Ok(first) = out.tx.try_reserve_many(first) else {
            return;
        };
        let online_full = !self.online.contains_key(&id) && self.online.len() >= MAX_ONLINE;
        let new = !self.book.members.contains_key(&id);
        if let Err(reason) = (self.book).admit(id, ip, &name, invite, now_ms(), online_full) {
            let _ = out.close.send(reason);
            return;
        }
        // A new member has read what came before them.
        if new {
            for (channel, last) in self.lasts(WIRE_REV) {
                self.mark(id, channel, last);
            }
        }
        let members = &self.book.members;
        self.last_ips.retain(|m, _| members.contains_key(m));
        self.last_ips.insert(id, ip);
        self.keep_book(Some(saved));
        self.end(id, Ending::Closed(CloseReason::Replaced));
        // One the server lacks counts as none; the client sees so in the
        // Welcome and uploads it.
        let avatar = avatar.filter(|h| self.index.fits(*h, Purpose::Avatar));
        if let Some(hash) = avatar {
            self.touch(hash);
        }
        let voice = VoiceSetup::generate(VoiceId(self.new_id()));
        let place = Place::new(self.book.info.channels[0].id, self.book.is_silenced(id));
        let _ = self.voice.send(ToVoice::Add(voice.clone(), ip, place));
        let mut users: Vec<_> = self
            .online
            .iter()
            .map(|(id, s)| self.user(*id, s))
            .collect();
        let color = self.book.members[&id].color;
        let me = User {
            id,
            name: name.clone(),
            voice: voice.id,
            channel: place.channel,
            state: place.state,
            avatar,
            admin: self.book.is_admin(id),
            color,
            silenced: place.silenced,
        };
        users.push(me.clone());
        let info = self.book.info.clone();
        let welcome = ServerMsg::welcome(users, info, voice.clone(), rev);
        let history = self.history(place.channel);
        let unread = self.reads.unread(id, &self.lasts(rev));
        let shares = ServerMsg::Shares(self.shares.all());
        let admins = self.book.admins();
        debug_assert!(welcome.len() + 3 < first.len());
        let rest = [history, unread, shares, ServerMsg::Admins(admins)];
        for (permit, msg) in first.zip(welcome.into_iter().chain(rest)) {
            permit.send(msg);
        }
        let session = Session {
            name,
            color,
            avatar,
            voice: voice.id,
            conn,
            rev,
            ip,
            out,
            place,
            candidates: Vec::new(),
            blobs: watch::Sender::new(()),
            stored: VecDeque::new(),
        };
        self.online.insert(id, session);
        let now = Instant::now();
        let online = &self.online;
        (self.budgets).retain(|id, b| online.contains_key(id) || !b.idle(now));
        // The new user is online before the news, so it also hears of every
        // session the news ends.
        self.send(To::AllBut(id), ServerMsg::Joined(me));
        // An admin invite may have made one more.
        if admins != self.admins {
            self.admins = admins;
            self.send(To::AllBut(id), ServerMsg::Admins(admins));
        }
    }

    /// Tells everyone online how many admins there are, once it changed.
    fn tell_admins(&mut self) {
        let admins = self.book.admins();
        if admins != self.admins {
            self.admins = admins;
            self.send(To::All, ServerMsg::Admins(admins));
        }
    }

    /// A link ends. A session that a newer link replaced is already gone,
    /// and a link that never logged in has none.
    fn leave(&mut self, conn: u64, ending: Ending) {
        let ended = self.online.iter().find(|(_, s)| s.conn == conn);
        if let Some(id) = ended.map(|(id, _)| *id) {
            self.end(id, ending);
        }
    }

    /// Requests from a link that a newer one replaced change nothing.
    fn act(&mut self, id: UserId, conn: u64, act: Act) {
        let Some(s) = self.online.get_mut(&id).filter(|s| s.conn == conn) else {
            return;
        };
        let (place, rev) = (s.place, s.rev);
        let msg = match act {
            Act::Candidates(candidates) => {
                s.candidates.clone_from(&candidates);
                let news = (self.shares.lanes_of(id).into_iter())
                    .map(|(lane, peer)| {
                        let candidates = candidates.clone();
                        (To::User(peer), ServerMsg::Candidates { lane, candidates })
                    })
                    .collect();
                self.deliver(news);
                return;
            }
            Act::Msg(msg) => msg,
        };
        match msg {
            ClientMsg::Ping => self.send(To::User(id), ServerMsg::Pong),
            ClientMsg::Move(channel)
                if channel != place.channel && self.book.info.channel(channel).is_some() =>
            {
                self.relocate(id, channel, None);
            }
            // The user is there already, as an admin moved them, or the
            // channel went since they asked. Each Move has its answer, so
            // a client counts the ones on their way.
            ClientMsg::Move(_) => {
                let channel = place.channel;
                self.send(
                    To::User(id),
                    ServerMsg::Moved {
                        id,
                        channel,
                        by: None,
                    },
                );
            }
            ClientMsg::SetState(state) => {
                if state != place.state {
                    s.place.state = state;
                    let _ = self.voice.send(ToVoice::Place(s.voice, s.place));
                    self.send(To::All, ServerMsg::State { id, state });
                }
            }
            ClientMsg::Say {
                say_id,
                text,
                mut mentions,
                image,
                file,
            } => {
                let (name, color, channel) = (s.name.clone(), s.color, place.channel);
                let pictured = image.iter().flat_map(|p| [p.full, p.thumb]);
                let named: Vec<_> = pictured.chain(file.as_ref().map(|f| f.hash)).collect();
                // A client sends a message again when its link dropped
                // before the echo: the author gets the copy taken then.
                let recent = self.recent.get(&channel).into_iter().flatten();
                let taken = recent.rev().find(|c| c.from == id && c.say_id == say_id);
                if let Some(chat) = taken.cloned() {
                    self.named(id, &named);
                    return self.send(To::User(id), ServerMsg::Chat { channel, chat });
                }
                if image.is_some_and(|p| !self.fits(p))
                    || file.as_ref().is_some_and(|f| !self.holds(f))
                {
                    return self.send(To::User(id), ServerMsg::NotSaid(say_id));
                }
                // A mention of someone no longer a member marks nothing.
                mentions.retain(|m| self.book.members.contains_key(&m.user));
                let chat = Chat {
                    seq: self.next_seq,
                    from: id,
                    say_id,
                    name,
                    color,
                    at: now_ms(),
                    text,
                    mentions,
                    image,
                    file,
                };
                if !self.say(channel, chat) {
                    return self.send(To::User(id), ServerMsg::SayBusy(say_id));
                }
                self.next_seq += 1;
                for hash in &named {
                    self.touch(*hash);
                }
                self.named(id, &named);
            }
            ClientMsg::SetAvatar(avatar) => {
                if avatar.is_some_and(|h| !self.index.fits(h, Purpose::Avatar)) {
                    return self.send(To::User(id), ServerMsg::Denied(Denied::NoImage));
                }
                if s.avatar != avatar {
                    s.avatar = avatar;
                    if let Some(hash) = avatar {
                        self.touch(hash);
                    }
                    self.named(id, avatar.as_slice());
                    self.send(To::All, ServerMsg::Avatar { id, avatar });
                }
            }
            ClientMsg::Rename(name) => {
                if name != s.name {
                    s.name.clone_from(&name);
                    self.book.rename(id, &name);
                    self.send(To::All, ServerMsg::Renamed { id, name });
                }
            }
            ClientMsg::Share {
                id: share,
                kind,
                paused,
                encodes,
            } => {
                let share = share::Share {
                    id: share,
                    kind,
                    paused,
                    encodes,
                    channel: place.channel,
                    rev,
                };
                let news = self.shares.share(id, share, now_ms());
                self.deliver(news);
            }
            ClientMsg::StopShare => {
                let news = self.shares.stop(id, ShareEnd::Stopped);
                self.deliver(news);
            }
            ClientMsg::Watch { share, decodes } => {
                let lane = LaneId(self.new_id());
                let channel = place.channel;
                let online = &self.online;
                let at = |user| {
                    online
                        .get(&user)
                        .map_or(Vec::new(), |s| s.candidates.clone())
                };
                let news = (self.shares).watch(id, channel, share, decodes, lane, rev, at);
                self.deliver(news);
            }
            ClientMsg::Unwatch => {
                let news = self.shares.unwatch(id);
                self.deliver(news);
            }
            ClientMsg::Read { channel, seq } => {
                if self.book.info.channel(channel).is_some() {
                    self.mark(id, channel, seq);
                }
            }
            ClientMsg::Relay(lane) => {
                let bitrate = self.book.info.relay_bitrate;
                let (news, relay) = self.shares.relay(id, lane, bitrate);
                if let Some((setup, ends)) = relay {
                    let voice = |user| self.online.get(&user).map(|s| s.voice);
                    if let [Some(sharer), Some(watcher)] = ends.map(voice) {
                        let _ = self.voice.send(ToVoice::Relay(setup, [sharer, watcher]));
                    }
                }
                self.deliver(news);
            }
            ClientMsg::Unrelay(lane) => {
                if self.shares.unrelay(id, lane) {
                    let _ = self.voice.send(ToVoice::Unrelay(lane));
                }
            }
            other => {
                self.manage(id, other);
                self.tell_admins();
            }
        }
    }

    /// Moves the user online as `id` to `channel`, as they asked or, `by`
    /// an admin, as the admin did. The share and watch of the user end.
    fn relocate(&mut self, id: UserId, channel: ChannelId, by: Option<UserId>) {
        if self
            .online
            .get(&id)
            .is_none_or(|s| s.place.channel == channel)
        {
            return;
        }
        // While the hub still has the user in the old channel, so that
        // its own share's end reaches it too.
        let news = self.shares.leave(id, ShareEnd::Stopped, Instant::now());
        self.deliver(news);
        // A delivery may have dropped the session.
        let Some(s) = self.online.get_mut(&id) else {
            return;
        };
        s.place.channel = channel;
        let _ = self.voice.send(ToVoice::Place(s.voice, s.place));
        self.send(To::All, ServerMsg::Moved { id, channel, by });
        self.send(To::User(id), self.history(channel));
    }

    /// Every request about the server gets an answer or news, but one
    /// that changes nothing.
    fn manage(&mut self, by: UserId, request: ClientMsg) {
        let now = now_ms();
        let done = match request {
            ClientMsg::Members => {
                self.send(To::User(by), ServerMsg::Members(self.book.list()));
                Ok(())
            }
            ClientMsg::Invite { days, admin } => {
                let answer = match self.book.invite(by, days, admin, now) {
                    Ok((token, expires)) => ServerMsg::Invite {
                        token,
                        expires,
                        addr: self.address.clone(),
                    },
                    Err(denied) => ServerMsg::InviteDenied(denied),
                };
                return self.send(To::User(by), answer);
            }
            ClientMsg::Redeem(token) => {
                if self.book.redeem(by, token, now) {
                    let news = ServerMsg::Admin {
                        id: by,
                        admin: true,
                    };
                    self.send(To::All, news);
                }
                return;
            }
            ClientMsg::SetAdmin { id, admin } => {
                self.book.set_admin(by, id, admin).map(|changed| {
                    if changed {
                        self.send(To::All, ServerMsg::Admin { id, admin });
                    }
                })
            }
            ClientMsg::Remove(id) => self.book.remove(by, id).map(|()| {
                self.end(id, Ending::Closed(CloseReason::Removed));
                self.send(To::All, ServerMsg::Removed(id));
            }),
            ClientMsg::SetServerName(name) => self.set_info(by, |info| info.name = Some(name)),
            ClientMsg::SetServerIcon(icon) => self.set_icon(by, icon, |info| &mut info.icon),
            ClientMsg::SetChannelIcon { channel, icon } => (self.admin(by))
                .and_then(|()| icon.map_or(Ok(()), |hash| self.check_icon(by, hash)))
                .and_then(|()| self.set_channel(by, channel, |c| c.icon = icon)),
            ClientMsg::SetChannelQuality { channel, quality } => {
                self.set_channel(by, channel, |c| c.quality = quality)
            }
            ClientMsg::SetRelayBitrate(bitrate) => self.set_relay_bitrate(by, bitrate),
            ClientMsg::SetOpen(open) => self.set_info(by, |info| info.open = open),
            ClientMsg::Ban { id, ip } => self.ban(by, id, ip, now),
            ClientMsg::Unban(target) => self.book.unban(by, target).map(|_| {
                self.ip_bans.send_replace(self.book.ip_bans());
                self.bans_to(by);
            }),
            ClientMsg::Bans => self
                .book
                .is_admin(by)
                .then(|| self.bans_to(by))
                .ok_or(Denied::NotAdmin),
            ClientMsg::Invites => {
                let open = self.book.open_invites(by, now, MAX_INVITES);
                return self.send(To::User(by), ServerMsg::Invites(open));
            }
            ClientMsg::Revoke(token) => {
                self.book.revoke(by, token);
                let open = self.book.open_invites(by, now, MAX_INVITES);
                return self.send(To::User(by), ServerMsg::Invites(open));
            }
            ClientMsg::CreateChannel(name) => self.create_channel(by, name),
            ClientMsg::DeleteChannel(channel) => self.delete_channel(by, channel),
            ClientMsg::RenameChannel { channel, name } => (self.admin(by))
                .and_then(|()| self.free_name(channel, &name))
                .and_then(|()| self.set_channel(by, channel, |c| c.name = name)),
            ClientMsg::PlaceChannel { channel, before } => self.place_channel(by, channel, before),
            ClientMsg::MoveUser { id, channel } => (self.admin(by)).and_then(|()| {
                self.book.info.channel(channel).ok_or(Denied::NoChannel)?;
                self.online.get(&id).ok_or(Denied::NotOnline)?;
                self.relocate(id, channel, Some(by));
                Ok(())
            }),
            ClientMsg::Silence { id, silenced } => self.silence(by, id, silenced),
            ClientMsg::Kick(id) => (self.admin(by)).and_then(|()| {
                if id == by {
                    return Err(Denied::Yourself);
                }
                self.online.get(&id).ok_or(Denied::NotOnline)?;
                self.end(id, Ending::Closed(CloseReason::Kicked));
                Ok(())
            }),
            _ => Ok(()),
        };
        if let Err(denied) = done {
            self.send(To::User(by), ServerMsg::Denied(denied));
        }
    }

    /// Ends the member's session, tells everyone they are gone, and
    /// answers with the bans; any other link from their address stays
    /// until it ends.
    fn ban(&mut self, by: UserId, id: UserId, ip: bool, now: u64) -> Result<(), Denied> {
        if !self.book.is_admin(by) {
            return Err(Denied::NotAdmin);
        }
        let from = self.online[&by].ip;
        let last = self.online.get(&id).map(|s| s.ip);
        let ip = match last.or(self.last_ips.get(&id).copied()) {
            Some(last) if ip => Some(last),
            None if ip => return Err(Denied::NoAddress),
            _ => None,
        };
        self.book.ban(by, id, ip, from, now)?;
        self.ip_bans.send_replace(self.book.ip_bans());
        self.last_ips.remove(&id);
        self.end(id, Ending::Closed(CloseReason::Banned));
        self.send(To::All, ServerMsg::Removed(id));
        self.bans_to(by);
        Ok(())
    }

    /// The voice relay holds the session, if any, to the mute before
    /// anyone hears of it.
    fn silence(&mut self, by: UserId, id: UserId, silenced: bool) -> Result<(), Denied> {
        if !self.book.silence(by, id, silenced)? {
            return Ok(());
        }
        if let Some(s) = self.online.get_mut(&id) {
            s.place.silenced = silenced;
            let _ = self.voice.send(ToVoice::Place(s.voice, s.place));
        }
        self.send(To::All, ServerMsg::Silenced { id, silenced });
        Ok(())
    }

    fn bans_to(&mut self, by: UserId) {
        if let Ok(bans) = self.book.list_bans(by) {
            self.send(To::User(by), ServerMsg::Bans(bans));
        }
    }

    fn set_info(
        &mut self,
        by: UserId,
        change: impl FnOnce(&mut ServerInfo),
    ) -> Result<(), howl_proto::Denied> {
        let mut info = self.book.info.clone();
        change(&mut info);
        let changed = self.book.set_info(by, info)?;
        self.announce(changed);
        Ok(())
    }

    /// Every lane relayed now takes the new bitrate at once, so a higher
    /// one must fit them all within what the relay may take.
    fn set_relay_bitrate(&mut self, by: UserId, bitrate: u32) -> Result<(), Denied> {
        self.admin(by)?;
        if !self.shares.carries(0, bitrate) {
            return Err(Denied::RelayBusy);
        }
        let changed = self.book.set_relay_bitrate(by, bitrate)?;
        self.announce(changed);
        Ok(())
    }

    fn announce(&mut self, changed: bool) {
        if changed {
            // Before the news, so voice a client sends at a new quality
            // after hearing it finds its budget.
            self.tell_voice();
            self.send(To::All, ServerMsg::Server(self.book.info.clone()));
        }
    }

    fn set_channel(
        &mut self,
        by: UserId,
        id: ChannelId,
        change: impl FnOnce(&mut ChannelInfo),
    ) -> Result<(), Denied> {
        self.admin(by)?;
        let mut info = self.book.info.clone();
        let channel = info.channels.iter_mut().find(|c| c.id == id);
        change(channel.ok_or(Denied::NoChannel)?);
        let changed = self.book.set_info(by, info)?;
        self.announce(changed);
        Ok(())
    }

    /// A new channel takes the id after the last one given, so no id
    /// ever names two channels.
    fn create_channel(&mut self, by: UserId, name: String) -> Result<(), Denied> {
        self.admin(by)?;
        let channels = &self.book.info.channels;
        if channels.len() >= MAX_CHANNELS {
            return Err(Denied::TooManyChannels);
        }
        if channels.iter().any(|c| c.name == name) {
            return Err(Denied::ChannelTaken);
        }
        let id = (self.book.last_channel.0.checked_add(1)).ok_or(Denied::TooManyChannels)?;
        let id = ChannelId(id);
        self.book.last_channel = id;
        self.set_info(by, |info| info.channels.push(ChannelInfo::new(id, name)))
    }

    /// The people in the channel move to the first one left before the
    /// channel goes, so no one is ever in a channel the server lacks. Its
    /// chat goes with it.
    fn delete_channel(&mut self, by: UserId, channel: ChannelId) -> Result<(), Denied> {
        self.admin(by)?;
        let channels = &self.book.info.channels;
        let at = (channels.iter().position(|c| c.id == channel)).ok_or(Denied::NoChannel)?;
        if channels.len() == 1 {
            return Err(Denied::LastChannel);
        }
        let to = channels[if at == 0 { 1 } else { 0 }].id;
        let inside: Vec<_> = (self.online.iter())
            .filter(|(_, s)| s.place.channel == channel)
            .map(|(id, _)| *id)
            .collect();
        for id in inside {
            self.relocate(id, to, Some(by));
        }
        self.recent.remove(&channel);
        self.set_info(by, |info| info.channels.retain(|c| c.id != channel))
    }

    fn place_channel(
        &mut self,
        by: UserId,
        channel: ChannelId,
        before: Option<ChannelId>,
    ) -> Result<(), Denied> {
        self.admin(by)?;
        let info = &self.book.info;
        let moved = info.channel(channel).ok_or(Denied::NoChannel)?.clone();
        if before.is_some_and(|b| info.channel(b).is_none()) {
            return Err(Denied::NoChannel);
        }
        if before == Some(channel) {
            return Ok(());
        }
        self.set_info(by, |info| {
            info.channels.retain(|c| c.id != channel);
            let at = before.and_then(|b| info.channels.iter().position(|c| c.id == b));
            info.channels
                .insert(at.unwrap_or(info.channels.len()), moved);
        })
    }

    /// Whether `name` is free for `channel`: no other channel has it.
    fn free_name(&self, channel: ChannelId, name: &str) -> Result<(), Denied> {
        let channels = &self.book.info.channels;
        if channels.iter().any(|c| c.id != channel && c.name == name) {
            return Err(Denied::ChannelTaken);
        }
        Ok(())
    }

    fn admin(&self, by: UserId) -> Result<(), Denied> {
        if self.book.is_admin(by) {
            Ok(())
        } else {
            Err(Denied::NotAdmin)
        }
    }

    /// An icon must fit, and only an admin learns whether it does.
    fn set_icon(
        &mut self,
        by: UserId,
        icon: Option<Hash>,
        slot: impl FnOnce(&mut ServerInfo) -> &mut Option<Hash>,
    ) -> Result<(), Denied> {
        self.admin(by)?;
        if let Some(hash) = icon {
            self.check_icon(by, hash)?;
        }
        self.set_info(by, |info| *slot(info) = icon)
    }

    fn check_icon(&mut self, by: UserId, icon: Hash) -> Result<(), Denied> {
        if !self.index.fits(icon, Purpose::Avatar) {
            return Err(Denied::NoImage);
        }
        self.touch(icon);
        self.named(by, &[icon]);
        Ok(())
    }

    /// The blobs a session names need their pin as stored no longer, and
    /// one its name replaced may have lost its own.
    fn named(&mut self, id: UserId, hashes: &[Hash]) {
        if let Some(s) = self.online.get_mut(&id) {
            s.stored.retain(|h| !hashes.contains(h));
        }
        self.pins_dropped = true;
    }

    /// Whether both blobs of the picture fit, and the full one has the
    /// sides the picture gives.
    fn fits(&self, p: Picture) -> bool {
        let full = self.index.get(p.full);
        full.is_some_and(|m| (m.width, m.height) == (p.width, p.height))
            && self.index.fits(p.full, Purpose::Full)
            && self.index.fits(p.thumb, Purpose::Thumb)
    }

    /// Whether the file's blob is here, of the size the file gives.
    fn holds(&self, f: &ChatFile) -> bool {
        let blob = self.index.get(f.hash);
        blob.is_some_and(|m| m.size == f.size) && self.index.fits(f.hash, Purpose::File)
    }

    /// Lets a blob link of the session in, while it has fewer than
    /// `BLOB_LINKS`.
    fn grant(&mut self, id: UserId, grant: oneshot::Sender<Option<Grant>>) {
        let session = self.online.get(&id);
        let open = session.filter(|s| s.blobs.receiver_count() < BLOB_LINKS);
        let _ = grant.send(open.map(|s| Grant {
            conn: s.conn,
            end: s.blobs.subscribe(),
        }));
    }

    fn blob(&mut self, id: UserId, conn: u64, ask: Ask) {
        // The index takes the blob and the disk queue gets it in one step,
        // and an eviction after both: the disk ends as the index does.
        if let Ask::Store(put) = ask {
            let hash = put.hash;
            self.index.add(hash, put.meta);
            if let Some(s) = self.online.get_mut(&id).filter(|s| s.conn == conn) {
                s.stored.push_back(hash);
                if s.stored.len() > UNNAMED {
                    s.stored.pop_front();
                }
            }
            self.writes.put(put);
            self.evict();
            return;
        }
        if !self.online.get(&id).is_some_and(|s| s.conn == conn) {
            return;
        }
        let now = Instant::now();
        let fits = match &ask {
            Ask::Put { hash, size, .. } => self.fits_quota(id, *hash, *size),
            _ => true,
        };
        let budget = self.budgets.entry(id).or_insert_with(Budget::new);
        match ask {
            Ask::Get { hash, at } => {
                let meta = self.index.get(hash);
                let _ = at.send(meta.map(|m| (budget.get(m.size as usize, now), m.size)));
                if meta.is_some() {
                    self.touch(hash);
                }
            }
            Ask::Put { size, at, .. } => {
                let _ = at.send(fits.then(|| budget.put(size, now)));
            }
            Ask::Store(_) => unreachable!(),
        }
    }

    /// Whether a blob of `size` bytes that `id` puts fits the quota once
    /// an eviction dropped all it may: what no eviction drops stays, and a
    /// blob kept already adds nothing. The blob itself takes the place of
    /// the oldest of the pins `id`'s session holds as stored. Large blobs
    /// (`> MAX_PICTURE`) also obey `index.large_quota()`.
    fn fits_quota(&self, id: UserId, hash: Hash, size: usize) -> bool {
        if self.index.get(hash).is_some() {
            return true;
        }
        let pinned = self.pins(|of| if of == id { UNNAMED - 1 } else { UNNAMED });
        let mut held_total = 0u64;
        let mut held_large = 0u64;
        for m in pinned.iter().filter_map(|h| self.index.get(*h)) {
            let bytes = u64::from(m.size);
            held_total += bytes;
            if m.size as usize > MAX_PICTURE {
                held_large += bytes;
            }
        }
        let fits_total = size as u64 <= self.index.quota.saturating_sub(held_total);
        let fits_large = size <= MAX_PICTURE
            || size as u64 <= self.index.large_quota().saturating_sub(held_large);
        fits_total && fits_large
    }

    /// What someone online shows, which no eviction drops: the avatars,
    /// the icons, and what each session stored last, which it is about to
    /// name.
    fn pinned(&self) -> HashSet<Hash> {
        self.pins(|_| UNNAMED)
    }

    /// As `pinned`, with the last `stored(id)` of what each session stored.
    fn pins(&self, stored: impl Fn(UserId) -> usize) -> HashSet<Hash> {
        let info = &self.book.info;
        let fresh = (self.online.iter())
            .flat_map(|(id, s)| s.stored.iter().rev().take(stored(*id)).copied());
        let avatars = self.online.values().filter_map(|s| s.avatar);
        let icons = (info.icon.into_iter()).chain(info.channels.iter().filter_map(|c| c.icon));
        avatars.chain(icons).chain(fresh).collect()
    }

    /// Drops the blobs used longest ago, but none `pinned`, while they
    /// take more than the quota.
    fn evict(&mut self) {
        let gone = self.index.evict(&self.pinned());
        if !gone.is_empty() {
            self.writes.unblob(gone);
        }
    }

    fn touch(&mut self, hash: Hash) {
        let now = now_ms();
        if self.index.touch(hash, now) {
            self.writes.used(hash, now);
        }
    }

    /// Queues a copy of the book for the disk once it changed, or once
    /// someone waits to hear that it is there.
    fn keep_book(&mut self, saved: Option<oneshot::Sender<()>>) {
        if self.book.take_changed() || saved.is_some() {
            // The book drops what is read by those no longer members and
            // in channels gone, as the disk does when it keeps the book.
            let (members, info) = (&self.book.members, &self.book.info);
            (self.reads).retain(|u| members.contains_key(u), |c| info.channel(c).is_some());
            self.writes.send_book(self.book.clone(), saved);
        }
    }

    /// After each message: queues the book for the disk, and drops what
    /// outgrew the quota once a blob lost its pin.
    fn settle(&mut self) {
        self.keep_book(None);
        if std::mem::take(&mut self.pins_dropped) {
            self.evict();
        }
    }

    fn say(&mut self, channel: ChannelId, chat: Chat) -> bool {
        if !self.writes.send_chat(channel, chat.clone()) {
            eprintln!("a chat message was not saved: the database is behind");
            return false;
        }
        let recent = self.recent.entry(channel).or_default();
        if recent.len() == HISTORY {
            recent.pop_front();
        }
        recent.push_back(chat.clone());
        // Its author has read it, and those it mentions have it to read.
        self.mark(chat.from, channel, chat.seq);
        let posted = Posted { channel, chat };
        self.reads.said(&posted);
        let Posted { channel, chat } = posted;
        self.send(To::All, ServerMsg::Chat { channel, chat });
        true
    }

    /// Each channel, in order, with the seq of its newest message that a
    /// peer of `rev` reads, 0 for none. An older client takes a newest
    /// message past those it holds as a gap, and drops the lines it holds,
    /// so it never hears of one it does not get.
    fn lasts(&self, rev: u16) -> Vec<(ChannelId, u64)> {
        let channels = self.book.info.channels.iter();
        let last = |c| {
            let recent = self.recent.get(&c).into_iter().flatten();
            let readable = recent.rev().find(|m| m.readable_at(rev));
            readable.map_or(0, |m| m.seq)
        };
        channels.map(|c| (c.id, last(c.id))).collect()
    }

    /// `user` has read `channel` up to `seq`, at most its newest message.
    fn mark(&mut self, user: UserId, channel: ChannelId, seq: u64) {
        let last = self.recent.get(&channel).and_then(|r| r.back());
        let seq = seq.min(last.map_or(0, |m| m.seq));
        if self.reads.mark(user, channel, seq) {
            self.writes.send_read(user, channel, seq);
        }
    }

    fn history(&self, channel: ChannelId) -> ServerMsg {
        let chats = self.recent.get(&channel).into_iter().flatten();
        ServerMsg::History {
            channel,
            chats: chats.cloned().collect(),
        }
    }

    /// Ends the session of `id`, if any: tells its link why, unless the
    /// link is gone, notes when the member was last seen, and tells
    /// everyone it left and what its share leaves to tell. Each session
    /// whose queue that fills ends in turn.
    fn end(&mut self, id: UserId, why: Ending) {
        let mut ending = vec![(id, why)];
        while let Some((id, why)) = ending.pop() {
            let Some(s) = self.online.remove(&id) else {
                continue;
            };
            let _ = self.voice.send(ToVoice::Remove(s.voice));
            if let Ending::Closed(reason) = why {
                let _ = s.out.close.send(reason);
            }
            self.book.saw(id, now_ms());
            // Its avatar and the blobs it stored last are pinned no longer.
            self.pins_dropped = true;
            let news = self.shares.leave(id, why.share_end(), Instant::now());
            self.unrelay(&news);
            for (to, msg) in [(To::All, ServerMsg::Left(id))].into_iter().chain(news) {
                let slow = self.post(to, msg).into_iter();
                ending.extend(slow.map(|id| (id, Ending::Closed(CloseReason::TooSlow))));
            }
        }
    }

    /// Queues all of `news` before it ends the sessions whose queue that
    /// fills, so that what their ends tell comes after all of it.
    fn deliver(&mut self, news: share::News) {
        self.unrelay(&news);
        let slow: Vec<_> = (news.into_iter())
            .flat_map(|(to, msg)| self.post(to, msg))
            .collect();
        for id in slow {
            self.end(id, Ending::Closed(CloseReason::TooSlow));
        }
    }

    /// Every lane that closes is news to its ends, so the relay forgets
    /// each one that `news` closes.
    fn unrelay(&self, news: &share::News) {
        for (_, msg) in news {
            if let ServerMsg::LaneClosed(id) = msg {
                let _ = self.voice.send(ToVoice::Unrelay(*id));
            }
        }
    }

    /// A voice session's or a lane's id. Never 0, and never an id in use
    /// by either, so a datagram cannot reach a session or a lane that a
    /// later one with the same id replaced.
    fn new_id(&mut self) -> u32 {
        loop {
            self.last_id = self.last_id.wrapping_add(1);
            let id = self.last_id;
            if id != 0
                && self.online.values().all(|s| s.voice.0 != id)
                && !self.shares.has_lane(LaneId(id))
            {
                return id;
            }
        }
    }

    /// Sends `msg` to each session in `to`, and ends each one whose queue
    /// is full.
    fn send(&mut self, to: To, msg: ServerMsg) {
        for id in self.post(to, msg) {
            self.end(id, Ending::Closed(CloseReason::TooSlow));
        }
    }

    /// Queues `msg` for each session in `to`, and returns those whose queue
    /// is full.
    fn post(&self, to: To, msg: ServerMsg) -> Vec<UserId> {
        (self.online.iter())
            .filter(|(id, _)| to.has(**id))
            .filter(|(_, s)| s.out.tx.try_send(msg.clone()).is_err())
            .map(|(id, _)| *id)
            .collect()
    }
}

impl Hub {
    fn user(&self, id: UserId, session: &Session) -> User {
        User {
            id,
            name: session.name.clone(),
            voice: session.voice,
            channel: session.place.channel,
            state: session.place.state,
            avatar: session.avatar,
            admin: self.book.is_admin(id),
            color: session.color,
            silenced: self.book.is_silenced(id),
        }
    }
}

#[cfg(test)]
mod tests {
    use howl_proto::{ChannelInfo, Codec};

    use howl_proto::{Mention, SayId, ShareId, ShareKind, VoiceQuality, VoiceState};

    use super::*;
    use crate::index::Meta;

    struct Link {
        id: UserId,
        rx: mpsc::Receiver<ServerMsg>,
        closed: oneshot::Receiver<CloseReason>,
    }

    impl Link {
        fn received(&mut self) -> Vec<ServerMsg> {
            std::iter::from_fn(|| self.rx.try_recv().ok()).collect()
        }
    }

    fn hub() -> (Hub, mpsc::UnboundedReceiver<ToVoice>) {
        relaying(crate::RELAY_MBPS, howl_proto::DEFAULT_RELAY_BITRATE)
    }

    /// A hub whose relay may take `relay_mbps`, where an admin set
    /// `relay_bitrate`.
    fn relaying(relay_mbps: u32, relay_bitrate: u32) -> (Hub, mpsc::UnboundedReceiver<ToVoice>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let writes = Writes::discard();
        let mut book = Book::new(
            ServerInfo {
                relay_bitrate,
                ..ServerInfo::default()
            },
            HashMap::new(),
            HashMap::new(),
        );
        book.info.channels = vec![
            ChannelInfo::new(ChannelId(1), "Lobby"),
            ChannelInfo::new(ChannelId(2), "Side"),
        ];
        let kept = Kept {
            recent: HashMap::new(),
            book,
            index: Index::new(HashMap::new(), 1 << 30),
            next_seq: 1,
            reads: Reads::default(),
        };
        let ip_bans = watch::Sender::new(HashSet::new());
        (Hub::new(tx, writes, kept, (None, relay_mbps), ip_bans), rx)
    }

    /// A login of `key` on the link `conn`, whose queue holds `queue`
    /// messages.
    fn login(key: [u8; 32], conn: u64, queue: usize, invite: Option<Token>) -> (Login, Link) {
        let id = UserId(key);
        let (tx, rx) = mpsc::channel(queue);
        let (close, closed) = oneshot::channel();
        let login = Login {
            id,
            name: format!("u{conn}"),
            avatar: None,
            invite,
            ip: [127, 0, 0, 1].into(),
            conn,
            rev: howl_proto::WIRE_REV,
            out: Outbox { tx, close },
            saved: oneshot::channel().0,
        };
        (login, Link { id, rx, closed })
    }

    /// Logs `key` in, with a new invite unless it is a member.
    fn join(hub: &mut Hub, key: [u8; 32], conn: u64, queue: usize) -> Link {
        let member = hub.book.members.contains_key(&UserId(key));
        let invite = (!member).then(|| hub.book.member_invite());
        let (login, link) = login(key, conn, queue, invite);
        hub.join(login);
        link
    }

    #[test]
    fn a_new_user_hears_of_a_session_dropped_by_its_join() {
        let (mut hub, _voice) = hub();
        // Its Welcome, History, Unread, Shares and Admins fill a queue of
        // five, so the next broadcast drops it.
        let mut slow = join(&mut hub, [1; 32], 1, 5);
        let mut new = join(&mut hub, [2; 32], 2, 16);
        let got = new.received();
        assert!(matches!(&got[0], ServerMsg::Welcome { users, .. } if users[0].id == slow.id));
        assert!(matches!(&got[1], ServerMsg::History { .. }));
        assert!(matches!(&got[2], ServerMsg::Unread { .. }));
        assert!(matches!(&got[3], ServerMsg::Shares(_)));
        assert_eq!(got[4], ServerMsg::Admins(0));
        assert_eq!(got[5..], [ServerMsg::Left(slow.id)]);
        assert_eq!(slow.closed.try_recv(), Ok(CloseReason::TooSlow));
        assert!(!hub.online.contains_key(&slow.id));
    }

    #[test]
    fn a_full_server_refuses_new_users_but_not_a_new_login() {
        let (mut hub, _voice) = hub();
        let mut links: Vec<Link> = (0..MAX_ONLINE)
            .map(|n| join(&mut hub, [n as u8; 32], n as u64, 1024))
            .collect();
        // Every key `[n; 32]` is taken; this one is not of that form.
        let mut key = [0u8; 32];
        key[0] = 1;
        let mut late = join(&mut hub, key, 999, 16);
        assert_eq!(late.closed.try_recv(), Ok(CloseReason::Full));
        assert!(late.received().is_empty(), "a refused user gets no Welcome");
        assert_eq!(hub.online.len(), MAX_ONLINE);

        let mut again = join(&mut hub, [0; 32], 1000, 1024);
        assert_eq!(links[0].closed.try_recv(), Ok(CloseReason::Replaced));
        assert!(matches!(again.received()[0], ServerMsg::Welcome { .. }));
        assert_eq!(hub.online.len(), MAX_ONLINE);
    }

    #[test]
    fn a_login_whose_link_ended_replaces_no_one() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        ann.received();
        let (ended, link) = login([1; 32], 2, 64, None);
        drop(link);
        hub.join(ended);
        assert!(ann.closed.try_recv().is_err(), "the session online ended");
        assert!(ann.received().is_empty());
    }

    #[test]
    fn a_late_request_or_leave_from_a_replaced_link_changes_nothing() {
        let (mut hub, _voice) = hub();
        let mut watcher = join(&mut hub, [1; 32], 1, 64);
        let first = join(&mut hub, [2; 32], 2, 64);
        let _second = join(&mut hub, [2; 32], 3, 64);
        watcher.received();
        let muted = VoiceState {
            muted: true,
            deafened: false,
        };
        hub.act(first.id, 2, Act::Msg(ClientMsg::SetState(muted)));
        let late = Act::Msg(ClientMsg::Say {
            say_id: SayId::generate(),
            text: "late".into(),
            mentions: Vec::new(),
            image: None,
            file: None,
        });
        hub.act(first.id, 2, late);
        hub.leave(2, Ending::Lost);
        assert!(watcher.received().is_empty());
        assert_eq!(hub.online[&first.id].place.state, VoiceState::default());
    }

    #[test]
    fn the_relay_learns_every_voice_session_and_forgets_dropped_ones() {
        let (mut hub, mut voice) = hub();
        let mut first = join(&mut hub, [1; 32], 1, 64);
        let _second = join(&mut hub, [1; 32], 2, 64);
        let ServerMsg::Welcome { voice: setup, .. } = &first.received()[0] else {
            panic!()
        };
        let mut got = std::iter::from_fn(|| voice.try_recv().ok());
        assert!(matches!(got.next(), Some(ToVoice::Settings { .. })));
        assert!(matches!(got.next(), Some(ToVoice::Add(s, _, _)) if s.id == setup.id));
        assert!(matches!(got.next(), Some(ToVoice::Remove(id)) if id == setup.id));
        assert!(matches!(got.next(), Some(ToVoice::Add(s, _, _)) if s.id != setup.id));
    }

    #[test]
    fn a_session_too_slow_for_an_answer_is_dropped() {
        // Its Welcome, History, Unread, Shares and Admins fill all of the
        // queue but the room for a move's own news, so the answer finds it
        // full.
        for (act, queue) in [
            (Act::Msg(ClientMsg::Ping), 5),
            (Act::Msg(ClientMsg::Move(ChannelId(2))), 6),
        ] {
            let (mut hub, _voice) = hub();
            let mut watcher = join(&mut hub, [1; 32], 1, 64);
            let mut slow = join(&mut hub, [2; 32], 2, queue);
            watcher.received();
            hub.book.members.get_mut(&slow.id).unwrap().seen = 5;
            let before = now_ms();
            hub.act(slow.id, 2, act);
            assert_eq!(slow.closed.try_recv(), Ok(CloseReason::TooSlow));
            assert_eq!(watcher.received().last(), Some(&ServerMsg::Left(slow.id)));
            assert!(!hub.online.contains_key(&slow.id));
            assert!(
                hub.book.members[&slow.id].seen >= before,
                "seen at the drop"
            );
        }
    }

    fn share(hub: &mut Hub, link: &Link, conn: u64) {
        let (kind, paused) = (ShareKind::Window, false);
        let encodes = [Codec::H264].into_iter().collect();
        let act = Act::Msg(ClientMsg::Share {
            id: ShareId(u64::from(link.id.0[0])),
            kind,
            paused,
            encodes,
        });
        hub.act(link.id, conn, act);
    }

    fn watch(hub: &mut Hub, link: &Link, conn: u64, of: &Link) {
        let decodes = [Codec::H264].into_iter().collect();
        let share = hub.shares.info(of.id).map_or(ShareId(0), |s| s.id);
        let act = Act::Msg(ClientMsg::Watch { share, decodes });
        hub.act(link.id, conn, act);
    }

    fn lane_of(got: &[ServerMsg]) -> LaneId {
        (got.iter())
            .find_map(|m| match m {
                ServerMsg::Lane { lane, .. } => Some(lane.id),
                _ => None,
            })
            .expect("a lane")
    }

    #[test]
    fn a_move_ends_the_share_and_its_lanes_before_the_move() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        let mut cy = join(&mut hub, [3; 32], 3, 64);
        hub.act(cy.id, 3, Act::Msg(ClientMsg::Move(ChannelId(2))));
        share(&mut hub, &cy, 3);
        share(&mut hub, &ann, 1);
        watch(&mut hub, &bob, 2, &ann);
        let lane = lane_of(&bob.received());
        ann.received();
        cy.received();

        let anns = hub.shares.info(ann.id).unwrap().id;
        hub.act(ann.id, 1, Act::Msg(ClientMsg::Move(ChannelId(2))));
        let got = ann.received();
        let ended = |m: &ServerMsg| {
            *m == ServerMsg::ShareEnded {
                id: anns,
                end: ShareEnd::Stopped,
            }
        };
        let at = |f: &dyn Fn(&ServerMsg) -> bool| got.iter().position(f).unwrap();
        assert!(at(&ended) < at(&|m| matches!(m, ServerMsg::Moved { .. })));
        assert!(got.contains(&ServerMsg::LaneClosed(lane)));
        assert!(
            !got.iter().any(|m| matches!(m, ServerMsg::ShareStarted(_))),
            "every share is known already: no share starts as one enters"
        );
        let bobs = bob.received();
        assert!(bobs.contains(&ServerMsg::LaneClosed(lane)));
        assert!(bobs.iter().any(ended));
        assert!(cy.received().iter().any(ended), "everyone hears it");
    }

    /// The relay forwards a lane once the hub grants it, for the voice
    /// sessions of its two ends, and forgets it when the lane closes.
    #[test]
    fn a_relayed_lane_goes_to_the_relay_until_it_closes() {
        let (mut hub, mut voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        share(&mut hub, &ann, 1);
        watch(&mut hub, &bob, 2, &ann);
        let lane = lane_of(&bob.received());
        ann.received();
        while voice.try_recv().is_ok() {}
        hub.act(ann.id, 1, Act::Msg(ClientMsg::Relay(lane)));
        assert_eq!(ann.received(), [ServerMsg::Relayed(lane)]);
        assert_eq!(bob.received(), [ServerMsg::Relayed(lane)]);
        let ends = [ann.id, bob.id].map(|u| hub.online[&u].voice);
        let Ok(ToVoice::Relay(setup, to)) = voice.try_recv() else {
            panic!("no relay")
        };
        assert_eq!((setup.id, to), (lane, ends));
        hub.act(bob.id, 2, Act::Msg(ClientMsg::Unwatch));
        assert!(matches!(voice.try_recv(), Ok(ToVoice::Unrelay(id)) if id == lane));
    }

    /// A sharer whose lane moved to a straight path gives the relay back:
    /// the relay forgets the lane, the hub counts its room free, and the
    /// lane may be relayed again. Only the lane's sharer gives it back.
    #[test]
    fn a_sharer_gives_back_the_relay_of_a_lane_that_moved() {
        let (mut hub, mut voice) = relaying(5, 2_500_000);
        let first = hub.book.admin_invite(false);
        let (login, ann) = login([1; 32], 1, 64, first);
        hub.join(login);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        share(&mut hub, &ann, 1);
        watch(&mut hub, &bob, 2, &ann);
        let lane = lane_of(&bob.received());
        hub.act(ann.id, 1, Act::Msg(ClientMsg::Relay(lane)));
        assert_eq!(bob.received(), [ServerMsg::Relayed(lane)]);
        assert!(!hub.shares.carries(2, 2_500_000), "one lane holds the room");
        while voice.try_recv().is_ok() {}
        hub.act(bob.id, 2, Act::Msg(ClientMsg::Unrelay(lane)));
        assert!(voice.try_recv().is_err(), "the watcher's is no matter");
        hub.act(ann.id, 1, Act::Msg(ClientMsg::Unrelay(lane)));
        assert!(matches!(voice.try_recv(), Ok(ToVoice::Unrelay(id)) if id == lane));
        assert!(hub.shares.carries(2, 2_500_000), "the room is free");
        hub.act(ann.id, 1, Act::Msg(ClientMsg::Unrelay(lane)));
        assert!(voice.try_recv().is_err(), "once");
        hub.act(ann.id, 1, Act::Msg(ClientMsg::Relay(lane)));
        assert_eq!(bob.received(), [ServerMsg::Relayed(lane)], "again");
    }

    /// Mutation proof: every lane relayed takes a new relay bitrate at
    /// once, so a higher one that would take them past `--relay-mbps`
    /// is refused, and a lower one goes.
    #[test]
    fn a_higher_relay_bitrate_must_fit_the_lanes_relayed_now() {
        let (mut hub, _voice) = relaying(5, 2_500_000);
        let first = hub.book.admin_invite(false);
        let (login, mut ann) = login([1; 32], 1, 64, first);
        hub.join(login);
        share(&mut hub, &ann, 1);
        let mut watchers = Vec::new();
        for n in 2..=3u8 {
            let mut w = join(&mut hub, [n; 32], u64::from(n), 64);
            watch(&mut hub, &w, u64::from(n), &ann);
            let lane = lane_of(&w.received());
            hub.act(ann.id, 1, Act::Msg(ClientMsg::Relay(lane)));
            assert_eq!(w.received(), [ServerMsg::Relayed(lane)]);
            watchers.push(w);
        }
        ann.received();
        hub.act(ann.id, 1, Act::Msg(ClientMsg::SetRelayBitrate(3_000_000)));
        assert_eq!(ann.received(), [ServerMsg::Denied(Denied::RelayBusy)]);
        assert_eq!(hub.book.info.relay_bitrate, 2_500_000);
        hub.act(ann.id, 1, Act::Msg(ClientMsg::SetRelayBitrate(2_000_000)));
        assert_eq!(hub.book.info.relay_bitrate, 2_000_000);
        hub.act(watchers[0].id, 2, Act::Msg(ClientMsg::Unwatch));
        hub.act(ann.id, 1, Act::Msg(ClientMsg::SetRelayBitrate(5_000_000)));
        assert_eq!(hub.book.info.relay_bitrate, 5_000_000, "one lane left");
    }

    /// The operator's ceiling holds the rate the relay takes, not the one
    /// the admin set: the book keeps that for when the ceiling rises.
    #[test]
    fn a_lower_relay_ceiling_keeps_the_admins_relay_bitrate() {
        let (mut hub, _voice) = relaying(5, 8_000_000);
        assert_eq!(hub.book.info.relay_bitrate, 5_000_000);
        assert_eq!(hub.book.relay_asked(), 8_000_000);
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        assert_eq!(hub.book.relay_asked(), 8_000_000);
        let ServerMsg::Welcome { server, .. } = &ann.received()[0] else {
            panic!("no welcome")
        };
        assert_eq!(server.relay_bitrate, 5_000_000);
    }

    /// Fills the queue of `link` with answers.
    fn fill(hub: &mut Hub, link: &Link, conn: u64) {
        while hub.online[&link.id].out.tx.capacity() > 0 {
            hub.act(link.id, conn, Act::Msg(ClientMsg::Ping));
        }
    }

    fn opens_then_closes(got: &[ServerMsg]) {
        let lane = lane_of(got);
        let opened = got.iter().position(|m| matches!(m, ServerMsg::Lane { .. }));
        let closed = got.iter().position(|m| *m == ServerMsg::LaneClosed(lane));
        assert!(opened < closed, "{got:?}");
    }

    #[test]
    fn a_watcher_hears_its_lane_open_before_the_full_sharer_closes_it() {
        let (mut hub, _voice) = hub();
        let ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        share(&mut hub, &ann, 1);
        fill(&mut hub, &ann, 1);
        bob.received();
        watch(&mut hub, &bob, 2, &ann);
        opens_then_closes(&bob.received());
    }

    /// The watcher's queue fills as the lane it watched closes.
    #[test]
    fn a_sharer_hears_its_lane_open_before_the_full_watcher_closes_it() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let bob = join(&mut hub, [2; 32], 2, 64);
        let cy = join(&mut hub, [3; 32], 3, 64);
        share(&mut hub, &ann, 1);
        share(&mut hub, &cy, 3);
        watch(&mut hub, &bob, 2, &cy);
        fill(&mut hub, &bob, 2);
        ann.received();
        watch(&mut hub, &bob, 2, &ann);
        opens_then_closes(&ann.received());
    }

    /// One who joins hears of the shares that run as `Shares`, which no
    /// client takes for a share that starts.
    #[test]
    fn a_session_that_ends_ends_its_share_and_a_new_one_hears_the_shares() {
        let (mut hub, _voice) = hub();
        let ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        let before = now_ms();
        share(&mut hub, &ann, 1);
        watch(&mut hub, &bob, 2, &ann);
        let lane = lane_of(&bob.received());
        let mut cy = join(&mut hub, [3; 32], 3, 64);
        let got = cy.received();
        assert!(matches!(
            got.as_slice(),
            [
                ..,
                ServerMsg::History { .. },
                ServerMsg::Unread { .. },
                ServerMsg::Shares(_),
                ServerMsg::Admins(_)
            ]
        ));
        let Some(ServerMsg::Shares(shares)) = got.iter().rev().nth(1) else {
            panic!("{got:?}")
        };
        let [s] = shares.as_slice() else {
            panic!("{shares:?}")
        };
        assert_eq!(
            (s.user, s.channel, s.kind),
            (ann.id, ChannelId(1), ShareKind::Window)
        );
        assert!(
            (before..=now_ms()).contains(&s.started),
            "the server's clock"
        );
        assert!(!got.iter().any(|m| matches!(m, ServerMsg::ShareStarted(_))));

        hub.leave(1, Ending::HungUp);
        let got = bob.received();
        assert!(got.contains(&ServerMsg::LaneClosed(lane)));
        let ended = ServerMsg::ShareEnded {
            id: s.id,
            end: ShareEnd::Stopped,
        };
        assert!(got.contains(&ended), "the sharer hung up");
        assert!(!hub.shares.has_lane(lane));
    }

    /// A share ends for good only on its sharer's `Bye` or a close that
    /// keeps them out. After a close for a slow queue or a bad message,
    /// their client logs in again, so its watchers may wait for it.
    #[test]
    fn a_share_ends_for_good_only_when_its_sharer_is_not_coming_back() {
        use CloseReason::{BadMessage, Kicked, TooSlow};
        let ends = [
            (Ending::Lost, ShareEnd::Lost),
            (Ending::Closed(TooSlow), ShareEnd::Lost),
            (Ending::Closed(BadMessage), ShareEnd::Lost),
            (Ending::HungUp, ShareEnd::Stopped),
            (Ending::Closed(Kicked), ShareEnd::Stopped),
        ];
        for (ending, end) in ends {
            let (mut hub, _voice) = hub();
            let ann = join(&mut hub, [1; 32], 1, 64);
            let mut bob = join(&mut hub, [2; 32], 2, 64);
            share(&mut hub, &ann, 1);
            let id = hub.shares.info(ann.id).unwrap().id;
            hub.leave(1, ending);
            let ended = ServerMsg::ShareEnded { id, end };
            assert!(bob.received().contains(&ended), "{ending:?}");
        }
    }

    /// A relay tells voice and lane datagrams apart by their ids alone.
    #[test]
    fn lanes_and_voice_sessions_never_share_an_id_nor_take_0() {
        let (mut hub, _voice) = hub();
        let ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        share(&mut hub, &ann, 1);
        hub.last_id = u32::MAX;
        watch(&mut hub, &bob, 2, &ann);
        let lane = lane_of(&bob.received());
        assert_eq!(lane, LaneId(3), "past 0 and the voice ids 1 and 2");
        hub.last_id = 2;
        let mut cy = join(&mut hub, [3; 32], 3, 64);
        let ServerMsg::Welcome { voice, .. } = &cy.received()[0] else {
            panic!()
        };
        assert_eq!(voice.id, VoiceId(4), "past the lane");
    }

    /// A full budget takes a whole chat file and 10 pictures of two
    /// blobs at once; past it, each `MAX_PICTURE` waits a `PUT_REFILL`.
    #[tokio::test(start_paused = true)]
    async fn a_users_puts_beyond_the_budget_wait_for_it_to_refill() {
        use howl_proto::{MAX_FILE, MAX_PICTURE};
        let (mut hub, _voice) = hub();
        let ann = join(&mut hub, [1; 32], 1, 64);
        let now = Instant::now();
        let put = |hub: &mut Hub, conn, size| {
            let (at, mut when) = oneshot::channel();
            let hash = Hash([9; 32]);
            hub.blob(ann.id, conn, Ask::Put { hash, size, at });
            when.try_recv().ok()
        };
        assert_eq!(put(&mut hub, 1, MAX_FILE), Some(Some(now)), "a whole file");
        for _ in 0..(PUT_BURST - MAX_FILE / MAX_PICTURE - 1) {
            assert_eq!(put(&mut hub, 1, MAX_PICTURE), Some(Some(now)));
        }
        assert_eq!(put(&mut hub, 2, 1), None, "not this session's link");
        // A new login starts with what the last one left, though another
        // login, which drops the budgets that no longer count, came between.
        hub.leave(1, Ending::Lost);
        let _bob = join(&mut hub, [2; 32], 3, 64);
        let _again = join(&mut hub, [1; 32], 2, 64);
        assert_eq!(
            put(&mut hub, 2, 1),
            Some(Some(now)),
            "the last of the burst"
        );
        assert_eq!(put(&mut hub, 2, 1), Some(Some(now + PUT_REFILL)));
        let two = put(&mut hub, 2, MAX_PICTURE + 1);
        assert_eq!(two, Some(Some(now + PUT_REFILL * 3)), "it begins a second");
    }

    /// A full budget sends a whole chat file and 32 MiB more at once; past
    /// it, a whole file waits for the budget to refill its size, and then
    /// goes, however large.
    #[tokio::test(start_paused = true)]
    async fn a_users_fetches_beyond_the_budget_wait_for_it_to_refill() {
        use howl_proto::MAX_FILE;
        let (mut hub, _voice) = hub();
        let ann = join(&mut hub, [1; 32], 1, 64);
        let now = Instant::now();
        let blob = |hub: &mut Hub, seed, size: usize| {
            let meta = Meta {
                width: 0,
                height: 0,
                size: size as u32,
                used: 0,
            };
            hub.index.add(Hash([seed; 32]), meta);
            Hash([seed; 32])
        };
        let (file, rest) = (
            blob(&mut hub, 5, MAX_FILE),
            blob(&mut hub, 6, GET_BURST - MAX_FILE),
        );
        let get = |hub: &mut Hub, hash| {
            let (at, mut when) = oneshot::channel();
            hub.blob(ann.id, 1, Ask::Get { hash, at });
            when.try_recv().unwrap()
        };
        assert_eq!(get(&mut hub, file), Some((now, MAX_FILE as u32)));
        assert_eq!(get(&mut hub, rest).map(|(at, _)| at), Some(now));
        let (at, _) = get(&mut hub, file).unwrap();
        let refill = GET_WINDOW.mul_f64(MAX_FILE as f64 / GET_BYTES as f64);
        let off = (at - now).abs_diff(refill);
        assert!(off < std::time::Duration::from_millis(1), "{:?}", at - now);
        assert_eq!(get(&mut hub, Hash([7; 32])), None);
    }

    /// A blob that could not fit the quota, even once every blob no one
    /// pins went, is refused before a byte of it comes; one the server
    /// keeps already adds nothing.
    #[test]
    fn a_put_beyond_what_an_eviction_frees_is_refused() {
        let (mut hub, _voice) = hub();
        let ann = join(&mut hub, [1; 32], 1, 64);
        hub.index.quota = 100;
        let put = |hub: &mut Hub, seed, size| {
            let (at, mut when) = oneshot::channel();
            let hash = Hash([seed; 32]);
            hub.blob(ann.id, 1, Ask::Put { hash, size, at });
            when.try_recv().unwrap().is_some()
        };
        let bob = join(&mut hub, [2; 32], 2, 64);
        store(&mut hub, bob.id, 2, 1, 30);
        let pinned = store(&mut hub, bob.id, 2, 2, 30);
        store(&mut hub, ann.id, 1, 3, 10);
        store(&mut hub, ann.id, 1, 4, 10);
        // Bob's two pins take 60; of Ann's, the newer one stays.
        assert!(put(&mut hub, 5, 30), "room once nothing else is pinned");
        assert!(!put(&mut hub, 5, 31));
        assert!(put(&mut hub, 1, 30), "kept already");
        hub.named(bob.id, &[pinned]);
        assert!(put(&mut hub, 5, 60), "one of Bob's pins left");
        assert!(!put(&mut hub, 5, 61));
    }

    /// A hub whose writes reach a database in `dir`, with `quota`.
    fn hub_on_disk(dir: &std::path::Path, quota: u64) -> (Hub, std::thread::JoinHandle<()>) {
        let seed = ["Lobby".into(), "Side".into()];
        let (db, _lock) = crate::store::open(&dir.join("chat.db"), &seed).unwrap();
        let (writes, thread) = crate::store::writer(db);
        let (hub, _voice) = hub();
        let kept = Kept {
            recent: hub.recent,
            book: hub.book,
            index: Index::new(HashMap::new(), quota),
            next_seq: 1,
            reads: Reads::default(),
        };
        let (voice, _) = mpsc::unbounded_channel();
        let thread = std::thread::spawn(move || thread.join().unwrap().unwrap());
        let ip_bans = watch::Sender::new(HashSet::new());
        (Hub::new(voice, writes, kept, (None, 50), ip_bans), thread)
    }

    /// Hands the hub a blob of `size` bytes from the link of `conn`.
    fn store(hub: &mut Hub, id: UserId, conn: u64, seed: u8, size: u32) -> Hash {
        use std::io::Write as _;
        let hash = Hash([seed; 32]);
        let held = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let mut bytes = tempfile::tempfile().unwrap();
        bytes.write_all(&vec![seed; size as usize]).unwrap();
        let put = Put {
            hash,
            bytes,
            meta: Meta {
                width: 256,
                height: 256,
                size,
                used: 0,
            },
            done: oneshot::channel().0,
            _held: held.try_acquire_owned().unwrap(),
        };
        hub.blob(id, conn, Ask::Store(put));
        hash
    }

    /// A blob its link handed over counts though its session ended
    /// meanwhile, and the disk ends as the index does, even when an
    /// eviction drops the blob that just came.
    #[test]
    fn a_blob_counts_without_its_session_and_the_disk_follows_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let (mut hub, thread) = hub_on_disk(dir.path(), 15);
        let ann = join(&mut hub, [1; 32], 1, 64);
        hub.leave(1, Ending::Lost);
        let first = store(&mut hub, ann.id, 1, 1, 10);
        assert!(hub.index.get(first).is_some());
        // Over the quota, and pinned by no one: the oldest goes.
        let second = store(&mut hub, ann.id, 1, 2, 10);
        assert!(hub.index.get(first).is_none());
        store(&mut hub, ann.id, 1, 1, 10);
        assert!(hub.index.get(second).is_none());
        // Larger than the quota alone, so it goes too.
        let large = store(&mut hub, ann.id, 1, 3, 20);
        assert!(hub.index.get(large).is_none());
        let kept = store(&mut hub, ann.id, 1, 4, 10);
        let all = [first, second, large, kept];
        let index = all.into_iter().filter(|h| hub.index.get(*h).is_some());
        let index: Vec<_> = index.collect();
        assert_eq!(index, [kept]);
        drop(hub);
        thread.join().unwrap();
        let (side, _lock) = crate::store::open(&dir.path().join("chat.db"), &[]).unwrap();
        let disk: Vec<_> = crate::store::blobs(&side).unwrap().into_keys().collect();
        assert_eq!(disk, index);
    }

    /// The blobs a session stored stay through evictions until it names
    /// them or ends; then the quota applies to them at once.
    #[test]
    fn a_blob_loses_its_pin_once_named_or_once_its_session_ends() {
        let dir = tempfile::tempdir().unwrap();
        let (mut hub, thread) = hub_on_disk(dir.path(), 15);
        let ann = join(&mut hub, [1; 32], 1, 64);
        let (full, thumb) = (
            store(&mut hub, ann.id, 1, 1, 10),
            store(&mut hub, ann.id, 1, 2, 10),
        );
        hub.settle();
        assert!(hub.index.get(full).is_some() && hub.index.get(thumb).is_some());
        let picture = Picture {
            full,
            thumb,
            width: 256,
            height: 256,
        };
        let say = Act::Msg(ClientMsg::Say {
            say_id: SayId::generate(),
            text: String::new(),
            mentions: Vec::new(),
            image: Some(picture),
            file: None,
        });
        hub.act(ann.id, 1, say);
        hub.settle();
        assert!(hub.index.get(full).is_none(), "used before the thumbnail");
        assert!(hub.index.get(thumb).is_some());

        let left = store(&mut hub, ann.id, 1, 3, 10);
        hub.settle();
        assert!(hub.index.get(thumb).is_none());
        let newest = store(&mut hub, ann.id, 1, 4, 10);
        hub.settle();
        assert!(hub.index.get(left).is_some(), "both still pinned");
        hub.leave(1, Ending::Lost);
        hub.settle();
        assert!(hub.index.get(left).is_none());
        assert!(hub.index.get(newest).is_some());
        drop(hub);
        thread.join().unwrap();
    }

    #[test]
    fn a_session_enforces_its_blob_link_cap() {
        let (mut hub, _voice) = hub();
        let ann = join(&mut hub, [1; 32], 1, 64);
        let grant = |hub: &mut Hub, id| {
            let (grant, mut granted) = oneshot::channel();
            hub.grant(id, grant);
            granted.try_recv().unwrap()
        };
        let first = grant(&mut hub, ann.id).unwrap();
        let _second = grant(&mut hub, ann.id).unwrap();
        let _third = grant(&mut hub, ann.id).unwrap();
        assert!(grant(&mut hub, ann.id).is_none());
        drop(first);
        assert!(grant(&mut hub, ann.id).is_some(), "one ended");
        assert!(grant(&mut hub, UserId([2; 32])).is_none(), "no session");
    }

    #[test]
    fn a_request_that_changes_nothing_reaches_no_one() {
        let (mut hub, mut voice) = hub();
        let mut watcher = join(&mut hub, [1; 32], 1, 64);
        let mut ann = join(&mut hub, [2; 32], 2, 64);
        watcher.received();
        ann.received();
        while voice.try_recv().is_ok() {}
        hub.act(
            ann.id,
            2,
            Act::Msg(ClientMsg::SetState(VoiceState::default())),
        );
        assert!(voice.try_recv().is_err(), "the relay heard of it");
        assert!(watcher.received().is_empty());
        assert!(ann.received().is_empty());
        // A move to where the user is, or to a channel the server lacks,
        // reaches only the user, who learns where they stay.
        let stays = ServerMsg::Moved {
            id: ann.id,
            channel: ChannelId(1),
            by: None,
        };
        for channel in [ChannelId(1), ChannelId(9)] {
            hub.act(ann.id, 2, Act::Msg(ClientMsg::Move(channel)));
            assert_eq!(ann.received(), std::slice::from_ref(&stays));
        }
        assert!(voice.try_recv().is_err(), "the relay heard of it");
        assert!(watcher.received().is_empty());
    }

    #[test]
    fn leave_updates_seen_and_rename_updates_member_table() {
        let (mut hub, _voice) = hub();
        let ann = join(&mut hub, [1; 32], 1, 64);
        hub.book.members.get_mut(&ann.id).unwrap().seen = 5;
        hub.act(ann.id, 1, Act::Msg(ClientMsg::Rename("Anna".into())));
        let after_rename = &hub.book.members[&ann.id];
        assert_eq!((after_rename.name.as_str(), after_rename.seen), ("Anna", 5));
        let before = now_ms();
        hub.leave(1, Ending::Lost);
        let seen = hub.book.members[&ann.id].seen;
        assert!(
            (before..=now_ms()).contains(&seen),
            "seen {seen} is the leave"
        );
    }

    /// The relay holds voice to each channel's quality and relayed lanes
    /// to the bitrate: it hears both as the server starts and as an admin
    /// changes them, and a request that changes nothing tells it nothing.
    #[test]
    fn the_relay_hears_the_voice_quality_and_relay_bitrate_as_admins_set_them() {
        let (mut hub, mut voice) = hub();
        let settings = |voice: &mut mpsc::UnboundedReceiver<ToVoice>| {
            let got = std::iter::from_fn(|| voice.try_recv().ok());
            (got.filter_map(|change| match change {
                ToVoice::Settings {
                    quality,
                    relay_bitrate,
                } => Some((quality, relay_bitrate)),
                _ => None,
            }))
            .collect::<Vec<_>>()
        };
        let both = |lobby, side| HashMap::from([(ChannelId(1), lobby), (ChannelId(2), side)]);
        let standard = both(VoiceQuality::Standard, VoiceQuality::Standard);
        let default = howl_proto::DEFAULT_RELAY_BITRATE;
        assert_eq!(settings(&mut voice), [(standard.clone(), default)]);
        let first = hub.book.admin_invite(false);
        let (login, mut ann) = login([1; 32], 1, 64, first);
        hub.join(login);
        let quality = ClientMsg::SetChannelQuality {
            channel: ChannelId(2),
            quality: VoiceQuality::Highest,
        };
        hub.act(ann.id, 1, Act::Msg(quality));
        let side = both(VoiceQuality::Standard, VoiceQuality::Highest);
        assert_eq!(settings(&mut voice), [(side.clone(), default)]);
        hub.act(ann.id, 1, Act::Msg(ClientMsg::SetRelayBitrate(9_000_000)));
        assert_eq!(settings(&mut voice), [(side, 9_000_000)]);
        hub.act(ann.id, 1, Act::Msg(ClientMsg::SetRelayBitrate(9_000_000)));
        assert_eq!(settings(&mut voice), []);
        let news = ann.received();
        let last = news.iter().rev().find_map(|m| match m {
            ServerMsg::Server(info) => Some(info.relay_bitrate),
            _ => None,
        });
        assert_eq!(last, Some(9_000_000));
    }

    #[test]
    fn set_admin_with_no_change_does_not_broadcast() {
        let (mut hub, _voice) = hub();
        let first = hub.book.admin_invite(false);
        let (login, mut ann) = login([1; 32], 1, 64, first);
        hub.join(login);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        ann.received();
        bob.received();
        // Ann is already admin; granting admin again broadcasts nothing.
        hub.act(
            ann.id,
            1,
            Act::Msg(ClientMsg::SetAdmin {
                id: ann.id,
                admin: true,
            }),
        );
        // Bob is already non-admin; revoking admin broadcasts nothing.
        hub.act(
            ann.id,
            1,
            Act::Msg(ClientMsg::SetAdmin {
                id: bob.id,
                admin: false,
            }),
        );
        assert!(ann.received().is_empty());
        assert!(bob.received().is_empty());
    }

    #[test]
    fn capacity_is_checked_after_admission_and_keeps_valid_invite() {
        let (mut hub, _voice) = hub();
        let _links: Vec<Link> = (0..MAX_ONLINE)
            .map(|n| join(&mut hub, [n as u8; 32], n as u64, 1024))
            .collect();
        let mut stranger = [0u8; 32];
        stranger[0] = 1;
        let refused = |hub: &mut Hub, conn, invite| {
            let (login, mut link) = login(stranger, conn, 64, invite);
            hub.join(login);
            link.closed.try_recv()
        };
        // Admission comes first: without a valid invite, not Full.
        let no_invite = refused(&mut hub, 900, None);
        assert_eq!(no_invite, Ok(CloseReason::NotMember));
        let bad_invite = refused(&mut hub, 901, Some(Token([9; 16])));
        assert_eq!(bad_invite, Ok(CloseReason::BadInvite));
        let valid = hub.book.member_invite();
        assert_eq!(refused(&mut hub, 902, Some(valid)), Ok(CloseReason::Full));
        assert!(
            hub.book.invites.contains_key(&valid),
            "a refusal for Full spends no invite"
        );
    }

    #[test]
    fn full_write_queue_refuses_say_without_broadcast_or_state_advance() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        ann.received();
        bob.received();

        let filled_seq = 1u64;
        for i in 0..crate::store::WRITES {
            assert!(hub.writes.send_chat(
                ChannelId(1),
                Chat {
                    seq: filled_seq + i as u64,
                    from: ann.id,
                    say_id: SayId([0; 6]),
                    name: "u1".into(),
                    color: Color::new(0).unwrap(),
                    at: 0,
                    text: "fill".into(),
                    mentions: Vec::new(),
                    image: None,
                    file: None,
                },
            ));
        }

        let seq_before = hub.next_seq;
        let read_before = hub.reads.mark_of(ann.id, ChannelId(1));
        let say_id = SayId::generate();

        hub.act(
            ann.id,
            1,
            Act::Msg(ClientMsg::Say {
                say_id,
                text: "dropped @u2".into(),
                mentions: vec![Mention {
                    user: bob.id,
                    start: 8,
                    end: 11,
                }],
                image: None,
                file: None,
            }),
        );

        assert_eq!(ann.received(), vec![ServerMsg::SayBusy(say_id)]);
        assert!(bob.received().is_empty());
        assert_eq!(hub.next_seq, seq_before);
        assert_eq!(hub.reads.mark_of(ann.id, ChannelId(1)), read_before);
        assert!(
            hub.recent
                .get(&ChannelId(1))
                .is_none_or(|recent| recent.is_empty())
        );
        assert_eq!(
            hub.reads.unread(bob.id, &[(ChannelId(1), 0)]),
            ServerMsg::Unread {
                channels: vec![howl_proto::ChannelRead {
                    channel: ChannelId(1),
                    last: 0,
                    read: 0,
                }],
                mentions: Vec::new(),
            }
        );
    }
}
