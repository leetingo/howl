//! The client's state and every rule that changes it. It touches no socket
//! and no device: it takes actions and link events with the time, keeps
//! what must last in the store, and leaves what to do in `out` for the
//! loop that owns the sockets and the media.

use std::collections::HashSet;
use std::time::Duration;

use howl_proto::{
    Availability, ChatFile, ClientMsg, CloseReason, Codecs, Denied, Invoke, MAX_CHAT_CHARS,
    MAX_FILE, MAX_STICKERS, OutOfWindow, Picture, Purpose, ServerInfo, ServerMsg, Sticker, Token,
    User, VoiceId, VoiceQuality, VoiceState, now_ms, valid_name,
};
use tokio::time::Instant;

use howl_audio::Choice;
use howl_audio::trigger::{Bindings, Report};

use crate::cache::Content;
use crate::cache::{Cache, FileDone, FileJob};
use crate::chat;
use crate::prepare::{Made, Shape};
use crate::send::{chat_file, chat_text_within};
use crate::share::{self, PlaneEvent};
use crate::store::{Kept, Mic, NamedBy, Prefs, Saved, Write};
use crate::view::{
    Action, Added, AudioEvent, ChannelId, Draft, Failure, Hash, ImageError, Invite, MAX_DB, MIN_DB,
    MicLevel, NewSticker, NotAdded, NotSent, NoticeKind, Refusal, Sent, ServerKey, ShareProblem,
    ShareSource, Source, Threshold, Unfetched, Update, UserId, Version, Volume,
};

mod admin;
mod conn;
mod drafts;
mod fx;
mod health;
mod images;
mod media;
mod messages;
mod names;
mod outbox;
mod playing;
mod presence;
mod probe;
mod room;
mod shares;
mod show;
mod talk;

use conn::Conn;
use fx::Fx;
use images::{Job, Target};
use presence::Want;
use room::RoomState;

const NOTICE_LIFETIME: Duration = Duration::from_secs(4);
/// The speaker the media reports for this device's microphone. Speakers of
/// other users start at 1.
pub(crate) const MIC: u32 = 0;

/// What the loop must do, in order.
#[derive(Debug, PartialEq)]
pub enum Out {
    /// Starts a link, ending any other one to the same server; `off`
    /// opens the session out of voice, in `channel` when it names one.
    Dial {
        server: ServerKey,
        link: u64,
        addr: String,
        name: String,
        avatar: Option<Hash>,
        invite: Option<Token>,
        off: bool,
        channel: Option<ChannelId>,
        /// The newest recall the lines kept know, as `Saved::recalled`.
        recalled: u64,
    },
    /// Ends the link at once.
    Hang(ServerKey),
    /// Ends the link after it says `ClientMsg::Bye`, as the user ends the
    /// session: the server then ends this user's share for good, and its
    /// watchers stop waiting for it.
    Bye(ServerKey),
    Send(ServerKey, ClientMsg),
    /// The network changed under the link: it must answer now, or it ends
    /// as `LinkEvent::Lost`.
    Check(ServerKey),
    /// Learns the key of the server at `addr`; `Model::probed` takes it.
    Probe {
        request: u64,
        addr: String,
    },
    /// Makes the image into the blobs of this shape, or names a file by its
    /// hash, off the core's thread; `Model::made` takes the result. One
    /// sticker and one of the rest at a time, as each takes the memory of a
    /// whole photo.
    Make {
        job: u64,
        shape: Shape,
        source: Source,
    },
    /// Uploads the cached blob on the server's blob link.
    Put(ServerKey, Hash),
    /// Downloads the blob, which must fit the purpose.
    Get(ServerKey, Hash, Purpose),
    /// Work on the cache's files, done in this order; `Model::on_file`
    /// takes what each write and check found.
    Files(FileJob),
    /// Whether the microphone's packets go to the active server.
    Mic(bool),
    Sound(bool),
    Gain {
        speaker: u32,
        gain: f32,
    },
    /// The speaker's session ended; the media may drop what it holds for it.
    Forget(u32),
    /// The speaker's voice stops here now: the media drops what it holds
    /// to play of it, and keeps its gain.
    Hush(u32),
    /// Whether the microphone's frames go out denoised.
    Denoise(bool),
    /// How loud speech must be for the voice gate to open.
    Threshold(Threshold),
    /// Whether a meter reads the microphone, muted too.
    Meter(bool),
    /// 试音: whether the output plays the microphone as it would go out.
    Loopback(bool),
    /// The voice's Opus bitrate from the next frame on.
    Bitrate(u32),
    /// The audio path the user chose. Emitted only while a call is online
    /// or on its way back, or while a meter reads the microphone.
    Devices(Choice),
    /// No call is online or has just dropped, and no meter reads the
    /// microphone; close the audio duplex device.
    CloseDevice,
    /// Refresh available device lists via `devices(direction)` without opening a Duplex.
    RefreshAudio,
    /// Who decides when the open microphone sends: `None` the voice gate,
    /// `Some(down)` the talk key.
    Talk(Option<bool>),
    /// Starts or ends the hotkeys' listener. One that cannot start goes
    /// to `Model::key_busy`; its reports go to `Model::on_key`.
    Listen(bool),
    Bind(Bindings),
    /// The listener's capture request; `None` ends one.
    Capture(Option<u64>),
    AskKeyAccess,
    /// A command for a server link's share plane.
    Plane(ServerKey, share::ToPlane),
}

#[derive(Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "each comes boxed from the link and is taken at once"
)]
pub enum LinkEvent {
    Welcome {
        /// Everyone online, this user included.
        users: Vec<User>,
        server: ServerInfo,
        /// The server's build, from its hello.
        version: Version,
        /// The session's wire revision: the older of the two ends'.
        rev: u16,
    },
    Msg(ServerMsg),
    Rtt(Duration),
    /// The server's UDP port stopped answering this link, or answers
    /// again. A link starts as not blocked.
    VoiceBlocked(bool),
    Closed(CloseReason),
    /// The server's key was not the one saved.
    KeyChanged,
    /// The server and this build share no wire revision.
    Window(OutOfWindow),
    Lost(Failure),
    Plane(PlaneEvent),
    Blob(BlobEvent),
}

/// What a blob link did with a request.
#[derive(Debug, PartialEq, Eq)]
pub enum BlobEvent {
    Stored(Hash),
    /// The server refused it, the file is gone, or the link failed.
    Unstored(Hash),
    /// The blob's bytes, checked against its hash and its purpose: in
    /// memory, or for a file in a part file of the cache's directory.
    Fetched(Hash, Content),
    Missing(Hash),
    /// The link failed, or the bytes were not the blob asked for.
    Unfetched(Hash),
    /// This device's disk did not take the bytes.
    Unwritten(Hash),
}

/// The answer to `Model::attach`.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    Now(Sent),
    /// Once the job's image or file is made, from `Model::made`.
    Later(u64),
}

/// What a message of this user's holds besides its text: a bot command
/// goes only with text alone.
enum Said {
    /// The command the user picked from the list, if any.
    Text(Option<Invoke>),
    Picture(Picture),
    File(ChatFile),
    Sticker(Sticker),
}

/// The avatar or icon an image message sets on its server, or the sticker
/// it puts in the server's set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setting {
    Avatar,
    ServerIcon,
    ChannelIcon(ChannelId),
    /// The image is this sticker, never `None`.
    Sticker(Hash),
}

impl Setting {
    fn msg(self, image: Option<Hash>) -> ClientMsg {
        match self {
            Self::Avatar => ClientMsg::SetAvatar(image),
            Self::ServerIcon => ClientMsg::SetServerIcon(image),
            Self::ChannelIcon(channel) => ClientMsg::SetChannelIcon {
                channel,
                icon: image,
            },
            Self::Sticker(sticker) => ClientMsg::AddSticker(sticker),
        }
    }
}

/// What one session holds: each domain's part, new at each login.
struct Session {
    link: u64,
    /// The tries this link came up on, which go on if it drops soon.
    tries: conn::Tries,
    /// When it came up.
    since: Instant,
    /// `since` by this device's clock, for the front end.
    since_ms: u64,
    /// The server's UDP port does not answer this link.
    voice_blocked: bool,
    presence: presence::Sent,
    messages: messages::Sent,
    pending: admin::Pending,
    shares: shares::Sent,
    outbox: outbox::Outbox,
}

struct Entry {
    saved: Saved,
    conn: Conn,
    room: Option<RoomState>,
    /// The channel the user chose, sent again after each reconnect.
    want: Want,
    messages: messages::Messages,
    drafts: drafts::Drafts,
    lists: admin::Lists,
    asked: images::Asked,
    shelf: playing::Shelf,
    /// What the user asks of the server in the hold of a drop, after what
    /// the drop left unanswered: set as an online link drops, done once the
    /// next session starts in the hold.
    later: Option<Later>,
    /// Until when the devices stay open for the call this link dropped,
    /// while it comes back. Read only while the link is down.
    device_until: Option<Instant>,
    started: shares::Starts,
    /// The link since it last came up from off.
    health: health::Health,
}

/// The hold of a drop, `conn::ASKED_HOLD` from the drop: until when what
/// the user asks of the server waits for the next session.
struct Later {
    until: Instant,
    asked: Vec<Action>,
}

pub struct Model {
    me: UserId,
    lines: messages::LineIds,
    /// The user's settings. `transmit` and `keys` live in `keys`, and
    /// `active` is only the user's choice: while it is not online the mic
    /// goes nowhere, never to another server, so no one hears the user
    /// who was not chosen.
    prefs: Prefs,
    images: images::Images,
    media: media::Media,
    voices: media::Voices,
    keys: talk::Keys,
    servers: Vec<Entry>,
    links: conn::LinkIds,
    next_notice: u64,
    fx: Fx,
    probes: probe::Probes,
    shares: shares::Shares,
    shown: show::Shown,
    /// No input reached the device for a while: `Action::SetIdle`.
    idle: bool,
    /// The game this user's servers must show: always `None` while
    /// `Prefs::share_game` is off.
    playing: playing::Running,
}

impl Model {
    /// The state as it was kept, connecting again each server that was
    /// connected, and the images this device has.
    pub fn new(me: UserId, kept: Kept, cache: Cache) -> Self {
        let mut servers: Vec<_> = (kept.servers.into_iter()).map(Entry::new).collect();
        for (server, channel, line) in kept.lines {
            if let Some(e) = servers.iter_mut().find(|e| e.saved.key == server) {
                e.messages.keep_line(channel, line);
            }
        }
        for (server, channel, event) in kept.events {
            if let Some(e) = servers.iter_mut().find(|e| e.saved.key == server) {
                e.messages.keep_event(channel, event);
            }
        }
        for (server, channel, seq) in kept.reads {
            if let Some(e) = servers.iter_mut().find(|e| e.saved.key == server) {
                e.messages.keep_read(channel, seq);
            }
        }
        let mut fx = Fx::new();
        if !kept.drafts.is_empty() {
            fx.answer(Update::Drafts(kept.drafts.clone()));
        }
        for (server, channel, draft) in kept.drafts {
            if let Some(e) = entry(&mut servers, server) {
                e.drafts.keep(channel, draft);
            }
        }
        let mut prefs = kept.prefs;
        prefs.active = (prefs.active).filter(|a| servers.iter().any(|e| e.saved.key == *a));
        let media = media::Media::new(&prefs, &mut fx);
        let images = images::Images::new(cache, kept.named, &mut fx);
        let mut model = Self {
            me,
            lines: messages::LineIds::new(kept.next_line),
            images,
            media,
            voices: media::Voices::new(kept.volumes),
            keys: talk::Keys::new(prefs.transmit, prefs.keys),
            servers,
            links: conn::LinkIds::default(),
            next_notice: 0,
            fx,
            probes: probe::Probes::default(),
            shares: shares::Shares::new(),
            shown: show::Shown::default(),
            idle: false,
            playing: playing::Running::default(),
            prefs,
        };
        model.dial_each(|e| e.saved.connect.then(conn::Tries::default));
        model.drop_nameless();
        model.evict();
        model.reconcile();
        model
    }

    pub fn act(&mut self, action: Action) {
        let server = asks(&action).and_then(|key| entry(&mut self.servers, key));
        if let Some(later) = server.and_then(|e| e.later.as_mut()) {
            later.asked.push(action);
            return;
        }
        match action {
            Action::AddServer {
                key,
                addr,
                invite,
                channel,
            } => {
                if let Some(e) = entry(&mut self.servers, key) {
                    e.saved.addr = addr;
                    e.saved.invite = invite.or(e.saved.invite);
                    let named = channel.is_some();
                    let want = channel.map_or(Want::First, Want::Named);
                    (e.want).choose(want, key, e.room.as_ref(), &mut self.shares);
                    // A link to a channel shows it, in voice or out of it.
                    if let Some(room) = e.room.as_ref().filter(|_| named) {
                        let to = e.want.among(&room.channels);
                        e.messages.view(None, to, Some(room));
                        self.fx.chat_changed(key);
                    }
                    // A session already in uses the invite at once, so an
                    // admin invite makes the member an admin and the voice
                    // goes on. A link that died unnoticed loses the
                    // `Redeem`, so the token stays until the answer or the
                    // next login. A server before `REDEEMED_REV` answers
                    // only a promotion.
                    if let Some(token) = invite.filter(|_| e.conn.session().is_some()) {
                        self.fx.send(key, ClientMsg::Redeem(token));
                    }
                } else {
                    let saved = Saved {
                        invite,
                        ..Saved::new(key, addr)
                    };
                    let mut entry = Entry::new(saved);
                    entry.want = channel.map_or(Want::First, Want::Named);
                    self.servers.push(entry);
                }
                self.save_server(key);
                self.fx.server_changed();
            }
            Action::AddAddress {
                addr,
                channel,
                name,
                request,
            } => (self.probes).add(request, &addr, channel, name, &mut self.fx),
            Action::TrustAgain {
                server,
                name,
                request,
            } => {
                let addr = entry(&mut self.servers, server).map(|e| e.saved.addr.clone());
                let known = addr.is_some();
                (self.probes).trust_again(request, server, addr, name, &mut self.fx);
                if !known {
                    return;
                }
            }
            Action::RemoveServer(key) => {
                if self.forget(key) {
                    self.fx.write(Write::RemoveServer(key));
                }
            }
            Action::Connect(key) => {
                if entry(&mut self.servers, key).is_none() {
                    return;
                }
                self.dial_each(|e| e.connect().filter(|_| e.saved.key == key));
            }
            Action::Disconnect(key) => {
                if let Some(e) = entry(&mut self.servers, key) {
                    e.hang(&mut self.shares, &mut self.fx);
                }
            }
            Action::SetActive(key) => {
                if entry(&mut self.servers, key).is_some() && self.prefs.active != Some(key) {
                    self.prefs.active = Some(key);
                    self.save_settings();
                }
            }
            Action::Join { server, channel } => self.join(server, channel, false),
            Action::JoinVoice { server, channel } => self.join(server, channel, true),
            Action::LeaveVoice(server) => {
                let Some(e) = entry(&mut self.servers, server) else {
                    return;
                };
                if !e.room.as_ref().is_some_and(RoomState::presence) || !e.saved.voice {
                    return;
                }
                e.saved.voice = false;
                self.fx.write(Write::Server(e.saved.clone()));
                // The server ends them too: out of voice, no one sees or
                // shows a share.
                self.shares.end(server);
                // Its voice stops here at once, not at the server's echo,
                // which may wait behind other requests: `speaker` takes no
                // more of it, and what the media holds of it goes.
                if let Some(room) = e.room.as_mut() {
                    let speakers = room.members.iter().map(|m| m.speaker);
                    (self.fx).extend(speakers.filter(|s| *s != MIC).map(Out::Hush));
                    room.clear_speaking();
                }
                self.fx.server_changed();
            }
            Action::SetAvailability(availability) => {
                self.set_pref(|p| &mut p.availability, availability);
            }
            Action::SetNote(note) => {
                if note.as_deref().is_none_or(valid_name) {
                    self.set_pref(|p| &mut p.note, note);
                }
            }
            Action::SetIdle(idle) => self.idle = idle,
            Action::SetShareGame(on) => {
                // Shared again, the device looks anew: what it ran before
                // may have ended meanwhile.
                if !on {
                    self.playing.set(None, &mut self.images, &mut self.fx);
                }
                self.set_pref(|p| &mut p.share_game, on);
            }
            Action::SetPlaying(playing) => {
                let playing = playing.filter(|_| self.prefs.share_game);
                self.playing.set(playing, &mut self.images, &mut self.fx);
            }
            Action::SetMuted(on) => self.set_mic(match (on, self.prefs.mic) {
                (false, _) => Mic::On,
                (true, Mic::On) => Mic::Muted,
                (true, kept) => kept,
            }),
            Action::SetSoundOff(on) => self.set_mic(match (on, self.prefs.mic) {
                (true, Mic::SoundOff { was_muted }) => Mic::SoundOff { was_muted },
                (true, mic) => Mic::SoundOff {
                    was_muted: mic.muted(),
                },
                (false, Mic::SoundOff { was_muted: true }) => Mic::Muted,
                (false, Mic::SoundOff { was_muted: false }) => Mic::On,
                (false, kept) => kept,
            }),
            Action::Discard(id) => {
                let Some(e) = self.servers.iter_mut().find(|e| e.messages.holds(id)) else {
                    return;
                };
                let (key, names) = (e.saved.key, self.images.names_mut());
                e.messages.discard(key, id, names, &mut self.fx);
                self.let_go(Some(key));
            }
            Action::Recall(id) => {
                let Some(e) = self.servers.iter().find(|e| e.messages.holds(id)) else {
                    return;
                };
                let line = e.messages.chats().find(id);
                if let (Some(room), Some(_), Some((channel, line))) =
                    (&e.room, e.conn.session(), line)
                    && let (Some(seq), Some(_)) = (line.seq, room.may_recall(line))
                {
                    let recall = ClientMsg::Recall { channel, seq };
                    self.fx.send(e.saved.key, recall);
                }
            }
            Action::SetVolume { user, volume } => {
                let volume = Volume {
                    db: volume.db.clamp(MIN_DB, MAX_DB),
                    ..volume
                };
                self.voices.set(user, volume, &mut self.fx);
                for room in self.servers.iter().filter_map(|e| e.room.as_ref()) {
                    if let Some(m) = room.members.iter().find(|m| m.user.id == user) {
                        let (speaker, gain) = (m.speaker, volume.gain());
                        self.fx.out(Out::Gain { speaker, gain });
                    }
                }
                self.fx.server_changed();
            }
            Action::SetShareVolume(volume) => {
                let volume = Volume {
                    db: volume.db.clamp(MIN_DB, MAX_DB),
                    ..volume
                };
                if self.set_pref(|p| &mut p.share_volume, volume) {
                    let gain = volume.gain();
                    let sounds =
                        (self.servers.iter()).filter_map(|e| e.room.as_ref()?.shares.on_link.sound);
                    self.fx
                        .extend(sounds.map(|speaker| Out::Gain { speaker, gain }));
                }
            }
            Action::SetShareSound(on) => {
                self.set_pref(|p| &mut p.share_sound, on);
            }
            Action::Preview(on) => self.shares.set_preview(on),
            Action::SetName(name) => {
                self.prefs.name = name;
                self.save_settings();
            }
            Action::SetServerName { server, name } => {
                let Some(e) = entry(&mut self.servers, server) else {
                    return;
                };
                e.saved.name = name;
                self.save_server(server);
                self.fx.server_changed();
            }
            Action::JoinName { server, name } => {
                let own =
                    (self.servers.iter()).any(|e| e.saved.key == server && e.saved.name.is_some());
                if own {
                    let name = (name != self.prefs.name).then_some(name);
                    self.act(Action::SetServerName { server, name });
                } else if name != self.prefs.name {
                    self.act(Action::SetName(name));
                }
            }
            Action::Share {
                server,
                channel,
                source,
            } => {
                let Some(e) = self.servers.iter_mut().find(|e| e.saved.key == server) else {
                    return;
                };
                // A pick that comes after the user left the call, or the
                // channel shared to, shares nothing. A move on its way
                // counts as there, as a login goes back to its channel:
                // the share waits until the server holds them there.
                let here = e.room.as_ref().map(RoomState::here);
                if e.going().or(here) != Some(channel) || !e.saved.voice {
                    return;
                }
                (self.shares).start(server, channel, source, e.room.as_mut());
                self.fx.server_changed();
            }
            Action::StopShare(server) => {
                let Some(e) = self.servers.iter_mut().find(|e| e.saved.key == server) else {
                    return;
                };
                self.shares.stop(server, e.room.as_mut());
                self.fx.server_changed();
            }
            Action::Watch { server, share } => {
                let Some(e) = self.servers.iter_mut().find(|e| e.saved.key == server) else {
                    return;
                };
                // Out of voice no share is watched.
                if share.is_some() && !e.saved.voice {
                    return;
                }
                // A share that ended as the user asked is not watched.
                if self.shares.watch(server, share, e.room.as_mut()).is_none() {
                    return;
                }
                self.fx.server_changed();
            }
            Action::SetAvatar { server, image } => match image {
                Some(image) => {
                    let (job, image) = (Job::Set(Target::Avatar(server)), Source::Bytes(image));
                    (self.images).make(job, image, &mut self.fx);
                }
                None => {
                    self.images.cancel(Target::Avatar(server));
                    self.set_avatar(server, None);
                }
            },
            Action::OpenImage { server, image } => {
                let Some(e) = entry(&mut self.servers, server) else {
                    return;
                };
                e.asked.open(image);
                // The user asks again for one the server had not.
                if let Some(c) = e.conn.session_mut() {
                    c.outbox.renew([image]);
                }
                self.fx.chat_changed(server);
            }
            Action::OpenStickers(server) => {
                let Some(e) = entry(&mut self.servers, server) else {
                    return;
                };
                if let Some(room) = &e.room {
                    e.asked.open_stickers();
                    if let Some(c) = e.conn.session_mut() {
                        c.outbox.renew(room.set.iter().map(|s| s.hash));
                    }
                }
                // Copies found at the start are checked now.
                for sticker in self.images.names().mine() {
                    self.images.touch(sticker.hash, &mut self.fx);
                }
                self.fx.stickers_changed();
            }
            Action::RemoveSticker(sticker) => {
                self.images.names_mut().lose_mine(sticker, &mut self.fx);
                self.fx.stickers_changed();
                self.let_go(None);
            }
            Action::Older(server) => {
                let Some(e) = entry(&mut self.servers, server) else {
                    return;
                };
                let Some(channel) = e.room.is_some().then(|| e.viewed()).flatten() else {
                    return;
                };
                let Some(c) = e.conn.session_mut() else {
                    return;
                };
                if !(e.messages).page(server, channel, &mut c.messages, &mut self.fx) {
                    return;
                }
            }
            Action::ViewChat { server, channel } => {
                let Some(e) = entry(&mut self.servers, server) else {
                    return;
                };
                let going = e.going();
                e.messages.view(channel, going, e.room.as_ref());
                // The room carries `viewing`: the apps decide by it what
                // a page shows and where a message goes.
                self.fx.chat_changed(server);
                self.fx.server_changed();
            }
            Action::ReadStart { server, share } => {
                let Some(e) = entry(&mut self.servers, server) else {
                    return;
                };
                if e.started.read(share) {
                    self.fx.server_changed();
                }
            }
            Action::Read {
                server,
                channel,
                seq,
            } => {
                let Some(e) = entry(&mut self.servers, server) else {
                    return;
                };
                (e.messages).mark_read((server, self.me), channel, seq, &mut self.fx);
            }
            Action::FetchFile { server, file } => {
                let Some(e) = entry(&mut self.servers, server) else {
                    return;
                };
                if e.room.is_none() {
                    let got = Err(Unfetched::Failed);
                    return self.fx.answer(Update::Fetched { server, file, got });
                }
                e.asked.ask(file);
                if let Some(c) = e.conn.session_mut() {
                    c.outbox.renew([file]);
                }
                self.fx.chat_changed(server);
                // A copy found at the start is checked now, online or not.
                self.images.touch(file, &mut self.fx);
            }
            Action::NetworkChanged => {
                self.dial_each(Entry::redial);
                let online = self.servers.iter().filter(|e| e.conn.session().is_some());
                self.fx.extend(online.map(|e| Out::Check(e.saved.key)));
            }
            Action::Background(background) => {
                if background {
                    self.media.background();
                    self.save_drafts();
                }
                self.shares.set_background(background);
            }
            Action::SetInputDevice(uid) => {
                let uid = uid.filter(|u| !u.is_empty());
                self.set_pref(|p| &mut p.input_device, uid);
                self.media.retry_failed_open();
            }
            Action::SetOutputDevice(uid) => {
                let uid = uid.filter(|u| !u.is_empty());
                let frees = self.media.frees(uid.as_deref());
                if self.prefs.output_device != uid || (frees && self.prefs.input_device.is_some()) {
                    if frees {
                        self.prefs.input_device = None;
                    }
                    self.prefs.output_device = uid;
                    self.save_settings();
                }
                self.media.retry_failed_open();
            }
            Action::SetDenoise(on) => {
                self.set_pref(|p| &mut p.denoise, on);
            }
            Action::SetEchoCancel(on) => {
                self.set_pref(|p| &mut p.echo_cancel, on);
            }
            Action::SetThreshold(threshold) => {
                self.set_pref(|p| &mut p.threshold, threshold.clamped());
            }
            Action::Meter(on) => self.media.meter(on),
            Action::MicTest(on) => self.media.mic_test(on),
            Action::SetCues(on) => {
                self.set_pref(|p| &mut p.cues, on);
            }
            Action::SetNotify(on) => {
                self.set_pref(|p| &mut p.notify, on);
            }
            Action::ShareQuality(quality) => {
                self.set_pref(|p| &mut p.share_quality, quality);
            }
            Action::ShareFps(fps) => {
                self.set_pref(|p| &mut p.share_fps, fps);
            }
            Action::ShareBitrate(bitrate) => {
                self.set_pref(|p| &mut p.share_bitrate, bitrate);
            }
            Action::WatchLayer { server, layer } => {
                let Some(e) = entry(&mut self.servers, server) else {
                    return;
                };
                if self.shares.watch_layer(server, layer, e.room.as_ref()) {
                    self.fx.server_changed();
                }
            }
            Action::Transport { server, transport } => {
                if entry(&mut self.servers, server).is_some() {
                    self.fx
                        .out(Out::Plane(server, share::ToPlane::Transport(transport)));
                }
            }
            Action::ShowWatch(on) => self.shares.set_picture(on),
            Action::ShowStats(on) => self.shares.set_show_stats(on),
            Action::RefreshAudio => {
                self.fx.out(Out::RefreshAudio);
            }
            Action::SetTransmit(transmit) => {
                if self.keys.set_transmit(transmit) {
                    self.save_settings();
                }
            }
            Action::SetKey(hotkey, key) => {
                if self.keys.set_key(hotkey, key) {
                    self.save_settings();
                }
            }
            Action::CaptureKey(hotkey) => self.keys.capture(hotkey),
            Action::RequestKeyAccess => self.fx.extend(self.keys.ask()),
            Action::Talk(down) => self.keys.button(down),
            Action::CreateInvite {
                server,
                days,
                admin,
                request,
            } => {
                let e = self.servers.iter_mut().find(|e| e.saved.key == server);
                if let Some(c) = e.and_then(|e| e.conn.session_mut()) {
                    (c.pending).invite(server, days, admin, request, &mut self.fx);
                }
            }
            Action::ListMembers(server) => self.list_request(server, ClientMsg::Members, true),
            Action::ListBans(server) => self.list_request(server, ClientMsg::Bans, false),
            Action::ListInvites(server) => self.list_request(server, ClientMsg::Invites, false),
            Action::ListExtensions(server) => {
                let Some(e) = entry(&mut self.servers, server) else {
                    return;
                };
                e.lists.ask(&ClientMsg::Extensions);
                if e.room.as_ref().is_some_and(RoomState::extensions) {
                    self.send(server, ClientMsg::Extensions);
                }
            }
            Action::CreateExtensionLink { server, request } => {
                let e = self.servers.iter_mut().find(|e| e.saved.key == server);
                let e = e.filter(|e| e.room.as_ref().is_some_and(RoomState::extensions));
                if let Some(c) = e.and_then(|e| e.conn.session_mut()) {
                    c.pending.extension_link(server, request, &mut self.fx);
                }
            }
            Action::RevokeInvite { server, token } => self.send(server, ClientMsg::Revoke(token)),
            Action::Admin { server, change } => {
                let Some(e) = self.servers.iter().find(|e| e.saved.key == server) else {
                    return;
                };
                let online = e.conn.session().is_some();
                match admin::change(change, e.room.as_ref()) {
                    admin::Change::Send(msg) => self.send(server, msg),
                    admin::Change::Icon(channel, image) => {
                        let target = match channel {
                            None => Target::ServerIcon(server),
                            Some(channel) => Target::ChannelIcon(server, channel),
                        };
                        self.set_icon(target, image, online);
                        return self.reconcile();
                    }
                    admin::Change::Drop => return,
                }
            }
        }
        self.reconcile();
    }

    /// What the handshake of an `AddAddress` or a `TrustAgain` found: the
    /// server is saved under the key it proved it holds, in the place of
    /// the one trusted again, and joined. A failed one changes no server.
    pub fn probed(&mut self, request: u64, found: Result<ServerKey, Failure>) {
        let Some(probe::Probe {
            addr,
            channel,
            name,
            replaces,
            ..
        }) = self.probes.take(request)
        else {
            return;
        };
        if let Ok(key) = found {
            if let Some(old) = replaces.filter(|old| *old != key) {
                self.replace(old, key, &addr);
            }
            if let Some(name) = name {
                self.act(Action::JoinName { server: key, name });
            }
            let invite = None;
            let add = Action::AddServer {
                key,
                addr,
                invite,
                channel,
            };
            for action in [add, Action::Connect(key), Action::SetActive(key)] {
                self.act(action);
            }
        }
        let server = found;
        self.fx.answer(Update::Added { request, server });
    }

    /// A report from the hotkeys' listener. The mute and deafen keys
    /// toggle what the call bar's buttons toggle, by the same actions.
    pub fn on_key(&mut self, report: Report) {
        match self.keys.report(report) {
            talk::Heard::Nothing => {}
            talk::Heard::Bound => self.save_settings(),
            talk::Heard::Mute => return self.act(Action::SetMuted(!self.prefs.mic.muted())),
            talk::Heard::Deafen => {
                return self.act(Action::SetSoundOff(!self.prefs.mic.sound_off()));
            }
        }
        self.reconcile();
    }

    /// The hotkeys' listener could not start.
    pub fn key_busy(&mut self) {
        self.keys.busy();
    }

    /// What the media says of its device for good: set before the first
    /// update.
    pub fn set_output_carries_mic(&mut self, on: bool) {
        self.media.set_output_carries_mic(on);
    }

    /// Output UIDs on this backend that route only with the system's own
    /// microphone, so picking one clears any chosen input.
    pub fn set_outputs_without_input(&mut self, uids: &'static [&'static str]) {
        self.media.set_outputs_without_input(uids);
    }

    /// Applies an event reported by the audio device.
    pub fn on_audio(&mut self, event: AudioEvent) {
        if self.media.on_audio(event, &mut self.fx) {
            for room in self.servers.iter_mut().filter_map(|e| e.room.as_mut()) {
                if room.clear_speaking() {
                    self.fx.server_changed();
                }
            }
        }
    }

    /// Sends `msg` while the server is online; else it goes nowhere.
    fn send(&mut self, key: ServerKey, msg: ClientMsg) {
        let online = self.servers.iter().find(|e| e.saved.key == key);
        if online.is_some_and(|e| e.conn.session().is_some()) {
            self.fx.send(key, msg);
        }
    }

    pub fn on_link(&mut self, key: ServerKey, link: u64, event: LinkEvent, now: Instant) {
        let Some(e) = entry(&mut self.servers, key) else {
            return;
        };
        if e.conn.link_id() != Some(link) {
            return;
        }
        // Only an online session with its room takes these: a link sends
        // them only once welcomed, and a stale room is the last session's.
        let live = e.conn.session().is_some() && e.room.is_some();
        self.fx.server_changed();
        match event {
            LinkEvent::Msg(_)
            | LinkEvent::Rtt(_)
            | LinkEvent::VoiceBlocked(_)
            | LinkEvent::Plane(_)
            | LinkEvent::Blob(_)
                if !live => {}
            LinkEvent::Welcome {
                users,
                server,
                version,
                rev,
            } => {
                let voices = &mut self.voices;
                let (names, fx) = (self.images.names_mut(), &mut self.fx);
                e.welcome(self.me, users, server, version, rev, voices, now, names, fx);
                if let Some(room) = e.room.as_mut() {
                    self.shares.forget_gone(key, room, now);
                }
                if e.expire_later(now, self.next_notice) {
                    self.next_notice += 1;
                }
                for action in e.later.take().into_iter().flat_map(|l| l.asked) {
                    self.act(action);
                }
            }
            LinkEvent::Msg(msg) => self.on_msg(key, msg, now),
            LinkEvent::Rtt(rtt) => e.health.pong(rtt.as_millis(), now_ms()),
            LinkEvent::VoiceBlocked(blocked) => {
                if let Some(session) = e.conn.session_mut() {
                    session.voice_blocked = blocked;
                }
            }
            LinkEvent::Closed(reason) => e.closed(reason, now, &mut self.shares, &mut self.fx),
            LinkEvent::KeyChanged => {
                let refused = Conn::Refused(Refusal::KeyChanged);
                e.end(refused, &mut self.shares, &mut self.fx);
            }
            LinkEvent::Window(out) => {
                let refused = Conn::Refused(conn::out_of_window(out));
                e.end(refused, &mut self.shares, &mut self.fx);
            }
            LinkEvent::Lost(error) => e.retry_later(error, now, &mut self.fx),
            LinkEvent::Plane(event) => {
                let Entry {
                    conn: Conn::Online(s),
                    room: Some(room),
                    ..
                } = e
                else {
                    return;
                };
                let volume = self.prefs.share_volume;
                let (voices, fx) = (&mut self.voices, &mut self.fx);
                (self.shares).on_plane(key, event, room, &mut s.shares, voices, volume, now, fx);
            }
            LinkEvent::Blob(event) => self.on_blob(key, event, now),
        }
        self.let_go(Some(key));
        self.reconcile();
    }

    /// The one source this user shares, on any server, from the request
    /// to its end, also while its link is down: what `Video::hold` takes.
    pub fn share_goal(&self) -> Option<&ShareSource> {
        self.shares.goal()
    }

    /// Whether a share waits to learn what this device encodes:
    /// `Video::encodes`, which may take a while the first time.
    pub fn wants_encodes(&self) -> bool {
        self.shares.wants_encodes()
    }

    /// What this device encodes, learned as a share began. A device that
    /// found none ends the share, which no one saw, and says why.
    pub fn learned_encodes(&mut self, encodes: Codecs, now: Instant) {
        if let Some(key) = self.shares.learned(encodes) {
            if let Some(room) = entry(&mut self.servers, key).and_then(|e| e.room.as_mut()) {
                room.shares.problem(ShareProblem::Unsupported, now);
            }
            self.fx.server_changed();
        }
        self.reconcile();
    }

    /// The device ended the capture of `source`, which this user shared
    /// when it was told, as when the screen locks on Android.
    pub fn hold_stopped(&mut self, source: &ShareSource, problem: ShareProblem, now: Instant) {
        let Some(key) = self.shares.hold_stopped(source) else {
            return;
        };
        if let Some(room) = entry(&mut self.servers, key).and_then(|e| e.room.as_mut()) {
            room.shares.problem(problem, now);
        }
        self.fx.server_changed();
        self.reconcile();
    }

    fn on_blob(&mut self, key: ServerKey, event: BlobEvent, now: Instant) {
        let Some(e) = entry(&mut self.servers, key) else {
            return;
        };
        let Some(c) = e.conn.session_mut() else {
            return;
        };
        match event {
            BlobEvent::Stored(hash) => e.shelf.landed(hash, true),
            BlobEvent::Unstored(hash) => e.shelf.landed(hash, false),
            _ => {}
        }
        match c.outbox.on_blob(event, now) {
            outbox::Landed::Nothing => {}
            outbox::Landed::Lost(lost) => self.unsent(key, lost),
            outbox::Landed::Missing(hash) => {
                self.fx.chat_changed(key);
                self.fx.stickers_changed();
                let e = entry(&mut self.servers, key).unwrap();
                e.asked.unfetched(key, hash, Unfetched::Gone, &mut self.fx);
            }
            outbox::Landed::Fetched(hash, content) => {
                self.save(hash, content);
                self.evict();
            }
            outbox::Landed::Unwritten(hash) => self.unwritten(hash, now),
        }
    }

    /// The disk did not take the blob, from any server: it is not fetched
    /// again at once, and a file the user asked for not until they ask.
    fn unwritten(&mut self, hash: Hash, now: Instant) {
        for e in &mut self.servers {
            (e.asked).unfetched(e.saved.key, hash, Unfetched::Failed, &mut self.fx);
            if let Some(c) = e.conn.session_mut() {
                c.outbox.unwritten(hash, now);
            }
        }
    }

    /// What the files task did with a file: the images it names show, or
    /// go, in any server's blocks.
    pub fn on_file(&mut self, done: FileDone, now: Instant) {
        if let FileDone::Saved(hash, false) = done {
            self.unwritten(hash, now);
        }
        self.fx.stickers_changed();
        self.images.done(done, &mut self.fx);
        self.fx.server_changed();
        let rooms = self.servers.iter().filter(|e| e.room.is_some());
        self.fx.chats_changed(rooms.map(|e| e.saved.key));
        self.reconcile();
    }

    /// Ends the messages that cannot go: a line fails, and an avatar or an
    /// icon says it was not saved.
    fn unsent(&mut self, key: ServerKey, unsent: outbox::Unsent) {
        for image in unsent.images {
            match image {
                // An avatar the user picked stays as it was; one that goes
                // up again at a login says nothing.
                (Setting::Avatar, Some(hash)) => {
                    if self.images.unstored(key, hash) {
                        self.fx.answer(Update::BadImage(ImageError::NotSaved));
                    }
                }
                // Answered by `Images::settle_added`.
                (Setting::Sticker(_), _) => {}
                _ => self.fx.answer(Update::BadImage(ImageError::NotSaved)),
            }
        }
        if !unsent.lines.is_empty() {
            let e = entry(&mut self.servers, key).unwrap();
            e.messages.fail(key, unsent.lines, &mut self.fx);
            self.fx.chat_changed(key);
        }
    }

    fn on_msg(&mut self, key: ServerKey, msg: ServerMsg, now: Instant) {
        let (me, id) = (self.me, self.next_notice);
        let Some(e) = entry(&mut self.servers, key) else {
            return;
        };
        if let ServerMsg::Chat { .. }
        | ServerMsg::NotSaid(_)
        | ServerMsg::SayBusy(_)
        | ServerMsg::History { .. }
        | ServerMsg::Unread { .. }
        | ServerMsg::Page { .. }
        | ServerMsg::Presence { .. } = msg
        {
            let names = self.images.names_mut();
            if e.on_chat(msg, &mut self.lines, names, &mut self.fx) {
                self.flush(key);
            }
            return;
        }
        if let ServerMsg::Recalled {
            recalls,
            newest,
            cut,
        } = msg
        {
            let names = self.images.names_mut();
            return e.on_recalled((&recalls, newest, cut), names, &mut self.fx);
        }
        let Entry {
            saved,
            conn: Conn::Online(s),
            room: Some(room),
            want,
            lists,
            messages,
            drafts,
            started,
            shelf,
            ..
        } = e
        else {
            return;
        };
        // The blob went between its upload and the message that named it,
        // so the image goes again.
        if let ServerMsg::Denied(Denied::NoImage) = msg {
            s.outbox.retry_images(&mut self.fx);
            return self.reconcile();
        }
        let refused = match msg {
            ServerMsg::Denied(Denied::TooManyStickers) => Some(NotAdded::Full),
            ServerMsg::Denied(Denied::NotAdmin) => Some(NotAdded::NotAdmin),
            _ => None,
        };
        if let Some(why) = refused
            && let Some(sticker) = s.outbox.sticker_refused()
        {
            self.images.refused(key, sticker, why, &mut self.fx);
        }
        // A message that names a blob again asks for it again.
        let named: Vec<Hash> = match &msg {
            ServerMsg::Joined(user) => (user.playing.iter().flat_map(|g| [g.icon, g.wide]))
                .chain([user.avatar])
                .flatten()
                .collect(),
            ServerMsg::Playing { playing, .. } => (playing.iter())
                .flat_map(|g| [g.icon, g.wide])
                .flatten()
                .collect(),
            ServerMsg::Avatar { avatar, .. } => avatar.iter().copied().collect(),
            ServerMsg::Server(info) => (info.icon.iter())
                .chain(info.channels.iter().filter_map(|c| c.icon.as_ref()))
                .copied()
                .collect(),
            ServerMsg::Stickers(set) => set.iter().map(|s| s.hash).collect(),
            _ => Vec::new(),
        };
        s.outbox.renew(named);
        if let ServerMsg::Playing { id, playing } = &msg
            && *id == me
        {
            shelf.left_out(s.presence.played(playing));
        }
        let mut noticed = false;
        match msg {
            ServerMsg::Moved {
                id: who,
                channel,
                by,
            } if who == me => {
                let here = room.here();
                let admin = by.and_then(|a| room.member(a)).map(|m| m.user.clone());
                if room.moved_me(channel) {
                    self.fx.chat_changed(key);
                }
                // A move of this user's own that the server takes later
                // wins, so the choice stays while one is on its way.
                let chosen = by.is_none() || s.presence.going().is_some();
                // The server ended the share. A share of the channel
                // chosen goes again there; one an admin ended stays
                // sent, so the plane hears it end.
                if channel != here && chosen {
                    s.shares.ended();
                }
                if by.is_none() {
                    let settled = s.presence.move_echoed();
                    // The chat followed the move on its way. One that ends
                    // where the user was, such as to a channel gone
                    // meanwhile, takes the chat back.
                    if channel == here {
                        messages.open_viewed(s.presence.going(), Some(room));
                        self.fx.chat_changed(key);
                    }
                    if settled {
                        self.fx.server_changed();
                    }
                    return;
                }
                if !chosen {
                    s.presence.moved_by_admin(channel, want);
                    self.shares.end(key);
                }
                if let Some(admin) = admin.filter(|a| a.id != me) {
                    room.notify(NoticeKind::Moved(channel), &admin, id, now);
                    noticed = true;
                }
            }
            ServerMsg::Server(info) => {
                let title = room.server(info);
                want.forget_gone(room);
                self.shares.forget_gone(key, room, now);
                if saved.title != title {
                    saved.title = title;
                    self.fx.write(Write::Server(saved.clone()));
                }
                let (going, names) = (s.presence.going(), self.images.names_mut());
                messages.forget_gone(key, going, room, names, &mut self.fx);
                drafts.forget_gone(key, room, &mut self.fx);
            }
            ServerMsg::Stickers(set) => {
                self.images.names_mut().set(key, &set, &mut self.fx);
                room.set = set;
                self.fx.stickers_changed();
            }
            ServerMsg::Members(members) => lists.set(key, members, &mut self.fx),
            ServerMsg::Bans(bans) => self.fx.answer(Update::Bans { server: key, bans }),
            ServerMsg::Invites(invites) => self.fx.answer(Update::Invites {
                server: key,
                invites,
            }),
            ServerMsg::Invite { token, addr, .. } => {
                if let Some(request) = s.pending.answered() {
                    let invite = Ok(invite(saved, Some(token), addr));
                    self.fx.answer(Update::Invite {
                        server: key,
                        request,
                        invite,
                    });
                }
            }
            ServerMsg::Extensions(extensions) => {
                lists.set_bots(&extensions);
                self.fx.answer(Update::Extensions {
                    server: key,
                    extensions,
                });
            }
            ServerMsg::ExtensionLink { token, addr, .. } => {
                if let Some(request) = s.pending.link_answered() {
                    self.fx.answer(Update::ExtensionLink {
                        server: key,
                        request,
                        link: Ok(invite(saved, Some(token), addr)),
                    });
                }
            }
            ServerMsg::InviteDenied(denied) => {
                let mine = room.me().user.clone();
                if let Some(request) = s.pending.answered() {
                    room.notify(NoticeKind::Denied(denied), &mine, id, now);
                    noticed = true;
                    self.fx.answer(Update::Invite {
                        server: key,
                        request,
                        invite: Err(denied),
                    });
                }
            }
            ServerMsg::Redeemed { token, open } => {
                if saved.invite == Some(token) {
                    saved.invite = None;
                    self.fx.write(Write::Server(saved.clone()));
                }
                if !open {
                    let me = room.me().user.clone();
                    room.notify(NoticeKind::InviteGone, &me, id, now);
                    noticed = true;
                }
            }
            msg @ (ServerMsg::Joined(_)
            | ServerMsg::Left(_)
            | ServerMsg::Moved { .. }
            | ServerMsg::State { .. }
            | ServerMsg::Renamed { .. }
            | ServerMsg::Admin { .. }
            | ServerMsg::Admins(_)
            | ServerMsg::Silenced { .. }
            | ServerMsg::Removed(_)
            | ServerMsg::Avatar { .. }
            | ServerMsg::Availability { .. }
            | ServerMsg::Playing { .. }
            | ServerMsg::Denied(_)) => {
                let own_admin = match msg {
                    ServerMsg::Admin { id: who, admin } if who == me => Some(admin),
                    _ => None,
                };
                let own_state = matches!(msg, ServerMsg::State { id: who, .. } if who == me);
                // The server refuses an extension link with a plain
                // `Denied`, in its turn; no other request of a session
                // hears `TooManyInvites`, and one that heard `NotAdmin`
                // would hear it too.
                if let ServerMsg::Denied(denied @ (Denied::TooManyInvites | Denied::NotAdmin)) = msg
                    && let Some(request) = s.pending.link_answered()
                {
                    self.fx.answer(Update::ExtensionLink {
                        server: key,
                        request,
                        link: Err(denied),
                    });
                }
                let (voices, fx) = (&mut self.voices, &mut self.fx);
                noticed = room.on_msg(key, msg, saved.voice, lists, voices, id, now, fx);
                // The token saved for a `Redeem` did its work: a server before
                // `REDEEMED_REV` says so in no other way. A newer one names
                // the token, as another may be saved by now.
                if own_admin == Some(true) && !room.redeemed() && saved.invite.take().is_some() {
                    self.fx.write(Write::Server(saved.clone()));
                }
                // Which members and invites the server lists goes by this
                // user's role.
                if own_admin.is_some() {
                    if lists.asked_members() {
                        self.fx.send(key, ClientMsg::Members);
                    }
                    if lists.asked_invites() {
                        self.fx.send(key, ClientMsg::Invites);
                    }
                }
                if own_state {
                    s.presence.state_echoed();
                }
            }
            // Taken above, or not passed on by the link.
            ServerMsg::Chat { .. }
            | ServerMsg::History { .. }
            | ServerMsg::Unread { .. }
            | ServerMsg::Page { .. }
            | ServerMsg::Presence { .. }
            | ServerMsg::Recalled { .. }
            | ServerMsg::NotSaid(_)
            | ServerMsg::SayBusy(_)
            | ServerMsg::Welcome { .. }
            | ServerMsg::Online(_)
            | ServerMsg::Pong
            | ServerMsg::Closed(_) => {}
            msg @ (ServerMsg::ShareStarted(_)
            | ServerMsg::ShareChanged { .. }
            | ServerMsg::ShareEnded { .. }
            | ServerMsg::Shares(_)
            | ServerMsg::Still { .. }
            | ServerMsg::ShareRefused(_)) => {
                noticed = (self.shares).on_msg(key, msg, room, started, id, now);
            }
            // Kept by the link, whose lanes they are.
            ServerMsg::Lane { .. }
            | ServerMsg::Candidates { .. }
            | ServerMsg::LaneAnswered { .. }
            | ServerMsg::LaneClosed(_)
            | ServerMsg::Relayed(_)
            | ServerMsg::RelayFull(_) => {}
        }
        if noticed {
            self.next_notice += 1;
        }
    }

    /// Keeps the message, shown at once as sending, and sends it to
    /// `channel`, any one the room has. A server before wire revision 3
    /// puts a message only where it holds this user, so there it goes
    /// only while this user is in `channel` and no move of theirs is on
    /// its way. With the link down it is kept as failed. The text goes as
    /// `chat_text_within` makes it. A bot command goes to `picked`, the bot
    /// the user picked it from, as `chat::command` tells. It replies to the
    /// message `reply` of that channel, if any. It was the draft of that
    /// channel, which goes in the same step.
    pub fn say(
        &mut self,
        key: ServerKey,
        channel: ChannelId,
        text: &str,
        picked: Option<Invoke>,
        reply: Option<u64>,
    ) -> Sent {
        let text = chat_text_within(text, MAX_CHAT_CHARS)?;
        self.say_now(key, channel, text, Said::Text(picked), reply)?;
        if let Some(e) = entry(&mut self.servers, key) {
            e.drafts.sent(key, channel, &mut self.fx);
        }
        Ok(())
    }

    /// The draft in `channel` is `draft` now, `None` for none. It goes to
    /// the store a while after the last change. One for a server or a
    /// channel gone goes nowhere.
    pub fn set_draft(
        &mut self,
        key: ServerKey,
        channel: ChannelId,
        draft: Option<Draft>,
        now: Instant,
    ) {
        if let Some(e) = entry(&mut self.servers, key)
            && (e.room.as_ref()).is_none_or(|r| r.channel(channel).is_some())
        {
            e.drafts.set(channel, draft, now);
        }
    }

    /// Writes the drafts that wait: the app may end at any time now.
    pub fn save_drafts(&mut self) {
        for e in &mut self.servers {
            e.drafts.save(e.saved.key, &mut self.fx);
        }
    }

    /// Keeps what the user chose as a message of its own: a picture if
    /// the core can make one of it, else a file under the name `chat_file`
    /// makes. The core makes it off its thread, and the user may move
    /// meanwhile, so the answer comes later. It replies as `say` does.
    pub fn attach(
        &mut self,
        key: ServerKey,
        channel: ChannelId,
        name: String,
        source: Source,
        reply: Option<u64>,
    ) -> Answer {
        let checked = match source {
            Source::Bytes(ref bytes) if bytes.is_empty() => Err(NotSent::EmptyFile),
            _ => self.here(key, channel),
        };
        if let Err(why) = checked {
            return Answer::Now(Err(why));
        }
        let job = Job::Attach {
            server: key,
            channel,
            name,
            reply,
        };
        Answer::Later(self.images.make(job, source, &mut self.fx))
    }

    /// Keeps the sticker as a message of its own to `channel`, as `say` keeps
    /// a text, on a server that takes stickers. The server need not have it.
    pub fn say_sticker(
        &mut self,
        key: ServerKey,
        channel: ChannelId,
        sticker: Sticker,
        reply: Option<u64>,
    ) -> Sent {
        let e = self.servers.iter().find(|e| e.saved.key == key);
        if !e.is_some_and(|e| e.room.as_ref().is_some_and(RoomState::stickers)) {
            return Err(NotSent::NotHere);
        }
        if !sticker.valid() {
            return Err(NotSent::Unreadable);
        }
        self.say_now(key, channel, String::new(), Said::Sticker(sticker), reply)
    }

    /// Adds a sticker to the set of server `to`, or to 我的表情. Returns the
    /// number its answer comes with, from `take_added`, once the set has it
    /// or never will.
    pub fn add_sticker(&mut self, to: Option<ServerKey>, new: NewSticker) -> u64 {
        let job = self.images.number();
        let refused = match new {
            NewSticker::Shown(sticker) if !sticker.valid() => {
                Err(NotAdded::Image(ImageError::Unreadable))
            }
            NewSticker::Shown(sticker) if !self.images.cache().has(sticker.hash) => {
                Err(NotAdded::NoFile)
            }
            NewSticker::Shown(sticker) => self.put_in_set(job, to, sticker, None),
            NewSticker::Image(source) => self.takes_sticker(to).map(|()| {
                (self.images).make_as(job, Job::Sticker(to), source, &mut self.fx);
            }),
        };
        if refused.is_err() {
            self.fx.added(job, refused);
        }
        self.reconcile();
        job
    }

    /// The answers to `add_sticker` since the last call.
    pub fn take_added(&mut self) -> Vec<(u64, Added)> {
        self.fx.take_added()
    }

    /// Whether the set, as this device knows it, takes one more sticker of
    /// this user's.
    fn takes_sticker(&self, to: Option<ServerKey>) -> Added {
        let held = match to {
            None => self.images.names().mine().len(),
            Some(key) => {
                let e = self.servers.iter().find(|e| e.saved.key == key);
                let room = e.filter(|e| e.conn.session().is_some());
                let room = room.and_then(|e| e.room.as_ref()).filter(|r| r.stickers());
                let room = room.ok_or(NotAdded::Unavailable)?;
                if !room.rights().manage_stickers {
                    return Err(NotAdded::NotAdmin);
                }
                room.set.len()
            }
        };
        match held < MAX_STICKERS {
            true => Ok(()),
            false => Err(NotAdded::Full),
        }
    }

    /// Starts to put the sticker in the set, unless that has it, for `job`,
    /// which `Images::settle_added` answers, or says why it cannot. `webp` is
    /// its bytes when it was just made.
    fn put_in_set(
        &mut self,
        job: u64,
        to: Option<ServerKey>,
        sticker: Sticker,
        webp: Option<Vec<u8>>,
    ) -> Added {
        let has = |set: &[Sticker]| set.iter().any(|s| s.hash == sticker.hash);
        let e = to.and_then(|key| self.servers.iter().find(|e| e.saved.key == key));
        let room = e.and_then(|e| e.room.as_ref());
        let there = match to {
            None => has(&self.images.names().mine()),
            Some(_) => room.is_some_and(|r| has(&r.set)),
        };
        if there {
            self.images.add(job, to, sticker.hash);
            return Ok(());
        }
        self.takes_sticker(to)?;
        self.images.add(job, to, sticker.hash);
        if let Some(webp) = webp {
            self.save(sticker.hash, Content::Bytes(webp));
        }
        match to {
            None => {
                self.images.names_mut().add_mine(sticker, &mut self.fx);
                self.fx.stickers_changed();
            }
            Some(key) => self.queue_image(key, Setting::Sticker(sticker.hash), Some(sticker.hash)),
        }
        Ok(())
    }

    /// Whether a message to `channel` may be kept now: with no room there
    /// is no channel to say it in.
    fn here(&self, key: ServerKey, channel: ChannelId) -> Sent {
        let e = self.servers.iter().find(|e| e.saved.key == key);
        let Some(room) = e.and_then(|e| e.room.as_ref()) else {
            return Err(NotSent::NotHere);
        };
        let session = e.unwrap().conn.session();
        let there = match room.presence() {
            true => room.channel(channel).is_some(),
            false => {
                let sent = session.is_none_or(|c| c.presence.channel() == channel);
                room.here() == channel && sent
            }
        };
        match there {
            true => Ok(()),
            false => Err(NotSent::NotHere),
        }
    }

    fn say_now(
        &mut self,
        key: ServerKey,
        channel: ChannelId,
        text: String,
        said: Said,
        reply: Option<u64>,
    ) -> Sent {
        self.here(key, channel)?;
        let e = entry(&mut self.servers, key).unwrap();
        let mentions = chat::mentions(&text, &e.people());
        // A command is a message of text alone.
        let (command, attached) = match said {
            Said::Text(picked) => {
                let command = chat::command(&text, picked, e.lists.bots());
                (command, (None, None, None))
            }
            Said::Picture(picture) => (None, (Some(picture), None, None)),
            Said::File(file) => (None, (None, Some(file), None)),
            Said::Sticker(sticker) => (None, (None, None, Some(sticker))),
        };
        let reply = reply.map(|seq| e.messages.quote(channel, seq));
        let me = &e.room.as_ref().unwrap().me().user;
        let line = messages::own(
            &mut self.lines,
            me,
            text,
            mentions,
            attached,
            command,
            reply,
        );
        let outbox = e.conn.session_mut().map(|c| &mut c.outbox);
        e.messages.say(key, channel, line, outbox, &mut self.fx);
        self.flush(key);
        Ok(())
    }

    /// Sends a failed message again, in the channel it was written for,
    /// as `Messages::resend` allows, while the server is online. A file
    /// goes only within the server's limit as it is now, as a new one:
    /// over it, the message stays failed and the answer says so. A
    /// message that cannot go for another reason stays failed too,
    /// answered `Ok`.
    pub fn resend(&mut self, id: i64) -> Sent {
        let Some(e) = self.servers.iter_mut().find(|e| e.messages.holds(id)) else {
            return Ok(());
        };
        let (Some(room), Some(c)) = (&e.room, e.conn.session_mut()) else {
            return Ok(());
        };
        let key = e.saved.key;
        let mine = (key, room.me_id());
        if e.messages.resend(mine, id, room, c, &mut self.fx)? {
            self.flush(key);
        }
        Ok(())
    }

    /// Sends what in the outbox may go, and starts the uploads the rest
    /// wait for. A line goes only to the channel it was written for: one
    /// gone meanwhile, or on a server before wire revision 3 one the user
    /// left, fails it, as does a blob the cache lost.
    fn flush(&mut self, key: ServerKey) {
        let Some(Entry {
            conn: Conn::Online(c),
            room: Some(room),
            messages,
            ..
        }) = self.servers.iter_mut().find(|e| e.saved.key == key)
        else {
            return;
        };
        let to = match room.presence() {
            true => outbox::To::Any,
            false => outbox::To::Here(c.presence.channel()),
        };
        let (chats, cache) = (messages.chats(), self.images.cache());
        let (unsent, avatars) = (c.outbox).flush(key, to, chats, room, cache, &mut self.fx);
        self.images.sent(key, &avatars);
        self.unsent(key, unsent);
    }

    /// What the job's image made, or why it made nothing. For a chat
    /// message, the answer left for later.
    pub fn made(&mut self, id: u64, made: Result<Made, ImageError>) -> Option<Sent> {
        let job = self.images.made(id, &mut self.fx)?;
        let answer = match (job, made) {
            // A later change made it moot.
            (None, _) => None,
            (Some(Job::Attach { server, .. }), Err(e)) => Some(Err(match e {
                ImageError::FileTooLarge => NotSent::TooLarge {
                    max: self.max_file(server) as u64,
                },
                ImageError::TooLarge => NotSent::ImageTooLarge,
                ImageError::Unreadable => NotSent::Unreadable,
                ImageError::NotSaved => NotSent::NotSaved,
            })),
            (Some(Job::Sticker(_)), Err(e)) => {
                self.fx.added(id, Err(NotAdded::Image(e)));
                None
            }
            (Some(Job::Sticker(to)), Ok(Made::Sticker(sticker, webp))) => {
                if let Err(why) = self.put_in_set(id, to, sticker, Some(webp)) {
                    self.fx.added(id, Err(why));
                }
                None
            }
            // No user picked it, so none hears of it.
            (Some(Job::Set(Target::Game(art))), Err(_)) => {
                self.playing.made(art, None);
                None
            }
            (Some(Job::Set(Target::Game(art))), Ok(Made::Game(hash, bytes))) => {
                self.save(hash, Content::Bytes(bytes));
                self.playing.made(art, Some(hash));
                None
            }
            (Some(_), Err(e)) => {
                self.fx.answer(Update::BadImage(e));
                None
            }
            (
                Some(Job::Attach {
                    server,
                    channel,
                    reply,
                    ..
                }),
                Ok(Made::Picture(picture, [full, thumb])),
            ) => {
                self.save(picture.full, Content::Bytes(full));
                self.save(picture.thumb, Content::Bytes(thumb));
                let said = Said::Picture(picture);
                Some(self.say_now(server, channel, String::new(), said, reply))
            }
            (
                Some(Job::Attach {
                    server,
                    channel,
                    name,
                    reply,
                }),
                Ok(Made::File(hash, content)),
            ) => {
                let file = chat_file(&name, hash, content.len(), self.max_file(server));
                if file.is_ok() {
                    self.save(hash, content);
                }
                let said = |f| self.say_now(server, channel, String::new(), Said::File(f), reply);
                Some(file.and_then(said))
            }
            (Some(Job::Set(target)), Ok(Made::Avatar(hash, bytes))) => {
                self.save(hash, Content::Bytes(bytes));
                match target.icon() {
                    Some((key, setting)) => self.queue_image(key, setting, Some(hash)),
                    None => {
                        if let Target::Avatar(scope) = target {
                            self.new_avatar(scope, hash);
                        }
                    }
                }
                None
            }
            // `make` gives each job its shape.
            (Some(_), Ok(_)) => None,
        };
        self.evict();
        self.reconcile();
        answer
    }

    /// The largest chat file `key` takes, as its room last said.
    fn max_file(&self, key: ServerKey) -> usize {
        let e = self.servers.iter().find(|e| e.saved.key == key);
        e.and_then(|e| e.room.as_ref())
            .map_or(MAX_FILE, |r| r.max_file)
    }

    /// Keeps the image or file in the cache, written off the core's thread.
    fn save(&mut self, hash: Hash, content: Content) {
        self.hold(hash);
        self.images.save(hash, content, &mut self.fx);
    }

    /// An avatar made for `scope`: it becomes the setting once each online
    /// server that takes it and has another one stored it, at once if there
    /// is none.
    fn new_avatar(&mut self, scope: Option<ServerKey>, hash: Hash) {
        let own = |e: &Entry| e.saved.avatar.is_some();
        let waiting: Vec<_> = (self.servers.iter())
            .filter(|e| (e.conn.session()).is_some_and(|s| !s.outbox.has_avatar(hash)))
            .filter(|e| scope.map_or(!own(e), |key| e.saved.key == key))
            .map(|e| e.saved.key)
            .collect();
        self.images.new_avatar(scope, hash, waiting);
        self.fx.server_changed();
    }

    /// The avatar this server is to hold: one on its way first.
    fn want_avatar(&self, e: &Entry) -> Option<Hash> {
        let new = |scope| self.images.pending(scope);
        (new(Some(e.saved.key)).or(e.saved.avatar))
            .or_else(|| new(None))
            .or(self.prefs.avatar)
    }

    /// Makes each new avatar the setting once its file is written and no
    /// online server waits for it; one whose file could not be written is
    /// not saved.
    fn settle_avatars(&mut self) {
        let online: Vec<_> = (self.servers.iter())
            .filter(|e| e.conn.session().is_some())
            .map(|e| e.saved.key)
            .collect();
        let (done, lost) = self.images.settle(&online);
        for (scope, hash) in done {
            self.set_avatar(scope, Some(hash));
        }
        let not_saved = Update::BadImage(ImageError::NotSaved);
        self.fx.answers(std::iter::repeat_n(not_saved, lost));
    }

    /// Answers each sticker added that its set has now, or never will: the
    /// link it was on its way over ended, or its file is lost.
    fn settle_added(&mut self) {
        let servers = &self.servers;
        let online = |key| {
            let e = servers.iter().find(|e| e.saved.key == key);
            e.and_then(|e| Some((e.conn.session()?, e.room.as_ref()?)))
        };
        (self.images).drop_unaddable(|key| online(key).is_some(), &mut self.fx);
        let there = |key, sticker| match online(key) {
            None => Some(Err(NotAdded::Unavailable)),
            Some((_, room)) if room.set.iter().any(|s| s.hash == sticker) => Some(Ok(())),
            Some((c, _)) if c.outbox.adds(sticker) => None,
            Some(_) => Some(Err(NotAdded::Image(ImageError::NotSaved))),
        };
        self.images.settle_added(there, &mut self.fx);
    }

    /// An admin's icon change: a new one is made first, and goes once the
    /// server stores it; a removal goes at once. Each makes moot an earlier
    /// one for the same icon.
    fn set_icon(&mut self, target: Target, image: Option<Vec<u8>>, online: bool) {
        match image {
            Some(image) if online => {
                self.images
                    .make(Job::Set(target), Source::Bytes(image), &mut self.fx);
            }
            Some(_) => {}
            None => {
                self.images.cancel(target);
                if let Some((key, setting)) = target.icon() {
                    self.queue_image(key, setting, None);
                }
            }
        }
    }

    fn set_avatar(&mut self, server: Option<ServerKey>, avatar: Option<Hash>) {
        match server {
            None => {
                self.prefs.avatar = avatar;
                self.save_settings();
            }
            Some(key) => {
                let Some(e) = entry(&mut self.servers, key) else {
                    return;
                };
                e.saved.avatar = avatar;
                self.save_server(key);
            }
        }
        self.fx.server_changed();
    }

    /// An image setting sent once the server stores its blob, in place of
    /// one for the same setting still waiting. With the link gone it is
    /// not saved.
    fn queue_image(&mut self, key: ServerKey, setting: Setting, image: Option<Hash>) {
        let Some(c) = entry(&mut self.servers, key).and_then(|e| e.conn.session_mut()) else {
            if image.is_some() {
                self.fx.answer(Update::BadImage(ImageError::NotSaved));
            }
            return;
        };
        c.outbox.image(setting, image);
    }

    /// Lets the files go that are not `pinned`, once over the quota.
    fn evict(&mut self) {
        if !self.images.over() {
            return;
        }
        let pinned = self.pinned();
        self.images.evict(&pinned, &mut self.fx);
    }

    /// The images a block names, or may name at once, but of the full
    /// pictures only the one opened last on each server and those of
    /// messages not sent; the files asked for and not here yet; and this
    /// user's own, which no server may have yet.
    fn pinned(&self) -> HashSet<Hash> {
        let mut pins: HashSet<Hash> = self.prefs.avatar.into_iter().collect();
        pins.extend(self.images.pending_hashes());
        pins.extend(self.images.names().mine().iter().map(|s| s.hash));
        pins.extend(self.playing.blobs());
        for e in &self.servers {
            pins.extend(e.saved.avatar);
            pins.extend(e.asked.opened());
            pins.extend(e.asked.files());
            if let Some(c) = e.conn.session() {
                pins.extend(c.outbox.blobs());
            }
            let here = e.room.as_ref().map(|r| {
                pins.extend(r.icon);
                pins.extend(r.channels.iter().filter_map(|c| c.icon));
                pins.extend(r.set.iter().map(|s| s.hash));
                pins.extend(r.members.iter().filter_map(|m| m.user.avatar));
                pins.extend(r.game_pictures().map(|(h, _)| h));
                r.here()
            });
            pins.extend(e.messages.pins(here));
        }
        pins
    }

    /// This device is about to get the blob: from now on it remembers
    /// what names it, also once the lines that do are gone.
    fn hold(&mut self, blob: Hash) {
        if self.images.names().knows(blob) {
            return;
        }
        let named = (self.servers.iter()).flat_map(|e| e.messages.named(e.saved.key));
        let by = named.filter(|(b, _)| *b == blob).map(|(_, by)| by);
        let in_set = |e: &&Entry| {
            let mut set = e.room.iter().flat_map(|r| &r.set);
            set.any(|s| s.hash == blob)
        };
        let sets = self.servers.iter().filter(in_set);
        let by = by.chain(sets.map(|e| NamedBy::Set(e.saved.key))).collect();
        self.images.names_mut().hold(blob, by, &mut self.fx);
    }

    /// Deletes the files that lost a name on server `key`, or in 我的表情,
    /// whatever the quota, but for those another message, a set of stickers,
    /// a block or this user names: a recalled picture or file stays on no
    /// device.
    fn let_go(&mut self, key: Option<ServerKey>) {
        let mut blobs = self.images.names_mut().take_lost();
        if blobs.is_empty() {
            return;
        }
        let names = self.images.names();
        if let Some(key) = key
            && let Some(e) = entry(&mut self.servers, key)
        {
            for &blob in &blobs {
                if !names.said_on(blob).any(|server| server == key) {
                    e.asked.close(blob);
                    (e.asked).unfetched(key, blob, Unfetched::Gone, &mut self.fx);
                }
            }
        }
        let pinned = self.pinned();
        blobs.retain(|b| !pinned.contains(b) && !names.keep(*b));
        for s in self.servers.iter_mut().filter_map(|e| e.conn.session_mut()) {
            blobs.iter().for_each(|b| s.outbox.unwant(*b));
        }
        self.images.drop(blobs, &mut self.fx);
    }

    /// Deletes the files that nothing names. A crash may leave one of a
    /// message recalled, or whose line and names the store never got, and
    /// a build before schema 7 remembered no names: the server has what
    /// still shows, such as an avatar, and it is fetched again.
    fn drop_nameless(&mut self) {
        let pinned = self.pinned();
        let nameless = self.images.names().nameless();
        let gone = nameless.filter(|b| !pinned.contains(b)).collect();
        self.images.drop(gone, &mut self.fx);
    }

    /// Expires notices, share problems, device holds and the waits of
    /// watches, and starts the retries and writes the drafts that are due.
    pub fn on_time(&mut self, now: Instant) {
        if let Some((key, gone)) = self.shares.wait_over(now) {
            if let Some(room) = entry(&mut self.servers, key).and_then(|e| e.room.as_mut()) {
                gone.gave_up(room, self.next_notice, now);
                self.next_notice += 1;
            }
            self.fx.server_changed();
        }
        for e in &mut self.servers {
            if e.drafts.due().is_some_and(|due| due <= now) {
                e.drafts.save(e.saved.key, &mut self.fx);
            }
            e.expire_hold(now);
            if e.expire_later(now, self.next_notice) {
                self.next_notice += 1;
                self.fx.server_changed();
            }
            if let Some(c) = e.conn.session_mut() {
                (e.messages).send_reads(e.saved.key, &mut c.messages, now, &mut self.fx);
            }
        }
        for room in self.servers.iter_mut().filter_map(|e| e.room.as_mut()) {
            if room.expire(now) {
                self.fx.server_changed();
            }
            if room.shares.expire(now) {
                self.fx.server_changed();
            }
        }
        for e in &mut self.servers {
            if let Some(c) = e.conn.session_mut() {
                c.outbox.retry_due(now);
            }
        }
        self.dial_each(|e| e.retry_due(now));
        self.reconcile();
    }

    /// This device is user `me` from now on. Each server's session and
    /// dial ends as the user's own leave does, so the old user says
    /// `Bye`, and each server that was not off dials again as `me`. A
    /// refusal was the old user's, so its server dials too. An import is
    /// no choice about voice: unlike a leave, it keeps the user in or out
    /// of each server's voice.
    pub fn set_me(&mut self, me: UserId) {
        if me == self.me {
            return;
        }
        self.me = me;
        for e in &mut self.servers {
            let again = !matches!(e.conn, Conn::Off);
            let voice = e.saved.voice;
            e.end(Conn::Off, &mut self.shares, &mut self.fx);
            e.saved.voice = voice;
            e.forget_identity(&mut self.fx);
            if again {
                let tries = conn::Tries::default();
                e.dial(
                    tries,
                    &self.prefs,
                    &mut self.links,
                    &mut self.shares,
                    &mut self.fx,
                );
            }
        }
        self.reconcile();
    }

    /// Dials each server `tries` gives one for, with those tries.
    fn dial_each(&mut self, tries: impl Fn(&Entry) -> Option<conn::Tries>) {
        for e in &mut self.servers {
            if let Some(tries) = tries(e) {
                e.dial(
                    tries,
                    &self.prefs,
                    &mut self.links,
                    &mut self.shares,
                    &mut self.fx,
                );
            }
        }
    }

    /// When `on_time` next has work.
    pub fn deadline(&self) -> Option<Instant> {
        let rooms = self.servers.iter().filter_map(|e| e.room.as_ref());
        let notices = (rooms.clone()).filter_map(|r| r.notice.as_ref().map(|(_, until)| *until));
        let problems = rooms.filter_map(|r| r.shares.problem.map(|(_, until)| until));
        let retries = (self.servers.iter())
            .filter_map(|e| (e.conn.retry_at()).or_else(|| e.conn.session()?.outbox.retry_at()));
        let reads =
            (self.servers.iter()).filter_map(|e| e.messages.reads_at(&e.conn.session()?.messages));
        let holds = self.servers.iter().filter_map(Entry::hold_until);
        let later = (self.servers.iter()).filter_map(|e| Some(e.later.as_ref()?.until));
        let waits = self.shares.wait_until();
        let drafts = self.servers.iter().filter_map(|e| e.drafts.due());
        (notices
            .chain(problems)
            .chain(retries)
            .chain(holds)
            .chain(later)
            .chain(waits)
            .chain(drafts)
            .chain(reads))
        .min()
    }

    /// The media reports that a speaker started or stopped playing. A
    /// report may come late, after the speaker's link has gone.
    pub fn speaking(&mut self, speaker: u32, on: bool) {
        if speaker == MIC {
            return self.media.set_mic_speaking(on, &mut self.fx);
        }
        let online = (self.servers.iter_mut())
            .filter(|e| e.conn.session().is_some())
            .filter_map(|e| e.room.as_mut());
        for room in online {
            if room.set_speaking(speaker, on) {
                self.fx.server_changed();
            }
        }
    }

    /// The media's speaker for a voice datagram from this link, while
    /// this user is in its voice.
    pub fn speaker(&self, key: ServerKey, link: u64, voice: VoiceId) -> Option<u32> {
        let e = self.servers.iter().find(|e| e.saved.key == key)?;
        if e.conn.session()?.link != link || !e.saved.voice {
            return None;
        }
        let m = e
            .room
            .as_ref()?
            .members
            .iter()
            .find(|m| m.user.voice == voice)?;
        (m.speaker != MIC).then_some(m.speaker)
    }

    /// The server's voice datagram `seq` of this link's session came,
    /// with `voice`'s frame: it counts toward the link's loss, whoever
    /// spoke. The media's speaker for it.
    pub fn voice_in(&mut self, key: ServerKey, link: u64, seq: u64, voice: VoiceId) -> Option<u32> {
        let e = entry(&mut self.servers, key)?;
        if e.conn.session()?.link != link {
            return None;
        }
        if e.health.voice(seq) {
            self.fx.server_changed();
        }
        self.speaker(key, link, voice)
    }

    /// The media's speaker for the sound of the share this link watches.
    pub fn share_speaker(&self, key: ServerKey, link: u64) -> Option<u32> {
        let e = self.servers.iter().find(|e| e.saved.key == key)?;
        if e.conn.session()?.link != link {
            return None;
        }
        e.room.as_ref()?.shares.on_link.sound
    }

    /// Whom the microphone's packets are for: the people in one channel
    /// of the active server, while the user is in its voice, once it has
    /// echoed every state and move sent. Then it holds the user unmuted in
    /// the channel they chose, so it relays the packets to the people they
    /// expect. A server that holds the user silenced relays none. An
    /// admin's move changes the channel with nothing to wait for.
    pub fn audience(&self) -> Option<(ServerKey, ChannelId)> {
        let key = self.prefs.active?;
        let e = (self.servers.iter()).find(|e| e.saved.key == key && e.saved.voice)?;
        let settled = e.conn.session()?.presence.settled();
        let room = e.room.as_ref()?;
        let sends = settled && !self.prefs.mic.muted() && !room.me().user.silenced;
        sends.then(|| (key, room.here()))
    }

    /// The server the microphone's packets go to.
    pub fn uplink(&self) -> Option<ServerKey> {
        self.audience().map(|(key, _)| key)
    }

    /// Whether this server's link loses voice, so each frame goes twice.
    pub fn lossy(&self, key: ServerKey) -> bool {
        (self.servers.iter()).any(|e| e.saved.key == key && e.health.lossy())
    }

    /// The servers whose session is online.
    pub fn online(&self) -> impl Iterator<Item = ServerKey> + '_ {
        (self.servers.iter())
            .filter(|e| e.conn.session().is_some())
            .map(|e| e.saved.key)
    }

    /// The quality of the channel the active server holds this user in.
    fn voice_quality(&self) -> VoiceQuality {
        let key = self.prefs.active;
        let e = self.servers.iter().find(|e| Some(e.saved.key) == key);
        let room = e.and_then(|e| e.room.as_ref());
        let here = room.and_then(|r| r.channel(r.here()));
        here.map(|c| c.quality).unwrap_or_default()
    }

    /// Where the images and files are, for the blocking threads that write
    /// them.
    pub fn images_dir(&self) -> &std::path::Path {
        self.images.cache().dir()
    }

    pub fn take_out(&mut self) -> Vec<Out> {
        self.fx.take_out()
    }

    /// Whether a page reads the meter, so the loop reads the media's.
    pub fn metering(&self) -> bool {
        self.media.metering()
    }

    /// The meter as the media reads it now.
    pub fn on_level(&mut self, level: MicLevel) {
        self.media.on_level(level);
    }

    fn save_server(&mut self, key: ServerKey) {
        if let Some(e) = self.servers.iter().find(|e| e.saved.key == key) {
            self.fx.write(Write::Server(e.saved.clone()));
        }
    }

    fn save_settings(&mut self) {
        self.fx.write(Write::Settings(Prefs {
            transmit: self.keys.transmit,
            keys: self.keys.bindings,
            ..self.prefs.clone()
        }));
    }

    /// What to keep since the last call, in order.
    pub fn take_writes(&mut self) -> Vec<Write> {
        self.fx.take_writes()
    }

    /// Hangs up `key` and drops it from the list, with what the window
    /// was told of it; whether it was there. The caller says what the
    /// store does with it.
    fn forget(&mut self, key: ServerKey) -> bool {
        let Some(at) = self.servers.iter().position(|e| e.saved.key == key) else {
            return false;
        };
        let asked = self.servers[at].lists.asked_members();
        self.servers[at].hang(&mut self.shares, &mut self.fx);
        self.servers.retain(|e| e.saved.key != key);
        let its = |by: &NamedBy| match by {
            NamedBy::Message { server, .. } | NamedBy::Face(server) | NamedBy::Set(server) => {
                *server == key
            }
            NamedBy::Mine { .. } => false,
        };
        self.images.names_mut().lose(its, &mut self.fx);
        self.let_go(Some(key));
        self.shown.forget_members(key);
        if asked {
            self.fx.members_changed(key);
        }
        if self.prefs.active == Some(key) {
            self.prefs.active = None;
            self.save_settings();
        }
        true
    }

    /// The server trusted again, now under the key it proved: a new
    /// server without the old one's chat, in its place in the list, with
    /// the name and the avatar the user has there. A key already saved
    /// keeps its own place, and the old server goes.
    fn replace(&mut self, old: ServerKey, key: ServerKey, addr: &str) {
        let Some(at) = self.servers.iter().position(|e| e.saved.key == old) else {
            return;
        };
        let known = entry(&mut self.servers, key).is_some();
        if !known {
            let was = &self.servers[at].saved;
            let saved = Saved {
                name: was.name.clone(),
                avatar: was.avatar,
                ..Saved::new(key, addr.to_owned())
            };
            // Before the old one goes, which would take the avatar's file
            // with it.
            self.servers.insert(at, Entry::new(saved));
        }
        self.forget(old);
        self.fx.write(match known {
            true => Write::RemoveServer(old),
            false => Write::Rekey { old, new: key },
        });
    }

    fn set_mic(&mut self, mic: Mic) {
        if self.prefs.mic != mic {
            self.prefs.mic = mic;
            self.save_settings();
            self.fx.server_changed();
        }
    }

    /// Sends each online server what it must hold for this user, and tells
    /// the media what it must do. Derived from the state alone, so it may
    /// run after any change and sends only what differs.
    fn reconcile(&mut self) {
        for e in &mut self.servers {
            e.keep_connect(&mut self.fx);
            (e.asked).answer_ready(e.saved.key, self.images.cache(), &mut self.fx);
        }
        let wants: Vec<_> = self.servers.iter().map(|e| self.want_avatar(e)).collect();
        // This user's own images, which a first use checks.
        let mut used: Vec<Hash> = self.prefs.avatar.into_iter().collect();
        used.extend(self.images.pending_hashes());
        used.extend(self.playing.blobs());
        let (muted, deafened) = (self.prefs.mic.muted(), self.prefs.mic.sound_off());
        let availability = self.availability();
        let (mut wanted, mut shown) = (Vec::new(), Vec::new());
        for (e, want_avatar) in self.servers.iter_mut().zip(wants) {
            let key = e.saved.key;
            used.extend(e.saved.avatar);
            let viewed = e.viewed();
            let Some(Session {
                presence,
                shares,
                outbox,
                messages,
                ..
            }) = e.conn.session_mut()
            else {
                continue;
            };
            if let Some(channel) = viewed {
                e.messages.fill(key, channel, messages, &mut self.fx);
            }
            // Online, the choice is a channel id the room has: the welcome,
            // `choose` and a new channel list make it so.
            let channels = e.room.as_ref().map_or(&[][..], |r| &r.channels);
            let want = e.want.among(channels);
            let room = e.room.as_ref();
            (self.shares).reconcile(key, shares, room, want, &self.prefs, &mut self.fx);
            outbox.avatar(want_avatar);
            used.extend(outbox.blobs());
            if let Some(room) = &e.room {
                outbox.seen(room);
                let thumbs = (e.messages.thumbs(room.here())).map(|h| (h, Purpose::Thumb));
                let faces = (room.members.iter().filter_map(|m| m.user.avatar))
                    .chain(room.icon)
                    .chain(room.channels.iter().filter_map(|c| c.icon))
                    .map(|h| (h, Purpose::Avatar))
                    .chain(room.game_pictures());
                let opened = e.asked.opened().map(|h| (h, Purpose::Full));
                let files = e.asked.files().map(|h| (h, Purpose::File));
                let set = room.set.iter().filter(|_| e.asked.stickers());
                let stickers = (e.messages.stickers(room.here())).chain(set.map(|s| s.hash));
                let stickers = stickers.map(|h| (h, Purpose::Sticker));
                // Shown, so used: each is fetched, or touched.
                let shows = faces.chain(thumbs).chain(opened).chain(files);
                for (blob, purpose) in shows.chain(stickers) {
                    let names = self.images.names();
                    let face = NamedBy::Face(key);
                    let is_face = matches!(
                        purpose,
                        Purpose::Avatar | Purpose::GameIcon | Purpose::GameWide
                    );
                    if is_face && !names.has(blob, face) {
                        shown.push((blob, face));
                    }
                    if !names.knows(blob) {
                        wanted.push(blob);
                    }
                    if self.images.cache().has(blob) {
                        used.push(blob);
                    } else if outbox.fetch(blob) {
                        self.fx.out(Out::Get(key, blob, purpose));
                    }
                }
            }
            let name = e.saved.name.as_ref().unwrap_or(&self.prefs.name);
            let state = VoiceState {
                muted: muted || self.prefs.active != Some(key),
                deafened,
                off: !e.saved.voice,
            };
            presence.reconcile(key, name, state, want, &mut self.fx);
            if e.room.as_ref().is_some_and(RoomState::presence) {
                presence.reach(key, availability, &self.prefs.note, &mut self.fx);
            }
        }
        for blob in used {
            self.images.touch(blob, &mut self.fx);
        }
        for blob in wanted {
            self.hold(blob);
        }
        for (blob, face) in shown {
            self.images.names_mut().add(blob, face, &mut self.fx);
        }
        let online: Vec<_> = (self.servers.iter())
            .filter(|e| e.conn.session().is_some())
            .map(|e| e.saved.key)
            .collect();
        for key in online {
            self.flush(key);
        }
        self.play();
        self.settle_avatars();
        self.settle_added();
        let bitrate = self.voice_quality().bitrate();
        self.media.bitrate(bitrate, &mut self.fx);
        // Before the mic opens, so the key mode never starts by voice.
        let link = (self.servers.iter())
            .find(|e| Some(e.saved.key) == self.prefs.active)
            .and_then(|e| e.conn.link_id());
        self.keys.reconcile(self.uplink(), link, &mut self.fx);
        let open = self.uplink().is_some();
        // A call on its way back keeps the device for a while, so its
        // voice comes back at once and the sound that marks the drop plays.
        let call = self.servers.iter().any(Entry::in_call);
        self.media.reconcile(&self.prefs, open, call, &mut self.fx);
    }

    /// Tells each online server of the game played, and uploads its pictures
    /// where nothing else waits for an upload.
    fn play(&mut self) {
        for e in &mut self.servers {
            let key = e.saved.key;
            let Some(s) = e.conn.session_mut() else {
                continue;
            };
            let Some(room) = e.room.as_ref().filter(|r| r.games()) else {
                continue;
            };
            let mut pictures = [None; 2];
            if room.game_art() {
                let (cache, outbox) = (self.images.cache(), &mut s.outbox);
                pictures = (e.shelf).named(key, &self.playing, cache, outbox, &mut self.fx);
            }
            (s.presence).play(key, &self.playing.with(pictures), &mut self.fx);
        }
    }
}

impl Entry {
    fn new(saved: Saved) -> Self {
        Self {
            saved,
            conn: Conn::Off,
            room: None,
            want: Want::First,
            messages: messages::Messages::default(),
            drafts: drafts::Drafts::default(),
            lists: admin::Lists::default(),
            asked: images::Asked::default(),
            shelf: playing::Shelf::default(),
            later: None,
            device_until: None,
            started: shares::Starts::default(),
            health: health::Health::default(),
        }
    }

    /// The device is another identity: what the server told the old one
    /// of itself goes, its read marks, its mentions and its color there.
    /// The next login tells the new one's.
    fn forget_identity(&mut self, fx: &mut Fx) {
        self.messages.forget_identity();
        self.saved.color = None;
        fx.write(Write::Server(self.saved.clone()));
    }

    /// Who this user may mention: everyone online, by the name they have
    /// now, and the members the server last listed who are not.
    fn people(&self) -> Vec<chat::Person<'_>> {
        let online = self.room.iter().flat_map(|r| &r.members);
        let mut people: Vec<_> = (online.map(|m| chat::Person {
            id: m.user.id,
            name: m.user.name.as_str(),
            bot: m.user.bot,
        }))
        .collect();
        for m in self.lists.list().into_iter().flatten() {
            if !people.iter().any(|p| p.id == m.id) {
                let name = m.name.as_str();
                people.push(chat::Person {
                    id: m.id,
                    name,
                    bot: false,
                });
            }
        }
        people
    }

    fn viewed(&self) -> Option<ChannelId> {
        self.messages.viewed(self.going(), self.room.as_ref())
    }

    /// The channel this user's moves on their way go to: the server
    /// answers them in order, so the last one sent wins.
    fn going(&self) -> Option<ChannelId> {
        self.conn.session().and_then(|c| c.presence.going())
    }
}

fn entry(servers: &mut [Entry], key: ServerKey) -> Option<&mut Entry> {
    servers.iter_mut().find(|e| e.saved.key == key)
}

/// The server `action` asks something of: asked in the hold of a drop,
/// it waits for the next session. Each action is listed, so a new one
/// decides.
fn asks(action: &Action) -> Option<ServerKey> {
    match action {
        Action::CreateInvite { server, .. }
        | Action::RevokeInvite { server, .. }
        | Action::CreateExtensionLink { server, .. }
        | Action::Admin { server, .. } => Some(*server),
        // They change what this device keeps or wants, or the next session
        // asks again, or offline they go nowhere, as a recall.
        Action::AddServer { .. }
        | Action::AddAddress { .. }
        | Action::TrustAgain { .. }
        | Action::RemoveServer(_)
        | Action::Connect(_)
        | Action::Disconnect(_)
        | Action::SetActive(_)
        | Action::Join { .. }
        | Action::LeaveVoice(_)
        | Action::JoinVoice { .. }
        | Action::SetAvailability(_)
        | Action::SetNote(_)
        | Action::SetIdle(_)
        | Action::SetShareGame(_)
        | Action::SetPlaying(_)
        | Action::SetMuted(_)
        | Action::SetSoundOff(_)
        | Action::Discard(_)
        | Action::Recall(_)
        | Action::SetVolume { .. }
        | Action::SetName(_)
        | Action::SetServerName { .. }
        | Action::JoinName { .. }
        | Action::SetAvatar { .. }
        | Action::OpenImage { .. }
        | Action::FetchFile { .. }
        | Action::OpenStickers(_)
        | Action::RemoveSticker(_)
        | Action::Older(_)
        | Action::ViewChat { .. }
        | Action::ReadStart { .. }
        | Action::Read { .. }
        | Action::NetworkChanged
        | Action::Background(_)
        | Action::SetInputDevice(_)
        | Action::SetOutputDevice(_)
        | Action::SetDenoise(_)
        | Action::SetEchoCancel(_)
        | Action::SetCues(_)
        | Action::SetNotify(_)
        | Action::RefreshAudio
        | Action::SetTransmit(_)
        | Action::SetThreshold(_)
        | Action::Meter(_)
        | Action::MicTest(_)
        | Action::SetKey(..)
        | Action::CaptureKey(_)
        | Action::RequestKeyAccess
        | Action::Talk(_)
        | Action::ListMembers(_)
        | Action::ListBans(_)
        | Action::ListInvites(_)
        | Action::ListExtensions(_)
        | Action::Share { .. }
        | Action::StopShare(_)
        | Action::Watch { .. }
        | Action::ShareQuality(_)
        | Action::ShareFps(_)
        | Action::ShareBitrate(_)
        | Action::WatchLayer { .. }
        | Action::Transport { .. }
        | Action::ShowWatch(_)
        | Action::ShowStats(_)
        | Action::SetShareVolume(_)
        | Action::SetShareSound(_)
        | Action::Preview(_) => None,
    }
}

impl Model {
    /// Moves to `channel` of the room shown, and with `voice` back into
    /// its voice; the chat shows that channel.
    fn join(&mut self, server: ServerKey, channel: ChannelId, voice: bool) {
        let Some(e) = entry(&mut self.servers, server) else {
            return;
        };
        let Some(room) = e.room.as_ref() else { return };
        if room.channel(channel).is_none() {
            return;
        }
        let want = Want::Channel(channel);
        (e.want).choose(want, server, e.room.as_ref(), &mut self.shares);
        if voice && !e.saved.voice {
            e.saved.voice = true;
            self.fx.write(Write::Server(e.saved.clone()));
        }
        e.messages.view(None, Some(channel), e.room.as_ref());
        self.fx.chat_changed(server);
        self.fx.server_changed();
    }

    /// The availability this user's servers hold: the one chosen, but
    /// `Online` goes out as `Away` while the device is idle.
    fn availability(&self) -> Availability {
        match self.prefs.availability {
            Availability::Online if self.idle => Availability::Away,
            chosen => chosen,
        }
    }

    fn set_pref<T: PartialEq>(&mut self, slot: impl FnOnce(&mut Prefs) -> &mut T, val: T) -> bool {
        let field = slot(&mut self.prefs);
        if *field == val {
            return false;
        }
        *field = val;
        self.save_settings();
        true
    }

    fn list_request(&mut self, server: ServerKey, msg: ClientMsg, forget_members: bool) {
        if let Some(e) = entry(&mut self.servers, server) {
            e.lists.ask(&msg);
            if forget_members {
                // Force emission when the explicit reply arrives even if unchanged.
                self.shown.forget_members(server);
            }
            self.send(server, msg);
        }
    }
}

/// The link to this server that lets in whoever holds `token`, using
/// the server's public `addr` when provided.
fn invite(saved: &Saved, token: Option<Token>, addr: Option<String>) -> Invite {
    Invite {
        addr: addr.unwrap_or_else(|| saved.addr.clone()),
        key: saved.key,
        token,
        channel: None,
    }
}

#[cfg(test)]
mod tests;
