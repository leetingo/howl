//! The blocks the front end gets, built from the whole state, and what it
//! was last told: only a change is sent.

use std::collections::{HashMap, HashSet};

use howl_proto::{ChatFile, Quote, Sticker, host_of, safe_file_name};

use super::{Entry, MIC, Model, RoomState};
use crate::view::{
    Channel, Chat, Feed, Hash, Img, Member, MemberInfo, Message, MessageFile, MessageImage,
    Playing, Room, Server, ServerKey, Settings, ShownSticker, Talk, Update,
};

/// The blocks as the front end last got them.
#[derive(Default)]
pub(super) struct Shown {
    settings: Option<Settings>,
    servers: Option<Vec<Server>>,
    chats: HashMap<ServerKey, Chat>,
    /// By server, `None` for 我的表情; none is empty.
    stickers: HashMap<Option<ServerKey>, Vec<ShownSticker>>,
    talk: Option<Talk>,
    members: HashMap<ServerKey, Vec<MemberInfo>>,
}

impl Shown {
    /// The next member list of the server goes out even if unchanged.
    pub(super) fn forget_members(&mut self, key: ServerKey) {
        self.members.remove(&key);
    }
}

impl Model {
    /// The blocks whose value changed since the last call. The flags only
    /// say which blocks to build and compare.
    pub fn updates(&mut self) -> Vec<Update> {
        // The recalls go first: the blocks after them hold none of what they
        // took, and may bring messages said since.
        let (mut updates, answers): (Vec<_>, Vec<_>) = (self.fx.take_answers().into_iter())
            .partition(|u| matches!(u, Update::Recalled { .. }));
        let settings = Some(self.settings());
        if settings != self.shown.settings {
            self.shown.settings.clone_from(&settings);
            updates.extend(settings.map(Update::Settings));
        }
        if self.fx.take_servers_changed() {
            let servers = Some(self.servers.iter().map(|e| self.server(e)).collect());
            if servers != self.shown.servers {
                self.shown.servers.clone_from(&servers);
                updates.extend(servers.map(Update::Servers));
            }
        }
        let chats = self.fx.take_chats();
        let members_keys = self.fx.take_members();
        updates.extend(answers);
        for server in members_keys {
            let list = self
                .servers
                .iter()
                .find(|e| e.saved.key == server)
                .and_then(|e| e.lists.list().cloned());
            match list {
                Some(members) if self.shown.members.get(&server) != Some(&members) => {
                    self.shown.members.insert(server, members.clone());
                    updates.push(Update::Members { server, members });
                }
                None => {
                    updates.push(Update::Members {
                        server,
                        members: Vec::new(),
                    });
                }
                Some(_) => {}
            }
        }
        for server in chats {
            let chat = self.chat(server);
            if chat.as_ref() != self.shown.chats.get(&server) {
                match &chat {
                    Some(c) => self.shown.chats.insert(server, c.clone()),
                    None => self.shown.chats.remove(&server),
                };
                updates.push(Update::Chat { server, chat });
            }
        }
        if self.fx.take_stickers_changed() {
            let sets = self.servers.iter().map(|e| Some(e.saved.key)).chain([None]);
            // A server removed has no set any more.
            let sets: HashSet<_> = sets.chain(self.shown.stickers.keys().copied()).collect();
            for server in sets {
                let stickers = self.stickers(server);
                let was = match stickers.is_empty() {
                    true => self.shown.stickers.remove(&server),
                    false => self.shown.stickers.insert(server, stickers.clone()),
                };
                if was.unwrap_or_default() != stickers {
                    updates.push(Update::Stickers { server, stickers });
                }
            }
        }
        updates.extend(self.media.audio_update());
        let talk = self.keys.view();
        if self.shown.talk != Some(talk) {
            self.shown.talk = Some(talk);
            updates.push(Update::Talk(talk));
        }
        updates.extend(self.media.level_update());
        updates
    }

    pub(super) fn settings(&self) -> Settings {
        Settings {
            me: self.me,
            name: self.prefs.name.clone(),
            muted: self.prefs.mic.muted(),
            sound_off: self.prefs.mic.sound_off(),
            active: self.prefs.active,
            talking_to: self.uplink(),
            input_device: self.prefs.input_device.clone(),
            output_device: self.prefs.output_device.clone(),
            denoise: self.prefs.denoise,
            echo_cancel: self.prefs.echo_cancel,
            avatar: self.prefs.avatar.map(|h| self.own_img(h)),
            transmit: self.keys.transmit,
            threshold: self.prefs.threshold,
            keys: self.keys.bindings,
            cues: self.prefs.cues,
            notify: self.prefs.notify,
            availability: self.prefs.availability,
            note: self.prefs.note.clone(),
            share_game: self.prefs.share_game,
            share_quality: self.prefs.share_quality,
            share_fps: self.prefs.share_fps,
            share_bitrate: self.prefs.share_bitrate,
            share_volume: self.prefs.share_volume,
            share_sound: self.prefs.share_sound,
            preview: self.shares.preview,
        }
    }

    pub(super) fn server(&self, e: &Entry) -> Server {
        let status = e.conn.status();
        let talking = self.uplink() == Some(e.saved.key) && self.media.mic_speaking();
        let names = e.room.as_ref().map(RoomState::names).unwrap_or_default();
        let room = e.room.as_ref().map(|r| Room {
            me: r.me_id(),
            version: r.version,
            extensions: r.extensions(),
            presence_lines: r.presence_lines(),
            replies: r.recalls(),
            link: e.health.marks(),
            online_ms: e.conn.session().map(|c| c.since_ms),
            voice_blocked: e.conn.session().is_some_and(|c| c.voice_blocked),
            icon: r.icon.map(|h| self.img(e, h)),
            channels: (r.channels.iter())
                .map(|c| Channel {
                    id: c.id,
                    name: c.name.clone(),
                    icon: c.icon.map(|h| self.img(e, h)),
                    quality: c.quality,
                    unread: e.messages.is_unread(c.id),
                })
                .collect(),
            mentions: e.messages.mentions_view(),
            started: e.started.view(),
            relay_bitrate: r.relay_bitrate,
            relay_ceiling: r.relay_ceiling,
            open: r.open,
            going: e.going(),
            viewing: e.messages.viewing(),
            presence: r.presence(),
            rights: r.rights(),
            members: (r.members.iter())
                .map(|m| Member {
                    id: m.user.id,
                    name: m.user.name.clone(),
                    suffix: names.suffix(m.user.id, &m.user.name),
                    channel: m.user.channel,
                    muted: m.user.state.muted,
                    deafened: m.user.state.deafened,
                    silenced: m.user.silenced,
                    speaking: if m.speaker == MIC {
                        talking
                    } else {
                        m.speaking
                    },
                    sharing: r.shares.sharing(m.user.id),
                    still: r.shares.still(m.user.id),
                    volume: self.voices.volume(m.user.id),
                    admin: m.user.admin,
                    bot: m.user.bot,
                    color: m.user.color,
                    avatar: m.user.avatar.map(|h| self.img(e, h)),
                    in_voice: match m.speaker {
                        MIC => e.saved.voice,
                        _ => !m.user.bot && !m.user.state.off,
                    },
                    availability: m.user.availability,
                    note: m.user.note.clone(),
                    playing: m.user.playing.as_ref().map(|g| Playing {
                        name: g.name.clone(),
                        name_zh: g.name_zh.clone(),
                        icon: g.icon.map(|h| self.img(e, h)),
                        wide: g.wide.map(|h| self.img(e, h)),
                    }),
                })
                .collect(),
            notice: r.notice.as_ref().map(|(n, _)| n.clone()),
            share: self.shares.share_view(e.saved.key),
            shares_known: r.shares.known,
            watch: self.shares.watch_view(e.saved.key, r),
            watching: (r.shares.on_link.watching).map(|(sharer, ready)| Feed { sharer, ready }),
            watchers: r.shares.on_link.watchers.clone(),
            previewing: r.shares.on_link.previewing,
            watch_layers: self.shares.layers_view(e.saved.key, r),
            playback: r.shares.on_link.playback,
            reach: r.shares.on_link.reach,
            share_problem: r.shares.problem.map(|(p, _)| p),
        });
        Server {
            key: e.saved.key,
            addr: e.saved.addr.clone(),
            // A server goes by the host it is dialed at until it names
            // itself, so a new address shows at once.
            label: (e.saved.title.clone())
                .unwrap_or_else(|| host_of(&e.saved.addr).unwrap_or(&e.saved.addr).to_owned()),
            name: e.saved.name.clone(),
            avatar: e.saved.avatar.map(|h| self.own_img(h)),
            color: e.saved.color,
            status,
            voice: e.saved.voice,
            room,
        }
    }

    /// The chat of the channel the user chose to see, else of the one this
    /// user is in, or was in while the link retries.
    pub(super) fn chat(&self, key: ServerKey) -> Option<Chat> {
        let e = self.servers.iter().find(|e| e.saved.key == key)?;
        let room = e.room.as_ref()?;
        let channel = e.viewed()?;
        let lines = e.messages.lines(channel);
        let names = room.names();
        let messages = lines
            .map(|l| Message {
                id: l.id,
                seq: l.seq,
                author: l.author,
                name: l.name.clone(),
                color: l.color,
                suffix: names.suffix(l.author, &l.name),
                at_ms: l.at,
                text: l.text.clone(),
                mentions: l.mentions.clone(),
                mentions_me: l.names(self.me),
                image: l.image.map(|p| MessageImage {
                    thumb: self.img(e, p.thumb),
                    full: self.img(e, p.full),
                    width: p.width,
                    height: p.height,
                }),
                file: l.file.as_ref().map(|f| self.file(e, f)),
                sticker: l.sticker.map(|s| self.sticker(e, s)),
                delivery: l.delivery,
                bot: l.bot,
                command: l.command.clone(),
                reply: l.reply.clone().map(quote),
                recalled: l.recalled,
                may_recall: room.may_recall(l),
                live: l.live,
            })
            .collect();
        let older = e
            .messages
            .older(channel, e.conn.session().map(|c| &c.messages));
        Some(Chat {
            channel,
            messages,
            events: e.messages.events(channel).cloned().collect(),
            older,
        })
    }

    /// The set of stickers of `server`, or 我的表情.
    pub(super) fn stickers(&self, server: Option<ServerKey>) -> Vec<ShownSticker> {
        let Some(key) = server else {
            let mine = self.images.names().mine().into_iter();
            let shown = mine.map(|sticker| ShownSticker {
                sticker,
                state: self.own_img(sticker.hash).state,
            });
            return shown.collect();
        };
        let e = self.servers.iter().find(|e| e.saved.key == key);
        let room = e.and_then(|e| Some((e, e.room.as_ref()?)));
        room.map_or(Vec::new(), |(e, room)| {
            room.set.iter().map(|s| self.sticker(e, *s)).collect()
        })
    }

    /// One of this server's stickers, as far as it got.
    fn sticker(&self, e: &Entry, sticker: Sticker) -> ShownSticker {
        let state = self.img(e, sticker.hash).state;
        ShownSticker { sticker, state }
    }

    /// One of this server's images, as far as it got.
    fn img(&self, e: &Entry, hash: Hash) -> Img {
        let gone = e.conn.session().is_some_and(|c| c.outbox.gone(hash));
        self.images.img(hash, gone)
    }

    /// One of this server's files, as far as it got.
    fn file(&self, e: &Entry, f: &ChatFile) -> MessageFile {
        let gone = e.conn.session().is_some_and(|c| c.outbox.gone(f.hash));
        self.images.file(f, gone, e.asked.asks(f.hash))
    }

    /// One of this user's own, which no server need have.
    fn own_img(&self, hash: Hash) -> Img {
        self.images.own_img(hash)
    }
}

/// `quote` with its file under the name a message shows it by.
fn quote(mut quote: Quote) -> Quote {
    if let Some(name) = quote.said.as_mut().and_then(|s| s.file.as_mut()) {
        *name = safe_file_name(name);
    }
    quote
}

#[cfg(test)]
impl Model {
    /// Fails unless every block is as the front end was last told it, just
    /// after `updates`: what changed one did not mark it in `Fx`.
    pub(super) fn assert_told(&self) {
        let servers: Vec<_> = self.servers.iter().map(|e| self.server(e)).collect();
        assert_eq!(
            self.shown.servers.as_ref(),
            Some(&servers),
            "not told: servers"
        );
        for e in &self.servers {
            let key = e.saved.key;
            let chat = self.chat(key);
            assert_eq!(self.shown.chats.get(&key), chat.as_ref(), "not told: chat");
            if let (Some(told), Some(now)) = (self.shown.members.get(&key), e.lists.list()) {
                assert_eq!(told, now, "not told: members");
            }
        }
        for set in self.servers.iter().map(|e| Some(e.saved.key)).chain([None]) {
            let told = self.shown.stickers.get(&set).cloned().unwrap_or_default();
            assert_eq!(told, self.stickers(set), "not told: stickers");
        }
    }
}
