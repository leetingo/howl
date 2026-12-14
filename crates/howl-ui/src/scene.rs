//! What the window shows, derived from the core's blocks: plain functions,
//! so the rules of the design are tested without a window.

use std::collections::HashSet;

use howl_client::{
    Audio, AudioDevice, AudioDirection, AudioError, Color, Delivery, Denied, Failure, LEVEL_FLOOR,
    MAX_DB, MIN_DB, Member, MemberInfo, Message, MicLevel, Names, Notice, NoticeKind, Older,
    Refusal, Room, Server, ServerKey, Settings, Status, Threshold, Transmit, UserId,
};
use howl_client::{Ban, BanTarget, Channel, ChannelId, Chat, DeviceKind, DeviceName};
use pinyin::ToPinyin;

use crate::language::Word;
use crate::{strings, theme};

mod talk;
mod voice;
pub use talk::*;
pub use voice::*;

/// A member's one voice mark. The design shows only the strongest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    None,
    Speaking,
    MicOff,
    SoundOff,
    /// An admin muted them for everyone, whatever their own state.
    Silenced,
}

impl Mark {
    /// `me` is this user's own state and the server `m` is on, when `m` is
    /// this user: the server's copy lags until it echoes. The microphone
    /// reaches at most the one server the core names, so on any other this
    /// user is muted.
    pub fn of(m: &Member, me: Option<(&Settings, ServerKey)>) -> Mark {
        let (muted, sound_off) = me.map_or((m.muted, m.deafened), |(s, server)| {
            (s.talking_to != Some(server), s.sound_off)
        });
        if m.silenced {
            Mark::Silenced
        } else if sound_off {
            Mark::SoundOff
        } else if muted {
            Mark::MicOff
        } else if m.speaking {
            Mark::Speaking
        } else {
            Mark::None
        }
    }

    /// The mark of `m` on `server`: uses the core's `settings` when `m` is
    /// this user, so a mute shows before the server echoes it, and mutes
    /// them on any server the microphone does not reach.
    pub fn in_server(server: &Server, m: &Member, settings: Option<&Settings>) -> Mark {
        let own = server.room.as_ref().is_some_and(|r| r.me == m.id);
        Mark::of(m, own.then(|| settings.map(|s| (s, server.key))).flatten())
    }

    /// What assistive technology reads after the name; the screen shows an
    /// icon instead.
    pub fn spoken(self) -> Option<Word> {
        match self {
            Mark::None => None,
            Mark::Speaking => Some(strings::SPEAKING),
            Mark::MicOff => Some(strings::MIC_OFF),
            Mark::SoundOff => Some(strings::SOUND_IS_OFF),
            Mark::Silenced => Some(strings::SILENCED),
        }
    }
}

/// What follows a name and never truncates: the suffix that tells it from
/// another person of the same name, and `（你）` on this user.
pub fn name_tail(suffix: Option<&str>, you: bool) -> String {
    let mut t = suffix.map(|s| format!(" {s}")).unwrap_or_default();
    if you {
        t.push_str(strings::YOU.get());
    }
    t
}

/// A name as people hear it or read it whole: the name, then its tail.
pub fn full_name(name: &str, suffix: Option<&str>, you: bool) -> String {
    name.to_owned() + &name_tail(suffix, you)
}

/// What assistive technology reads for a member: name, admin role when
/// present, and voice mark when present.
pub fn spoken_member(name: &str, admin: bool, mark: Mark) -> String {
    let mut parts = vec![name];
    if admin {
        parts.push(strings::ADMIN.get());
    }
    if let Some(state) = mark.spoken() {
        parts.push(state.get());
    }
    strings::spoken(&parts)
}

/// The one character an avatar shows: the first, upper case, except that a
/// two-character Chinese name led by a familiar prefix shows its second.
/// Spaces around a name being typed show nothing.
pub fn initial(name: &str) -> String {
    let mut chars = name.trim().chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let rest: Vec<char> = chars.collect();
    let han = |c: char| ('\u{4E00}'..='\u{9FFF}').contains(&c);
    if let [second] = rest[..]
        && matches!(first, '阿' | '老' | '小' | '大')
        && han(second)
    {
        return second.to_string();
    }
    first.to_uppercase().collect()
}

pub fn me(room: &Room) -> Option<&Member> {
    room.members.iter().find(|m| m.id == room.me)
}

/// Puts people in the order every list shows them: by name, then by id.
/// The server lists them in no set order, so a list in its order would
/// reshuffle after each reconnect.
pub fn in_order(members: &mut [Member]) {
    members.sort_by_cached_key(|m| (name_key(&m.name), m.id.0));
}

/// Where a name sorts: each Chinese character by its pinyin, every other
/// letter in lower case, so Chinese and Latin names share one order, as
/// 阿岚, Bob, 老陈.
fn name_key(name: &str) -> String {
    let mut key = String::with_capacity(name.len());
    for c in name.chars() {
        match c.to_pinyin() {
            Some(p) => key.push_str(p.plain()),
            None => key.extend(c.to_lowercase()),
        }
    }
    key
}

pub fn is_admin(room: &Room) -> bool {
    me(room).is_some_and(|m| m.admin)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PersonAction {
    GrantAdmin,
    RevokeAdmin,
    /// Mutes them for everyone, until an admin lifts it.
    Silence,
    Unsilence,
    /// Ends their call; they stay a member.
    Kick,
    Remove,
    /// With `ip`, new links from the address the person last came from
    /// stay out too: the confirm's `also`.
    Ban {
        ip: bool,
    },
}

impl PersonAction {
    pub fn label(self) -> Word {
        match self {
            PersonAction::GrantAdmin => strings::GRANT_ADMIN,
            PersonAction::RevokeAdmin => strings::REVOKE_ADMIN,
            PersonAction::Silence => strings::SILENCE,
            PersonAction::Unsilence => strings::UNSILENCE,
            PersonAction::Kick => strings::KICK,
            PersonAction::Remove => strings::REMOVE_MEMBER,
            PersonAction::Ban { .. } => strings::BAN_ITEM,
        }
    }

    pub fn is_danger(self) -> bool {
        matches!(
            self,
            PersonAction::Kick | PersonAction::Remove | PersonAction::Ban { .. }
        )
    }

    /// The action to run for the user's `answer` to its `confirm`, if any.
    pub fn answered(self, answer: Answer) -> Option<PersonAction> {
        match (answer, self) {
            (Answer::Cancel, _) => None,
            (Answer::Also, PersonAction::Ban { .. }) => Some(PersonAction::Ban { ip: true }),
            (Answer::Action | Answer::Also, action) => Some(action),
        }
    }

    /// What the user confirms before the action on `name` runs, if
    /// anything: a removal takes a new invite to undo, or on an `open`
    /// server only the address. A kick asks nothing: the person may join
    /// again at once. The `suffix` that tells `name` from
    /// another person's shows here as on their row.
    pub fn confirm(self, name: &str, suffix: Option<&str>, open: bool) -> Option<Confirm> {
        match self {
            PersonAction::Remove => Some(Confirm::plain(
                strings::confirm_remove_title(&full_name(name, suffix, false)),
                if open {
                    strings::CONFIRM_REMOVE_OPEN_DESC
                } else {
                    strings::CONFIRM_REMOVE_DESC
                },
                strings::REMOVE_MEMBER,
            )),
            PersonAction::Ban { .. } => Some(ban_confirm(name, suffix)),
            PersonAction::GrantAdmin
            | PersonAction::RevokeAdmin
            | PersonAction::Silence
            | PersonAction::Unsilence
            | PersonAction::Kick => None,
        }
    }
}

/// A question before a destructive action: the button `action` runs it,
/// and cancelling leaves everything as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirm {
    pub title: String,
    pub description: Word,
    pub action: Word,
    /// A second button that runs the action and more, such as a ban of
    /// the address too.
    pub also: Option<Word>,
}

impl Confirm {
    fn plain(title: String, description: Word, action: Word) -> Self {
        Self {
            title,
            description,
            action,
            also: None,
        }
    }
}

/// Which button of a `Confirm` the user pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Cancel,
    Action,
    Also,
}

impl Answer {
    pub const CANCEL_ID: &'static str = "cancel";
    pub const ACTION_ID: &'static str = "confirm";
    pub const ALSO_ID: &'static str = "also";

    pub fn from_action_id(id: Option<&str>) -> Self {
        match id {
            Some(Self::ACTION_ID) => Self::Action,
            Some(Self::ALSO_ID) => Self::Also,
            _ => Self::Cancel,
        }
    }
}

/// What this user may do to `target` on `server` as an admin, in the
/// menu's order: never mute, kick or remove themselves, kick only
/// someone online, and stop being an admin only while another one is.
/// Only while the server is online, so a dimmed retrying room never
/// offers dead commands. The room's flags win over `target_admin` and
/// `target_silenced`, a member list's, which may be stale.
pub fn person_menu(
    server: &Server,
    target: UserId,
    target_admin: bool,
    target_silenced: bool,
) -> Vec<PersonAction> {
    let Some(room) = server.room.as_ref() else {
        return Vec::new();
    };
    if Phase::of(Some(server)) != Phase::Online || !is_admin(room) {
        return Vec::new();
    }
    let live = room.members.iter().find(|m| m.id == target);
    let mut menu = Vec::new();
    if !live.map_or(target_admin, |m| m.admin) {
        menu.push(PersonAction::GrantAdmin);
    } else if target != room.me || room.rights.drop_admin {
        menu.push(PersonAction::RevokeAdmin);
    }
    if target != room.me {
        menu.push(if live.map_or(target_silenced, |m| m.silenced) {
            PersonAction::Unsilence
        } else {
            PersonAction::Silence
        });
        menu.extend(live.map(|_| PersonAction::Kick));
        menu.extend([PersonAction::Remove, PersonAction::Ban { ip: false }]);
    }
    menu
}

/// The channels an admin may move `target` to, in order: anyone else
/// online, to any channel but theirs, while the server is online.
pub fn move_targets(server: &Server, target: UserId) -> Vec<Channel> {
    let Some(room) = server.room.as_ref() else {
        return Vec::new();
    };
    if Phase::of(Some(server)) != Phase::Online || !is_admin(room) || target == room.me {
        return Vec::new();
    }
    let Some(m) = room.members.iter().find(|m| m.id == target) else {
        return Vec::new();
    };
    (room.channels.iter())
        .filter(|c| c.id != m.channel)
        .cloned()
        .collect()
}

/// One item of an admin's menu on a channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelAction {
    Rename,
    Create,
    Delete,
}

impl ChannelAction {
    pub fn label(self) -> Word {
        match self {
            ChannelAction::Rename => strings::RENAME,
            ChannelAction::Create => strings::NEW_CHANNEL,
            ChannelAction::Delete => strings::DELETE_CHANNEL,
        }
    }

    pub fn is_danger(self) -> bool {
        self == ChannelAction::Delete
    }
}

/// An admin's menu on a channel, destructive items last; empty for
/// anyone else and while the server is not online. 新建频道 and 删除频道
/// show as the server's rules allow them.
pub fn channel_menu(server: &Server) -> Vec<ChannelAction> {
    let Some(room) = server.room.as_ref() else {
        return Vec::new();
    };
    if Phase::of(Some(server)) != Phase::Online || !is_admin(room) {
        return Vec::new();
    }
    let mut menu = vec![ChannelAction::Rename];
    if room.rights.create_channel {
        menu.push(ChannelAction::Create);
    }
    if room.rights.delete_channel {
        menu.push(ChannelAction::Delete);
    }
    menu
}

/// What an admin confirms before `Core::delete_channel`.
pub fn delete_channel_confirm(name: &str) -> Confirm {
    Confirm::plain(
        strings::confirm_delete_channel_title(name),
        strings::CONFIRM_DELETE_CHANNEL_DESC,
        strings::DELETE_CHANNEL,
    )
}

/// The arguments of `Core::place_channel` that take the channel at `from`
/// in `channels` to `to`: the channel, and the one it then goes before
/// (`None`: last). `None` when nothing moves. 上移 is `to = from - 1`,
/// 下移 `to = from + 1`.
pub fn channel_place(
    channels: &[Channel],
    from: usize,
    to: usize,
) -> Option<(ChannelId, Option<ChannelId>)> {
    if from == to || from >= channels.len() || to >= channels.len() {
        return None;
    }
    let mut ids: Vec<ChannelId> = channels.iter().map(|c| c.id).collect();
    let id = ids.remove(from);
    ids.insert(to, id);
    Some((id, ids.get(to + 1).copied()))
}

/// One row of the ban list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BanRow {
    pub target: BanTarget,
    pub name: String,
    /// Under the name, for a ban of an address: the address.
    pub detail: Option<String>,
}

impl BanRow {
    pub fn spoken(&self) -> String {
        match &self.detail {
            Some(detail) => strings::spoken(&[&self.name, detail]),
            None => self.name.clone(),
        }
    }
}

/// The ban list's rows, newest first. A ban of an address names the
/// addresses it covers, as `BanTarget::network` gives them.
pub fn ban_rows(bans: &[Ban]) -> Vec<BanRow> {
    let mut rows: Vec<_> = bans.iter().collect();
    rows.sort_by_key(|b| std::cmp::Reverse(b.at));
    (rows.into_iter())
        .map(|b| BanRow {
            target: b.target,
            name: b.name.clone(),
            detail: (b.target.network()).map(|n| format!("{} {n}", strings::BANNED_ADDRESS)),
        })
        .collect()
}

/// Whether this user sets `target`'s level and 只对我静音: only for
/// another person in the room.
pub fn has_volume(server: &Server, target: UserId) -> bool {
    (server.room.as_ref())
        .is_some_and(|r| target != r.me && r.members.iter().any(|m| m.id == target))
}

/// What membership entries the server menu and the invite key offer for
/// `server`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServerMenu {
    /// Create and copy a member invite link (any online member). The
    /// invite key offers it, not the server menu; a channel's menu offers
    /// it too, for a link that enters that channel.
    pub copy_invite: bool,
    /// Create and copy a single-use admin invite link (online admin only).
    pub copy_admin_invite: bool,
    /// The invite links still open that this user sees, each with 撤销
    /// (any online member).
    pub invites: bool,
    /// Open server settings, with the name and every member, offline
    /// ones too: online admin only.
    pub server_settings: bool,
    /// Open every member, offline ones too, without the settings: any
    /// other online member.
    pub members: bool,
    /// Forget the server on this device, after `remove_server_confirm`:
    /// any saved server, online or not.
    pub remove: bool,
}

pub fn server_menu(server: Option<&Server>) -> ServerMenu {
    let Some(server) = server else {
        return ServerMenu::default();
    };
    let online = Phase::of(Some(server)) == Phase::Online;
    let room = server.room.as_ref();
    let admin = online && room.is_some_and(is_admin);
    ServerMenu {
        copy_invite: online,
        copy_admin_invite: admin,
        invites: online,
        server_settings: admin,
        members: online && !admin,
        remove: true,
    }
}

/// 服务器版本, which every member sees at the end of the server menu and
/// an admin also in the server settings: the build the server named at
/// the last session's start, once there was one.
pub fn server_version(server: Option<&Server>) -> Option<String> {
    let room = server?.room.as_ref()?;
    Some(strings::server_version(room.version))
}

/// What the end of the server menu tells, which no one chooses: where
/// this device reaches the server, then `server_version` once known.
pub fn server_info(server: &Server) -> Vec<String> {
    let address = strings::server_address(&server.addr);
    std::iter::once(address)
        .chain(server_version(Some(server)))
        .collect()
}

/// The question before this device forgets `server`.
pub fn remove_server_confirm(server: &Server) -> Confirm {
    Confirm::plain(
        strings::confirm_remove_server_title(&server.label),
        strings::CONFIRM_REMOVE_SERVER_DESC,
        strings::REMOVE_SERVER,
    )
}

/// What an admin confirms before banning `name`, shown with its `suffix`
/// as on their row: `also` bans the address too.
fn ban_confirm(name: &str, suffix: Option<&str>) -> Confirm {
    Confirm {
        title: strings::confirm_ban_title(&full_name(name, suffix, false)),
        description: strings::CONFIRM_BAN_DESC,
        action: strings::BAN,
        also: Some(strings::BAN_ADDRESS),
    }
}

/// What the user confirms before `Core::trust_again`, which forgets
/// `server` once its address answers with the new key.
pub fn trust_again_confirm(server: &Server) -> Confirm {
    Confirm::plain(
        strings::confirm_trust_again_title(&server.label),
        strings::CONFIRM_TRUST_AGAIN_DESC,
        strings::TRUST_AGAIN,
    )
}

/// Whether the lobby card offers 重新信任: the server answered with
/// another key than the one saved.
pub fn needs_trust(phase: &Phase) -> bool {
    *phase == Phase::Lobby(Some(Refusal::KeyChanged))
}

/// The line under the add form when a server added by its address alone
/// was not reached.
pub fn add_failure_line(failure: Failure) -> Word {
    match failure {
        Failure::Unreachable | Failure::Timeout | Failure::Dropped => strings::ADD_UNREACHABLE,
        Failure::Protocol | Failure::TooSlow => strings::ADD_NOT_HOWL,
    }
}

/// One row of the full server member list (online and offline).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberRow {
    pub id: UserId,
    pub name: String,
    /// Tells `name` from another member's of the same name, online or not.
    pub suffix: Option<String>,
    pub admin: bool,
    /// An admin muted them for everyone.
    pub silenced: bool,
    pub online: bool,
    pub is_me: bool,
    pub color: Color,
    /// When the member's last session started or ended; 0 if unknown.
    pub seen: u64,
}

impl MemberRow {
    /// The name with its suffix, and `（你）` on this user.
    pub fn full_name(&self) -> String {
        full_name(&self.name, self.suffix.as_deref(), self.is_me)
    }

    /// Whether they are online, and if not, when they last were, at
    /// `now_ms`.
    pub fn status(&self, now_ms: u64) -> String {
        if self.online {
            strings::ONLINE.get().to_owned()
        } else if self.seen == 0 {
            strings::OFFLINE.get().to_owned()
        } else {
            strings::last_seen(&seen_when(self.seen, now_ms))
        }
    }

    pub fn spoken(&self, now_ms: u64) -> String {
        let mark = if self.silenced {
            Mark::Silenced
        } else {
            Mark::None
        };
        let who = spoken_member(&self.full_name(), self.admin, mark);
        strings::spoken(&[&who, &self.status(now_ms)])
    }
}

/// Orders server members consistently across platforms: online first, then
/// admins first within each group, then by name as every list orders it,
/// and id.
pub fn member_list(members: &[MemberInfo], online: Option<&Room>) -> Vec<MemberRow> {
    let me_id = online.map(|r| r.me);
    let mut rows: Vec<MemberRow> = members
        .iter()
        .map(|m| {
            let live = online.and_then(|r| r.members.iter().find(|u| u.id == m.id));
            MemberRow {
                id: m.id,
                name: live.map_or_else(|| m.name.clone(), |u| u.name.clone()),
                suffix: None,
                admin: live.map_or(m.admin, |u| u.admin),
                silenced: live.map_or(m.silenced, |u| u.silenced),
                online: live.is_some(),
                is_me: me_id == Some(m.id),
                color: m.color,
                seen: m.seen,
            }
        })
        .collect();
    let names = Names::of(rows.iter().map(|r| (r.id, r.name.as_str())));
    for r in &mut rows {
        r.suffix = names.suffix(r.id, &r.name);
    }
    rows.sort_by_cached_key(|r| (!r.online, !r.admin, name_key(&r.name), r.id.0));
    rows
}

/// The people the server holds in `channel`, in the order every list
/// shows people: neither speech nor a server that lists them again in its
/// own order moves one.
pub fn people_in(room: &Room, channel: ChannelId) -> Vec<Member> {
    let mut people: Vec<_> = (room.members.iter())
        .filter(|m| m.channel == channel)
        .cloned()
        .collect();
    in_order(&mut people);
    people
}

/// The people of this user's channel, this user among them, as
/// `people_in` lists them.
pub fn stage(room: &Room) -> Vec<Member> {
    me(room).map_or_else(Vec::new, |me| people_in(room, me.channel))
}

pub fn channel_of<'a>(room: &'a Room, m: &Member) -> Option<&'a str> {
    room.channel(m.channel).map(|c| c.name.as_str())
}

/// The channel the views put this user in: the one a move of theirs goes
/// to, else the one the server holds them in. Whom they hear, and where
/// a message of theirs may go, follow `Member::channel` alone.
pub fn destination(room: &Room) -> Option<ChannelId> {
    room.going.or_else(|| me(room).map(|m| m.channel))
}

/// The name of `destination`.
pub fn my_channel(room: &Room) -> Option<&str> {
    room.channel(destination(room)?).map(|c| c.name.as_str())
}

pub fn denied_line(d: Denied) -> Word {
    match d {
        Denied::NotAdmin => strings::DENIED_NOT_ADMIN,
        Denied::LastAdmin => strings::DENIED_LAST_ADMIN,
        Denied::NotMember => strings::DENIED_NOT_MEMBER,
        Denied::TooManyInvites => strings::DENIED_TOO_MANY_INVITES,
        Denied::NoImage => strings::DENIED_NO_IMAGE,
        Denied::RelayBusy => strings::DENIED_RELAY_BUSY,
        Denied::Yourself => strings::DENIED_YOURSELF,
        Denied::NoAddress => strings::DENIED_NO_ADDRESS,
        Denied::TooManyBans => strings::DENIED_TOO_MANY_BANS,
        Denied::NoChannel => strings::DENIED_NO_CHANNEL,
        Denied::LastChannel => strings::DENIED_LAST_CHANNEL,
        Denied::TooManyChannels => strings::DENIED_TOO_MANY_CHANNELS,
        Denied::ChannelTaken => strings::DENIED_CHANNEL_TAKEN,
        Denied::NotOnline => strings::DENIED_NOT_ONLINE,
    }
}

pub fn notice_action(kind: NoticeKind) -> Word {
    match kind {
        NoticeKind::Entered => strings::ENTERED,
        NoticeKind::Left => strings::LEFT,
        NoticeKind::Denied(d) => denied_line(d),
        NoticeKind::StoppedSharing => strings::STOPPED_SHARING,
        NoticeKind::Moved(_) => strings::MOVED_YOU,
        NoticeKind::Removed => strings::REMOVED_FROM_SERVER,
    }
}

/// Whether the notice shows an avatar and user name before the text.
pub fn notice_shows_user(kind: NoticeKind) -> bool {
    !matches!(kind, NoticeKind::Denied(_))
}

/// Who a notice names, with the suffix that tells them from another
/// person of the same name; `None` for a denial, which names no one.
pub fn notice_who(notice: &Notice) -> Option<String> {
    (notice_shows_user(notice.kind))
        .then(|| full_name(&notice.name, notice.suffix.as_deref(), false))
}

/// What a screen reader hears of a notice: who, then what they did; a
/// denial is only what this user may not do.
pub fn notice_label(notice: &Notice) -> String {
    let what = notice_action(notice.kind).get();
    match notice_who(notice) {
        Some(who) => strings::did(&who, what),
        None => what.to_owned(),
    }
}

/// The room's newest notice while the server is online; a room shown as
/// last seen tells no one's coming or going.
pub fn room_notice(server: &Server) -> Option<&Notice> {
    if Phase::of(Some(server)) != Phase::Online {
        return None;
    }
    server.room.as_ref()?.notice.as_ref()
}

/// One line of the room's notice strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoticeLine {
    /// The room's newest notice: someone came, went or stopped sharing,
    /// an admin moved this user, or the server refused this user's last
    /// request.
    Room(Notice),
    /// An invite link of this server is on the clipboard.
    Copied,
}

impl NoticeLine {
    /// Tells lines apart while they show: a newer notice is a new line.
    pub fn key(&self) -> u64 {
        match self {
            NoticeLine::Room(n) => n.id,
            NoticeLine::Copied => u64::MAX,
        }
    }

    /// What the line says, as a screen reader hears it.
    pub fn label(&self) -> String {
        match self {
            NoticeLine::Room(n) => notice_label(n),
            NoticeLine::Copied => strings::INVITE_COPIED.get().to_owned(),
        }
    }

    /// The line says why the server refused this user.
    pub fn problem(&self) -> bool {
        matches!(self, NoticeLine::Room(n) if !notice_shows_user(n.kind))
    }
}

/// The room's notice strip on `server`, in order: its newest notice, then
/// 已复制邀请链接 while `copied`. Each shows for its own while, so a copy
/// never hides a refusal or a share that stopped, nor the reverse.
pub fn notice_lines(server: &Server, copied: bool) -> Vec<NoticeLine> {
    let room = room_notice(server).cloned().map(NoticeLine::Room);
    room.into_iter()
        .chain(copied.then_some(NoticeLine::Copied))
        .collect()
}

/// Why the server refused this user's last request, while the room's
/// notice says so.
pub fn denied(server: &Server) -> Option<Denied> {
    match room_notice(server)?.kind {
        NoticeKind::Denied(d) => Some(d),
        NoticeKind::Entered
        | NoticeKind::Left
        | NoticeKind::StoppedSharing
        | NoticeKind::Moved(_)
        | NoticeKind::Removed => None,
    }
}

/// The round trip up to which the signal is good.
const GOOD_LATENCY_MS: u32 = 150;

/// The server's signal: latency belongs to the server, not a channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    /// Online, before the first latency sample.
    Measuring,
    Good(u32),
    Poor(u32),
    /// The first connection is on its way.
    Connecting,
    /// The link failed, or the first connection did, and the core tries
    /// again.
    Reconnecting,
    /// The server turned this user away; only the user can try again.
    Refused(Refusal),
    /// Off: the user left, or it never connected.
    Off,
}

impl Signal {
    pub fn of(server: &Server) -> Signal {
        match &server.status {
            Status::Online => match server.room.as_ref().and_then(|r| r.latency) {
                Some(ms) if ms <= GOOD_LATENCY_MS => Signal::Good(ms),
                Some(ms) => Signal::Poor(ms),
                None => Signal::Measuring,
            },
            Status::Connecting { attempt: 0 } => Signal::Connecting,
            Status::Connecting { .. } | Status::Retrying { .. } => Signal::Reconnecting,
            Status::Refused(why) => Signal::Refused(*why),
            Status::Off => Signal::Off,
        }
    }

    /// How many of the three bars are lit: all while online, before the
    /// first sample too.
    pub fn bars(self) -> usize {
        match self {
            Signal::Good(_) | Signal::Measuring => 3,
            Signal::Poor(_) => 2,
            _ => 0,
        }
    }

    /// No working link: the bars show a cross.
    pub fn is_down(self) -> bool {
        matches!(
            self,
            Signal::Reconnecting | Signal::Refused(_) | Signal::Off
        )
    }

    pub fn label(self) -> String {
        match self {
            Signal::Measuring => strings::MEASURING,
            Signal::Good(ms) | Signal::Poor(ms) => return strings::latency(ms),
            Signal::Connecting => strings::CONNECTING,
            Signal::Reconnecting => strings::RECONNECTING,
            Signal::Refused(r) => return refusal_line(r),
            Signal::Off => strings::NOT_CONNECTED,
        }
        .get()
        .to_owned()
    }
}

/// What the window shows for the server in view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The user can join the first server or add another one.
    Welcome,
    /// On the way to a first room.
    Connecting,
    Online,
    /// The link is down, or the first one failed, and the core tries
    /// again; the call's strip holds the button that tries now. A room seen
    /// before stays, dimmed. `retry` is `None` while an attempt runs.
    Retrying {
        retry: Option<Retry>,
        room: bool,
    },
    /// Not connected, by choice or refused: this user's card, the name, the
    /// reason, and 加入.
    Lobby(Option<Refusal>),
}

impl Phase {
    /// Follows `Signal::of`, so the window and the signal never disagree.
    pub fn of(server: Option<&Server>) -> Phase {
        let Some(server) = server else {
            return Phase::Welcome;
        };
        let room = server.room.is_some();
        match (Signal::of(server), &server.status) {
            (Signal::Refused(r), _) => Phase::Lobby(Some(r)),
            (Signal::Off, _) => Phase::Lobby(None),
            (Signal::Connecting, _) => Phase::Connecting,
            (
                Signal::Reconnecting,
                Status::Retrying {
                    retry_at_ms, error, ..
                },
            ) => Phase::Retrying {
                retry: Some(Retry {
                    at_ms: *retry_at_ms,
                    why: *error,
                }),
                room,
            },
            (Signal::Reconnecting, _) => Phase::Retrying { retry: None, room },
            // Online before the room arrives.
            _ if !room => Phase::Connecting,
            _ => Phase::Online,
        }
    }

    /// The room shows, dimmed or not.
    pub fn shows_room(&self) -> bool {
        matches!(self, Phase::Online | Phase::Retrying { room: true, .. })
    }

    /// The room shows as last seen, dimmed: the tree, the member list and
    /// the chat alike.
    pub fn dims_room(&self) -> bool {
        matches!(self, Phase::Retrying { room: true, .. })
    }

    /// This user's own card, with the name to edit and 加入.
    pub fn asks_to_join(&self) -> bool {
        matches!(self, Phase::Welcome | Phase::Lobby(_))
    }

    /// The call's state word, before the channel's name: 已连接,
    /// else the notice's word. From the first try until 离开 or a refusal,
    /// the panel holds the voice controls; else there is none.
    pub fn call_state(&self) -> Option<Word> {
        match self {
            Phase::Online => Some(strings::CONNECTED),
            Phase::Connecting => Some(strings::CONNECTING),
            Phase::Retrying { .. } => Some(strings::RECONNECTING),
            Phase::Welcome | Phase::Lobby(_) => None,
        }
    }

    /// The call is online: only then does it say 已连接.
    pub fn connected(&self) -> bool {
        *self == Phase::Online
    }

    /// Channel rows accept joins only while the server is online; a dimmed
    /// room during retry takes no queued move.
    pub fn can_join_channel(&self) -> bool {
        matches!(self, Phase::Online)
    }

    /// True while a retry backoff timer is counting down (not while a dial is
    /// in flight).
    pub fn is_waiting_to_retry(&self) -> bool {
        matches!(self, Phase::Retrying { retry: Some(_), .. })
    }

    /// What the notice shows for this phase at `now_ms`, and the one action
    /// the user can take, if any. `立即重试` is offered only while waiting
    /// for backoff, never while a dial is already running.
    pub fn notice(&self, now_ms: u64) -> Option<PhaseNotice> {
        match *self {
            Phase::Welcome | Phase::Online => None,
            Phase::Connecting => Some(PhaseNotice {
                line: Some(crate::strings::CONNECTING.get().to_owned()),
                reconnecting: false,
                retry_left: None,
                why: None,
                action: None,
            }),
            Phase::Retrying { retry, .. } => Some(PhaseNotice {
                line: Some(crate::strings::RECONNECTING.get().to_owned()),
                reconnecting: true,
                retry_left: retry.map(|r| countdown(r.at_ms, now_ms)),
                why: retry.map(|r| failure_line(r.why)),
                action: retry.map(|_| PhaseAction::RetryNow),
            }),
            Phase::Lobby(refusal) => Some(PhaseNotice {
                line: refusal.map(refusal_line),
                reconnecting: false,
                retry_left: None,
                why: None,
                action: Some(if needs_trust(self) {
                    PhaseAction::TrustAgain
                } else {
                    PhaseAction::Join
                }),
            }),
        }
    }
}

/// The one action a phase's notice offers when the user can act.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhaseAction {
    Join,
    RetryNow,
    /// After `scene::trust_again_confirm`: a join would meet the same
    /// refusal.
    TrustAgain,
}

impl PhaseAction {
    pub fn label(self) -> Word {
        match self {
            PhaseAction::Join => crate::strings::JOIN,
            PhaseAction::RetryNow => crate::strings::RETRY_NOW,
            PhaseAction::TrustAgain => crate::strings::TRUST_AGAIN,
        }
    }
}

/// What the status notice displays for a non-online phase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhaseNotice {
    pub line: Option<String>,
    pub reconnecting: bool,
    pub retry_left: Option<String>,
    /// Why the last try failed, while the core waits to retry.
    pub why: Option<Word>,
    pub action: Option<PhaseAction>,
}

/// The core waits to retry at `at_ms`, by this device's clock, as the
/// last try failed for `why`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retry {
    pub at_ms: u64,
    pub why: Failure,
}

/// Why the last try failed, before the wait to the next.
pub fn failure_line(failure: Failure) -> Word {
    match failure {
        Failure::Unreachable => strings::FAILED_UNREACHABLE,
        Failure::Timeout => strings::FAILED_TIMEOUT,
        Failure::Dropped => strings::FAILED_DROPPED,
        Failure::Protocol => strings::FAILED_PROTOCOL,
        Failure::TooSlow => strings::FAILED_TOO_SLOW,
    }
}

/// The one line under this user's card when a server refused them.
pub fn refusal_line(r: Refusal) -> String {
    match r {
        Refusal::ClientTooOld { need } => return strings::refused_client_too_old(need),
        Refusal::ServerTooOld { server } => return strings::refused_server_too_old(server),
        Refusal::Replaced => strings::REFUSED_REPLACED,
        Refusal::BadName => strings::REFUSED_BAD_NAME,
        Refusal::Full => strings::REFUSED_FULL,
        Refusal::NotMember => strings::REFUSED_NOT_MEMBER,
        Refusal::BadInvite => strings::REFUSED_BAD_INVITE,
        Refusal::Removed => strings::REFUSED_REMOVED,
        Refusal::Banned => strings::REFUSED_BANNED,
        Refusal::Kicked => strings::REFUSED_KICKED,
        Refusal::KeyChanged => strings::REFUSED_KEY_CHANGED,
    }
    .get()
    .to_owned()
}

/// Whether the lobby card should offer an invite-link field so the user can
/// paste a fresh invite and retry joining.
pub fn needs_invite(phase: &Phase) -> bool {
    matches!(
        phase,
        Phase::Lobby(Some(
            Refusal::NotMember | Refusal::BadInvite | Refusal::Removed
        ))
    )
}

/// A volume as the popover shows it: a true minus sign, a plus above 0.
pub fn db_label(db: i8) -> String {
    match db {
        d if d < 0 => format!("\u{2212}{} dB", -i16::from(d)),
        d if d > 0 => format!("+{d} dB"),
        _ => "0 dB".to_owned(),
    }
}

/// Where `db` sits along the volume slider's track, from 0 to 1: the
/// slider's 0 dB tick.
pub fn db_at(db: i8) -> f32 {
    f32::from(db - MIN_DB) / f32::from(MAX_DB - MIN_DB)
}

/// Whole seconds from `now_ms` until the retry at `retry_at_ms`, both by
/// this device's clock, rounded up, so it never shows 0 s while waiting.
pub fn countdown(retry_at_ms: u64, now_ms: u64) -> String {
    format!(
        "{} s",
        retry_at_ms.saturating_sub(now_ms).div_ceil(1000).max(1)
    )
}

/// Whether 重新发送 can send a failed message of the chat shown, which is
/// this user's channel: only while the server is online.
pub fn can_resend(server: Option<&Server>) -> bool {
    Phase::of(server) == Phase::Online
}

/// Whether a server needs the user: it retries, or it refused them. The
/// server rail marks it.
pub fn needs_user(server: &Server) -> bool {
    matches!(
        Signal::of(server),
        Signal::Reconnecting | Signal::Refused(_)
    )
}

/// The call the dock and the call bar show, from the first try until 离开
/// or a refusal: on the server the microphone goes to, whatever server
/// the window shows. Another server this user is on, as one the core
/// reconnects at start, holds no call until 加入 brings it there: the
/// microphone goes only where the user took it.
pub fn call<'a>(servers: &'a [Server], settings: Option<&Settings>) -> Option<&'a Server> {
    let active = settings?.active?;
    servers
        .iter()
        .find(|s| s.key == active)
        .filter(|s| Phase::of(Some(s)).call_state().is_some())
}

/// The title over the channel column: the shown server's label, which
/// opens its menu; with no server shown, 添加服务器, a heading only.
pub fn column_title(server: Option<&Server>) -> String {
    server.map_or_else(|| strings::ADD_SERVER.get().to_owned(), |s| s.label.clone())
}

/// The server the window shows: the one the user picked, else the one the
/// microphone goes to, else the first.
pub fn shown(
    servers: &[Server],
    settings: Option<&Settings>,
    picked: Option<ServerKey>,
) -> Option<Server> {
    [picked, settings.and_then(|s| s.active)]
        .into_iter()
        .flatten()
        .find_map(|k| servers.iter().find(|s| s.key == k))
        .or(servers.first())
        .cloned()
}

/// Messages of one person this close together share one name line.
pub const GROUP_MS: u64 = 5 * 60 * 1000;

/// What shows above a message: the day, the first time a message of that
/// day shows, and the author's name line, unless the message follows one
/// of the same person on the same day within `GROUP_MS`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub day: Option<String>,
    pub author: bool,
}

/// The head of each message, in order. Each day is named once, though a
/// clock that was wrong puts an older day after a newer one, as the chat
/// reads them all on every new message.
pub fn heads(messages: &[Message]) -> Vec<Head> {
    let mut named = HashSet::new();
    let mut last: Option<(&Message, Option<jiff::civil::Date>)> = None;
    messages
        .iter()
        .map(|m| {
            let date = local(m.at_ms).map(|at| at.date());
            let author = match last {
                Some((p, d)) if d == date => {
                    p.author != m.author || m.at_ms.saturating_sub(p.at_ms) >= GROUP_MS
                }
                _ => true,
            };
            last = Some((m, date));
            Head {
                day: named.insert(date).then(|| day(m.at_ms)),
                author,
            }
        })
        .collect()
}

/// Where a chat list stands: the last message it showed, and whether the
/// user reads at its end. It starts at the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Follow {
    last: Option<i64>,
    at_end: bool,
}

impl Default for Follow {
    fn default() -> Self {
        Follow {
            last: None,
            at_end: true,
        }
    }
}

impl Follow {
    /// The list scrolled to `offset` of its `content`, `view` tall.
    pub fn scrolled(&mut self, offset: f32, content: f32, view: f32) {
        self.at_end = content - offset - view <= theme::FOLLOW_END;
    }

    /// Whether a list scrolled to `offset` is near enough its top to ask
    /// for older messages: `Core::older`.
    pub fn near_top(offset: f32) -> bool {
        offset <= theme::OLDER_EDGE
    }

    /// The list's `messages` changed: whether it goes to their end. A new
    /// message follows only while the user reads at the end, or when this
    /// user, `me`, wrote it, so no one else's message pulls the user away
    /// from what they scrolled back to read. A new conversation opens at
    /// its end.
    pub fn changed(&mut self, messages: &[Message], me: UserId) -> bool {
        let before = std::mem::replace(&mut self.last, messages.last().map(|m| m.id));
        let Some(last) = self.last else {
            return false;
        };
        if before == Some(last) {
            return false;
        }
        let Some(at) = before.and_then(|b| messages.iter().rposition(|m| m.id == b)) else {
            return true;
        };
        self.at_end || messages[at + 1..].iter().any(|m| m.author == me)
    }
}

/// A time in this device's time zone.
fn local(at_ms: u64) -> Option<jiff::ZonedDateTime> {
    local_in(at_ms, jiff::tz::TimeZone::system())
}

fn local_in(at_ms: u64, zone: jiff::tz::TimeZone) -> Option<jiff::ZonedDateTime> {
    let at = jiff::Timestamp::from_millisecond(i64::try_from(at_ms).ok()?).ok()?;
    Some(at.to_zoned_datetime(zone))
}

/// A day as the chat's separator names it, in this device's time zone.
pub fn day(at_ms: u64) -> String {
    day_in(at_ms, jiff::tz::TimeZone::system())
}

fn day_in(at_ms: u64, zone: jiff::tz::TimeZone) -> String {
    local_in(at_ms, zone).map_or_else(String::new, |at| {
        at.strftime(strings::DAY_FORMAT.get()).to_string()
    })
}

/// `HH:mm` in this device's time zone.
pub fn clock(at_ms: u64) -> String {
    local(at_ms).map_or_else(String::new, |at| at.strftime("%H:%M").to_string())
}

pub const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// The heading of a day: 今天, 昨天, else the date, by the calendar of
/// this device's time zone: a day of 23 or 25 hours is still one day.
pub fn day_heading(at_ms: u64, now_ms: u64) -> String {
    day_heading_in(at_ms, now_ms, jiff::tz::TimeZone::system())
}

fn day_heading_in(at_ms: u64, now_ms: u64, zone: jiff::tz::TimeZone) -> String {
    let date = |ms| local_in(ms, zone.clone()).map(|at| at.date());
    let (day, today) = (date(at_ms), date(now_ms));
    if day.is_some() && day == today {
        strings::TODAY.get().to_owned()
    } else if day.is_some() && day == today.and_then(|d| d.yesterday().ok()) {
        strings::YESTERDAY.get().to_owned()
    } else {
        day_in(at_ms, zone)
    }
}

/// A past moment: 今天 or 昨天 with the time, else the date.
pub fn seen_when(at_ms: u64, now_ms: u64) -> String {
    let heading = day_heading(at_ms, now_ms);
    if heading == day(at_ms) {
        heading
    } else {
        format!("{heading} {}", clock(at_ms))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceOption {
    /// `None` follows the system default; `Some(uid)` selects a specific device.
    pub uid: Option<String>,
    pub label: String,
    pub selected: bool,
    /// On 跟随系统 while the user follows the system: the device the
    /// system picks now.
    pub detail: Option<String>,
}

/// What one device row shows on the 语音 settings page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceControl {
    /// The platform lists no devices: hide this row.
    Hidden,
    /// The user picks 跟随系统 or a listed device.
    Picker {
        /// 输入设备, 输出设备, or 音频设备 where the output carries the
        /// microphone too.
        name: Word,
        current: String,
        options: Vec<DeviceOption>,
    },
}

/// Everything the 语音 settings page shows, derived from the core's `Audio`
/// and `Settings` blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceSettings {
    pub input: DeviceControl,
    pub output: DeviceControl,
    pub denoise: bool,
    pub echo_cancel: bool,
    /// `None` in 按键说话, where no gate decides.
    pub gate: Option<GateControl>,
    pub error: Option<Word>,
    /// The user denied the microphone: the page offers the system's
    /// settings, where they allow it.
    pub allow_mic: bool,
}

/// The 激活阈值 group: the 自动 row with its switch, then the level row, a
/// meter with a mark the user drags, in dBFS from `LEVEL_FLOOR` to 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GateControl {
    pub auto: bool,
    /// The mark, which 自动 shows dimmed where turning it off puts it.
    pub db: i8,
}

/// Where the mark starts when 自动 turns off: under a voice near the
/// microphone, which reads -40 to -15 dBFS, and over quiet noise.
const FIRST_THRESHOLD: i8 = -50;

impl GateControl {
    fn of(threshold: Threshold) -> Self {
        match threshold {
            Threshold::Auto => Self {
                auto: true,
                db: FIRST_THRESHOLD,
            },
            Threshold::Level(db) => Self { auto: false, db },
        }
    }

    /// What a press of the 自动 switch sets.
    pub fn toggled(self) -> Threshold {
        match self.auto {
            true => Threshold::Level(self.db),
            false => Threshold::Auto,
        }
    }
}

/// Where `db` sits along the meter, 0 at `LEVEL_FLOOR` and 1 at 0 dBFS:
/// for the level's fill and the threshold's mark alike.
pub fn meter_at(db: i8) -> f32 {
    let floor = f32::from(LEVEL_FLOOR);
    ((f32::from(db) - floor) / -floor).clamp(0.0, 1.0)
}

/// The threshold at `at` along the meter, as a drag sets it, in whole dB.
pub fn threshold_at(at: f32) -> Threshold {
    let floor = f32::from(LEVEL_FLOOR);
    let db = (floor - floor * at.clamp(0.0, 1.0)).round();
    Threshold::Level(db as i8)
}

/// What the meter shows: the level's fill and whether the gate is open,
/// which the app shows in the accent color, as it does a speaking ring.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Meter {
    pub fill: f32,
    pub open: bool,
}

pub fn meter(level: MicLevel) -> Meter {
    Meter {
        fill: meter_at(level.db),
        open: level.open,
    }
}

/// What the mic control shows: normal mute toggle or a broken audio device.
/// With the sound off the mic counts as muted, so a press brings the
/// sound and the mic back together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicButton {
    Toggle { muted: bool },
    Error(Word),
}

impl MicButton {
    /// What a press does, as a screen reader says it; a broken device
    /// says why, and a press opens settings.
    pub fn label(self) -> Word {
        match self {
            MicButton::Toggle { muted: false } => strings::MUTE,
            MicButton::Toggle { muted: true } => strings::UNMUTE,
            MicButton::Error(why) => why,
        }
    }
}

/// What the call shows for audio state: the mic button state and
/// a short one-line error when the audio device failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceStatus {
    pub mic: MicButton,
    pub error: Option<Word>,
}

/// Turns `Audio::error`, or else a denied microphone, into the mic
/// button's state and a short line over the call bar; healthy audio
/// leaves the mic as a normal mute toggle. A denied microphone still lets
/// the speaker play. An admin's mute of this user in the call (`silenced`)
/// keeps the toggle, which still sets their own state, and says on the
/// line why their voice goes nowhere.
pub fn voice_status(audio: &Audio, settings: Option<&Settings>, silenced: bool) -> VoiceStatus {
    match audio_problem(audio) {
        Some(line) => VoiceStatus {
            mic: MicButton::Error(line),
            error: Some(line),
        },
        None => VoiceStatus {
            mic: MicButton::Toggle {
                muted: settings.is_some_and(|s| s.muted),
            },
            error: silenced.then_some(strings::SILENCED),
        },
    }
}

/// The 语音 settings: a picker for each direction the platform lists
/// devices for, 跟随系统 first. Where the output carries the microphone
/// too, as on Android, the output picker is the one 音频设备 picker.
pub fn voice_settings(audio: &Audio, settings: Option<&Settings>) -> VoiceSettings {
    let control = |name, devices: &[AudioDevice], chosen: Option<&str>, active| {
        if devices.is_empty() {
            DeviceControl::Hidden
        } else {
            device_picker(name, devices, chosen, active)
        }
    };
    let (input, output) = match audio.output_carries_mic {
        true => (None, strings::AUDIO_DEVICE),
        false => (Some(strings::INPUT_DEVICE), strings::OUTPUT_DEVICE),
    };
    VoiceSettings {
        input: input.map_or(DeviceControl::Hidden, |name| {
            control(
                name,
                &audio.inputs,
                settings.and_then(|s| s.input_device.as_deref()),
                audio.active_input.as_ref(),
            )
        }),
        output: control(
            output,
            &audio.outputs,
            settings.and_then(|s| s.output_device.as_deref()),
            audio.active_output.as_ref(),
        ),
        denoise: settings.is_none_or(|s| s.denoise),
        echo_cancel: settings.is_none_or(|s| s.echo_cancel),
        gate: match settings.map(|s| (s.transmit, s.threshold)) {
            Some((Transmit::Key, _)) => None,
            Some((Transmit::Voice, threshold)) => Some(GateControl::of(threshold)),
            None => Some(GateControl::of(Threshold::Auto)),
        },
        error: audio_problem(audio),
        allow_mic: audio.mic_denied,
    }
}

/// Why the user cannot talk: the device's failure first, as nothing plays
/// then, or else a denied microphone.
fn audio_problem(audio: &Audio) -> Option<Word> {
    match &audio.error {
        Some(error) => Some(audio_error_line(error, audio.output_carries_mic)),
        None => audio.mic_denied.then_some(strings::MIC_DENIED),
    }
}

/// A device's name as the user reads it: the system's, or what the
/// device is, in the language shown.
pub fn device_name(name: &DeviceName) -> String {
    let kind = match name {
        DeviceName::Given(name) => return name.clone(),
        DeviceName::Kind(kind) => kind,
    };
    let word = match kind {
        DeviceKind::Speaker => strings::DEVICE_SPEAKER,
        DeviceKind::Receiver => strings::DEVICE_RECEIVER,
        DeviceKind::Microphone => strings::DEVICE_MICROPHONE,
        DeviceKind::Wired => strings::DEVICE_WIRED,
        DeviceKind::Bluetooth => strings::DEVICE_BLUETOOTH,
        DeviceKind::Usb => strings::DEVICE_USB,
        DeviceKind::Car => strings::DEVICE_CAR,
        DeviceKind::HearingAid => strings::DEVICE_HEARING_AID,
        DeviceKind::Other => strings::DEVICE_OTHER,
    };
    word.get().to_owned()
}

fn device_picker(
    name: Word,
    devices: &[AudioDevice],
    chosen: Option<&str>,
    active: Option<&AudioDevice>,
) -> DeviceControl {
    // Only while the user follows the system: a phone marks the route
    // it runs as the default, an override too.
    let system = (devices.iter().find(|d| d.default))
        .filter(|_| chosen.is_none())
        .map(|d| device_name(&d.name));
    let current = match chosen {
        None => match &system {
            Some(name) => strings::follow_system_device(name),
            None => strings::FOLLOW_SYSTEM.get().to_owned(),
        },
        Some(uid) => match devices.iter().find(|d| d.uid == uid) {
            Some(d) => device_name(&d.name),
            // Only a device the platform confirmed runs is current.
            None => match active {
                Some(running) => strings::device_fallback(&device_name(&running.name)),
                None => strings::DEVICE_MISSING.get().to_owned(),
            },
        },
    };
    let mut options = Vec::with_capacity(devices.len() + 1);
    options.push(DeviceOption {
        uid: None,
        label: strings::FOLLOW_SYSTEM.get().to_owned(),
        selected: chosen.is_none(),
        detail: system,
    });
    for d in devices {
        options.push(DeviceOption {
            uid: Some(d.uid.clone()),
            label: device_name(&d.name),
            selected: chosen == Some(d.uid.as_str()),
            detail: None,
        });
    }
    DeviceControl::Picker {
        name,
        current,
        options,
    }
}

/// The one-line error shown over the call bar and in 语音 settings when
/// audio fails. Where the output carries the microphone, a missing device
/// is the one 音频设备 either way.
pub fn audio_error_line(error: &AudioError, output_carries_mic: bool) -> Word {
    match error {
        AudioError::NoVoiceProcessing => strings::AUDIO_NO_VOICE_PROCESSING,
        AudioError::NoDevice(_) if output_carries_mic => strings::AUDIO_NO_DEVICE,
        AudioError::NoDevice(AudioDirection::Input) => strings::AUDIO_NO_INPUT,
        AudioError::NoDevice(AudioDirection::Output) => strings::AUDIO_NO_OUTPUT,
        AudioError::Interrupted => strings::AUDIO_INTERRUPTED,
        AudioError::Os { .. } => strings::AUDIO_FAILED,
    }
}

/// A message as assistive technology reads it: who, when, what, a
/// picture if it has one, and whether it is still on its way or failed.
pub fn spoken_message(m: &Message) -> String {
    let state = match m.delivery {
        Delivery::Sending => Some(strings::SENDING),
        Delivery::Failed => Some(strings::NOT_SENT),
        Delivery::Sent => None,
    };
    let name = full_name(&m.name, m.suffix.as_deref(), false);
    let said = strings::said(&format!("{name} {}", clock(m.at_ms)), &message_words(m));
    match state {
        Some(state) => strings::spoken(&[&said, state.get()]),
        None => said,
    }
}

/// What comes before a chat's oldest message, which the line above it
/// says: nothing for an empty chat, whose start is in view, also while
/// its history is on its way.
pub fn older(chat: &Chat) -> Option<Older> {
    (!chat.messages.is_empty()).then_some(chat.older)
}

/// The line above a chat's oldest message.
pub fn older_line(older: Older) -> Word {
    match older {
        Older::More => strings::OLDER_MESSAGES,
        Older::Loading => strings::OLDER_LOADING,
        Older::Start => strings::CHAT_START,
    }
}

/// What a message says in words: its text, then `strings::IMAGE` for a
/// picture or a file's name, so a picture or a file alone is never an
/// empty line.
pub fn message_words(m: &Message) -> String {
    let attached = match (&m.image, &m.file) {
        (Some(_), _) => Some(strings::IMAGE.get()),
        (None, Some(f)) => Some(f.name.as_str()),
        (None, None) => None,
    };
    match (attached, m.text.as_str()) {
        (None, text) => text.to_owned(),
        (Some(attached), "") => attached.to_owned(),
        (Some(attached), text) => strings::spoken(&[text, attached]),
    }
}

/// A run of a message's text, and whether it is a mention.
pub type TextRun = (String, bool);

/// The text of `m` cut into runs, each mention the core marks one of its
/// own, so every app marks it alike. A name two members share is one run.
pub fn mention_runs(m: &Message) -> Vec<TextRun> {
    let text = m.text.as_str();
    let mut runs = Vec::new();
    let mut at = 0;
    for mention in &m.mentions {
        let start = usize::from(mention.start);
        if start < at || mention.span(text).is_none() {
            continue;
        }
        if start > at {
            runs.push((text[at..start].to_owned(), false));
        }
        at = usize::from(mention.end);
        runs.push((text[start..at].to_owned(), true));
    }
    if at < text.len() {
        runs.push((text[at..].to_owned(), false));
    }
    runs
}

#[cfg(test)]
mod tests {
    use howl_client::UserId;

    use super::*;
    use crate::fixture::{self, member};

    fn room(me: u8, members: Vec<Member>) -> Room {
        Room {
            version: howl_client::VERSION,
            me: UserId([me; 32]),
            ..fixture::room(members)
        }
    }

    /// A chat follows a new message while the user reads at its end, or
    /// when this user wrote it; scrolled back, someone else's message
    /// leaves the list where it is. A new conversation opens at its end.
    #[test]
    fn a_chat_follows_only_at_its_end_or_for_this_users_own_message() {
        let me = UserId([1; 32]);
        let said = |ids: &[(i64, u8)]| -> Vec<Message> {
            (ids.iter())
                .map(|&(id, author)| fixture::message(id, author))
                .collect()
        };
        let mut follow = Follow::default();
        assert!(!follow.changed(&[], me), "nothing to show");
        assert!(follow.changed(&said(&[(1, 2)]), me), "it opens at its end");
        assert!(follow.changed(&said(&[(1, 2), (2, 2)]), me), "at the end");
        follow.scrolled(0.0, 1000.0, 400.0);
        let theirs = said(&[(1, 2), (2, 2), (3, 2)]);
        assert!(!follow.changed(&theirs, me), "scrolled back");
        assert!(!follow.changed(&theirs, me), "no change");
        let mine = said(&[(1, 2), (2, 2), (3, 2), (4, 1), (5, 2)]);
        assert!(follow.changed(&mine, me), "this user's own");
        let older = said(&[(0, 2), (1, 2), (2, 2), (3, 2), (4, 1), (5, 2)]);
        assert!(!follow.changed(&older, me), "history before stays");
        assert!(follow.changed(&said(&[(9, 2)]), me), "another conversation");
        follow.scrolled(1000.0 - 400.0 - theme::FOLLOW_END, 1000.0, 400.0);
        assert!(
            follow.changed(&said(&[(9, 2), (10, 2)]), me),
            "near the end"
        );
    }

    #[test]
    fn an_admins_mute_outranks_sound_off_which_outranks_mic_off_and_speech() {
        let mut m = member(1, 1);
        m.speaking = true;
        assert_eq!(Mark::of(&m, None), Mark::Speaking);
        m.muted = true;
        assert_eq!(Mark::of(&m, None), Mark::MicOff);
        m.deafened = true;
        assert_eq!(Mark::of(&m, None), Mark::SoundOff);
        m.silenced = true;
        assert_eq!(Mark::of(&m, None), Mark::Silenced);
        // This user's own settings never hide it.
        let settings = Settings {
            active: Some(ServerKey([1; 32])),
            ..fixture::settings()
        };
        let here = Some((&settings, ServerKey([1; 32])));
        assert_eq!(Mark::of(&m, here), Mark::Silenced);
        assert_eq!(
            spoken_member("m1", false, Mark::Silenced),
            "m1，已被管理员禁麦"
        );
    }

    #[test]
    fn this_users_mark_shows_where_the_core_says_the_microphone_reaches() {
        let m = member(1, 1);
        let here = ServerKey([1; 32]);
        let mut settings = Settings {
            muted: false,
            active: Some(here),
            talking_to: None,
            ..fixture::settings()
        };
        // Chosen and unmuted, but the server does not hold the user yet.
        assert_eq!(Mark::of(&m, Some((&settings, here))), Mark::MicOff);
        settings.talking_to = Some(here);
        assert_eq!(Mark::of(&m, Some((&settings, here))), Mark::None);
        // The microphone reaches another server: muted here.
        settings.talking_to = Some(ServerKey([2; 32]));
        assert_eq!(Mark::of(&m, Some((&settings, here))), Mark::MicOff);
        assert_eq!(spoken_member("m1", false, Mark::MicOff), "m1，已闭麦");
    }

    #[test]
    fn the_tail_keeps_the_suffix_and_marks_this_user() {
        assert_eq!(name_tail(Some("#3f2a"), true), " #3f2a（你）");
        assert_eq!(name_tail(None, false), "");
        assert_eq!(full_name("小周", Some("#3f2a"), false), "小周 #3f2a");
    }

    #[test]
    fn initials_follow_the_design_rule() {
        assert_eq!(initial("阿岚"), "岚");
        assert_eq!(initial("小周"), "周");
        assert_eq!(initial("林舟"), "林");
        assert_eq!(initial("小周周"), "小");
        assert_eq!(initial("bob"), "B");
        assert_eq!(initial(""), "");
        assert_eq!(initial(" 林舟"), "林");
        assert_eq!(initial(" "), "");
    }

    #[test]
    fn people_go_by_pinyin_and_latin_case_aside_then_by_id() {
        let named = |n: u8, name: &str| Member {
            name: name.into(),
            ..member(n, 1)
        };
        let mut all = [
            named(8, "小周"),
            named(5, "老许"),
            named(4, "Kai"),
            named(1, "苏苏"),
            named(10, "bob"),
            named(2, "林舟"),
            named(7, "老陈"),
            named(3, "Bob"),
            named(6, "阿岚"),
        ];
        in_order(&mut all);
        let order: Vec<_> = all.iter().map(|m| (m.name.as_str(), m.id.0[0])).collect();
        assert_eq!(
            order,
            [
                ("阿岚", 6),
                ("Bob", 3),
                ("bob", 10),
                ("Kai", 4),
                ("老陈", 7),
                ("老许", 5),
                ("林舟", 2),
                ("苏苏", 1),
                ("小周", 8)
            ]
        );
        // The server's member list orders names the same way.
        let info = |id: u8, name: &str| MemberInfo {
            silenced: false,
            id: UserId([id; 32]),
            name: name.into(),
            color: fixture::color(id),
            admin: false,
            seen: 0,
        };
        let list = member_list(&[info(1, "老许"), info(2, "Bob"), info(3, "阿岚")], None);
        let names: Vec<_> = list.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["阿岚", "Bob", "老许"]);
    }

    #[test]
    fn this_users_channel_lists_its_people_as_the_tree_does() {
        let r = room(
            2,
            vec![member(4, 1), member(3, 2), member(2, 1), member(1, 1)],
        );
        let names: Vec<_> = stage(&r).into_iter().map(|m| m.name).collect();
        assert_eq!(names, ["m1", "m2", "m4"]);
        let names = |c| -> Vec<_> {
            people_in(&r, ChannelId(c))
                .into_iter()
                .map(|m| m.name)
                .collect()
        };
        assert_eq!(names(2), ["m3"]);
        // A move on its way lists this user where the server holds them.
        let mut going = r.clone();
        going.going = Some(ChannelId(2));
        assert_eq!(stage(&going), stage(&r));
        assert_eq!(destination(&going), Some(ChannelId(2)));
    }

    fn server(status: Status, room: Option<Room>) -> Server {
        fixture::server(howl_client::ServerKey([0; 32]), status, room)
    }

    #[test]
    fn the_mentions_the_core_marks_are_runs_of_their_own() {
        let at = |user: u8, start, end| howl_client::Mention {
            user: UserId([user; 32]),
            start,
            end,
        };
        let said = |text: &str, mentions| Message {
            text: text.into(),
            mentions,
            ..fixture::message(1, 2)
        };
        let run = |t: &str, m| (t.to_owned(), m);
        assert_eq!(
            mention_runs(&said("@林舟 八点半见", vec![at(1, 0, 7)])),
            vec![run("@林舟", true), run(" 八点半见", false)]
        );
        // The name as written stays, whatever the member is called now.
        assert_eq!(
            mention_runs(&said("问@阿岚和@阿岚", vec![at(2, 3, 10), at(3, 3, 10)])),
            vec![run("问", false), run("@阿岚", true), run("和@阿岚", false)]
        );
        assert_eq!(
            mention_runs(&said("@林舟", vec![])),
            vec![run("@林舟", false)]
        );
        assert_eq!(mention_runs(&said("", vec![])), Vec::<TextRun>::new());
    }

    #[test]
    fn a_picture_or_a_file_is_read_out_after_the_text() {
        let mut m = Message {
            name: "林".into(),
            text: "看".into(),
            delivery: Delivery::Sending,
            ..fixture::message(1, 1)
        };
        let at = clock(0);
        assert_eq!(spoken_message(&m), format!("林 {at}：看，发送中"));
        m.image = Some(fixture::picture());
        assert_eq!(spoken_message(&m), format!("林 {at}：看，图片，发送中"));
        m.text.clear();
        m.delivery = Delivery::Sent;
        assert_eq!(spoken_message(&m), format!("林 {at}：图片"));
        m.image = None;
        m.file = Some(howl_client::MessageFile {
            hash: howl_client::Hash([1; 32]),
            name: "报告.pdf".into(),
            size: 1,
            state: howl_client::FileState::Remote,
        });
        assert_eq!(spoken_message(&m), format!("林 {at}：报告.pdf"));
    }

    fn dropped_at(at_ms: u64) -> Retry {
        Retry {
            at_ms,
            why: Failure::Dropped,
        }
    }

    fn retrying(attempt: u32, retry_at_ms: u64) -> Status {
        Status::Retrying {
            attempt,
            retry_at_ms,
            error: howl_client::Failure::Dropped,
        }
    }

    #[test]
    fn the_signal_names_each_connection_state_and_the_latency() {
        let mut s = server(Status::Online, Some(room(1, vec![member(1, 1)])));
        assert_eq!(Signal::of(&s).label(), "延迟测量中");
        s.room.as_mut().unwrap().latency = Some(0);
        assert_eq!(Signal::of(&s).label(), "延迟 0 ms");
        s.room.as_mut().unwrap().latency = Some(32);
        assert_eq!(Signal::of(&s).label(), "延迟 32 ms");
        s.room.as_mut().unwrap().latency = Some(150);
        assert_eq!(Signal::of(&s), Signal::Good(150));
        s.room.as_mut().unwrap().latency = Some(151);
        assert_eq!(Signal::of(&s), Signal::Poor(151));
        s.status = retrying(1, 500);
        assert_eq!(Signal::of(&s).label(), "正在重连");
        s.room = None;
        s.status = Status::Connecting { attempt: 0 };
        assert_eq!(Signal::of(&s).label(), "正在连接");
        // A try now after a failed first connection is a retry.
        s.status = Status::Connecting { attempt: 1 };
        assert_eq!(Signal::of(&s).label(), "正在重连");
        s.status = Status::Connecting { attempt: 2 };
        assert_eq!(Signal::of(&s), Signal::Reconnecting);
        s.status = Status::Refused(Refusal::Full);
        assert_eq!(Signal::of(&s).label(), "服务器已满");
        s.status = Status::Off;
        assert_eq!(Signal::of(&s).label(), "未连接");
        assert!(Signal::Off.is_down() && !Signal::Measuring.is_down());
        let bars = [Signal::Measuring, Signal::Good(5), Signal::Poor(300)].map(Signal::bars);
        assert_eq!(bars, [3, 3, 2]);
        assert_eq!(Signal::Reconnecting.bars(), 0);
    }

    #[test]
    fn the_phase_follows_the_signal_and_whether_a_room_was_seen() {
        let mut s = server(Status::Connecting { attempt: 0 }, None);
        assert_eq!(Phase::of(None), Phase::Welcome);
        assert_eq!(Phase::of(Some(&s)), Phase::Connecting);
        // The first connection failed: the call's strip retries, with no room.
        s.status = retrying(1, 1000);
        let first = Phase::of(Some(&s));
        assert_eq!(
            first,
            Phase::Retrying {
                retry: Some(dropped_at(1000)),
                room: false
            }
        );
        assert!(!first.shows_room());
        s.status = Status::Connecting { attempt: 1 };
        assert_eq!(
            Phase::of(Some(&s)),
            Phase::Retrying {
                retry: None,
                room: false
            }
        );
        s.status = Status::Online;
        assert_eq!(Phase::of(Some(&s)), Phase::Connecting);
        s.room = Some(room(1, vec![member(1, 1)]));
        assert_eq!(Phase::of(Some(&s)), Phase::Online);
        assert!(can_resend(Some(&s)));
        s.status = Status::Connecting { attempt: 1 };
        assert!(Phase::of(Some(&s)).shows_room());
        s.status = retrying(2, 3200);
        assert_eq!(
            Phase::of(Some(&s)),
            Phase::Retrying {
                retry: Some(dropped_at(3200)),
                room: true
            }
        );
        assert!(!can_resend(Some(&s)), "a room shown, but offline");
        s.status = Status::Refused(Refusal::Full);
        assert_eq!(Phase::of(Some(&s)), Phase::Lobby(Some(Refusal::Full)));
        assert!(Phase::of(Some(&s)).asks_to_join());
        s.status = Status::Off;
        assert_eq!(Phase::of(Some(&s)), Phase::Lobby(None));
    }

    #[test]
    fn phase_notice_and_actions_separate_waiting_from_dialing_and_online() {
        assert_eq!(Phase::Welcome.notice(0), None);
        assert_eq!(Phase::Online.notice(0), None);
        assert!(Phase::Online.can_join_channel());

        assert_eq!(
            Phase::Connecting.notice(0),
            Some(PhaseNotice {
                line: Some("正在连接".into()),
                reconnecting: false,
                retry_left: None,
                why: None,
                action: None,
            })
        );
        assert!(!Phase::Connecting.can_join_channel());

        let waiting = Phase::Retrying {
            retry: Some(Retry {
                at_ms: 5_000,
                why: Failure::Timeout,
            }),
            room: true,
        };
        assert!(waiting.is_waiting_to_retry());
        assert!(!waiting.can_join_channel());
        assert_eq!(
            waiting.notice(2_000),
            Some(PhaseNotice {
                line: Some("正在重连".into()),
                reconnecting: true,
                retry_left: Some("3 s".into()),
                why: Some(strings::FAILED_TIMEOUT),
                action: Some(PhaseAction::RetryNow),
            })
        );
        assert_eq!(PhaseAction::RetryNow.label(), "立即重试");
        assert_eq!(strings::FAILED_TIMEOUT.get(), "连接超时");

        let dialing = Phase::Retrying {
            retry: None,
            room: true,
        };
        assert!(!dialing.is_waiting_to_retry());
        assert!(!dialing.can_join_channel());
        assert_eq!(
            dialing.notice(2_000),
            Some(PhaseNotice {
                line: Some("正在重连".into()),
                reconnecting: true,
                retry_left: None,
                why: None,
                action: None,
            })
        );

        assert_eq!(
            Phase::Lobby(Some(Refusal::Replaced)).notice(0),
            Some(PhaseNotice {
                line: Some("已在别处登录".into()),
                reconnecting: false,
                retry_left: None,
                why: None,
                action: Some(PhaseAction::Join),
            })
        );
        assert_eq!(
            Phase::Lobby(None).notice(0),
            Some(PhaseNotice {
                line: None,
                reconnecting: false,
                retry_left: None,
                why: None,
                action: Some(PhaseAction::Join),
            })
        );
        assert_eq!(PhaseAction::Join.label(), "加入");
        let changed = Phase::Lobby(Some(Refusal::KeyChanged)).notice(0).unwrap();
        assert_eq!(changed.action, Some(PhaseAction::TrustAgain));
        assert_eq!(PhaseAction::TrustAgain.label(), "重新信任");
    }

    #[test]
    fn mark_in_server_and_my_channel_follow_the_room() {
        let mut peer = member(2, 2);
        peer.speaking = true;
        let me_member = member(1, 2);
        let r = room(1, vec![me_member.clone(), peer.clone()]);
        assert_eq!(my_channel(&r), Some("游戏"));

        let s = server(Status::Online, Some(r));
        let settings = Settings {
            muted: true,
            active: Some(s.key),
            ..fixture::settings()
        };
        assert_eq!(
            Mark::in_server(&s, &me_member, Some(&settings)),
            Mark::MicOff
        );
        assert_eq!(Mark::in_server(&s, &peer, Some(&settings)), Mark::Speaking);
    }

    #[test]
    fn the_call_panel_shows_from_the_first_try_until_the_user_is_out() {
        let retrying = |room| Phase::Retrying { retry: None, room };
        let shown = [
            (Phase::Connecting, "正在连接"),
            (Phase::Online, "已连接"),
            (retrying(false), "正在重连"),
            (retrying(true), "正在重连"),
        ];
        for (phase, word) in shown {
            assert_eq!(phase.call_state().map(Word::get), Some(word));
            assert!(!phase.asks_to_join());
            assert_eq!(phase.connected(), phase == Phase::Online, "{word}");
        }
        for out in [
            Phase::Welcome,
            Phase::Lobby(None),
            Phase::Lobby(Some(Refusal::Replaced)),
        ] {
            assert_eq!(out.call_state(), None);
            assert!(out.asks_to_join(), "the card takes the main area");
            assert!(!out.connected());
        }
    }

    #[test]
    fn the_rooms_notice_shows_only_while_online_and_says_who_did_what() {
        let mut r = room(1, vec![member(1, 1), member(2, 1)]);
        r.notice = Some(Notice {
            id: 7,
            kind: NoticeKind::Entered,
            user: UserId([2; 32]),
            name: "阿岚".into(),
            suffix: None,
            color: fixture::color(2),
        });
        let mut s = server(Status::Online, Some(r));
        let shown = |s: &Server| room_notice(s).map(notice_label);
        assert_eq!(shown(&s).as_deref(), Some("阿岚 进入了频道"));
        // The room as last seen, dimmed: no one comes or goes.
        s.status = retrying(1, 100);
        assert_eq!(shown(&s), None);
        s.status = Status::Off;
        assert_eq!(shown(&s), None);
    }

    /// The strip shows the room's newest notice, then the copy: a newer
    /// copy hides no refusal and no share that stopped, nor the reverse.
    #[test]
    fn the_notice_strip_shows_the_rooms_notice_then_the_copy() {
        let notice = |id, kind| Notice {
            id,
            kind,
            user: UserId([2; 32]),
            name: "阿岚".into(),
            suffix: None,
            color: fixture::color(2),
        };
        let refused = notice(5, NoticeKind::Denied(Denied::LastAdmin));
        let mut r = room(1, vec![member(1, 1), member(2, 1)]);
        r.notice = Some(refused.clone());
        let mut s = server(Status::Online, Some(r));
        let lines = notice_lines(&s, true);
        assert_eq!(lines, [NoticeLine::Room(refused), NoticeLine::Copied]);
        assert!(lines[0].problem() && !lines[1].problem());
        assert_eq!(lines[0].label(), strings::DENIED_LAST_ADMIN);
        assert_eq!(lines[1].label(), strings::INVITE_COPIED);
        assert_ne!(lines[0].key(), lines[1].key());

        let stopped = notice(6, NoticeKind::StoppedSharing);
        s.room.as_mut().unwrap().notice = Some(stopped.clone());
        assert_eq!(notice_lines(&s, false), [NoticeLine::Room(stopped)]);
        assert_eq!(notice_lines(&s, false)[0].label(), "阿岚 已停止共享");

        let moved = notice(7, NoticeKind::Moved(howl_client::ChannelId(2)));
        s.room.as_mut().unwrap().notice = Some(moved.clone());
        let lines = notice_lines(&s, false);
        assert_eq!(lines, [NoticeLine::Room(moved)]);
        assert!(!lines[0].problem());
        assert_eq!(lines[0].label(), "阿岚 将你移至此频道");

        let removed = notice(8, NoticeKind::Removed);
        s.room.as_mut().unwrap().notice = Some(removed);
        let lines = notice_lines(&s, false);
        assert!(!lines[0].problem());
        assert_eq!(lines[0].label(), "阿岚 被移出了服务器");

        s.room.as_mut().unwrap().notice = None;
        assert_eq!(notice_lines(&s, true), [NoticeLine::Copied]);
        assert_eq!(notice_lines(&s, false), []);
    }

    #[test]
    fn the_call_is_on_the_microphones_server_from_the_first_try_until_the_user_is_out() {
        let mut a = server(Status::Online, Some(room(1, vec![member(1, 3)])));
        let mut b = server(Status::Off, None);
        (a.key, b.key) = (ServerKey([1; 32]), ServerKey([2; 32]));
        let settings = |active| Settings {
            active,
            ..fixture::settings()
        };
        let call =
            |servers: &[Server], active| call(servers, Some(&settings(active))).map(|s| s.key);
        let both = [a.clone(), b.clone()];
        // In a call on a, whatever the window shows.
        assert_eq!(call(&both, Some(a.key)), Some(a.key));
        assert_eq!(call(&both, Some(b.key)), None, "off: no call");
        // The core reconnected a at start; the microphone goes nowhere,
        // so there is no call until 加入.
        assert_eq!(call(&both, None), None);
        assert_eq!(super::call(&both, None), None, "no settings yet");
        for status in [Status::Connecting { attempt: 0 }, retrying(1, 9)] {
            a.status = status;
            assert_eq!(call(std::slice::from_ref(&a), Some(a.key)), Some(a.key));
        }
        a.status = Status::Refused(Refusal::Full);
        assert_eq!(call(std::slice::from_ref(&a), Some(a.key)), None);
        b.status = Status::Online;
        assert_eq!(call(&[], Some(b.key)), None, "no longer listed");
        // The channel the call is in.
        let r = room(1, vec![member(2, 1), member(1, 2)]);
        assert_eq!(channel_of(&r, &r.members[0]), Some("大厅"));
        assert_eq!(my_channel(&r), Some("游戏"));
    }

    #[test]
    fn a_room_as_last_seen_dims() {
        let seen = Phase::Retrying {
            retry: None,
            room: true,
        };
        assert!(seen.dims_room() && seen.shows_room());
        assert!(!Phase::Online.dims_room());
        let none = Phase::Retrying {
            retry: None,
            room: false,
        };
        assert!(!none.dims_room(), "no room to dim");
    }

    #[test]
    fn the_column_names_the_server_shown_or_asks_to_add_one() {
        assert_eq!(column_title(None), "添加服务器");
        assert_eq!(column_title(Some(&server(Status::Off, None))), "杭州");
        assert_eq!(strings::call_place("", "杭州"), "杭州");
        assert_eq!(strings::call_place("大厅", "杭州"), "大厅 / 杭州");
    }

    #[test]
    fn a_server_that_retries_or_refused_needs_the_user() {
        let mut s = server(Status::Connecting { attempt: 3 }, None);
        // Each new dial of a retry keeps the mark: no blink.
        assert!(needs_user(&s));
        s.status = retrying(1, 100);
        assert!(needs_user(&s));
        s.status = Status::Refused(Refusal::Replaced);
        assert!(needs_user(&s));
        s.status = Status::Connecting { attempt: 0 };
        assert!(!needs_user(&s));
        s.status = Status::Off;
        assert!(!needs_user(&s));
    }

    fn said(author: u8, at_ms: u64) -> Message {
        Message {
            at_ms,
            ..fixture::message(i64::from(author), author)
        }
    }

    /// `hour:minute` today by this device's clock, in ms.
    fn today_at(hour: i8, minute: i8) -> u64 {
        let at = jiff::ZonedDateTime::now()
            .with()
            .hour(hour)
            .minute(minute)
            .second(0);
        at.subsec_nanosecond(0)
            .build()
            .unwrap()
            .timestamp()
            .as_millisecond() as u64
    }

    #[test]
    fn a_person_s_messages_close_together_share_one_name_line_within_a_day() {
        // Noon by this device's clock, so minutes either side stay on the
        // same day.
        let noon = today_at(12, 0);
        let now = jiff::ZonedDateTime::now();
        assert_eq!(
            day(noon),
            format!("{}年{}月{}日", now.year(), now.month(), now.day())
        );
        let mut namesake = said(3, noon + 600_000);
        namesake.name = "m1".into();
        let said = [
            said(1, noon),
            // 4:59 after the last: the same run.
            said(1, noon + 299_999),
            // 5:00 after the last: a new name line.
            said(1, noon + 599_999),
            // Another person of the same name.
            namesake,
            said(2, noon + 600_001),
        ];
        let line = |author| Head { day: None, author };
        let first = Head {
            day: Some(day(noon)),
            author: true,
        };
        assert_eq!(
            heads(&said),
            [first, line(false), line(true), line(true), line(true)]
        );
    }

    #[test]
    fn a_new_day_starts_a_name_line_and_each_day_is_named_once() {
        let midnight = today_at(0, 0);
        let (before, after) = (midnight - 60_000, midnight + 60_000);
        // Two minutes apart, either side of midnight: a new day, so a new
        // name line.
        let new_day = heads(&[said(1, before), said(1, after)]);
        assert_eq!(new_day[1].day, Some(day(after)));
        assert!(new_day[1].author);
        // A wrong clock puts yesterday after today: not named again.
        let skew = heads(&[said(1, before), said(1, after), said(1, before + 30_000)]);
        let days: Vec<_> = skew.iter().map(|h| h.day.clone()).collect();
        assert_eq!(days, [Some(day(before)), Some(day(after)), None]);
        assert!(skew[2].author, "another day than the message above");
    }

    #[test]
    fn the_countdown_rounds_up_and_volumes_read_as_db() {
        assert_eq!(countdown(13_200, 10_000), "4 s");
        assert_eq!(countdown(13_200, 11_300), "2 s");
        assert_eq!(db_label(-6), "\u{2212}6 dB");
        assert_eq!(db_label(0), "0 dB");
        assert_eq!(db_label(10), "+10 dB");
        assert_eq!([MIN_DB, 0, MAX_DB].map(db_at), [0.0, 0.75, 1.0]);
        assert_eq!(countdown(1000, 5000), "1 s");
    }

    fn dev(uid: &str, name: &str, default: bool) -> AudioDevice {
        AudioDevice {
            uid: uid.into(),
            name: DeviceName::Given(name.into()),
            default,
        }
    }

    /// A phone's own parts read in the language shown; a product keeps
    /// the name its system gives it.
    #[test]
    fn a_phone_device_is_worded_in_the_language_shown() {
        let receiver = DeviceName::Kind(DeviceKind::Receiver);
        let airpods = DeviceName::Given("AirPods".into());
        assert_eq!(device_name(&receiver), "听筒");
        assert_eq!(device_name(&airpods), "AirPods");
        crate::language::speak_alone(crate::language::Lang::En);
        assert_eq!(device_name(&receiver), "Earpiece");
        assert_eq!(
            device_name(&DeviceName::Kind(DeviceKind::Speaker)),
            "Speaker"
        );
        assert_eq!(device_name(&airpods), "AirPods");
        crate::language::speak_alone(crate::language::Lang::Zh);
    }

    fn base_settings() -> Settings {
        fixture::settings()
    }

    #[test]
    fn voice_settings_hide_unlisted_devices_and_pick_listed_ones() {
        // No devices listed: no pickers, denoise and echo cancellation on.
        let unlisted = Audio::default();
        let vs = voice_settings(&unlisted, None);
        assert_eq!(vs.input, DeviceControl::Hidden);
        assert_eq!(vs.output, DeviceControl::Hidden);
        assert!(vs.denoise);
        assert!(vs.echo_cancel);
        assert_eq!(vs.error, None);

        // Desktop: a missing saved device shows the device that runs instead,
        // not the default, while keeping the saved UID (none selected).
        let desktop = Audio {
            inputs: vec![
                dev("mic-1", "内置麦克风", true),
                dev("mic-2", "USB 麦", false),
            ],
            outputs: vec![dev("spk-1", "内置扬声器", true)],
            active_input: Some(dev("mic-2", "USB 麦", false)),
            error: Some(AudioError::NoDevice(AudioDirection::Input)),
            ..Audio::default()
        };
        let mut s = base_settings();
        s.input_device = Some("unplugged-mic".into());
        s.output_device = Some("unplugged-spk".into());
        s.denoise = false;
        s.echo_cancel = false;
        let vs = voice_settings(&desktop, Some(&s));
        assert_eq!(
            vs.input,
            DeviceControl::Picker {
                name: strings::INPUT_DEVICE,
                current: strings::device_fallback("USB 麦"),
                options: vec![
                    DeviceOption {
                        uid: None,
                        label: strings::FOLLOW_SYSTEM.get().into(),
                        selected: false,
                        detail: None,
                    },
                    DeviceOption {
                        uid: Some("mic-1".into()),
                        label: "内置麦克风".into(),
                        selected: false,
                        detail: None,
                    },
                    DeviceOption {
                        uid: Some("mic-2".into()),
                        label: "USB 麦".into(),
                        selected: false,
                        detail: None,
                    },
                ],
            }
        );
        // No output runs, as after a failed open: none is current.
        assert_eq!(
            vs.output,
            DeviceControl::Picker {
                name: strings::OUTPUT_DEVICE,
                current: strings::DEVICE_MISSING.get().into(),
                options: vec![
                    DeviceOption {
                        uid: None,
                        label: strings::FOLLOW_SYSTEM.get().into(),
                        selected: false,
                        detail: None,
                    },
                    DeviceOption {
                        uid: Some("spk-1".into()),
                        label: "内置扬声器".into(),
                        selected: false,
                        detail: None,
                    },
                ],
            }
        );
        assert!(!vs.denoise);
        assert!(!vs.echo_cancel);
        assert_eq!(vs.error, Some(strings::AUDIO_NO_INPUT));

        // 跟随系统 names the device the system picks now, once it lists one.
        let vs = voice_settings(&desktop, Some(&base_settings()));
        let DeviceControl::Picker { options, .. } = &vs.input else {
            panic!("hidden");
        };
        assert_eq!(options[0].detail.as_deref(), Some("内置麦克风"));
        let current = |c: DeviceControl| match c {
            DeviceControl::Picker { current, .. } => current,
            DeviceControl::Hidden => panic!("hidden"),
        };
        assert_eq!(current(vs.input), "跟随系统（内置麦克风）");
        let none = Audio {
            inputs: vec![dev("mic-2", "USB 麦", false)],
            ..Audio::default()
        };
        let vs = voice_settings(&none, Some(&base_settings()));
        assert_eq!(current(vs.input), "跟随系统");
    }

    /// Where the output carries the microphone too, the one row is
    /// 音频设备 and no microphone is offered apart; elsewhere each side has
    /// its row.
    #[test]
    fn a_missing_device_is_named_as_its_row() {
        let missing = |direction| AudioError::NoDevice(direction);
        assert_eq!(
            audio_error_line(&missing(AudioDirection::Output), false),
            strings::AUDIO_NO_OUTPUT
        );
        assert_eq!(
            audio_error_line(&missing(AudioDirection::Input), false),
            strings::AUDIO_NO_INPUT
        );
        for direction in [AudioDirection::Input, AudioDirection::Output] {
            assert_eq!(
                audio_error_line(&missing(direction), true),
                strings::AUDIO_NO_DEVICE
            );
        }
    }

    #[test]
    fn a_route_that_carries_the_mic_shows_one_audio_device_row() {
        let listed = |output_carries_mic| Audio {
            inputs: vec![dev("mic", "内置麦克风", true)],
            outputs: vec![dev("spk", "扬声器", true), dev("bt", "AirPods", false)],
            output_carries_mic,
            ..Audio::default()
        };
        let name = |c: &DeviceControl| match c {
            DeviceControl::Picker { name, .. } => Some(*name),
            DeviceControl::Hidden => None,
        };
        let route = voice_settings(&listed(true), Some(&base_settings()));
        assert_eq!(name(&route.input), None);
        assert_eq!(name(&route.output), Some(strings::AUDIO_DEVICE));
        let DeviceControl::Picker {
            current, options, ..
        } = &route.output
        else {
            panic!("hidden");
        };
        assert_eq!(current, "跟随系统（扬声器）");
        let labels: Vec<_> = options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["跟随系统", "扬声器", "AirPods"]);

        let apart = voice_settings(&listed(false), Some(&base_settings()));
        assert_eq!(name(&apart.input), Some(strings::INPUT_DEVICE));
        assert_eq!(name(&apart.output), Some(strings::OUTPUT_DEVICE));
    }

    /// 自动 is the default; turning it off puts the mark where it showed,
    /// a drag moves it in whole dB, and the key mode hides the row.
    #[test]
    fn the_gate_row_shows_the_threshold_and_the_meter_the_level() {
        let audio = Audio::default();
        let mut s = base_settings();
        let auto = voice_settings(&audio, Some(&s)).gate.unwrap();
        assert!(auto.auto);
        assert_eq!(auto.toggled(), Threshold::Level(auto.db));
        assert_eq!((meter_at(LEVEL_FLOOR), meter_at(0)), (0.0, 1.0));

        s.threshold = threshold_at(0.5);
        assert_eq!(s.threshold, Threshold::Level(-30));
        let set = voice_settings(&audio, Some(&s)).gate.unwrap();
        assert_eq!(
            set,
            GateControl {
                auto: false,
                db: -30
            }
        );
        assert_eq!(set.toggled(), Threshold::Auto);
        assert_eq!(meter_at(set.db), 0.5);
        assert_eq!(threshold_at(0.0), Threshold::Level(LEVEL_FLOOR));
        assert_eq!(threshold_at(7.0), Threshold::Level(0));

        let level = MicLevel {
            db: -15,
            open: true,
        };
        assert_eq!(
            meter(level),
            Meter {
                fill: 0.75,
                open: true
            }
        );
        assert_eq!(
            meter(MicLevel::default()),
            Meter {
                fill: 0.0,
                open: false
            }
        );

        s.transmit = Transmit::Key;
        assert_eq!(voice_settings(&audio, Some(&s)).gate, None);
    }

    #[test]
    fn voice_status_turns_audio_error_into_mic_button_and_panel_line() {
        let mut s = base_settings();
        assert_eq!(
            voice_status(&Audio::default(), Some(&s), false),
            VoiceStatus {
                mic: MicButton::Toggle { muted: false },
                error: None,
            }
        );
        s.muted = true;
        assert_eq!(
            voice_status(&Audio::default(), Some(&s), false),
            VoiceStatus {
                mic: MicButton::Toggle { muted: true },
                error: None,
            }
        );
        // An admin's mute keeps the toggle and says why no voice goes out.
        assert_eq!(
            voice_status(&Audio::default(), Some(&s), true),
            VoiceStatus {
                mic: MicButton::Toggle { muted: true },
                error: Some(strings::SILENCED),
            }
        );
        let failed = Audio {
            error: Some(AudioError::NoDevice(AudioDirection::Input)),
            ..Audio::default()
        };
        assert_eq!(
            voice_status(&failed, Some(&s), false),
            VoiceStatus {
                mic: MicButton::Error(strings::AUDIO_NO_INPUT),
                error: Some(strings::AUDIO_NO_INPUT),
            }
        );
    }

    /// A denied microphone breaks the mic button, says why on the panel
    /// and in settings, and offers the system's settings; a device that
    /// fails says its own reason first, as nothing plays then.
    #[test]
    fn a_denied_microphone_shows_why_and_offers_the_system_settings() {
        let s = base_settings();
        let denied = Audio {
            mic_denied: true,
            ..Audio::default()
        };
        assert_eq!(
            voice_status(&denied, Some(&s), false),
            VoiceStatus {
                mic: MicButton::Error(strings::MIC_DENIED),
                error: Some(strings::MIC_DENIED),
            }
        );
        let page = voice_settings(&denied, Some(&s));
        assert_eq!(
            (page.error, page.allow_mic),
            (Some(strings::MIC_DENIED), true)
        );
        let held = Audio {
            error: Some(AudioError::Interrupted),
            ..denied
        };
        assert_eq!(
            voice_status(&held, Some(&s), false).error,
            Some(strings::AUDIO_INTERRUPTED)
        );
        let page = voice_settings(&held, Some(&s));
        assert_eq!(
            (page.error, page.allow_mic),
            (Some(strings::AUDIO_INTERRUPTED), true)
        );
        let fine = voice_settings(&Audio::default(), Some(&s));
        assert_eq!((fine.error, fine.allow_mic), (None, false));
    }

    #[test]
    fn membership_refusals_prompt_for_an_invite_and_denials_hide_the_user() {
        for r in [Refusal::NotMember, Refusal::BadInvite, Refusal::Removed] {
            assert!(needs_invite(&Phase::Lobby(Some(r))), "{r:?}");
        }
        for p in [
            Phase::Welcome,
            Phase::Lobby(None),
            Phase::Lobby(Some(Refusal::Full)),
            Phase::Online,
        ] {
            assert!(!needs_invite(&p), "{p:?}");
        }
        let denied = Notice {
            id: 1,
            kind: NoticeKind::Denied(Denied::LastAdmin),
            user: UserId([1; 32]),
            name: "Ann".into(),
            suffix: None,
            color: fixture::color(1),
        };
        assert!(!notice_shows_user(denied.kind));
        assert_eq!(notice_label(&denied), strings::DENIED_LAST_ADMIN);
        let entered = Notice {
            id: 2,
            kind: NoticeKind::Entered,
            user: UserId([2; 32]),
            name: "Bob".into(),
            suffix: None,
            color: fixture::color(2),
        };
        assert!(notice_shows_user(entered.kind));
        assert_eq!(notice_label(&entered), "Bob 进入了频道");
        let twin = Notice {
            suffix: Some("#0202".into()),
            ..entered
        };
        assert_eq!(notice_who(&twin).as_deref(), Some("Bob #0202"));
        assert_eq!(notice_label(&twin), "Bob #0202 进入了频道");
        assert_eq!(notice_who(&denied), None);
    }

    #[test]
    fn the_person_menu_follows_the_admin_role() {
        let mut ann = member(1, 1);
        ann.admin = true;
        let bob = member(2, 1);
        let mut cy = member(3, 1);
        cy.admin = true;
        cy.silenced = true;
        let r = room(1, vec![ann.clone(), bob.clone(), cy.clone()]);
        assert!(is_admin(&r));
        assert_eq!(
            spoken_member("Ann", true, Mark::MicOff),
            "Ann，管理员，已闭麦"
        );
        let s = server(Status::Online, Some(r.clone()));
        use PersonAction::{GrantAdmin, Kick, Remove, RevokeAdmin, Silence, Unsilence};
        const BAN: PersonAction = PersonAction::Ban { ip: false };
        // Admin on regular member: volume, grant admin, mute for everyone,
        // kick, remove, ban.
        assert_eq!(
            person_menu(&s, bob.id, false, false),
            [GrantAdmin, Silence, Kick, Remove, BAN]
        );
        assert!(has_volume(&s, bob.id));
        // Admin on another admin, muted for everyone: revoke admin, lift it,
        // kick, remove, ban.
        let on_cy = [RevokeAdmin, Unsilence, Kick, Remove, BAN];
        assert_eq!(person_menu(&s, cy.id, true, true), on_cy);
        // The room's flags win over stale ones from the member list.
        assert_eq!(person_menu(&s, cy.id, false, false), on_cy);
        // Admin on self: may step down, never volume, mute, kick or remove.
        assert_eq!(person_menu(&s, ann.id, true, false), [RevokeAdmin]);
        assert!(!has_volume(&s, ann.id));
        // The server's last admin may not step down.
        let mut last = s.clone();
        last.room.as_mut().unwrap().rights.drop_admin = false;
        assert_eq!(person_menu(&last, ann.id, true, false), []);
        assert_eq!(person_menu(&last, cy.id, true, true), on_cy);
        // Admin on offline member: no volume or kick; the list's flags.
        let offline = UserId([9; 32]);
        assert_eq!(
            person_menu(&s, offline, false, true),
            [GrantAdmin, Unsilence, Remove, BAN]
        );
        assert!(!has_volume(&s, offline));
        // Retrying with a cached room: local volume stays, admin actions disappear.
        let retrying_admin = server(retrying(1, 500), Some(r));
        assert_eq!(
            Phase::of(Some(&retrying_admin)),
            Phase::Retrying {
                retry: Some(dropped_at(500)),
                room: true
            }
        );
        assert_eq!(person_menu(&retrying_admin, bob.id, false, false), []);
        assert!(has_volume(&retrying_admin, bob.id));
        // Non-admin sees volume on others, no admin actions.
        let r_bob = room(2, vec![ann, bob, cy]);
        assert!(!is_admin(&r_bob));
        let s_bob = server(Status::Online, Some(r_bob));
        assert_eq!(person_menu(&s_bob, UserId([1; 32]), true, false), []);
        assert!(has_volume(&s_bob, UserId([1; 32])));
    }

    #[test]
    fn only_a_removal_asks_first() {
        let remove = PersonAction::Remove.confirm("Bob", None, false).unwrap();
        assert_eq!(remove.title, "移出 Bob？");
        assert_eq!(remove.description, strings::CONFIRM_REMOVE_DESC);
        assert_eq!(remove.action, strings::REMOVE_MEMBER);
        // Of two people named 老许, the question names the one chosen.
        let twin = PersonAction::Remove
            .confirm("老许", Some("#0303"), false)
            .unwrap();
        assert_eq!(twin.title, "移出 老许 #0303？");
        assert_eq!(PersonAction::GrantAdmin.confirm("Bob", None, false), None);
        assert_eq!(PersonAction::RevokeAdmin.confirm("Bob", None, false), None);
        assert_eq!(remove.also, None);
    }

    /// On an open server, the removed can come back by the address.
    #[test]
    fn a_removal_from_an_open_server_says_the_address_lets_them_back() {
        let remove = PersonAction::Remove.confirm("Bob", None, true).unwrap();
        assert_eq!(remove.description, strings::CONFIRM_REMOVE_OPEN_DESC);
        assert_eq!(remove.action, strings::REMOVE_MEMBER);
    }

    /// 封禁… asks first; its second button bans the address too.
    #[test]
    fn a_ban_asks_with_the_address_as_its_second_button() {
        let ban = PersonAction::Ban { ip: false };
        let ask = ban.confirm("Bob", None, false).unwrap();
        assert_eq!(ask.title, "封禁 Bob？");
        assert_eq!(ask.action, strings::BAN);
        assert_eq!(ask.also, Some(strings::BAN_ADDRESS));
        assert_eq!(ban.answered(Answer::Cancel), None);
        assert_eq!(ban.answered(Answer::Action), Some(ban));
        assert_eq!(
            ban.answered(Answer::Also),
            Some(PersonAction::Ban { ip: true })
        );
        let remove = PersonAction::Remove;
        assert_eq!(remove.answered(Answer::Action), Some(remove));
        assert_eq!(remove.answered(Answer::Cancel), None);
    }

    /// An admin moves anyone else online to another channel; no one else
    /// sees the menu, and it is empty while the server is not online.
    #[test]
    fn an_admin_moves_others_online_to_another_channel() {
        let mut ann = member(1, 1);
        ann.admin = true;
        let bob = member(2, 2);
        let r = room(1, vec![ann.clone(), bob.clone()]);
        let s = server(Status::Online, Some(r.clone()));
        let names = |cs: Vec<Channel>| cs.into_iter().map(|c| c.name).collect::<Vec<_>>();
        assert_eq!(names(move_targets(&s, bob.id)), ["大厅"]);
        assert!(move_targets(&s, ann.id).is_empty(), "not oneself");
        assert!(move_targets(&s, UserId([9; 32])).is_empty(), "offline");
        let away = server(retrying(1, 500), Some(r));
        assert!(move_targets(&away, bob.id).is_empty());
        let s_bob = server(Status::Online, Some(room(2, vec![ann.clone(), bob])));
        assert!(move_targets(&s_bob, ann.id).is_empty(), "not an admin");
    }

    /// The menu is an admin's, and offers 新建频道 and 删除频道 as the
    /// core says the server's limits allow them.
    #[test]
    fn the_channel_menu_is_an_admins_and_follows_the_servers_limits() {
        let mut ann = member(1, 1);
        ann.admin = true;
        let mut r = room(1, vec![ann.clone()]);
        use ChannelAction::{Create, Delete, Rename};
        assert_eq!(
            channel_menu(&server(Status::Online, Some(r.clone()))),
            [Rename, Create, Delete]
        );
        r.rights.delete_channel = false;
        assert_eq!(
            channel_menu(&server(Status::Online, Some(r.clone()))),
            [Rename, Create],
            "the last channel"
        );
        r.rights.create_channel = false;
        assert_eq!(
            channel_menu(&server(Status::Online, Some(r.clone()))),
            [Rename],
            "as many channels as a server holds"
        );
        let not_admin = room(2, vec![ann, member(2, 1)]);
        assert!(channel_menu(&server(Status::Online, Some(not_admin))).is_empty());
        assert!(channel_menu(&server(retrying(1, 500), Some(r))).is_empty());
        let ask = delete_channel_confirm("游戏");
        assert_eq!(ask.title, "删除频道“游戏”？");
        assert_eq!(ask.action, strings::DELETE_CHANNEL);
    }

    /// A channel moved in the list goes before the one after its new
    /// place, or last.
    #[test]
    fn a_channel_moved_in_the_list_goes_before_its_new_neighbour() {
        let cs = fixture::channels(&["大厅", "游戏", "闲聊"]);
        let id = |i: usize| cs[i].id;
        assert_eq!(channel_place(&cs, 1, 0), Some((id(1), Some(id(0)))), "上移");
        assert_eq!(channel_place(&cs, 0, 1), Some((id(0), Some(id(2)))), "下移");
        assert_eq!(channel_place(&cs, 1, 2), Some((id(1), None)), "to the end");
        assert_eq!(channel_place(&cs, 2, 0), Some((id(2), Some(id(0)))));
        assert_eq!(channel_place(&cs, 1, 1), None);
        assert_eq!(channel_place(&cs, 2, 3), None, "past the end");
    }

    #[test]
    fn the_ban_list_shows_newest_first_with_the_address() {
        let v4: std::net::IpAddr = "203.0.113.7".parse().unwrap();
        let v6: std::net::IpAddr = "2001:db8::".parse().unwrap();
        let ban = |target, name: &str, at| Ban {
            target,
            name: name.into(),
            at,
        };
        let rows = ban_rows(&[
            ban(BanTarget::User(UserId([2; 32])), "Bob", 1),
            ban(BanTarget::Ip(v4), "Bob", 2),
            ban(BanTarget::Ip(v6), "Cy", 3),
        ]);
        let shown: Vec<_> = (rows.iter())
            .map(|r| (r.name.as_str(), r.detail.as_deref()))
            .collect();
        assert_eq!(
            shown,
            [
                ("Cy", Some("IP 地址 2001:db8::/64")),
                ("Bob", Some("IP 地址 203.0.113.7")),
                ("Bob", None),
            ]
        );
        assert_eq!(rows[2].target, BanTarget::User(UserId([2; 32])));
    }

    #[test]
    fn server_menu_and_member_list_reflect_role_and_online_state() {
        assert_eq!(
            server_menu(None),
            ServerMenu {
                copy_invite: false,
                copy_admin_invite: false,
                invites: false,
                server_settings: false,
                members: false,
                remove: false,
            }
        );
        let mut ann = member(1, 1);
        ann.admin = true;
        ann.name = "AnnLive".into();
        let mut bob = member(2, 1);
        bob.admin = true;
        bob.name = "BobLive".into();
        let closed_admin = server(
            Status::Online,
            Some(room(1, vec![ann.clone(), bob.clone()])),
        );
        assert_eq!(
            server_menu(Some(&closed_admin)),
            ServerMenu {
                copy_invite: true,
                copy_admin_invite: true,
                invites: true,
                server_settings: true,
                members: false,
                remove: true,
            }
        );
        // Retrying with a dimmed room disables every online/admin server
        // menu entry; the server can still be removed.
        let retrying_admin = server(retrying(1, 500), closed_admin.room.clone());
        assert_eq!(
            server_menu(Some(&retrying_admin)),
            ServerMenu {
                copy_invite: false,
                copy_admin_invite: false,
                invites: false,
                server_settings: false,
                members: false,
                remove: true,
            }
        );
        let mut plain_bob = bob.clone();
        plain_bob.admin = false;
        let closed_member = server(Status::Online, Some(room(2, vec![ann, plain_bob])));
        assert_eq!(
            server_menu(Some(&closed_member)),
            ServerMenu {
                copy_invite: true,
                copy_admin_invite: false,
                invites: true,
                server_settings: false,
                members: true,
                remove: true,
            }
        );
        let off_closed = server(Status::Off, None);
        assert!(!server_menu(Some(&off_closed)).copy_invite);
        assert!(server_menu(Some(&off_closed)).remove);
        let version = closed_member.room.as_ref().unwrap().version;
        assert_eq!(
            server_version(Some(&closed_member)),
            Some(strings::server_version(version)),
            "a member sees it too"
        );
        assert_eq!(server_version(Some(&off_closed)), None);

        let info = |id: u8, name: &str, admin: bool| MemberInfo {
            silenced: false,
            id: UserId([id; 32]),
            name: name.into(),
            color: fixture::color(id),
            admin,
            seen: 10,
        };
        // Stale MemberInfo name and admin flag are overridden by the live Room.
        let list = member_list(
            &[
                info(4, "Dan", true),
                info(3, "Cy", false),
                info(2, "BobStale", false),
                info(1, "AnnStale", true),
            ],
            closed_admin.room.as_ref(),
        );
        let order: Vec<_> = list
            .iter()
            .map(|r| (r.id.0[0], r.name.as_str(), r.online, r.admin, r.is_me))
            .collect();
        assert_eq!(
            order,
            [
                (1, "AnnLive", true, true, true),
                (2, "BobLive", true, true, false),
                (4, "Dan", false, true, false),
                (3, "Cy", false, false, false),
            ]
        );
        assert!(
            list.iter().all(|r| r.suffix.is_none()),
            "no two share a name"
        );
        assert_eq!(list[0].full_name(), "AnnLive（你）");
    }

    #[test]
    fn today_and_yesterday_head_their_days() {
        let now = 1_765_000_000_000;
        assert_eq!(day_heading(now, now), strings::TODAY);
        assert_eq!(day_heading(now - DAY_MS, now), strings::YESTERDAY);
        // In New York, 2026-03-08 has 23 hours: half past midnight on the
        // 9th, 24 hours back is the 7th, which is two days back.
        let york = jiff::tz::TimeZone::get("America/New_York").unwrap();
        let at = |s: &str| {
            let t = s.parse::<jiff::civil::DateTime>().unwrap();
            t.to_zoned_datetime(york.clone())
                .unwrap()
                .timestamp()
                .as_millisecond() as u64
        };
        let now = at("2026-03-09T00:30");
        let heading = |s| day_heading_in(at(s), now, york.clone());
        assert_eq!(heading("2026-03-08T12:00"), strings::YESTERDAY.get());
        assert_eq!(
            heading("2026-03-07T23:30"),
            day_in(at("2026-03-07T23:30"), york.clone())
        );
        assert_eq!(day_heading(now - 3 * DAY_MS, now), day(now - 3 * DAY_MS));
    }

    /// An offline member's row says when they were last online: today or
    /// yesterday with the time, else the day.
    #[test]
    fn an_offline_member_shows_when_they_were_last_seen() {
        let seen = 1_765_000_000_000;
        let info = |id: u8, seen| MemberInfo {
            id: UserId([id; 32]),
            name: format!("m{id}"),
            color: fixture::color(id),
            admin: false,
            seen,
            silenced: false,
        };
        let r = room(1, vec![member(1, 1)]);
        let list = member_list(&[info(1, seen), info(2, seen), info(3, 0)], Some(&r));
        let status = |now| list.iter().map(|r| r.status(now)).collect::<Vec<_>>();
        let today = format!("最后在线：今天 {}", clock(seen));
        assert_eq!(status(seen), ["在线", &today, "离线"]);
        let yesterday = format!("最后在线：昨天 {}", clock(seen));
        assert_eq!(status(seen + DAY_MS)[1], yesterday);
        let long_ago = format!("最后在线：{}", day(seen));
        assert_eq!(status(seen + 3 * DAY_MS)[1], long_ago);
    }

    /// Two members of one name each show a suffix in the list, the one
    /// online as the one offline, and so does the question before a
    /// removal; a third name shows none.
    #[test]
    fn same_name_members_differ_in_the_list() {
        let info = |id: u8, name: &str| MemberInfo {
            silenced: false,
            id: UserId([id; 32]),
            name: name.into(),
            color: fixture::color(id),
            admin: false,
            seen: 10,
        };
        let mut me = member(1, 1);
        me.name = "林舟".into();
        let mut xu = member(3, 1);
        xu.name = "老许".into();
        let r = room(1, vec![me, xu]);
        let list = member_list(
            &[info(1, "林舟"), info(3, "老许"), info(4, "老许")],
            Some(&r),
        );
        let shown: Vec<_> = list.iter().map(|r| (r.full_name(), r.online)).collect();
        assert_eq!(
            shown,
            [
                ("老许 #0303".to_owned(), true),
                ("林舟（你）".to_owned(), true),
                ("老许 #0404".to_owned(), false),
            ]
        );
        let ask = PersonAction::Remove.confirm(&list[2].name, list[2].suffix.as_deref(), false);
        assert_eq!(ask.unwrap().title, "移出 老许 #0404？");
    }

    /// Only a refusal is a denial, and only while the server is online.
    #[test]
    fn a_denial_is_the_rooms_refusal_while_online() {
        let notice = |kind| Notice {
            id: 1,
            kind,
            user: UserId([1; 32]),
            name: "Ann".into(),
            suffix: None,
            color: fixture::color(1),
        };
        let mut r = room(1, vec![member(1, 1)]);
        r.notice = Some(notice(NoticeKind::Denied(Denied::LastAdmin)));
        let online = server(Status::Online, Some(r.clone()));
        assert_eq!(denied(&online), Some(Denied::LastAdmin));
        assert_eq!(denied(&server(retrying(1, 500), Some(r.clone()))), None);
        r.notice = Some(notice(NoticeKind::Left));
        assert_eq!(denied(&server(Status::Online, Some(r))), None);
    }

    #[test]
    fn answer_from_action_id_maps_confirm_buttons() {
        assert_eq!(
            Answer::from_action_id(Some(Answer::ACTION_ID)),
            Answer::Action
        );
        assert_eq!(Answer::from_action_id(Some(Answer::ALSO_ID)), Answer::Also);
        assert_eq!(
            Answer::from_action_id(Some(Answer::CANCEL_ID)),
            Answer::Cancel
        );
        assert_eq!(Answer::from_action_id(None), Answer::Cancel);
        assert_eq!(Answer::from_action_id(Some("unknown")), Answer::Cancel);
    }
}
