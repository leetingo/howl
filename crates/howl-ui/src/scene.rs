//! What the window shows, derived from the core's blocks: plain functions,
//! so the rules of the design are tested without a window.

use std::fmt;

use howl_client::LinkMark;
use howl_client::{
    Audio, AudioDevice, AudioDirection, AudioError, Availability, Color, Delivery, Denied, Failure,
    LEVEL_FLOOR, MAX_DB, MIN_DB, Member, MemberInfo, Message, MicLevel, MicTest, MicTestBlock,
    Names, Notice, NoticeKind, Older, Playing, Refusal, Room, Server, ServerKey, Settings, Status,
    Threshold, Transmit, UserId,
};
use howl_client::{Ban, BanTarget, Channel, ChannelId, Chat, DeviceKind, DeviceName};
use nsh_core::prelude::Rgba;
use pinyin::ToPinyin;

use crate::language::{self, Lang, Word};
use crate::theme::Palette;
use crate::{strings, theme};

mod message;
mod runs;
mod talk;
mod timeline;
mod voice;
pub use message::*;
pub use runs::*;
pub use talk::*;
pub use timeline::*;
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
    /// goes only to the server the user chose, so on any other they are
    /// muted. There the mark is their own mute, as the mic key shows it,
    /// also while the link drops or a move is on its way. Out of voice no
    /// one talks or hears there: no mark.
    pub fn of(m: &Member, me: Option<(&Settings, ServerKey)>) -> Mark {
        let (muted, sound_off) = me.map_or((m.muted, m.deafened), |(s, server)| {
            (s.muted || s.active != Some(server), s.sound_off)
        });
        if !m.in_voice {
            Mark::None
        } else if m.silenced {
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
    /// them on any server but the one they chose for the microphone.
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

/// What assistive technology reads for `m` in the channel tree: their name
/// whole, 你 on this user's, a bot's mark, then as `spoken_member`.
pub fn spoken_person(m: &Member, you: bool, mark: Mark) -> String {
    let mut name = full_name(&m.name, m.suffix.as_deref(), you);
    if m.bot {
        name = strings::spoken(&[&name, strings::BOT.get()]);
    }
    spoken_member(&name, m.admin, mark)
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

/// Puts people in the order every list shows them: people before bots,
/// then by name, then by id. The server lists them in no set order, so a
/// list in its order would reshuffle after each reconnect.
pub fn in_order(members: &mut [Member]) {
    members.sort_by_cached_key(|m| (m.bot, name_key(&m.name), m.id.0));
}

/// Where a name sorts: each Chinese character by its pinyin, every other
/// letter in lower case, so Chinese and Latin names share one order, as
/// 阿岚, Bob, 老陈.
pub(crate) fn name_key(name: &str) -> String {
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
    /// anything: the removed come back with any invite still open, or on an
    /// `open` server with the address alone, and only a ban keeps them out.
    /// A kick asks nothing: the person may join again at once. The `suffix`
    /// that tells `name` from another person's shows here as on their row.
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
    /// The action removes or replaces something, so its button shows as
    /// a danger.
    pub destructive: bool,
}

impl Confirm {
    fn plain(title: String, description: Word, action: Word) -> Self {
        Self {
            title,
            description,
            action,
            also: None,
            destructive: true,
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
/// menu's order, what `is_danger` last: never mute, kick or remove
/// themselves, kick only someone online, and stop being an admin only
/// while another one is. Only while the server is online, so a dimmed
/// retrying room never offers dead commands. The room's flags win over
/// `target_admin` and `target_silenced`, a member list's, which may be
/// stale. A bot is no member, so none applies: the 扩展 page manages it.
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
    if live.is_some_and(|m| m.bot) {
        return Vec::new();
    }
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

/// Whether this user, as an admin, may move `target` to another channel:
/// anyone else in voice, while the server is online. An admin's move keeps
/// someone out of voice out of it, so it would move only whose chat they
/// read.
pub fn can_move(server: &Server, target: UserId) -> bool {
    server.room.as_ref().is_some_and(|room| {
        Phase::of(Some(server)) == Phase::Online
            && is_admin(room)
            && target != room.me
            && room.members.iter().any(|m| m.id == target && m.in_voice)
    })
}

/// The channels an admin may move `target` to, in order: any channel but
/// theirs, when `can_move` allows it.
pub fn move_targets(server: &Server, target: UserId) -> Vec<Channel> {
    let Some(room) = server.room.as_ref().filter(|_| can_move(server, target)) else {
        return Vec::new();
    };
    let Some(m) = room.members.iter().find(|m| m.id == target) else {
        return Vec::new();
    };
    (room.channels.iter())
        .filter(|c| c.id != m.channel)
        .cloned()
        .collect()
}

/// What dropping a person on a channel does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing {
    /// This user joins the channel, as a press on it does.
    Join(ChannelId),
    /// An admin moves someone else there, as 移动到 does.
    Move(UserId, ChannelId),
}

impl Landing {
    pub fn channel(self) -> ChannelId {
        match self {
            Landing::Join(c) | Landing::Move(_, c) => c,
        }
    }
}

/// What dropping `who` on `channel` does: this user joins it while the
/// server is online, as a press does, and an admin moves anyone else as
/// `can_move` allows. Nothing onto the channel `who` is in already; out
/// of voice this user is in none, so the channel the server holds them
/// in takes them back into its voice.
pub fn landing(server: &Server, who: UserId, channel: ChannelId) -> Option<Landing> {
    let room = server.room.as_ref()?;
    room.channels.iter().find(|c| c.id == channel)?;
    let m = room.members.iter().find(|m| m.id == who)?;
    if m.channel == channel && (who != room.me || in_voice(room)) {
        return None;
    }
    if who == room.me {
        Phase::of(Some(server))
            .can_join_channel()
            .then_some(Landing::Join(channel))
    } else {
        can_move(server, who).then_some(Landing::Move(who, channel))
    }
}

/// Whether `who` may be dragged at all: some channel would take them.
pub fn can_drag(server: &Server, who: UserId) -> bool {
    server
        .room
        .as_ref()
        .is_some_and(|room| (room.channels.iter()).any(|c| landing(server, who, c.id).is_some()))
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
/// another person in the room who `speaks`.
pub fn has_volume(server: &Server, target: UserId) -> bool {
    (server.room.as_ref())
        .is_some_and(|r| target != r.me && r.members.iter().any(|m| m.id == target && speaks(m)))
}

/// Whether `m` may be heard: a person. No scope lets a bot speak, so a
/// bot has no volume.
pub fn speaks(m: &Member) -> bool {
    !m.bot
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
    /// Open the members online, without the settings: any other online
    /// member.
    pub members: bool,
    /// The server's extensions: a group of the members page, and an
    /// admin's 扩展 page of the server settings. Only a server that has
    /// them (`Room::extensions`), online.
    pub extensions: bool,
    /// An admin's 表情 page of the server settings, on a server that has
    /// stickers, online.
    pub stickers: bool,
    /// Forget the server on this device, after `remove_server_confirm`:
    /// any saved server, online or not.
    pub remove: bool,
    /// 断开连接, which `Core::leave` does: end the link and its call, and
    /// keep the server saved, while it connects, is online or retries. Out
    /// of voice no call bar holds 离开, so the menu does.
    pub disconnect: bool,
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
        extensions: online && room.is_some_and(|r| r.extensions),
        stickers: admin && room.is_some_and(|r| r.rights.manage_stickers),
        remove: true,
        disconnect: Phase::of(Some(server)).call_state().is_some(),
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
        destructive: true,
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

/// One row of the server's member list, as `member_list` tells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberRow {
    pub id: UserId,
    pub name: String,
    /// Tells `name` from that of another member of the same name in the list.
    pub suffix: Option<String>,
    pub admin: bool,
    /// An admin muted them for everyone.
    pub silenced: bool,
    pub online: bool,
    pub is_me: bool,
    pub color: Color,
    /// When an offline member's last session started or ended; 0 if
    /// unknown.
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

/// The members this user may see, in one order on every platform: online
/// first, then admins first within each group, then by name as every list
/// orders it, and id. An admin sees all of `listed`, the server's list.
/// Anyone else sees the people of `room`, who are online: a server up to
/// 0.1.11 lists the offline ones to them too.
pub fn member_list(listed: &[MemberInfo], room: &Room) -> Vec<MemberRow> {
    let present = |m: &Member| MemberRow {
        id: m.id,
        name: m.name.clone(),
        suffix: None,
        admin: m.admin,
        silenced: m.silenced,
        online: true,
        is_me: room.me == m.id,
        color: m.color,
        seen: 0,
    };
    let mut rows: Vec<MemberRow> = if is_admin(room) {
        (listed.iter())
            .map(|m| match room.members.iter().find(|u| u.id == m.id) {
                Some(live) => present(live),
                None => MemberRow {
                    id: m.id,
                    name: m.name.clone(),
                    suffix: None,
                    admin: m.admin,
                    silenced: m.silenced,
                    online: false,
                    is_me: false,
                    color: m.color,
                    seen: m.seen,
                },
            })
            .collect()
    } else {
        (room.members.iter())
            .filter(|m| !m.bot)
            .map(present)
            .collect()
    };
    let names = Names::of(rows.iter().map(|r| (r.id, r.name.as_str())));
    for r in &mut rows {
        r.suffix = names.suffix(r.id, &r.name);
    }
    rows.sort_by_cached_key(|r| (!r.online, !r.admin, name_key(&r.name), r.id.0));
    rows
}

/// The people in the voice of `channel`, in the order every list shows
/// people: neither speech nor a server that lists them again in its own
/// order moves one.
pub fn people_in(room: &Room, channel: ChannelId) -> Vec<Member> {
    let mut people: Vec<_> = (room.members.iter())
        .filter(|m| m.channel == channel && m.in_voice)
        .cloned()
        .collect();
    in_order(&mut people);
    people
}

/// The channel the stage shows: this user's while in voice, the one a
/// move of theirs goes to first; out of it, the one whose chat shows,
/// whose voice 加入语音 joins.
pub fn stage_channel(room: &Room) -> Option<ChannelId> {
    if in_voice(room) {
        destination(room)
    } else {
        viewed(room)
    }
}

/// The people in the voice of the channel the stage shows, this user
/// among them while in it, as `people_in` lists them: in voice, of the
/// channel the server holds them in.
pub fn stage(room: &Room) -> Vec<Member> {
    let channel = match me(room) {
        Some(me) if me.in_voice => Some(me.channel),
        _ => viewed(room),
    };
    channel.map_or_else(Vec::new, |c| people_in(room, c))
}

/// The people online on the server who are in no voice, this user among
/// them while out of it, in the order every list shows people. The
/// channel tree lists them after the channels, under
/// `strings::NOT_IN_VOICE`.
pub fn out_of_voice(room: &Room) -> Vec<Member> {
    let mut people: Vec<_> = (room.members.iter())
        .filter(|m| !m.in_voice && !m.bot)
        .cloned()
        .collect();
    in_order(&mut people);
    people
}

/// The server's bots, in the order of names. The channel tree lists them
/// last, under `strings::BOTS`, apart from every channel: a bot answers
/// in any channel its scopes reach, so the one it is in tells the user
/// nothing.
pub fn bots(room: &Room) -> Vec<Member> {
    let mut bots: Vec<_> = room.members.iter().filter(|m| m.bot).cloned().collect();
    in_order(&mut bots);
    bots
}

/// This user is in the voice of the server, as they chose.
pub fn in_voice(room: &Room) -> bool {
    me(room).is_some_and(|m| m.in_voice)
}

/// Whether 离开语音 shows for `server`: online, in its voice, on a server
/// that knows voice apart from being online.
pub fn can_leave_voice(server: &Server) -> bool {
    let room = server.room.as_ref();
    Phase::of(Some(server)) == Phase::Online && room.is_some_and(|r| r.presence && in_voice(r))
}

/// The call's leave key, wherever it shows: 离开语音 where
/// `can_leave_voice`, else 离开, which ends the link to the server with
/// the call. The call bar and the system's call controls both follow it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leave {
    Voice,
    Server,
}

impl Leave {
    pub fn of(server: &Server) -> Leave {
        if can_leave_voice(server) {
            Leave::Voice
        } else {
            Leave::Server
        }
    }

    pub fn label(self) -> Word {
        match self {
            Leave::Voice => strings::LEAVE_VOICE,
            Leave::Server => strings::LEAVE,
        }
    }
}

/// Whether 加入语音 shows for `server`: online and out of its voice. It
/// joins the voice of the channel whose chat shows, `viewed`.
pub fn can_join_voice(server: &Server) -> bool {
    let room = server.room.as_ref();
    Phase::of(Some(server)) == Phase::Online && room.is_some_and(|r| !in_voice(r))
}

/// Whether a channel's menu offers 查看消息 for `channel`: its chat shows
/// with no move, where a message may go. Out of voice it is the channels'
/// one way to a chat, as opening one joins its voice, so every channel
/// offers it; in voice, all but the one whose chat shows.
pub fn can_view_chat(server: &Server, channel: ChannelId) -> bool {
    let Some(room) = server.room.as_ref() else {
        return false;
    };
    let shows = in_voice(room) && viewed(room) == Some(channel);
    Phase::of(Some(server)) == Phase::Online
        && room.channel(channel).is_some()
        && !shows
        && can_post(room, channel)
}

/// Whether the availability and its text show for this user to set: some
/// server of theirs knows of them, as one before that shows everyone
/// online; or the user chose other than 在线, which then still holds on
/// this device, such as 请勿打扰 keeping notifications away, so they can
/// undo it.
pub fn shows_status(servers: &[Server], settings: Option<&Settings>) -> bool {
    let chosen = settings.is_some_and(|s| s.availability != Availability::Online);
    chosen || (servers.iter()).any(|s| s.room.as_ref().is_some_and(|r| r.presence))
}

/// The dot on an avatar: on a person's, whether to reach them, and none
/// while online; on a bot's card, whether its program is connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dot {
    Away,
    Busy,
    Online,
}

impl Dot {
    pub fn color(self, p: &Palette) -> Rgba {
        match self {
            Dot::Away => p.presence_away,
            Dot::Busy => p.presence_busy,
            Dot::Online => p.presence_online,
        }
    }

    /// What a tooltip and assistive technology say of it.
    pub fn word(self) -> Word {
        match self {
            Dot::Away => strings::AWAY,
            Dot::Busy => strings::BUSY,
            Dot::Online => strings::ONLINE,
        }
    }
}

pub fn status_dot(m: &Member) -> Option<Dot> {
    match m.availability {
        Availability::Online => None,
        Availability::Away => Some(Dot::Away),
        Availability::Busy => Some(Dot::Busy),
    }
}

/// The name of `game` in the language shown: every view that names a game
/// takes it from here.
pub fn game_name(game: &Playing) -> &str {
    match language::shown() {
        Lang::Zh => game.name_zh.as_deref().unwrap_or(&game.name),
        Lang::En => &game.name,
    }
}

/// What a person's row says on hover, a line each, or their card below the
/// name, as one: `在线 · 正在玩 艾尔登法环`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusLine {
    /// The availability with its text, as `在线`, `暂离 · 开会`.
    pub status: String,
    /// `正在玩` and the game, while they play one.
    pub playing: Option<String>,
}

impl fmt::Display for StatusLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let playing = self.playing.as_deref().unwrap_or_default();
        f.write_str(&strings::dotted(&[&self.status, playing]))
    }
}

/// A bot has none: no one sets an availability for it, and it plays
/// nothing.
pub fn status_line(m: &Member) -> Option<StatusLine> {
    if m.bot {
        return None;
    }
    let word = status_dot(m).map_or(strings::ONLINE, Dot::word).get();
    let note = m.note.as_deref().unwrap_or_default();
    Some(StatusLine {
        status: strings::dotted(&[word, note]),
        playing: m.playing.as_ref().map(|g| strings::playing(game_name(g))),
    })
}

/// One choice of the availability's menu or page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusChoice {
    pub availability: Availability,
    pub label: Word,
    /// What it does on this device, under the label.
    pub detail: Option<Word>,
    /// The user's choice: checked.
    pub chosen: bool,
}

/// The choices of availability, in the order the menu and the page list
/// them, the user's one checked.
pub fn status_choices(settings: Option<&Settings>) -> [StatusChoice; 3] {
    let chosen = settings.map_or(Availability::Online, |s| s.availability);
    [
        (Availability::Online, strings::ONLINE, None),
        (Availability::Away, strings::AWAY, None),
        (Availability::Busy, strings::BUSY, Some(strings::BUSY_NOTE)),
    ]
    .map(|(availability, label, detail)| StatusChoice {
        availability,
        label,
        detail,
        chosen: availability == chosen,
    })
}

/// The word by this user's name: what the dot on their avatar says, as
/// 暂离 while the computer is idle, else the availability chosen.
pub fn status_word(me: Option<&Member>, settings: Option<&Settings>) -> Word {
    match me.and_then(status_dot) {
        Some(Dot::Away) => return strings::AWAY,
        Some(Dot::Busy) => return strings::BUSY,
        _ => {}
    }
    let chosen = status_choices(settings).into_iter().find(|c| c.chosen);
    chosen.map_or(strings::ONLINE, |c| c.label)
}

/// Whether this device shows message notifications: 消息通知 is on and the
/// user is not 请勿打扰.
pub fn notifies(settings: &Settings) -> bool {
    settings.notify && settings.availability != Availability::Busy
}

pub fn channel_of<'a>(room: &'a Room, m: &Member) -> Option<&'a str> {
    room.channel(m.channel).map(|c| c.name.as_str())
}

/// The channel the views put this user in: the one a move of theirs goes
/// to, else the one the server holds them in. Whom they hear follows
/// `Member::channel` alone; where a message goes, `viewed`.
pub fn destination(room: &Room) -> Option<ChannelId> {
    room.going.or_else(|| me(room).map(|m| m.channel))
}

/// The channel whose chat shows: the one the user chose to read, else
/// `destination`. A message the user writes goes there.
pub fn viewed(room: &Room) -> Option<ChannelId> {
    room.viewing.or_else(|| destination(room))
}

/// Whether a message may go to `channel`, the one whose chat shows: any
/// channel of the room, in voice or out of it. A server that knows no
/// voice apart from being online takes one only where it holds the user,
/// with no move of theirs on its way: it puts the message there.
pub fn can_post(room: &Room, channel: ChannelId) -> bool {
    let held = me(room).is_some_and(|m| m.channel == channel);
    room.channel(channel).is_some()
        && (room.presence || (held && destination(room) == Some(channel)))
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
        Denied::TooManyStickers => strings::DENIED_TOO_MANY_STICKERS,
        Denied::ChannelTaken => strings::DENIED_CHANNEL_TAKEN,
        Denied::NotOnline => strings::DENIED_NOT_ONLINE,
        Denied::Busy => strings::DENIED_BUSY,
        // Only an extension's link hears it.
        Denied::NoScope => strings::NOT_DONE,
    }
}

pub fn notice_action(kind: NoticeKind) -> Word {
    match kind {
        NoticeKind::Entered => strings::ENTERED,
        NoticeKind::Left => strings::LEFT,
        NoticeKind::Denied(d) => denied_line(d),
        NoticeKind::InviteGone => strings::INVITE_GONE,
        NoticeKind::StoppedSharing => strings::STOPPED_SHARING,
        NoticeKind::Moved(_) => strings::MOVED_YOU,
        NoticeKind::Removed => strings::REMOVED_FROM_SERVER,
        NoticeKind::NotDone => strings::NOT_DONE,
    }
}

/// Whether the notice shows an avatar and user name before the text.
pub fn notice_shows_user(kind: NoticeKind) -> bool {
    !matches!(
        kind,
        NoticeKind::Denied(_) | NoticeKind::InviteGone | NoticeKind::NotDone
    )
}

/// Who a notice names, with the suffix that tells them from another
/// person of the same name; `None` for one that names no one.
pub fn notice_who(notice: &Notice) -> Option<String> {
    (notice_shows_user(notice.kind))
        .then(|| full_name(&notice.name, notice.suffix.as_deref(), false))
}

/// What a screen reader hears of a notice: who, if it names anyone, then
/// what happened.
pub fn notice_label(notice: &Notice) -> String {
    let what = notice_action(notice.kind).get();
    match notice_who(notice) {
        Some(who) => strings::did(&who, what),
        None => what.to_owned(),
    }
}

/// The room's newest notice while the server is online; a room shown as
/// last seen tells no one's coming or going, only what the drop undid.
pub fn room_notice(server: &Server) -> Option<&Notice> {
    let notice = server.room.as_ref()?.notice.as_ref()?;
    let phase = Phase::of(Some(server));
    let shows = match notice.kind {
        NoticeKind::NotDone => phase.shows_room(),
        _ => phase == Phase::Online,
    };
    shows.then_some(notice)
}

/// One line of the room's notice strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoticeLine {
    /// The room's newest notice: someone came, went or stopped sharing,
    /// an admin moved this user, the server refused this user's last
    /// request, the invite they opened is gone, or a drop left a request
    /// unsent.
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

    /// The line says why what this user asked went nowhere. An invite that
    /// is gone is none: this user is in, as they were.
    pub fn problem(&self) -> bool {
        matches!(self, NoticeLine::Room(n)
            if matches!(n.kind, NoticeKind::Denied(_) | NoticeKind::NotDone))
    }
}

/// The room's notice strip on `server`, in order: its newest notice, then
/// 已复制邀请链接 while `copied`. Each shows for its own while, so a copy
/// never hides a refusal or a share that stopped, nor the reverse.
/// `chat` is the channel whose chat shows on screen beside the strip. A
/// server that writes presence lines puts who came into this user's call
/// or left it there, so the strip leaves it out while that chat shows.
pub fn notice_lines(server: &Server, copied: bool, chat: Option<ChannelId>) -> Vec<NoticeLine> {
    let in_chat = |n: &Notice| {
        let room = server.room.as_ref();
        let here = room.and_then(me).map(|m| m.channel);
        matches!(n.kind, NoticeKind::Entered | NoticeKind::Left)
            && room.is_some_and(|r| r.presence_lines)
            && chat.is_some()
            && chat == here
    };
    let room = (room_notice(server).filter(|n| !in_chat(n)))
        .cloned()
        .map(NoticeLine::Room);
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
        | NoticeKind::Removed
        | NoticeKind::InviteGone
        | NoticeKind::NotDone => None,
    }
}

/// The round trip up to which the link is good, as far as latency goes.
pub const GOOD_LATENCY_MS: u32 = 150;
/// The loss above which a point shows as poor: 5 %.
pub const GOOD_LOSS_PERMILLE: u32 = 50;
/// The least voice due that a loss figure needs: a second of it. A call
/// that is mostly silence brings a few datagrams in 10 s, and one lost of
/// a few would read as a loss far over 5 %.
pub const LOSS_MIN_DUE: u64 = 50;

/// Whether a round trip is too slow for good voice.
pub fn poor_latency(ms: u32) -> bool {
    ms > GOOD_LATENCY_MS
}

/// Why a ping finds the link too poor for good voice: its round trip too
/// slow, or else its loss too high, per thousand, rounded to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoorBy {
    Latency,
    Loss(u32),
}

impl PoorBy {
    /// Why a ping with this round trip and loss, where known, is poor;
    /// `None` when it is good. The signal and the panel's grade
    /// follow it, at two pings in a row; the chart inks each half by its
    /// own line.
    pub fn of(rtt_ms: u32, loss: Option<Loss>) -> Option<PoorBy> {
        if poor_latency(rtt_ms) {
            return Some(PoorBy::Latency);
        }
        loss.filter(|l| l.poor())
            .map(|l| PoorBy::Loss(l.permille()))
    }
}

/// Of the voice due, the datagrams lost: at least `LOSS_MIN_DUE` due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Loss {
    lost: u64,
    due: u64,
}

impl Loss {
    /// `None` under `LOSS_MIN_DUE`.
    pub fn of(lost: u64, due: u64) -> Option<Loss> {
        (due >= LOSS_MIN_DUE).then_some(Loss { lost, due })
    }

    /// Per thousand, rounded to the nearest: only to show. 25 of 496 is
    /// over 5 %, yet rounds to 5.0 %.
    pub fn permille(self) -> u32 {
        ((self.lost * 1000 + self.due / 2) / self.due) as u32
    }

    /// Whether it is too high for good voice: over 5 %, exactly.
    pub fn poor(self) -> bool {
        u128::from(self.lost) * 1000 > u128::from(self.due) * u128::from(GOOD_LOSS_PERMILLE)
    }
}

/// The server's signal: latency belongs to the server, not a channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    /// Online, before the first latency sample.
    Measuring,
    /// The last ping's round trip: poor once two pings in a row were
    /// poor by `PoorBy::of`, each with the loss since the ping before,
    /// and why the last one was.
    Good(u32),
    Poor(u32, PoorBy),
    /// Online, but no voice gets through, whatever the round trip says.
    NoVoice,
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
            Status::Online if server.room.as_ref().is_some_and(|r| r.voice_blocked) => {
                Signal::NoVoice
            }
            Status::Online => {
                // Each ping's round trip and why it was poor. One poor
                // ping is no poor link: the grade turns poor at the second
                // in a row, and good at the first good one. A ping after
                // a drop stands alone.
                let graded = |m: &LinkMark| match *m {
                    LinkMark::Pong {
                        rtt_ms, due, lost, ..
                    } => {
                        let ms = rtt_ms.into();
                        Some((ms, PoorBy::of(ms, Loss::of(lost.into(), due.into()))))
                    }
                    LinkMark::Dropped { .. } => None,
                };
                let link = server.room.as_ref().map_or(&[][..], |r| &r.link[..]);
                let mut back = link.iter().rev().map(graded);
                match (back.next().flatten(), back.next().flatten()) {
                    (Some((ms, Some(why))), Some((_, Some(_)))) => Signal::Poor(ms, why),
                    (Some((ms, _)), _) => Signal::Good(ms),
                    (None, _) => Signal::Measuring,
                }
            }
            Status::Connecting { attempt: 0 } => Signal::Connecting,
            Status::Connecting { .. } | Status::Retrying { .. } => Signal::Reconnecting,
            Status::Refused(why) => Signal::Refused(*why),
            Status::Off => Signal::Off,
        }
    }

    /// How many of the three bars are lit: all while the link is good,
    /// before the first sample too, and fewer the worse it is.
    pub fn bars(self) -> usize {
        match self {
            Signal::Good(_) | Signal::Measuring => 3,
            Signal::Poor(..) => 2,
            Signal::NoVoice => 1,
            _ => 0,
        }
    }

    pub fn label(self) -> String {
        match self {
            Signal::Measuring => strings::MEASURING,
            Signal::Good(ms) | Signal::Poor(ms, PoorBy::Latency) => return strings::latency(ms),
            Signal::Poor(_, PoorBy::Loss(permille)) => {
                return strings::loss_of(&strings::percent(permille));
            }
            Signal::NoVoice => strings::NO_VOICE,
            Signal::Connecting => strings::CONNECTING,
            Signal::Reconnecting => strings::RECONNECTING,
            Signal::Refused(r) => return refusal_line(r),
            Signal::Off => strings::NOT_CONNECTED,
        }
        .get()
        .to_owned()
    }

    /// What a screen reader says by the glyph: its color alone tells that a
    /// figure is poor.
    pub fn spoken(self) -> String {
        match self {
            Signal::Poor(..) => strings::spoken(&[&self.label(), &self.grade()]),
            _ => self.label(),
        }
    }

    /// The network panel's word for the link: 良好 or 较差 while the label
    /// is a figure, else what `label` says.
    pub fn grade(self) -> String {
        match self {
            Signal::Good(_) => strings::LINK_GOOD.get().to_owned(),
            Signal::Poor(..) => strings::LINK_POOR.get().to_owned(),
            other => other.label(),
        }
    }

    /// The network panel's line under the round trip, where the grade
    /// alone does not say what is wrong.
    pub fn problem(self) -> Option<Word> {
        (self == Signal::NoVoice).then_some(strings::VOICE_BLOCKED)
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

/// What the dock's call capsule says on both apps: the channel, and a line
/// under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallCapsule {
    pub title: String,
    pub line: CallLine,
}

/// The line under the capsule's title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallLine {
    /// The server's name.
    Place(String),
    /// The link is on its way, with the time left before the next try.
    Waiting(String),
    /// Why this user cannot talk.
    Problem(String),
}

impl CallLine {
    pub fn text(&self) -> &str {
        match self {
            CallLine::Place(t) | CallLine::Waiting(t) | CallLine::Problem(t) => t,
        }
    }
}

impl CallCapsule {
    /// Of the call's server, with why this user cannot talk (`error`),
    /// which goes before the link's state, which goes before the place.
    /// `None` while online in no channel. Before a room says the channel,
    /// the server's name is the title.
    pub fn of(call: &Server, error: Option<Word>, now_ms: u64) -> Option<CallCapsule> {
        let phase = Phase::of(Some(call));
        let channel = call.room.as_ref().and_then(my_channel);
        let line = if let Some(why) = error {
            CallLine::Problem(why.get().to_owned())
        } else if phase != Phase::Online {
            let word = phase.call_state().unwrap_or_default().get();
            let left = phase.notice(now_ms).and_then(|n| n.retry_left);
            let parts: Vec<&str> = std::iter::once(word).chain(left.as_deref()).collect();
            CallLine::Waiting(strings::spoken(&parts))
        } else {
            channel?;
            CallLine::Place(call.label.clone())
        };
        Some(CallCapsule {
            title: channel.unwrap_or(&call.label).to_owned(),
            line,
        })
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

/// Whether a server needs the user: it retries, or it refused them. The
/// server rail marks it.
pub fn needs_user(server: &Server) -> bool {
    matches!(
        Signal::of(server),
        Signal::Reconnecting | Signal::Refused(_)
    )
}

/// The call the dock and the call bar show, from the first try until 离开,
/// 离开语音 or a refusal: on the server the microphone goes to, whatever
/// server the window shows. Another server this user is on, as one the
/// core reconnects at start, holds no call until 加入 brings it there: the
/// microphone goes only where the user took it. Out of voice the core
/// closes the microphone, so no call shows until this user joins a voice
/// again: 加入语音, or a channel opened.
pub fn call<'a>(servers: &'a [Server], settings: Option<&Settings>) -> Option<&'a Server> {
    let active = settings?.active?;
    servers
        .iter()
        .find(|s| s.key == active)
        .filter(|s| holds_voice(s))
}

/// `server` keeps this user in its voice: from the first try until 离开,
/// 离开语音 or a refusal, also while its room has not come yet or while it
/// retries.
pub fn holds_voice(server: &Server) -> bool {
    server.voice && Phase::of(Some(server)).call_state().is_some()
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

/// What shows above a message: the day, where it is not the day of the
/// row above, and the author's name line, unless the message follows one
/// of the same person on the same day within `GROUP_MS`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub day: Option<String>,
    pub author: bool,
}

/// Where a chat list stands: the chat it shows, its last row, this
/// user's newest message in it, and whether the user reads at its end.
/// It starts at the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Follow {
    chat: Option<(ServerKey, ChannelId)>,
    last: Option<RowKey>,
    mine: Option<i64>,
    at_end: bool,
}

impl Default for Follow {
    fn default() -> Self {
        Follow {
            chat: None,
            last: None,
            mine: None,
            at_end: true,
        }
    }
}

/// Where a chat list goes as its rows change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scroll {
    /// Another chat, or the first rows of one: to its end at once.
    Open,
    /// To the end, as a new row comes.
    Follow,
}

impl Follow {
    /// The list scrolled to `offset` of its `content`, `view` tall.
    pub fn scrolled(&mut self, offset: f32, content: f32, view: f32) {
        self.at_end = content - offset - view <= theme::FOLLOW_END;
    }

    /// The user reads at the end.
    pub fn at_end(&self) -> bool {
        self.at_end
    }

    /// Whether a list scrolled to `offset` is near enough its top to ask
    /// for older messages: `Core::older`.
    pub fn near_top(offset: f32) -> bool {
        offset <= theme::OLDER_EDGE
    }

    /// The rows of `chat`, a server's channel, changed: where the list
    /// goes. Another chat opens at its end. In one chat, a new row at its
    /// end follows only while the user reads at the end; else only a new
    /// message this user, `me`, wrote takes the list there, so nothing
    /// else pulls the user away from what they scrolled back to read. A
    /// page of older rows is never this user's new message.
    pub fn changed(
        &mut self,
        chat: (ServerKey, ChannelId),
        rows: &[ChatRow],
        me: UserId,
    ) -> Option<Scroll> {
        let last = rows.last().map(ChatRow::key);
        let mine = (rows.iter().rev()).find_map(|r| match r {
            ChatRow::Message(_, m) if m.author == me && (m.live || m.seq.is_none()) => Some(m.id),
            _ => None,
        });
        let before = std::mem::replace(
            self,
            Follow {
                chat: Some(chat),
                last,
                mine,
                at_end: self.at_end,
            },
        );
        if before.chat != Some(chat) || before.last.is_none() {
            return last.map(|_| Scroll::Open);
        }
        if before.last == last {
            return None;
        }
        // Below the row that was last: a message this user discarded
        // leaves an older one of theirs last, which is not new. A person's
        // row that was last goes as they do something else, and takes no
        // message with it.
        let at = |key: RowKey| rows.iter().rposition(|r| r.key() == key);
        let new_mine = mine != before.mine
            && match (mine.and_then(|id| at(RowKey::Message(id))), before.last) {
                (Some(m), Some(was)) => match at(was) {
                    Some(b) => m > b,
                    None => matches!(was, RowKey::Presence(_)),
                },
                _ => false,
            };
        (self.at_end || new_mine).then_some(Scroll::Follow)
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

/// `HH:mm:ss` in this device's time zone.
pub fn clock_seconds(at_ms: u64) -> String {
    local(at_ms).map_or_else(String::new, |at| at.strftime("%H:%M:%S").to_string())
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

/// What 在各服务器显示为 says while its servers are closed: how many of
/// them have a name or an avatar of this user's own.
pub fn names_line(servers: &[Server]) -> String {
    let own = |s: &&Server| s.name.is_some() || s.avatar.is_some();
    match servers.iter().filter(own).count() {
        0 => strings::SAME_AS_GLOBAL.get().to_owned(),
        n => strings::names_differ(n),
    }
}

/// What a side's device row shows, on 语音 and in the call's audio
/// settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceControl {
    /// The platform lists no devices: hide this row.
    Hidden,
    /// The user picks 跟随系统 or a listed device.
    Picker {
        /// 输入设备, 输出设备, or 音频设备 where the output carries the
        /// microphone too.
        name: Word,
        /// The device in use; while the one the user chose is gone and
        /// none runs, `DEVICE_MISSING`.
        current: String,
        /// `DEVICE_MISSING` while another device than the one chosen runs.
        note: Option<Word>,
        options: Vec<DeviceOption>,
    },
}

impl DeviceControl {
    /// The row's name; a hidden row has none.
    pub fn name(&self) -> Word {
        match self {
            DeviceControl::Picker { name, .. } => *name,
            DeviceControl::Hidden => Word::default(),
        }
    }

    /// `current` and `note` as one line, where the row has no place for a
    /// note of its own; a hidden row's is empty.
    pub fn line(&self) -> String {
        match self {
            DeviceControl::Picker {
                current,
                note: Some(_),
                ..
            } => strings::device_fallback(current),
            DeviceControl::Picker { current, .. } => current.clone(),
            DeviceControl::Hidden => String::new(),
        }
    }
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
    pub mic_test: MicTestButton,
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

/// 试音 beside the meter: its button, which starts or ends it, and why it
/// cannot start, which the page says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MicTestButton {
    pub label: Word,
    /// A press ends it; else a press starts it.
    pub running: bool,
    /// A press asks `mic_test_confirm` before it starts it
    /// (`Live::press_mic_test`).
    pub ask: bool,
    /// It cannot start, for this reason.
    pub blocked: Option<Word>,
}

impl MicTestButton {
    fn of(test: MicTest) -> Self {
        let off = Self {
            label: strings::MIC_TEST,
            running: false,
            ask: false,
            blocked: None,
        };
        match test {
            MicTest::Off => off,
            MicTest::Ask => Self { ask: true, ..off },
            MicTest::Running => Self {
                label: strings::STOP_MIC_TEST,
                running: true,
                ..off
            },
            MicTest::Blocked(why) => Self {
                blocked: Some(match why {
                    MicTestBlock::InVoice => strings::MIC_TEST_IN_VOICE,
                    MicTestBlock::Loudspeaker => strings::MIC_TEST_HEADPHONES,
                    MicTestBlock::Device => strings::MIC_TEST_NO_DEVICE,
                }),
                ..off
            },
        }
    }
}

/// Asked before 试音 starts where the output may play into the room.
pub fn mic_test_confirm() -> Confirm {
    Confirm {
        destructive: false,
        ..Confirm::plain(
            strings::CONFIRM_MIC_TEST_TITLE.get().into(),
            strings::CONFIRM_MIC_TEST_DESC,
            strings::START_MIC_TEST,
        )
    }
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
/// a short one-line error when the audio device or its microphone failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceStatus {
    pub mic: MicButton,
    pub error: Option<Word>,
}

/// Turns a failed device or a denied microphone into the mic button's
/// state and a short line over the call bar; healthy audio leaves the mic
/// as a normal mute toggle. Without its microphone the speaker still
/// plays. An admin's mute of this user in the call (`silenced`)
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
        mic_test: MicTestButton::of(audio.mic_test),
        error: audio_problem(audio),
        allow_mic: audio.mic_denied,
    }
}

/// Why the user cannot talk: the device's failure first, as nothing plays
/// then, or else a denied microphone, which is why it fails, or else the
/// microphone's own failure.
fn audio_problem(audio: &Audio) -> Option<Word> {
    let plays = audio.active_output.is_some();
    match &audio.error {
        None if audio.mic_denied => Some(strings::MIC_DENIED),
        Some(_) if plays && audio.mic_denied => Some(strings::MIC_DENIED),
        Some(AudioError::Os { .. }) if plays => Some(strings::AUDIO_MIC_FAILED),
        error => (error.as_ref()).map(|e| audio_error_line(e, audio.output_carries_mic)),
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
    let (current, note) = match chosen {
        None => match &system {
            Some(name) => (strings::follow_system_device(name), None),
            None => (strings::FOLLOW_SYSTEM.get().to_owned(), None),
        },
        Some(uid) => match devices.iter().find(|d| d.uid == uid) {
            Some(d) => (device_name(&d.name), None),
            // Only a device the platform confirmed runs is current.
            None => match active {
                Some(running) => (device_name(&running.name), Some(strings::DEVICE_MISSING)),
                None => (strings::DEVICE_MISSING.get().to_owned(), None),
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
        note,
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

/// A message as assistive technology reads it: who, a bot's mark, when,
/// what it answers, what it says, a picture if it has one, and whether it
/// is still on its way or failed.
pub fn spoken_message(m: &Message) -> String {
    let state = match m.delivery {
        Delivery::Sending => Some(strings::SENDING),
        Delivery::Failed => Some(strings::NOT_SENT),
        Delivery::Sent => None,
    };
    let mut name = full_name(&m.name, m.suffix.as_deref(), false);
    if m.bot {
        name = format!("{name} {}", strings::BOT.get());
    }
    let words = message_words(m);
    let quote = Quoted::of(m).and_then(|q| q.spoken());
    let parts = [quote.as_deref(), Some(&words), state.map(|s| s.get())];
    let parts: Vec<&str> = parts.into_iter().flatten().collect();
    strings::said(
        &format!("{name} {}", clock(m.at_ms)),
        &strings::spoken(&parts),
    )
}

/// What comes before a chat's oldest line, which the line above it says:
/// nothing for an empty chat, whose start is in view, also while its
/// history is on its way. A chat of presence rows alone has older
/// messages to ask for too.
pub fn older(chat: &Chat) -> Option<Older> {
    (!chat.messages.is_empty() || !chat.events.is_empty()).then_some(chat.older)
}

/// The seq of a chat's oldest line, which a page of older ones lowers.
pub fn oldest(chat: &Chat) -> Option<u64> {
    let said = chat.messages.iter().filter_map(|m| m.seq);
    said.chain(chat.events.iter().map(|e| e.seq)).min()
}

/// The line above a chat's oldest message.
pub fn older_line(older: Older) -> Word {
    match older {
        Older::More => strings::OLDER_MESSAGES,
        Older::Loading => strings::OLDER_LOADING,
        Older::Start => strings::CHAT_START,
    }
}

/// What a message says in words: its text, then what else it is, so a
/// picture, a file or a sticker alone is never an empty line.
pub fn message_words(m: &Message) -> String {
    let file = m.file.as_ref().map(|f| f.name.as_str());
    let attached = message::kind_word(m.image.is_some(), file, m.sticker.is_some());
    match (attached, m.text.as_str()) {
        (None, text) => text.to_owned(),
        (Some(attached), "") => attached.to_owned(),
        (Some(attached), text) => strings::spoken(&[text, attached]),
    }
}

#[cfg(test)]
mod tests {
    use howl_client::UserId;

    use super::*;
    use crate::fixture::{self, member};
    use crate::language::{Lang, speak_alone};

    fn room(me: u8, members: Vec<Member>) -> Room {
        Room {
            version: howl_client::VERSION,
            me: UserId([me; 32]),
            ..fixture::room(members)
        }
    }

    /// A chat follows a new message while the user reads at its end, or a
    /// message this user wrote; scrolled back, someone else's message
    /// leaves the list where it is. A new conversation opens at its end.
    #[test]
    fn a_chat_follows_only_at_its_end_or_for_this_users_own_message() {
        let me = UserId([1; 32]);
        let lobby = (ServerKey([1; 32]), ChannelId(1));
        let head = Head {
            day: None,
            author: true,
        };
        let said = |ids: &[(i64, u8)]| -> Vec<ChatRow> {
            (ids.iter())
                .map(|&(id, author)| {
                    let m = Message {
                        live: true,
                        ..fixture::message(id, author)
                    };
                    ChatRow::Message(head.clone(), m)
                })
                .collect()
        };
        let mut follow = Follow::default();
        let mut changed = |rows: &[ChatRow]| follow.changed(lobby, rows, me);
        assert_eq!(changed(&[]), None, "nothing to show");
        assert_eq!(changed(&said(&[(1, 2)])), Some(Scroll::Open), "it opens");
        assert_eq!(
            changed(&said(&[(1, 2), (2, 2)])),
            Some(Scroll::Follow),
            "at the end"
        );
        follow.scrolled(0.0, 1000.0, 400.0);
        let mut changed = |rows: &[ChatRow]| follow.changed(lobby, rows, me);
        let theirs = said(&[(1, 2), (2, 2), (3, 2)]);
        assert_eq!(changed(&theirs), None, "scrolled back");
        assert_eq!(changed(&theirs), None, "no change");
        let mine = said(&[(1, 2), (2, 2), (3, 2), (4, 1), (5, 2)]);
        assert_eq!(changed(&mine), Some(Scroll::Follow), "this user's own");
        let older = said(&[(0, 2), (1, 2), (2, 2), (3, 2), (4, 1), (5, 2)]);
        assert_eq!(changed(&older), None, "history before stays");
        // This user discards a failed message: an older one of theirs is
        // their newest now, and it is not new.
        let sent = said(&[(0, 2), (1, 2), (2, 2), (3, 2), (4, 1), (5, 2), (6, 1)]);
        assert_eq!(changed(&sent), Some(Scroll::Follow), "sent again");
        let discarded = said(&[(0, 2), (1, 2), (2, 2), (3, 2), (4, 1), (5, 2)]);
        assert_eq!(changed(&discarded), None, "a discarded message");
        let game = (ServerKey([1; 32]), ChannelId(2));
        assert_eq!(
            follow.changed(game, &said(&[(9, 2)]), me),
            Some(Scroll::Open),
            "another conversation"
        );
        follow.scrolled(1000.0 - 400.0 - theme::FOLLOW_END, 1000.0, 400.0);
        assert_eq!(
            follow.changed(game, &said(&[(9, 2), (10, 2)]), me),
            Some(Scroll::Follow),
            "near the end"
        );
    }

    /// A person's row follows as someone else's message does; one that
    /// leaves the end never pulls back a user who reads history. This
    /// user's own message goes to the end though the person's row that was
    /// last went in the same change.
    #[test]
    fn a_presence_row_follows_only_at_the_end() {
        let me = UserId([1; 32]);
        let lobby = (ServerKey([1; 32]), ChannelId(1));
        let row = |seq| {
            ChatRow::Presence(PresenceRow {
                key: RowKey::Presence(seq),
                day: None,
                seq,
                mark: PresenceMark::Came,
                name: String::new(),
                did: Vec::new(),
                at_ms: 0,
            })
        };
        let said = |id, author| {
            let head = Head {
                day: None,
                author: true,
            };
            let m = Message {
                live: true,
                ..fixture::message(id, author)
            };
            ChatRow::Message(head, m)
        };
        let mut follow = Follow::default();
        let mut changed = |rows: &[ChatRow]| follow.changed(lobby, rows, me);
        assert_eq!(changed(&[said(1, 2)]), Some(Scroll::Open));
        let one = [said(1, 2), row(2)];
        assert_eq!(changed(&one), Some(Scroll::Follow), "a row at the end");
        let next = [said(1, 2), row(3)];
        assert_eq!(changed(&next), Some(Scroll::Follow), "their next event");
        follow.scrolled(0.0, 1000.0, 400.0);
        let mut changed = |rows: &[ChatRow]| follow.changed(lobby, rows, me);
        assert_eq!(changed(&[said(1, 2), row(4)]), None, "while reading back");
        assert_eq!(changed(&[row(0), said(1, 2), row(4)]), None, "a page");
        assert_eq!(
            changed(&[row(0), said(1, 2), row(5), said(6, 1)]),
            Some(Scroll::Follow),
            "this user's own"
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
        // Out of voice there is no voice to mark.
        m.in_voice = false;
        assert_eq!(Mark::of(&m, here), Mark::None);
        assert_eq!(Mark::of(&m, None), Mark::None);
        assert_eq!(
            spoken_member("m1", false, Mark::Silenced),
            "m1，已被管理员禁麦"
        );
    }

    /// This user's mark follows their own mute, as the mic key does, on
    /// the server chosen for the microphone: a drop or a move, while the
    /// voice reaches no server, marks no one muted.
    #[test]
    fn this_users_mark_is_their_own_mute_where_the_microphone_goes() {
        let m = member(1, 1);
        let here = ServerKey([1; 32]);
        let mut settings = Settings {
            muted: false,
            active: Some(here),
            talking_to: None,
            ..fixture::settings()
        };
        let mark = |s: &Settings| Mark::of(&m, Some((s, here)));
        assert_eq!(mark(&settings), Mark::None, "a drop or a move");
        settings.talking_to = Some(here);
        assert_eq!(mark(&settings), Mark::None);
        settings.muted = true;
        assert_eq!(mark(&settings), Mark::MicOff);
        settings.muted = false;
        settings.active = Some(ServerKey([2; 32]));
        assert_eq!(mark(&settings), Mark::MicOff, "it goes to another server");
        assert_eq!(spoken_member("m1", false, Mark::MicOff), "m1，已闭麦");
    }

    /// A bot is heard with its mark after its name, before its state.
    #[test]
    fn a_bot_is_heard_with_its_mark() {
        let bot = Member {
            name: "Dice".into(),
            ..fixture::bot(5, 1)
        };
        assert_eq!(
            spoken_person(&bot, false, Mark::MicOff),
            "Dice，机器人，已闭麦"
        );
        let me = Member {
            admin: true,
            ..member(1, 1)
        };
        assert_eq!(spoken_person(&me, true, Mark::None), "m1（你），管理员");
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
        let mut r = room(9, vec![member(9, 1)]);
        r.members[0].admin = true;
        let list = member_list(&[info(1, "老许"), info(2, "Bob"), info(3, "阿岚")], &r);
        let names: Vec<_> = list.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["阿岚", "Bob", "老许"]);
    }

    /// The tree lists the bots of every channel in one group, in the order
    /// of names, and in no channel nor among those out of voice; the stage
    /// seats the people alone. An admin drags no bot to a channel.
    #[test]
    fn bots_list_apart_from_every_channel_and_take_no_card() {
        let named = |m: Member, name: &str| Member {
            name: name.into(),
            ..m
        };
        let r = room(
            1,
            vec![
                named(fixture::bot(5, 1), "阿骰"),
                named(member(2, 1), "Zed"),
                named(fixture::bot(4, 1), "Echo"),
                named(member(1, 1), "Bob"),
                named(fixture::bot(6, 2), "Away"),
            ],
        );
        assert_eq!(names(bots(&r)), ["阿骰", "Away", "Echo"]);
        assert_eq!(names(people_in(&r, ChannelId(1))), ["Bob", "Zed"]);
        assert_eq!(names(people_in(&r, ChannelId(2))), Vec::<String>::new());
        assert_eq!(names(out_of_voice(&r)), Vec::<String>::new());
        assert_eq!(names(stage(&r)), ["Bob", "Zed"]);
        let mut admin = r;
        admin.members[3].admin = true;
        let s = server(Status::Online, Some(admin));
        assert!(can_drag(&s, UserId([2; 32])));
        assert!(!can_drag(&s, UserId([5; 32])));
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

    fn off(m: Member) -> Member {
        Member {
            in_voice: false,
            ..m
        }
    }

    fn names(people: Vec<Member>) -> Vec<String> {
        people.into_iter().map(|m| m.name).collect()
    }

    /// Someone out of voice leaves every channel's voice for a group of
    /// their own; this user too, as they chose.
    #[test]
    fn people_out_of_voice_list_apart_from_every_channel() {
        let r = room(
            1,
            vec![
                member(1, 1),
                off(member(3, 1)),
                member(4, 2),
                off(member(2, 2)),
            ],
        );
        assert_eq!(names(stage(&r)), ["m1"]);
        assert_eq!(names(people_in(&r, ChannelId(2))), ["m4"]);
        assert_eq!(names(out_of_voice(&r)), ["m2", "m3"]);
        assert!(in_voice(&r));
        let mut out = r.clone();
        out.members[0].in_voice = false;
        assert!(!in_voice(&out));
        assert_eq!(names(stage(&out)), Vec::<String>::new());
        assert_eq!(names(out_of_voice(&out)), ["m1", "m2", "m3"]);
        // Out of voice the stage shows the channel whose chat shows.
        out.viewing = Some(ChannelId(2));
        assert_eq!(stage_channel(&out), Some(ChannelId(2)));
        assert_eq!(names(stage(&out)), ["m4"]);
    }

    /// 暂离 and 请勿打扰 show a dot in their tokens' colors, 在线 none.
    #[test]
    fn the_dot_shows_only_away_and_busy() {
        let with = |availability, note: Option<&str>| Member {
            availability,
            note: note.map(Into::into),
            ..member(2, 1)
        };
        assert_eq!(status_dot(&with(Availability::Online, None)), None);
        assert_eq!(status_dot(&with(Availability::Away, None)), Some(Dot::Away));
        assert_eq!(status_dot(&with(Availability::Busy, None)), Some(Dot::Busy));
        let p = theme::Theme::Light.palette();
        assert_eq!(Dot::Away.color(&p), p.warning);
        assert_eq!(Dot::Busy.color(&p), p.danger);
        assert_eq!(Dot::Online.color(&p), p.accent);
        assert_eq!(Dot::Online.word().get(), "在线");
    }

    fn plays(name: &str, name_zh: Option<&str>) -> Playing {
        Playing {
            name: name.into(),
            name_zh: name_zh.map(Into::into),
            icon: None,
            wide: None,
        }
    }

    /// The text follows the availability, and the game both, on a line of
    /// its own where there is room; a bot says none of it.
    #[test]
    fn the_status_line_says_the_availability_its_text_and_the_game() {
        let ring = Some(plays("ELDEN RING", Some("艾尔登法环")));
        let of = |availability, note: Option<&str>, playing: &Option<Playing>| {
            status_line(&Member {
                availability,
                note: note.map(Into::into),
                playing: playing.clone(),
                ..member(2, 1)
            })
            .unwrap()
        };
        let whole = |a, note, playing| of(a, note, playing).to_string();
        use Availability::{Away, Busy, Online};
        assert_eq!(whole(Online, None, &None), "在线");
        assert_eq!(whole(Busy, Some("开会"), &None), "请勿打扰 · 开会");
        assert_eq!(whole(Online, None, &ring), "在线 · 正在玩 艾尔登法环");
        assert_eq!(whole(Away, None, &ring), "暂离 · 正在玩 艾尔登法环");
        let busy = of(Busy, Some("开会"), &ring);
        assert_eq!(busy.status, "请勿打扰 · 开会");
        assert_eq!(busy.playing.as_deref(), Some("正在玩 艾尔登法环"));
        assert_eq!(busy.to_string(), "请勿打扰 · 开会 · 正在玩 艾尔登法环");
        let bot = Member {
            playing: ring,
            ..fixture::bot(2, 1)
        };
        assert_eq!(status_line(&bot), None);
    }

    /// Chinese shows a game's Chinese name where it has one; English never
    /// does.
    #[test]
    fn a_game_goes_by_its_name_in_the_language_shown() {
        let ring = plays("ELDEN RING", Some("艾尔登法环"));
        let strike = plays("Counter-Strike 2", None);
        assert_eq!(game_name(&ring), "艾尔登法环");
        assert_eq!(game_name(&strike), "Counter-Strike 2");
        let m = Member {
            playing: Some(ring.clone()),
            ..member(2, 1)
        };
        language::speak_alone(Lang::En);
        let (name, line) = (game_name(&ring).to_owned(), status_line(&m).unwrap());
        language::speak_alone(Lang::Zh);
        assert_eq!(name, "ELDEN RING");
        assert_eq!(line.to_string(), "Online · Playing ELDEN RING");
    }

    /// The menu and the page check the user's choice; 请勿打扰 says it
    /// shows no message notifications, and does so.
    #[test]
    fn the_status_choices_check_the_users_one() {
        let busy = Settings {
            availability: Availability::Busy,
            ..fixture::settings()
        };
        let choices = status_choices(Some(&busy));
        let chosen: Vec<_> = (choices.iter().filter(|c| c.chosen))
            .map(|c| c.availability)
            .collect();
        assert_eq!(chosen, [Availability::Busy]);
        let labels = choices.map(|c| c.label);
        assert_eq!(labels, [strings::ONLINE, strings::AWAY, strings::BUSY]);
        assert_eq!(choices[2].detail, Some(strings::BUSY_NOTE));
        assert_eq!(status_word(None, Some(&busy)), strings::BUSY);
        assert_eq!(status_word(None, None), strings::ONLINE);
        // An idle computer shows this user away, whatever they chose.
        let idle = Member {
            availability: Availability::Away,
            ..member(1, 1)
        };
        assert_eq!(status_word(Some(&idle), None), strings::AWAY);
        assert!(!notifies(&busy));
        assert!(notifies(&fixture::settings()));
    }

    /// A message goes to the channel whose chat shows, in voice or out of
    /// it. A server that knows no voice apart from being online takes one
    /// only where it holds this user.
    #[test]
    fn a_message_goes_to_the_channel_whose_chat_shows() {
        let mut r = room(1, vec![member(1, 1)]);
        r.viewing = Some(ChannelId(2));
        assert_eq!(viewed(&r), Some(ChannelId(2)));
        let place = crate::drafts::Place::of(&server(Status::Online, Some(r.clone())));
        assert_eq!(place.map(|p| p.channel), Some(ChannelId(2)));
        assert!(can_post(&r, ChannelId(2)));
        r.members[0].in_voice = false;
        assert!(can_post(&r, ChannelId(2)));
        assert!(!can_post(&r, ChannelId(9)), "no such channel");
        r.presence = false;
        assert!(!can_post(&r, ChannelId(2)));
        assert!(can_post(&r, ChannelId(1)));
        r.going = Some(ChannelId(2));
        assert!(!can_post(&r, ChannelId(2)), "the move has not landed");
        assert!(!can_post(&r, ChannelId(1)), "the server will move them");
    }

    /// 离开语音 shows in voice on a server that knows it, 加入语音 out of it,
    /// 查看消息 in both, and the status only where a server knows it. An admin
    /// moves no one out of voice.
    #[test]
    fn the_voice_keys_follow_this_users_voice() {
        let mut r = room(1, vec![member(1, 1), off(member(2, 1)), member(3, 1)]);
        r.members[0].admin = true;
        let online = server(Status::Online, Some(r.clone()));
        assert!(can_leave_voice(&online));
        assert!(!can_join_voice(&online));
        assert!(move_targets(&online, UserId([2; 32])).is_empty());
        assert_eq!(move_targets(&online, UserId([3; 32])).len(), 1);
        // In voice, another channel's chat shows without a move.
        assert!(can_view_chat(&online, ChannelId(2)));
        assert!(!can_view_chat(&online, ChannelId(1)), "it shows");
        assert!(!can_view_chat(&online, ChannelId(9)), "no such channel");
        let mut out = r.clone();
        out.members[0].in_voice = false;
        let out = server(Status::Online, Some(out));
        assert!(!can_leave_voice(&out));
        assert!(can_join_voice(&out));
        assert!(can_view_chat(&out, ChannelId(2)), "a press joins it");
        assert!(can_view_chat(&out, ChannelId(1)), "out of voice too");
        let mut old = r;
        old.presence = false;
        let old = server(Status::Online, Some(old));
        assert!(!can_leave_voice(&old));
        assert!(!can_view_chat(&old, ChannelId(2)));
        let here = fixture::settings();
        assert!(!shows_status(std::slice::from_ref(&old), Some(&here)));
        assert!(shows_status(&[old.clone(), online], Some(&here)));
        // 请勿打扰 chosen where a server knew it holds back notifications
        // here, so it shows to undo with only older servers left.
        let busy = Settings {
            availability: Availability::Busy,
            ..here
        };
        assert!(shows_status(&[old], Some(&busy)));
        assert!(shows_status(&[], Some(&busy)));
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
        m.bot = true;
        assert_eq!(spoken_message(&m), format!("林 机器人 {at}：报告.pdf"));
        m.bot = false;
        m.reply = Some(howl_client::Quote { seq: 1, said: None });
        assert_eq!(
            spoken_message(&m),
            format!("林 {at}：原消息已撤回，报告.pdf")
        );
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
        let dropped = howl_client::LinkMark::Dropped { at_ms: 0 };
        let pinged = |s: &mut Server, rtt_ms: Option<u16>| {
            let mark = rtt_ms.map_or(dropped, |rtt_ms| howl_client::LinkMark::Pong {
                at_ms: 1,
                rtt_ms,
                due: 0,
                lost: 0,
            });
            s.room.as_mut().unwrap().link = [dropped, mark].into();
        };
        pinged(&mut s, Some(0));
        assert_eq!(Signal::of(&s).label(), "延迟 0 ms");
        pinged(&mut s, Some(32));
        assert_eq!(Signal::of(&s).label(), "延迟 32 ms");
        pinged(&mut s, Some(150));
        assert_eq!(Signal::of(&s), Signal::Good(150));
        pinged(&mut s, None);
        assert_eq!(
            Signal::of(&s),
            Signal::Measuring,
            "back before its first ping"
        );
        // Loss over 5 % since the ping before is poor too, and then the
        // label says the loss; a few datagrams tell no loss. Each case is
        // two pings in a row.
        let heard = |s: &mut Server, rtt_ms: u16, due: u32, lost: u32| {
            let mark = howl_client::LinkMark::Pong {
                at_ms: 1,
                rtt_ms,
                due,
                lost,
            };
            s.room.as_mut().unwrap().link = [mark, mark].into();
        };
        heard(&mut s, 33, 500, 116);
        assert_eq!(Signal::of(&s), Signal::Poor(33, PoorBy::Loss(232)));
        assert_eq!(Signal::of(&s).label(), "丢包 23.2%");
        assert_eq!(Signal::of(&s).spoken(), "丢包 23.2%，较差");
        assert_eq!(Signal::of(&s).grade(), "较差");
        heard(&mut s, 33, 500, 25);
        assert_eq!(Signal::of(&s), Signal::Good(33), "5 % is good");
        assert_eq!(Signal::of(&s).label(), "延迟 33 ms");
        assert_eq!(Signal::of(&s).spoken(), "延迟 33 ms");
        // Over 5 % by a hair is poor, though it rounds to 5.0 %.
        for (due, shown) in [(495, 51), (496, 50)] {
            heard(&mut s, 33, due, 25);
            let poor = Signal::Poor(33, PoorBy::Loss(shown));
            assert_eq!(Signal::of(&s), poor, "25 of {due}");
        }
        heard(&mut s, 33, 4, 2);
        assert_eq!(Signal::of(&s), Signal::Good(33), "2 of 4");
        // Slow and lossy: the latency is the reason.
        heard(&mut s, 200, 500, 116);
        assert_eq!(Signal::of(&s), Signal::Poor(200, PoorBy::Latency));
        assert_eq!(Signal::of(&s).label(), "延迟 200 ms");
        speak_alone(Lang::En);
        let en = [Signal::of(&s).label(), {
            heard(&mut s, 33, 500, 116);
            Signal::of(&s).label()
        }];
        speak_alone(Lang::Zh);
        assert_eq!(en, ["Latency 200 ms", "Loss 23.2%"]);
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
        let poor = Signal::Poor(300, PoorBy::Latency);
        let grades = [Signal::Good(5), poor, Signal::Reconnecting].map(Signal::grade);
        assert_eq!(grades, ["良好", "较差", "正在重连"]);
        let bars = [Signal::Measuring, Signal::Good(5), poor].map(Signal::bars);
        assert_eq!(bars, [3, 3, 2]);
        assert_eq!(Signal::Reconnecting.bars(), 0);
    }

    /// The capsule says the most pressing thing: why this user cannot talk,
    /// then the link, then where the call is.
    #[test]
    fn the_call_capsule_says_what_matters_most() {
        let of = |s: &Server, error| CallCapsule::of(s, error, 2_000).map(|c| (c.title, c.line));
        let mut s = server(Status::Online, Some(room(1, vec![member(1, 1)])));
        let channel = my_channel(s.room.as_ref().unwrap()).unwrap().to_owned();
        let place = CallLine::Place(s.label.clone());
        assert_eq!(of(&s, None), Some((channel.clone(), place)));
        let silenced = CallLine::Problem(strings::SILENCED.get().into());
        let said = Some((channel.clone(), silenced));
        assert_eq!(of(&s, Some(strings::SILENCED)), said);

        s.status = retrying(1, 5_000);
        let waiting = CallLine::Waiting("正在重连，3 s".into());
        assert_eq!(of(&s, None), Some((channel, waiting)));
        assert_eq!(of(&s, Some(strings::SILENCED)), said);

        s.room = None;
        s.status = Status::Connecting { attempt: 0 };
        let connecting = CallLine::Waiting("正在连接".into());
        assert_eq!(of(&s, None), Some((s.label.clone(), connecting)));

        let mut nowhere = room(1, vec![member(1, 1)]);
        nowhere.channels.clear();
        let nowhere = server(Status::Online, Some(nowhere));
        assert_eq!(of(&nowhere, None), None);
    }

    /// With voice blocked, no round trip makes the link good, and the
    /// panel says why. The room stays online, and off the link the signal
    /// says that instead.
    #[test]
    fn a_link_that_takes_no_voice_is_not_good() {
        let mut s = server(Status::Online, Some(room(1, vec![member(1, 1)])));
        let room = s.room.as_mut().unwrap();
        room.voice_blocked = true;
        room.link = [howl_client::LinkMark::Pong {
            at_ms: 1,
            rtt_ms: 20,
            due: 0,
            lost: 0,
        }]
        .into();
        let signal = Signal::of(&s);
        assert_eq!(
            (signal.label(), signal.grade()),
            ("语音不通".into(), "语音不通".into())
        );
        assert_eq!(signal.problem(), Some(strings::VOICE_BLOCKED));
        assert_eq!(Phase::of(Some(&s)), Phase::Online);
        s.status = retrying(1, 500);
        assert_eq!(Signal::of(&s), Signal::Reconnecting);
        s.status = Status::Online;
        s.room.as_mut().unwrap().voice_blocked = false;
        assert_eq!(Signal::of(&s), Signal::Good(20));
        assert_eq!(Signal::of(&s).problem(), None);
    }

    /// One poor ping is no poor link: the grade turns poor at the second
    /// poor ping in a row and good again at the first good one. A ping
    /// after a drop stands alone, as the first does.
    #[test]
    fn the_link_turns_poor_at_two_poor_pings_in_a_row() {
        use howl_client::LinkMark;
        let mut s = server(Status::Online, Some(room(1, vec![member(1, 1)])));
        let pong = |rtt_ms| LinkMark::Pong {
            at_ms: 1,
            rtt_ms,
            due: 0,
            lost: 0,
        };
        let (poor, good, drop) = (pong(200), pong(30), LinkMark::Dropped { at_ms: 1 });
        let cases = [
            (vec![poor], Signal::Good(200), "the first alone"),
            (
                vec![poor, good, poor],
                Signal::Good(200),
                "poor, good, poor",
            ),
            (
                vec![poor, poor],
                Signal::Poor(200, PoorBy::Latency),
                "poor, poor",
            ),
            (vec![poor, poor, good], Signal::Good(30), "poor, poor, good"),
            (
                vec![poor, drop, poor],
                Signal::Good(200),
                "the first after a drop",
            ),
        ];
        for (marks, signal, case) in cases {
            s.room.as_mut().unwrap().link = marks.into();
            assert_eq!(Signal::of(&s), signal, "{case}");
        }
        // Poor by latency, then by loss: the last ping's reason.
        let lossy = LinkMark::Pong {
            at_ms: 1,
            rtt_ms: 33,
            due: 100,
            lost: 6,
        };
        s.room.as_mut().unwrap().link = [poor, lossy].into();
        assert_eq!(Signal::of(&s), Signal::Poor(33, PoorBy::Loss(60)));
        assert_eq!(Signal::of(&s).label(), "丢包 6.0%");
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
        let mine = fixture::message(1, 1);
        assert!(ChatPowers::of(Some(&s)).resends(&mine));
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
        assert!(
            !ChatPowers::of(Some(&s)).resends(&mine),
            "a room shown, but offline"
        );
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

    /// Who came into the call or left it shows in the chat as a presence
    /// line: the strip leaves it out while that chat shows, and keeps it
    /// for a chat of another channel, with the chat closed, or on a
    /// server that writes no presence lines.
    #[test]
    fn the_strip_leaves_comings_and_goings_to_the_chat_that_shows_them() {
        let notice = |kind| Notice {
            id: 3,
            kind,
            user: UserId([2; 32]),
            name: "阿岚".into(),
            suffix: None,
            color: fixture::color(2),
        };
        let here = ChannelId(1);
        for kind in [NoticeKind::Entered, NoticeKind::Left] {
            let mut r = room(1, vec![member(1, 1), member(2, 1)]);
            r.notice = Some(notice(kind));
            let mut s = server(Status::Online, Some(r));
            assert_eq!(notice_lines(&s, false, Some(here)), []);
            assert_eq!(notice_lines(&s, false, Some(ChannelId(2))).len(), 1);
            assert_eq!(notice_lines(&s, false, None).len(), 1);
            s.room.as_mut().unwrap().presence_lines = false;
            assert_eq!(notice_lines(&s, false, Some(here)).len(), 1);
        }
        let mut r = room(1, vec![member(1, 1), member(2, 1)]);
        r.notice = Some(notice(NoticeKind::StoppedSharing));
        let s = server(Status::Online, Some(r));
        assert_eq!(notice_lines(&s, false, Some(here)).len(), 1);
    }

    /// What a drop left unsent shows in the room as last seen too, where
    /// the user is when the hold of the drop ends.
    #[test]
    fn what_a_drop_left_unsent_shows_in_the_room_as_last_seen() {
        let mut r = room(1, vec![member(1, 1)]);
        r.notice = Some(Notice {
            id: 7,
            kind: NoticeKind::NotDone,
            user: UserId([1; 32]),
            name: "Ann".into(),
            suffix: None,
            color: fixture::color(1),
        });
        let mut s = server(retrying(1, 100), Some(r));
        let lines = notice_lines(&s, false, None);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].problem());
        assert_eq!(lines[0].label(), strings::NOT_DONE.get());
        s.status = Status::Off;
        assert_eq!(notice_lines(&s, false, None), []);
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
        let lines = notice_lines(&s, true, None);
        assert_eq!(lines, [NoticeLine::Room(refused), NoticeLine::Copied]);
        assert!(lines[0].problem() && !lines[1].problem());
        assert_eq!(lines[0].label(), strings::DENIED_LAST_ADMIN);
        assert_eq!(lines[1].label(), strings::INVITE_COPIED);
        assert_ne!(lines[0].key(), lines[1].key());

        let stopped = notice(6, NoticeKind::StoppedSharing);
        s.room.as_mut().unwrap().notice = Some(stopped.clone());
        assert_eq!(notice_lines(&s, false, None), [NoticeLine::Room(stopped)]);
        assert_eq!(notice_lines(&s, false, None)[0].label(), "阿岚 已停止共享");

        let moved = notice(7, NoticeKind::Moved(howl_client::ChannelId(2)));
        s.room.as_mut().unwrap().notice = Some(moved.clone());
        let lines = notice_lines(&s, false, None);
        assert_eq!(lines, [NoticeLine::Room(moved)]);
        assert!(!lines[0].problem());
        assert_eq!(lines[0].label(), "阿岚 将你移至此频道");

        let removed = notice(8, NoticeKind::Removed);
        s.room.as_mut().unwrap().notice = Some(removed);
        let lines = notice_lines(&s, false, None);
        assert!(!lines[0].problem());
        assert_eq!(lines[0].label(), "阿岚 被移出了服务器");

        // It names no one, and this user lost nothing.
        let gone = notice(9, NoticeKind::InviteGone);
        s.room.as_mut().unwrap().notice = Some(gone);
        let lines = notice_lines(&s, false, None);
        assert!(!lines[0].problem());
        assert_eq!(lines[0].label(), strings::INVITE_GONE);

        s.room.as_mut().unwrap().notice = None;
        assert_eq!(notice_lines(&s, true, None), [NoticeLine::Copied]);
        assert_eq!(notice_lines(&s, false, None), []);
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
            // As a start dials it, before its room comes.
            let mut new = server(a.status.clone(), None);
            new.key = a.key;
            assert_eq!(call(std::slice::from_ref(&new), Some(a.key)), Some(a.key));
            new.voice = false;
            assert_eq!(call(&[new], Some(a.key)), None, "left its voice before");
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

    /// The head of each message of a chat of messages alone.
    fn heads(messages: &[Message]) -> Vec<Head> {
        let chat = Chat {
            channel: ChannelId(1),
            messages: messages.to_vec(),
            events: Vec::new(),
            older: Default::default(),
        };
        (chat_rows(&chat, &[], &Folds::default()).into_iter())
            .map(|row| match row {
                ChatRow::Message(head, _) => head,
                other => panic!("{other:?}"),
            })
            .collect()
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
    fn a_day_other_than_the_row_above_s_starts_a_name_line_and_a_day_line() {
        let midnight = today_at(0, 0);
        let (before, after) = (midnight - 60_000, midnight + 60_000);
        // Two minutes apart, either side of midnight: a new day, so a new
        // name line.
        let new_day = heads(&[said(1, before), said(1, after)]);
        assert_eq!(new_day[1].day, Some(day(after)));
        assert!(new_day[1].author);
        // A wrong clock puts yesterday after today: named again, so it
        // never reads as today's.
        let skew = heads(&[said(1, before), said(1, after), said(1, before + 30_000)]);
        let days: Vec<_> = skew.iter().map(|h| h.day.clone()).collect();
        assert_eq!(
            days,
            [Some(day(before)), Some(day(after)), Some(day(before))]
        );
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
            playback: howl_client::AudioPlayback::Unknown,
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

    /// A server with a name, an avatar or both of this user's own counts
    /// once.
    #[test]
    fn the_closed_servers_say_how_many_differ() {
        let server = |name: Option<&str>, avatar| Server {
            name: name.map(Into::into),
            avatar,
            ..fixture::server(ServerKey([1; 32]), Status::Online, None)
        };
        let picture = || {
            Some(howl_client::Img {
                hash: howl_client::Hash([1; 32]),
                state: howl_client::ImgState::Loading,
            })
        };
        assert_eq!(names_line(&[server(None, None)]), "与全局相同");
        let servers = [
            server(None, None),
            server(Some("舟"), None),
            server(None, picture()),
            server(Some("舟"), picture()),
        ];
        assert_eq!(names_line(&servers), "3 个不同");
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

        // Desktop: a missing saved device shows the device that runs
        // instead, not the default, with a note that the saved one is gone,
        // while keeping its UID (none selected).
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
                current: "USB 麦".into(),
                note: Some(strings::DEVICE_MISSING),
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
                note: None,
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
        assert_eq!(vs.input.line(), "原设备已断开（当前：USB 麦）");
        assert_eq!(vs.output.line(), "原设备已断开");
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

    /// Where the output carries the microphone too, the one row is
    /// 音频设备 and no microphone is offered apart; elsewhere each side has
    /// its row.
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

    /// 试音 says what a press does, and while it cannot start, why.
    #[test]
    fn the_mic_test_button_says_what_a_press_does_or_why_it_is_off() {
        let button = |mic_test| {
            let audio = Audio {
                mic_test,
                ..Audio::default()
            };
            voice_settings(&audio, None).mic_test
        };
        let start = button(MicTest::Off);
        assert_eq!(
            (start.label, start.running, start.ask, start.blocked),
            (strings::MIC_TEST, false, false, None)
        );
        let ask = button(MicTest::Ask);
        assert_eq!(
            (ask.label, ask.running, ask.ask, ask.blocked),
            (strings::MIC_TEST, false, true, None)
        );
        let stop = button(MicTest::Running);
        assert_eq!((stop.label, stop.running), (strings::STOP_MIC_TEST, true));
        let why = |block| button(MicTest::Blocked(block)).blocked;
        assert_eq!(why(MicTestBlock::InVoice), Some(strings::MIC_TEST_IN_VOICE));
        assert_eq!(
            why(MicTestBlock::Loudspeaker),
            Some(strings::MIC_TEST_HEADPHONES)
        );
        assert_eq!(why(MicTestBlock::Device), Some(strings::MIC_TEST_NO_DEVICE));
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

    /// While the speaker plays, the line is about the microphone alone: a
    /// denial says more than the failure it causes.
    #[test]
    fn a_failed_microphone_is_named_while_the_speaker_plays() {
        let failed = AudioError::Os {
            step: "microphone",
            status: -1,
        };
        let line = |audio: &Audio| voice_status(audio, None, false).error;
        let alone = Audio {
            active_output: Some(dev("spk-1", "内置扬声器", true)),
            error: Some(failed),
            ..Audio::default()
        };
        assert_eq!(line(&alone), Some(strings::AUDIO_MIC_FAILED));
        let missing = Audio {
            error: Some(AudioError::NoDevice(AudioDirection::Input)),
            ..alone.clone()
        };
        assert_eq!(line(&missing), Some(strings::AUDIO_NO_INPUT));
        let refused = Audio {
            mic_denied: true,
            ..alone
        };
        assert_eq!(line(&refused), Some(strings::MIC_DENIED));
        let stopped = Audio {
            active_output: None,
            ..refused
        };
        assert_eq!(line(&stopped), Some(strings::AUDIO_FAILED));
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
        // A bot is no member: the 扩展 page manages it.
        let dice = fixture::bot(5, 1);
        let mut with_bot = s.clone();
        with_bot.room.as_mut().unwrap().members.push(dice.clone());
        assert_eq!(person_menu(&with_bot, dice.id, false, false), []);
        assert!(!has_volume(&with_bot, dice.id), "a bot opens its card");
        assert_eq!(
            person_menu(&with_bot, bob.id, false, false),
            [GrantAdmin, Silence, Kick, Remove, BAN]
        );
        // Non-admin sees volume on others, no admin actions.
        let r_bob = room(2, vec![ann, bob, cy]);
        assert!(!is_admin(&r_bob));
        let s_bob = server(Status::Online, Some(r_bob));
        assert_eq!(person_menu(&s_bob, UserId([1; 32]), true, false), []);
        assert!(has_volume(&s_bob, UserId([1; 32])));
    }

    #[test]
    fn only_a_removal_and_a_ban_ask_first() {
        use PersonAction::{GrantAdmin, Kick, RevokeAdmin, Silence, Unsilence};
        let remove = PersonAction::Remove.confirm("Bob", None, false).unwrap();
        assert_eq!(remove.title, "移出 Bob？");
        // The link they joined with may still be open.
        assert_eq!(
            remove.description.get(),
            "对方仍可凭有效的邀请链接再次加入。如需阻止，请使用封禁。"
        );
        assert_eq!(remove.action, strings::REMOVE_MEMBER);
        // Of two people named 老许, the question names the one chosen.
        let twin = PersonAction::Remove
            .confirm("老许", Some("#0303"), false)
            .unwrap();
        assert_eq!(twin.title, "移出 老许 #0303？");
        assert_eq!(remove.also, None);
        let ban = PersonAction::Ban { ip: false };
        assert!(ban.confirm("Bob", None, false).is_some());
        for action in [GrantAdmin, RevokeAdmin, Silence, Unsilence, Kick] {
            assert_eq!(action.confirm("Bob", None, false), None, "{action:?}");
        }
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

    /// An admin moves anyone else in voice to another channel; no one else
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

    /// A drop moves someone else as the menu does, and this user joins
    /// any channel as a press on it does; never onto their own channel.
    #[test]
    fn a_drop_lands_as_the_menu_and_a_press_do() {
        let (lobby, games, nowhere) = (ChannelId(1), ChannelId(2), ChannelId(9));
        let mut ann = member(1, 1);
        ann.admin = true;
        let bob = member(2, 2);
        let r = room(1, vec![ann.clone(), bob.clone()]);
        let s = server(Status::Online, Some(r.clone()));
        assert_eq!(
            landing(&s, bob.id, lobby),
            Some(Landing::Move(bob.id, lobby))
        );
        assert_eq!(landing(&s, bob.id, games), None, "Bob's own channel");
        assert_eq!(landing(&s, bob.id, nowhere), None, "no such channel");
        assert_eq!(landing(&s, ann.id, games), Some(Landing::Join(games)));
        assert_eq!(landing(&s, ann.id, lobby), None, "this user's own channel");
        let mut out = r.clone();
        out.members[0].in_voice = false;
        let out = server(Status::Online, Some(out));
        assert_eq!(
            landing(&out, ann.id, lobby),
            Some(Landing::Join(lobby)),
            "out of voice, the channel held joins its voice"
        );
        assert!(can_drag(&s, bob.id) && can_drag(&s, ann.id));
        assert!(!can_drag(&s, UserId([9; 32])), "offline");

        // Not an admin: only oneself.
        let s_bob = server(
            Status::Online,
            Some(room(2, vec![ann.clone(), bob.clone()])),
        );
        assert_eq!(landing(&s_bob, ann.id, games), None);
        assert!(!can_drag(&s_bob, ann.id));
        assert_eq!(landing(&s_bob, bob.id, lobby), Some(Landing::Join(lobby)));

        // Retrying: nothing lands.
        let away = server(retrying(1, 500), Some(r));
        assert!(!can_drag(&away, bob.id) && !can_drag(&away, ann.id));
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
                extensions: false,
                stickers: false,
                remove: false,
                disconnect: false,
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
                extensions: true,
                stickers: true,
                remove: true,
                disconnect: true,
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
                extensions: false,
                stickers: false,
                remove: true,
                disconnect: true,
            }
        );
        let mut older = closed_admin.clone();
        older.room.as_mut().unwrap().extensions = false;
        assert!(
            !server_menu(Some(&older)).extensions,
            "a server before extensions"
        );
        older.room.as_mut().unwrap().rights.manage_stickers = false;
        assert!(!server_menu(Some(&older)).stickers, "one before stickers");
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
                extensions: true,
                stickers: false,
                remove: true,
                disconnect: true,
            }
        );
        let off_closed = server(Status::Off, None);
        assert!(!server_menu(Some(&off_closed)).copy_invite);
        assert!(server_menu(Some(&off_closed)).remove);
        assert!(!server_menu(Some(&off_closed)).disconnect, "no link to end");
        let connecting = server(Status::Connecting { attempt: 0 }, None);
        assert!(server_menu(Some(&connecting)).disconnect, "on its way");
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
            closed_admin.room.as_ref().unwrap(),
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

    /// Only an admin sees who is offline. A server up to 0.1.11 lists them
    /// to anyone, and an admin demoted holds the full list still.
    #[test]
    fn only_an_admin_sees_the_members_offline() {
        let info = |id: u8| MemberInfo {
            silenced: false,
            id: UserId([id; 32]),
            name: format!("m{id}"),
            color: fixture::color(id),
            admin: false,
            seen: 10,
        };
        let listed = [info(1), info(2), info(3)];
        let dice = Member {
            bot: true,
            ..member(4, 1)
        };
        let mut r = room(1, vec![member(1, 1), member(2, 1), dice]);
        let shown = |r: &Room| -> Vec<_> {
            let rows = member_list(&listed, r);
            rows.iter().map(|m| (m.id.0[0], m.online)).collect()
        };
        r.members[0].admin = true;
        assert_eq!(shown(&r), [(1, true), (2, true), (3, false)]);
        r.members[0].admin = false;
        assert_eq!(shown(&r), [(1, true), (2, true)], "demoted");
        r.members.push(member(5, 1));
        assert_eq!(shown(&r), [(1, true), (2, true), (5, true)], "a newcomer");
        r.members.retain(|m| m.id != UserId([2; 32]));
        assert_eq!(shown(&r), [(1, true), (5, true)], "one gone offline");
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
        let mut r = room(1, vec![member(1, 1)]);
        r.members[0].admin = true;
        let list = member_list(&[info(1, seen), info(2, seen), info(3, 0)], &r);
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
        me.admin = true;
        let mut xu = member(3, 1);
        xu.name = "老许".into();
        let r = room(1, vec![me, xu]);
        let list = member_list(&[info(1, "林舟"), info(3, "老许"), info(4, "老许")], &r);
        let shown: Vec<_> = list.iter().map(|r| (r.full_name(), r.online)).collect();
        assert_eq!(
            shown,
            [
                ("林舟（你）".to_owned(), true),
                ("老许 #0303".to_owned(), true),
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
