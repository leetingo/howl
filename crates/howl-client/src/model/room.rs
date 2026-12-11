//! The room of an online session, or of one that retries: who is there,
//! the server's channels and settings, and the notices of their changes.

use std::time::Duration;

use howl_proto::{ChannelInfo, MAX_CHANNELS, ServerInfo, ServerMsg, User};
use tokio::time::Instant;

use super::admin::Lists;
use super::fx::Fx;
use super::media::Voices;
use super::shares::Lanes;
use super::{NOTICE_LIFETIME, Out, Setting};
use crate::view::{
    ChannelId, Color, Hash, Names, Notice, NoticeKind, Rights, ServerKey, UserId, Version,
};

pub(super) struct RoomState {
    me: UserId,
    pub(super) version: Version,
    pub(super) icon: Option<Hash>,
    /// In the order shown.
    pub(super) channels: Vec<ChannelInfo>,
    pub(super) relay_bitrate: u32,
    pub(super) relay_ceiling: u32,
    pub(super) open: bool,
    pub(super) members: Vec<Mem>,
    /// How many members are admins, online or not, as the server last
    /// said: 0 until it says.
    admins: u16,
    pub(super) notice: Option<(Notice, Instant)>,
    pub(super) latency: Option<Duration>,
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
    pub(super) fn new(me: UserId, version: Version, server: ServerInfo, members: Vec<Mem>) -> Self {
        Self {
            me,
            version,
            icon: server.icon,
            channels: server.channels,
            relay_bitrate: server.relay_bitrate,
            relay_ceiling: server.relay_ceiling,
            open: server.open,
            members,
            admins: 0,
            notice: None,
            latency: None,
            shares: Lanes::default(),
        }
    }

    pub(super) fn me_id(&self) -> UserId {
        self.me
    }

    pub(super) fn set_latency(&mut self, rtt: Duration) {
        self.latency = Some(rtt);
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
        self.notice = None;
        true
    }

    /// The server's new channels and settings; its name.
    pub(super) fn server(&mut self, info: ServerInfo) -> Option<String> {
        self.icon = info.icon;
        self.channels = info.channels;
        self.relay_bitrate = info.relay_bitrate;
        self.relay_ceiling = info.relay_ceiling;
        self.open = info.open;
        info.name
    }

    /// Applies a change of who is here or of their state, with notice
    /// `id` for one in this user's channel; whether it showed.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_msg(
        &mut self,
        key: ServerKey,
        msg: ServerMsg,
        lists: &mut Lists,
        voices: &mut Voices,
        id: u64,
        now: Instant,
        fx: &mut Fx,
    ) -> bool {
        let here = self.here();
        let mut noticed = false;
        let mut ended = None;
        match msg {
            ServerMsg::Joined(user) => {
                let speaker = voices.new_speaker(voices.volume(user.id), fx);
                // Who is present decides the suffixes in the chat too.
                fx.chat_changed(key);
                if user.channel == here {
                    self.notify(NoticeKind::Entered, &user, id, now);
                    noticed = true;
                }
                if let Some(i) = self.members.iter().position(|m| m.user.id == user.id) {
                    ended = Some(self.members.remove(i).speaker);
                }
                lists.joined(key, &user, fx);
                self.members.push(Mem::new(user, speaker));
            }
            ServerMsg::Left(id_left) => {
                fx.chat_changed(key);
                if let Some(i) = self.members.iter().position(|m| m.user.id == id_left) {
                    let gone = self.members.remove(i);
                    ended = Some(gone.speaker);
                    let gone = gone.user;
                    if gone.channel == here {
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
                if channel == here && from != here {
                    self.notify(NoticeKind::Entered, &user, id, now);
                    noticed = true;
                } else if from == here && channel != here {
                    self.notify(NoticeKind::Left, &user, id, now);
                    noticed = true;
                }
            }
            ServerMsg::State { id: who, state } => {
                if let Some(m) = self.member(who) {
                    m.user.state = state;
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

    /// What the server's rules let this user ask for now, as it would
    /// check them.
    pub(super) fn rights(&self) -> Rights {
        let admin = self.me().user.admin;
        Rights {
            create_channel: admin && self.channels.len() < MAX_CHANNELS,
            delete_channel: admin && self.channels.len() > 1,
            drop_admin: admin && self.admins > 1,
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
        }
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
