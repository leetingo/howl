//! The room of an online session, or of one that retries: who is there,
//! the server's channels and settings, and the notices of their changes.

use howl_proto::{
    COMMANDS_REV, ChannelInfo, EXTENSIONS_REV, GAME_ART_REV, MAX_CHANNELS, PLAYING_REV,
    PRESENCE_REV, Purpose, RECALL_REV, REDEEMED_REV, RecalledBy, STICKERS_REV, STILL_REV,
    ServerInfo, ServerMsg, Sticker, User, VoiceState, now_ms,
};
use tokio::time::Instant;

use super::admin::Lists;
use super::fx::Fx;
use super::media::Voices;
use super::shares::Lanes;
use super::{NOTICE_LIFETIME, Out, Setting};
use crate::chat::Line;
use crate::view::{
    ChannelId, Color, Delivery, Hash, Names, Notice, NoticeKind, Rights, ServerKey, UserId, Version,
};

pub(super) struct RoomState {
    me: UserId,
    pub(super) version: Version,
    /// The session's wire revision.
    rev: u16,
    pub(super) icon: Option<Hash>,
    /// In the order shown.
    pub(super) channels: Vec<ChannelInfo>,
    pub(super) relay_bitrate: u32,
    pub(super) relay_ceiling: u32,
    pub(super) open: bool,
    /// The server's set, newest last; as an earlier session last heard it
    /// until this one does.
    pub(super) set: Vec<Sticker>,
    /// `ServerInfo::max_file`.
    pub(super) max_file: usize,
    pub(super) members: Vec<Mem>,
    /// How many members are admins, online or not, as the server last
    /// said: 0 until it says.
    admins: u16,
    pub(super) notice: Option<(Notice, Instant)>,
    pub(super) shares: Lanes,
}

pub(super) struct Mem {
    pub(super) user: User,
    pub(super) speaker: u32,
    pub(super) speaking: bool,
}

impl Mem {
    pub(super) fn new(user: User, speaker: u32) -> Self {
        Self {
            user,
            speaker,
            speaking: false,
        }
    }
}

impl RoomState {
    pub(super) fn new(
        me: UserId,
        version: Version,
        rev: u16,
        server: ServerInfo,
        members: Vec<Mem>,
    ) -> Self {
        Self {
            me,
            version,
            rev,
            max_file: server.max_file(),
            icon: server.icon,
            channels: server.channels,
            relay_bitrate: server.relay_bitrate,
            relay_ceiling: server.relay_ceiling,
            open: server.open,
            set: Vec::new(),
            members,
            admins: 0,
            notice: None,
            shares: Lanes::default(),
        }
    }

    pub(super) fn me_id(&self) -> UserId {
        self.me
    }

    /// The session speaks of extensions: an older one never names them,
    /// and cannot carry what asks for them.
    pub(super) fn extensions(&self) -> bool {
        self.rev >= EXTENSIONS_REV
    }

    /// The session speaks of bot commands: an older one never names them.
    pub(super) fn commands(&self) -> bool {
        self.rev >= COMMANDS_REV
    }

    /// The server answers each invite used.
    pub(super) fn redeemed(&self) -> bool {
        self.rev >= REDEEMED_REV
    }

    /// The session speaks of stickers.
    pub(super) fn stickers(&self) -> bool {
        self.rev >= STICKERS_REV
    }

    /// The session speaks of replies and recalls.
    pub(super) fn recalls(&self) -> bool {
        self.rev >= RECALL_REV
    }

    /// As whom this user may recall the message `line`, if they may, as
    /// `Message::may_recall`.
    pub(super) fn may_recall(&self, line: &Line) -> Option<RecalledBy> {
        if !self.recalls() || line.delivery != Delivery::Sent || line.recalled.is_some() {
            return None;
        }
        let me = &self.me().user;
        match line.author == me.id {
            true => Some(RecalledBy::Author),
            false => me.admin.then_some(RecalledBy::Admin),
        }
    }

    /// The session hears the presence lines of each channel's history.
    pub(super) fn presence_lines(&self) -> bool {
        self.rev >= PRESENCE_REV
    }

    /// The server knows of voice apart from being online, and of
    /// availability: a session of wire revision 3 on.
    pub(super) fn presence(&self) -> bool {
        self.rev >= 3
    }

    /// The server knows of the game a user plays.
    pub(super) fn games(&self) -> bool {
        self.rev >= PLAYING_REV
    }

    /// The pictures of the games people here play, each with its use.
    pub(super) fn game_pictures(&self) -> impl Iterator<Item = (Hash, Purpose)> + '_ {
        let games = self.members.iter().filter_map(|m| m.user.playing.as_ref());
        games.flat_map(|g| {
            let icon = g.icon.map(|h| (h, Purpose::GameIcon));
            icon.into_iter()
                .chain(g.wide.map(|h| (h, Purpose::GameWide)))
        })
    }

    /// The server knows of the pictures of that game.
    pub(super) fn game_art(&self) -> bool {
        self.rev >= GAME_ART_REV
    }

    /// The server takes pictures of a share and passes them on.
    pub(super) fn stills(&self) -> bool {
        self.rev >= STILL_REV
    }

    /// Drops the notice once it expired; whether it did.
    pub(super) fn expire(&mut self, now: Instant) -> bool {
        let expired = self.notice.as_ref().is_some_and(|(_, until)| *until <= now);
        if expired {
            self.notice = None;
        }
        expired
    }

    /// Whether anyone showed as speaking, who no longer does.
    pub(super) fn clear_speaking(&mut self) -> bool {
        let mut any = false;
        for m in &mut self.members {
            any |= std::mem::take(&mut m.speaking);
        }
        any
    }

    /// Whether `speaker` is a member here, who now shows as `on`.
    pub(super) fn set_speaking(&mut self, speaker: u32, on: bool) -> bool {
        let m = self.members.iter_mut().find(|m| m.speaker == speaker);
        m.map(|m| m.speaking = on).is_some()
    }

    /// The server holds this user in `channel` now; whether that is a
    /// move.
    pub(super) fn moved_me(&mut self, channel: ChannelId) -> bool {
        if channel == self.here() {
            return false;
        }
        self.me_mut().user.channel = channel;
        self.shares.left_channel();
        self.notice = None;
        true
    }

    /// The server's new channels and settings; its name.
    pub(super) fn server(&mut self, info: ServerInfo) -> Option<String> {
        self.max_file = info.max_file();
        self.icon = info.icon;
        self.channels = info.channels;
        self.relay_bitrate = info.relay_bitrate;
        self.relay_ceiling = info.relay_ceiling;
        self.open = info.open;
        info.name
    }

    /// Applies a change of who is here or of their state, with notice
    /// `id` for one in the call of this user's channel while they are
    /// `in_voice`, as they chose; whether it showed.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_msg(
        &mut self,
        key: ServerKey,
        msg: ServerMsg,
        in_voice: bool,
        lists: &mut Lists,
        voices: &mut Voices,
        id: u64,
        now: Instant,
        fx: &mut Fx,
    ) -> bool {
        let here = self.here();
        // Out of voice, a member is in no call: as if they left it. This
        // user out of it is in none, so no one comes or goes. A bot is in
        // none either: its coming and going is no news to the people there.
        let in_call = |user: &User, channel: ChannelId, state: VoiceState| {
            in_voice && !user.bot && channel == here && !state.off
        };
        let mut noticed = false;
        let mut ended = None;
        match msg {
            ServerMsg::Joined(user) => {
                let speaker = voices.new_speaker(voices.volume(user.id), fx);
                // Who is present decides the suffixes in the chat too.
                fx.chat_changed(key);
                if in_call(&user, user.channel, user.state) {
                    self.notify(NoticeKind::Entered, &user, id, now);
                    noticed = true;
                }
                if let Some(i) = self.members.iter().position(|m| m.user.id == user.id) {
                    ended = Some(self.members.remove(i).speaker);
                }
                lists.joined(key, &user, self.me().user.admin, fx);
                self.members.push(Mem::new(user, speaker));
            }
            ServerMsg::Left(id_left) => {
                fx.chat_changed(key);
                // As the server notes it now too, by its own clock.
                lists.patch(key, id_left, |m| m.seen = now_ms(), fx);
                if let Some(i) = self.members.iter().position(|m| m.user.id == id_left) {
                    let gone = self.members.remove(i);
                    ended = Some(gone.speaker);
                    let gone = gone.user;
                    if in_call(&gone, gone.channel, gone.state) {
                        self.notify(NoticeKind::Left, &gone, id, now);
                        noticed = true;
                    }
                }
            }
            ServerMsg::Moved {
                id: who, channel, ..
            } => {
                let Some(m) = self.member(who) else {
                    return false;
                };
                let (from, user) = (m.user.channel, m.user.clone());
                m.user.channel = channel;
                let (was, is) = (
                    in_call(&user, from, user.state),
                    in_call(&user, channel, user.state),
                );
                noticed = self.notify_call(who, was, is, &user, id, now);
            }
            ServerMsg::State { id: who, state } => {
                if let Some(m) = self.member(who) {
                    let (was, is) = (
                        in_call(&m.user, m.user.channel, m.user.state),
                        in_call(&m.user, m.user.channel, state),
                    );
                    m.user.state = state;
                    let user = m.user.clone();
                    noticed = self.notify_call(who, was, is, &user, id, now);
                }
            }
            ServerMsg::Renamed { id, name } => {
                fx.chat_changed(key);
                if let Some(m) = self.member(id) {
                    m.user.name.clone_from(&name);
                }
                lists.patch(key, id, |m| m.name = name, fx);
            }
            ServerMsg::Admin { id, admin } => {
                // Whose messages this user may recall changes with it.
                if id == self.me().user.id {
                    fx.chat_changed(key);
                }
                if let Some(m) = self.member(id) {
                    m.user.admin = admin;
                }
                lists.patch(key, id, |m| m.admin = admin, fx);
            }
            ServerMsg::Admins(admins) => self.admins = admins,
            ServerMsg::Silenced { id, silenced } => {
                if let Some(m) = self.member(id) {
                    m.user.silenced = silenced;
                }
                lists.patch(key, id, |m| m.silenced = silenced, fx);
            }
            ServerMsg::Removed(id_removed) => {
                // The server ends their session before it says so: the
                // notice of that leaving tells why.
                if let Some((n, _)) = &mut self.notice
                    && (n.kind, n.user) == (NoticeKind::Left, id_removed)
                {
                    n.kind = NoticeKind::Removed;
                    noticed = true;
                }
                lists.removed(key, id_removed, fx);
            }
            ServerMsg::Avatar { id, avatar } => {
                if let Some(m) = self.member(id) {
                    m.user.avatar = avatar;
                }
            }
            ServerMsg::Availability {
                id,
                availability,
                note,
            } => {
                if let Some(m) = self.member(id) {
                    m.user.availability = availability;
                    m.user.note = note;
                }
            }
            ServerMsg::Playing { id, playing } => {
                if let Some(m) = self.member(id) {
                    m.user.playing = playing;
                }
            }
            ServerMsg::Denied(denied) => {
                let me = self.me().user.clone();
                self.notify(NoticeKind::Denied(denied), &me, id, now);
                noticed = true;
            }
            // Routed elsewhere.
            _ => {}
        }
        fx.extend(ended.map(Out::Forget));
        noticed
    }
    pub(super) fn channel(&self, id: ChannelId) -> Option<&ChannelInfo> {
        self.channels.iter().find(|c| c.id == id)
    }

    pub(super) fn me(&self) -> &Mem {
        self.members.iter().find(|m| m.user.id == self.me).unwrap()
    }

    pub(super) fn me_mut(&mut self) -> &mut Mem {
        let me = self.me;
        self.member(me).unwrap()
    }

    pub(super) fn here(&self) -> ChannelId {
        self.me().user.channel
    }

    /// The other people in this user's channel, in its voice or not.
    pub(super) fn others_here(&self) -> Vec<UserId> {
        let here = self.here();
        (self.members.iter().map(|m| &m.user))
            .filter(|u| u.channel == here && u.id != self.me && !u.bot)
            .map(|u| u.id)
            .collect()
    }

    /// What the server's rules let this user ask for now, as it would
    /// check them.
    pub(super) fn rights(&self) -> Rights {
        let admin = self.me().user.admin;
        Rights {
            create_channel: admin && self.channels.len() < MAX_CHANNELS,
            delete_channel: admin && self.channels.len() > 1,
            drop_admin: admin && self.admins > 1,
            send_stickers: self.stickers(),
            manage_stickers: admin && self.stickers(),
        }
    }

    pub(super) fn member(&mut self, id: UserId) -> Option<&mut Mem> {
        self.members.iter_mut().find(|m| m.user.id == id)
    }

    /// Tells this user that the share they watched stopped.
    pub(super) fn stopped_sharing(
        &mut self,
        sharer: UserId,
        name: String,
        color: Color,
        id: u64,
        until: Instant,
    ) {
        let stopped = Notice {
            id,
            kind: NoticeKind::StoppedSharing,
            user: sharer,
            suffix: self.suffix(sharer, &name),
            name,
            color,
        };
        self.notice = Some((stopped, until));
    }

    /// The names of the people present.
    pub(super) fn names(&self) -> Names {
        Names::of(
            self.members
                .iter()
                .map(|m| (m.user.id, m.user.name.as_str())),
        )
    }

    /// Whether the room shows `image` as the setting.
    pub(super) fn shows(&self, setting: Setting, image: Option<Hash>) -> bool {
        match setting {
            Setting::Avatar => self.me().user.avatar == image,
            Setting::ServerIcon => self.icon == image,
            Setting::ChannelIcon(channel) => self.channel(channel).map(|c| c.icon) == Some(image),
            Setting::Sticker(hash) => self.set.iter().any(|s| s.hash == hash),
        }
    }

    /// Tells this user that someone else came into their channel's call,
    /// or left it; whether it did.
    fn notify_call(
        &mut self,
        who: UserId,
        was: bool,
        is: bool,
        user: &User,
        id: u64,
        now: Instant,
    ) -> bool {
        let kind = match (was, is) {
            (false, true) => NoticeKind::Entered,
            (true, false) => NoticeKind::Left,
            _ => return false,
        };
        if who == self.me {
            return false;
        }
        self.notify(kind, user, id, now);
        true
    }

    pub(super) fn notify(&mut self, kind: NoticeKind, user: &User, id: u64, now: Instant) {
        let notice = Notice {
            id,
            kind,
            user: user.id,
            name: user.name.clone(),
            suffix: self.suffix(user.id, &user.name),
            color: user.color,
        };
        self.notice = Some((notice, now + NOTICE_LIFETIME));
    }

    /// The suffix of `id` named `name` among the people present and them,
    /// who may have left just now.
    pub(super) fn suffix(&self, id: UserId, name: &str) -> Option<String> {
        let present = self
            .members
            .iter()
            .map(|m| (m.user.id, m.user.name.as_str()));
        Names::of(present.chain([(id, name)])).suffix(id, name)
    }
}
