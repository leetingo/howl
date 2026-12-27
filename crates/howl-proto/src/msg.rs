use std::borrow::Cow;
use std::cmp::Reverse;
use std::fmt;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::ops::RangeInclusive;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use unicode_properties::{GeneralCategory, GeneralCategoryGroup, UnicodeGeneralCategory};

use crate::blob::{ChatFile, Hash, MAX_FILE, Picture, Sticker};
use crate::key::{PublicKey, hex};
use crate::lane::{
    Candidate, Codecs, DEFAULT_RELAY_BITRATE, LaneHello, LaneId, LaneSetup, RELAY_BITRATES, Role,
};
use crate::link::MAX_MESSAGE;
use crate::rev::gate;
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
/// whole online list, with the longest names, notes and games, fits four
/// `Online`s. A test checks it does.
pub const WELCOME_PARTS: usize = 5;
/// The most channels an admin may create or the flags may name.
pub const MAX_CHANNELS: usize = 64;
/// The longest channel list a client takes; it refuses a longer one. A
/// list this long fits in the `Welcome`; a test checks it does.
pub const MAX_KEPT_CHANNELS: usize = 256;
/// The most characters one chat message holds.
pub const MAX_CHAT_CHARS: usize = 2_000;
/// The most mentions one chat message holds.
pub const MAX_MENTIONS: usize = 8;
/// The most messages that mention a user one `ServerMsg::Unread` holds.
pub const UNREAD_MENTIONS: usize = 16;
/// The most messages that mention a user a login hears of: the newest
/// ones they have not read. A client keeps as many.
pub const KEPT_MENTIONS: usize = 100;
/// The most `Unread` messages `ServerMsg::unread` gives for
/// `KEPT_MENTIONS` mentions. A test checks it does.
pub const UNREAD_PARTS: usize = 17;
/// The first revision whose login hears of every mention up to
/// `KEPT_MENTIONS`, in as many `Unread` messages as they need.
const UNREAD_SPLIT: u16 = gate(2);
/// The most chat messages a user gets on entering a channel: the channel's
/// last ones, as many as fit one `History`.
pub const HISTORY: usize = 24;
/// The most chat messages one `Page` holds, so it fits one message as a
/// `History` does.
pub const PAGE: usize = HISTORY;
/// The most presence lines one `History` or `Page` holds among its
/// messages. A voice channel makes many more of them than messages, and
/// each is small: with as few as the messages, they would crowd the
/// messages out.
pub const PRESENCE_LINES: usize = 4 * HISTORY;
/// A server answers at most `PAGE_BURST` pages of one link in any
/// `PAGE_WINDOW`, as each one costs a read of the disk and up to about
/// 64 KB. A client that scrolls back fast asks for about 4 pages a second,
/// 96 messages. A page beyond that waits, and holds back only later pages.
pub const PAGE_BURST: usize = 8;
pub const PAGE_WINDOW: Duration = Duration::from_secs(2);
/// A server reads at most `RATE_BURST` messages from one link in any
/// `RATE_WINDOW` and leaves the rest waiting, so that no client can make it
/// flood the others with broadcasts.
pub const RATE_BURST: usize = 20;
pub const RATE_WINDOW: Duration = Duration::from_secs(1);
/// A server also takes one link's moves from a budget that holds
/// `MOVE_BURST` and refills one in each `MOVE_REFILL`, as each move costs a
/// `History` of up to about 64 KB. A move to the user's own channel does not
/// count. A move beyond that waits until the budget has refilled one, and so
/// does a later request that moves the user, as an admin's `MoveUser` of
/// themselves, or acts in the user's channel: a `Say` that names none, a
/// `Share`, a `Watch`, or a `SetState` back into voice. A newer move replaces
/// the one that waits, unless such a request waits behind it. No other
/// request waits for a move. The budgets below refill the same way.
pub const MOVE_BURST: usize = 20;
pub const MOVE_REFILL: Duration = Duration::from_millis(500);
/// The budget of one link's renames and avatars, as each one goes to every
/// user online. One beyond it waits, and holds back only later renames and
/// avatars. A rename to the user's own name does not count.
pub const RENAME_BURST: usize = 10;
pub const RENAME_REFILL: Duration = Duration::from_secs(1);
/// The budget of one link's availability changes, as each one goes to every
/// user online. One beyond it waits, and only the newest one, and holds back
/// no other request.
pub const STATUS_BURST: usize = 10;
pub const STATUS_REFILL: Duration = Duration::from_secs(1);
/// The budget of one link's `SetPlaying`s, which waits and drops as the
/// availability's does, and holds back no other request.
pub const PLAYING_BURST: usize = 10;
pub const PLAYING_REFILL: Duration = Duration::from_secs(1);
/// The budget of one link's requests about the server itself (`Members`,
/// `Invite`, and the admin requests): each one costs a write, a broadcast,
/// or a member list of up to about 45 KB. One beyond it waits, and holds
/// back only later ones about the server.
pub const MANAGE_BURST: usize = 40;
pub const MANAGE_REFILL: Duration = Duration::from_millis(250);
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
/// The budget of one link's watches, which refills as the moves' does, as
/// each one can make a sharer restart its capture and encoder. A watch
/// beyond it waits, and holds back only later watches and unwatches. A watch
/// of the share the link last asked to watch, with no unwatch between them,
/// does not count. Unwatches never count, so stopping or an unreachable
/// watch's cleanup does not spend the user's budget.
pub const WATCH_BURST: usize = 15;
pub const WATCH_REFILL: Duration = Duration::from_secs(1);
/// The budget of one link's stills. A client sends at most one a minute of
/// what its share shows; another source may give one at once. One beyond
/// the budget is dropped, not kept waiting: the next one replaces it.
pub const STILL_BURST: usize = 10;
pub const STILL_REFILL: Duration = Duration::from_secs(5);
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

/// The first revision with extensions: `Open::Extension`, the bot mark on
/// `User` and `Chat`, and the requests that manage extensions. A client
/// hides them from an older server.
pub const EXTENSIONS_REV: u16 = gate(3);
/// The first revision with bot commands: `about` and `commands` of
/// `Wants` and `ExtensionInfo`, `CHAT_COMMANDS`, and `Invoke` on `Say`
/// and `Chat`.
pub const COMMANDS_REV: u16 = gate(4);
/// The first revision with presence events: `Presence` lines in a
/// channel's `History`, `Page` and news, `ChannelRead::tail`, the channel
/// a login asks for, `PRESENCE_READ`, and the presence fields and `Voice`
/// of `ExtEvent`.
pub const PRESENCE_REV: u16 = gate(5);
/// The first revision with a share's still: `ClientMsg::Still` and
/// `ServerMsg::Still`.
pub const STILL_REV: u16 = gate(7);
/// The first revision with the game a user plays: `User::playing`,
/// `ClientMsg::SetPlaying` and `ServerMsg::Playing`.
pub const PLAYING_REV: u16 = gate(6);
/// The first revision with recalls and replies: `Chat::reply` and
/// `Chat::recalled`, the reply of a `Say`, `ClientMsg::Recall`,
/// `ServerMsg::Recalled` and the recall a login names.
pub const RECALL_REV: u16 = gate(8);
/// The first revision with stickers: `Chat::sticker`, the sticker of a
/// `Say`, `ServerMsg::Stickers`, `ClientMsg::AddSticker` and
/// `ClientMsg::RemoveSticker`.
pub const STICKERS_REV: u16 = gate(8);
/// The first revision with `ServerMsg::Redeemed`.
pub const REDEEMED_REV: u16 = gate(9);
/// The first revision with the pictures of the game a user plays:
/// `Game::icon` and `Game::wide`.
pub const GAME_ART_REV: u16 = gate(10);
/// The most stickers a server's set holds, and one user's own. The whole
/// set fits one `Stickers`; a test checks it does.
pub const MAX_STICKERS: usize = 200;
/// The most characters of a message's text, and of its file's name, that
/// an `Excerpt` shows.
pub const EXCERPT_CHARS: usize = 64;
/// The most recalls one login hears of: the newest ones. A client away for
/// longer drops the lines it holds, and reads them again.
pub const KEPT_RECALLS: usize = 512;
/// The most characters each name of a `Game` holds.
pub const MAX_GAME_NAME_CHARS: usize = 64;
/// The bounds of what a bot says it does, as `check_commands` holds them.
pub const MAX_ABOUT_CHARS: usize = 60;
pub const MAX_COMMANDS: usize = 16;
pub const MAX_COMMAND_NAME: usize = 24;
pub const MAX_ARGS_CHARS: usize = 32;
pub const MAX_COMMAND_ABOUT_CHARS: usize = 30;
/// So `MAX_EXTENSIONS` bots of the longest names and commands fit one
/// `Extensions`; a test checks they do.
pub const MAX_COMMANDS_BYTES: usize = 3072;
/// The extensions a server keeps. They do not count toward `MAX_MEMBERS`;
/// one online counts toward `MAX_ONLINE`. The whole list fits in one
/// `Extensions`; a test checks it does.
pub const MAX_EXTENSIONS: usize = 16;
/// How long an extension link stays open. It lets one extension register
/// and is then used up.
pub const EXTENSION_LINK_TIME: Duration = Duration::from_secs(24 * 60 * 60);
/// A server lets one extension's key link at most `EXTENSION_LOGINS` times
/// in any `EXTENSION_LOGIN_WINDOW`, and closes a link beyond that with
/// `TooOften`. Each link that comes or goes tells every member, and the
/// pace of reads stays with the key, not the link.
pub const EXTENSION_LOGINS: usize = 20;
pub const EXTENSION_LOGIN_WINDOW: Duration = Duration::from_secs(60);
/// A server remembers the `say_id` of each extension's last `KEPT_SAYS`
/// messages while it runs, apart from the chat. A `Say` sent again with
/// one of them, as on a new link after the last one dropped its answer,
/// gets the first message's `Done` and stores nothing.
pub const KEPT_SAYS: usize = 256;

// A link with as many requests waiting as a server holds is read no more
// until one goes, so the client can hear no Pong for a refill, or the pages'
// window, and a ping interval, and must not time out.
const _: () = {
    let left = IDLE_TIMEOUT.as_millis() - PING_INTERVAL.as_millis();
    assert!(MOVE_REFILL.as_millis() < left);
    assert!(RENAME_REFILL.as_millis() < left);
    assert!(PAGE_WINDOW.as_millis() < left);
    assert!(MANAGE_REFILL.as_millis() < left);
    assert!(WATCH_REFILL.as_millis() < left);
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
    /// The user is out of voice: online and in their channel, but the
    /// server relays no voice from or to them, and they hold no share and
    /// watch none. `muted` and `deafened` keep what the user chose for
    /// when they come back.
    #[wire(since = 3)]
    pub off: bool,
}

impl VoiceState {
    /// The state as a peer of wire revision `rev` reads it. One before 3
    /// knows no `off`, so a user out of voice shows to it as muted and
    /// deafened: they neither talk nor hear.
    fn at(self, rev: u16) -> Self {
        if rev < 3 && self.off {
            Self {
                muted: true,
                deafened: true,
                off: true,
            }
        } else {
            self
        }
    }
}

/// What a user tells others of whether to reach them. Each device of
/// theirs keeps it, and sends it with each session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Wire)]
pub enum Availability {
    #[default]
    Online,
    Away,
    /// Do not disturb: their devices show no message notifications. Voice
    /// works as ever.
    Busy,
}

/// A Steam game a user plays, as their device found it. `valid` holds on
/// the wire.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Wire)]
pub struct Game {
    /// Steam's AppID. The high bit is clear: Steam sets it on the id of a
    /// shortcut to a program of the user's, which is no app of Steam's.
    pub app: u32,
    pub name: String,
    /// The game's name in simplified Chinese, where it has one.
    pub name_zh: Option<String>,
    /// A small square picture of the game, from the user's own device. It
    /// must be on the server and fit `Purpose::GameIcon`, or the server
    /// tells everyone of the game without it.
    #[wire(since = 10)]
    pub icon: Option<Hash>,
    /// A wide picture of the game, as `icon`, that fits
    /// `Purpose::GameWide`.
    #[wire(since = 10)]
    pub wide: Option<Hash>,
}

impl Game {
    /// The game `app` by the names Steam gives it, each made one line of
    /// at most `MAX_GAME_NAME_CHARS`, with no pictures. `None` for no app of
    /// Steam's, or a name with nothing to show.
    pub fn new(app: u32, name: &str, name_zh: Option<&str>) -> Option<Self> {
        let game = Self {
            app,
            name: game_name(name),
            name_zh: name_zh
                .map(game_name)
                .filter(|n| valid_line(n, MAX_GAME_NAME_CHARS)),
            icon: None,
            wide: None,
        };
        game.valid().then_some(game)
    }

    pub fn valid(&self) -> bool {
        let names = [Some(&self.name), self.name_zh.as_ref()];
        (1..1 << 31).contains(&self.app)
            && (names.into_iter().flatten()).all(|n| valid_line(n, MAX_GAME_NAME_CHARS))
    }
}

/// `name` without what `valid_line` refuses in a line that shows.
fn game_name(name: &str) -> String {
    let words: Vec<_> = (name.split(|c: char| c.is_whitespace() || c.is_control()))
        .filter(|w| !w.is_empty())
        .collect();
    let line: String = (words.join(" ").chars())
        .filter(|c| !hides(*c))
        .take(MAX_GAME_NAME_CHARS)
        .collect();
    line.trim_matches([' ', JOINERS[0], JOINERS[1]]).to_owned()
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
    /// An extension's link, not a member's session: the server says so,
    /// and no client decides it.
    #[wire(since = 3)]
    pub bot: bool,
    #[wire(since = 3)]
    pub availability: Availability,
    /// A line the user wrote of what they do; `valid_name` holds.
    #[wire(since = 3)]
    pub note: Option<String>,
    /// The game they play now, while they share it. An extension never
    /// hears of it.
    #[wire(since = 6)]
    pub playing: Option<Game>,
}

/// What every user online sees of the server itself, as admins set it.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct ServerInfo {
    /// The name an admin gave the server; `None` until one does.
    pub name: Option<String>,
    pub icon: Option<Hash>,
    /// In the order shown. A session that names no channel starts in the
    /// first.
    pub channels: Vec<ChannelInfo>,
    /// Each relayed lane's bound, in `relay_bitrates`.
    pub relay_bitrate: u32,
    /// The most one relayed lane may take of what the server relays
    /// together: below `RELAY_BITRATES` when it relays none.
    pub relay_ceiling: u32,
    /// Anyone who connects becomes a member, without an invite.
    pub open: bool,
    /// The largest chat file the server keeps, as its blob quota allows.
    /// `None` from a server that does not say: it takes `MAX_FILE`.
    #[wire(since = 2)]
    pub max_file: Option<u32>,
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
            max_file: None,
        }
    }
}

impl ServerInfo {
    /// The largest chat file the server takes, within `MAX_FILE`.
    pub fn max_file(&self) -> usize {
        let max = self.max_file.map_or(MAX_FILE, |m| m as usize);
        max.min(MAX_FILE)
    }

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

/// A member, as `Members` lists them. An admin gets every member. Anyone
/// else gets those online now, with no `seen`. It holds no address and no
/// ban.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct MemberInfo {
    pub id: UserId,
    /// The name of the member's last session.
    pub name: String,
    pub admin: bool,
    pub color: Color,
    /// When the member's last session started or ended, in milliseconds
    /// since the Unix epoch. 0 to anyone but an admin.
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
    /// An extension said it, as `User::bot`. It stays with the message
    /// after the extension is gone.
    #[wire(since = 3)]
    pub bot: bool,
    /// The bot command the text invokes, as the server checked it: only
    /// that bot hears it as its command.
    #[wire(since = 4)]
    pub command: Option<Invoke>,
    /// The message of the same channel it replies to.
    #[wire(since = 8)]
    pub reply: Option<Quote>,
    /// Who recalled it. A recalled message keeps its place, its author and
    /// its time, and holds nothing else: `Chat::recall` makes it.
    #[wire(since = 8)]
    pub recalled: Option<RecalledBy>,
    /// A message of its own: with one there is no text, picture, file or
    /// command.
    #[wire(since = 8)]
    pub sticker: Option<Sticker>,
}

/// Who recalled a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Wire)]
pub enum RecalledBy {
    Author,
    /// An admin other than the author. No message says which one.
    Admin,
}

/// The message a reply answers. The server keeps its seq alone, and builds
/// the rest from the message as it reads it, so no copy of a recalled
/// message stays in a reply.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct Quote {
    pub seq: u64,
    /// `None` once the message is recalled.
    pub said: Option<Excerpt>,
}

/// What one line shows of a message.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct Excerpt {
    pub from: UserId,
    /// The author's name and color when they sent it.
    pub name: String,
    pub color: Color,
    /// The first line of its text that is not blank, cut to
    /// `EXCERPT_CHARS`; empty for a picture, a file or a sticker alone.
    pub text: String,
    pub picture: bool,
    pub sticker: bool,
    /// The name of its file, cut to `EXCERPT_CHARS`.
    pub file: Option<String>,
}

/// A message recalled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Wire)]
pub struct Recall {
    pub channel: ChannelId,
    pub seq: u64,
    pub by: RecalledBy,
    /// The channel's newest message not recalled, as of this telling; 0 for
    /// none. Until then the recalled one may have been its newest, and a
    /// client need not hold the one before it.
    pub last: u64,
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
    /// The seq of the channel's newest message, not recalled, that the
    /// session's wire revision reads; 0 while it has none.
    pub last: u64,
    /// The seq of the newest message the user has read there, as a `Read`
    /// or a message of theirs there told; 0 for none.
    pub read: u64,
    /// The seq of the channel's newest line that the session's wire revision
    /// reads, a message or a `Presence`; 0 while it has none. Presence lines
    /// never count as unread, so `last` names the newest message alone.
    #[wire(since = 5)]
    pub tail: u64,
}

/// What an extension may see and do, as a bit set. A server keeps only the
/// bits it knows, so a later runner's new scopes never reach its checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Wire)]
pub struct Scopes(pub u32);

impl Scopes {
    pub const NONE: Self = Self(0);
    /// It shows in the online list, in a channel, and may move.
    pub const PRESENCE: Self = Self(1);
    /// It hears each chat message whose mentions name it.
    pub const CHAT_MENTIONS: Self = Self(1 << 1);
    /// It hears every chat message in every channel.
    pub const CHAT_READ: Self = Self(1 << 2);
    /// It may say chat messages in any channel.
    pub const CHAT_WRITE: Self = Self(1 << 3);
    /// It hears each chat message that invokes one of its commands.
    pub const CHAT_COMMANDS: Self = Self(1 << 4);
    /// It hears who joins and leaves voice, and sees who is in it.
    pub const PRESENCE_READ: Self = Self(1 << 5);
    /// Every scope this build knows.
    pub const ALL: Self = Self(0b11_1111);

    /// Without the bits this build does not know.
    pub fn known(self) -> Self {
        self & Self::ALL
    }

    /// The scopes an app of wire revision `rev` shows an admin. An older
    /// app hands back the bits it got without a switch for each, so an
    /// approval from it decides only these: no admin grants a scope they
    /// never saw.
    pub fn shown_at(rev: u16) -> Self {
        let mut shown = Self::ALL;
        if rev < COMMANDS_REV {
            shown = shown - Self::CHAT_COMMANDS;
        }
        if rev < PRESENCE_REV {
            shown = shown - Self::PRESENCE_READ;
        }
        shown
    }

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitAnd for Scopes {
    type Output = Self;
    fn bitand(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

impl std::ops::BitOr for Scopes {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// The scopes in `self` that are not in `other`.
impl std::ops::Sub for Scopes {
    type Output = Self;
    fn sub(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
}

/// What an extension's program asks for each time it connects. The server
/// grants at most `scopes`; `api` and `version` say which program it is.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct Wants {
    /// The plugin API the runner speaks to the program.
    pub api: u16,
    /// The program's own version; `valid_name` must hold.
    pub version: String,
    pub scopes: Scopes,
    /// What it does, in one line; with `commands`, `check_commands` holds
    /// for a runner's, and the server bounds any other's.
    #[wire(since = 4)]
    pub about: String,
    #[wire(since = 4)]
    pub commands: Vec<Command>,
}

/// An extension as `Extensions` lists it to any member.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct ExtensionInfo {
    pub id: UserId,
    /// The name it registered with, or the one an admin last approved. It
    /// shows by this name and says by it.
    pub name: String,
    pub avatar: Option<Hash>,
    pub version: String,
    /// What its last link asked for.
    pub wants: Scopes,
    /// What admins granted it, within `decided`. Its link gets
    /// `grant & wants`.
    pub grant: Scopes,
    /// What it asked for that an admin answered, granted or not. An
    /// extension an admin approved asks for new scopes while `wants` holds
    /// one beyond `decided`; a scope the admin left out of the grant was
    /// decided on, and asks for nothing.
    pub decided: Scopes,
    /// A disabled extension keeps its grant, and the server refuses its
    /// links.
    pub enabled: bool,
    pub online: bool,
    /// The admin who last set the grant; `None` until one does.
    pub by: Option<UserId>,
    /// When the grant was last set, or the extension registered, in
    /// milliseconds since the Unix epoch.
    pub at: u64,
    /// The name its last link brought, when not `name`: it waits for an
    /// admin's decision.
    pub new_name: Option<String>,
    /// What its last link said it does, and its commands, as the server
    /// bounds them; they change without an admin.
    #[wire(since = 4)]
    pub about: String,
    #[wire(since = 4)]
    pub commands: Vec<Command>,
}

/// A command a bot declares: a member who writes `/` and its name, and
/// maybe arguments, reaches that bot alone.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct Command {
    /// 1 to `MAX_COMMAND_NAME` of `a-z`, `0-9`, `_` and `-`; one bot's
    /// commands each have their own.
    pub name: String,
    /// What the arguments look like, such as `[NdM]`; may be empty.
    pub args: String,
    /// What it does; may be empty.
    pub about: String,
}

impl Command {
    /// Within the bounds of one command, as `check_commands` says.
    pub fn valid(&self) -> bool {
        self.fault().is_none()
    }

    fn fault(&self) -> Option<CommandFault> {
        let line = |text: &str, max| text.is_empty() || valid_line(text, max);
        if !(1..=MAX_COMMAND_NAME).contains(&self.name.len())
            || !self.name.chars().all(command_char)
        {
            Some(CommandFault::Name)
        } else if !line(&self.args, MAX_ARGS_CHARS) {
            Some(CommandFault::Args)
        } else if !line(&self.about, MAX_COMMAND_ABOUT_CHARS) {
            Some(CommandFault::About)
        } else {
            None
        }
    }
}

/// The bot command a chat message invokes: the bot, and the name of one
/// of its commands.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Wire)]
pub struct Invoke {
    pub bot: UserId,
    pub name: String,
}

/// A character a command name may hold: a-z, 0-9, `_` and `-`.
pub fn command_char(c: char) -> bool {
    matches!(c, 'a'..='z' | '0'..='9' | '_' | '-')
}

/// The command name a chat text invokes, and its arguments: the text
/// starts with `/` and the name, up to white space or the end, and the
/// arguments are the rest, trimmed. `None` for a text with no name there.
pub fn invoked(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let (name, args) = rest.split_at(end);
    (!name.is_empty()).then(|| (name, args.trim()))
}

/// The part of one command that breaks its bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandFault {
    Name,
    Args,
    About,
}

/// The first bound a bot's `about` and `commands` break.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandsFault {
    /// Neither empty nor one line of at most `MAX_ABOUT_CHARS`.
    About,
    /// More than `MAX_COMMANDS`.
    TooMany,
    /// The command at this index.
    Command(usize, CommandFault),
    /// The command at this index has the name of one before it.
    Repeated(usize),
    /// Past `MAX_COMMANDS_BYTES` in all.
    TooLong,
}

impl fmt::Display for CommandsFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::About => write!(f, "about: one line of at most {MAX_ABOUT_CHARS} characters"),
            Self::TooMany => write!(f, "commands: at most {MAX_COMMANDS}"),
            Self::Command(i, CommandFault::Name) => write!(
                f,
                "commands[{i}].name: 1 to {MAX_COMMAND_NAME} of a-z, 0-9, _ and -"
            ),
            Self::Command(i, CommandFault::Args) => write!(
                f,
                "commands[{i}].args: one line of at most {MAX_ARGS_CHARS} characters"
            ),
            Self::Command(i, CommandFault::About) => write!(
                f,
                "commands[{i}].about: one line of at most {MAX_COMMAND_ABOUT_CHARS} characters"
            ),
            Self::Repeated(i) => write!(f, "commands[{i}].name: another command has it"),
            Self::TooLong => write!(
                f,
                "about and commands: at most {MAX_COMMANDS_BYTES} bytes of UTF-8 in all"
            ),
        }
    }
}

/// The bytes of UTF-8 that `about` and `commands` take toward
/// `MAX_COMMANDS_BYTES`.
fn commands_bytes(about: &str, commands: &[Command]) -> usize {
    let each = |c: &Command| c.name.len() + c.args.len() + c.about.len();
    about.len() + commands.iter().map(each).sum::<usize>()
}

/// The bounds of what a bot says it does: `about` is empty or one line
/// of at most `MAX_ABOUT_CHARS`, as `valid_name` holds for a name; at most
/// `MAX_COMMANDS` commands, each `Command::valid`, with names of their
/// own; and at most `MAX_COMMANDS_BYTES` in all, so the extension list
/// fits one message.
pub fn check_commands(about: &str, commands: &[Command]) -> Result<(), CommandsFault> {
    if !(about.is_empty() || valid_line(about, MAX_ABOUT_CHARS)) {
        return Err(CommandsFault::About);
    }
    if commands.len() > MAX_COMMANDS {
        return Err(CommandsFault::TooMany);
    }
    for (i, c) in commands.iter().enumerate() {
        if let Some(fault) = c.fault() {
            return Err(CommandsFault::Command(i, fault));
        }
        if commands[..i].iter().any(|b| b.name == c.name) {
            return Err(CommandsFault::Repeated(i));
        }
    }
    if commands_bytes(about, commands) > MAX_COMMANDS_BYTES {
        return Err(CommandsFault::TooLong);
    }
    Ok(())
}

/// `about` and `commands` brought within `check_commands`, as a server
/// takes them from any link: `about` cut to its bound, or empty when cut
/// it is no line; each command that breaks a bound, or has a name taken
/// before it, left out; and the commands past `MAX_COMMANDS` or the bytes
/// in all left out from the end.
pub fn bound_commands(about: &mut String, commands: &mut Vec<Command>) {
    if !(about.is_empty() || valid_line(about, MAX_ABOUT_CHARS)) {
        let cut: String = about.chars().take(MAX_ABOUT_CHARS).collect();
        let cut = cut.trim_matches([' ', '\u{200C}', '\u{200D}']);
        *about = match valid_line(cut, MAX_ABOUT_CHARS) {
            true => cut.to_owned(),
            false => String::new(),
        };
    }
    let mut kept: Vec<Command> = Vec::new();
    for c in commands.drain(..) {
        // Not after the loop: a link not let in yet may bring thousands,
        // and each is compared with all kept before it.
        if kept.len() == MAX_COMMANDS {
            break;
        }
        if c.valid() && !kept.iter().any(|k| k.name == c.name) {
            kept.push(c);
        }
    }
    while commands_bytes(about, &kept) > MAX_COMMANDS_BYTES {
        kept.pop();
    }
    *commands = kept;
}

/// Where a user online is: their channel, and whether they are in its
/// voice, as `VoiceState::off` is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Wire)]
pub struct Spot {
    pub channel: ChannelId,
    pub voice: bool,
}

/// A member came online, went offline, joined or left voice, or changed
/// channel, as the server saw it. It is a line of the history of each
/// channel it touches: a change of channel is one in each, with a seq of
/// its own. A new login of a member online, or of one whose link ended
/// without a `Bye` within the server's grace of 30 s, makes one only when
/// its whole `Spot` differs from the one before: another channel, or the
/// same one in or out of voice. A member whose link ended so and who is
/// not back within the grace goes offline once it passes, `at` the time
/// the link ended. Never unread, never a mention, never a notification.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct Presence {
    /// From the numbers of chat messages, so a channel's messages and
    /// presence lines take one order.
    pub seq: u64,
    pub user: UserId,
    /// The member's name and color then, for one no longer online.
    pub name: String,
    pub color: Color,
    /// Milliseconds since the Unix epoch, by the server's clock.
    pub at: u64,
    /// `None` for offline. Never the same as `to`.
    pub from: Option<Spot>,
    pub to: Option<Spot>,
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
    /// open; an existing member only uses an admin invite. The session
    /// starts in `channel`, or the first channel for `None` or one the
    /// server lacks, out of voice when `off`: so a user who left voice
    /// never shows in it, nor hears or sends it, and no one sees them pass
    /// through the first channel, as a dropped link comes back.
    Session {
        name: String,
        avatar: Option<Hash>,
        invite: Option<Token>,
        #[wire(since = 3)]
        off: bool,
        #[wire(since = 5)]
        channel: Option<ChannelId>,
        /// The `newest` of the last `ServerMsg::Recalled` this client keeps
        /// the effect of; 0 for none. The login hears of every recall after
        /// it.
        #[wire(since = 8)]
        recalled: u64,
    },
    /// A link for blobs alone, which `BlobReq` and `BlobReply` carry, so
    /// that no upload holds back the session's messages. The server takes
    /// it only while the same user has a session, and ends it with the
    /// session.
    Blobs,
    /// An extension's link, which `ExtEvent` and `ExtAct` carry. Its key
    /// is the extension's identity, which is never a member's. An unknown
    /// key registers with a `link` still open; `valid_name` must hold for
    /// `name`, or the server closes the link with `BadName`. The avatar
    /// counts as a session's does.
    #[wire(since = 3)]
    Extension {
        name: String,
        avatar: Option<Hash>,
        link: Option<Token>,
        wants: Wants,
    },
}

/// What a client asks in its session. Anyone but an admin who sends one that
/// is for admins only gets `Denied(NotAdmin)`.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub enum ClientMsg {
    Ping,
    /// Asks to move to another channel. Each one gets a `Moved` of this
    /// user with no `by`: of the channel the user stays in when they are
    /// there already, the server lacks it, or a newer `Move` replaced this
    /// one while it waited. A user out of voice stays out of it: a
    /// `SetState` brings them back.
    Move(ChannelId),
    /// Reports this user's own voice state. One with `off` leaves voice
    /// and stays online.
    SetState(VoiceState),
    /// A chat message to `channel`, or to this user's channel for `None`;
    /// `valid_say` must hold. For a channel the server lacks it answers
    /// `NotSaid` and says nothing: the channel went after the client
    /// wrote it.
    /// The picture's blobs must be on the server and fit their purposes,
    /// and its sides must be the full one's; the file's blob must be on
    /// the server, of the file's size; and the sticker's, of its sides.
    /// Else the server answers `NotSaid`
    /// and says nothing: a blob may go between its `Stored` and the `Say`.
    /// When the server's write queue is full, it answers `SayBusy` without
    /// unpinning or forgetting blobs.
    /// `valid_mentions` must hold; the server keeps the mentions of members
    /// and extensions. A `Say` whose `say_id` is that of a message of this
    /// user among the channel's last `HISTORY` gets that message back as a
    /// `Chat` to this user alone, in place of a new one: a client sends a
    /// message again when its link dropped before the echo. One whose message
    /// still waits for the database makes no new one: its `Chat` comes to
    /// everyone once the database keeps it. One whose message was recalled
    /// makes no new one either: the author gets it back recalled, or `NotSaid`
    /// before revision 8.
    Say {
        say_id: SayId,
        text: String,
        mentions: Vec<Mention>,
        image: Option<Picture>,
        file: Option<ChatFile>,
        #[wire(since = 3)]
        channel: Option<ChannelId>,
        /// The bot command the text invokes, as the client resolved it.
        /// The server keeps it on the `Chat` only while that bot is online
        /// with `CHAT_COMMANDS` and declares the name, `invoked` gives the
        /// name from the text, and the message has no picture or file;
        /// else the message is plain chat.
        #[wire(since = 4)]
        command: Option<Invoke>,
        /// The seq of the message it replies to. One that the channel lacks
        /// makes a message with no quote, and one recalled meanwhile a
        /// recalled quote: the server refuses neither.
        #[wire(since = 8)]
        reply: Option<u64>,
        /// Any sticker the user has, whether or not the server's set holds
        /// it. `valid_say` says what else the message may hold.
        #[wire(since = 8)]
        sticker: Option<Sticker>,
    },
    /// Changes this user's name; `valid_name` must hold, or the server
    /// closes the link with `BadName`.
    Rename(String),
    /// Asks for the members this user may see, as `MemberInfo` tells; the
    /// answer is `Members`.
    Members,
    /// Asks for an invite; the answer is `Invite`. `days` must be in
    /// `INVITE_DAYS`. Only an admin may ask for one that makes admins.
    Invite {
        days: u8,
        admin: bool,
    },
    /// Uses an invite in the session, as a login would: an admin invite
    /// still open makes this member an admin and is spent; any other
    /// changes nothing. The answer is `Redeemed`.
    Redeem(Token),
    /// Makes a member an admin, or no longer one. Admins only.
    SetAdmin {
        id: UserId,
        admin: bool,
    },
    /// Removes a member and the invites they made. Any other invite still
    /// open lets them back in. Admins only.
    Remove(UserId),
    /// `valid_name` must hold. Admins only.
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
    ///
    /// `hello` starts the handshake that gives the two ends of the lane
    /// keys the server lacks. The server hands it to the sharer in `Role`.
    Watch {
        share: ShareId,
        decodes: Codecs,
        #[wire(since = 11)]
        hello: Option<LaneHello>,
    },
    Unwatch,
    /// Changes this user's avatar, as `Open::Session` gives it; one that
    /// does not count gets `Denied(NoImage)`. It spends the renames'
    /// budget.
    SetAvatar(Option<Hash>),
    /// An icon must fit `Purpose::Avatar`, or the server answers
    /// `Denied(NoImage)`. Admins only.
    SetServerIcon(Option<Hash>),
    /// As `SetServerIcon`, for a channel. Admins only.
    SetChannelIcon {
        channel: ChannelId,
        icon: Option<Hash>,
    },
    /// Admins only.
    SetChannelQuality {
        channel: ChannelId,
        quality: VoiceQuality,
    },
    /// Must be in `ServerInfo::relay_bitrates`. Admins only.
    SetRelayBitrate(u32),
    /// From the sharer of a lane on which no path opened, or whose straight
    /// path is too slow: the server relays the lane and tells both ends
    /// `Relayed`, or tells the watcher `RelayFull` when one more lane at
    /// `ServerInfo::relay_bitrate` would take its relays past
    /// `--relay-mbps`.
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
    /// Whether anyone who connects becomes a member. Admins only.
    SetOpen(bool),
    /// Bans a member's identity and ends their membership; with `ip`, also
    /// new links from the address of their latest link since the server
    /// started. An admin bans neither themselves, their own address, nor
    /// the last admin. The answer is `Bans`. Admins only.
    Ban {
        id: UserId,
        ip: bool,
    },
    /// The answer is `Bans`, also when no such ban was kept. Admins only.
    Unban(BanTarget),
    /// Asks for every ban; the answer is `Bans`. Admins only.
    Bans,
    /// Adds a channel after the others; `valid_name` must hold. Admins only.
    CreateChannel(String),
    /// Deletes a channel and its chat. The people in it move to the
    /// first channel left, as an admin's `MoveUser` moves them. Admins only.
    DeleteChannel(ChannelId),
    /// `valid_name` must hold. Admins only.
    RenameChannel {
        channel: ChannelId,
        name: String,
    },
    /// Puts the channel before `before`, or after the others for `None`.
    /// Admins only.
    PlaceChannel {
        channel: ChannelId,
        before: Option<ChannelId>,
    },
    /// Moves a user online to a channel, as their own `Move` would. Admins
    /// only.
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
    /// Asks for every extension, which any member may see; the answer is
    /// `Extensions`.
    #[wire(since = 3)]
    Extensions,
    /// Asks for a link that registers one extension, open for
    /// `EXTENSION_LINK_TIME`; the answer is `ExtensionLink`. Admins only.
    #[wire(since = 3)]
    ExtensionLink,
    /// Grants an extension `scopes` within what it asks for, and enables or
    /// disables it. Admins only; the news is `Extensions`.
    #[wire(since = 3)]
    SetExtension {
        id: UserId,
        scopes: Scopes,
        enabled: bool,
        /// What the admin saw it ask for: its `wants`, which become
        /// `decided` within what it asks for now if this approves it, as it
        /// was enabled and stays so. Else only those in `scopes` do.
        wants: Scopes,
        /// The name the admin saw it ask for: its `new_name`, or its
        /// `name`. An approval gives it that name if it still asks for it.
        name: String,
    },
    /// Removes an extension and its grant: its key registers again only
    /// with a new link. Admins only; the news is `Extensions`.
    #[wire(since = 3)]
    RemoveExtension(UserId),
    /// Tells everyone whether to reach this user. `note`, if any, must
    /// hold `valid_name`, or the server closes the link with `BadMessage`.
    #[wire(since = 3)]
    SetAvailability {
        availability: Availability,
        note: Option<String>,
    },
    /// Tells everyone what this user plays from now, or `None` for
    /// nothing. `Game::valid` must hold, or the server closes the link
    /// with `BadMessage`. A picture of it that the server lacks is left
    /// out of what everyone hears. Each session starts with nothing.
    #[wire(since = 6)]
    SetPlaying(Option<Game>),
    /// A picture of what this user's share `share` shows, for the members
    /// of its channel who do not watch it; `valid_still` must hold. The
    /// server keeps the newest one while the share lasts, in memory only.
    /// One of a share that is not this user's own, as one that ended while
    /// the picture was on its way, does nothing. `None` once the share
    /// shows another source: the newest one is of the source before.
    #[wire(since = 7)]
    Still {
        share: ShareId,
        jpeg: Option<Vec<u8>>,
    },
    /// Recalls the message `seq` of `channel`: one of this user's own, or
    /// anyone's for an admin; else the answer is `Denied(NotAdmin)`. The
    /// news is `Recalled`. One the server lacks or that is recalled already
    /// changes nothing and gets no answer. When the server's write queue is
    /// full, the answer is `Denied(Busy)`.
    #[wire(since = 8)]
    Recall {
        channel: ChannelId,
        seq: u64,
    },
    /// Adds a sticker to the server's set, after the others. Its blob must
    /// be on the server and fit `Purpose::Sticker`, or the answer is
    /// `Denied(NoImage)`. One the set holds already changes nothing and
    /// gets no answer. Admins only; the news is `Stickers`.
    #[wire(since = 8)]
    AddSticker(Hash),
    /// Takes a sticker out of the server's set. The messages that hold it
    /// keep it. One the set lacks changes nothing and gets no answer.
    /// Admins only; the news is `Stickers`.
    #[wire(since = 8)]
    RemoveSticker(Hash),
    /// From the sharer of `lane`: its answer to the `hello` of the
    /// watcher's `Watch`, which the server passes to that watcher as
    /// `LaneAnswered`. One for a lane that is not this user's share, or
    /// older than `E2E_REV`, does nothing: the lane may have closed
    /// meanwhile.
    #[wire(since = 11)]
    AnswerLane {
        lane: LaneId,
        hello: LaneHello,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Wire)]
#[expect(
    clippy::large_enum_variant,
    reason = "each lives as long as its way through a link's queue, and a box costs every reader"
)]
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
    /// To everyone, the sender included, once the server's database keeps
    /// it: every member reads every channel. To the sender alone for a
    /// `Say` of a message the server has already.
    Chat {
        channel: ChannelId,
        chat: Chat,
    },
    /// To the sender of a `Say` whose blobs the server does not hold as it
    /// names them, in place of its `Chat`. The sender stores them again
    /// and says it again. Also to the sender of a `Say` to a channel the
    /// server lacks, which the sender heard went before this: its line
    /// fails. It holds the `Say`'s `say_id`.
    NotSaid(SayId),
    /// The channel's last chat messages, oldest first, to a user who enters
    /// it: after the `Welcome` or the user's own `Moved`. From revision 5,
    /// with the presence lines among them, at most `PRESENCE_LINES`, and
    /// no line between them left out: fewer messages only when more
    /// presence lines than that came after them.
    History {
        channel: ChannelId,
        chats: Vec<Chat>,
        #[wire(since = 5)]
        events: Vec<Presence>,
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
    /// sharer stops it, shares another, or leaves voice, its channel or the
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
    /// where it last got one that opens with that end's path key, from the IP
    /// of that end's link, and only to the other end's such address.
    Relayed(LaneId),
    /// To the watcher: the server relays as many lanes as it may.
    RelayFull(LaneId),
    /// The answer to `Bans`, `Ban` and `Unban`, in no set order.
    Bans(Vec<Ban>),
    /// The answer to a `Page`, from the database: the last `PAGE` messages
    /// at most before `before`, oldest first. `start` says that they reach
    /// the channel's first message. It comes in its own time, between the
    /// other messages, as the disk answers. From revision 5, with the
    /// presence lines among them, as `History` holds them, and `start`
    /// says they reach the channel's first line. A page may hold no
    /// message and not reach the start: the next page goes on from its
    /// oldest line.
    Page {
        channel: ChannelId,
        before: u64,
        chats: Vec<Chat>,
        start: bool,
        #[wire(since = 5)]
        events: Vec<Presence>,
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
    /// channels, and the messages after those that mention this user,
    /// oldest first. A login from revision 2 may hear several, each with
    /// every channel and the next of those messages.
    Unread {
        channels: Vec<ChannelRead>,
        mentions: Vec<Posted>,
    },
    /// Every share that runs, in no set order, to a user who joins: after
    /// the `Welcome`, its `Online` messages, the `History` and the
    /// `Unread` messages. These ran before; `ShareStarted` tells of the
    /// shares that begin later.
    Shares(Vec<ShareInfo>),
    /// How many members are admins, online or not: after the `Shares` of
    /// a login, and to everyone as it changes. The last one may not stop
    /// being one.
    Admins(u16),
    /// To the sender of a `Say` the server could not queue for its database
    /// because writes are backed up, in place of its `Chat`. Any blobs the
    /// message names stay pinned; the sender retries without re-uploading
    /// them, or marks the message failed. Also when the database refused
    /// the message alone after the server queued it: no one heard of it,
    /// and its blobs may be gone, so a retry may get `NotSaid`. It holds
    /// the `Say`'s `say_id`.
    SayBusy(SayId),
    /// The answer to `Extensions`, and to everyone whenever an extension
    /// registers, changes, comes, goes or is removed; in no set order.
    #[wire(since = 3)]
    Extensions(Vec<ExtensionInfo>),
    /// The answer to `ExtensionLink`. `expires` is in milliseconds since
    /// the Unix epoch; `addr` is the server's public `--address` when
    /// configured, as `Invite` gives it.
    #[wire(since = 3)]
    ExtensionLink {
        token: Token,
        expires: u64,
        addr: Option<String>,
    },
    /// To everyone, the user included, as a `SetAvailability` changed it.
    #[wire(since = 3)]
    Availability {
        id: UserId,
        availability: Availability,
        note: Option<String>,
    },
    /// To everyone: a presence line of `channel`, once the server's
    /// database keeps it.
    #[wire(since = 5)]
    Presence {
        channel: ChannelId,
        presence: Presence,
    },
    /// To everyone, the user included, as a `SetPlaying` changed it. To the
    /// user alone where it changed nothing but named a picture that the
    /// server lacks.
    #[wire(since = 6)]
    Playing {
        id: UserId,
        playing: Option<Game>,
    },
    /// A share in this user's channel as a `Still` showed it, in place of
    /// the one before: as it came, and the newest one of each share as this
    /// user enters the channel or logs in there. Not to the sharer. The
    /// share's `ShareStarted` or `Shares` came before it. A server may
    /// leave one out for a newer one. `None` takes the one before away.
    #[wire(since = 7)]
    Still {
        share: ShareId,
        jpeg: Option<Vec<u8>>,
    },
    /// Messages recalled, oldest recall first. To everyone, the one who
    /// recalled included, once the server's database keeps the recall. To a
    /// login, right after the `Welcome` and its `Online` messages, the
    /// recalls after the one its `Open` names, if any.
    ///
    /// Each copy the client keeps loses what `Chat::recall` takes: the line,
    /// the quotes of it, and the word that it mentions this user. A copy
    /// that comes after this may still hold the text, as in a `Page` read
    /// before the recall, and loses it too.
    #[wire(since = 8)]
    Recalled {
        recalls: Vec<Recall>,
        /// The server's number of the last of them, for the next `Open`.
        /// The server gives them in the order it takes the recalls.
        newest: u64,
        /// More than `KEPT_RECALLS` came after the one the `Open` names, so
        /// `recalls` lists none. Any line the client holds from before this
        /// login may be recalled: it drops them all, and pages bring them
        /// back.
        cut: bool,
    },
    /// The server's stickers, every one, in the order they were added:
    /// after the `Admins` of a login, and to everyone as an admin adds or
    /// removes one.
    #[wire(since = 8)]
    Stickers(Vec<Sticker>),
    /// The answer to each `Redeem`, after the `Admin` news it made if any,
    /// and to the login of one who was a member already, no admin, and
    /// brought an invite that is not open. `open` is false for a token the server does
    /// not hold, or holds as expired: it cannot tell what such an invite
    /// was for.
    #[wire(since = 9)]
    Redeemed {
        token: Token,
        open: bool,
    },
    /// To the watcher of `lane`: its sharer's `AnswerLane`.
    #[wire(since = 11)]
    LaneAnswered {
        lane: LaneId,
        hello: LaneHello,
    },
}

impl Quote {
    /// Whether it quotes a message of `user`'s, not recalled.
    pub fn names(&self, user: UserId) -> bool {
        self.said.as_ref().is_some_and(|said| said.from == user)
    }
}

impl Excerpt {
    /// What a reply shows of a message: its author, with the name and color
    /// they had, its text, whether it holds a picture or a sticker, and its
    /// file's name.
    pub fn new(
        (from, name, color): (UserId, String, Color),
        text: &str,
        picture: bool,
        file: Option<&str>,
        sticker: bool,
    ) -> Self {
        let cut = |s: &str| s.chars().take(EXCERPT_CHARS).collect::<String>();
        let line = text.lines().map(str::trim).find(|l| !l.is_empty());
        Self {
            from,
            name,
            color,
            text: cut(line.unwrap_or_default()),
            picture,
            sticker,
            file: file.map(cut),
        }
    }
}

impl Chat {
    /// Whether a peer of wire revision `rev` takes it: its file, if any,
    /// is within `MAX_FILE`, and its text is within `MAX_CHAT_CHARS`. A peer
    /// before `RECALL_REV` would show a recalled message as one with no
    /// text, and one before `STICKERS_REV` a sticker so.
    pub fn readable_at(&self, rev: u16) -> bool {
        (rev >= RECALL_REV || self.recalled.is_none())
            && (rev >= STICKERS_REV || self.sticker.is_none())
            && (self.file.as_ref()).is_none_or(|f| f.size as usize <= crate::blob::MAX_FILE)
            && self.text.chars().count() <= MAX_CHAT_CHARS
    }

    /// Takes away all it says, and notes who recalled it.
    pub fn recall(&mut self, by: RecalledBy) {
        // It names every field, so none is added without a choice here.
        let Self {
            seq: _,
            from: _,
            say_id: _,
            name: _,
            color: _,
            at: _,
            bot: _,
            text,
            mentions,
            image,
            file,
            sticker,
            command,
            reply,
            recalled,
        } = self;
        text.clear();
        mentions.clear();
        (*image, *file, *sticker) = (None, None, None);
        (*command, *reply) = (None, None);
        *recalled = Some(by);
    }

    /// The blobs it names.
    pub fn blobs(&self) -> impl Iterator<Item = Hash> + use<> {
        let picture = self.image.map(|p| [p.full, p.thumb]);
        (picture.into_iter().flatten())
            .chain(self.file.as_ref().map(|f| f.hash))
            .chain(self.sticker.map(|s| s.hash))
    }

    /// What a reply shows of it; `None` for a recalled message.
    pub fn excerpt(&self) -> Option<Excerpt> {
        let file = self.file.as_ref().map(|f| f.name.as_str());
        let author = (self.from, self.name.clone(), self.color);
        let (picture, sticker) = (self.image.is_some(), self.sticker.is_some());
        let excerpt = || Excerpt::new(author, &self.text, picture, file, sticker);
        self.recalled.is_none().then(excerpt)
    }

    /// Whether it is someone else's that calls on `user`: it mentions them,
    /// or replies to a message of theirs.
    pub fn names(&self, user: UserId) -> bool {
        let quotes = self.reply.as_ref().is_some_and(|q| q.names(user));
        self.from != user && (quotes || self.mentions.iter().any(|m| m.user == user))
    }

    /// Whether its parts hold together: a quote is one line within its
    /// bounds, a sticker invokes no command, and a recalled message says
    /// nothing.
    pub fn whole(&self) -> bool {
        let line = |s: &str, max| s.chars().count() <= max && !s.chars().any(char::is_control);
        let quoted = self.reply.as_ref().and_then(|q| q.said.as_ref());
        let quote = quoted.is_none_or(|said| {
            line(&said.name, MAX_NAME_CHARS)
                && line(&said.text, EXCERPT_CHARS)
                && (said.file.as_deref()).is_none_or(|name| line(name, EXCERPT_CHARS))
        });
        let alone = self.sticker.is_none() || self.command.is_none();
        let silent = self.recalled.is_none_or(|by| {
            let mut left = self.clone();
            left.recall(by);
            left == *self
        });
        quote && alone && silent
    }
}

fn fits_at<T: Wire>(msg: &T, rev: u16) -> bool {
    size_at(msg, rev) <= MAX_MESSAGE
}

/// The bytes that `empty`, a message with nothing in its lists, leaves for
/// their items at `rev`.
fn room(empty: &ServerMsg, rev: u16) -> usize {
    // What the lengths of two lists may add to the empty message.
    const SLACK: usize = 2 * 5;
    (MAX_MESSAGE - SLACK).saturating_sub(size_at(empty, rev))
}

/// How many items, of `sizes` bytes each, fit in `room` before the first
/// that does not.
fn fitting(mut room: usize, sizes: impl Iterator<Item = usize>) -> usize {
    let fits = |size: &usize| {
        let fits = *size <= room;
        room = room.saturating_sub(*size);
        fits
    };
    sizes.take_while(fits).count()
}

/// Drops the oldest lines of either kind until the rest fit in `empty`, so
/// the lines left hold every line between them; whether any went. A peer
/// before `PRESENCE_REV` gets no `events` to begin with.
fn trim_lines(
    rev: u16,
    empty: &ServerMsg,
    chats: &mut Vec<Chat>,
    events: &mut Vec<Presence>,
) -> bool {
    let mut lines: Vec<_> = (chats.iter().map(|c| (c.seq, size_at(c, rev))))
        .chain(events.iter().map(|e| (e.seq, size_at(e, rev))))
        .collect();
    lines.sort_unstable_by_key(|(seq, _)| Reverse(*seq));
    let kept = fitting(room(empty, rev), lines.iter().map(|(_, size)| *size));
    let Some(&(gone, _)) = lines.get(kept) else {
        return false;
    };
    chats.retain(|c| c.seq > gone);
    events.retain(|e| e.seq > gone);
    true
}

impl ServerMsg {
    /// The message as a peer of wire revision `rev` reads it: without the
    /// chat messages it would refuse, `None` for a `Chat` it would or a
    /// message its revision lacks, users out of voice as `VoiceState::at`
    /// shows them, and trimmed from the front if long messages would
    /// overflow one frame.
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
        let user = |u: &User| User {
            state: u.state.at(rev),
            ..u.clone()
        };
        let users = |users: &[User]| users.iter().map(user).collect();
        let off = |users: &[User]| users.iter().any(|u| u.state.off);
        let read = match self {
            ServerMsg::State { id, state } if rev < 3 && state.off => {
                Cow::Owned(ServerMsg::State {
                    id: *id,
                    state: state.at(rev),
                })
            }
            ServerMsg::Joined(joined) if rev < 3 && joined.state.off => {
                Cow::Owned(ServerMsg::Joined(user(joined)))
            }
            ServerMsg::Online(online) if rev < 3 && off(online) => {
                Cow::Owned(ServerMsg::Online(users(online)))
            }
            ServerMsg::Welcome {
                users: online,
                server,
                voice,
                more,
            } if rev < 3 && off(online) => Cow::Owned(ServerMsg::Welcome {
                users: users(online),
                server: server.clone(),
                voice: voice.clone(),
                more: *more,
            }),
            ServerMsg::Chat { chat, .. } if !chat.readable_at(rev) => return None,
            ServerMsg::History {
                channel,
                chats,
                events,
            } if !all(chats) || !fits_at(self, rev) => {
                let of = |chats, events| ServerMsg::History {
                    channel: *channel,
                    chats,
                    events,
                };
                let empty = of(Vec::new(), Vec::new());
                let (mut chats, mut events) = (keep(chats), events.clone());
                trim_lines(rev, &empty, &mut chats, &mut events);
                Cow::Owned(of(chats, events))
            }
            ServerMsg::Page {
                channel,
                before,
                chats,
                start,
                events,
            } if !all(chats) || !fits_at(self, rev) => {
                let of = |chats, events, start| ServerMsg::Page {
                    channel: *channel,
                    before: *before,
                    chats,
                    start,
                    events,
                };
                let empty = of(Vec::new(), Vec::new(), false);
                let (mut chats, mut events) = (keep(chats), events.clone());
                let cut = trim_lines(rev, &empty, &mut chats, &mut events);
                Cow::Owned(of(chats, events, *start && !cut))
            }
            ServerMsg::Unread { channels, mentions }
                if !mentions.iter().all(|p| p.chat.readable_at(rev)) || !fits_at(self, rev) =>
            {
                let of = |mentions| ServerMsg::Unread {
                    channels: channels.clone(),
                    mentions,
                };
                let mut mentions: Vec<_> = (mentions.iter())
                    .filter(|p| p.chat.readable_at(rev))
                    .cloned()
                    .collect();
                let sizes = mentions.iter().rev().map(|p| size_at(p, rev));
                let kept = fitting(room(&of(Vec::new()), rev), sizes);
                mentions.drain(..mentions.len() - kept);
                Cow::Owned(of(mentions))
            }
            _ => Cow::Borrowed(self),
        };
        read.holds(rev).then_some(read)
    }

    /// The `Unread` messages of a login at `rev`, oldest mentions first,
    /// each within one message and with every channel: as many as hold
    /// all of `mentions`, at most `UNREAD_MENTIONS` in each. An older peer
    /// takes one, with the newest `UNREAD_MENTIONS`.
    pub fn unread(
        channels: Vec<ChannelRead>,
        mut mentions: Vec<Posted>,
        rev: u16,
    ) -> Vec<ServerMsg> {
        if rev < UNREAD_SPLIT {
            mentions.drain(..mentions.len().saturating_sub(UNREAD_MENTIONS));
            return vec![ServerMsg::Unread { channels, mentions }];
        }
        let empty = ServerMsg::Unread {
            channels: channels.clone(),
            mentions: Vec::new(),
        };
        let room = room(&empty, rev);
        let mut parts = vec![Vec::new()];
        let mut left = room;
        for posted in mentions {
            let need = size_at(&posted, rev);
            let last = parts.last().unwrap();
            if !last.is_empty() && (last.len() == UNREAD_MENTIONS || need > left) {
                parts.push(Vec::new());
                left = room;
            }
            left = left.saturating_sub(need);
            parts.last_mut().unwrap().push(posted);
        }
        (parts.into_iter())
            .map(|mentions| ServerMsg::Unread {
                channels: channels.clone(),
                mentions,
            })
            .collect()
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
        let empty = ServerMsg::Welcome {
            users: Vec::new(),
            server: server.clone(),
            voice: voice.clone(),
            more: 0,
        };
        let online = ServerMsg::Online(Vec::new());
        let mut lists =
            split_users(users, [&empty, &online].map(|m| size_at(m, rev)), rev).into_iter();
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

fn size_at<T: Wire>(msg: &T, rev: u16) -> usize {
    wire::to_vec(msg, rev).map_or(usize::MAX, |b| b.len())
}

/// `users` in order, in lists for a first message whose empty form takes
/// `empty[0]` bytes at `rev` and the `Online` messages after it, whose
/// empty form takes `empty[1]`: each holds as many as fit one message.
/// The first may hold none; each later one holds one at least.
pub(crate) fn split_users(users: Vec<User>, empty: [usize; 2], rev: u16) -> Vec<Vec<User>> {
    // What a list's length and `more` may add to the empty messages.
    const SLACK: usize = 5 + 3;
    let mut room = MAX_MESSAGE.saturating_sub(empty[0] + SLACK);
    let online_room = MAX_MESSAGE.saturating_sub(empty[1] + SLACK);
    let mut lists = vec![Vec::new()];
    for user in users {
        let need = size_at(&user, rev);
        let last = lists.last().unwrap();
        if need > room && (lists.len() == 1 || !last.is_empty()) {
            lists.push(Vec::new());
            room = online_room;
        }
        room = room.saturating_sub(need);
        lists.last_mut().unwrap().push(user);
    }
    lists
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
    /// For good: its sharer stopped it, shared another, moved, left voice,
    /// said `ClientMsg::Bye`, or was kicked, removed or banned.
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
    /// No such share runs in this user's channel, it is this user's, or
    /// this user is out of voice.
    NotSharing(ShareId),
    /// The watcher decodes no H.264, or none of the codecs the sharer encodes.
    CannotDecode(ShareId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Wire)]
pub enum Denied {
    NotAdmin,
    /// The request would leave the server without an admin.
    LastAdmin,
    /// The user named is not a member, or no extension has the id named.
    NotMember,
    /// The admins' admin invites still open fill `MAX_ADMIN_INVITES` but
    /// the operator's place, or `MAX_EXTENSIONS` extension links are open.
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
    /// The extension's grant lacks the scope the action needs.
    #[wire(since = 3)]
    NoScope,
    /// The server's database is behind, so it took no recall. The same one
    /// may go through later.
    #[wire(since = 8)]
    Busy,
    /// The server's set holds `MAX_STICKERS` stickers.
    #[wire(since = 8)]
    TooManyStickers,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Wire)]
pub enum CloseReason {
    /// The same identity logged in on another link.
    Replaced,
    BadName,
    /// `MAX_ONLINE` users are online, or the user would be member
    /// `MAX_MEMBERS + 1`, or the extension number `MAX_EXTENSIONS + 1`.
    Full,
    /// The link fell too far behind the messages for it.
    TooSlow,
    /// The client sent a message out of place or out of bounds.
    BadMessage,
    /// The user is not a member, and brought no invite. Also for an
    /// extension's key in a session, and a member's on an extension's link.
    NotMember,
    /// The invite the user brought is used up, expired, or unknown.
    BadInvite,
    /// An admin removed the user.
    Removed,
    /// An admin banned the user, or the address the link comes from.
    Banned,
    /// An admin ended the session; the user is still a member.
    Kicked,
    /// An admin disabled the extension; it keeps its grant.
    #[wire(since = 3)]
    Disabled,
    /// The extension's key linked more than `EXTENSION_LOGINS` times in
    /// one `EXTENSION_LOGIN_WINDOW`; it may try again later.
    #[wire(since = 3)]
    TooOften,
}

/// A name shows as one line of text. Some character in it is a visible
/// letter, number, punctuation mark or symbol. Its only white space is the
/// space, and not at either end, so it cannot break a line. It has no
/// control characters, and no format characters such as zero-width spaces
/// or bidi overrides, which hide text or turn it around. The joiners are
/// the exception, as emoji sequences and Persian and Indic words need them;
/// a name may not start or end with one.
pub fn valid_name(name: &str) -> bool {
    valid_line(name, MAX_NAME_CHARS)
}

/// The zero-width joiners a line may hold, but not at either end.
const JOINERS: [char; 2] = ['\u{200C}', '\u{200D}'];

/// Whether `c` is a format character that hides text or turns it around:
/// any but the joiners.
fn hides(c: char) -> bool {
    c.general_category() == GeneralCategory::Format && !JOINERS.contains(&c)
}

/// `name` as any device saves a file under it and as it reads: each path
/// separator, control character, character Windows refuses in a file name,
/// and format character that hides text or turns it around, so that an
/// `.exe` could read as a `.pdf`, becomes `_`. A sender names its file so,
/// and a receiver shows each file so, whatever its sender did.
pub fn safe_file_name(name: &str) -> String {
    let refused = |c: char| c.is_control() || hides(c) || r#"/\<>:"|?*"#.contains(c);
    name.replace(refused, "_")
}

/// One line of 1 to `max` characters, as `valid_name` says of a name.
pub fn valid_line(name: &str, max: usize) -> bool {
    use GeneralCategoryGroup::{Letter, Number, Punctuation, Symbol};
    /// Letters and symbols that show as blank space.
    const FILLERS: [char; 5] = ['\u{115F}', '\u{1160}', '\u{3164}', '\u{FFA0}', '\u{2800}'];
    let chars = name.chars().count();
    let visible = |c: char| {
        matches!(
            c.general_category_group(),
            Letter | Number | Punctuation | Symbol
        ) && !FILLERS.contains(&c)
    };
    let hidden = |c: char| c.is_control() || (c.is_whitespace() && c != ' ') || hides(c);
    (1..=max).contains(&chars)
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

/// A message holds a picture, a file or a sticker at most, and a valid one.
/// With a sticker it has no text, and with one of the others it may have
/// none; else `valid_chat` holds.
pub fn valid_say(
    text: &str,
    picture: bool,
    file: Option<&ChatFile>,
    sticker: Option<&Sticker>,
) -> bool {
    let attached = picture || file.is_some();
    match sticker {
        Some(sticker) => sticker.valid() && !attached && text.is_empty(),
        None => {
            !(picture && file.is_some())
                && file.is_none_or(ChatFile::valid)
                && ((attached && text.is_empty()) || valid_chat(text))
        }
    }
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
        assert!(valid_say("", true, None, None));
        assert!(!valid_say("", false, None, None));
        assert!(!valid_say(" ", true, None, None));
        assert!(valid_say("hi", true, None, None));
        let file = |size| ChatFile {
            hash: Hash([1; 32]),
            name: "a.zip".into(),
            size,
        };
        assert!(valid_say("", false, Some(&file(1)), None));
        assert!(valid_say("hi", false, Some(&file(1)), None));
        assert!(!valid_say("", false, Some(&file(0)), None), "an empty file");
        assert!(
            !valid_say("", true, Some(&file(1)), None),
            "a picture and a file"
        );
    }

    #[test]
    fn a_sticker_is_a_message_of_its_own() {
        let sticker = |width, height| Sticker {
            hash: Hash([1; 32]),
            width,
            height,
        };
        let file = ChatFile {
            hash: Hash([2; 32]),
            name: "a.zip".into(),
            size: 1,
        };
        let some = sticker(320, 1);
        assert!(valid_say("", false, None, Some(&some)));
        assert!(!valid_say("hi", false, None, Some(&some)), "a text");
        assert!(!valid_say("", true, None, Some(&some)), "a picture");
        assert!(!valid_say("", false, Some(&file), Some(&some)), "a file");
        for (width, height) in [(0, 1), (1, 0), (321, 1), (1, 321)] {
            assert!(!valid_say("", false, None, Some(&sticker(width, height))));
        }
        let chat = Chat {
            text: String::new(),
            mentions: Vec::new(),
            file: None,
            sticker: Some(some),
            ..worst_chat(1, MAX_CHAT_CHARS, 1)
        };
        assert!(chat.whole());
        assert_eq!(chat.blobs().collect::<Vec<_>>(), [some.hash]);
        let said = chat.excerpt().unwrap();
        assert!(said.sticker && !said.picture && said.text.is_empty());
        let mut recalled = chat.clone();
        recalled.recall(RecalledBy::Author);
        assert_eq!(recalled.sticker, None);
        let invokes = Chat {
            command: Some(Invoke {
                bot: UserId([1; 32]),
                name: "roll".into(),
            }),
            ..chat
        };
        assert!(!invokes.whole());
    }

    #[test]
    fn a_full_set_of_stickers_fits_one_message() {
        let sticker = Sticker {
            hash: Hash([0xff; 32]),
            width: u16::MAX,
            height: u16::MAX,
        };
        let news = ServerMsg::Stickers(vec![sticker; MAX_STICKERS]);
        assert!(fits(&news));
    }

    #[test]
    fn a_file_name_keeps_what_every_device_takes() {
        for name in [
            "报告 v2.pdf",
            ".bashrc",
            "👩\u{200D}💻.png",
            "Screen\u{202F}Shot.png",
        ] {
            assert_eq!(safe_file_name(name), name);
        }
        assert_eq!(
            safe_file_name(r#"a/b\c<d>e:f"g|h?i*j"#),
            "a_b_c_d_e_f_g_h_i_j"
        );
        assert_eq!(safe_file_name("invoice\u{202E}fdp.exe"), "invoice_fdp.exe");
        assert_eq!(safe_file_name("a\u{200B}\u{2066}\n.txt"), "a___.txt");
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

    /// Whatever Steam names a game, `Game::new` makes a name that holds or
    /// no game.
    #[test]
    fn a_game_takes_names_that_show_on_one_line() {
        let game = |name: &str| Game::new(570, name, None).map(|g| g.name);
        let is = |name: &str| Some(name.to_owned());
        assert_eq!(game("Tom Clancy's Siege® X"), is("Tom Clancy's Siege® X"));
        assert_eq!(game(" Dota\t\n 2\u{0} "), is("Dota 2"));
        assert_eq!(game("Do\u{200B}ta\u{202E} 2"), is("Dota 2"));
        let long = format!("{} z", "名".repeat(MAX_GAME_NAME_CHARS - 1));
        assert_eq!(game(&long), is(&"名".repeat(MAX_GAME_NAME_CHARS - 1)));
        for blank in ["", " \n", "\u{200B}", "\u{2800}"] {
            assert_eq!(game(blank), None, "{blank:?}");
        }
        assert!(Game::new(0, "Dota 2", None).is_none());
        assert!(Game::new(1 << 31, "a shortcut", None).is_none());
        let zh = |zh| Game::new(570, "Dota 2", Some(zh)).unwrap().name_zh;
        assert_eq!(zh("刀塔\n2").as_deref(), Some("刀塔 2"));
        assert_eq!(zh(" "), None);
    }

    /// A peer before the pictures of games reads the same game without
    /// them, as it reads one that has none.
    #[test]
    fn an_older_peer_reads_a_game_without_its_pictures() {
        let bare = Game::new(570, "Dota 2", Some("刀塔 2")).unwrap();
        let game = Game {
            icon: Some(Hash([1; 32])),
            wide: Some(Hash([2; 32])),
            ..bare.clone()
        };
        let msg = |game: &Game| ServerMsg::Playing {
            id: UserId([1; 32]),
            playing: Some(game.clone()),
        };
        let bytes = |game, rev| wire::to_vec(&msg(game), rev).unwrap();
        for rev in PLAYING_REV..GAME_ART_REV {
            assert!(msg(&game).holds(rev));
            assert_eq!(bytes(&game, rev), bytes(&bare, rev), "{rev}");
        }
        assert_ne!(bytes(&game, GAME_ART_REV), bytes(&bare, GAME_ART_REV));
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

    fn worst_chat(seq: u64, chars: usize, size: usize) -> Chat {
        Chat {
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
            bot: true,
            // A message that invokes a command holds no file; the test
            // checks the file is the longer.
            command: None,
            reply: None,
            recalled: None,
            // Shorter than a file, which it never comes with.
            sticker: None,
        }
    }

    /// `worst_chat` with the longest quote the server builds.
    fn worst_reply(seq: u64, chars: usize, size: usize) -> Chat {
        Chat {
            reply: Some(Quote {
                seq: u64::MAX,
                said: worst_chat(1, MAX_CHAT_CHARS, size).excerpt(),
            }),
            ..worst_chat(seq, chars, size)
        }
    }

    fn worst_presence(seq: u64) -> Presence {
        let spot = Some(Spot {
            channel: ChannelId(u32::MAX),
            voice: true,
        });
        Presence {
            seq,
            user: UserId([0xff; 32]),
            name: "\u{10ffff}".repeat(MAX_NAME_CHARS),
            color: Color::new(Color::COUNT - 1).unwrap(),
            at: u64::MAX,
            from: spot,
            to: spot,
        }
    }

    #[test]
    fn a_full_history_and_a_full_page_fit_one_message() {
        assert!(fits(&ServerMsg::Chat {
            channel: ChannelId(u32::MAX),
            chat: worst_chat(1, MAX_CHAT_CHARS, usize::from(u16::MAX) * 100),
        }));
        let old_chat = worst_chat(1, 500, 8 * 1024 * 1024);
        let invoking = Chat {
            file: None,
            command: Some(Invoke {
                bot: UserId([0xff; 32]),
                name: "z".repeat(MAX_COMMAND_NAME),
            }),
            ..old_chat.clone()
        };
        let size = |c: &Chat| wire::to_vec(c, WIRE_REV).unwrap().len();
        assert!(size(&invoking) < size(&old_chat));
        let read = ChannelRead {
            channel: ChannelId(u32::MAX),
            last: u64::MAX,
            read: u64::MAX,
            tail: u64::MAX,
        };
        assert!(fits(&ServerMsg::History {
            channel: ChannelId(u32::MAX),
            chats: vec![old_chat.clone(); HISTORY],
            events: Vec::new(),
        }));
        assert!(fits(&ServerMsg::History {
            channel: ChannelId(u32::MAX),
            chats: vec![worst_reply(1, 300, crate::blob::MAX_FILE); HISTORY],
            events: Vec::new(),
        }));
        assert!(fits(&ServerMsg::Page {
            channel: ChannelId(u32::MAX),
            before: u64::MAX,
            chats: vec![old_chat.clone(); PAGE],
            start: true,
            events: Vec::new(),
        }));
        assert!(fits(&ServerMsg::History {
            channel: ChannelId(u32::MAX),
            chats: Vec::new(),
            events: vec![worst_presence(1); PRESENCE_LINES],
        }));
        let news = ServerMsg::Presence {
            channel: ChannelId(u32::MAX),
            presence: worst_presence(1),
        };
        assert!(fits(&news));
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
            .map(|seq| worst_reply(seq, MAX_CHAT_CHARS, crate::blob::MAX_FILE))
            .collect();
        let history = ServerMsg::History {
            channel: ChannelId(u32::MAX),
            chats: long_chats.clone(),
            events: Vec::new(),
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
            events: Vec::new(),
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

    /// A history too long for one message loses its oldest lines, of
    /// either kind, so what stays holds every line between its first and
    /// the newest; a peer before revision 5 hears of no presence line.
    #[test]
    fn a_long_history_keeps_its_newest_lines_whole() {
        // Odd seqs are messages, even ones presence lines.
        let chats: Vec<_> = (0..HISTORY as u64)
            .map(|i| worst_reply(2 * i + 1, MAX_CHAT_CHARS, crate::blob::MAX_FILE))
            .collect();
        let events: Vec<_> = (0..HISTORY as u64)
            .map(|i| worst_presence(2 * i + 2))
            .collect();
        let history = ServerMsg::History {
            channel: ChannelId(1),
            chats: chats.clone(),
            events,
        };
        let packed = history.readable_at(WIRE_REV).unwrap().into_owned();
        assert!(fits(&packed));
        let left = MAX_MESSAGE - size_at(&packed, WIRE_REV);
        assert!(left < size_at(&chats[0], WIRE_REV), "one more message fits");
        let ServerMsg::History { chats, events, .. } = packed else {
            panic!("not History");
        };
        let mut seqs: Vec<u64> = chats.iter().map(|c| c.seq).collect();
        seqs.extend(events.iter().map(|e| e.seq));
        seqs.sort();
        let newest = 2 * HISTORY as u64;
        assert!(seqs.len() < 2 * HISTORY, "some went");
        assert_eq!(
            seqs,
            (newest + 1 - seqs.len() as u64..=newest).collect::<Vec<_>>()
        );

        let news = ServerMsg::Presence {
            channel: ChannelId(1),
            presence: worst_presence(1),
        };
        assert!(news.readable_at(PRESENCE_REV - 1).is_none());
        assert!(news.readable_at(PRESENCE_REV).is_some());
    }

    #[test]
    fn a_reply_shows_one_line_of_its_original() {
        let said = |text: &str, file: Option<&str>| {
            let chat = Chat {
                text: text.into(),
                mentions: Vec::new(),
                file: file.map(|name| ChatFile {
                    hash: Hash([1; 32]),
                    name: name.into(),
                    size: 1,
                }),
                ..worst_chat(1, MAX_CHAT_CHARS, 1)
            };
            let excerpt = chat.excerpt().unwrap();
            (excerpt.text, excerpt.file)
        };
        assert_eq!(said("\n \n  hi \nthere", None), ("hi".into(), None));
        let long = "名".repeat(EXCERPT_CHARS);
        let name = "a".repeat(EXCERPT_CHARS);
        assert_eq!(said(&format!("{long}名"), None), (long, None));
        assert_eq!(
            said("", Some(&format!("{name}.zip"))),
            (String::new(), Some(name))
        );
    }

    /// The quote names whom a reply calls on: the author of its original,
    /// but not the replier themselves, and no one once that is recalled.
    #[test]
    fn a_reply_names_the_author_of_its_original() {
        let [ann, bob, cy] = [1, 2, 3].map(|n| UserId([n; 32]));
        let from = |from| Chat {
            from,
            mentions: Vec::new(),
            ..worst_chat(1, MAX_CHAT_CHARS, 1)
        };
        let reply = |by, to: &Chat| Chat {
            reply: Some(Quote {
                seq: to.seq,
                said: to.excerpt(),
            }),
            ..from(by)
        };
        let named = |chat: &Chat| [ann, bob, cy].map(|id| chat.names(id));
        let mut original = from(ann);
        assert_eq!(named(&reply(bob, &original)), [true, false, false]);
        assert_eq!(named(&reply(ann, &original)), [false; 3], "to oneself");
        original.recall(RecalledBy::Admin);
        assert_eq!(named(&reply(bob, &original)), [false; 3], "recalled");
        assert_eq!(named(&worst_chat(1, MAX_CHAT_CHARS, 1)), [false; 3]);
    }

    /// A recalled message holds nothing it said, and one that claims both
    /// is not whole.
    #[test]
    fn a_recalled_message_says_nothing() {
        let said = worst_reply(7, MAX_CHAT_CHARS, 1);
        assert!(said.whole());
        let hash = Hash([1; 32]);
        let mut recalled = Chat {
            image: Some(Picture {
                full: hash,
                thumb: hash,
                width: 1,
                height: 1,
            }),
            sticker: Some(Sticker {
                hash,
                width: 1,
                height: 1,
            }),
            command: Some(Invoke {
                bot: UserId([1; 32]),
                name: "roll".into(),
            }),
            ..said.clone()
        };
        recalled.recall(RecalledBy::Author);
        assert!(recalled.whole());
        assert_eq!(recalled.excerpt(), None);
        let both = Chat {
            recalled: Some(RecalledBy::Author),
            ..said.clone()
        };
        assert!(!both.whole());
        let left = Chat {
            text: String::new(),
            mentions: Vec::new(),
            file: None,
            reply: None,
            ..both
        };
        assert_eq!(recalled, left);
    }

    /// A peer before revision 8 gets no recalled message, no word of a
    /// recall, no sticker, and a reply as a plain message.
    #[test]
    fn an_older_peer_hears_of_no_recall_or_sticker_and_reads_a_reply_as_plain_text() {
        let old = RECALL_REV - 1;
        let channel = ChannelId(1);
        let kept = worst_reply(1, MAX_MENTIONS * 2 + 1, 1);
        let mut gone = kept.clone();
        gone.seq = 2;
        gone.recall(RecalledBy::Author);
        let sticker = Sticker {
            hash: Hash([1; 32]),
            width: 320,
            height: 240,
        };
        let stuck = Chat {
            seq: 3,
            text: String::new(),
            mentions: Vec::new(),
            file: None,
            sticker: Some(sticker),
            ..kept.clone()
        };
        let posted = |chat: &Chat| Posted {
            channel,
            chat: chat.clone(),
        };
        let lists = |chats: Vec<Chat>| {
            [
                ServerMsg::History {
                    channel,
                    chats: chats.clone(),
                    events: Vec::new(),
                },
                ServerMsg::Page {
                    channel,
                    before: 9,
                    chats: chats.clone(),
                    start: true,
                    events: Vec::new(),
                },
                ServerMsg::Unread {
                    channels: Vec::new(),
                    mentions: chats.iter().map(posted).collect(),
                },
            ]
        };
        let both = lists(vec![kept.clone(), gone.clone(), stuck.clone()]);
        for (full, left) in both.iter().zip(lists(vec![kept.clone()])) {
            assert_eq!(full.readable_at(old).unwrap().into_owned(), left);
            assert_eq!(&*full.readable_at(RECALL_REV).unwrap(), full);
        }
        for chat in [gone, stuck] {
            let news = ServerMsg::Chat { channel, chat };
            assert_eq!(news.readable_at(old), None);
        }
        assert_eq!(ServerMsg::Stickers(vec![sticker]).readable_at(old), None);
        let news = ServerMsg::Recalled {
            recalls: Vec::new(),
            newest: 1,
            cut: false,
        };
        assert_eq!(news.readable_at(old), None);
        let read: Chat = wire::from_slice(&wire::to_vec(&kept, old).unwrap(), old).unwrap();
        assert_eq!(
            read,
            Chat {
                reply: None,
                ..kept
            }
        );
    }

    #[test]
    fn the_most_recalls_a_login_hears_of_fit_one_message() {
        let recall = Recall {
            channel: ChannelId(u32::MAX),
            seq: u64::MAX,
            by: RecalledBy::Admin,
            last: u64::MAX,
        };
        let news = ServerMsg::Recalled {
            recalls: vec![recall; KEPT_RECALLS],
            newest: u64::MAX,
            cut: false,
        };
        assert!(fits(&news));
    }

    /// From revision 2 a login hears of every mention up to
    /// `KEPT_MENTIONS`, in order, in messages that each fit and name every
    /// channel; an older peer hears of the newest `UNREAD_MENTIONS` in one.
    #[test]
    fn every_unread_mention_splits_into_messages_that_fit() {
        let read = ChannelRead {
            channel: ChannelId(u32::MAX),
            last: u64::MAX,
            read: u64::MAX,
            tail: u64::MAX,
        };
        let channels = vec![read; MAX_KEPT_CHANNELS];
        let posted = |seq, chars| Posted {
            channel: ChannelId(u32::MAX),
            chat: worst_reply(seq, chars, crate::blob::MAX_FILE),
        };
        let split = |mentions: &[Posted]| {
            let parts = ServerMsg::unread(channels.clone(), mentions.to_vec(), WIRE_REV);
            let mut heard = Vec::new();
            for part in &parts {
                assert!(fits_at(part, WIRE_REV));
                let ServerMsg::Unread {
                    channels: c,
                    mentions,
                } = part
                else {
                    panic!("not Unread");
                };
                assert_eq!(c, &channels);
                assert!(mentions.len() <= UNREAD_MENTIONS);
                heard.extend(mentions.iter().cloned());
            }
            assert_eq!(heard, mentions, "every one, in order");
            parts.len()
        };
        let long: Vec<_> = (1..=KEPT_MENTIONS as u64)
            .map(|seq| posted(seq, MAX_CHAT_CHARS))
            .collect();
        let n = split(&long);
        assert!(n <= UNREAD_PARTS, "{n}");
        let short: Vec<_> = (1..=KEPT_MENTIONS as u64)
            .map(|seq| posted(seq, 2 * MAX_MENTIONS + 1))
            .collect();
        assert_eq!(split(&short), KEPT_MENTIONS.div_ceil(UNREAD_MENTIONS));
        assert_eq!(split(&[]), 1, "the channels go all the same");

        let older = ServerMsg::unread(channels.clone(), long.clone(), UNREAD_SPLIT - 1);
        let newest = long[KEPT_MENTIONS - UNREAD_MENTIONS..].to_vec();
        assert_eq!(
            older,
            [ServerMsg::Unread {
                channels,
                mentions: newest
            }]
        );
    }

    /// A peer before revision 3 sees a user out of voice as muted and
    /// deafened, and hears nothing of availability; a peer of 3 reads both.
    #[test]
    fn an_older_peer_sees_a_user_out_of_voice_as_muted_and_deafened() {
        let off = VoiceState {
            muted: false,
            deafened: false,
            off: true,
        };
        let id = UserId([1; 32]);
        let state = ServerMsg::State { id, state: off };
        let deaf = VoiceState {
            muted: true,
            deafened: true,
            off: true,
        };
        let seen = |msg: &ServerMsg, rev| msg.readable_at(rev).map(Cow::into_owned);
        assert_eq!(seen(&state, 2), Some(ServerMsg::State { id, state: deaf }));
        assert_eq!(seen(&state, 3), Some(state.clone()));
        let on = ServerMsg::State {
            id,
            state: VoiceState::default(),
        };
        assert_eq!(seen(&on, 2), Some(on.clone()));
        let away = ServerMsg::Availability {
            id,
            availability: Availability::Away,
            note: None,
        };
        assert_eq!(seen(&away, 2), None);
        assert_eq!(seen(&away, 3), Some(away.clone()));
    }

    /// The worst case: every user online with the longest name, and
    /// `MAX_KEPT_CHANNELS` channels of the longest name. The Welcome splits,
    /// each message fits, and every user arrives in order.
    #[test]
    fn a_full_online_list_and_channel_list_split_into_messages_that_fit() {
        let longest = "\u{1F600}".repeat(MAX_NAME_CHARS);
        let longest_game = "\u{1F600}".repeat(MAX_GAME_NAME_CHARS);
        let user = |n: u32| User {
            id: UserId([0xff; 32]),
            name: longest.clone(),
            voice: VoiceId(u32::MAX - n),
            channel: ChannelId(u32::MAX),
            state: VoiceState {
                muted: true,
                deafened: true,
                off: true,
            },
            avatar: Some(Hash([0xee; 32])),
            admin: true,
            color: Color(Color::COUNT - 1),
            silenced: true,
            bot: true,
            availability: Availability::Busy,
            note: Some(longest.clone()),
            playing: Some(Game {
                app: u32::MAX,
                name: longest_game.clone(),
                name_zh: Some(longest_game.clone()),
                icon: Some(Hash([0xbb; 32])),
                wide: Some(Hash([0xaa; 32])),
            }),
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
            max_file: Some(u32::MAX),
        };
        let users: Vec<User> = (0..MAX_ONLINE as u32).map(user).collect();
        for channels in [1, MAX_CHANNELS, MAX_KEPT_CHANNELS] {
            let msgs = crate::ExtEvent::welcome(
                UserId([0xff; 32]),
                Scopes(u32::MAX),
                server(channels),
                users.clone(),
                WIRE_REV,
            );
            assert!(
                msgs.iter().all(|m| fits_at(m, WIRE_REV)),
                "{channels} channels"
            );
            assert!(msgs.len() <= WELCOME_PARTS);
            let crate::ExtEvent::Welcome {
                users: first, more, ..
            } = &msgs[0]
            else {
                panic!("no Welcome first")
            };
            assert_eq!(usize::from(*more), msgs.len() - 1);
            let mut all = first.clone();
            for msg in &msgs[1..] {
                let crate::ExtEvent::Online(more) = msg else {
                    panic!("{msg:?}")
                };
                all.extend(more.iter().cloned());
            }
            assert_eq!(all, users, "{channels} channels, to an extension");
            for rev in MIN_PEER_REV..=WIRE_REV {
                let msgs = ServerMsg::welcome(users.clone(), server(channels), voice.clone(), rev);
                assert!(msgs.iter().all(|m| fits_at(m, rev)), "{channels} channels");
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

    /// A server that does not say its largest file takes `MAX_FILE`, and
    /// none takes more.
    #[test]
    fn a_server_takes_files_within_its_limit_and_max_file() {
        let info = |max_file| ServerInfo {
            max_file,
            ..ServerInfo::default()
        };
        assert_eq!(info(None).max_file(), MAX_FILE);
        assert_eq!(info(Some(4 << 20)).max_file(), 4 << 20);
        assert_eq!(info(Some(u32::MAX)).max_file(), MAX_FILE);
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
    fn a_full_extension_list_fits_one_message() {
        let longest = "\u{1F600}".repeat(MAX_NAME_CHARS);
        let extension = ExtensionInfo {
            id: UserId([0xff; 32]),
            name: longest.clone(),
            avatar: Some(Hash([0xff; 32])),
            version: longest,
            wants: Scopes(u32::MAX),
            grant: Scopes(u32::MAX),
            decided: Scopes(u32::MAX),
            enabled: true,
            online: true,
            by: Some(UserId([0xff; 32])),
            at: u64::MAX,
            new_name: Some("\u{1F600}".repeat(MAX_NAME_CHARS)),
            about: String::new(),
            commands: Vec::new(),
        };
        let list = ServerMsg::Extensions(vec![extension.clone(); MAX_EXTENSIONS]);
        assert!(fits(&list));
        // The most bytes `check_commands` lets through: in the longest
        // characters, and the most of the bound's length prefixes.
        let emoji = |n: usize| "\u{1F600}".repeat(n);
        let command = |i: usize| Command {
            name: format!("{i:z>MAX_COMMAND_NAME$}"),
            args: emoji(MAX_ARGS_CHARS),
            about: emoji(MAX_COMMAND_ABOUT_CHARS),
        };
        let mut commands: Vec<_> = (0..MAX_COMMANDS).map(command).collect();
        let mut about = emoji(MAX_ABOUT_CHARS);
        bound_commands(&mut about, &mut commands);
        assert_eq!(check_commands(&about, &commands), Ok(()));
        assert!(commands_bytes(&about, &commands) > MAX_COMMANDS_BYTES - 300);
        let full = ExtensionInfo {
            about,
            commands,
            ..extension
        };
        let list = ServerMsg::Extensions(vec![full; MAX_EXTENSIONS]);
        assert!(fits(&list));
    }

    /// A revision-2 session never hears of extensions: the messages would
    /// not encode for it.
    #[test]
    fn an_older_session_reads_no_extension_messages() {
        let link = ServerMsg::ExtensionLink {
            token: Token([1; 16]),
            expires: 1,
            addr: None,
        };
        for msg in [ServerMsg::Extensions(Vec::new()), link] {
            assert!(msg.readable_at(EXTENSIONS_REV - 1).is_none());
            assert!(msg.readable_at(EXTENSIONS_REV).is_some());
        }
    }

    fn command(name: &str, args: &str, about: &str) -> Command {
        Command {
            name: name.into(),
            args: args.into(),
            about: about.into(),
        }
    }

    #[test]
    fn commands_hold_their_bounds() {
        let roll = command("roll", "[NdM]", "掷骰子，默认 1d6");
        assert_eq!(check_commands("", &[]), Ok(()));
        assert_eq!(
            check_commands("掷骰子", std::slice::from_ref(&roll)),
            Ok(())
        );
        let long = "名".repeat(MAX_ABOUT_CHARS);
        assert_eq!(check_commands(&long, &[]), Ok(()));
        for about in [long + "名", "a\nb".into(), " a".into(), "\u{200B}".into()] {
            assert_eq!(check_commands(&about, &[]), Err(CommandsFault::About));
        }
        let fault = |c: Command| check_commands("", &[roll.clone(), c]);
        let at = |f| Err(CommandsFault::Command(1, f));
        assert_eq!(fault(command(&"a".repeat(24), "", "")), Ok(()));
        assert_eq!(fault(command("a_0-z", "", "")), Ok(()));
        for name in ["", "Roll", "r oll", "掷", "/roll", &"a".repeat(25)] {
            assert_eq!(
                fault(command(name, "", "")),
                at(CommandFault::Name),
                "{name}"
            );
        }
        let args = "a".repeat(MAX_ARGS_CHARS + 1);
        assert_eq!(fault(command("a", &args, "")), at(CommandFault::Args));
        let about = "a".repeat(MAX_COMMAND_ABOUT_CHARS + 1);
        assert_eq!(fault(command("a", "", &about)), at(CommandFault::About));
        assert_eq!(fault(command("a", "", "x\ty")), at(CommandFault::About));
        assert_eq!(fault(roll.clone()), Err(CommandsFault::Repeated(1)));
        let many: Vec<_> = (0..=MAX_COMMANDS)
            .map(|i| command(&i.to_string(), "", ""))
            .collect();
        assert_eq!(check_commands("", &many[1..]), Ok(()));
        assert_eq!(check_commands("", &many), Err(CommandsFault::TooMany));
        let wide = |i: usize| command(&i.to_string(), &"\u{1F600}".repeat(32), &"名".repeat(30));
        let wide: Vec<_> = (0..MAX_COMMANDS).map(wide).collect();
        assert_eq!(check_commands("", &wide), Err(CommandsFault::TooLong));
    }

    /// A server keeps what holds the bounds and cuts or drops the rest, so
    /// a link never fails for them.
    #[test]
    fn bounding_keeps_what_holds_and_drops_the_rest() {
        let roll = command("roll", "[NdM]", "掷骰子");
        let mut about = format!("{} \n", "名".repeat(MAX_ABOUT_CHARS - 1));
        let mut commands = vec![
            command("Bad", "", ""),
            roll.clone(),
            command("roll", "", "again"),
            command("flip", "", &"a".repeat(MAX_COMMAND_ABOUT_CHARS + 1)),
            command("flip", "", ""),
        ];
        bound_commands(&mut about, &mut commands);
        assert_eq!(about, "名".repeat(MAX_ABOUT_CHARS - 1));
        assert_eq!(commands, [roll, command("flip", "", "")]);
        let mut about = "a\nb".to_owned();
        bound_commands(&mut about, &mut commands);
        assert_eq!(about, "");
        let wide = |i: usize| command(&i.to_string(), &"\u{1F600}".repeat(32), &"名".repeat(30));
        let mut commands: Vec<_> = (0..MAX_COMMANDS + 2).map(wide).collect();
        bound_commands(&mut about, &mut commands);
        assert_eq!(check_commands(&about, &commands), Ok(()));
        assert_eq!(commands[0], wide(0));
        assert!(commands.len() < MAX_COMMANDS);
        let short = |i: usize| command(&i.to_string(), "", "");
        let mut commands: Vec<_> = (0..=MAX_COMMANDS).map(short).collect();
        bound_commands(&mut about, &mut commands);
        assert_eq!(commands, (0..MAX_COMMANDS).map(short).collect::<Vec<_>>());
    }

    #[test]
    fn a_text_invokes_the_name_after_its_slash() {
        assert_eq!(invoked("/roll 2d20"), Some(("roll", "2d20")));
        assert_eq!(invoked("/roll"), Some(("roll", "")));
        assert_eq!(invoked("/roll\n 2d20  "), Some(("roll", "2d20")));
        assert_eq!(invoked("/roll2d20"), Some(("roll2d20", "")));
        for text in ["roll", " /roll", "/", "/ roll", "hi /roll"] {
            assert_eq!(invoked(text), None, "{text}");
        }
    }

    /// A revision-3 peer never sees what bots say they do, nor the command
    /// a message invokes: they do not encode for it.
    #[test]
    fn a_revision_3_peer_never_sees_commands() {
        let invoke = Invoke {
            bot: UserId([5; 32]),
            name: "roll".into(),
        };
        let say = ClientMsg::Say {
            say_id: SayId([1; 6]),
            text: "/roll".into(),
            mentions: vec![],
            image: None,
            file: None,
            channel: None,
            command: Some(invoke),
            reply: None,
            sticker: None,
        };
        let plain: ClientMsg = wire::from_slice(&wire::to_vec(&say, 3).unwrap(), 3).unwrap();
        let ClientMsg::Say { command: sent, .. } = plain else {
            panic!("{plain:?}")
        };
        assert_eq!(sent, None);
        let wants = Wants {
            api: 1,
            version: "1".into(),
            scopes: Scopes::ALL,
            about: "掷骰子".into(),
            commands: vec![command("roll", "", "")],
        };
        let read: Wants = wire::from_slice(&wire::to_vec(&wants, 3).unwrap(), 3).unwrap();
        assert_eq!((read.about.as_str(), read.commands.len()), ("", 0));
        assert_eq!(read.scopes, Scopes::ALL);
        let at_4: Wants = wire::from_slice(&wire::to_vec(&wants, 4).unwrap(), 4).unwrap();
        assert_eq!(at_4, wants);
        // A server of revision 3 keeps only the scopes it knows.
        let at_3 = Scopes::ALL - Scopes::CHAT_COMMANDS - Scopes::PRESENCE_READ;
        assert_eq!(at_3, Scopes(0b1111));
        assert_eq!(Scopes::shown_at(3), at_3);
        assert_eq!(Scopes::shown_at(4), Scopes::ALL - Scopes::PRESENCE_READ);
        assert_eq!(Scopes::shown_at(PRESENCE_REV), Scopes::ALL);
    }

    #[test]
    fn scopes_keep_only_the_bits_this_build_knows() {
        let chat = Scopes::CHAT_MENTIONS | Scopes::CHAT_READ | Scopes::CHAT_WRITE;
        let all = Scopes::PRESENCE | chat | Scopes::CHAT_COMMANDS | Scopes::PRESENCE_READ;
        assert_eq!(all, Scopes::ALL);
        assert_eq!(Scopes(u32::MAX).known(), Scopes::ALL);
        assert!(Scopes::ALL.contains(Scopes::CHAT_READ));
        assert!(!Scopes::PRESENCE.contains(Scopes::ALL));
        assert!(Scopes::PRESENCE.contains(Scopes::NONE));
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
