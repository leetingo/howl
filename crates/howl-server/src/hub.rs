//! The one task that owns the users online, where each one is, each
//! channel's recent chat, the members, and what the server knows of its
//! blobs without their bytes.

use howl_proto::{
    Availability, BLOB_LINKS, BanTarget, Candidate, ChannelId, ChannelInfo, Chat, ChatFile,
    ClientMsg, CloseReason, Color, Denied, EXTENSION_LOGIN_WINDOW, EXTENSION_LOGINS, ExtAct,
    ExtEvent, GET_BURST, GET_BYTES, GET_WINDOW, Game, HISTORY, Hash, Invoke, KEPT_MENTIONS,
    KEPT_SAYS, LaneId, MANAGE_BURST, MAX_CHANNELS, MAX_FILE, MAX_INVITES, MAX_ONLINE, MAX_PICTURE,
    PRESENCE_LINES, PRESENCE_REV, PUT_BURST, PUT_REFILL, Picture, Posted, Presence, Purpose, Quote,
    RECALL_REV, RELAY_BITRATES, STILL_REV, SayId, Scopes, ServerInfo, ServerMsg, ShareEnd, ShareId,
    ShareRefusal, Spot, Sticker, Token, UNREAD_PARTS, User, UserId, VoiceId, VoiceSetup,
    VoiceState, WELCOME_PARTS, WIRE_REV, Wants, invoked, log, now_ms,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until};

use crate::index::{Entry, Index};
use crate::members::{Book, Decision, Extension};
use crate::pace::{Bucket, Window};
use crate::reads::Reads;
use crate::recalls::{Recalls, recall};
use crate::share::{self, Shares, To};
use crate::stills::{Jpeg, Stills};
use crate::store::{
    self, Line, LineEnd, MentionRead, PLAIN_REV, Put, PutEnd, RecallEnd, RecallWrite, Recalled,
    Saved, Writes,
};
use crate::voice::{Place, ToVoice};

pub const INBOX: usize = 1024;
/// The blobs a session stored last that an eviction keeps: a picture
/// names two, its full one and its thumbnail.
const UNNAMED: usize = 2;

/// Messages waiting for one link. A link that falls this far behind is dropped
/// so that it cannot slow down the others.
pub const OUTBOX: usize = 256;

/// Chat messages, presence lines and recalls the hub holds until the disk
/// keeps them. When that many wait, the hub refuses new messages with
/// `SayBusy` and new recalls with `Busy`, and drops new presence lines, so a
/// stalled disk neither holds the hub nor grows its memory. The disk may
/// keep them all at once, and the hub then sends them all at once: half of
/// `OUTBOX`, so a link that kept up still has room.
pub(crate) const WRITES: usize = OUTBOX / 2;

/// The answers one session may have waiting for the disk. One that asks
/// for more is dropped as too slow, so a disk that refuses writes holds at
/// most `MAX_ONLINE` times this. Twice what a link may ask at once, so a
/// burst of invites drops no one while the disk works.
const HELD: usize = 2 * MANAGE_BURST;

/// How long the history and the extensions still count a user as where
/// they were after their link was lost. A phone's link drops as it changes
/// network or goes to the background, and it logs in again within seconds:
/// its user never left, so that makes no line and no `Left`.
pub const OFFLINE_GRACE: Duration = Duration::from_secs(30);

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
    /// The user may be back soon: a new login of theirs replaced the link,
    /// or their client logs in again, as it does after these ends. Only a
    /// `Bye` or the server's refusal means they left.
    fn may_return(self) -> bool {
        use CloseReason::{BadMessage, Replaced, TooSlow};
        matches!(
            self,
            Self::Lost | Self::Closed(Replaced | TooSlow | BadMessage)
        )
    }

    /// A share ends for good unless its sharer may be back soon.
    fn share_end(self) -> ShareEnd {
        match self.may_return() {
            true => ShareEnd::Lost,
            false => ShareEnd::Stopped,
        }
    }
}

pub enum ToHub {
    /// The server stops: the hub drops every session without a word, as no
    /// close reason fits.
    Stop,
    Join(Login),
    /// An extension's link logs in.
    Extension(ExtLogin),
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
#[expect(
    clippy::large_enum_variant,
    reason = "nearly all of them are messages, and the hub's queue holds `INBOX`"
)]
pub enum Act {
    Msg(ClientMsg),
    /// From an extension's link, which never sends a `ClientMsg`.
    Ext(ExtAct),
    /// Where the session's media sockets may be reached, as the link
    /// checked them.
    Candidates(Vec<Candidate>),
    /// A `Move` that a newer one replaced while it waited.
    Stay,
}

pub struct Login {
    pub id: UserId,
    pub name: String,
    pub avatar: Option<Hash>,
    pub invite: Option<Token>,
    /// The session starts out of voice.
    pub off: bool,
    /// The channel the session starts in, as `Open::Session` names it.
    pub channel: Option<ChannelId>,
    /// The newest recall the client knows, as `Open::Session` names it.
    pub recalled: u64,
    /// The link's address, the only one voice may come from.
    pub ip: IpAddr,
    pub conn: u64,
    /// The link's session revision.
    pub rev: u16,
    pub out: Outbox,
    pub stills: Stills,
    /// Hears once the disk holds the membership the login goes by; the link
    /// holds the `Welcome`, and its requests, until then.
    pub saved: oneshot::Sender<()>,
}

/// The login of an extension's link, as `Open::Extension` gives it.
pub struct ExtLogin {
    pub id: UserId,
    pub name: String,
    pub avatar: Option<Hash>,
    pub link: Option<Token>,
    pub wants: Wants,
    pub ip: IpAddr,
    pub conn: u64,
    pub rev: u16,
    pub out: Outbox<ExtEvent>,
    /// As `Login::saved`: a registration is on the disk before the
    /// extension hears it is in.
    pub saved: oneshot::Sender<()>,
}

/// What the hub holds to reach one link. `close` goes past the queue, so a
/// link learns at once that it is dropped, even when its queue is full.
pub struct Outbox<M = ServerMsg> {
    pub tx: mpsc::Sender<M>,
    pub close: oneshot::Sender<CloseReason>,
}

/// A member's session hears every message sent to it, and the stills of
/// its channel's shares apart from them; an extension hears what its scopes
/// let through, as its own events, and never a still.
enum Out {
    Session(Outbox, Stills),
    Extension(Outbox<ExtEvent>),
}

impl Out {
    fn close(self, reason: CloseReason) {
        let _ = match self {
            Out::Session(o, _) => o.close.send(reason),
            Out::Extension(o) => o.close.send(reason),
        };
    }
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
    out: Out,
    /// Everyone was told it is online: set with its `Joined`, cleared with
    /// its `Left`. Its `Left` goes by this, not by its scopes now, which
    /// may have changed before it ends.
    shown: bool,
    place: Place,
    /// As the client last told it; a new session starts `Online` with no
    /// note, and the client sends its own.
    availability: Availability,
    note: Option<String>,
    /// As the client last told it, and nothing at first. Never written to
    /// the disk.
    playing: Option<Game>,
    /// Where the other end of each of its lanes may punch it.
    candidates: Vec<Candidate>,
    /// Dropped with the session, which ends its blob links; its receivers
    /// count them.
    blobs: watch::Sender<()>,
    /// The last blobs this session stored, which it may be about to name:
    /// a picture names two. They stay through an eviction until it does.
    stored: VecDeque<Hash>,
    /// Oldest first, each with the number of the book the disk must keep
    /// before it goes.
    held: VecDeque<(u64, Held)>,
}

impl Session {
    /// One that starts: shown, `Online`, with no note and no game.
    fn new(
        (name, color, avatar): (String, Color, Option<Hash>),
        voice: VoiceId,
        (conn, rev, ip): (u64, u16, IpAddr),
        place: Place,
        out: Out,
    ) -> Self {
        Self {
            name,
            color,
            avatar,
            voice,
            conn,
            rev,
            ip,
            out,
            shown: true,
            place,
            availability: Availability::Online,
            note: None,
            playing: None,
            candidates: Vec::new(),
            blobs: watch::Sender::new(()),
            stored: VecDeque::new(),
            held: VecDeque::new(),
        }
    }
}

/// What a session gets only once the disk keeps the book it depends on.
enum Held {
    /// Lets the link send its `Welcome`.
    Welcome(oneshot::Sender<()>),
    Answer(Box<ServerMsg>),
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
    /// As `recent`: each channel's last `PRESENCE_LINES` presence lines.
    pub events: HashMap<ChannelId, VecDeque<Presence>>,
    /// As `recent`, of the messages a peer of `PLAIN_REV` reads: a run of
    /// others in `recent` leaves it these.
    pub plain: HashMap<ChannelId, VecDeque<Chat>>,
    pub book: Book,
    pub index: Index,
    pub next_seq: u64,
    pub reads: Reads,
    pub recalls: Recalls,
}

/// The most one relayed lane may take of the `relay_mbps` the server
/// relays together.
pub fn relay_ceiling(relay_mbps: u32) -> u32 {
    let total = u64::from(relay_mbps) * 1_000_000;
    total.min(u64::from(*RELAY_BITRATES.end())) as u32
}

struct Hub {
    recent: HashMap<ChannelId, VecDeque<Chat>>,
    events: HashMap<ChannelId, VecDeque<Presence>>,
    plain: HashMap<ChannelId, VecDeque<Chat>>,
    reads: Reads,
    recalls: Recalls,
    online: HashMap<UserId, Session>,
    /// The members and extensions whose login gained a place, or the right
    /// of an admin, that the disk may lack yet, each with the number of the
    /// book that has it.
    unsaved_places: HashMap<UserId, u64>,
    /// By user, while online or while what they spent still counts.
    budgets: HashMap<UserId, Budget>,
    /// The links each extension's key opened lately, kept while it is
    /// registered.
    ext_logins: HashMap<UserId, Window>,
    /// The say_id and seq of each extension's last `KEPT_SAYS` messages
    /// on the disk, oldest first, so one sent again is stored once.
    ext_said: HashMap<UserId, VecDeque<(SayId, u64)>>,
    /// The lines queued for the disk, by seq and in that order, at most
    /// `WRITES`: each reaches no one before the disk keeps it.
    unsaved: VecDeque<(u64, Unsaved)>,
    voice: mpsc::UnboundedSender<ToVoice>,
    writes: Writes,
    book: Book,
    index: Index,
    /// The puts that wait until the disk has decided `storing`, each with
    /// the user and the session's `conn` it came from.
    stores: VecDeque<(UserId, u64, Put)>,
    /// The one put the disk has, which it may still refuse.
    storing: Option<Storing>,
    /// A blob may have lost what kept it through an eviction.
    pins_dropped: bool,
    /// The blobs a recall left without a message that names them, until
    /// `settle` drops them.
    unnamed: HashSet<Hash>,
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
    saved: watch::Receiver<Saved>,
    /// Logins, oldest first, each held until the disk reads the mentions
    /// its user has not read.
    parked: VecDeque<Parked>,
    /// Users shown online whose session ended as one they may return
    /// from, each until its `OFFLINE_GRACE` passes: the history and the
    /// extensions still have them where they were.
    dropped: HashMap<UserId, Dropped>,
}

/// A put that the index holds as if the disk had taken it.
struct Storing {
    hash: Hash,
    /// What the index dropped for it, which stays when the disk refuses it.
    evicted: Vec<(Hash, Entry)>,
}

/// A user whose session ended while shown, as the history and the
/// extensions last saw them.
struct Dropped {
    user: User,
    spot: Spot,
    /// When the session ended, which its presence line keeps.
    at: u64,
    due: Instant,
}

/// A line that waits for the disk, as `store::Line` has it there.
#[expect(clippy::large_enum_variant, reason = "at most `WRITES` wait")]
enum Unsaved {
    Chat(UnsavedChat),
    Presence(ChannelId, Presence),
    /// A recall, and who asked for it.
    Recall(UserId),
}

struct UnsavedChat {
    channel: ChannelId,
    chat: Chat,
    /// For an extension's: the link and `re` of the newest `Say` of it,
    /// which hears its answer.
    re: Option<(u64, u32)>,
}

struct Parked {
    login: Login,
    found: oneshot::Receiver<Vec<Posted>>,
    /// The newest `KEPT_MENTIONS` messages said since the read was queued
    /// that mention the user and that the login reads, oldest first.
    said: VecDeque<Posted>,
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
        let dropped = hub.dropped.values().map(|d| d.due).min();
        tokio::select! {
            msg = rx.recv() => {
                hub.end_put();
                match msg {
                    None => return,
                    Some(ToHub::Stop) => return hub.stop(),
                    Some(ToHub::Join(login)) => hub.park(login),
                    Some(ToHub::Extension(login)) => hub.join_extension(login),
                    Some(ToHub::Leave { conn, ending }) => hub.leave(conn, ending),
                    Some(ToHub::Act { id, conn, act }) => hub.act(id, conn, act),
                    Some(ToHub::Blobs { id, grant }) => hub.grant(id, grant),
                    Some(ToHub::Blob { id, conn, ask }) => hub.blob(id, conn, ask),
                }
            }
            () = sleep_until(lost.unwrap_or_else(Instant::now)), if lost.is_some() => {
                let news = hub.shares.expire(Instant::now());
                hub.deliver(news);
            }
            () = sleep_until(dropped.unwrap_or_else(Instant::now)), if dropped.is_some() => {
                hub.offline(Instant::now());
            }
            // `Writes` keeps the sender, so this never fails.
            _ = hub.saved.changed() => hub.release(),
            found = async { (&mut hub.parked.front_mut().unwrap().found).await },
                if !hub.parked.is_empty() =>
            {
                hub.unpark(found.unwrap_or_default());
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
            events,
            plain,
            mut book,
            index,
            next_seq,
            reads,
            recalls,
        } = kept;
        book.set_relay_ceiling(relay_ceiling(relay_mbps));
        let max_file = index.large_quota().min(MAX_FILE as u64);
        book.info.max_file = Some(max_file as u32);
        let book_admins = book.admins();
        let saved = writes.saved();
        let hub = Self {
            recent,
            events,
            plain,
            reads,
            recalls,
            online: HashMap::new(),
            unsaved_places: HashMap::new(),
            budgets: HashMap::new(),
            ext_logins: HashMap::new(),
            ext_said: HashMap::new(),
            unsaved: VecDeque::new(),
            voice,
            writes,
            book,
            index,
            stores: VecDeque::new(),
            storing: None,
            pins_dropped: false,
            unnamed: HashSet::new(),
            address,
            last_id: 0,
            next_seq,
            shares: Shares::new(relay_mbps),
            last_ips: HashMap::new(),
            ip_bans,
            admins: book_admins,
            saved,
            parked: VecDeque::new(),
            dropped: HashMap::new(),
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

    /// Holds `login` while the disk reads the mentions its user has not
    /// read: the hub keeps none.
    fn park(&mut self, login: Login) {
        let user = login.id;
        let channels = self.book.info.channels.iter();
        let marks = channels.map(|c| (c.id, self.reads.mark_of(user, c.id)));
        let (found, read) = oneshot::channel();
        self.writes.mentions(MentionRead {
            user,
            rev: login.rev,
            marks: marks.collect(),
            found,
        });
        self.parked.push_back(Parked {
            login,
            found: read,
            said: VecDeque::new(),
        });
    }

    /// Lets in the first login parked, whose mentions the disk has
    /// `found`, oldest first, as of when it was parked.
    fn unpark(&mut self, found: Vec<Posted>) {
        // The disk answers once `saved` covers what it found. So the login
        // hears of no message the hub has not posted, and those posted now
        // reach it as `said`.
        self.release();
        let Parked { login, said, .. } = self.parked.pop_front().unwrap();
        let id = login.id;
        let unread =
            |p: &Posted| self.book.info.channel(p.channel).is_some() && !self.reads.has_read(id, p);
        let full = found.len() == KEPT_MENTIONS;
        // The disk may have read one before a recall that the hub posted
        // since.
        let mut mentions: Vec<_> = (found.into_iter())
            .filter_map(|p| self.recalls.settle(p))
            .filter(|p| p.chat.names(id) && unread(p))
            .collect();
        // Older mentions than those found may still be unread, once some of
        // those found are read or their channel is gone.
        if full && mentions.len() < KEPT_MENTIONS {
            return self.park(login);
        }
        mentions.extend(said.into_iter().filter(unread));
        // One posted before the disk read is in both.
        mentions.sort_by_key(|p| p.chat.seq);
        mentions.dedup_by_key(|p| p.chat.seq);
        mentions.drain(..mentions.len().saturating_sub(KEPT_MENTIONS));
        self.join(login, mentions);
    }

    /// Lets in `login`, whose user has not read `mentions`, oldest first.
    fn join(&mut self, login: Login, mentions: Vec<Posted>) {
        let Login {
            id,
            name,
            avatar,
            invite,
            off,
            channel,
            recalled,
            ip,
            conn,
            rev,
            out,
            stills,
            saved,
        } = login;
        // A link that ended before the hub took its login has dropped its
        // queue. Such a login changes nothing, so no one hears of a user who
        // was never reachable.
        // The Welcome's parts, the Recalled, the History, the Unread's
        // parts, the Shares, the Admins, the Stickers and the Redeemed. A
        // link's queue holds `OUTBOX`; a test may make one too small for a
        // split Welcome.
        let first = (WELCOME_PARTS + UNREAD_PARTS + 6).min(out.tx.max_capacity());
        let tx = out.tx.clone();
        let Ok(first) = tx.try_reserve_many(first) else {
            return;
        };
        let online_full = !self.online.contains_key(&id) && self.online.len() >= MAX_ONLINE;
        let new = !self.book.members.contains_key(&id);
        let was_admin = self.book.is_admin(id);
        let at = now_ms();
        // Only a member hears it: anyone else came in by an open server. An
        // admin gains nothing by an invite, and may have spent this one
        // with a `Redeem` whose answer the link lost.
        let gone = invite.filter(|token| !new && !was_admin && !self.book.open(*token, at));
        if let Err(reason) = (self.book).admit(id, ip, &name, invite, at, online_full) {
            let _ = out.close.send(reason);
            return;
        }
        let members = &self.book.members;
        self.last_ips.retain(|m, _| members.contains_key(m));
        self.last_ips.insert(id, ip);
        let kept = self.keep_place(id, new || self.book.is_admin(id) != was_admin);
        // A new member has read what came before them. Queued after the book
        // that has them: an older book on the disk drops the marks of anyone
        // it lacks.
        if new {
            for (channel, last, _) in self.lasts(WIRE_REV) {
                self.mark(id, channel, last);
            }
        }
        // The session this login replaces, or one lost within the grace,
        // makes no presence line: the login makes one only when its whole
        // spot differs, as a login to the same channel may come in or out
        // of voice.
        let was = (self.online.get(&id)).map(|s| (spot(&s.place), s.name.clone()));
        let was = was.or_else(|| (self.dropped.remove(&id)).map(|d| (d.spot, d.user.name)));
        self.end(id, Ending::Closed(CloseReason::Replaced));
        // One the server lacks counts as none; the client sees so in the
        // Welcome and uploads it.
        let avatar = avatar.filter(|h| self.index.fits(*h, Purpose::Avatar));
        if let Some(hash) = avatar {
            self.touch(hash);
        }
        let voice = VoiceSetup::generate(VoiceId(self.new_id()));
        let info = &self.book.info;
        let channel = channel.filter(|c| info.channel(*c).is_some());
        let channel = channel.unwrap_or(info.channels[0].id);
        let mut place = Place::new(channel, self.book.is_silenced(id));
        place.state.off = off;
        let _ = self.voice.send(ToVoice::Add(voice.clone(), ip, place));
        let mut users = self.shown_users();
        let color = self.book.members[&id].color;
        let out = Out::Session(out, stills);
        let session = Session::new((name, color, avatar), voice.id, (conn, rev, ip), place, out);
        let me = self.user(id, &session);
        users.push(me.clone());
        let info = self.book.info.clone();
        let welcome = ServerMsg::welcome(users, info, voice.clone(), rev);
        // Before any line, as a client that is told to drops those it held.
        let recalls = self.recalls.after(recalled, |c| self.last(c, WIRE_REV));
        let history = self.history(place.channel, rev);
        let unread = self.reads.unread(id, &self.lasts(rev), mentions, rev);
        let shares = ServerMsg::Shares(self.shares.all());
        let admins = self.book.admins();
        let parts = welcome.len() + recalls.iter().len() + unread.len() + gone.iter().len();
        debug_assert!(parts + 4 <= first.len());
        let stickers = ServerMsg::Stickers(self.book.stickers.clone());
        let rest = [shares, ServerMsg::Admins(admins), stickers];
        let all = (welcome.into_iter().chain(recalls).chain([history]))
            .chain(unread)
            .chain(rest)
            .chain(gone.map(|token| ServerMsg::Redeemed { token, open: false }));
        for (permit, msg) in first.zip(all) {
            permit.send(msg);
        }
        self.online.insert(id, session);
        self.hold(id, kept, Held::Welcome(saved));
        let now = Instant::now();
        let online = &self.online;
        (self.budgets).retain(|id, b| online.contains_key(id) || !b.idle(now));
        // The new user is online before the news, so it also hears of every
        // session the news ends.
        self.send(To::AllBut(id), ServerMsg::Joined(me.clone()));
        let (from, old_name) = was.unzip();
        if old_name.is_some_and(|old| old != me.name) {
            let name = &me.name;
            self.tell_extensions(|_, _| {
                vec![ExtEvent::Renamed {
                    id,
                    name: name.clone(),
                }]
            });
        }
        self.went(&me, from, Some(spot(&place)), now_ms());
        // An admin invite may have made one more.
        if admins != self.admins {
            self.admins = admins;
            self.send(To::AllBut(id), ServerMsg::Admins(admins));
        }
        self.show_all(id);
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
            Act::Ext(act) => return self.ext_act(id, conn, act),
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
            Act::Stay => return self.stays(id, place.channel),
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
            // channel went since they asked.
            ClientMsg::Move(_) => self.stays(id, place.channel),
            ClientMsg::SetState(state) if state != place.state => {
                // Out of voice, a user holds no share and watches none.
                if state.off {
                    let news = self.shares.leave(id, ShareEnd::Stopped, Instant::now());
                    self.deliver(news);
                }
                // A delivery may have dropped the session.
                let Some(s) = self.online.get_mut(&id) else {
                    return;
                };
                let from = spot(&s.place);
                s.place.state = state;
                let _ = self.voice.send(ToVoice::Place(s.voice, s.place));
                let (to, user) = (spot(&s.place), self.user(id, &self.online[&id]));
                // Before the news, whose delivery may end the session.
                self.went(&user, Some(from), Some(to), now_ms());
                self.send(To::All, ServerMsg::State { id, state });
            }
            ClientMsg::SetState(_) => {}
            ClientMsg::SetAvailability { availability, note } => {
                if (availability, &note) != (s.availability, &s.note) {
                    s.availability = availability;
                    s.note.clone_from(&note);
                    let news = ServerMsg::Availability {
                        id,
                        availability,
                        note,
                    };
                    self.send(To::All, news);
                }
            }
            ClientMsg::SetPlaying(mut playing) => {
                let mut left_out = false;
                if let Some(game) = &mut playing {
                    let lacks = |h: &mut Hash, purpose| !self.index.fits(*h, purpose);
                    left_out |= game.icon.take_if(|h| lacks(h, Purpose::GameIcon)).is_some();
                    left_out |= game.wide.take_if(|h| lacks(h, Purpose::GameWide)).is_some();
                }
                if playing != s.playing {
                    s.playing.clone_from(&playing);
                    let art: Vec<_> = playing.iter().flat_map(game_art).collect();
                    for hash in &art {
                        self.touch(*hash);
                    }
                    self.named(id, &art);
                    self.send(To::All, ServerMsg::Playing { id, playing });
                } else if left_out {
                    // Its client must learn that the server lacks a picture,
                    // to upload it again.
                    self.send(To::User(id), ServerMsg::Playing { id, playing });
                }
            }
            ClientMsg::Say {
                say_id,
                text,
                mut mentions,
                image,
                file,
                channel,
                command,
                reply,
                sticker,
            } => {
                // Any member may post in any channel, as each is open to
                // all: a message sent again lands where it was written,
                // wherever its author is now. One written for a channel
                // that went lands nowhere else.
                let channel = channel.unwrap_or(place.channel);
                if self.book.info.channel(channel).is_none() {
                    return self.send(To::User(id), ServerMsg::NotSaid(say_id));
                }
                let (name, color) = (s.name.clone(), s.color);
                let pictured = image.iter().flat_map(|p| [p.full, p.thumb]);
                let named: Vec<_> = pictured
                    .chain(file.as_ref().map(|f| f.hash))
                    .chain(sticker.map(|s| s.hash))
                    .collect();
                // A client sends a message again when its link dropped
                // before the echo: the author gets the copy taken then, or
                // its echo once the disk keeps the copy that waits for it.
                let recent = self.recent.get(&channel).into_iter().flatten();
                let taken = recent.rev().find(|c| c.from == id && c.say_id == say_id);
                // A recalled one stays recalled, also past those: said
                // again, it would come back.
                let taken = taken.or_else(|| self.recalls.said(id, say_id).map(|p| &p.chat));
                if let Some(chat) = taken.cloned() {
                    self.named(id, &named);
                    let answer = match chat.recalled.is_some() && rev < RECALL_REV {
                        true => ServerMsg::NotSaid(say_id),
                        false => ServerMsg::Chat { channel, chat },
                    };
                    return self.send(To::User(id), answer);
                }
                if self.unsaved_of(id, say_id).is_some() {
                    return self.named(id, &named);
                }
                if image.is_some_and(|p| !self.fits(p))
                    || file.as_ref().is_some_and(|f| !self.holds(f))
                    || sticker.is_some_and(|s| self.sticker(s.hash) != Some(s))
                {
                    return self.send(To::User(id), ServerMsg::NotSaid(say_id));
                }
                self.keep_known(&mut mentions);
                let plain = image.is_none() && file.is_none();
                let command = command.filter(|c| plain && self.invokes(c, &text));
                let chat = Chat {
                    // `queue` gives it.
                    seq: 0,
                    from: id,
                    say_id,
                    name,
                    color,
                    at: now_ms(),
                    text,
                    mentions,
                    image,
                    file,
                    bot: false,
                    command,
                    reply: reply.map(|seq| Quote { seq, said: None }),
                    recalled: None,
                    sticker,
                };
                if !self.say(channel, chat, None) {
                    return self.send(To::User(id), ServerMsg::SayBusy(say_id));
                }
                for hash in &named {
                    self.touch(*hash);
                    self.unnamed.remove(hash);
                }
                self.named(id, &named);
            }
            ClientMsg::Recall { channel, seq } => {
                let admin = self.book.is_admin(id);
                let queued = self.queue(|number| {
                    let recall = RecallWrite {
                        number,
                        channel,
                        seq,
                        by: id,
                        admin,
                    };
                    (Line::Recall(recall), Unsaved::Recall(id))
                });
                if !queued {
                    self.send(To::User(id), ServerMsg::Denied(Denied::Busy));
                }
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
            // A client out of voice sends none.
            ClientMsg::Share { .. } if place.state.off => {}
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
            ClientMsg::Still { share, jpeg } => {
                let jpeg = jpeg.map(Jpeg::from);
                if let Some(channel) = self.shares.show(id, share, jpeg.clone()) {
                    for &viewer in self.online.keys().filter(|v| **v != id) {
                        self.show(viewer, channel, share, jpeg.clone());
                    }
                }
            }
            ClientMsg::StopShare => {
                let news = self.shares.stop(id, ShareEnd::Stopped);
                self.deliver(news);
            }
            ClientMsg::Watch { share, .. } if place.state.off => {
                let refused = ShareRefusal::NotSharing(share);
                self.send(To::User(id), ServerMsg::ShareRefused(refused));
            }
            ClientMsg::Watch {
                share,
                decodes,
                hello,
            } => {
                let lane = LaneId(self.new_id());
                let channel = place.channel;
                let online = &self.online;
                let at = |user| {
                    online
                        .get(&user)
                        .map_or(Vec::new(), |s| s.candidates.clone())
                };
                let news = (self.shares).watch(id, channel, share, decodes, hello, lane, rev, at);
                self.deliver(news);
            }
            ClientMsg::AnswerLane { lane, hello } => {
                let news = self.shares.answer(id, lane, hello);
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

    /// Answers a `Move` that leaves the user in `channel`: each has its
    /// answer, so a client counts the ones on their way.
    fn stays(&mut self, id: UserId, channel: ChannelId) {
        let by = None;
        self.send(To::User(id), ServerMsg::Moved { id, channel, by });
    }

    /// Moves the user online as `id` to `channel`, as they asked or, `by`
    /// an admin, as the admin did. The share and watch of the user end. A
    /// user out of voice stays out: no one else brings them into voice.
    fn relocate(&mut self, id: UserId, channel: ChannelId, by: Option<UserId>) {
        if self
            .online
            .get(&id)
            .is_none_or(|s| s.place.channel == channel)
        {
            return;
        }
        let news = self.shares.leave(id, ShareEnd::Stopped, Instant::now());
        self.deliver(news);
        // A delivery may have dropped the session.
        let Some(s) = self.online.get_mut(&id) else {
            return;
        };
        let from = spot(&s.place);
        s.place.channel = channel;
        if let Out::Session(_, stills) = &s.out {
            stills.clear();
        }
        let _ = self.voice.send(ToVoice::Place(s.voice, s.place));
        let (to, rev) = (spot(&s.place), s.rev);
        let user = self.user(id, &self.online[&id]);
        // Before the news, whose delivery may end the session.
        if self.shown(id) {
            self.went(&user, Some(from), Some(to), now_ms());
        }
        self.send(To::All, ServerMsg::Moved { id, channel, by });
        self.send(To::User(id), self.history(channel, rev));
        self.show_all(id);
    }

    /// Gives `viewer`, who enters a channel, the newest still of each share
    /// there.
    fn show_all(&self, viewer: UserId) {
        for (_, channel, share, jpeg) in (self.shares.stills()).filter(|(id, ..)| *id != viewer) {
            self.show(viewer, channel, share, Some(jpeg.clone()));
        }
    }

    /// Gives `viewer`, if a member in `channel`, the newest still of the
    /// `share` there, or takes it away. Their queue already holds the news
    /// of the share and of their place.
    fn show(&self, viewer: UserId, channel: ChannelId, share: ShareId, jpeg: Option<Jpeg>) {
        if let Some(s) = self.online.get(&viewer)
            && let Out::Session(_, stills) = &s.out
            && s.rev >= STILL_REV
            && s.place.channel == channel
        {
            stills.put(share, jpeg);
        }
    }

    /// Every request about the server gets an answer or news, but one
    /// that changes nothing.
    fn manage(&mut self, by: UserId, request: ClientMsg) {
        let now = now_ms();
        let done = match request {
            ClientMsg::Members => {
                let list = self.book.list(by, |id| self.shown(id));
                self.send(To::User(by), ServerMsg::Members(list));
                Ok(())
            }
            ClientMsg::Invite { days, admin } => {
                if self.online.get(&by).is_some_and(|s| s.held.len() >= HELD) {
                    return self.end(by, Ending::Closed(CloseReason::TooSlow));
                }
                // The token leaves the server with the answer, so it goes
                // only once the disk keeps it.
                let (kept, answer) = match self.book.invite(by, days, admin, now) {
                    Ok((token, expires)) => {
                        let msg = ServerMsg::Invite {
                            token,
                            expires,
                            addr: self.address.clone(),
                        };
                        (self.keep_book(), msg)
                    }
                    Err(denied) => (0, ServerMsg::InviteDenied(denied)),
                };
                return self.hold(by, kept, Held::Answer(Box::new(answer)));
            }
            ClientMsg::Redeem(token) => {
                // A redeem spends an admin's.
                let open = self.book.open(token, now);
                if self.book.redeem(by, token, now) {
                    let news = ServerMsg::Admin {
                        id: by,
                        admin: true,
                    };
                    self.send(To::All, news);
                }
                return self.send(To::User(by), ServerMsg::Redeemed { token, open });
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
            ClientMsg::Unban(target) => self.book.unban(by, target).map(|_| self.bans_to(by)),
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
                self.shown(id).then_some(()).ok_or(Denied::NotOnline)?;
                self.relocate(id, channel, Some(by));
                Ok(())
            }),
            ClientMsg::Silence { id, silenced } => self.silence(by, id, silenced),
            ClientMsg::Kick(id) => (self.admin(by)).and_then(|()| {
                if id == by {
                    return Err(Denied::Yourself);
                }
                self.shown(id).then_some(()).ok_or(Denied::NotOnline)?;
                self.end(id, Ending::Closed(CloseReason::Kicked));
                Ok(())
            }),
            ClientMsg::Extensions => {
                return self.send(To::User(by), self.extensions());
            }
            ClientMsg::ExtensionLink => {
                if self.online.get(&by).is_some_and(|s| s.held.len() >= HELD) {
                    return self.end(by, Ending::Closed(CloseReason::TooSlow));
                }
                // As an invite's: the token goes once the disk keeps it.
                let (kept, answer) = match self.book.extension_link(Some(by), now) {
                    Ok((token, expires)) => {
                        let msg = ServerMsg::ExtensionLink {
                            token,
                            expires,
                            addr: self.address.clone(),
                        };
                        (self.keep_book(), msg)
                    }
                    Err(denied) => (0, ServerMsg::Denied(denied)),
                };
                return self.hold(by, kept, Held::Answer(Box::new(answer)));
            }
            ClientMsg::SetExtension {
                id,
                scopes,
                enabled,
                wants,
                name,
            } => {
                let before = self.scopes(id);
                let rev = self.online.get(&by).map_or(WIRE_REV, |s| s.rev);
                let d = Decision {
                    scopes,
                    enabled,
                    wants,
                    name: &name,
                    shown: Scopes::shown_at(rev),
                };
                (self.book.set_extension(by, id, d, now)).map(|changed| {
                    if changed {
                        self.renamed_extension(id);
                        self.regranted(id, before);
                        self.send(To::All, self.extensions());
                    }
                })
            }
            ClientMsg::RemoveExtension(id) => (self.book.remove_extension(by, id)).map(|()| {
                self.ext_logins.remove(&id);
                self.ext_said.remove(&id);
                self.end(id, Ending::Closed(CloseReason::Removed));
                self.send(To::All, self.extensions());
            }),
            ClientMsg::AddSticker(hash) => self.add_sticker(by, hash),
            ClientMsg::RemoveSticker(hash) => (self.book.remove_sticker(by, hash)).map(|changed| {
                if changed {
                    self.pins_dropped = true;
                    self.tell_stickers();
                }
            }),
            // `act` has these, or the link does.
            ClientMsg::Ping
            | ClientMsg::Move(_)
            | ClientMsg::SetState(_)
            | ClientMsg::Say { .. }
            | ClientMsg::Recall { .. }
            | ClientMsg::Rename(_)
            | ClientMsg::SetAvatar(_)
            | ClientMsg::SetAvailability { .. }
            | ClientMsg::SetPlaying(_)
            | ClientMsg::Share { .. }
            | ClientMsg::StopShare
            | ClientMsg::Still { .. }
            | ClientMsg::Watch { .. }
            | ClientMsg::Unwatch
            | ClientMsg::Relay(_)
            | ClientMsg::Unrelay(_)
            | ClientMsg::AnswerLane { .. }
            | ClientMsg::Read { .. }
            | ClientMsg::Candidates(_)
            | ClientMsg::Page { .. }
            | ClientMsg::Bye => return debug_assert!(false, "no request about the server"),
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
            // An icon that went, or whose channel did, is pinned no longer.
            self.pins_dropped = true;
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
            .filter(|(id, s)| s.place.channel == channel && self.shown(**id))
            .map(|(id, _)| *id)
            .collect();
        for id in inside {
            self.relocate(id, to, Some(by));
        }
        self.recent.remove(&channel);
        self.events.remove(&channel);
        self.plain.remove(&channel);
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

    /// A sticker must fit, and only an admin learns whether it does.
    fn add_sticker(&mut self, by: UserId, hash: Hash) -> Result<(), Denied> {
        self.admin(by)?;
        let sticker = self.sticker(hash).ok_or(Denied::NoImage)?;
        if self.book.add_sticker(by, sticker)? {
            self.touch(hash);
            self.named(by, &[hash]);
            self.tell_stickers();
        }
        Ok(())
    }

    fn tell_stickers(&mut self) {
        self.send(To::All, ServerMsg::Stickers(self.book.stickers.clone()));
    }

    /// The sticker the blob may serve as.
    fn sticker(&self, hash: Hash) -> Option<Sticker> {
        let image = self.index.get(hash)?.image?;
        (self.index.fits(hash, Purpose::Sticker)).then_some(Sticker {
            hash,
            width: image.width,
            height: image.height,
        })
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
        let full = self.index.get(p.full).and_then(|m| m.image);
        full.is_some_and(|i| (i.width, i.height) == (p.width, p.height))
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
        let session = self
            .online
            .get(&id)
            .filter(|s| matches!(s.out, Out::Session(..)));
        let open = session.filter(|s| s.blobs.receiver_count() < BLOB_LINKS);
        let _ = grant.send(open.map(|s| Grant {
            conn: s.conn,
            end: s.blobs.subscribe(),
        }));
    }

    fn blob(&mut self, id: UserId, conn: u64, ask: Ask) {
        if let Ask::Store(put) = ask {
            self.stores.push_back((id, conn, put));
            self.store_next();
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

    /// Gives the next put to the index and the disk, with the drops that
    /// make its room, once the disk has decided the one before: an eviction
    /// that counts a blob the disk then refuses would cost a stored one.
    fn store_next(&mut self) {
        if self.storing.is_some() {
            return;
        }
        let Some((id, conn, put)) = self.stores.pop_front() else {
            return;
        };
        let hash = put.hash;
        self.index.add(hash, put.meta);
        if let Some(s) = self.online.get_mut(&id).filter(|s| s.conn == conn) {
            s.stored.push_back(hash);
            if s.stored.len() > UNNAMED {
                s.stored.pop_front();
            }
        }
        let evicted = self.index.evict(&self.pinned());
        self.writes
            .put(put, evicted.iter().map(|(h, _)| *h).collect());
        self.storing = Some(Storing { hash, evicted });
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

    /// What no eviction drops: the avatars of those online, the pictures of
    /// the games they play, the icons, the server's stickers, and what each
    /// session stored last, which it is about to name.
    fn pinned(&self) -> HashSet<Hash> {
        self.pins(|_| UNNAMED)
    }

    /// As `pinned`, with the last `stored(id)` of what each session stored.
    fn pins(&self, stored: impl Fn(UserId) -> usize) -> HashSet<Hash> {
        let info = &self.book.info;
        let fresh = (self.online.iter())
            .flat_map(|(id, s)| s.stored.iter().rev().take(stored(*id)).copied());
        let avatars = self.online.values().filter_map(|s| s.avatar);
        let games = self.online.values().filter_map(|s| s.playing.as_ref());
        let icons = (info.icon.into_iter()).chain(info.channels.iter().filter_map(|c| c.icon));
        let stickers = self.book.stickers.iter().map(|s| s.hash);
        (avatars.chain(icons).chain(stickers))
            .chain(games.flat_map(game_art))
            .chain(fresh)
            .collect()
    }

    /// Drops the blobs used longest ago, but none `pinned`, while they
    /// take more than the quota.
    fn evict(&mut self) {
        let gone = self.index.evict(&self.pinned());
        if !gone.is_empty() {
            self.writes.unblob(gone.into_iter().map(|(h, _)| h));
        }
    }

    fn touch(&mut self, hash: Hash) {
        let now = now_ms();
        if self.index.touch(hash, now) {
            self.writes.used(hash, now);
        }
    }

    /// Queues a copy of the book for the disk once it changed, tells the
    /// links to come whom it bans, and gives the number the disk must reach
    /// to hold the book as it is now.
    fn keep_book(&mut self) -> u64 {
        if !self.book.take_changed() {
            return self.writes.last_book();
        }
        // The book drops what is read by those no longer members and in
        // channels gone, as the disk does when it keeps the book.
        let (members, info) = (&self.book.members, &self.book.info);
        (self.reads).retain(|u| members.contains_key(u), |c| info.channel(c).is_some());
        self.ip_bans.send_replace(self.book.ip_bans());
        self.writes.send_book(self.book.clone())
    }

    /// Queues the book that a login of `id` changed, and gives the number of
    /// the one its Welcome waits for: the first with the place the login
    /// `gained` them, or an earlier one did, and 0 once the disk has it. The
    /// rest a login changes, such as when they were last seen, holds no one:
    /// those the disk knows get in while it refuses writes.
    fn keep_place(&mut self, id: UserId, gained: bool) -> u64 {
        let kept = self.keep_book();
        if gained {
            self.unsaved_places.insert(id, kept);
        }
        self.unsaved_places.get(&id).copied().unwrap_or(0)
    }

    /// Gives `held` to the session of `id` once the disk reaches the book
    /// numbered `kept`, and after all it holds already: a client pairs
    /// answers with its requests in order.
    fn hold(&mut self, id: UserId, kept: u64, held: Held) {
        if let Some(s) = self.online.get_mut(&id) {
            s.held.push_back((kept, held));
            // Of this session alone: a caller may not have told everyone
            // of it yet.
            let book = self.saved.borrow().book;
            self.give_held(id, book);
        }
    }

    /// Once the disk has decided the put it has, starts the next. One it
    /// refused leaves the index as the disk is: without the blob, so nothing
    /// may name it, and with those evicted for it. A put's request ends only
    /// after `Writes` holds its end, so before each message is soon enough.
    fn end_put(&mut self) {
        let Some(end) = self.writes.take_put_end() else {
            return;
        };
        if let Some(Storing { hash, evicted }) = self.storing.take()
            && end != PutEnd::Landed
        {
            for (hash, entry) in evicted {
                self.index.put_back(hash, entry);
            }
            // After the evicted ones, which may name the put's own blob.
            if end == PutEnd::Lost {
                self.index.remove(hash);
            }
        }
        self.store_next();
    }

    /// Posts the chat messages and the recalls now on the disk, answers the
    /// authors of those it dropped, gives each session what it holds for a
    /// book now on the disk, and goes on with the puts.
    fn release(&mut self) {
        let saved = *self.saved.borrow_and_update();
        self.end_put();
        // In seq order, so each channel's lines come as they stand.
        for (seq, end) in self.writes.take_ends() {
            // The first, as both sides queue in seq order.
            let at = self.unsaved.iter().position(|(of, _)| *of == seq);
            if at != Some(0) {
                log(format_args!("the disk is done with line {seq} out of turn"));
            }
            let Some((_, unsaved)) = at.and_then(|at| self.unsaved.remove(at)) else {
                continue;
            };
            match (unsaved, end) {
                (Unsaved::Chat(mut said), LineEnd::Kept(quote)) => {
                    said.chat.reply = quote;
                    self.publish(said);
                }
                // As for a `Say` refused while the disk is behind: the author
                // may say it again, under a new seq.
                (Unsaved::Chat(UnsavedChat { chat, re, .. }), LineEnd::Dropped) => match re {
                    Some((conn, re)) => {
                        self.answer(chat.from, conn, ExtEvent::Done { re, seq: None });
                    }
                    None => self.send(To::User(chat.from), ServerMsg::SayBusy(chat.say_id)),
                },
                (Unsaved::Presence(channel, presence), LineEnd::Kept(_)) => {
                    self.publish_presence(channel, presence);
                }
                // It tells no one.
                (Unsaved::Presence(..), LineEnd::Dropped) => {}
                (Unsaved::Recall(by), LineEnd::Recall(end)) => self.publish_recall(seq, by, end),
                (Unsaved::Recall(by), LineEnd::Dropped) => {
                    self.send(To::User(by), ServerMsg::Denied(Denied::Busy));
                }
                (Unsaved::Chat(_) | Unsaved::Presence(..), LineEnd::Recall(_))
                | (Unsaved::Recall(_), LineEnd::Kept(_)) => {
                    log(format_args!("line {seq} ended as one of another kind"));
                }
            }
        }
        self.unsaved_places.retain(|_, kept| *kept > saved.book);
        let ids: Vec<UserId> = self.online.keys().copied().collect();
        for id in ids {
            self.give_held(id, saved.book);
        }
    }

    /// Gives the session of `id`, in order, what it holds for a book the
    /// disk holds once it reaches `book`.
    fn give_held(&mut self, id: UserId, book: u64) {
        let Some(s) = self.online.get_mut(&id) else {
            return;
        };
        let mut answers = Vec::new();
        while let Some((_, held)) = s.held.pop_front_if(|(kept, _)| *kept <= book) {
            match held {
                Held::Welcome(saved) => {
                    let _ = saved.send(());
                }
                Held::Answer(msg) => answers.push(*msg),
            }
        }
        for msg in answers {
            self.send(To::User(id), msg);
        }
    }

    /// After each message: queues the book for the disk, and drops what
    /// outgrew the quota once a blob lost its pin, and what a recall left
    /// unnamed. A put the disk may still refuse counts in the index, so these
    /// drops wait for its end.
    fn settle(&mut self) {
        self.keep_book();
        if self.storing.is_none() && !self.unnamed.is_empty() {
            let pinned = self.pinned();
            // An extension's stays while it is offline.
            let avatars = self.book.extensions.values().filter_map(|e| e.avatar);
            let kept: HashSet<Hash> = avatars.chain(pinned).collect();
            let mut gone = std::mem::take(&mut self.unnamed);
            gone.retain(|h| !kept.contains(h) && self.index.remove(*h).is_some());
            self.writes.unblob(gone);
        }
        if self.storing.is_none() && std::mem::take(&mut self.pins_dropped) {
            self.evict();
        }
    }

    /// Queues `chat`, which takes the next seq, for the disk, unless
    /// `WRITES` wait already. It reaches everyone once the disk keeps it.
    fn say(&mut self, channel: ChannelId, chat: Chat, re: Option<(u64, u32)>) -> bool {
        let queued = self.queue(|seq| {
            let chat = Chat { seq, ..chat };
            let line = Line::Chat(channel, chat.clone());
            (line, Unsaved::Chat(UnsavedChat { channel, chat, re }))
        });
        if !queued {
            log("a chat message was not saved: the database is behind");
        }
        queued
    }

    /// Queues for the disk what `line` makes of the next seq, and holds its
    /// news until the disk is done with it. Queues nothing, and returns
    /// false, while `WRITES` wait.
    fn queue(&mut self, line: impl FnOnce(u64) -> (Line, Unsaved)) -> bool {
        if self.unsaved.len() >= WRITES {
            return false;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        let (line, unsaved) = line(seq);
        self.writes.send(line);
        self.unsaved.push_back((seq, unsaved));
        true
    }

    /// The chat messages that wait for the disk.
    fn unsaved_chats(&mut self) -> impl Iterator<Item = &mut UnsavedChat> {
        self.unsaved.iter_mut().filter_map(|(_, u)| match u {
            Unsaved::Chat(said) => Some(said),
            Unsaved::Presence(..) | Unsaved::Recall(_) => None,
        })
    }

    /// The message `say_id` of `from` that waits for the disk.
    fn unsaved_of(&mut self, from: UserId, say_id: SayId) -> Option<&mut UnsavedChat> {
        (self.unsaved_chats()).find(|u| u.chat.from == from && u.chat.say_id == say_id)
    }

    /// Tells everyone of a presence line the disk keeps.
    fn publish_presence(&mut self, channel: ChannelId, presence: Presence) {
        // Its channel went meanwhile, its lines with it.
        if self.book.info.channel(channel).is_none() {
            return;
        }
        let events = self.events.entry(channel).or_default();
        if events.len() == PRESENCE_LINES {
            events.pop_front();
        }
        events.push_back(presence.clone());
        self.send(To::All, ServerMsg::Presence { channel, presence });
    }

    /// Tells everyone of a chat message the disk keeps, and its extension
    /// that it is done.
    fn publish(&mut self, UnsavedChat { channel, chat, re }: UnsavedChat) {
        // Its channel went meanwhile, its chat with it: as for a `Say` to a
        // channel the server lacks.
        if self.book.info.channel(channel).is_none() {
            return match re {
                Some((conn, re)) => {
                    let why = Denied::NoChannel;
                    self.answer(chat.from, conn, ExtEvent::Denied { re, why });
                }
                None => self.send(To::User(chat.from), ServerMsg::NotSaid(chat.say_id)),
            };
        }
        let plain = chat.readable_at(PLAIN_REV).then_some(&mut self.plain);
        for kept in [&mut self.recent].into_iter().chain(plain) {
            let kept = kept.entry(channel).or_default();
            if kept.len() == HISTORY {
                kept.pop_front();
            }
            kept.push_back(chat.clone());
        }
        // Its author has read it, and those it mentions have it to read.
        // An extension keeps no reads.
        if !chat.bot {
            self.mark(chat.from, channel, chat.seq);
        }
        let posted = Posted { channel, chat };
        for parked in &mut self.parked {
            let Login { id, rev, .. } = parked.login;
            if posted.chat.names(id) && posted.chat.readable_at(rev) {
                if parked.said.len() == KEPT_MENTIONS {
                    parked.said.pop_front();
                }
                parked.said.push_back(posted.clone());
            }
        }
        let Posted { channel, chat } = posted;
        let (from, say_id, seq) = (chat.from, chat.say_id, chat.seq);
        self.send(To::All, ServerMsg::Chat { channel, chat });
        let Some((conn, re)) = re else {
            return;
        };
        // An extension removed meanwhile keeps none.
        if self.book.extensions.contains_key(&from) {
            let kept = self.ext_said.entry(from).or_default();
            if kept.len() == KEPT_SAYS {
                kept.pop_front();
            }
            kept.push_back((say_id, seq));
        }
        self.answer(from, conn, ExtEvent::Done { re, seq: Some(seq) });
    }

    /// Tells everyone of a recall the disk keeps, or `by` why it does not.
    /// The hub's own copies lose what the disk's lost.
    fn publish_recall(&mut self, number: u64, by: UserId, end: RecallEnd) {
        let Recalled {
            posted,
            last,
            plain,
            unnamed,
        } = match end {
            RecallEnd::Done(recalled) => *recalled,
            RecallEnd::NotYours => {
                return self.send(To::User(by), ServerMsg::Denied(Denied::NotAdmin));
            }
            RecallEnd::Nothing => return,
        };
        // A message queued since the disk looked may name one again.
        let waiting: Vec<_> = self.unsaved_chats().flat_map(|u| u.chat.blobs()).collect();
        (self.unnamed).extend(unnamed.into_iter().filter(|h| !waiting.contains(h)));
        for chat in self.recent.get_mut(&posted.channel).into_iter().flatten() {
            if chat.seq == posted.chat.seq {
                chat.clone_from(&posted.chat);
            } else if let Some(quote) = &mut chat.reply
                && quote.seq == posted.chat.seq
            {
                quote.said = None;
            }
        }
        // Those before the recall are all the hub posted yet.
        if let Some(kept) = self.plain.get_mut(&posted.channel) {
            *kept = plain;
        }
        let news = recall(&posted, last);
        self.recalls.add(number, posted, last);
        for parked in &mut self.parked {
            let user = parked.login.id;
            parked.said = (parked.said.drain(..))
                .filter_map(|p| self.recalls.settle(p))
                .filter(|p| p.chat.names(user))
                .collect();
        }
        let news = ServerMsg::Recalled {
            recalls: news.into_iter().collect(),
            newest: number,
            cut: false,
        };
        self.send(To::All, news);
    }

    /// Each channel, in order, with the seq of its newest message that a
    /// peer of `rev` reads and may still have to read, 0 for none, and of
    /// its newest line of either kind. A recalled message is a line, and
    /// nothing to read. An older client takes a newest line past those it
    /// holds as a gap, and drops the lines it holds, so it never hears of
    /// one it does not get.
    fn lasts(&self, rev: u16) -> Vec<(ChannelId, u64, u64)> {
        let channels = self.book.info.channels.iter();
        let last = |c| {
            let line = self.chats(c, rev).and_then(|m| m.back());
            let event = self.events.get(&c).and_then(|e| e.back());
            let tail = line.map_or(0, |m| m.seq);
            (c, self.last(c, rev), tail.max(event.map_or(0, |e| e.seq)))
        };
        channels.map(|c| last(c.id)).collect()
    }

    /// The channel's last `HISTORY` messages that a peer of `rev` reads.
    fn chats(&self, channel: ChannelId, rev: u16) -> Option<&VecDeque<Chat>> {
        match rev <= PLAIN_REV {
            true => self.plain.get(&channel),
            false => self.recent.get(&channel),
        }
    }

    /// The seq of the channel's newest message not recalled that a peer of
    /// `rev` reads, 0 for none.
    fn last(&self, channel: ChannelId, rev: u16) -> u64 {
        let chats = self.chats(channel, rev).into_iter().flatten();
        match chats.rev().find(|m| m.recalled.is_none()) {
            Some(message) => message.seq,
            None if rev <= PLAIN_REV => 0,
            None => self.recalls.last(channel),
        }
    }

    /// `user` has read `channel` up to `seq`, at most its newest message.
    fn mark(&mut self, user: UserId, channel: ChannelId, seq: u64) {
        let last = self.recent.get(&channel).and_then(|r| r.back());
        let seq = seq.min(last.map_or(0, |m| m.seq));
        if self.reads.mark(user, channel, seq) {
            self.writes.send_read(user, channel, seq);
        }
    }

    /// The channel's newest lines as a peer of `rev` reads them, as
    /// `store::lines` bounds them: before revision 5, its last messages.
    fn history(&self, channel: ChannelId, rev: u16) -> ServerMsg {
        let chats = self.chats(channel, rev).cloned().unwrap_or_default();
        let events = match rev < PRESENCE_REV {
            true => VecDeque::new(),
            false => self.events.get(&channel).cloned().unwrap_or_default(),
        };
        let chats_start = chats.len() < HISTORY;
        let events_start = events.len() < PRESENCE_LINES;
        let lines = store::lines((chats, chats_start), (events, events_start));
        ServerMsg::History {
            channel,
            chats: lines.chats.into(),
            events: lines.events.into(),
        }
    }

    /// The user shown online as `user` went from `from` to `to` `at` a
    /// time, `None` being offline: a member's presence line goes to the
    /// disk in each channel it touches that the server still has, and
    /// each extension hears of it as its grant lets it. Nothing when the
    /// two are the same.
    fn went(&mut self, user: &User, from: Option<Spot>, to: Option<Spot>, at: u64) {
        if from == to {
            return;
        }
        let id = user.id;
        if !user.bot {
            let mut channels: Vec<_> = from.iter().chain(&to).map(|s| s.channel).collect();
            channels.dedup();
            // A user lost within the grace may come back to, or never
            // return from, a channel deleted since.
            channels.retain(|c| self.book.info.channel(*c).is_some());
            for channel in channels {
                let queued = self.queue(|seq| {
                    let presence = Presence {
                        seq,
                        user: id,
                        name: user.name.clone(),
                        color: user.color,
                        at,
                        from,
                        to,
                    };
                    let line = Line::Presence(channel, presence.clone());
                    (line, Unsaved::Presence(channel, presence))
                });
                if !queued {
                    log("a presence line was not saved: the database is behind");
                    break;
                }
            }
        }
        // A change of channel and of voice at once, as a login that
        // replaces a session may bring, is a move, then the voice there.
        self.tell_extensions(|scopes, rev| {
            let reads = scopes.contains(Scopes::PRESENCE_READ) && rev >= PRESENCE_REV;
            let voice = |t: Spot| ExtEvent::Voice {
                id,
                channel: t.channel,
                on: t.voice,
                at,
            };
            match (from, to) {
                (None, Some(_)) => vec![ExtEvent::Joined(seen_by(user, scopes), at)],
                (Some(f), None) => vec![ExtEvent::Left(id, Some(f.channel), at)],
                (Some(f), Some(t)) => {
                    let moved = (f.channel != t.channel).then_some(ExtEvent::Moved {
                        id,
                        channel: t.channel,
                        from: Some(f.channel),
                        at,
                    });
                    let voiced = (reads && f.voice != t.voice).then(|| voice(t));
                    moved.into_iter().chain(voiced).collect()
                }
                (None, None) => Vec::new(),
            }
        });
    }

    /// Tells each extension online what `events` gives it, by its scopes
    /// and its link's revision.
    fn tell_extensions(&mut self, events: impl Fn(Scopes, u16) -> Vec<ExtEvent>) {
        let links: Vec<_> = (self.online.iter())
            .filter(|(_, s)| matches!(s.out, Out::Extension(_)))
            .map(|(ext, s)| (*ext, self.scopes(*ext), s.rev))
            .collect();
        for (ext, scopes, rev) in links {
            for event in events(scopes, rev) {
                self.tell(ext, event);
            }
        }
    }

    /// Each user lost whose grace has passed by `now` goes offline, as of
    /// when their session ended.
    fn offline(&mut self, now: Instant) {
        let due: Vec<_> = (self.dropped.iter())
            .filter(|(_, d)| d.due <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in due {
            let d = self.dropped.remove(&id).unwrap();
            self.went(&d.user, Some(d.spot), None, d.at);
        }
    }

    /// The server stops: each member online, and each one lost within the
    /// grace, goes offline in the history. No `end` notes when it last saw
    /// those online, so this does.
    fn stop(&mut self) {
        self.offline(Instant::now() + OFFLINE_GRACE);
        let members: Vec<_> = (self.online.iter())
            .filter(|(_, s)| matches!(s.out, Out::Session(..)))
            .map(|(id, s)| (self.user(*id, s), spot(&s.place)))
            .collect();
        let now = now_ms();
        for (user, at) in members {
            self.book.saw(user.id, now);
            self.went(&user, Some(at), None, now);
        }
        self.keep_book();
    }

    /// Ends the session of `id`, if any: tells its link why, unless the
    /// link is gone, notes when the member was last seen, and tells
    /// everyone it left and what its share leaves to tell. Each session
    /// whose queue that fills ends in turn.
    fn end(&mut self, id: UserId, why: Ending) {
        let mut ending = vec![(id, why)];
        while let Some((id, why)) = ending.pop() {
            let shown = self.shown(id);
            let Some(s) = self.online.remove(&id) else {
                continue;
            };
            // A new login of the same user replaced it: the login tells.
            // One lost waits for the grace, in which a login tells.
            if shown && why != Ending::Closed(CloseReason::Replaced) {
                let (user, was, at) = (self.user(id, &s), spot(&s.place), now_ms());
                if why.may_return() {
                    let due = Instant::now() + OFFLINE_GRACE;
                    let dropped = Dropped {
                        user,
                        spot: was,
                        at,
                        due,
                    };
                    self.dropped.insert(id, dropped);
                } else {
                    self.went(&user, Some(was), None, at);
                }
            }
            let bot = matches!(s.out, Out::Extension(_));
            let _ = self.voice.send(ToVoice::Remove(s.voice));
            if let Ending::Closed(reason) = why {
                s.out.close(reason);
            }
            self.book.saw(id, now_ms());
            // Its avatar, its game's pictures and the blobs it stored last
            // are pinned no longer.
            self.pins_dropped = true;
            let mut news = self.shares.leave(id, why.share_end(), Instant::now());
            self.unrelay(&news);
            if shown {
                news.insert(0, (To::All, ServerMsg::Left(id)));
            }
            if bot {
                news.push((To::All, self.extensions()));
            }
            for (to, msg) in news {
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
        let queued = |id: UserId, rev, out: &Out| match out {
            Out::Session(o, stills) => {
                if let ServerMsg::ShareEnded { id, .. } = msg {
                    stills.forget(id);
                }
                o.tx.try_send(msg.clone()).is_ok()
            }
            // As `conn::send` does for a session.
            Out::Extension(o) => (msg.readable_at(rev))
                .and_then(|msg| event(&msg, id, self.scopes(id)))
                .is_none_or(|e| o.tx.try_send(e).is_ok()),
        };
        (self.online.iter())
            .filter(|(id, _)| to.has(**id))
            .filter(|(id, s)| !queued(**id, s.rev, &s.out))
            .map(|(id, _)| *id)
            .collect()
    }

    /// Answers the request of the extension `id` that came on the link
    /// `conn`: a newer link may use the same `re` for another request.
    fn answer(&mut self, id: UserId, conn: u64, event: ExtEvent) {
        if self.online.get(&id).is_some_and(|s| s.conn == conn) {
            self.tell(id, event);
        }
    }

    /// Sends the extension `id` an event of its own, and ends its link when
    /// its queue is full.
    fn tell(&mut self, id: UserId, event: ExtEvent) {
        let full = match self.online.get(&id).map(|s| &s.out) {
            Some(Out::Extension(o)) => o.tx.try_send(event).is_err(),
            _ => false,
        };
        if full {
            self.end(id, Ending::Closed(CloseReason::TooSlow));
        }
    }

    /// What the link of `id` may see and do: an extension's grant within
    /// what its link wants; nothing for anyone else.
    fn scopes(&self, id: UserId) -> Scopes {
        self.book
            .extensions
            .get(&id)
            .map_or(Scopes::NONE, |e| e.scopes())
    }

    /// Whether `id` is online in the list everyone sees: a member's
    /// session, or an extension with `PRESENCE`.
    fn shown(&self, id: UserId) -> bool {
        self.online.get(&id).is_some_and(|s| s.shown)
    }

    /// Every user `shown` online.
    fn shown_users(&self) -> Vec<User> {
        (self.online.iter())
            .filter(|(id, _)| self.shown(**id))
            .map(|(id, s)| self.user(*id, s))
            .collect()
    }

    /// The extension list, as every member sees it.
    fn extensions(&self) -> ServerMsg {
        let online = |id| self.online.contains_key(&id);
        ServerMsg::Extensions(self.book.list_extensions(online))
    }

    /// Whether `text` invokes the command `c` names: `invoked` gives its
    /// name, and its bot is online and enabled with `CHAT_COMMANDS`, and
    /// declares it.
    fn invokes(&self, c: &Invoke, text: &str) -> bool {
        let heard = |e: &Extension| {
            e.enabled && e.scopes().contains(Scopes::CHAT_COMMANDS) && e.declares(&c.name)
        };
        invoked(text).is_some_and(|(name, _)| name == c.name)
            && self.online.contains_key(&c.bot)
            && self.book.extensions.get(&c.bot).is_some_and(heard)
    }

    /// Keeps the mentions of members and extensions: one of anyone else,
    /// as a member removed since, marks nothing.
    fn keep_known(&self, mentions: &mut Vec<howl_proto::Mention>) {
        let book = &self.book;
        mentions.retain(|m| {
            book.members.contains_key(&m.user) || book.extensions.contains_key(&m.user)
        });
    }

    /// Lets in an extension's link: it hears the server and who is online,
    /// and shows in the list itself while it has `PRESENCE`.
    fn join_extension(&mut self, login: ExtLogin) {
        let ExtLogin {
            id,
            name,
            avatar,
            link,
            wants,
            ip,
            conn,
            rev,
            out,
            saved,
        } = login;
        // As a session's: a link that ended before the hub took it changes
        // nothing.
        let first = WELCOME_PARTS.min(out.tx.max_capacity());
        let tx = out.tx.clone();
        let Ok(first) = tx.try_reserve_many(first) else {
            return;
        };
        let at = Instant::now();
        let logins = (self.ext_logins.entry(id))
            .or_insert_with(|| Window::new(EXTENSION_LOGINS, EXTENSION_LOGIN_WINDOW));
        if logins.wait(1, at).is_some() {
            let _ = out.close.send(CloseReason::TooOften);
            return;
        }
        let online_full = !self.online.contains_key(&id) && self.online.len() >= MAX_ONLINE;
        let avatar = avatar.filter(|h| self.index.fits(*h, Purpose::Avatar));
        let new = !self.book.extensions.contains_key(&id);
        let (now, book) = (now_ms(), &mut self.book);
        if let Err(reason) =
            book.admit_extension(id, ip, &name, avatar, link, &wants, now, online_full)
        {
            let _ = out.close.send(reason);
            let book = &self.book;
            self.ext_logins
                .retain(|id, _| book.extensions.contains_key(id));
            return;
        }
        self.ext_logins.get_mut(&id).unwrap().spend(1, at);
        let kept = self.keep_place(id, new);
        let was = (self.online.get(&id).filter(|s| s.shown)).map(|s| spot(&s.place));
        let was = was.or_else(|| self.dropped.remove(&id).map(|d| d.spot));
        self.end(id, Ending::Closed(CloseReason::Replaced));
        if let Some(hash) = avatar {
            self.touch(hash);
        }
        // Not the name the link brought, which may wait for an admin.
        let name = self.book.extensions[&id].name.clone();
        // An id no voice session holds, which the relay never learns: an
        // extension sends and hears no voice.
        let voice = VoiceId(self.new_id());
        let place = Place::new(self.book.info.channels[0].id, false);
        let scopes = self.scopes(id);
        let mut users = self.shown_users();
        let color = Color::of(&id.0);
        let out = Out::Extension(out);
        let mut session = Session::new((name, color, avatar), voice, (conn, rev, ip), place, out);
        let me = self.user(id, &session);
        let present = scopes.contains(Scopes::PRESENCE);
        session.shown = present;
        if present {
            users.push(me.clone());
        }
        let users = self.online_to_extensions(users, scopes);
        let info = self.book.info.clone();
        let welcome = ExtEvent::welcome(id, scopes, info, users, rev);
        for (permit, event) in first.zip(welcome) {
            permit.send(event);
        }
        // Before its link is online: its welcome holds it as it lands.
        self.went(&me, was, present.then_some(spot(&place)), now_ms());
        self.online.insert(id, session);
        self.hold(id, kept, Held::Welcome(saved));
        if present {
            self.send(To::AllBut(id), ServerMsg::Joined(me.clone()));
        }
        self.send(To::All, self.extensions());
    }

    /// The link of the extension `id`, if any, takes the name the book
    /// holds now, and everyone shown it hears of it.
    fn renamed_extension(&mut self, id: UserId) {
        let Some(e) = self.book.extensions.get(&id) else {
            return;
        };
        let Some(s) = self.online.get_mut(&id) else {
            return;
        };
        if s.name == e.name {
            return;
        }
        s.name.clone_from(&e.name);
        if s.shown {
            let name = s.name.clone();
            self.send(To::All, ServerMsg::Renamed { id, name });
        }
    }

    /// `shown` and those within their grace, who are still online to
    /// extensions, so one back in time makes no `Joined`; each as an
    /// extension of `scopes` sees them.
    fn online_to_extensions(&self, mut shown: Vec<User>, scopes: Scopes) -> Vec<User> {
        shown.extend(self.dropped.values().map(|d| d.user.clone()));
        shown.iter().map(|u| seen_by(u, scopes)).collect()
    }

    /// The extension `id`'s grant changed from `before`: its link ends if
    /// it is disabled, or hears its new scopes and, from `PRESENCE_REV`
    /// on, all it may see by them in a new `Welcome`, and shows in the
    /// list or leaves it as `PRESENCE` came or went.
    fn regranted(&mut self, id: UserId, before: Scopes) {
        if !self.online.contains_key(&id) {
            return;
        }
        let Some(e) = self.book.extensions.get(&id) else {
            return;
        };
        if !e.enabled {
            // Everyone who was shown it hears it leave.
            return self.end(id, Ending::Closed(CloseReason::Disabled));
        }
        let now = e.scopes();
        if now != before {
            self.tell(id, ExtEvent::Granted(now));
            let rev = self.online.get(&id).map_or(0, |s| s.rev);
            if rev >= PRESENCE_REV {
                let users = self.online_to_extensions(self.shown_users(), now);
                let info = self.book.info.clone();
                for event in ExtEvent::welcome(id, now, info, users, rev) {
                    self.tell(id, event);
                }
            }
        }
        let first = self.book.info.channels[0].id;
        // The tell may have ended its link.
        let Some(s) = self.online.get_mut(&id) else {
            return;
        };
        let present = now.contains(Scopes::PRESENCE);
        if s.shown == present {
            return;
        }
        s.shown = present;
        let was = spot(&s.place);
        if present {
            s.place.channel = first;
            let to = spot(&s.place);
            let me = self.user(id, &self.online[&id]);
            self.send(To::All, ServerMsg::Joined(me.clone()));
            self.went(&me, None, Some(to), now_ms());
        } else {
            let me = self.user(id, &self.online[&id]);
            self.send(To::All, ServerMsg::Left(id));
            self.went(&me, Some(was), None, now_ms());
        }
    }

    /// An extension asks: each action needs its scope, and gets its `Done`
    /// or `Denied` after the news it makes.
    fn ext_act(&mut self, id: UserId, conn: u64, act: ExtAct) {
        let scopes = self.scopes(id);
        let deny = |re, why| ExtEvent::Denied { re, why };
        let channel_of = |c| self.book.info.channel(c).is_some();
        let answer = match act {
            ExtAct::Ping => return self.send(To::User(id), ServerMsg::Pong),
            ExtAct::Say { re, .. } if !scopes.contains(Scopes::CHAT_WRITE) => {
                deny(re, Denied::NoScope)
            }
            ExtAct::Say { re, channel, .. } if !channel_of(channel) => deny(re, Denied::NoChannel),
            ExtAct::Say {
                re,
                channel,
                say_id,
                text,
                mut mentions,
            } => {
                let said = self.ext_said.get(&id).into_iter().flatten();
                if let Some((_, seq)) = said.rev().find(|(s, _)| *s == say_id) {
                    ExtEvent::Done {
                        re,
                        seq: Some(*seq),
                    }
                } else if let Some(unsaved) = self.unsaved_of(id, say_id) {
                    // Sent again, maybe on a new link: the newest ask
                    // hears.
                    unsaved.re = Some((conn, re));
                    return;
                } else {
                    self.keep_known(&mut mentions);
                    let s = &self.online[&id];
                    let chat = Chat {
                        // `queue` gives it.
                        seq: 0,
                        from: id,
                        say_id,
                        name: s.name.clone(),
                        color: s.color,
                        at: now_ms(),
                        text,
                        mentions,
                        image: None,
                        file: None,
                        bot: true,
                        command: None,
                        reply: None,
                        recalled: None,
                        sticker: None,
                    };
                    if self.say(channel, chat, Some((conn, re))) {
                        return;
                    }
                    ExtEvent::Done { re, seq: None }
                }
            }
            ExtAct::Move { re, .. } if !scopes.contains(Scopes::PRESENCE) => {
                deny(re, Denied::NoScope)
            }
            ExtAct::Move { re, channel } if !channel_of(channel) => deny(re, Denied::NoChannel),
            ExtAct::Move { re, channel } => {
                self.relocate(id, channel, None);
                ExtEvent::Done { re, seq: None }
            }
        };
        self.tell(id, answer);
    }
}

/// What an extension with `scopes` hears of `msg`, as `me`: renames and
/// the server as every user does (`Hub::went` tells who comes, goes and
/// moves), and the chat its scopes let
/// through, but never a message an extension said, so no two answer each
/// other forever. A message that invokes its command it hears with
/// `CHAT_COMMANDS` alone, once, with the `command`; any other extension
/// hears it as plain chat. A quote holds words of another message, so only
/// `CHAT_READ`, which hears them all, gets it.
fn event(msg: &ServerMsg, me: UserId, scopes: Scopes) -> Option<ExtEvent> {
    Some(match msg {
        ServerMsg::Renamed { id, name } => ExtEvent::Renamed {
            id: *id,
            name: name.clone(),
        },
        ServerMsg::Server(info) => ExtEvent::Server(info.clone()),
        ServerMsg::Pong => ExtEvent::Pong,
        ServerMsg::Chat { channel, chat } if !chat.bot => {
            let mine = chat.command.as_ref().is_some_and(|c| c.bot == me);
            let invoked = mine && scopes.contains(Scopes::CHAT_COMMANDS);
            let mentioned = chat.mentions.iter().any(|m| m.user == me);
            let heard = invoked
                || scopes.contains(Scopes::CHAT_READ)
                || (mentioned && scopes.contains(Scopes::CHAT_MENTIONS));
            if !heard {
                return None;
            }
            let chat = Chat {
                command: chat.command.clone().filter(|_| invoked),
                reply: (chat.reply.clone()).filter(|_| scopes.contains(Scopes::CHAT_READ)),
                ..chat.clone()
            };
            ExtEvent::Chat {
                channel: *channel,
                chat,
            }
        }
        _ => return None,
    })
}

/// The voice state an extension sees of one whose voice it may not see.
const NO_VOICE: VoiceState = VoiceState {
    muted: false,
    deafened: false,
    off: true,
};

/// `user` as an extension of `scopes` sees them: in voice or not only
/// with `PRESENCE_READ`, else out of it, as everyone, so the state tells
/// nothing. A bot holds no voice, so it is never in it. What a user plays
/// is for people: no scope shows it.
fn seen_by(user: &User, scopes: Scopes) -> User {
    let state = match scopes.contains(Scopes::PRESENCE_READ) && !user.bot {
        true => user.state,
        false => NO_VOICE,
    };
    User {
        state,
        playing: None,
        ..user.clone()
    }
}

/// The blobs of the game's pictures.
fn game_art(game: &Game) -> impl Iterator<Item = Hash> + use<> {
    game.icon.into_iter().chain(game.wide)
}

/// Where a user is, as presence lines tell it.
fn spot(place: &Place) -> Spot {
    Spot {
        channel: place.channel,
        voice: !place.state.off,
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
            bot: matches!(session.out, Out::Extension(_)),
            availability: session.availability,
            note: session.note.clone(),
            playing: session.playing.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use howl_proto::sample::Say;
    use howl_proto::{ChannelInfo, Codec};

    use howl_proto::{Format, Image, Mention, ShareKind, VoiceQuality};

    use super::*;
    use crate::index::Meta;

    struct Link {
        id: UserId,
        rx: mpsc::Receiver<ServerMsg>,
        stills: Stills,
        closed: oneshot::Receiver<CloseReason>,
    }

    impl Link {
        fn received(&mut self) -> Vec<ServerMsg> {
            std::iter::from_fn(|| self.rx.try_recv().ok()).collect()
        }

        /// The stills that wait for the link, as it would send them: each
        /// share and the first byte of its picture.
        fn shown(&mut self) -> Vec<(ShareId, u8)> {
            std::iter::from_fn(|| self.stills.take(|| true))
                .map(|(share, jpeg)| (share, jpeg.map_or(0, |j| j[0])))
                .collect()
        }

        /// As `received`, without the presence lines.
        fn heard(&mut self) -> Vec<ServerMsg> {
            let mut got = self.received();
            got.retain(|m| !matches!(m, ServerMsg::Presence { .. }));
            got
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
            events: HashMap::new(),
            plain: HashMap::new(),
            book,
            index: Index::new(HashMap::new(), 1 << 30),
            next_seq: 1,
            reads: Reads::default(),
            recalls: Recalls::default(),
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
        let stills = Stills::default();
        let login = Login {
            id,
            name: format!("u{conn}"),
            avatar: None,
            invite,
            off: false,
            channel: None,
            recalled: 0,
            ip: [127, 0, 0, 1].into(),
            conn,
            rev: howl_proto::WIRE_REV,
            out: Outbox { tx, close },
            stills: stills.clone(),
            saved: oneshot::channel().0,
        };
        let link = Link {
            id,
            rx,
            stills,
            closed,
        };
        (login, link)
    }

    /// Logs `key` in, with a new invite unless it is a member.
    fn join(hub: &mut Hub, key: [u8; 32], conn: u64, queue: usize) -> Link {
        let member = hub.book.members.contains_key(&UserId(key));
        let invite = (!member).then(|| hub.book.member_invite());
        let (login, link) = login(key, conn, queue, invite);
        hub.join(login, Vec::new());
        link
    }

    /// The disk keeps all that is queued, and the hub hears it.
    fn land(hub: &mut Hub) {
        hub.writes.land();
        hub.release();
    }

    /// As `land`, for a hub with a disk.
    fn lands(hub: &mut Hub) {
        while !hub.unsaved.is_empty() {
            std::thread::sleep(Duration::from_millis(1));
            hub.release();
        }
    }

    #[test]
    fn a_new_user_hears_of_a_session_dropped_by_its_join() {
        let (mut hub, _voice) = hub();
        // Its Welcome, History, Unread, Shares, Admins and Stickers fill a
        // queue of six, so the next broadcast drops it.
        let mut slow = join(&mut hub, [1; 32], 1, 6);
        let mut new = join(&mut hub, [2; 32], 2, 16);
        let got = new.received();
        assert!(matches!(&got[0], ServerMsg::Welcome { users, .. } if users[0].id == slow.id));
        assert!(matches!(&got[1], ServerMsg::History { .. }));
        assert!(matches!(&got[2], ServerMsg::Unread { .. }));
        assert!(matches!(&got[3], ServerMsg::Shares(_)));
        assert_eq!(got[4], ServerMsg::Admins(0));
        assert_eq!(got[5], ServerMsg::Stickers(Vec::new()));
        assert_eq!(got[6..], [ServerMsg::Left(slow.id)]);
        assert_eq!(slow.closed.try_recv(), Ok(CloseReason::TooSlow));
        assert!(!hub.online.contains_key(&slow.id));
    }

    /// The writer may take its batch at any moment of a login, and a book
    /// without the new member drops their marks on the disk. More channels
    /// make the moment longer.
    #[test]
    fn a_new_members_marks_never_wait_without_the_book_that_has_them() {
        let (mut hub, _voice) = hub();
        hub.book.info.channels = (1..=MAX_CHANNELS as u32)
            .map(|n| ChannelInfo::new(ChannelId(n), n.to_string()))
            .collect();
        let ann = join(&mut hub, [1; 32], 1, 1024);
        for n in 1..=MAX_CHANNELS as u32 {
            let say_id = SayId([n as u8; 6]);
            hub.act(ann.id, 1, say_to(Some(ChannelId(n)), say_id));
        }
        land(&mut hub);
        // Ann's own marks, of what she said.
        hub.writes.land();
        let disk = hub.writes.disk();
        let done = std::sync::atomic::AtomicBool::new(false);
        let done = &done;
        std::thread::scope(|s| {
            let writer = s.spawn(move || {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    assert!(disk.marks_have_members(), "marks before their book");
                    // The lock is not fair: without a pause here the hub may
                    // never get it.
                    std::thread::yield_now();
                }
            });
            for n in 2..=100 {
                join(&mut hub, [n; 32], n.into(), 1024);
                hub.leave(n.into(), Ending::HungUp);
            }
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            writer.join().unwrap();
        });
        let last = hub.recent[&ChannelId(1)][0].seq;
        assert_eq!(hub.reads.mark_of(UserId([100; 32]), ChannelId(1)), last);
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
        hub.join(ended, Vec::new());
        assert!(ann.closed.try_recv().is_err(), "the session online ended");
        assert!(ann.received().is_empty());
    }

    /// Answers that wait for a disk that never keeps the book stay few: a
    /// session that asks for more is ended, as one that reads too slowly.
    #[test]
    fn a_session_that_asks_faster_than_the_disk_keeps_is_ended() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 1024);
        let ask = || {
            Act::Msg(ClientMsg::Invite {
                days: 1,
                admin: false,
            })
        };
        for _ in 0..=HELD {
            hub.act(ann.id, 1, ask());
            hub.settle();
        }
        assert_eq!(ann.closed.try_recv(), Ok(CloseReason::TooSlow));
        let answers = ann.received();
        assert!(
            !answers
                .iter()
                .any(|m| matches!(m, ServerMsg::Invite { .. }))
        );
    }

    /// No one hears of a recall before the disk keeps it, and one that
    /// finds the disk behind is refused.
    #[test]
    fn a_recall_waits_for_the_disk_and_is_refused_while_that_is_behind() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 1024);
        ann.received();
        let recall = || {
            Act::Msg(ClientMsg::Recall {
                channel: ChannelId(1),
                seq: 1,
            })
        };
        while hub.unsaved.len() < WRITES {
            hub.act(ann.id, 1, recall());
        }
        assert_eq!(ann.received(), []);
        hub.act(ann.id, 1, recall());
        assert_eq!(ann.received(), [ServerMsg::Denied(Denied::Busy)]);
    }

    /// The disk takes a batch of every kind and refuses some in its middle:
    /// each line's news or refusal comes in the order they were asked, and
    /// the disk has the others.
    #[test]
    fn a_disk_that_refuses_in_the_middle_of_a_batch_costs_only_those_lines() {
        let dir = tempfile::tempdir().unwrap();
        let (mut hub, thread) = hub_on_disk(dir.path(), 100);
        let mut ann = join(&mut hub, [1; 32], 1, 1024);
        let mut bob = join(&mut hub, [2; 32], 2, 1024);
        let channel = ChannelId(1);
        let id = ann.id;
        let say = |hub: &mut Hub, n| hub.act(id, 1, say_to(Some(channel), SayId([n; 6])));
        say(&mut hub, 1);
        say(&mut hub, 2);
        lands(&mut hub);
        let first: Vec<_> = chats(&bob.received()).iter().map(|c| c.1.seq).collect();
        ann.received();
        let side = rusqlite::Connection::open(dir.path().join("chat.db")).unwrap();
        side.execute_batch(&format!(
            "CREATE TRIGGER chats BEFORE INSERT ON chat WHEN NEW.say_id = X'040404040404'
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;
             CREATE TRIGGER recalls BEFORE UPDATE ON chat WHEN NEW.id = {}
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;
             CREATE TRIGGER lines BEFORE INSERT ON presence WHEN NEW.channel = 1
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;
             BEGIN IMMEDIATE",
            first[1]
        ))
        .unwrap();
        // All of it waits in one queue until the lock goes.
        say(&mut hub, 3);
        say(&mut hub, 4);
        hub.act(ann.id, 1, Act::Msg(ClientMsg::Move(ChannelId(2))));
        for seq in [first[0], first[1]] {
            hub.act(ann.id, 1, Act::Msg(ClientMsg::Recall { channel, seq }));
        }
        say(&mut hub, 5);
        ann.received();
        bob.received();
        side.execute_batch("COMMIT").unwrap();
        lands(&mut hub);

        let named = |got: Vec<ServerMsg>| -> Vec<String> {
            let name = |msg| match msg {
                ServerMsg::Chat { chat, .. } => format!("chat {}", chat.say_id.0[0]),
                ServerMsg::SayBusy(say_id) => format!("busy {}", say_id.0[0]),
                ServerMsg::Presence { channel, .. } => format!("line in {}", channel.0),
                ServerMsg::Recalled { recalls, .. } => {
                    assert_eq!(recalls[0].seq, first[0]);
                    "recalled".into()
                }
                other => format!("{other:?}"),
            };
            got.into_iter().map(name).collect()
        };
        let all = ["chat 3", "line in 2", "recalled", "chat 5"];
        assert_eq!(named(bob.received()), all);
        let denied = "Denied(Busy)";
        let hers = [
            "chat 3",
            "busy 4",
            "line in 2",
            "recalled",
            denied,
            "chat 5",
        ];
        assert_eq!(named(ann.received()), hers);
        drop(hub);
        thread.join().unwrap();
        let (kept, _) = store::older(&side, channel, u64::MAX, 9, WIRE_REV).unwrap();
        let kept: Vec<_> = (kept.iter())
            .map(|c| (c.say_id.0[0], c.recalled.is_some()))
            .collect();
        assert_eq!(kept, [(1, true), (2, false), (3, false), (5, false)]);
    }

    /// An end that pairs with no line that waits, which nothing should make,
    /// costs no other line its own.
    #[test]
    fn an_end_of_a_line_the_hub_lacks_is_no_other_lines() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        land(&mut hub);
        for n in 1..=3 {
            hub.act(ann.id, 1, say_to(None, SayId([n; 6])));
        }
        hub.unsaved.remove(1);
        ann.received();
        land(&mut hub);
        let got = ann.received();
        let heard: Vec<_> = chats(&got).iter().map(|c| c.1.say_id.0[0]).collect();
        assert_eq!(heard, [1, 3]);
        assert!(hub.unsaved.is_empty());
    }

    /// A login that waits for the disk hears of no mention recalled since:
    /// neither one the disk read before the recall, nor one said meanwhile.
    #[test]
    fn a_parked_login_hears_of_no_mention_recalled_since() {
        let dir = tempfile::tempdir().unwrap();
        let (mut hub, thread) = hub_on_disk(dir.path(), 100);
        let mut ann = join(&mut hub, [1; 32], 1, 1024);
        drop(join(&mut hub, [2; 32], 2, 64));
        hub.leave(2, Ending::HungUp);
        let mut say = |hub: &mut Hub, say_id| {
            let said = Act::Msg(ClientMsg::from(Say {
                channel: Some(ChannelId(1)),
                mentions: vec![Mention {
                    user: UserId([2; 32]),
                    start: 0,
                    end: 3,
                }],
                ..Say::new(SayId([say_id; 6]), "@u2 hi")
            }));
            hub.act(ann.id, 1, said);
            lands(hub);
            let mut got = ann.received().into_iter().rev();
            got.find_map(|m| match m {
                ServerMsg::Chat { channel, chat } => Some(Posted { channel, chat }),
                _ => None,
            })
            .unwrap()
        };
        let before = say(&mut hub, 1);
        let (back, mut bob) = login([2; 32], 3, 64, None);
        hub.park(back);
        let meanwhile = say(&mut hub, 2);
        let kept = say(&mut hub, 3);
        for gone in [&before, &meanwhile] {
            let recall = ClientMsg::Recall {
                channel: gone.channel,
                seq: gone.chat.seq,
            };
            hub.act(UserId([1; 32]), 1, Act::Msg(recall));
        }
        lands(&mut hub);
        hub.unpark(vec![before]);
        let unread = bob.received().into_iter().find_map(|m| match m {
            ServerMsg::Unread { mentions, .. } => Some(mentions),
            _ => None,
        });
        assert_eq!(unread, Some(vec![kept]));
        drop(hub);
        thread.join().unwrap();
    }

    #[test]
    fn a_late_request_or_leave_from_a_replaced_link_changes_nothing() {
        let (mut hub, _voice) = hub();
        let mut watcher = join(&mut hub, [1; 32], 1, 64);
        let first = join(&mut hub, [2; 32], 2, 64);
        let _second = join(&mut hub, [2; 32], 3, 64);
        watcher.received();
        let muted = VoiceState {
            off: false,
            muted: true,
            deafened: false,
        };
        hub.act(first.id, 2, Act::Msg(ClientMsg::SetState(muted)));
        let late = Act::Msg(ClientMsg::from(Say::new(SayId::generate(), "late")));
        hub.act(first.id, 2, late);
        hub.leave(2, Ending::Lost);
        assert!(watcher.received().is_empty());
        assert_eq!(hub.online[&first.id].place.state, VoiceState::default());
    }

    /// A chat reaches no one, its author included, before the disk keeps
    /// it: a crash in between would lose a message others saw, and the
    /// restart would give its seq to another. This hub's disk keeps nothing.
    #[test]
    fn a_chat_reaches_no_one_before_the_disk_keeps_it() {
        let (mut hub, _voice) = hub();
        let mut reader = join(&mut hub, [1; 32], 1, 64);
        let mut author = join(&mut hub, [2; 32], 2, 64);
        reader.received();
        author.received();
        let say = Act::Msg(ClientMsg::from(Say::new(SayId::generate(), "unsaved")));
        hub.act(author.id, 2, say);
        hub.settle();
        let heard = |got: Vec<ServerMsg>| got.iter().any(|m| matches!(m, ServerMsg::Chat { .. }));
        assert!(!heard(reader.received()), "a reader heard an unsaved chat");
        assert!(
            !heard(author.received()),
            "the author heard an unsaved chat"
        );
        let mut late = join(&mut hub, [3; 32], 3, 64);
        let history = late.received().into_iter().find_map(|m| match m {
            ServerMsg::History { chats, .. } => Some(chats),
            _ => None,
        });
        assert_eq!(history, Some(Vec::new()), "one who came in found it");

        land(&mut hub);
        for link in [&mut reader, &mut author, &mut late] {
            assert_eq!(chats(&link.received()).len(), 1, "heard once on the disk");
        }
    }

    /// A login that waits for the disk hears of no mention that the disk
    /// does not keep yet; it hears the message once the disk keeps it.
    #[test]
    fn a_parked_login_hears_of_no_unsaved_mention() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let bob = join(&mut hub, [2; 32], 2, 64).id;
        hub.leave(2, Ending::Lost);
        let (again, mut link) = login([2; 32], 3, 64, None);
        hub.park(again);
        ann.received();
        let at_bob = Act::Msg(ClientMsg::from(Say {
            mentions: vec![Mention {
                user: bob,
                start: 0,
                end: 3,
            }],
            ..Say::new(SayId::generate(), "@u2 hi")
        }));
        hub.act(ann.id, 1, at_bob);
        hub.unpark(Vec::new());
        let got = link.received();
        let unread = got.iter().find_map(|m| match m {
            ServerMsg::Unread { mentions, .. } => Some(mentions),
            _ => None,
        });
        assert_eq!(unread, Some(&Vec::new()), "told of an unsaved mention");
        assert!(chats(&got).is_empty());

        land(&mut hub);
        let got = link.received();
        let [(_, chat)] = chats(&got)[..] else {
            panic!("{got:?}")
        };
        assert!(chat.mentions.iter().any(|m| m.user == bob));
    }

    /// A `Say` that mentions `user`, whose name is u2.
    fn at_u2(user: UserId) -> Act {
        Act::Msg(ClientMsg::from(Say {
            mentions: vec![Mention {
                user,
                start: 0,
                end: 3,
            }],
            ..Say::new(SayId::generate(), "@u2 hi")
        }))
    }

    /// The mentions of the `Unread` messages in `got`, the chat of its
    /// `History`, and the newest seq its `Unread` gives each channel.
    fn told(got: &[ServerMsg]) -> (Vec<Posted>, Vec<Chat>, Vec<(ChannelId, u64)>) {
        let (mut mentions, mut history, mut lasts) = (Vec::new(), Vec::new(), Vec::new());
        for msg in got {
            match msg {
                ServerMsg::Unread {
                    channels,
                    mentions: m,
                } => {
                    mentions.extend(m.iter().cloned());
                    lasts = channels.iter().map(|c| (c.channel, c.last)).collect();
                }
                ServerMsg::History { chats, .. } => history.extend(chats.iter().cloned()),
                _ => {}
            }
        }
        (mentions, history, lasts)
    }

    /// The disk found a mention for a parked login once the mention
    /// landed, and the hub hears of the read before it hears the chat
    /// landed. The login comes in with the message in its `History` and
    /// its `Unread`, and hears no copy of it later.
    #[test]
    fn a_login_hears_of_a_landed_mention_the_disk_found_in_its_history_and_unread() {
        let (mut hub, _voice) = hub();
        let ann = join(&mut hub, [1; 32], 1, 64);
        let bob = join(&mut hub, [2; 32], 2, 64).id;
        hub.leave(2, Ending::Lost);
        let (again, mut link) = login([2; 32], 3, 64, None);
        hub.park(again);
        hub.act(ann.id, 1, at_u2(bob));
        // What the disk finds: the hub knows it as the message that waits.
        let said = hub.unsaved_chats().next().unwrap();
        let (channel, chat) = (said.channel, said.chat.clone());
        let posted = Posted { channel, chat };
        hub.writes.land();
        hub.unpark(vec![posted.clone()]);
        let (mentions, history, lasts) = told(&link.received());
        assert_eq!(
            history,
            std::slice::from_ref(&posted.chat),
            "the History lacks it"
        );
        assert_eq!(mentions, std::slice::from_ref(&posted));
        assert!(lasts.contains(&(channel, posted.chat.seq)));
        hub.release();
        assert!(link.received().is_empty(), "heard it again");
    }

    /// The hub posts a mention while its login is parked, and the disk
    /// found it too, as the newest of a full read: the login hears of it
    /// once, and of every older mention the disk found.
    #[test]
    fn a_mention_posted_while_its_login_waits_for_the_disk_counts_once() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let bob = join(&mut hub, [2; 32], 2, 64).id;
        hub.leave(2, Ending::Lost);
        let (again, mut link) = login([2; 32], 3, 64, None);
        hub.park(again);
        let newest = KEPT_MENTIONS as u64;
        hub.next_seq = newest;
        hub.act(ann.id, 1, at_u2(bob));
        land(&mut hub);
        let got = ann.received();
        let [(channel, chat)] = chats(&got)[..] else {
            panic!("{got:?}")
        };
        let found = (1..=newest)
            .map(|seq| Posted {
                channel,
                chat: Chat {
                    seq,
                    ..chat.clone()
                },
            })
            .collect();
        hub.unpark(found);
        let (mentions, _, _) = told(&link.received());
        let seqs: Vec<u64> = mentions.iter().map(|p| p.chat.seq).collect();
        assert_eq!(seqs, (1..=newest).collect::<Vec<_>>());
    }

    /// More stickers that call on a user of an older client than a login hears
    /// of, posted while the login waits for the disk, take no place of a
    /// mention that client reads.
    #[test]
    fn stickers_posted_while_an_older_login_waits_hide_no_mention() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let bob = join(&mut hub, [2; 32], 2, 64).id;
        hub.leave(2, Ending::Lost);
        let (mut again, mut link) = login([2; 32], 3, 64, None);
        again.rev = PLAIN_REV;
        hub.park(again);
        hub.act(ann.id, 1, at_u2(bob));
        land(&mut hub);
        let got = ann.received();
        let [(channel, said)] = chats(&got)[..] else {
            panic!("{got:?}")
        };
        for _ in 0..KEPT_MENTIONS {
            let sticker = Chat {
                seq: hub.next_seq,
                sticker: Some(Sticker {
                    hash: Hash([1; 32]),
                    width: 100,
                    height: 100,
                }),
                ..said.clone()
            };
            assert!(hub.say(channel, sticker, None));
            land(&mut hub);
            ann.received();
        }
        hub.unpark(Vec::new());
        let (mentions, _, _) = told(&link.received());
        let chat = said.clone();
        assert_eq!(mentions, [Posted { channel, chat }]);
    }

    /// A user who comes in while chat the disk kept waits for the hub is
    /// heard to join before that chat goes out: one whose queue the chat
    /// then fills is heard to leave after it joined.
    #[test]
    fn a_join_tells_everyone_of_the_user_before_chat_that_waits_for_the_hub() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        land(&mut hub);
        ann.received();
        hub.act(ann.id, 1, say_to(None, SayId::generate()));
        // The disk keeps it; the hub has not heard yet.
        hub.writes.land();
        // Its Welcome, History, Unread, Shares, Admins and Stickers fill a
        // queue of six.
        let mut bob = join(&mut hub, [2; 32], 2, 6);
        let got = ann.received();
        assert!(
            matches!(&got[..], [ServerMsg::Joined(u)] if u.id == bob.id),
            "{got:?}"
        );
        hub.release();
        let got = ann.heard();
        assert!(
            matches!(&got[..], [ServerMsg::Chat { .. }, ServerMsg::Left(id)] if *id == bob.id),
            "{got:?}"
        );
        assert_eq!(bob.closed.try_recv(), Ok(CloseReason::TooSlow));
    }

    /// A `Say` sent again while the first copy waits for the disk makes no
    /// second message: everyone hears one, once the disk keeps it. One
    /// sent again after that gets its echo alone.
    #[test]
    fn a_say_sent_again_while_the_first_waits_for_the_disk_makes_one_message() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        ann.received();
        bob.received();
        let say_id = SayId::generate();
        hub.act(ann.id, 1, say_to(None, say_id));
        hub.act(ann.id, 1, say_to(None, say_id));
        assert!(ann.received().is_empty());
        assert!(bob.received().is_empty());

        land(&mut hub);
        let got = bob.received();
        let [(LOBBY, chat)] = chats(&got)[..] else {
            panic!("{got:?}")
        };
        assert_eq!(chats(&ann.received()), [(LOBBY, chat)]);
        hub.act(ann.id, 1, say_to(None, say_id));
        land(&mut hub);
        assert_eq!(chats(&ann.received()), [(LOBBY, chat)]);
        assert!(bob.received().is_empty());
    }

    /// A message whose channel goes while it waits for the disk reaches no
    /// one: its author hears `NotSaid`, as for a `Say` to a channel gone.
    #[test]
    fn a_say_whose_channel_goes_before_the_disk_keeps_it_reaches_no_one() {
        let (mut hub, _voice) = hub();
        let first = hub.book.admin_invite(false);
        let (login, mut admin) = login([1; 32], 1, 64, first);
        hub.join(login, Vec::new());
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        let say_id = SayId::generate();
        hub.act(bob.id, 2, say_to(Some(SIDE), say_id));
        hub.act(admin.id, 1, Act::Msg(ClientMsg::DeleteChannel(SIDE)));
        admin.received();
        bob.received();
        land(&mut hub);
        assert!(admin.heard().is_empty());
        assert_eq!(bob.heard(), [ServerMsg::NotSaid(say_id)]);
    }

    /// Registers and logs in an extension of `key` that may write chat, on
    /// the link `conn`.
    fn join_bot(hub: &mut Hub, key: [u8; 32], conn: u64) -> mpsc::Receiver<ExtEvent> {
        let write = Scopes::CHAT_WRITE;
        join_ext(hub, (key, conn), "dice", (write, write), &[])
    }

    /// Registers and logs in the extension `key`, named `name`, on the
    /// link `conn`: granted the first scopes, its link wants the second
    /// and declares `commands`.
    fn join_ext(
        hub: &mut Hub,
        (key, conn): ([u8; 32], u64),
        name: &str,
        (grant, wants): (Scopes, Scopes),
        commands: &[&str],
    ) -> mpsc::Receiver<ExtEvent> {
        let (login, mut rx) = ext_login(hub, (key, conn), name, (grant, wants), commands);
        hub.join_extension(login);
        assert!(hub.online.contains_key(&UserId(key)));
        while rx.try_recv().is_ok() {}
        rx
    }

    /// As `join_ext`, the login alone, which the hub has yet to take.
    fn ext_login(
        hub: &mut Hub,
        (key, conn): ([u8; 32], u64),
        name: &str,
        (grant, wants): (Scopes, Scopes),
        commands: &[&str],
    ) -> (ExtLogin, mpsc::Receiver<ExtEvent>) {
        let id = UserId(key);
        hub.book.grant_extension(id, name, grant, now_ms());
        let (tx, rx) = mpsc::channel(64);
        let commands = (commands.iter())
            .map(|c| howl_proto::Command {
                name: (*c).into(),
                args: String::new(),
                about: String::new(),
            })
            .collect();
        let wants = Wants {
            api: 1,
            version: "1".into(),
            scopes: wants,
            about: String::new(),
            commands,
        };
        let login = ExtLogin {
            id,
            name: name.into(),
            avatar: None,
            link: None,
            wants,
            ip: [127, 0, 0, 1].into(),
            conn,
            rev: WIRE_REV,
            out: Outbox {
                tx,
                close: oneshot::channel().0,
            },
            saved: oneshot::channel().0,
        };
        (login, rx)
    }

    fn bot_say(re: u32, say_id: SayId, text: &str) -> Act {
        Act::Ext(ExtAct::Say {
            re,
            channel: LOBBY,
            say_id,
            text: text.into(),
            mentions: Vec::new(),
        })
    }

    fn dones(bot: &mut mpsc::Receiver<ExtEvent>) -> Vec<(u32, Option<u64>)> {
        (std::iter::from_fn(|| bot.try_recv().ok()))
            .filter_map(|e| match e {
                ExtEvent::Done { re, seq } => Some((re, seq)),
                _ => None,
            })
            .collect()
    }

    /// An extension hears its `Say` is done only once the disk keeps it.
    /// One sent again meanwhile makes no second message, and the newest
    /// ask hears the `Done`: the old link's `re` means nothing on a new one.
    #[test]
    fn an_extension_hears_done_once_the_disk_keeps_its_say_and_once_only() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let mut bot = join_bot(&mut hub, [9; 32], 9);
        let bot_id = UserId([9; 32]);
        ann.received();
        let say_id = SayId::generate();
        hub.act(bot_id, 9, bot_say(1, say_id, "roll"));
        assert_eq!(dones(&mut bot), []);
        hub.act(bot_id, 9, bot_say(2, say_id, "roll"));
        assert_eq!(dones(&mut bot), []);
        assert!(ann.received().is_empty());

        land(&mut hub);
        let got = ann.received();
        let [(LOBBY, chat)] = chats(&got)[..] else {
            panic!("{got:?}")
        };
        assert_eq!(dones(&mut bot), [(2, Some(chat.seq))]);
        hub.act(bot_id, 9, bot_say(3, say_id, "roll"));
        assert_eq!(dones(&mut bot), [(3, Some(chat.seq))]);
        land(&mut hub);
        assert!(ann.received().is_empty());
    }

    fn command_say(text: &str, bot: [u8; 32], name: &str) -> Act {
        Act::Msg(ClientMsg::from(Say {
            command: Some(Invoke {
                bot: UserId(bot),
                name: name.into(),
            }),
            ..Say::new(SayId::generate(), text)
        }))
    }

    fn heard(ext: &mut mpsc::Receiver<ExtEvent>) -> Vec<Chat> {
        (std::iter::from_fn(|| ext.try_recv().ok()))
            .filter_map(|e| match e {
                ExtEvent::Chat { chat, .. } => Some(chat),
                _ => None,
            })
            .collect()
    }

    /// A message that invokes a bot's command reaches that bot with
    /// `CHAT_COMMANDS` alone, once, as its command, even with `CHAT_READ`
    /// too. Another bot hears it by its own scopes, as plain chat, and
    /// every member sees it with its command.
    #[test]
    fn a_command_reaches_its_bot_once_and_others_as_plain_chat() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let commands = Scopes::CHAT_COMMANDS;
        let mut dice = join_ext(
            &mut hub,
            ([9; 32], 9),
            "dice",
            (commands, commands),
            &["roll"],
        );
        let read = Scopes::CHAT_READ | Scopes::CHAT_COMMANDS;
        let mut reader = join_ext(&mut hub, ([8; 32], 8), "reader", (read, read), &["flip"]);
        let all = Scopes::ALL - Scopes::CHAT_READ;
        let mut deaf = join_ext(&mut hub, ([7; 32], 7), "deaf", (all, all), &["roll"]);
        ann.received();
        hub.act(ann.id, 1, command_say("/roll 2d20", [9; 32], "roll"));
        hub.act(ann.id, 1, command_say("/flip", [8; 32], "flip"));
        land(&mut hub);
        let invoke = |bot, name: &str| {
            Some(Invoke {
                bot: UserId(bot),
                name: name.into(),
            })
        };
        let said = |chats: Vec<&Chat>| -> Vec<(String, Option<Invoke>)> {
            (chats.into_iter())
                .map(|c| (c.text.clone(), c.command.clone()))
                .collect()
        };
        let roll = ("/roll 2d20".to_owned(), invoke([9; 32], "roll"));
        let flip = ("/flip".to_owned(), invoke([8; 32], "flip"));
        let got = ann.received();
        let seen = said(chats(&got).into_iter().map(|(_, c)| c).collect());
        assert_eq!(seen, [roll.clone(), flip.clone()]);
        let heard_by = |ext: &mut mpsc::Receiver<ExtEvent>| said(heard(ext).iter().collect());
        assert_eq!(heard_by(&mut dice), [roll]);
        assert_eq!(heard_by(&mut reader), [("/roll 2d20".into(), None), flip]);
        assert_eq!(heard_by(&mut deaf), []);
        // The grant is gone by the time the disk keeps the message.
        hub.act(ann.id, 1, command_say("/roll", [9; 32], "roll"));
        hub.book.extensions.get_mut(&UserId([9; 32])).unwrap().grant = Scopes::NONE;
        land(&mut hub);
        assert_eq!(heard_by(&mut dice), []);
    }

    /// A member's `Invoke` stays on the message only when its bot is
    /// online and enabled with `CHAT_COMMANDS`, declares the name, and the
    /// text starts with `/` and the name; else the message is plain chat.
    #[test]
    fn an_invoke_stays_only_under_the_rules() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let commands = Scopes::CHAT_COMMANDS;
        let _dice = join_ext(
            &mut hub,
            ([9; 32], 9),
            "dice",
            (commands, commands),
            &["roll"],
        );
        let (none, want) = (Scopes::NONE, Scopes::CHAT_COMMANDS | Scopes::CHAT_WRITE);
        let _asks = join_ext(&mut hub, ([8; 32], 8), "asks", (none, want), &["roll"]);
        let _gone = join_ext(
            &mut hub,
            ([7; 32], 7),
            "gone",
            (commands, commands),
            &["roll"],
        );
        hub.leave(7, Ending::Lost);
        let _off = join_ext(
            &mut hub,
            ([6; 32], 6),
            "off",
            (commands, commands),
            &["roll"],
        );
        hub.book
            .extensions
            .get_mut(&UserId([6; 32]))
            .unwrap()
            .enabled = false;
        ann.received();
        let cases = [
            ("/roll 2d20", [9; 32], "roll", true),
            ("/roll", [9; 32], "roll", true),
            ("/roll\n2d20", [9; 32], "roll", true),
            ("/rolls 2d20", [9; 32], "roll", false),
            ("/roll2d20", [9; 32], "roll", false),
            (" /roll", [9; 32], "roll", false),
            ("roll", [9; 32], "roll", false),
            ("/flip", [9; 32], "flip", false),
            ("/roll", [8; 32], "roll", false),
            ("/roll", [7; 32], "roll", false),
            ("/roll", [6; 32], "roll", false),
            ("/roll", [1; 32], "roll", false),
        ];
        for (text, bot, name, kept) in cases {
            hub.act(ann.id, 1, command_say(text, bot, name));
            land(&mut hub);
            let got = ann.received();
            let [(_, chat)] = chats(&got)[..] else {
                panic!("{got:?}")
            };
            assert_eq!(chat.text, text);
            assert_eq!(chat.command.is_some(), kept, "{text} to {}", bot[0]);
        }
        // A message with a file is plain chat.
        let file = ChatFile {
            hash: Hash([5; 32]),
            name: "a.txt".into(),
            size: 10,
        };
        let meta = Meta {
            image: None,
            size: 10,
            used: 0,
        };
        hub.index.add(file.hash, meta);
        let mut say = command_say("/roll", [9; 32], "roll");
        if let Act::Msg(ClientMsg::Say { file: f, .. }) = &mut say {
            *f = Some(file);
        }
        hub.act(ann.id, 1, say);
        land(&mut hub);
        let got = ann.received();
        let [(_, chat)] = chats(&got)[..] else {
            panic!("{got:?}")
        };
        assert!(chat.file.is_some() && chat.command.is_none());
    }

    /// The answer to a `Say` from an extension's link that ended goes to
    /// no newer link, which may use the same `re` for another request.
    #[test]
    fn an_extension_hears_no_answer_meant_for_its_old_link() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let bot_id = UserId([9; 32]);
        let _old = join_bot(&mut hub, [9; 32], 9);
        hub.act(bot_id, 9, bot_say(1, SayId::generate(), "old"));
        hub.leave(9, Ending::Lost);
        let mut new = join_bot(&mut hub, [9; 32], 10);
        hub.act(bot_id, 10, bot_say(1, SayId::generate(), "new"));
        ann.received();
        land(&mut hub);
        let got = ann.received();
        let [(_, old), (_, said)] = chats(&got)[..] else {
            panic!("{got:?}")
        };
        assert_eq!((old.text.as_str(), said.text.as_str()), ("old", "new"));
        assert_eq!(dones(&mut new), [(1, Some(said.seq))]);
    }

    /// Waits until the disk is done with the chat message `seq`, and lets
    /// the hub hear of it, as its loop does.
    fn wait_for_disk(hub: &mut Hub, seq: u64) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while hub.saved.borrow().chat < seq {
            assert!(std::time::Instant::now() < until, "the disk never took it");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        hub.release();
    }

    /// A message the disk drops reaches no one, and its author hears it
    /// may say it again: a member gets `SayBusy`, an extension a `Done`
    /// with no seq. The messages around it reach everyone.
    #[test]
    fn a_chat_the_disk_drops_reaches_no_one_and_its_author_may_say_it_again() {
        let dir = tempfile::tempdir().unwrap();
        let (mut hub, thread) = hub_on_disk(dir.path(), 1 << 30);
        let side = rusqlite::Connection::open(dir.path().join("chat.db")).unwrap();
        side.execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON chat WHEN NEW.text = 'lost'
             BEGIN SELECT RAISE(FAIL, 'refused by the test'); END;",
        )
        .unwrap();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        let mut bot = join_bot(&mut hub, [9; 32], 9);
        ann.received();
        bob.received();
        let say = |say_id, text: &str| Act::Msg(ClientMsg::from(Say::new(say_id, text)));
        let (lost, kept) = (SayId::generate(), SayId::generate());
        hub.act(ann.id, 1, say(lost, "lost"));
        hub.act(UserId([9; 32]), 9, bot_say(7, SayId::generate(), "lost"));
        hub.act(ann.id, 1, say(kept, "kept"));
        let last = hub.next_seq - 1;
        wait_for_disk(&mut hub, last);

        let got = bob.received();
        let texts: Vec<_> = chats(&got).iter().map(|(_, c)| c.text.as_str()).collect();
        assert_eq!(texts, ["kept"]);
        let got = ann.received();
        assert!(got.contains(&ServerMsg::SayBusy(lost)));
        let texts: Vec<_> = chats(&got).iter().map(|(_, c)| c.text.as_str()).collect();
        assert_eq!(texts, ["kept"]);
        assert_eq!(dones(&mut bot), [(7, None)]);
        drop(hub);
        thread.join().unwrap();
    }

    /// A message in a transaction the disk refuses reaches no one, however
    /// often the writer tries it. Once the disk takes it, everyone hears it
    /// once.
    #[test]
    fn a_chat_in_a_transaction_the_disk_refuses_reaches_no_one_until_it_lands() {
        let dir = tempfile::tempdir().unwrap();
        let (mut hub, thread) = hub_on_disk(dir.path(), 1 << 30);
        let side = rusqlite::Connection::open(dir.path().join("chat.db")).unwrap();
        // Read marks are outside the savepoints of chat rows, so one that
        // fails refuses the whole transaction.
        side.execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON read
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
        )
        .unwrap();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        ann.received();
        bob.received();
        let say = |text: &str| Act::Msg(ClientMsg::from(Say::new(SayId::generate(), text)));
        // Its transaction holds no read mark, so it lands. Its post queues
        // Ann's read mark, which the disk refuses from then on.
        hub.act(ann.id, 1, say("first"));
        let first = hub.next_seq - 1;
        wait_for_disk(&mut hub, first);
        ann.received();
        bob.received();

        // Every try of the batch that holds it holds the refused mark too.
        hub.act(ann.id, 1, say("held"));
        let held = hub.next_seq - 1;
        std::thread::sleep(crate::store::RETRY * 2);
        hub.release();
        assert!(
            ann.received().is_empty(),
            "the author heard an unsaved chat"
        );
        assert!(bob.received().is_empty(), "a reader heard an unsaved chat");

        side.execute_batch("DROP TRIGGER refuse").unwrap();
        wait_for_disk(&mut hub, held);
        for link in [&mut ann, &mut bob] {
            let got = link.received();
            let heard: Vec<_> = chats(&got)
                .iter()
                .map(|(_, c)| (c.seq, c.text.as_str()))
                .collect();
            assert_eq!(heard, [(held, "held")]);
        }
        drop(hub);
        thread.join().unwrap();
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
        // Its Welcome, History, Unread, Shares, Admins and Stickers fill all
        // of the queue but the room for a move's own news, so the answer finds it
        // full.
        for (act, queue) in [
            (Act::Msg(ClientMsg::Ping), 6),
            (Act::Msg(ClientMsg::Move(ChannelId(2))), 7),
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

    /// The link's user shows its share as a picture whose first byte is
    /// `n`.
    fn show(hub: &mut Hub, link: &Link, conn: u64, n: u8) {
        let share = ShareId(u64::from(link.id.0[0]));
        let act = Act::Msg(ClientMsg::Still {
            share,
            jpeg: (n > 0).then(|| vec![n]),
        });
        hub.act(link.id, conn, act);
    }

    fn watch(hub: &mut Hub, link: &Link, conn: u64, of: &Link) {
        let decodes = [Codec::H264].into_iter().collect();
        let share = hub.shares.info(of.id).map_or(ShareId(0), |s| s.id);
        let act = Act::Msg(ClientMsg::Watch {
            share,
            decodes,
            hello: None,
        });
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
        hub.join(login, Vec::new());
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
        hub.join(login, Vec::new());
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
        while matches!(&hub.online[&link.id].out, Out::Session(o, _) if o.tx.capacity() > 0) {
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
                ServerMsg::Admins(_),
                ServerMsg::Stickers(_)
            ]
        ));
        let Some(ServerMsg::Shares(shares)) = got.iter().rev().nth(2) else {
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

    #[test]
    fn a_still_reaches_the_shares_channel_but_not_its_sharer_or_an_older_client() {
        let (mut hub, _voice) = hub();
        let all = Scopes(u32::MAX);
        let mut bot = join_ext(&mut hub, ([9; 32], 9), "feed", (all, all), &[]);
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        let mut cy = join(&mut hub, [3; 32], 3, 64);
        let invite = Some(hub.book.member_invite());
        let (login, mut old) = login([4; 32], 4, 64, invite);
        let rev = STILL_REV - 1;
        hub.join(Login { rev, ..login }, Vec::new());
        hub.act(cy.id, 3, Act::Msg(ClientMsg::Move(ChannelId(2))));

        show(&mut hub, &ann, 1, 10);
        assert_eq!(bob.shown(), [], "no share");
        share(&mut hub, &ann, 1);
        while bot.try_recv().is_ok() {}
        show(&mut hub, &ann, 1, 11);
        show(&mut hub, &ann, 1, 12);
        assert_eq!(bob.shown(), [(ShareId(1), 12)], "the newest");
        for (link, who) in [
            (&mut ann, "the sharer"),
            (&mut cy, "elsewhere"),
            (&mut old, "too old"),
        ] {
            assert_eq!(link.shown(), [], "{who}");
        }
        assert!(bot.try_recv().is_err(), "an extension");

        // One of another user's share, and one of a share that is over.
        let others = ClientMsg::Still {
            share: ShareId(1),
            jpeg: Some(vec![13]),
        };
        hub.act(bob.id, 2, Act::Msg(others));
        hub.act(ann.id, 1, Act::Msg(ClientMsg::StopShare));
        show(&mut hub, &ann, 1, 14);
        let got = [ann.shown(), bob.shown()].concat();
        assert_eq!(got, []);
    }

    #[test]
    fn a_member_who_enters_gets_the_newest_still_and_leaves_without_one() {
        let (mut hub, _voice) = hub();
        let ann = join(&mut hub, [1; 32], 1, 64);
        share(&mut hub, &ann, 1);
        show(&mut hub, &ann, 1, 10);
        show(&mut hub, &ann, 1, 11);
        let newest = [(ShareId(1), 11)];
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        assert_eq!(bob.shown(), newest, "at the login");
        let to = |n| Act::Msg(ClientMsg::Move(ChannelId(n)));
        hub.act(bob.id, 2, to(2));
        assert_eq!(bob.shown(), []);
        hub.act(bob.id, 2, to(1));
        assert_eq!(bob.shown(), newest, "at the move");
        // One that its link has not sent goes with the channel.
        hub.act(bob.id, 2, to(2));
        hub.act(bob.id, 2, to(1));
        hub.act(bob.id, 2, to(2));
        assert_eq!(bob.shown(), []);
    }

    /// A share whose source changed keeps no picture of the source before,
    /// for those who saw it nor for one who enters.
    #[test]
    fn a_still_taken_back_goes_from_every_viewer() {
        let (mut hub, _voice) = hub();
        let ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        share(&mut hub, &ann, 1);
        show(&mut hub, &ann, 1, 0);
        assert_eq!(bob.shown(), [], "there was none");
        show(&mut hub, &ann, 1, 10);
        assert_eq!(bob.shown(), [(ShareId(1), 10)]);
        show(&mut hub, &ann, 1, 0);
        assert_eq!(bob.shown(), [(ShareId(1), 0)]);
        assert_eq!(join(&mut hub, [3; 32], 3, 64).shown(), []);
    }

    /// A share lost with its sharer's link has no picture once it is back:
    /// it may be in another channel by then, and show something else.
    #[test]
    fn a_share_lost_and_back_has_no_still() {
        let (mut hub, _voice) = hub();
        let ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        share(&mut hub, &ann, 1);
        show(&mut hub, &ann, 1, 10);
        hub.leave(1, Ending::Lost);
        assert_eq!(bob.shown(), [], "nothing that ended is sent");
        let mut late = join(&mut hub, [3; 32], 3, 64);
        assert_eq!(late.shown(), []);

        let ann = join(&mut hub, [1; 32], 4, 64);
        share(&mut hub, &ann, 4);
        assert_eq!(bob.shown(), []);
    }

    /// Stills take no place of a link's queue, however many come while it
    /// sends nothing.
    #[test]
    fn stills_never_drop_a_slow_link() {
        let (mut hub, _voice) = hub();
        let ann = join(&mut hub, [1; 32], 1, 64);
        let mut slow = join(&mut hub, [2; 32], 2, 64);
        share(&mut hub, &ann, 1);
        for n in 0..=u8::MAX {
            show(&mut hub, &ann, 1, n);
        }
        assert!(hub.online.contains_key(&slow.id));
        assert_eq!(slow.shown(), [(ShareId(1), u8::MAX)]);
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

    /// A full budget takes two whole chat files and 10 pictures of two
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

    /// A full budget sends a whole chat file and 156 MiB more at once; past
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
                image: None,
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
        let dir = tempfile::tempdir().unwrap();
        let (mut hub, thread) = hub_on_disk(dir.path(), 100);
        let ann = join(&mut hub, [1; 32], 1, 64);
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
        drop(hub);
        thread.join().unwrap();
    }

    /// A hub whose writes reach a database in `dir`, with `quota`.
    fn hub_on_disk(dir: &std::path::Path, quota: u64) -> (Hub, std::thread::JoinHandle<()>) {
        let seed = ["Lobby".into(), "Side".into()];
        let (db, lock) = crate::store::open(&dir.join("chat.db"), &seed).unwrap();
        let (writes, thread) = crate::store::writer(db, lock);
        let (hub, _voice) = hub();
        let kept = Kept {
            recent: hub.recent,
            events: hub.events,
            plain: hub.plain,
            book: hub.book,
            index: Index::new(HashMap::new(), quota),
            next_seq: 1,
            reads: Reads::default(),
            recalls: Recalls::default(),
        };
        let (voice, _) = mpsc::unbounded_channel();
        let thread = std::thread::spawn(move || thread.join().unwrap().unwrap());
        let ip_bans = watch::Sender::new(HashSet::new());
        (Hub::new(voice, writes, kept, (None, 50), ip_bans), thread)
    }

    /// Hands the hub a blob of `size` bytes from the link of `conn`, and
    /// waits until the disk took or refused it.
    fn store(hub: &mut Hub, id: UserId, conn: u64, seed: u8, size: u32) -> Hash {
        let hash = hand(hub, id, conn, seed, size);
        end_puts(hub);
        hash
    }

    /// Waits until the disk took or refused every put handed to the hub.
    fn end_puts(hub: &mut Hub) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while hub.storing.is_some() {
            assert!(std::time::Instant::now() < until, "a put never ended");
            std::thread::sleep(std::time::Duration::from_millis(1));
            hub.release();
        }
    }

    /// Hands the hub a blob of `size` bytes from the link of `conn`.
    fn hand(hub: &mut Hub, id: UserId, conn: u64, seed: u8, size: u32) -> Hash {
        use std::io::Write as _;
        let hash = Hash([seed; 32]);
        let held = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let mut bytes = tempfile::tempfile().unwrap();
        bytes.write_all(&vec![seed; size as usize]).unwrap();
        let put = Put {
            hash,
            bytes,
            meta: Meta {
                image: Some(Image {
                    format: Format::Jpeg,
                    width: 256,
                    height: 256,
                }),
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

    /// The links to come hear of a banned address, and of its unban.
    #[test]
    fn the_addresses_banned_follow_the_book() {
        let (mut hub, _voice) = hub();
        let ann = join(&mut hub, [1; 32], 1, 64);
        hub.book.members.get_mut(&ann.id).unwrap().admin = true;
        let (mut bob, _link) = login([2; 32], 2, 64, Some(hub.book.member_invite()));
        bob.ip = [10, 0, 0, 2].into();
        let (id, target) = (bob.id, BanTarget::ip(bob.ip));
        hub.join(bob, Vec::new());
        let mut asks = |msg| {
            hub.act(ann.id, 1, Act::Msg(msg));
            hub.settle();
            hub.ip_bans.borrow().clone()
        };
        let banned = asks(ClientMsg::Ban { id, ip: true });
        assert_eq!(banned, HashSet::from([target]));
        assert!(asks(ClientMsg::Unban(target)).is_empty());
    }

    /// The icons, the avatars and the stickers may hold more than the quota,
    /// so one that goes frees its room at once.
    #[test]
    fn an_icon_taken_away_frees_its_room_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let (mut hub, thread) = hub_on_disk(dir.path(), 15);
        let ann = join(&mut hub, [1; 32], 1, 64);
        hub.book.members.get_mut(&ann.id).unwrap().admin = true;
        let act = |hub: &mut Hub, msg| {
            hub.act(ann.id, 1, Act::Msg(msg));
            hub.settle();
        };
        let icon = store(&mut hub, ann.id, 1, 1, 10);
        act(&mut hub, ClientMsg::SetServerIcon(Some(icon)));
        let avatar = store(&mut hub, ann.id, 1, 2, 10);
        act(&mut hub, ClientMsg::SetAvatar(Some(avatar)));
        assert!(hub.index.get(icon).is_some() && hub.index.get(avatar).is_some());
        act(&mut hub, ClientMsg::SetServerIcon(None));
        assert!(hub.index.get(icon).is_none(), "20 of 15 bytes stay");
        assert!(hub.index.get(avatar).is_some());
        drop(hub);
        thread.join().unwrap();
    }

    /// The blobs the hub's index has, and those of the database in `dir`,
    /// of the seeds given.
    fn held(hub: &Hub, dir: &std::path::Path, seeds: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let side = rusqlite::Connection::open(dir.join("chat.db")).unwrap();
        let disk = crate::store::blobs(&side).unwrap();
        let of = |has: &dyn Fn(Hash) -> bool| {
            let seeds = seeds.iter().copied();
            seeds.filter(|s| has(Hash([*s; 32]))).collect()
        };
        (
            of(&|h| hub.index.get(h).is_some()),
            of(&|h| disk.contains_key(&h)),
        )
    }

    /// A message that waits in one batch with a recall, after it, may name
    /// the file the recalled one named: the file stays until it goes too.
    #[test]
    fn a_recall_keeps_a_file_that_a_line_after_it_names() {
        let dir = tempfile::tempdir().unwrap();
        let (mut hub, thread) = hub_on_disk(dir.path(), 100);
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let id = ann.id;
        let hash = store(&mut hub, id, 1, 7, 10);
        let say = |hub: &mut Hub, n| {
            let mut say = say_to(None, SayId([n; 6]));
            let Act::Msg(ClientMsg::Say { file, .. }) = &mut say else {
                unreachable!()
            };
            *file = Some(ChatFile {
                hash,
                name: "a.txt".into(),
                size: 10,
            });
            hub.act(id, 1, say);
        };
        let recall = |hub: &mut Hub, seq| {
            let channel = ChannelId(1);
            hub.act(id, 1, Act::Msg(ClientMsg::Recall { channel, seq }));
        };
        let mut seqs = |hub: &mut Hub| -> Vec<u64> {
            lands(hub);
            hub.settle();
            let got = ann.received();
            chats(&got).iter().map(|c| c.1.seq).collect()
        };
        say(&mut hub, 1);
        let first = seqs(&mut hub);
        let side = rusqlite::Connection::open(dir.path().join("chat.db")).unwrap();
        side.execute_batch("BEGIN IMMEDIATE").unwrap();
        recall(&mut hub, first[0]);
        say(&mut hub, 2);
        side.execute_batch("COMMIT").unwrap();
        let second = seqs(&mut hub);
        assert!(hub.index.get(hash).is_some(), "the second message lost it");
        recall(&mut hub, second[0]);
        seqs(&mut hub);
        assert!(hub.index.get(hash).is_none());
        drop(hub);
        thread.join().unwrap();
    }

    /// Makes the database in `dir` refuse each blob of 20 bytes.
    fn refuse_20(dir: &std::path::Path) -> rusqlite::Connection {
        let side = rusqlite::Connection::open(dir.join("chat.db")).unwrap();
        side.execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON blob WHEN NEW.size = 20
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
        )
        .unwrap();
        side
    }

    /// A put the disk refuses drops nothing, and a put that came behind it
    /// drops only what it needs itself, still the blob used longest ago.
    #[test]
    fn a_refused_put_costs_no_blob_nor_does_the_put_behind_it() {
        let dir = tempfile::tempdir().unwrap();
        let (mut hub, thread) = hub_on_disk(dir.path(), 30);
        let _side = refuse_20(dir.path());
        let ann = join(&mut hub, [1; 32], 1, 64);
        hub.leave(1, Ending::Lost);
        for seed in 1..=3 {
            store(&mut hub, ann.id, 1, seed, 10);
        }
        hand(&mut hub, ann.id, 1, 4, 20);
        hand(&mut hub, ann.id, 1, 5, 10);
        end_puts(&mut hub);
        let left = vec![2, 3, 5];
        let held = held(&hub, dir.path(), &[1, 2, 3, 4, 5]);
        assert_eq!(held, (left.clone(), left));
        drop(hub);
        thread.join().unwrap();
    }

    /// Blobs that lose their pin while a put waits for the disk go only
    /// once the disk took it.
    #[test]
    fn a_lost_pin_costs_no_blob_while_the_disk_may_refuse_a_put() {
        let dir = tempfile::tempdir().unwrap();
        let (mut hub, thread) = hub_on_disk(dir.path(), 20);
        let side = refuse_20(dir.path());
        let ann = join(&mut hub, [1; 32], 1, 64);
        let bob = join(&mut hub, [2; 32], 2, 64);
        store(&mut hub, ann.id, 1, 1, 10);
        store(&mut hub, ann.id, 1, 2, 10);
        // The put, which Bob's session pins, waits while Ann's pins go.
        side.execute_batch("BEGIN IMMEDIATE").unwrap();
        hand(&mut hub, bob.id, 2, 3, 20);
        hub.leave(1, Ending::Lost);
        hub.settle();
        side.execute_batch("COMMIT").unwrap();
        end_puts(&mut hub);
        hub.settle();
        // A put's end tells that the drops queued before it landed.
        store(&mut hub, bob.id, 2, 1, 10);
        let both = vec![1, 2];
        assert_eq!(held(&hub, dir.path(), &[1, 2, 3]), (both.clone(), both));

        side.execute_batch("DROP TRIGGER refuse; BEGIN IMMEDIATE")
            .unwrap();
        hub.named(bob.id, &[Hash([1; 32])]);
        hand(&mut hub, bob.id, 2, 3, 20);
        hub.settle();
        side.execute_batch("COMMIT").unwrap();
        end_puts(&mut hub);
        hub.settle();
        assert_eq!(held(&hub, dir.path(), &[1, 2, 3]), (vec![3], vec![3]));
        drop(hub);
        thread.join().unwrap();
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
        let say = Act::Msg(ClientMsg::from(Say {
            image: Some(picture),
            ..Say::new(SayId::generate(), "")
        }));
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
        hub.join(login, Vec::new());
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
        hub.join(login, Vec::new());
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
            hub.join(login, Vec::new());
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

    /// A login held for the disk hears of the mentions said meanwhile, and
    /// waits for the disk again once some it found are read meanwhile, as
    /// older ones may then be unread.
    #[test]
    fn a_parked_login_hears_of_mentions_said_meanwhile_and_of_older_ones_once_some_are_read() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let bob = join(&mut hub, [2; 32], 2, 64).id;
        hub.leave(2, Ending::Lost);
        let (again, mut link) = login([2; 32], 3, 64, None);
        hub.park(again);
        ann.received();
        hub.act(
            ann.id,
            1,
            Act::Msg(ClientMsg::from(Say {
                mentions: vec![Mention {
                    user: bob,
                    start: 0,
                    end: 3,
                }],
                ..Say::new(SayId::generate(), "@u2 hi")
            })),
        );
        land(&mut hub);
        let [ServerMsg::Chat { channel, chat }] = &ann.heard()[..] else {
            panic!("no Chat")
        };
        let said = Posted {
            channel: *channel,
            chat: chat.clone(),
        };
        hub.unpark(Vec::new());
        let told: Vec<_> = (link.received().into_iter())
            .flat_map(|m| match m {
                ServerMsg::Unread { mentions, .. } => mentions,
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(told, std::slice::from_ref(&said));

        hub.leave(3, Ending::Lost);
        let (again, mut link) = login([2; 32], 4, 64, None);
        hub.park(again);
        let found = (1..=KEPT_MENTIONS as u64)
            .map(|seq| Posted {
                channel: said.channel,
                chat: Chat {
                    seq,
                    ..said.chat.clone()
                },
            })
            .collect();
        hub.reads.mark(bob, said.channel, 1);
        hub.unpark(found);
        assert_eq!(hub.parked.len(), 1, "read again");
        assert!(link.received().is_empty());
    }

    /// While `WRITES` chat messages wait for the disk, the next `Say` is
    /// refused with `SayBusy` and changes nothing. Once the disk keeps
    /// them, everyone hears them in seq order and the next one goes.
    #[test]
    fn a_full_write_queue_refuses_a_say_until_the_disk_keeps_the_queue() {
        let (mut hub, _voice) = hub();
        let queue = WRITES + 64;
        let mut ann = join(&mut hub, [1; 32], 1, queue);
        let mut bob = join(&mut hub, [2; 32], 2, queue);
        // Their presence lines, which count toward `WRITES` too.
        land(&mut hub);
        ann.received();
        bob.received();
        for _ in 0..WRITES {
            hub.act(ann.id, 1, say_to(None, SayId::generate()));
        }

        let (again, _link) = login([2; 32], 3, 64, None);
        hub.park(again);
        let seq_before = hub.next_seq;
        let say_id = SayId::generate();
        hub.act(
            ann.id,
            1,
            Act::Msg(ClientMsg::from(Say {
                mentions: vec![Mention {
                    user: bob.id,
                    start: 8,
                    end: 11,
                }],
                ..Say::new(say_id, "dropped @u2")
            })),
        );
        assert_eq!(ann.received(), vec![ServerMsg::SayBusy(say_id)]);
        assert!(bob.received().is_empty());
        assert_eq!(hub.next_seq, seq_before);
        assert_eq!(hub.reads.mark_of(ann.id, LOBBY), 0);
        assert!(hub.parked[0].said.is_empty(), "Bob's login hears of none");

        land(&mut hub);
        let got = bob.received();
        let seqs: Vec<u64> = chats(&got).iter().map(|(_, c)| c.seq).collect();
        let first = seq_before - WRITES as u64;
        assert_eq!(seqs, (first..seq_before).collect::<Vec<_>>());
        assert_eq!(hub.reads.mark_of(ann.id, LOBBY), seq_before - 1);
        let say_id = SayId::generate();
        hub.act(ann.id, 1, say_to(None, say_id));
        land(&mut hub);
        assert!(
            chats(&ann.received())
                .iter()
                .any(|(_, c)| c.say_id == say_id)
        );
    }

    const LOBBY: ChannelId = ChannelId(1);
    const SIDE: ChannelId = ChannelId(2);
    /// Out of voice, as a login with `off` starts.
    const OUT: VoiceState = VoiceState {
        off: true,
        muted: false,
        deafened: false,
    };
    /// Out of voice, with the user's mute and deafen kept for their return.
    const OFF: VoiceState = VoiceState {
        off: true,
        muted: true,
        deafened: false,
    };

    fn set_state(state: VoiceState) -> Act {
        Act::Msg(ClientMsg::SetState(state))
    }

    /// Each presence line in `got`: its channel, and where its user went
    /// from and to, as (channel, in voice).
    #[allow(clippy::type_complexity)]
    fn lines(
        got: &[ServerMsg],
    ) -> Vec<(ChannelId, UserId, Option<(u32, bool)>, Option<(u32, bool)>)> {
        let spot = |s: Option<Spot>| s.map(|s| (s.channel.0, s.voice));
        (got.iter())
            .filter_map(|m| match m {
                ServerMsg::Presence {
                    channel,
                    presence: p,
                } => Some((*channel, p.user, spot(p.from), spot(p.to))),
                _ => None,
            })
            .collect()
    }

    fn voice_off(off: bool) -> Act {
        Act::Msg(ClientMsg::SetState(VoiceState {
            off,
            ..VoiceState::default()
        }))
    }

    /// A member coming online, leaving and joining voice, changing channel
    /// and leaving the server makes one presence line in each channel each
    /// step touches, in seq order, and each reaches everyone once the disk
    /// keeps it. A change of mute makes none.
    #[test]
    fn each_step_of_a_member_makes_its_presence_lines() {
        let (mut hub, _voice) = hub();
        let mut cy = join(&mut hub, [3; 32], 3, 64);
        let link = join(&mut hub, [1; 32], 1, 64);
        let ann = link.id;
        assert!(
            lines(&cy.received()).is_empty(),
            "none before the disk keeps it"
        );
        hub.act(ann, 1, voice_off(true));
        let muted = VoiceState {
            muted: true,
            off: true,
            ..VoiceState::default()
        };
        hub.act(ann, 1, Act::Msg(ClientMsg::SetState(muted)));
        hub.act(ann, 1, Act::Msg(ClientMsg::Move(SIDE)));
        hub.act(ann, 1, voice_off(false));
        hub.leave(1, Ending::HungUp);
        land(&mut hub);
        let got = cy.received();
        let (lobby, side) = (Some((1, true)), Some((2, true)));
        let (lobby_off, side_off) = (Some((1, false)), Some((2, false)));
        assert_eq!(
            lines(&got),
            [
                (LOBBY, UserId([3; 32]), None, lobby),
                (LOBBY, ann, None, lobby),
                (LOBBY, ann, lobby, lobby_off),
                (LOBBY, ann, lobby_off, side_off),
                (SIDE, ann, lobby_off, side_off),
                (SIDE, ann, side_off, side),
                (SIDE, ann, side, None),
            ]
        );
        let seqs: Vec<u64> = (got.iter())
            .filter_map(|m| match m {
                ServerMsg::Presence { presence, .. } => Some(presence.seq),
                _ => None,
            })
            .collect();
        assert!(seqs.is_sorted() && seqs.windows(2).all(|w| w[0] < w[1]));
        // The newest lines stand in each channel's history.
        let ServerMsg::History { events, chats, .. } = hub.history(SIDE, WIRE_REV) else {
            panic!("no History")
        };
        assert!(chats.is_empty());
        assert_eq!(events.len(), 3);
    }

    /// A new login of a member online replaces its session and makes no
    /// presence line where it lands as the old one was; nor does any
    /// extension hear it leave and join. One that lands elsewhere makes
    /// the line of that change alone.
    #[test]
    fn a_login_that_replaces_a_session_makes_only_the_change_it_brings() {
        let (mut hub, _voice) = hub();
        let mut cy = join(&mut hub, [3; 32], 3, 64);
        let mut bot = join_ext(
            &mut hub,
            ([9; 32], 9),
            "dice",
            (Scopes::PRESENCE_READ, Scopes::PRESENCE_READ),
            &[],
        );
        let link = join(&mut hub, [1; 32], 1, 64);
        let ann = link.id;
        hub.act(ann, 1, Act::Msg(ClientMsg::Move(SIDE)));
        land(&mut hub);
        cy.received();
        while bot.try_recv().is_ok() {}

        let (back, _link) = login([1; 32], 2, 64, None);
        hub.join(
            Login {
                channel: Some(SIDE),
                name: "u1".into(),
                ..back
            },
            Vec::new(),
        );
        land(&mut hub);
        assert_eq!(lines(&cy.received()), []);
        assert_eq!(bot.try_recv().ok(), None, "no Left and Joined");

        let (elsewhere, _link) = login([1; 32], 3, 64, None);
        hub.join(
            Login {
                channel: Some(LOBBY),
                off: true,
                name: "u1".into(),
                ..elsewhere
            },
            Vec::new(),
        );
        land(&mut hub);
        let (side, lobby_off) = (Some((2, true)), Some((1, false)));
        assert_eq!(
            lines(&cy.received()),
            [(SIDE, ann, side, lobby_off), (LOBBY, ann, side, lobby_off)]
        );
        let moved = bot.try_recv().unwrap();
        assert!(
            matches!(moved, ExtEvent::Moved { id, channel: LOBBY, from: Some(SIDE), at }
                if id == ann && at > 0),
            "{moved:?}"
        );
    }

    /// Presence lines and the voice of others are news an extension hears
    /// with each change, each stamped with its time: who comes, goes and
    /// moves to every one, and who joins or leaves voice only with
    /// `PRESENCE_READ` on a link of revision 5: an older one cannot read it.
    /// One without the scope sees no voice state of whoever joins.
    #[test]
    fn an_extension_hears_presence_with_its_time_and_voice_with_its_scope() {
        let (mut hub, _voice) = hub();
        let read = Scopes::PRESENCE_READ;
        let mut reads = join_ext(&mut hub, ([8; 32], 8), "feed", (read, read), &[]);
        let mut plain = join_bot(&mut hub, [9; 32], 9);
        let mut old = join_ext(&mut hub, ([7; 32], 7), "old", (read, read), &[]);
        hub.online.get_mut(&UserId([7; 32])).unwrap().rev = PRESENCE_REV - 1;
        let link = join(&mut hub, [1; 32], 1, 64);
        let ann = link.id;
        hub.act(ann, 1, voice_off(true));
        hub.act(ann, 1, Act::Msg(ClientMsg::Move(SIDE)));
        hub.leave(1, Ending::HungUp);
        let heard = |rx: &mut mpsc::Receiver<ExtEvent>| -> Vec<ExtEvent> {
            std::iter::from_fn(|| rx.try_recv().ok()).collect()
        };
        let (full, base) = (heard(&mut reads), heard(&mut plain));
        let old = heard(&mut old);
        let at = |e: &ExtEvent| match e {
            ExtEvent::Joined(_, at)
            | ExtEvent::Left(_, _, at)
            | ExtEvent::Moved { at, .. }
            | ExtEvent::Voice { at, .. } => *at,
            other => panic!("{other:?}"),
        };
        assert!(full.iter().chain(&base).all(|e| at(e) > 0));
        assert!(matches!(&full[0], ExtEvent::Joined(u, _) if u.id == ann));
        assert!(matches!(
            full[1],
            ExtEvent::Voice { id, channel: LOBBY, on: false, .. } if id == ann
        ));
        assert!(matches!(
            full[2],
            ExtEvent::Moved { id, channel: SIDE, from: Some(LOBBY), .. } if id == ann
        ));
        assert!(matches!(full[3], ExtEvent::Left(id, Some(SIDE), _) if id == ann));
        assert_eq!(full.len(), 4);
        let without_voice: Vec<_> = (full.iter())
            .filter(|e| !matches!(e, ExtEvent::Voice { .. }))
            .cloned()
            .collect();
        assert_eq!(old, without_voice);
        let unscoped: Vec<_> = (without_voice.into_iter())
            .map(|e| match e {
                ExtEvent::Joined(u, at) => ExtEvent::Joined(
                    User {
                        state: NO_VOICE,
                        ..u
                    },
                    at,
                ),
                e => e,
            })
            .collect();
        assert_eq!(base, unscoped);
    }

    /// The users of an extension's welcome, with the `Online` after it.
    fn welcomed(hub: &mut Hub, (key, conn): ([u8; 32], u64), scopes: Scopes) -> Vec<User> {
        let (login, mut rx) = ext_login(hub, (key, conn), "late", (scopes, scopes), &[]);
        hub.join_extension(login);
        (ext_heard(&mut rx).into_iter())
            .flat_map(|e| match e {
                ExtEvent::Welcome { users, .. } | ExtEvent::Online(users) => users,
                _ => Vec::new(),
            })
            .collect()
    }

    /// An extension sees who is in voice only with `PRESENCE_READ`: to one
    /// without it, a member who logs in in voice and one who logs in out
    /// of it look the same, as they join and in its welcome. No extension
    /// sees a bot in voice: it holds none.
    #[test]
    fn an_extension_sees_voice_only_with_its_scope_and_never_a_bots() {
        let (mut hub, _voice) = hub();
        let (read, shown) = (Scopes::PRESENCE_READ, Scopes::PRESENCE);
        let dice = UserId([6; 32]);
        let _dice = join_ext(&mut hub, ([6; 32], 6), "dice", (shown, shown), &[]);
        let mut plain = join_bot(&mut hub, [9; 32], 9);
        let mut reads = join_ext(&mut hub, ([8; 32], 8), "feed", (read, read), &[]);
        let mut links = Vec::new();
        for (n, off) in [(1, false), (2, true)] {
            let invite = Some(hub.book.member_invite());
            let (login, link) = login([n; 32], n.into(), 64, invite);
            hub.join(Login { off, ..login }, Vec::new());
            links.push(link);
        }
        let [ann, bob] = [UserId([1; 32]), UserId([2; 32])];
        let states = |events: Vec<ExtEvent>| -> Vec<(UserId, VoiceState)> {
            (events.into_iter())
                .filter_map(|e| match e {
                    ExtEvent::Joined(u, _) => Some((u.id, u.state)),
                    _ => None,
                })
                .collect()
        };
        let on = VoiceState::default();
        assert_eq!(
            states(ext_heard(&mut plain)),
            [(ann, NO_VOICE), (bob, NO_VOICE)]
        );
        assert_eq!(states(ext_heard(&mut reads)), [(ann, on), (bob, OUT)]);

        let state_of = |users: &[User], id| users.iter().find(|u| u.id == id).unwrap().state;
        let users = welcomed(&mut hub, ([7; 32], 7), Scopes::CHAT_WRITE);
        let seen = [ann, bob, dice].map(|id| state_of(&users, id));
        assert_eq!(seen, [NO_VOICE; 3]);
        let users = welcomed(&mut hub, ([5; 32], 5), read);
        let seen = [ann, bob, dice].map(|id| state_of(&users, id));
        assert_eq!(seen, [on, OUT, NO_VOICE]);
        assert!(!hub.online[&dice].place.state.off, "members see it as ever");
    }

    /// A grant that changes an extension's scopes while it is online
    /// gives it, after `Granted`, a `Welcome` of what it may see by them:
    /// granted `PRESENCE_READ`, it sees who is in voice, and the grant
    /// taken away, no one. A link older than `PRESENCE_REV` gets
    /// `Granted` alone, as before.
    #[test]
    fn a_new_grant_brings_a_welcome_of_what_it_shows() {
        let (mut hub, _voice) = hub();
        let (read, chat) = (Scopes::PRESENCE_READ, Scopes::CHAT_WRITE);
        let mut feed = join_ext(&mut hub, ([8; 32], 8), "feed", (chat, chat | read), &[]);
        let mut old = join_ext(&mut hub, ([7; 32], 7), "old", (chat, chat | read), &[]);
        hub.online.get_mut(&UserId([7; 32])).unwrap().rev = PRESENCE_REV - 1;
        let _ann = join(&mut hub, [1; 32], 1, 64);
        let ann = UserId([1; 32]);
        ext_heard(&mut feed);
        ext_heard(&mut old);
        let regrant = |hub: &mut Hub, id: UserId, now: Scopes, before: Scopes| {
            hub.book.extensions.get_mut(&id).unwrap().grant = now;
            hub.regranted(id, before);
        };
        let voice_of = |heard: &[ExtEvent]| match heard {
            [
                ExtEvent::Granted(g),
                ExtEvent::Welcome {
                    grant,
                    users,
                    more: 0,
                    ..
                },
            ] if g == grant => users.iter().find(|u| u.id == ann).map(|u| !u.state.off),
            other => panic!("{other:?}"),
        };
        regrant(&mut hub, UserId([8; 32]), chat | read, chat);
        assert_eq!(voice_of(&ext_heard(&mut feed)), Some(true));
        regrant(&mut hub, UserId([8; 32]), chat, chat | read);
        assert_eq!(voice_of(&ext_heard(&mut feed)), Some(false));
        regrant(&mut hub, UserId([7; 32]), chat | read, chat);
        let heard = ext_heard(&mut old);
        assert!(matches!(heard[..], [ExtEvent::Granted(_)]), "{heard:?}");
    }

    /// A login that changes channel and voice at once, replacing a session
    /// or back within the grace, tells an extension with `PRESENCE_READ`
    /// of the move, then of the voice where it went, at one time; one
    /// without the scope hears of the move alone.
    #[test]
    fn a_login_that_moves_and_changes_voice_tells_both() {
        let (mut hub, _voice) = hub();
        let read = Scopes::PRESENCE_READ;
        let mut reads = join_ext(&mut hub, ([8; 32], 8), "feed", (read, read), &[]);
        let mut plain = join_bot(&mut hub, [9; 32], 9);
        let link = join(&mut hub, [1; 32], 1, 64);
        let ann = link.id;
        ext_heard(&mut reads);
        ext_heard(&mut plain);
        let back = |hub: &mut Hub, conn, channel, off| {
            let (login, link) = login([1; 32], conn, 64, None);
            let name = "u1".into();
            let channel = Some(channel);
            hub.join(
                Login {
                    channel,
                    off,
                    name,
                    ..login
                },
                Vec::new(),
            );
            link
        };
        let _replaced = back(&mut hub, 2, SIDE, true);
        let heard = ext_heard(&mut reads);
        let [
            ExtEvent::Moved {
                id,
                channel: SIDE,
                from: Some(LOBBY),
                at,
            },
            ExtEvent::Voice {
                id: voiced,
                channel: SIDE,
                on: false,
                at: then,
            },
        ] = heard[..]
        else {
            panic!("{heard:?}")
        };
        assert_eq!((id, voiced, at), (ann, ann, then));
        let plain_heard = ext_heard(&mut plain);
        assert!(
            matches!(plain_heard[..], [ExtEvent::Moved { channel: SIDE, .. }]),
            "{plain_heard:?}"
        );

        hub.leave(2, Ending::Lost);
        let _back = back(&mut hub, 3, LOBBY, false);
        let heard = ext_heard(&mut reads);
        assert!(
            matches!(
                heard[..],
                [
                    ExtEvent::Moved {
                        channel: LOBBY,
                        from: Some(SIDE),
                        ..
                    },
                    ExtEvent::Voice {
                        channel: LOBBY,
                        on: true,
                        ..
                    },
                ]
            ),
            "{heard:?}"
        );
    }

    /// A bot granted `PRESENCE` while online hears itself join, then its
    /// own moves, and itself leave as the grant goes; one that logs in
    /// shown holds itself in its welcome and hears no join of its own.
    #[test]
    fn a_bot_hears_itself_join_when_first_shown() {
        let (mut hub, _voice) = hub();
        let (read, shown) = (Scopes::PRESENCE_READ, Scopes::PRESENCE);
        let id = UserId([6; 32]);
        let mut dice = join_ext(&mut hub, ([6; 32], 6), "dice", (read, read | shown), &[]);
        hub.book.extensions.get_mut(&id).unwrap().grant = read | shown;
        hub.regranted(id, read);
        let heard = ext_heard(&mut dice);
        assert!(
            matches!(&heard[..], [ExtEvent::Granted(_), ExtEvent::Welcome { users, .. }, ExtEvent::Joined(u, _)]
                if u.id == id && u.state.off && users.iter().all(|u| u.id != id)),
            "{heard:?}"
        );
        let to_side = ExtAct::Move {
            re: 1,
            channel: SIDE,
        };
        hub.act(id, 6, Act::Ext(to_side));
        let heard = ext_heard(&mut dice);
        assert!(
            matches!(heard[0], ExtEvent::Moved { id: m, channel: SIDE, .. } if m == id),
            "{heard:?}"
        );
        hub.book.extensions.get_mut(&id).unwrap().grant = read;
        hub.regranted(id, read | shown);
        let heard = ext_heard(&mut dice);
        assert!(
            matches!(&heard[..], [ExtEvent::Granted(_), ExtEvent::Welcome { .. }, ExtEvent::Left(m, Some(SIDE), _)] if *m == id),
            "{heard:?}"
        );

        let (login, mut again) = ext_login(
            &mut hub,
            ([6; 32], 7),
            "dice",
            (read | shown, read | shown),
            &[],
        );
        hub.join_extension(login);
        let heard = ext_heard(&mut again);
        let ExtEvent::Welcome { users, .. } = &heard[0] else {
            panic!("{heard:?}")
        };
        assert!(users.iter().any(|u| u.id == id));
        assert!(
            !heard.iter().any(|e| matches!(e, ExtEvent::Joined(..))),
            "{heard:?}"
        );
    }

    /// The history a peer of revision 5 gets holds the last `HISTORY`
    /// messages and the presence lines among them, with none between them
    /// left out: many more presence lines than messages after them leave
    /// them in, and only more than `PRESENCE_LINES` crowd them out. An
    /// older peer's holds its last `HISTORY` messages alone. A newest
    /// message counts as unread, a newer presence line does not: it moves
    /// the tail alone.
    #[test]
    fn history_and_unread_follow_the_revision_and_skip_presence_lines() {
        let (mut hub, _voice) = hub();
        let mut link = join(&mut hub, [1; 32], 1, 8 * PRESENCE_LINES);
        let ann = link.id;
        for _ in 0..HISTORY {
            hub.act(ann, 1, say_to(None, SayId::generate()));
        }
        land(&mut hub);
        link.received();
        let said = hub.recent[&LOBBY].back().unwrap().seq;
        let flip = |hub: &mut Hub, times| {
            for _ in 0..times {
                hub.act(ann, 1, voice_off(true));
                hub.act(ann, 1, voice_off(false));
            }
            land(hub);
        };
        let history = |hub: &Hub| match hub.history(LOBBY, PRESENCE_REV) {
            ServerMsg::History { chats, events, .. } => (chats, events),
            _ => panic!("no History"),
        };
        flip(&mut hub, HISTORY);
        let (chats, events) = history(&hub);
        assert_eq!(chats.len(), HISTORY, "presence lines crowd out none");
        assert_eq!(events.len(), 2 * HISTORY);
        flip(&mut hub, PRESENCE_LINES / 2 - HISTORY + 1);
        let (chats, events) = history(&hub);
        assert_eq!(events.len(), PRESENCE_LINES);
        assert_eq!(chats, [], "older than every presence line held");
        let ServerMsg::History { chats, events, .. } = hub.history(LOBBY, PRESENCE_REV - 1) else {
            panic!("no History")
        };
        assert!(events.is_empty());
        assert_eq!(chats.len(), HISTORY);
        assert_eq!(chats.last().unwrap().seq, said);
        let tail = hub.events[&LOBBY].back().unwrap().seq;
        assert_eq!(hub.lasts(WIRE_REV)[0], (LOBBY, said, tail));
        assert!(tail > said);
        assert_eq!(hub.reads.mark_of(ann, LOBBY), said, "read as its author");
    }

    /// A channel with fewer messages than `HISTORY` keeps them all in its
    /// history, among more presence lines after them than `HISTORY`.
    #[test]
    fn a_channel_of_few_messages_keeps_them_among_many_presence_lines() {
        let (mut hub, _voice) = hub();
        let mut link = join(&mut hub, [1; 32], 1, 8 * PRESENCE_LINES);
        let ann = link.id;
        for _ in 0..3 {
            hub.act(ann, 1, say_to(None, SayId::generate()));
        }
        for _ in 0..HISTORY {
            hub.act(ann, 1, voice_off(true));
            hub.act(ann, 1, voice_off(false));
        }
        land(&mut hub);
        link.received();
        let ServerMsg::History { chats, events, .. } = hub.history(LOBBY, PRESENCE_REV) else {
            panic!("no History")
        };
        assert_eq!(chats.len(), 3);
        assert_eq!(events.len(), 2 * HISTORY + 1, "with the login's");
    }

    /// The server stops: each member online goes offline in the history and
    /// was last seen now, and the disk keeps both.
    #[test]
    fn a_stop_takes_each_member_offline_in_the_history() {
        let dir = tempfile::tempdir().unwrap();
        let seed = ["Lobby".into(), "Side".into()];
        let (db, lock) = crate::store::open(&dir.path().join("chat.db"), &seed).unwrap();
        let (writes, writer) = crate::store::writer(db, lock);
        let (mut hub, _voice) = hub();
        hub.writes = writes;
        let links = [1, 2].map(|n| join(&mut hub, [n; 32], n.into(), 64));
        let [ann, bob] = links.each_ref().map(|l| l.id);
        hub.leave(2, Ending::Lost);
        hub.dropped.get_mut(&bob).unwrap().at = DROPPED_AT;
        for id in [ann, bob] {
            hub.book.saw(id, DROPPED_AT);
        }
        hub.keep_book();
        hub.stop();
        drop(hub);
        writer.join().unwrap().unwrap();
        let (db, _lock) = crate::store::open(&dir.path().join("chat.db"), &seed).unwrap();
        let (lines, _) = crate::store::older_events(&db, LOBBY, u64::MAX, HISTORY).unwrap();
        let went: Vec<_> = lines.iter().map(|l| (l.user, l.from, l.to)).collect();
        let lobby = Some(Spot {
            channel: LOBBY,
            voice: true,
        });
        assert_eq!(
            went,
            [
                (ann, None, lobby),
                (bob, None, lobby),
                (bob, lobby, None),
                (ann, lobby, None)
            ]
        );
        assert_eq!(lines[2].at, DROPPED_AT, "as of when its link was lost");
        let members = crate::store::book(&db, now_ms()).unwrap().members;
        assert_eq!(members[&ann].seen, lines[3].at);
        assert_eq!(members[&bob].seen, DROPPED_AT);
    }

    /// A member lost in a channel deleted within the grace goes offline in
    /// no history: the disk keeps no line for a channel gone.
    #[tokio::test]
    async fn a_member_lost_in_a_channel_deleted_since_leaves_it_no_line() {
        let dir = tempfile::tempdir().unwrap();
        let seed = ["Lobby".into(), "Side".into()];
        let (db, lock) = crate::store::open(&dir.path().join("chat.db"), &seed).unwrap();
        let (writes, writer) = crate::store::writer(db, lock);
        let (mut hub, _voice) = hub();
        hub.writes = writes;
        let first = hub.book.admin_invite(false);
        let (admin, _admin) = login([3; 32], 3, 64, first);
        hub.join(admin, Vec::new());
        let link = join(&mut hub, [1; 32], 1, 64);
        hub.act(link.id, 1, Act::Msg(ClientMsg::Move(SIDE)));
        hub.leave(1, Ending::Lost);
        hub.act(UserId([3; 32]), 3, Act::Msg(ClientMsg::DeleteChannel(SIDE)));
        // The channel is gone on the disk long before the grace passes.
        let kept = hub.keep_book();
        let mut saved = hub.writes.saved();
        saved.wait_for(|s| s.book >= kept).await.unwrap();
        hub.offline(Instant::now() + OFFLINE_GRACE);
        hub.stop();
        drop(hub);
        writer.join().unwrap().unwrap();
        let (db, _lock) = crate::store::open(&dir.path().join("chat.db"), &seed).unwrap();
        let (lines, _) = crate::store::older_events(&db, SIDE, u64::MAX, HISTORY).unwrap();
        assert_eq!(lines, []);
    }

    /// A wall clock time long past, as a test sets it for a lost session.
    const DROPPED_AT: u64 = 1_000;

    fn ext_heard(rx: &mut mpsc::Receiver<ExtEvent>) -> Vec<ExtEvent> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    /// A member whose link is lost and who logs in again within the grace
    /// where they were makes no presence line, and no extension hears them
    /// leave or join: not one online then, nor one that comes in the
    /// grace, which has them online.
    #[test]
    fn a_link_lost_and_back_within_the_grace_makes_no_line() {
        let (mut hub, _voice) = hub();
        let mut cy = join(&mut hub, [3; 32], 3, 64);
        let mut bot = join_bot(&mut hub, [9; 32], 9);
        let link = join(&mut hub, [1; 32], 1, 64);
        let ann = link.id;
        land(&mut hub);
        cy.received();
        ext_heard(&mut bot);

        let t = Instant::now();
        hub.leave(1, Ending::Lost);
        hub.offline(t + Duration::from_secs(10));
        let read = Scopes::PRESENCE_READ;
        let (feed, mut late) = ext_login(&mut hub, ([8; 32], 8), "feed", (read, read), &[]);
        hub.join_extension(feed);
        let welcome = ext_heard(&mut late);
        let users = welcome.iter().flat_map(|e| match e {
            ExtEvent::Welcome { users, .. } | ExtEvent::Online(users) => users.as_slice(),
            _ => &[],
        });
        assert!(users.map(|u| u.id).any(|id| id == ann), "{welcome:?}");
        let (back, _back) = login([1; 32], 2, 64, None);
        let name = "u1".into();
        hub.join(Login { name, ..back }, Vec::new());
        hub.offline(t + 2 * OFFLINE_GRACE);
        land(&mut hub);
        assert_eq!(lines(&cy.received()), []);
        assert_eq!(ext_heard(&mut bot), [], "no Left and Joined");
        assert_eq!(ext_heard(&mut late), []);
    }

    /// A member whose link is lost and who does not come back goes offline
    /// once the grace passes, as of when the link was lost, in the history
    /// and to extensions. One who leaves goes offline at once.
    #[test]
    fn a_link_lost_goes_offline_as_of_its_loss_once_the_grace_passes() {
        let (mut hub, _voice) = hub();
        let mut cy = join(&mut hub, [3; 32], 3, 64);
        let mut bot = join_bot(&mut hub, [9; 32], 9);
        let links = [1, 2].map(|n| join(&mut hub, [n; 32], n.into(), 64));
        let [ann, bob] = links.each_ref().map(|l| l.id);
        land(&mut hub);
        cy.received();
        ext_heard(&mut bot);
        let lobby = Some((1, true));

        hub.leave(1, Ending::Lost);
        let t = Instant::now();
        hub.dropped.get_mut(&ann).unwrap().at = DROPPED_AT;
        hub.leave(2, Ending::HungUp);
        land(&mut hub);
        assert_eq!(lines(&cy.received()), [(LOBBY, bob, lobby, None)]);
        assert!(
            matches!(&ext_heard(&mut bot)[..], [ExtEvent::Left(id, Some(LOBBY), _)] if *id == bob)
        );

        hub.offline(t + Duration::from_secs(10));
        land(&mut hub);
        assert_eq!(lines(&cy.received()), [], "within the grace");
        hub.offline(t + OFFLINE_GRACE);
        land(&mut hub);
        let got = cy.received();
        assert_eq!(lines(&got), [(LOBBY, ann, lobby, None)]);
        assert!(
            matches!(&got[..], [ServerMsg::Presence { presence, .. }] if presence.at == DROPPED_AT)
        );
        assert_eq!(
            ext_heard(&mut bot),
            [ExtEvent::Left(ann, Some(LOBBY), DROPPED_AT)]
        );
    }

    /// A member lost who logs in again within the grace in another channel
    /// makes the lines of that change alone; one whose channel went in the
    /// grace makes none where it was.
    #[test]
    fn a_link_lost_and_back_elsewhere_makes_only_the_change() {
        let (mut hub, _voice) = hub();
        let first = hub.book.admin_invite(false);
        let (admin, mut cy) = login([3; 32], 3, 64, first);
        hub.join(admin, Vec::new());
        let mut bot = join_bot(&mut hub, [9; 32], 9);
        let link = join(&mut hub, [1; 32], 1, 64);
        let ann = link.id;
        hub.act(ann, 1, Act::Msg(ClientMsg::Move(SIDE)));
        land(&mut hub);
        cy.received();
        ext_heard(&mut bot);

        hub.leave(1, Ending::Lost);
        let (back, _back) = login([1; 32], 2, 64, None);
        let back = Login {
            channel: Some(LOBBY),
            name: "u1".into(),
            ..back
        };
        hub.join(back, Vec::new());
        land(&mut hub);
        let (side, lobby) = (Some((2, true)), Some((1, true)));
        assert_eq!(
            lines(&cy.received()),
            [(SIDE, ann, side, lobby), (LOBBY, ann, side, lobby)]
        );
        assert!(matches!(
            &ext_heard(&mut bot)[..],
            [ExtEvent::Moved { id, channel: LOBBY, from: Some(SIDE), .. }] if *id == ann
        ));

        hub.act(ann, 2, Act::Msg(ClientMsg::Move(SIDE)));
        hub.leave(2, Ending::Lost);
        hub.act(cy.id, 3, Act::Msg(ClientMsg::DeleteChannel(SIDE)));
        hub.offline(Instant::now() + OFFLINE_GRACE);
        land(&mut hub);
        assert!(!hub.events.contains_key(&SIDE), "no line in a channel gone");
        assert!(lines(&cy.received()).iter().all(|l| l.0 != SIDE));
        assert!(matches!(
            ext_heard(&mut bot).last(),
            Some(ExtEvent::Left(id, Some(SIDE), _)) if *id == ann
        ));
    }

    fn say_to(channel: Option<ChannelId>, say_id: SayId) -> Act {
        Act::Msg(ClientMsg::from(Say {
            channel,
            ..Say::new(say_id, "hi")
        }))
    }

    fn chats(got: &[ServerMsg]) -> Vec<(ChannelId, &Chat)> {
        (got.iter())
            .filter_map(|m| match m {
                ServerMsg::Chat { channel, chat } => Some((*channel, chat)),
                _ => None,
            })
            .collect()
    }

    /// A Say lands in the channel it names, or in the sender's own when it
    /// names none, in voice or out of it. One that names a channel the
    /// server lacks lands nowhere: its sender hears `NotSaid`. One sent
    /// again finds the copy taken in the channel it landed in.
    #[test]
    fn a_say_lands_in_the_channel_it_names_or_the_senders_and_never_elsewhere() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        let missing = ChannelId(9);
        for off in [false, true] {
            let state = VoiceState {
                off,
                ..VoiceState::default()
            };
            hub.act(ann.id, 1, set_state(state));
            for (to, lands) in [
                (None, Some(LOBBY)),
                (Some(LOBBY), Some(LOBBY)),
                (Some(SIDE), Some(SIDE)),
                (Some(missing), None),
            ] {
                ann.received();
                bob.received();
                let say_id = SayId::generate();
                hub.act(ann.id, 1, say_to(to, say_id));
                land(&mut hub);
                let got = bob.received();
                let landed: Vec<_> = chats(&got).iter().map(|(c, _)| *c).collect();
                assert_eq!(landed, Vec::from_iter(lands), "{to:?}, off: {off}");
                let refused = ann.received().contains(&ServerMsg::NotSaid(say_id));
                assert_eq!(refused, lands.is_none(), "{to:?}, off: {off}");
            }
        }
        let say_id = SayId::generate();
        hub.act(ann.id, 1, say_to(Some(SIDE), say_id));
        land(&mut hub);
        let got = bob.received();
        let [(SIDE, taken)] = chats(&got)[..] else {
            panic!("{got:?}")
        };
        ann.received();
        hub.act(ann.id, 1, say_to(Some(SIDE), say_id));
        assert!(bob.received().is_empty(), "taken once");
        let again = ann.received();
        assert_eq!(chats(&again), [(SIDE, taken)]);
    }

    /// A session opened out of voice starts out of it: its Welcome, the
    /// others' `Joined` and the relay all hold it off, so no one hears a
    /// user come into the first channel's voice and go again.
    #[test]
    fn a_session_opened_off_starts_out_of_voice() {
        let (mut hub, mut voice) = hub();
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        bob.received();
        let invite = Some(hub.book.member_invite());
        let (mut login, mut ann) = login([1; 32], 1, 64, invite);
        login.off = true;
        hub.join(login, Vec::new());
        let welcome = ann.received();
        let Some(ServerMsg::Welcome { users, .. }) = welcome.first() else {
            panic!("{welcome:?}")
        };
        let me = users.iter().find(|u| u.id == ann.id).unwrap();
        assert!(me.state.off, "the Welcome");
        let joined = bob.received();
        assert!(
            matches!(&joined[..], [ServerMsg::Joined(u)] if u.id == ann.id && u.state.off),
            "{joined:?}"
        );
        let offs: Vec<_> = std::iter::from_fn(|| voice.try_recv().ok())
            .filter_map(|v| match v {
                ToVoice::Add(_, _, place) => Some(place.state.off),
                _ => None,
            })
            .collect();
        assert_eq!(offs, [false, true], "the relay: Bob, then Ann");
    }

    /// Going out of voice ends the user's share and watch, as a move does.
    /// Out of voice, a watch is refused and a share starts nothing; back in
    /// voice, both work again.
    #[test]
    fn going_out_of_voice_ends_the_share_and_watch_and_refuses_new_ones() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        share(&mut hub, &ann, 1);
        share(&mut hub, &bob, 2);
        watch(&mut hub, &ann, 1, &bob);
        watch(&mut hub, &bob, 2, &ann);
        let anns = hub.shares.info(ann.id).unwrap().id;
        let bobs = hub.shares.info(bob.id).unwrap().id;
        ann.received();
        bob.received();

        hub.act(ann.id, 1, set_state(OFF));
        let got = bob.received();
        let ended = ServerMsg::ShareEnded {
            id: anns,
            end: ShareEnd::Stopped,
        };
        let at = |want: &ServerMsg| got.iter().position(|m| m == want).unwrap();
        let state = ServerMsg::State {
            id: ann.id,
            state: OFF,
        };
        assert!(at(&ended) < at(&state), "{got:?}");
        let closed = got.iter().filter(|m| matches!(m, ServerMsg::LaneClosed(_)));
        assert_eq!(closed.count(), 2, "Ann's watch and Bob's of her share");
        assert!(hub.shares.lanes_of(ann.id).is_empty());
        assert!(hub.shares.info(bob.id).is_some(), "Bob's share runs on");
        assert!(ann.received().contains(&state));

        watch(&mut hub, &ann, 1, &bob);
        let refused = ServerMsg::ShareRefused(ShareRefusal::NotSharing(bobs));
        assert_eq!(ann.received(), [refused]);
        share(&mut hub, &ann, 1);
        assert!(hub.shares.info(ann.id).is_none());
        assert!(ann.received().is_empty());
        assert!(bob.received().is_empty());

        hub.act(ann.id, 1, set_state(VoiceState::default()));
        share(&mut hub, &ann, 1);
        assert!(hub.shares.info(ann.id).is_some());
        watch(&mut hub, &ann, 1, &bob);
        lane_of(&ann.received());
    }

    /// No move brings a user out of voice back into it: not their own, not
    /// an admin's, not the delete of their channel. Only their own
    /// `SetState` does.
    #[test]
    fn a_user_out_of_voice_stays_out_after_any_move() {
        let (mut hub, mut voice) = hub();
        let first = hub.book.admin_invite(false);
        let (login, admin) = login([1; 32], 1, 64, first);
        hub.join(login, Vec::new());
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        hub.act(bob.id, 2, set_state(OFF));
        bob.received();
        while voice.try_recv().is_ok() {}

        let move_user = |channel| {
            Act::Msg(ClientMsg::MoveUser {
                id: bob.id,
                channel,
            })
        };
        hub.act(bob.id, 2, Act::Msg(ClientMsg::Move(SIDE)));
        hub.act(admin.id, 1, move_user(LOBBY));
        hub.act(admin.id, 1, move_user(SIDE));
        hub.act(admin.id, 1, Act::Msg(ClientMsg::DeleteChannel(SIDE)));
        let got = bob.received();
        let moves: Vec<_> = (got.iter())
            .filter_map(|m| match m {
                ServerMsg::Moved { id, channel, .. } if *id == bob.id => Some(*channel),
                _ => None,
            })
            .collect();
        assert_eq!(moves, [SIDE, LOBBY, SIDE, LOBBY]);
        assert!(!got.iter().any(|m| matches!(m, ServerMsg::State { .. })));
        let places: Vec<_> = std::iter::from_fn(|| voice.try_recv().ok())
            .filter_map(|change| match change {
                ToVoice::Place(_, place) => Some(place),
                _ => None,
            })
            .collect();
        assert_eq!(places.len(), 4);
        assert!(places.iter().all(|p| p.state == OFF), "{places:?}");
        let place = hub.online[&bob.id].place;
        assert_eq!((place.channel, place.state), (LOBBY, OFF));

        let back = VoiceState { off: false, ..OFF };
        hub.act(bob.id, 2, set_state(back));
        let state = ServerMsg::State {
            id: bob.id,
            state: back,
        };
        assert_eq!(bob.received(), [state]);
        assert_eq!(hub.online[&bob.id].place.state, back);
    }

    /// An availability reaches everyone, its user included, once it
    /// changes, and a user who comes later sees it in the Welcome.
    #[test]
    fn availability_reaches_everyone_once_it_changes() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        ann.received();
        bob.received();
        let set = |availability, note: Option<&str>| {
            Act::Msg(ClientMsg::SetAvailability {
                availability,
                note: note.map(Into::into),
            })
        };
        let id = ann.id;
        let news = |availability, note: Option<&str>| ServerMsg::Availability {
            id,
            availability,
            note: note.map(Into::into),
        };

        hub.act(ann.id, 1, set(Availability::Online, None));
        assert!(ann.received().is_empty(), "a session starts so");
        hub.act(ann.id, 1, set(Availability::Busy, Some("在开会")));
        let busy = news(Availability::Busy, Some("在开会"));
        assert_eq!(ann.received(), std::slice::from_ref(&busy));
        assert_eq!(bob.received(), [busy]);
        hub.act(ann.id, 1, set(Availability::Busy, Some("在开会")));
        assert!(ann.received().is_empty());
        assert!(bob.received().is_empty());
        hub.act(ann.id, 1, set(Availability::Busy, None));
        assert_eq!(bob.received(), [news(Availability::Busy, None)]);
        hub.act(ann.id, 1, set(Availability::Away, Some("lunch")));
        assert_eq!(bob.received(), [news(Availability::Away, Some("lunch"))]);

        let mut cy = join(&mut hub, [3; 32], 3, 64);
        let ServerMsg::Welcome { users, .. } = &cy.received()[0] else {
            panic!("no Welcome")
        };
        let seen = users.iter().find(|u| u.id == ann.id).unwrap();
        assert_eq!(seen.availability, Availability::Away);
        assert_eq!(seen.note.as_deref(), Some("lunch"));
        let me = users.iter().find(|u| u.id == cy.id).unwrap();
        assert_eq!((me.availability, me.note.clone()), Default::default());
    }

    /// The game played reaches every member once it changes, its user
    /// included, and one who comes later in the Welcome; it ends with the
    /// session. No extension hears of it, whatever its scopes.
    #[test]
    fn a_game_played_reaches_members_and_no_extension() {
        let (mut hub, _voice) = hub();
        let all = Scopes::PRESENCE | Scopes::PRESENCE_READ;
        let mut bot = join_ext(&mut hub, ([9; 32], 9), "feed", (all, all), &[]);
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        ann.received();
        bob.received();
        let game = Game::new(570, "Dota 2", Some("刀塔 2"));
        let set = |playing| Act::Msg(ClientMsg::SetPlaying(playing));
        let id = ann.id;
        let news = |playing| ServerMsg::Playing { id, playing };

        hub.act(id, 1, set(None));
        assert!(ann.received().is_empty(), "a session starts so");
        hub.act(id, 1, set(game.clone()));
        assert_eq!(ann.received(), [news(game.clone())]);
        assert_eq!(bob.received(), [news(game.clone())]);
        hub.act(id, 1, set(game.clone()));
        assert!(bob.received().is_empty(), "nothing changed");

        let seen = |link: &mut Link| {
            let ServerMsg::Welcome { users, .. } = &link.received()[0] else {
                panic!("no Welcome")
            };
            let ann = users.iter().find(|u| u.id == id).unwrap();
            ann.playing.clone()
        };
        assert_eq!(seen(&mut join(&mut hub, [3; 32], 3, 64)), game);
        let (login, mut late) = ext_login(&mut hub, ([8; 32], 8), "late", (all, all), &[]);
        hub.join_extension(login);
        let Ok(ExtEvent::Welcome { users, .. }) = late.try_recv() else {
            panic!("no Welcome")
        };
        let ann = users.iter().find(|u| u.id == id).unwrap();
        assert_eq!(ann.playing, None);
        while let Ok(event) = bot.try_recv() {
            assert!(!format!("{event:?}").contains("Dota"), "{event:?}");
        }

        assert_eq!(seen(&mut join(&mut hub, [1; 32], 4, 64)), None);
    }

    /// Puts a JPEG of these sides and of 10 bytes in the hub's index.
    fn indexed(hub: &mut Hub, seed: u8, (width, height): (u16, u16)) -> Hash {
        let meta = Meta {
            image: Some(Image {
                format: Format::Jpeg,
                width,
                height,
            }),
            size: 10,
            used: 0,
        };
        hub.index.add(Hash([seed; 32]), meta);
        Hash([seed; 32])
    }

    /// Everyone hears of a game with the pictures the server has of it, each
    /// for its own use, and of the game alone where it has none.
    #[test]
    fn a_game_goes_out_with_the_pictures_the_server_has() {
        let (mut hub, _voice) = hub();
        let mut ann = join(&mut hub, [1; 32], 1, 64);
        let mut bob = join(&mut hub, [2; 32], 2, 64);
        bob.received();
        let icon = indexed(&mut hub, 1, (32, 32));
        let wide = indexed(&mut hub, 2, (460, 215));
        let gone = Hash([3; 32]);
        let game = |icon, wide| {
            let game = Game::new(570, "Dota 2", None).unwrap();
            Some(Game { icon, wide, ..game })
        };
        let mut plays = |playing| {
            hub.act(ann.id, 1, Act::Msg(ClientMsg::SetPlaying(playing)));
            bob.received()
        };
        let id = ann.id;
        let news = |playing| vec![ServerMsg::Playing { id, playing }];
        let none = game(None, None);
        assert_eq!(plays(game(Some(gone), Some(gone))), news(none), "the name");
        let both = game(Some(icon), Some(wide));
        assert_eq!(plays(both.clone()), news(both));
        let left = plays(game(Some(icon), Some(gone)));
        assert_eq!(left, news(game(Some(icon), None)));
        let swapped = plays(game(Some(wide), Some(icon)));
        assert_eq!(swapped, news(game(None, None)), "neither fits");
        // Only its client, which must upload the picture again, hears of a
        // game that is the same without it.
        ann.received();
        let playing = game(None, Some(gone));
        hub.act(ann.id, 1, Act::Msg(ClientMsg::SetPlaying(playing)));
        assert_eq!(bob.received(), []);
        assert_eq!(ann.received(), news(game(None, None)));
    }

    /// The pictures of a game stay through evictions while a session plays
    /// it, and go as any other blob once the game or the session ends.
    #[test]
    fn a_games_pictures_are_pinned_while_someone_plays_it() {
        let dir = tempfile::tempdir().unwrap();
        let (mut hub, thread) = hub_on_disk(dir.path(), 20);
        let ann = join(&mut hub, [1; 32], 1, 64);
        let bob = join(&mut hub, [2; 32], 2, 64);
        let icon = indexed(&mut hub, 1, (32, 32));
        let wide = indexed(&mut hub, 2, (460, 215));
        let mut game = Game::new(570, "Dota 2", None).unwrap();
        (game.icon, game.wide) = (Some(icon), Some(wide));
        // Each step brings a newer blob, one more than the quota holds.
        let mut newer = 3..;
        let mut stay = |hub: &mut Hub, link: &Link, conn, playing| {
            hub.act(link.id, conn, Act::Msg(ClientMsg::SetPlaying(playing)));
            indexed(hub, newer.next().unwrap(), (9, 9));
            hub.settle();
            [icon, wide].map(|h| hub.index.get(h).is_some())
        };
        assert_eq!(stay(&mut hub, &ann, 1, Some(game.clone())), [true; 2]);
        assert_eq!(stay(&mut hub, &bob, 2, Some(game.clone())), [true; 2]);
        assert_eq!(stay(&mut hub, &ann, 1, None), [true; 2], "Bob plays on");
        hub.leave(2, Ending::HungUp);
        let left = stay(&mut hub, &ann, 1, None);
        assert_eq!(left, [false, true], "the one used longest ago goes");
        drop(hub);
        thread.join().unwrap();
    }

    /// The time from a `Say` to a reader's `Chat` through the hub's own
    /// loop and a real database in WAL mode with `synchronous = NORMAL`:
    /// one message at a time, then `BURST` sent at once. A measure, not a
    /// check: `cargo test -p howl-server --lib say_latency -- --ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore]
    async fn say_latency() {
        const ONE_AT_A_TIME: usize = 2000;
        // Within what the hub holds while the disk works.
        const BURST: usize = 100;
        let dir = tempfile::tempdir().unwrap();
        let seed = ["Lobby".into(), "Side".into()];
        let (db, lock) = crate::store::open(&dir.path().join("chat.db"), &seed).unwrap();
        let (writes, writer) = crate::store::writer(db, lock);
        let (mut hub, _voice) = hub();
        let (ann_invite, bob_invite) = (hub.book.member_invite(), hub.book.member_invite());
        let kept = Kept {
            recent: std::mem::take(&mut hub.recent),
            events: std::mem::take(&mut hub.events),
            plain: std::mem::take(&mut hub.plain),
            book: hub.book.clone(),
            index: Index::new(HashMap::new(), 1 << 30),
            next_seq: 1,
            reads: Reads::default(),
            recalls: Recalls::default(),
        };
        let (voice, _voice_rx) = mpsc::unbounded_channel();
        let (tx, rx) = mpsc::channel(INBOX);
        let ip_bans = watch::Sender::new(HashSet::new());
        let running = tokio::spawn(run(rx, voice, writes, kept, (None, 50), ip_bans));
        // Ann reads none of her echoes: her queue holds them all.
        let queue = 2 * (ONE_AT_A_TIME + BURST);
        let (ann, mut ann_link) = login([1; 32], 1, queue, Some(ann_invite));
        let (bob, mut bob_link) = login([2; 32], 2, queue, Some(bob_invite));
        let ann_id = ann.id;
        tx.send(ToHub::Join(ann)).await.unwrap();
        tx.send(ToHub::Join(bob)).await.unwrap();
        // The hub drops the requests of a user it has not let in yet.
        for link in [&mut ann_link, &mut bob_link] {
            while !matches!(link.rx.recv().await, Some(ServerMsg::Welcome { .. })) {}
        }
        let say = |n: usize| ToHub::Act {
            id: ann_id,
            conn: 1,
            act: say_to(
                None,
                SayId([n as u8, (n >> 8) as u8, (n >> 16) as u8, 1, 2, 3]),
            ),
        };
        let heard = async |link: &mut Link| loop {
            if let Some(ServerMsg::Chat { chat, .. }) = link.rx.recv().await {
                return chat.seq;
            }
        };
        let mut took = Vec::with_capacity(ONE_AT_A_TIME);
        for n in 0..ONE_AT_A_TIME {
            let start = std::time::Instant::now();
            tx.send(say(n)).await.unwrap();
            heard(&mut bob_link).await;
            took.push(start.elapsed());
        }
        took.sort_unstable();
        let at = |q: f64| took[((took.len() - 1) as f64 * q) as usize];
        eprintln!(
            "one at a time, {ONE_AT_A_TIME}: p50 {:?}, p90 {:?}, p99 {:?}, max {:?}",
            at(0.5),
            at(0.9),
            at(0.99),
            took[took.len() - 1]
        );
        let start = std::time::Instant::now();
        for n in 0..BURST {
            tx.send(say(ONE_AT_A_TIME + n)).await.unwrap();
        }
        let sent = start.elapsed();
        for _ in 0..BURST {
            heard(&mut bob_link).await;
        }
        eprintln!(
            "burst of {BURST}: all sent in {sent:?}, all heard in {:?}",
            start.elapsed()
        );
        tx.send(ToHub::Stop).await.unwrap();
        running.await.unwrap();
        tokio::task::spawn_blocking(move || writer.join().unwrap().unwrap())
            .await
            .unwrap();
    }
}
