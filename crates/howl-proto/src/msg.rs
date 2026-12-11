use std::borrow::Cow;
use std::fmt;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::ops::RangeInclusive;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use unicode_properties::{GeneralCategory, GeneralCategoryGroup, UnicodeGeneralCategory};

use crate::blob::{ChatFile, Hash, Picture};
use crate::key::{PublicKey, hex};
use crate::lane::{
    Candidate, Codecs, DEFAULT_RELAY_BITRATE, LaneId, LaneSetup, RELAY_BITRATES, Role,
};
use crate::link::MAX_MESSAGE;
use crate::voice::{VoiceId, VoiceQuality, VoiceSetup};
use crate::wire::{self, Reader, Schema, Wire, WireError, Writer};

/// A client pings this often; the server answers each ping.
pub const PING_INTERVAL: Duration = Duration::from_secs(10);
/// Either side drops a link that has received nothing for this long.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a share lost with its sharer's link waits for them to share
/// it again before it ends for good. A client whose link drops tries again
/// after 0.5 s and 1 s, each up to a fifth later, and needs a moment to
/// log in and share: two tries fit. A sharer who is gone, as when their
/// app was killed, holds its watchers no longer than this.
pub const SHARE_GRACE: Duration = Duration::from_secs(4);

pub const MAX_NAME_CHARS: usize = 32;
/// The `Welcome` passes on the users it cannot hold in `Online` messages.
pub const MAX_ONLINE: usize = 256;
/// The most messages `ServerMsg::welcome` gives for `MAX_ONLINE` users: the
/// whole online list fits one `Online`. A test checks it does.
pub const WELCOME_PARTS: usize = 2;
/// The most channels an admin may create or the flags may name. A
/// database from before channels had ids keeps every channel its chat
/// names, so a server may hold more, up to `MAX_KEPT_CHANNELS`.
pub const MAX_CHANNELS: usize = 64;
/// The most channels a server holds: its migration refuses a database
/// that would keep more, and a client refuses a longer list. A list this
/// long fits in the `Welcome`; a test checks it does.
pub const MAX_KEPT_CHANNELS: usize = 256;
/// The newest chat messages a channel holds on the server; up to this many
/// fit in one `History` when messages are short, or fewer when long messages
/// fill one Noise frame (`MAX_MESSAGE`).
pub const MAX_CHAT_CHARS: usize = 2_000;
/// The most mentions one chat message holds.
pub const MAX_MENTIONS: usize = 8;
/// The most messages that mention a user `ServerMsg::Unread` gives: the
/// newest ones they have not read, as many as fit one message.
pub const UNREAD_MENTIONS: usize = 16;
/// The most chat messages a user gets on entering a channel: the channel's
/// last ones, as many as fit one `History`.
pub const HISTORY: usize = 24;
/// The most chat messages one `Page` holds, so it fits one message as a
/// `History` does.
pub const PAGE: usize = HISTORY;
/// A server answers at most `PAGE_BURST` pages of one link in any
/// `PAGE_WINDOW`, as each one costs a read of the disk and up to about
/// 64 KB. A client that scrolls back fast asks for about 4 pages a second,
/// 96 messages. A page beyond that waits, and the requests after it wait
/// behind it.
pub const PAGE_BURST: usize = 8;
pub const PAGE_WINDOW: Duration = Duration::from_secs(2);
/// A server reads at most `RATE_BURST` messages from one link in any
/// `RATE_WINDOW` and leaves the rest waiting, so that no client can make it
/// flood the others with broadcasts.
pub const RATE_BURST: usize = 10;
pub const RATE_WINDOW: Duration = Duration::from_secs(1);
/// A server also passes on at most `MOVE_BURST` moves of one link in any
/// `MOVE_WINDOW`, as each move costs a `History` of up to about 64 KB. A move
/// beyond that waits, and the requests after it wait behind it. A move to the
/// user's own channel does not count.
pub const MOVE_BURST: usize = 4;
pub const MOVE_WINDOW: Duration = Duration::from_secs(10);
/// A server also passes on at most `RENAME_BURST` renames of one link in any
/// `RENAME_WINDOW`, as each one goes to every user online. A rename beyond
/// that waits, and the requests after it wait behind it. A rename to the
/// user's own name does not count.
pub const RENAME_BURST: usize = 2;
pub const RENAME_WINDOW: Duration = Duration::from_secs(10);
/// A server passes on at most `MANAGE_BURST` requests about the server
/// itself (`Members`, `Invite`, and the admin requests) per connection in
/// any `MANAGE_WINDOW`: each one costs a write, a broadcast, or a member
/// list of up to about 45 KB. Requests beyond `MANAGE_BURST` wait for the
/// window to pass, and later requests on that link wait behind them.
pub const MANAGE_BURST: usize = 8;
pub const MANAGE_WINDOW: Duration = Duration::from_secs(10);
/// The members a server keeps. A new identity beyond it is refused with
/// `Full`. The whole list fits in one `Members`; a test checks it does.
pub const MAX_MEMBERS: usize = 256;
/// The admin invites a server keeps open. The admins' invites leave one
/// place for the operator's admin invite.
pub const MAX_ADMIN_INVITES: usize = 64;
/// The longest `Invites` list a server sends: a member link for each
/// member, and the admin invites. The whole list fits in one `Invites`; a
/// test checks it does.
pub const MAX_INVITES: usize = MAX_MEMBERS + MAX_ADMIN_INVITES;
/// The days an invite stays open.
pub const INVITE_DAYS: RangeInclusive<u8> = 1..=30;
/// A server also passes on at most `WATCH_BURST` watches of one link in any
/// `WATCH_WINDOW`, as each one can make a sharer restart its capture and
/// encoder. A watch beyond that waits, and the requests after it wait behind
/// it. A watch of the share the link last asked to watch, with no unwatch
/// between them, does not count. Unwatches never count, so stopping or an
/// unreachable watch's cleanup does not spend the user's budget.
pub const WATCH_BURST: usize = 4;
pub const WATCH_WINDOW: Duration = Duration::from_secs(10);
/// Each viewer costs the sharer its own copy of the stream on its uplink,
/// so a channel has at most `MAX_SHARES` shares and each at most
/// `MAX_WATCHERS` watchers. A user watches one share at a time.
pub const MAX_SHARES: usize = 3;
pub const MAX_WATCHERS: usize = 16;

/// Whether a channel where `others` other people share takes one more
/// share: the server's rule, which a client shows before it asks.
pub fn share_fits(others: usize) -> bool {
    others < MAX_SHARES
}
/// The addresses a client gives for its media sockets.
pub const MAX_CANDIDATES: usize = 8;

/// The bans a server keeps. The whole list fits in one `Bans`; a test
/// checks it does.
pub const MAX_BANS: usize = 256;

// A held request holds the link's later Pings, so the client can hear no
// Pong for a window and a ping interval, and must not time out.
const _: () = {
    let idle = IDLE_TIMEOUT.as_secs();
    assert!(MOVE_WINDOW.as_secs() + PING_INTERVAL.as_secs() < idle);
    assert!(RENAME_WINDOW.as_secs() + PING_INTERVAL.as_secs() < idle);
    assert!(PAGE_WINDOW.as_secs() + PING_INTERVAL.as_secs() < idle);
    assert!(MANAGE_WINDOW.as_secs() + PING_INTERVAL.as_secs() < idle);
    assert!(WATCH_WINDOW.as_secs() + PING_INTERVAL.as_secs() < idle);
};

/// A user is their static Noise public key.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Wire)]
pub struct UserId(pub PublicKey);

impl fmt::Display for UserId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex(&self.0))
    }
}

impl fmt::Debug for UserId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "UserId({})", &hex(&self.0)[..8])
    }
}

/// One of the design system's identity colors, which a server gives each
/// member when it admits them and keeps while they stay. It holds only a
/// value below `Color::COUNT`: decoding refuses any other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Color(u8);

impl Color {
    pub const COUNT: u8 = 10;

    pub fn new(index: u8) -> Option<Self> {
        (index < Self::COUNT).then_some(Self(index))
    }

    pub fn index(self) -> u8 {
        self.0
    }

    /// The color some evenly spread bytes, such as a key or a hash, pick by
    /// themselves: four of them keep the remainder near even.
    pub fn of(bytes: &[u8; 32]) -> Self {
        let n = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        Self((n % u32::from(Self::COUNT)) as u8)
    }

    /// The color for a new member: the one the fewest `taken` hold, and of
    /// those the first from the one `id` picks by itself. So the first
    /// `COUNT` members all differ, and each keeps its own pick while free.
    pub fn assign(id: &UserId, taken: impl IntoIterator<Item = Color>) -> Self {
        let mut held = [0usize; Self::COUNT as usize];
        for c in taken {
            held[usize::from(c.0)] += 1;
        }
        let own = Self::of(&id.0).0;
        let after_own = |c: u8| (c + Self::COUNT - own) % Self::COUNT;
        let best = (0..Self::COUNT).min_by_key(|&c| (held[usize::from(c)], after_own(c)));
        Self(best.unwrap())
    }
}

impl TryFrom<u8> for Color {
    type Error = String;

    fn try_from(index: u8) -> Result<Self, String> {
        Self::new(index).ok_or_else(|| format!("color {index} is not below {}", Self::COUNT))
    }
}

impl From<Color> for u8 {
    fn from(c: Color) -> u8 {
        c.0
    }
}

impl Wire for Color {
    fn encode(&self, w: &mut Writer) -> Result<(), WireError> {
        self.0.encode(w)
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, WireError> {
        Self::new(u8::decode(r)?).ok_or(WireError::Bad("color off the palette"))
    }
    fn schema(s: &mut Schema) -> String {
        let kind = format!("u8 below {}", Self::COUNT);
        s.define("Color", std::any::type_name::<Self>(), &kind, |_| vec![])
    }
}

/// A channel's name on its server: given as the channel is made, kept
/// through renames and reorders, and never given again, even after the
/// channel is deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Wire)]
pub struct ChannelId(pub u32);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Wire)]
pub struct VoiceState {
    /// The server relays no voice from a muted user.
    pub muted: bool,
    /// The server relays no voice to a deafened user.
    pub deafened: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct User {
    pub id: UserId,
    pub name: String,
    /// Names this user's session in voice datagrams.
    pub voice: VoiceId,
    pub channel: ChannelId,
    pub state: VoiceState,
    pub avatar: Option<Hash>,
    pub admin: bool,
    pub color: Color,
    /// An admin muted the user: the server relays none of their voice,
    /// whatever their own state, until an admin lifts it.
    pub silenced: bool,
}

/// What every user online sees of the server itself, as admins set it.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct ServerInfo {
    /// The name an admin gave the server; `None` until one does.
    pub name: Option<String>,
    pub icon: Option<Hash>,
    /// In the order shown. A new session is in the first.
    pub channels: Vec<ChannelInfo>,
    /// Each relayed lane's bound, in `relay_bitrates`.
    pub relay_bitrate: u32,
    /// The most one relayed lane may take of what the server relays
    /// together: below `RELAY_BITRATES` when it relays none.
    pub relay_ceiling: u32,
    /// Anyone who connects becomes a member, without an invite.
    pub open: bool,
}

/// One channel, as the server serves it.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct ChannelInfo {
    pub id: ChannelId,
    pub name: String,
    pub icon: Option<Hash>,
    /// The server holds each session's voice to the budget of the channel
    /// it is in.
    pub quality: VoiceQuality,
}

impl ChannelInfo {
    /// A channel that no admin has changed.
    pub fn new(id: ChannelId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            icon: None,
            quality: VoiceQuality::default(),
        }
    }
}

impl Default for ServerInfo {
    fn default() -> Self {
        Self {
            name: None,
            icon: None,
            channels: Vec::new(),
            relay_bitrate: DEFAULT_RELAY_BITRATE,
            relay_ceiling: *RELAY_BITRATES.end(),
            open: false,
        }
    }
}

impl ServerInfo {
    /// The relay bitrates an admin may set: none when the server relays
    /// none.
    pub fn relay_bitrates(&self) -> RangeInclusive<u32> {
        relay_bitrates(self.relay_ceiling)
    }

    pub fn channel(&self, id: ChannelId) -> Option<&ChannelInfo> {
        self.channels.iter().find(|c| c.id == id)
    }

    /// Whether its channels and its bounds hold. No two channels share an
    /// id or a name.
    pub fn fits(&self) -> bool {
        let allowed = self.relay_bitrates();
        let channels = &self.channels;
        let distinct = channels.iter().enumerate().all(|(i, c)| {
            (channels[..i].iter()).all(|before| before.id != c.id && before.name != c.name)
        });
        self.name.as_deref().is_none_or(valid_name)
            && !channels.is_empty()
            && channels.len() <= MAX_KEPT_CHANNELS
            && channels.iter().all(|c| valid_name(&c.name))
            && distinct
            && self.relay_ceiling <= *RELAY_BITRATES.end()
            && RELAY_BITRATES.contains(&self.relay_bitrate)
            && (allowed.is_empty() || allowed.contains(&self.relay_bitrate))
    }
}

/// The relay bitrates an admin may set on a server whose relayed lanes take
/// at most `ceiling` each.
pub fn relay_bitrates(ceiling: u32) -> RangeInclusive<u32> {
    *RELAY_BITRATES.start()..=ceiling.min(*RELAY_BITRATES.end())
}

/// A member, online or not, as `Members` lists them to any member: it
/// holds nothing only an admin may see, such as an address or a ban.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct MemberInfo {
    pub id: UserId,
    /// The name of the member's last session.
    pub name: String,
    pub admin: bool,
    pub color: Color,
    /// When the member's last session started or ended, in milliseconds
    /// since the Unix epoch.
    pub seen: u64,
    /// As `User::silenced`: it lasts across their sessions.
    pub silenced: bool,
}

/// What a ban stops: an identity at admission, or new links from an
/// address. An IPv6 ban covers the address's /64, as one host may take any
/// address in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BanTarget {
    User(UserId),
    /// Only as `BanTarget::ip` makes it.
    Ip(IpAddr),
}

/// A peer may send any address in a target; it reads as the ban of it.
impl Wire for BanTarget {
    fn encode(&self, w: &mut Writer) -> Result<(), WireError> {
        match self {
            Self::User(id) => {
                w.variant(0);
                id.encode(w)
            }
            Self::Ip(ip) => {
                w.variant(1);
                ip.encode(w)
            }
        }
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, WireError> {
        Ok(match r.variant()? {
            0 => Self::User(UserId::decode(r)?),
            1 => Self::ip(IpAddr::decode(r)?),
            index => {
                return Err(WireError::UnknownVariant {
                    ty: "BanTarget",
                    index,
                });
            }
        })
    }
    fn schema(s: &mut Schema) -> String {
        s.define("BanTarget", std::any::type_name::<Self>(), "enum", |s| {
            vec![
                "0 User".into(),
                format!("  0: {}", UserId::schema(s)),
                "1 Ip".into(),
                format!("  0: {}", IpAddr::schema(s)),
            ]
        })
    }
}

impl BanTarget {
    /// The leading bits of an IPv6 address that a ban of it covers: one
    /// host often holds a whole /64.
    pub const V6_PREFIX: u32 = 64;

    /// The ban of the links from `ip`: an IPv4 address as it is, also one
    /// mapped into IPv6, and an IPv6 address's `V6_PREFIX` network.
    pub fn ip(ip: IpAddr) -> Self {
        Self::Ip(match ip.to_canonical() {
            IpAddr::V6(v6) => {
                let prefix = v6.to_bits() & (u128::MAX << (128 - Self::V6_PREFIX));
                IpAddr::V6(Ipv6Addr::from_bits(prefix))
            }
            v4 => v4,
        })
    }

    /// The addresses a ban of an address covers, as a person reads them:
    /// `192.0.2.7`, or `2001:db8::/64`. `None` for a ban of a member.
    pub fn network(self) -> Option<String> {
        match self {
            Self::User(_) => None,
            Self::Ip(ip @ IpAddr::V4(_)) => Some(ip.to_string()),
            Self::Ip(ip @ IpAddr::V6(_)) => Some(format!("{ip}/{}", Self::V6_PREFIX)),
        }
    }

    /// Whether the ban stops a link from `ip`.
    pub fn covers(self, ip: IpAddr) -> bool {
        self == Self::ip(ip)
    }
}

/// A ban, as `Bans` lists them.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct Ban {
    pub target: BanTarget,
    /// The name of the member it was for, when banned.
    pub name: String,
    /// When an admin made it, in milliseconds since the Unix epoch.
    pub at: u64,
}

/// An invite neither used up nor expired, as `Invites` lists them.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct InviteInfo {
    pub token: Token,
    /// The member who asked for it; `None` for the operator's.
    pub by: Option<UserId>,
    pub admin: bool,
    /// Milliseconds since the Unix epoch; `None` never expires.
    pub expires: Option<u64>,
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("the system random source works");
    bytes
}

/// A secret that lets its holder become a member, or an admin.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Wire)]
pub struct Token(pub [u8; 16]);

impl Token {
    pub fn generate() -> Self {
        Self(random_bytes())
    }
}

/// Shows no part of the secret, so a log never leaks it.
impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(..)")
    }
}

/// Names a chat message among its sender's. The sender's client draws it
/// when the user writes the message and sends it with each try, so the
/// server takes the message once and the client knows the server's copy
/// as its own, whichever link brings it. 48 random bits: two of a
/// sender's messages within a `History` share one by a chance of about
/// 1 in 10^12, and a full `History` still fits one message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Wire)]
pub struct SayId(pub [u8; 6]);

impl SayId {
    pub fn generate() -> Self {
        Self(random_bytes())
    }
}

/// A chat message as the server stamped it.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct Chat {
    /// Names the message on its server: given in the order the server
    /// took the messages. Never given twice, unless the server lost a
    /// message's write and its clock stepped back before it restarted.
    pub seq: u64,
    pub from: UserId,
    /// The `say_id` of the sender's `Say`.
    pub say_id: SayId,
    /// The sender's name and color when sent, for a sender no longer
    /// online.
    pub name: String,
    pub color: Color,
    /// Milliseconds since the Unix epoch, by the server's clock.
    pub at: u64,
    pub text: String,
    /// In the order of the text; `valid_mentions` holds.
    pub mentions: Vec<Mention>,
    pub image: Option<Picture>,
    pub file: Option<ChatFile>,
}

/// `@` and a member's name in a chat message's text, as the sender's
/// client named the member when it sent it. So a rename, a name two
/// members share, or a member offline changes neither who it names nor
/// which part of the text it marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Wire)]
pub struct Mention {
    pub user: UserId,
    /// The byte of the text that holds the `@`.
    pub start: u16,
    /// The byte after the name.
    pub end: u16,
}

impl Mention {
    /// The part of `text` it marks; `None` when it fits no part.
    pub fn span(self, text: &str) -> Option<&str> {
        text.get(usize::from(self.start)..usize::from(self.end))
    }
}

/// A channel's newest message, and the newest one a user has read there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Wire)]
pub struct ChannelRead {
    pub channel: ChannelId,
    /// The seq of the channel's newest message that the session's wire
    /// revision reads; 0 while it has none.
    pub last: u64,
    /// The seq of the newest message the user has read there, as a `Read`
    /// or a message of theirs there told; 0 for none.
    pub read: u64,
}

/// A chat message and the channel it is in.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct Posted {
    pub channel: ChannelId,
    pub chat: Chat,
}

/// This machine's clock in the unit of `Chat::at` and `MemberInfo::seen`;
/// 0 when it is set before 1970.
pub fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_millis() as u64)
}

/// The first message after the handshake, and only then: what the link
/// is for.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub enum Open {
    /// A user's session: presence, voice, chat and the requests below.
    /// `valid_name` must hold for `name`, or the server closes the link
    /// with `BadName`. The avatar counts only if the server has the blob
    /// and it fits `Purpose::Avatar`; the `Welcome` shows whether it
    /// did. A non-member needs a valid invite unless the server is
    /// open; an existing member only uses an admin invite.
    Session {
        name: String,
        avatar: Option<Hash>,
        invite: Option<Token>,
    },
    /// A link for blobs alone, which `BlobReq` and `BlobReply` carry, so
    /// that no upload holds back the session's messages. The server takes
    /// it only while the same user has a session, and ends it with the
    /// session.
    Blobs,
}

#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub enum ClientMsg {
    Ping,
    /// Asks to move to another channel. Each one gets a `Moved` of this
    /// user with no `by`: of the channel the user stays in when they are
    /// there already or the server lacks it.
    Move(ChannelId),
    /// Reports this user's own voice state.
    SetState(VoiceState),
    /// A chat message to this user's channel; `valid_say` must hold.
    /// The picture's blobs must be on the server and fit their purposes,
    /// and its sides must be the full one's; the file's blob must be on
    /// the server, of the file's size. Else the server answers `NotSaid`
    /// and says nothing: a blob may go between its `Stored` and the `Say`.
    /// When the server's write queue is full, it answers `SayBusy` without
    /// unpinning or forgetting blobs.
    /// `valid_mentions` must hold; the server keeps the mentions of
    /// members. A `Say` whose `say_id` is that of a message of this user
    /// among the channel's last `HISTORY` gets that message back as a
    /// `Chat` to this user alone, in place of a new one: a client sends a
    /// message again when its link dropped before the echo.
    Say {
        say_id: SayId,
        text: String,
        mentions: Vec<Mention>,
        image: Option<Picture>,
        file: Option<ChatFile>,
    },
    /// Changes this user's name; `valid_name` must hold, or the server
    /// closes the link with `BadName`.
    Rename(String),
    /// Asks for every member, online or not; the answer is `Members`.
    Members,
    /// Asks for an invite; the answer is `Invite`. `days` must be in
    /// `INVITE_DAYS`. Only an admin may ask for one that makes admins.
    Invite {
        days: u8,
        admin: bool,
    },
    /// Uses an invite in the session, as a login would: an admin invite
    /// still open makes this member an admin and is spent; any other
    /// changes nothing.
    Redeem(Token),
    // Only an admin may send the requests below; anyone else gets
    // `Denied(NotAdmin)`.
    /// Makes a member an admin, or no longer one.
    SetAdmin {
        id: UserId,
        admin: bool,
    },
    /// Removes a member, who must be invited again to come back.
    Remove(UserId),
    /// `valid_name` must hold.
    SetServerName(String),
    /// Starts this user's share in their channel, or changes it.
    ///
    /// A paused share sends no pictures and keeps its watchers, as a
    /// phone's camera does while its app is in the background.
    ///
    /// `encodes` holds the codecs the sharer sends in. Without H.264, as
    /// when held to one codec, it takes no watcher that decodes none of
    /// them.
    ///
    /// `id` names the share. The client makes a new one for each share
    /// it starts, and names it again as it shares again after its link
    /// dropped, so watchers know the share and keep it. A `Share` with
    /// another id or kind than the share that runs ends that one and
    /// starts a new one. One with the id of another user's share does
    /// nothing.
    Share {
        id: ShareId,
        kind: ShareKind,
        paused: bool,
        encodes: Codecs,
    },
    StopShare,
    /// Watches the share in this user's channel, in place of any other
    /// share. `decodes` holds H.264, and one of the codecs the sharer
    /// encodes.
    Watch {
        share: ShareId,
        decodes: Codecs,
    },
    Unwatch,
    /// Changes this user's avatar, as `Open::Session` gives it; one that
    /// does not count gets `Denied(NoImage)`. It spends the renames'
    /// budget.
    SetAvatar(Option<Hash>),
    /// An icon must fit `Purpose::Avatar`, or the server answers
    /// `Denied(NoImage)`.
    SetServerIcon(Option<Hash>),
    SetChannelIcon {
        channel: ChannelId,
        icon: Option<Hash>,
    },
    SetChannelQuality {
        channel: ChannelId,
        quality: VoiceQuality,
    },
    /// Must be in `ServerInfo::relay_bitrates`.
    SetRelayBitrate(u32),
    /// From the sharer of a lane on which no path opened: the server
    /// relays the lane and tells both ends `Relayed`, or tells the watcher
    /// `RelayFull` when one more lane at `ServerInfo::relay_bitrate` would
    /// take its relays past `--relay-mbps`.
    Relay(LaneId),
    /// From the sharer of a relayed lane that moved to a straight path:
    /// the server relays it no more.
    Unrelay(LaneId),
    /// Where this session's media sockets may be reached, at most
    /// `MAX_CANDIDATES`, in place of the ones it gave before: each
    /// socket's own address, and the address the server's answer to a
    /// probe named. A client sends this whenever the set changes. The
    /// server passes each address on to the other end of each lane as a
    /// `Candidate` of the `Reach` its range has, and drops one no peer can
    /// punch. More close the link.
    Candidates(Vec<SocketAddr>),
    /// Whether anyone who connects becomes a member.
    SetOpen(bool),
    /// Bans a member's identity and ends their membership; with `ip`, also
    /// new links from the address of their latest link since the server
    /// started. An admin bans neither themselves, their own address, nor
    /// the last admin. The answer is `Bans`.
    Ban {
        id: UserId,
        ip: bool,
    },
    /// The answer is `Bans`, also when no such ban was kept.
    Unban(BanTarget),
    /// Asks for every ban; the answer is `Bans`.
    Bans,
    /// Adds a channel after the others; `valid_name` must hold.
    CreateChannel(String),
    /// Deletes a channel and its chat. The people in it move to the
    /// first channel left, as an admin's `MoveUser` moves them.
    DeleteChannel(ChannelId),
    /// `valid_name` must hold.
    RenameChannel {
        channel: ChannelId,
        name: String,
    },
    /// Puts the channel before `before`, or after the others for `None`.
    PlaceChannel {
        channel: ChannelId,
        before: Option<ChannelId>,
    },
    /// Moves a user online to a channel, as their own `Move` would.
    MoveUser {
        id: UserId,
        channel: ChannelId,
    },
    /// Asks for the channel's messages before the one numbered `before`,
    /// in any channel; the answer is a `Page`.
    Page {
        channel: ChannelId,
        before: u64,
    },
    /// Mutes a member for everyone, or lifts it: the server relays none of
    /// their voice until an admin lifts it. Admins only.
    Silence {
        id: UserId,
        silenced: bool,
    },
    /// Ends the session of a user online, who stays a member and may come
    /// back. Admins only, and not of themselves.
    Kick(UserId),
    /// Asks for the invites still open: this user's own, and to an admin
    /// every one. The answer is `Invites`.
    Invites,
    /// Ends an invite still open: one of this user's own, or for an admin
    /// any. The answer is `Invites`, also when no such invite was open.
    Revoke(Token),
    /// This user has read the channel up to the message `seq`. The server
    /// keeps the newest it heard for each channel, at most the channel's
    /// newest message, and gives it to each later session of this user.
    Read {
        channel: ChannelId,
        seq: u64,
    },
    /// The user ends the session: they disconnect, remove the server or
    /// quit. The client sends nothing after it and waits for the server
    /// to close the link. A link that ends without it may come back, so
    /// the server keeps the user's share for them a while.
    Bye,
}

#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub enum ServerMsg {
    /// The answer to `Open::Session`: the users online, this one
    /// included, the channels and the server. `more` `Online` messages
    /// follow at once with the users it cannot hold, as `ServerMsg::welcome`
    /// splits them.
    Welcome {
        users: Vec<User>,
        server: ServerInfo,
        voice: VoiceSetup,
        more: u16,
    },
    Joined(User),
    Left(UserId),
    /// To everyone, the user moved included. `by` is the admin who moved
    /// them, and `None` for a user's own move, which only the user hears
    /// when it changes nothing.
    Moved {
        id: UserId,
        channel: ChannelId,
        by: Option<UserId>,
    },
    /// To everyone, the user included.
    State {
        id: UserId,
        state: VoiceState,
    },
    /// To everyone, the sender included: every member reads every
    /// channel. To the sender alone for a `Say` of a message the server
    /// has already.
    Chat {
        channel: ChannelId,
        chat: Chat,
    },
    /// To the sender of a `Say` whose blobs the server does not hold as it
    /// names them, in place of its `Chat`. The sender stores them again
    /// and says it again. It holds the `Say`'s `say_id`.
    NotSaid(SayId),
    /// The channel's last chat messages, oldest first, to a user who enters
    /// it: after the `Welcome` or the user's own `Moved`.
    History {
        channel: ChannelId,
        chats: Vec<Chat>,
    },
    Pong,
    /// The last message before the server closes the link.
    Closed(CloseReason),
    /// To everyone, the user included. Later messages carry the new name.
    Renamed {
        id: UserId,
        name: String,
    },
    /// To everyone: an admin made the user an admin, or no longer one.
    Admin {
        id: UserId,
        admin: bool,
    },
    /// To everyone remaining online: an admin removed the member.
    Removed(UserId),
    /// To everyone: what an admin changed.
    Server(ServerInfo),
    /// The answer to `Members`, in no set order.
    Members(Vec<MemberInfo>),
    /// The answer to `Invite`. `expires` is in milliseconds since the Unix
    /// epoch; `addr` is the server's public `--address` when configured.
    /// Each `Invite` gets one answer, this or `InviteDenied`, in the order
    /// asked.
    Invite {
        token: Token,
        expires: u64,
        addr: Option<String>,
    },
    /// The answer to an `Invite` that the server's state does not allow.
    InviteDenied(Denied),
    /// The answer to a request but `Invite` that the server's state does
    /// not allow. A client meets it in a race, such as an admin's rights
    /// revoked meanwhile, or where it cannot know, such as the members
    /// offline; so the link stays.
    Denied(Denied),
    /// To everyone, the sharer included: a share began. It ends when its
    /// sharer stops it, shares another kind, or leaves its channel or the
    /// server. A sharer whose link dropped starts it again with the same
    /// id.
    ShareStarted(ShareInfo),
    /// To everyone, the sharer included: the share paused or went on, or
    /// its watchers filled it or no longer do.
    ShareChanged {
        id: ShareId,
        paused: bool,
        full: bool,
    },
    /// To everyone, the sharer included.
    ShareEnded {
        id: ShareId,
        end: ShareEnd,
    },
    /// To both ends of a new lane: `peer` is at the candidates.
    Lane {
        lane: LaneSetup,
        peer: UserId,
        role: Role,
        candidates: Vec<Candidate>,
    },
    /// To the other end of each open lane of a session whose candidates
    /// changed: `lane`'s peer is now at these.
    Candidates {
        lane: LaneId,
        candidates: Vec<Candidate>,
    },
    /// To both ends; a lane closes when either end leaves the channel.
    LaneClosed(LaneId),
    /// The answer to a `Share` or a `Watch` the server did not carry out.
    ShareRefused(ShareRefusal),
    /// To everyone, the user included.
    Avatar {
        id: UserId,
        avatar: Option<Hash>,
    },
    /// To both ends: the server's UDP port relays the lane, at most
    /// `ServerInfo::relay_bitrate`. It passes on a datagram only from the address
    /// where it last got one that opens with that end's key, from the IP
    /// of that end's link, and only to the other end's such address.
    Relayed(LaneId),
    /// To the watcher: the server relays as many lanes as it may.
    RelayFull(LaneId),
    /// The answer to `Bans`, `Ban` and `Unban`, in no set order.
    Bans(Vec<Ban>),
    /// The answer to a `Page`, from the database: the last `PAGE` messages
    /// at most before `before`, oldest first. `start` says that they reach
    /// the channel's first message. It comes in its own time, between the
    /// other messages, as the disk answers.
    Page {
        channel: ChannelId,
        before: u64,
        chats: Vec<Chat>,
        start: bool,
    },
    /// The users online that the `Welcome` before it cannot hold.
    Online(Vec<User>),
    /// To everyone: an admin muted the member for everyone, or lifted it.
    Silenced {
        id: UserId,
        silenced: bool,
    },
    /// The answer to `Invites` and `Revoke`, in no set order.
    Invites(Vec<InviteInfo>),
    /// After the `History` of a login: each channel's newest message and
    /// the newest one this user has read there, in the order of the
    /// channels, and the messages after those that mention this user, at
    /// most `UNREAD_MENTIONS`, the newest, oldest first.
    Unread {
        channels: Vec<ChannelRead>,
        mentions: Vec<Posted>,
    },
    /// Every share that runs, in no set order, to a user who joins: after
    /// the `Welcome`, its `Online` messages, the `History` and the
    /// `Unread`. These ran before; `ShareStarted` tells of the shares that
    /// begin later.
    Shares(Vec<ShareInfo>),
    /// How many members are admins, online or not: after the `Shares` of
    /// a login, and to everyone as it changes. The last one may not stop
    /// being one.
    Admins(u16),
    /// To the sender of a `Say` the server could not queue for its database
    /// because writes are backed up, in place of its `Chat`. Any blobs the
    /// message names stay pinned; the sender retries without re-uploading
    /// them, or marks the message failed. It holds the `Say`'s `say_id`.
    SayBusy(SayId),
}

impl Chat {
    /// Whether a peer of wire revision `_rev` takes it: its file, if any,
    /// is within `MAX_FILE`, and its text is within `MAX_CHAT_CHARS`.
    pub fn readable_at(&self, _rev: u16) -> bool {
        (self.file.as_ref()).is_none_or(|f| f.size as usize <= crate::blob::MAX_FILE)
            && self.text.chars().count() <= MAX_CHAT_CHARS
    }
}

fn fits_at(msg: &ServerMsg, rev: u16) -> bool {
    wire::to_vec(msg, rev).is_ok_and(|bytes| bytes.len() <= MAX_MESSAGE)
}

fn trim_front_to_fit<T: Clone>(
    rev: u16,
    mut items: Vec<T>,
    min_len: usize,
    build: impl Fn(Vec<T>) -> ServerMsg,
) -> (Vec<T>, bool) {
    let mut trimmed = false;
    while items.len() > min_len && !fits_at(&build(items.clone()), rev) {
        items.remove(0);
        trimmed = true;
    }
    (items, trimmed)
}

impl ServerMsg {
    /// The message as a peer of wire revision `rev` reads it: without the
    /// chat messages it would refuse, `None` for a `Chat` it would, and
    /// trimmed from the front if long messages would overflow one frame.
    /// An older client drops its whole link on a message it refuses, and
    /// gets the same again once it is back. A message left out is missing
    /// there, as one sent while it was offline: no text stands in for it
    /// under its sender's name.
    pub fn readable_at(&self, rev: u16) -> Option<Cow<'_, ServerMsg>> {
        let keep = |chats: &[Chat]| -> Vec<Chat> {
            chats
                .iter()
                .filter(|c| c.readable_at(rev))
                .cloned()
                .collect()
        };
        let all = |chats: &[Chat]| chats.iter().all(|c| c.readable_at(rev));
        Some(match self {
            ServerMsg::Chat { chat, .. } if !chat.readable_at(rev) => return None,
            ServerMsg::History { channel, chats } if !all(chats) || !fits_at(self, rev) => {
                let (chats, _) = trim_front_to_fit(rev, keep(chats), 0, |c| ServerMsg::History {
                    channel: *channel,
                    chats: c,
                });
                Cow::Owned(ServerMsg::History {
                    channel: *channel,
                    chats,
                })
            }
            ServerMsg::Page {
                channel,
                before,
                chats,
                start,
            } if !all(chats) || !fits_at(self, rev) => {
                let (chats, truncated) =
                    trim_front_to_fit(rev, keep(chats), 0, |c| ServerMsg::Page {
                        channel: *channel,
                        before: *before,
                        chats: c,
                        start: *start,
                    });
                Cow::Owned(ServerMsg::Page {
                    channel: *channel,
                    before: *before,
                    chats,
                    start: *start && !truncated,
                })
            }
            ServerMsg::Unread { channels, mentions }
                if !mentions.iter().all(|p| p.chat.readable_at(rev)) || !fits_at(self, rev) =>
            {
                let kept: Vec<_> = (mentions.iter())
                    .filter(|p| p.chat.readable_at(rev))
                    .cloned()
                    .collect();
                let (mentions, _) = trim_front_to_fit(rev, kept, 0, |m| ServerMsg::Unread {
                    channels: channels.clone(),
                    mentions: m,
                });
                Cow::Owned(ServerMsg::Unread {
                    channels: channels.clone(),
                    mentions,
                })
            }
            _ => Cow::Borrowed(self),
        })
    }

    /// The `Welcome` of `users`, and the `Online` messages after it, each
    /// within one message at `rev`. Each holds as many users as fit, in
    /// order, so the first users go in the `Welcome`.
    pub fn welcome(
        users: Vec<User>,
        server: ServerInfo,
        voice: VoiceSetup,
        rev: u16,
    ) -> Vec<ServerMsg> {
        let size = |m: &ServerMsg| wire::to_vec(m, rev).map_or(usize::MAX, |b| b.len());
        // What a list's length and `more` may add to the empty messages.
        const SLACK: usize = 5 + 3;
        let empty = ServerMsg::Welcome {
            users: Vec::new(),
            server: server.clone(),
            voice: voice.clone(),
            more: 0,
        };
        let mut room = MAX_MESSAGE.saturating_sub(size(&empty) + SLACK);
        let online_room = MAX_MESSAGE - size(&ServerMsg::Online(Vec::new())) - SLACK;
        let mut lists = vec![Vec::new()];
        for user in users {
            let need = wire::to_vec(&user, rev).map_or(usize::MAX, |b| b.len());
            let last = lists.last().unwrap();
            // The Welcome may hold no user; an `Online` holds one at least.
            if need > room && (lists.len() == 1 || !last.is_empty()) {
                lists.push(Vec::new());
                room = online_room;
            }
            room = room.saturating_sub(need);
            lists.last_mut().unwrap().push(user);
        }
        let mut lists = lists.into_iter();
        let mut out = vec![ServerMsg::Welcome {
            users: lists.next().unwrap(),
            server,
            voice,
            more: lists.len() as u16,
        }];
        out.extend(lists.map(ServerMsg::Online));
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Wire)]
pub enum ShareKind {
    Screen,
    Window,
    Camera,
}

/// How a share ended, which tells its watchers whether to wait for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Wire)]
pub enum ShareEnd {
    /// For good: its sharer stopped it, shared another, moved, said
    /// `ClientMsg::Bye`, or was kicked, removed or banned.
    Stopped,
    /// With its sharer's link, which closed without a `Bye`, failed, timed
    /// out or was replaced by a new login. The sharer may be back soon and
    /// share it again under the same id; if they have not within
    /// `SHARE_GRACE`, a `Stopped` for it follows.
    Lost,
}

/// Names one share from its start to its end, across the sharer's
/// dropped links and the server's restarts. The sharer's client makes it
/// at random, so no other share takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Wire)]
pub struct ShareId(pub u64);

impl ShareId {
    pub fn generate() -> Self {
        Self(u64::from_le_bytes(random_bytes()))
    }
}

/// A share as the server holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Wire)]
pub struct ShareInfo {
    pub id: ShareId,
    pub user: UserId,
    /// Where it runs, which never changes: a move ends it.
    pub channel: ChannelId,
    pub kind: ShareKind,
    /// Milliseconds since the Unix epoch, by the server's clock.
    pub started: u64,
    pub paused: bool,
    /// It has `MAX_WATCHERS` watchers, so the server refuses another.
    pub full: bool,
}

/// A refused `Watch` names the share it asked for, so a client that has
/// asked for another since can tell the refusal is not for that one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Wire)]
pub enum ShareRefusal {
    /// The channel has `MAX_SHARES` shares.
    TooManyShares,
    /// The share has `MAX_WATCHERS` watchers.
    TooManyWatchers(ShareId),
    /// No such share runs in this user's channel, or it is this user's.
    NotSharing(ShareId),
    /// The watcher decodes no H.264, which every sharer can send.
    CannotDecode(ShareId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Wire)]
pub enum Denied {
    NotAdmin,
    /// The request would leave the server without an admin.
    LastAdmin,
    /// The user named is not a member.
    NotMember,
    /// The admins' admin invites still open fill `MAX_ADMIN_INVITES` but
    /// the operator's place.
    TooManyInvites,
    /// The server has no such blob, or it does not fit its purpose.
    NoImage,
    /// The lanes the server relays now would take more than `--relay-mbps`
    /// at the higher relay bitrate.
    RelayBusy,
    /// An admin may not ban or kick themselves, nor ban their own address.
    Yourself,
    /// The server has seen no link of the member since it started, so it
    /// knows no address to ban.
    NoAddress,
    /// The server keeps `MAX_BANS` bans.
    TooManyBans,
    /// The server has no such channel, as when an admin deleted it.
    NoChannel,
    /// The server keeps at least one channel.
    LastChannel,
    /// The server has `MAX_CHANNELS` channels or more.
    TooManyChannels,
    /// Another channel has the name.
    ChannelTaken,
    /// The user is not online.
    NotOnline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Wire)]
pub enum CloseReason {
    /// The same identity logged in on another link.
    Replaced,
    BadName,
    /// `MAX_ONLINE` users are online, or the user would be member
    /// `MAX_MEMBERS + 1`.
    Full,
    /// The link fell too far behind the messages for it.
    TooSlow,
    /// The client sent a message out of place or out of bounds.
    BadMessage,
    /// The user is not a member, and brought no invite.
    NotMember,
    /// The invite the user brought is used up, expired, or unknown.
    BadInvite,
    /// An admin removed the user.
    Removed,
    /// An admin banned the user, or the address the link comes from.
    Banned,
    /// An admin ended the session; the user is still a member.
    Kicked,
}

/// A name shows as one line of text. Some character in it is a visible
/// letter, number, punctuation mark or symbol. Its only white space is the
/// space, and not at either end, so it cannot break a line. It has no
/// control characters, and no format characters such as zero-width spaces
/// or bidi overrides, which hide text or turn it around. The joiners are
/// the exception, as emoji sequences and Persian and Indic words need them;
/// a name may not start or end with one.
pub fn valid_name(name: &str) -> bool {
    use GeneralCategoryGroup::{Letter, Number, Punctuation, Symbol};
    const JOINERS: [char; 2] = ['\u{200C}', '\u{200D}'];
    /// Letters and symbols that show as blank space.
    const FILLERS: [char; 5] = ['\u{115F}', '\u{1160}', '\u{3164}', '\u{FFA0}', '\u{2800}'];
    let chars = name.chars().count();
    let visible = |c: char| {
        matches!(
            c.general_category_group(),
            Letter | Number | Punctuation | Symbol
        ) && !FILLERS.contains(&c)
    };
    let hidden = |c: char| {
        c.is_control()
            || (c.is_whitespace() && c != ' ')
            || (c.general_category() == GeneralCategory::Format && !JOINERS.contains(&c))
    };
    (1..=MAX_NAME_CHARS).contains(&chars)
        && name.trim_matches([' ', JOINERS[0], JOINERS[1]]) == name
        && name.chars().any(visible)
        && !name.chars().any(hidden)
}

/// Line breaks are the only control characters allowed, and one character
/// must be other than white space.
pub fn valid_chat_within(text: &str, max: usize) -> bool {
    text.chars().count() <= max
        && text.chars().any(|c| !c.is_whitespace())
        && !text.chars().any(|c| c.is_control() && c != '\n')
}

/// Line breaks are the only control characters allowed, and one character
/// must be other than white space.
pub fn valid_chat(text: &str) -> bool {
    valid_chat_within(text, MAX_CHAT_CHARS)
}

/// A message holds a picture or a file at most, and a valid one within `_rev`'s
/// bounds. With one it may have no text; else `valid_chat_within` holds.
pub fn valid_say_at(text: &str, picture: bool, file: Option<&ChatFile>, _rev: u16) -> bool {
    let attached = picture || file.is_some();
    !(picture && file.is_some())
        && file.is_none_or(|f| f.valid() && f.size as usize <= crate::blob::MAX_FILE)
        && ((attached && text.is_empty()) || valid_chat_within(text, MAX_CHAT_CHARS))
}

/// A message holds a picture or a file at most, and a valid one. With one
/// it may have no text; else `valid_chat` holds.
pub fn valid_say(text: &str, picture: bool, file: Option<&ChatFile>) -> bool {
    valid_say_at(text, picture, file, crate::WIRE_REV)
}

/// At most `MAX_MENTIONS` mentions, in the order of `text`: each spans an
/// `@` and the name after it, and starts after the one before it ends,
/// or spans the same part, as a name two members share names both.
pub fn valid_mentions(text: &str, mentions: &[Mention]) -> bool {
    let mut after = 0;
    let mut last: Option<(u16, u16)> = None;
    mentions.len() <= MAX_MENTIONS
        && mentions.iter().all(|m| {
            let span = (m.start, m.end);
            let placed = last == Some(span) || m.start >= after;
            (after, last) = (m.end, Some(span));
            placed
                && m.start < m.end
                && m.span(text)
                    .is_some_and(|s| s.len() > 1 && s.starts_with('@'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::fits;
    use crate::rev::{MIN_PEER_REV, WIRE_REV};

    #[test]
    fn names() {
        assert!(valid_name("Ann"));
        assert!(valid_name(&"名".repeat(MAX_NAME_CHARS)));
        assert!(!valid_name(""));
        assert!(valid_name("Ann Lee"));
        assert!(valid_name("1"));
        assert!(valid_name("!"));
        assert!(valid_name("\u{1F600}"));
        assert!(!valid_name(" Ann"));
        assert!(!valid_name("Ann "));
        assert!(!valid_name("A\nnn"));
        assert!(!valid_name(&"a".repeat(MAX_NAME_CHARS + 1)));
        for hidden in [
            "\u{200B}",
            "An\u{200B}n",
            "\u{FEFF}Ann",
            "\u{202E}nnA",
            "A\u{2066}nn",
            "Ann\u{E0041}",
            "\u{200D}",
            "Ann\u{200C}",
            "\u{200D}Ann",
            "A\u{2028}B",
            "A\u{2029}B",
            "A\u{A0}B",
            "A\u{3000}B",
            "\u{34F}",
            "\u{FE0F}",
            "\u{3164}",
            "\u{FFA0}",
            "\u{115F}",
            "\u{1160}",
            "\u{2800}",
        ] {
            assert!(!valid_name(hidden), "{hidden:?}");
        }
        assert!(valid_name("\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}"));
        assert!(valid_name(
            "\u{645}\u{6CC}\u{200C}\u{62E}\u{648}\u{627}\u{647}\u{645}"
        ));
    }

    #[test]
    fn chats() {
        assert!(valid_chat("hi"));
        assert!(valid_chat(" two\nlines "));
        assert!(valid_chat(&"名".repeat(MAX_CHAT_CHARS)));
        assert!(!valid_chat(""));
        assert!(!valid_chat(" \n "));
        assert!(!valid_chat("a\tb"));
        assert!(!valid_chat("a\rb"));
        assert!(!valid_chat(&"a".repeat(MAX_CHAT_CHARS + 1)));
        assert!(valid_say("", true, None));
        assert!(!valid_say("", false, None));
        assert!(!valid_say(" ", true, None));
        assert!(valid_say("hi", true, None));
        let file = |size| ChatFile {
            hash: Hash([1; 32]),
            name: "a.zip".into(),
            size,
        };
        assert!(valid_say("", false, Some(&file(1))));
        assert!(valid_say("hi", false, Some(&file(1))));
        assert!(!valid_say("", false, Some(&file(0))), "an empty file");
        assert!(!valid_say("", true, Some(&file(1))), "a picture and a file");
    }

    #[test]
    fn mentions_span_an_at_and_a_name_in_order() {
        let at = |user: u8, start, end| Mention {
            user: UserId([user; 32]),
            start,
            end,
        };
        let text = "hi @Ann and @林";
        assert!(valid_mentions(text, &[]));
        assert!(valid_mentions(text, &[at(1, 3, 7), at(2, 12, 16)]));
        assert!(
            valid_mentions(text, &[at(1, 3, 7), at(2, 3, 7)]),
            "a name two members share"
        );
        assert!(
            !valid_mentions(text, &[at(2, 12, 16), at(1, 3, 7)]),
            "out of order"
        );
        assert!(
            !valid_mentions(text, &[at(1, 3, 7), at(2, 5, 9)]),
            "overlapping"
        );
        assert!(!valid_mentions(text, &[at(1, 2, 7)]), "no @ first");
        assert!(!valid_mentions(text, &[at(1, 3, 4)]), "an @ alone");
        assert!(!valid_mentions(text, &[at(1, 12, 14)]), "inside a letter");
        assert!(!valid_mentions(text, &[at(1, 12, 99)]), "past the end");
        let many = vec![at(1, 3, 7); MAX_MENTIONS + 1];
        assert!(!valid_mentions(text, &many));
    }

    #[test]
    fn keys_pick_every_color() {
        let picked: std::collections::HashSet<_> = (0..=255).map(|n| Color::of(&[n; 32])).collect();
        assert_eq!(picked.len(), usize::from(Color::COUNT));
    }

    /// Ten members whose keys all pick the same color still get ten
    /// different ones. Past ten, a member gets the color fewest hold,
    /// their own pick among equals.
    #[test]
    fn new_members_take_the_colors_fewest_hold() {
        let alike = |n: u8| {
            let mut key = [0u8; 32];
            key[4] = n;
            UserId(key)
        };
        let own = Color::of(&alike(0).0);
        let next = |c: Color, by: u8| Color((c.0 + by) % Color::COUNT);
        let mut taken = Vec::new();
        for n in 0..Color::COUNT {
            taken.push(Color::assign(&alike(n), taken.clone()));
        }
        let expected: Vec<_> = (0..Color::COUNT).map(|by| next(own, by)).collect();
        assert_eq!(
            taken, expected,
            "each the next free one from their own pick"
        );
        assert_eq!(Color::assign(&alike(10), taken.clone()), own, "a tie");
        taken.push(own);
        assert_eq!(Color::assign(&alike(11), taken.clone()), next(own, 1));
        taken.retain(|c| *c != next(own, 5));
        assert_eq!(Color::assign(&alike(12), taken), next(own, 5), "freed");
    }

    /// Each user online shares one source at most.
    #[test]
    fn every_share_of_a_full_server_fits_one_message() {
        let share = ShareInfo {
            id: ShareId(u64::MAX),
            user: UserId([0xff; 32]),
            channel: ChannelId(u32::MAX),
            kind: ShareKind::Camera,
            started: u64::MAX,
            paused: true,
            full: true,
        };
        assert!(fits(&ServerMsg::Shares(vec![share; MAX_ONLINE])));
    }

    #[test]
    fn a_full_history_and_a_full_page_fit_one_message() {
        let worst_chat = |seq: u64, chars: usize, size: usize| Chat {
            seq,
            from: UserId([0xff; 32]),
            say_id: SayId([0xff; 6]),
            name: "\u{1F600}".repeat(MAX_NAME_CHARS),
            color: Color(Color::COUNT - 1),
            at: u64::MAX,
            // Each mention takes an `@` and a letter of the text.
            text: "\u{1F600}".repeat(chars - 2 * MAX_MENTIONS),
            mentions: vec![
                Mention {
                    user: UserId([0xff; 32]),
                    start: u16::MAX,
                    end: u16::MAX,
                };
                MAX_MENTIONS
            ],
            image: None,
            // A file's name is longer than a picture.
            file: Some(ChatFile {
                hash: Hash([0xaa; 32]),
                name: "a".repeat(crate::blob::MAX_FILE_NAME),
                size: size as u32,
            }),
        };
        assert!(fits(&ServerMsg::Chat {
            channel: ChannelId(u32::MAX),
            chat: worst_chat(1, MAX_CHAT_CHARS, usize::from(u16::MAX) * 100),
        }));
        let old_chat = worst_chat(1, 500, 8 * 1024 * 1024);
        let read = ChannelRead {
            channel: ChannelId(u32::MAX),
            last: u64::MAX,
            read: u64::MAX,
        };
        assert!(fits(&ServerMsg::History {
            channel: ChannelId(u32::MAX),
            chats: vec![old_chat.clone(); HISTORY],
        }));
        assert!(fits(&ServerMsg::Page {
            channel: ChannelId(u32::MAX),
            before: u64::MAX,
            chats: vec![old_chat.clone(); PAGE],
            start: true,
        }));
        assert!(fits(&ServerMsg::Unread {
            channels: vec![read; MAX_KEPT_CHANNELS],
            mentions: vec![
                Posted {
                    channel: ChannelId(u32::MAX),
                    chat: old_chat,
                };
                UNREAD_MENTIONS
            ],
        }));

        let long_chats: Vec<_> = (1..=HISTORY as u64)
            .map(|seq| worst_chat(seq, MAX_CHAT_CHARS, crate::blob::MAX_FILE))
            .collect();
        let history = ServerMsg::History {
            channel: ChannelId(u32::MAX),
            chats: long_chats.clone(),
        };
        let packed = history.readable_at(WIRE_REV).unwrap().into_owned();
        assert!(wire::to_vec(&packed, WIRE_REV).unwrap().len() <= crate::link::MAX_MESSAGE);
        let ServerMsg::History { chats, .. } = packed else {
            panic!("not History");
        };
        assert!(!chats.is_empty() && chats.len() < HISTORY);
        assert_eq!(
            chats.last().unwrap().seq,
            HISTORY as u64,
            "newest chats stay"
        );

        let page = ServerMsg::Page {
            channel: ChannelId(u32::MAX),
            before: u64::MAX,
            chats: long_chats.clone(),
            start: true,
        };
        let packed = page.readable_at(WIRE_REV).unwrap().into_owned();
        assert!(wire::to_vec(&packed, WIRE_REV).unwrap().len() <= crate::link::MAX_MESSAGE);
        let ServerMsg::Page { chats, start, .. } = packed else {
            panic!("not Page");
        };
        assert!(!chats.is_empty() && chats.len() < PAGE);
        assert!(!start, "truncated page leaves more to load");

        let unread = ServerMsg::Unread {
            channels: vec![read; MAX_KEPT_CHANNELS],
            mentions: long_chats
                .into_iter()
                .take(UNREAD_MENTIONS)
                .map(|chat| Posted {
                    channel: ChannelId(u32::MAX),
                    chat,
                })
                .collect(),
        };
        let packed = unread.readable_at(WIRE_REV).unwrap().into_owned();
        assert!(wire::to_vec(&packed, WIRE_REV).unwrap().len() <= crate::link::MAX_MESSAGE);
        let ServerMsg::Unread { mentions, .. } = packed else {
            panic!("not Unread");
        };
        assert!(!mentions.is_empty() && mentions.len() < UNREAD_MENTIONS);
    }

    /// The worst case: every user online with the longest name, and
    /// `MAX_KEPT_CHANNELS` channels of the longest name, as a database from
    /// before channels had ids may keep. The Welcome splits, each message
    /// fits, and every user arrives in order.
    #[test]
    fn a_full_online_list_and_channel_list_split_into_messages_that_fit() {
        let longest = "\u{1F600}".repeat(MAX_NAME_CHARS);
        let user = |n: u32| User {
            id: UserId([0xff; 32]),
            name: longest.clone(),
            voice: VoiceId(u32::MAX - n),
            channel: ChannelId(u32::MAX),
            state: VoiceState {
                muted: true,
                deafened: true,
            },
            avatar: Some(Hash([0xee; 32])),
            admin: true,
            color: Color(Color::COUNT - 1),
            silenced: true,
        };
        let voice = VoiceSetup::generate(VoiceId(u32::MAX));
        let server = |channels| ServerInfo {
            name: Some(longest.clone()),
            icon: Some(Hash([0xdd; 32])),
            channels: vec![
                ChannelInfo {
                    id: ChannelId(u32::MAX),
                    name: longest.clone(),
                    icon: Some(Hash([0xcc; 32])),
                    quality: VoiceQuality::Highest,
                };
                channels
            ],
            relay_bitrate: u32::MAX,
            relay_ceiling: u32::MAX,
            open: true,
        };
        let users: Vec<User> = (0..MAX_ONLINE as u32).map(user).collect();
        for channels in [1, MAX_CHANNELS, MAX_KEPT_CHANNELS] {
            for rev in MIN_PEER_REV..=WIRE_REV {
                let msgs = ServerMsg::welcome(users.clone(), server(channels), voice.clone(), rev);
                assert!(msgs.iter().all(fits), "{channels} channels");
                assert!(msgs.len() <= WELCOME_PARTS);
                let ServerMsg::Welcome {
                    users: first, more, ..
                } = &msgs[0]
                else {
                    panic!("no Welcome first")
                };
                assert_eq!(usize::from(*more), msgs.len() - 1);
                let mut all = first.clone();
                for msg in &msgs[1..] {
                    let ServerMsg::Online(more) = msg else {
                        panic!("{msg:?}")
                    };
                    assert!(!more.is_empty());
                    all.extend(more.iter().cloned());
                }
                assert_eq!(all, users, "{channels} channels");
                if channels == MAX_KEPT_CHANNELS {
                    assert!(msgs.len() > 1, "a split at the worst case");
                }
            }
        }
        let few = ServerMsg::welcome(users[..3].to_vec(), server(1), voice, WIRE_REV);
        assert!(
            matches!(&few[..], [ServerMsg::Welcome { more: 0, users, .. }] if users.len() == 3)
        );
    }

    /// A channel list holds up to `MAX_KEPT_CHANNELS` channels, and no
    /// more.
    #[test]
    fn a_channel_list_past_the_cap_does_not_fit() {
        let info = |n: u32| ServerInfo {
            channels: (1..=n)
                .map(|i| ChannelInfo::new(ChannelId(i), i.to_string()))
                .collect(),
            ..ServerInfo::default()
        };
        assert!(info(MAX_KEPT_CHANNELS as u32).fits());
        assert!(!info(MAX_KEPT_CHANNELS as u32 + 1).fits());
    }

    #[test]
    fn a_full_invite_list_fits_one_message() {
        let invite = InviteInfo {
            token: Token([0xff; 16]),
            by: Some(UserId([0xff; 32])),
            admin: true,
            expires: Some(u64::MAX),
        };
        assert!(fits(&ServerMsg::Invites(vec![invite; MAX_INVITES])));
    }

    #[test]
    fn a_full_member_list_fits_one_message() {
        let member = MemberInfo {
            id: UserId([0xff; 32]),
            name: "\u{1F600}".repeat(MAX_NAME_CHARS),
            admin: true,
            color: Color(Color::COUNT - 1),
            seen: u64::MAX,
            silenced: true,
        };
        let members = ServerMsg::Members(vec![member; MAX_MEMBERS]);
        assert!(fits(&members));
    }

    #[test]
    fn a_full_ban_list_fits_one_message() {
        let ban = Ban {
            target: BanTarget::User(UserId([0xff; 32])),
            name: "\u{1F600}".repeat(MAX_NAME_CHARS),
            at: u64::MAX,
        };
        let bans = ServerMsg::Bans(vec![ban; MAX_BANS]);
        assert!(fits(&bans));
    }

    #[test]
    fn an_ip_ban_covers_one_ipv4_address_and_an_ipv6_64() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let v4 = BanTarget::ip(ip("203.0.113.7"));
        assert!(v4.covers(ip("203.0.113.7")));
        assert!(v4.covers(ip("::ffff:203.0.113.7")), "mapped into IPv6");
        assert!(!v4.covers(ip("203.0.113.8")));
        let v6 = BanTarget::ip(ip("2001:db8:1:2:aaaa::1"));
        assert_eq!(v6, BanTarget::Ip(ip("2001:db8:1:2::")));
        assert!(v6.covers(ip("2001:db8:1:2:ffff:ffff:ffff:ffff")));
        assert!(!v6.covers(ip("2001:db8:1:3::1")));
        // The ban names what it covers.
        assert_eq!(v4.network().as_deref(), Some("203.0.113.7"));
        assert_eq!(v6.network().as_deref(), Some("2001:db8:1:2::/64"));
        assert_eq!(BanTarget::User(UserId([1; 32])).network(), None);
    }
}
