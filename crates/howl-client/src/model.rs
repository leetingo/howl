//! The client's state and every rule that changes it. It touches no socket
//! and no device: it takes actions and link events with the time, keeps
//! what must last in the store, and leaves what to do in `out` for the
//! loop that owns the sockets and the media.

use std::collections::HashSet;
use std::time::Duration;

use howl_proto::{
    ChatFile, ClientMsg, CloseReason, Denied, MAX_CHAT_CHARS, MAX_FILE, OutOfWindow, Picture,
    Purpose, ServerInfo, ServerMsg, Token, User, VoiceId, VoiceQuality, VoiceState,
};
use tokio::time::Instant;

use howl_audio::Choice;
use howl_audio::trigger::{Report, Trigger};

use crate::cache::Content;
use crate::cache::{Cache, FileDone, FileJob};
use crate::chat;
use crate::prepare::{Made, Shape, Source};
use crate::send::{chat_file, chat_text_within};
use crate::share::{self, PlaneEvent};
use crate::store::{Kept, Mic, Prefs, Saved, Write};
use crate::view::{
    Action, AudioEvent, ChannelId, Failure, Hash, ImageError, Invite, MAX_DB, MIN_DB, MicLevel,
    NotSent, NoticeKind, Refusal, Sent, ServerKey, ShareProblem, ShareSource, Threshold, Unfetched,
    Update, UserId, Version, Volume,
};

mod admin;
mod conn;
mod fx;
mod images;
mod media;
mod messages;
mod outbox;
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
    /// Starts a link, ending any other one to the same server.
    Dial {
        server: ServerKey,
        link: u64,
        addr: String,
        name: String,
        avatar: Option<Hash>,
        invite: Option<Token>,
    },
    /// Ends the link at once.
    Hang(ServerKey),
    /// Ends the link after it says `ClientMsg::Bye`, as the user ends the
    /// session: the server then ends this user's share for good, and its
    /// watchers stop waiting for it.
    Bye(ServerKey),
    Send(ServerKey, ClientMsg),
    /// Learns the key of the server at `addr`; `Model::probed` takes it.
    Probe {
        request: u64,
        addr: String,
    },
    /// Makes the image into JPEGs of this shape, or names a file by its
    /// hash, off the core's thread; `Model::made` takes the result. One at
    /// a time, as each takes the memory of a whole photo.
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
    /// Whether the microphone's frames go out denoised.
    Denoise(bool),
    /// How loud speech must be for the voice gate to open.
    Threshold(Threshold),
    /// Whether a meter reads the microphone, muted too.
    Meter(bool),
    /// The voice's Opus bitrate from the next frame on.
    Bitrate(u32),
    /// The audio path the user chose. Emitted only while a call is online
    /// or on its way back, or while a meter reads the microphone.
    Devices(Choice),
    /// No call is online or has just dropped; close the audio duplex device.
    CloseDevice,
    /// Refresh available device lists via `devices(direction)` without opening a Duplex.
    RefreshAudio,
    /// Who decides when the open microphone sends: `None` the voice gate,
    /// `Some(down)` the talk key.
    Talk(Option<bool>),
    /// Starts or ends the talk key's listener. One that cannot start
    /// goes to `Model::key_busy`; its reports go to `Model::on_key`.
    Listen(bool),
    Bind(Option<Trigger>),
    /// The listener's capture request; `None` ends one.
    Capture(Option<u64>),
    AskKeyAccess,
    /// A command for a server link's share plane.
    Plane(ServerKey, share::ToPlane),
}

#[derive(Debug)]
pub enum LinkEvent {
    Welcome {
        /// Everyone online, this user included.
        users: Vec<User>,
        server: ServerInfo,
        /// The server's build, from its hello.
        version: Version,
    },
    Msg(ServerMsg),
    Rtt(Duration),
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
}

/// The answer to `Model::attach`.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    Now(Sent),
    /// Once the job's picture or file is made, from `Model::made`.
    Later(u64),
}

/// The avatar or icon an image message sets on its server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setting {
    Avatar,
    ServerIcon,
    ChannelIcon(ChannelId),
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
    lists: admin::Lists,
    asked: images::Asked,
    /// Until when the devices stay open for the call this link dropped,
    /// while it comes back. Read only while the link is down.
    device_until: Option<Instant>,
    started: shares::Starts,
}

pub struct Model {
    me: UserId,
    lines: messages::LineIds,
    /// The user's settings. `transmit` and `talk_key` live in `keys`, and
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
        for (server, channel, seq) in kept.reads {
            if let Some(e) = servers.iter_mut().find(|e| e.saved.key == server) {
                e.messages.keep_read(channel, seq);
            }
        }
        let mut prefs = kept.prefs;
        prefs.active = (prefs.active).filter(|a| servers.iter().any(|e| e.saved.key == *a));
        let mut fx = Fx::new();
        let media = media::Media::new(&prefs, &mut fx);
        let mut model = Self {
            me,
            lines: messages::LineIds::new(kept.next_line),
            images: images::Images::new(cache),
            media,
            voices: media::Voices::new(kept.volumes),
            keys: talk::Keys::new(prefs.transmit, prefs.talk_key),
            servers,
            links: conn::LinkIds::default(),
            next_notice: 0,
            fx,
            probes: probe::Probes::default(),
            shares: shares::Shares::new(),
            shown: show::Shown::default(),
            prefs,
        };
        model.dial_each(|e| e.saved.connect.then(conn::Tries::default));
        model.evict();
        model.reconcile();
        model
    }

    pub fn act(&mut self, action: Action) {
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
                    let want = channel.map_or(Want::First, Want::Named);
                    (e.want).choose(want, key, e.room.as_ref(), &mut self.shares);
                    // A session already in uses the invite at once, so an
                    // admin invite makes the member an admin and the voice
                    // goes on. The server answers only a promotion, and a
                    // link that died unnoticed loses the `Redeem`, so the
                    // token stays for the next login.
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
            Action::TrustAgain { server, request } => {
                let addr = entry(&mut self.servers, server).map(|e| e.saved.addr.clone());
                let known = addr.is_some();
                (self.probes).trust_again(request, server, addr, &mut self.fx);
                if !known {
                    return;
                }
            }
            Action::RemoveServer(key) => {
                if self.forget(key).is_some() {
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
            Action::Join { server, channel } => {
                let Some(e) = entry(&mut self.servers, server) else {
                    return;
                };
                let Some(room) = e.room.as_ref() else { return };
                if room.channel(channel).is_some() {
                    let want = Want::Channel(channel);
                    (e.want).choose(want, server, e.room.as_ref(), &mut self.shares);
                }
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
            Action::Resend(id) => self.resend(id),
            Action::Discard(id) => {
                for e in &mut self.servers {
                    e.messages.discard(e.saved.key, id, &mut self.fx);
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
                        (self.servers.iter()).filter_map(|e| e.room.as_ref()?.shares.sound);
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
                if e.going().or(here) != Some(channel) {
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
                self.fx.chat_changed(server);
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
                e.messages.mark_read(server, channel, seq, &mut self.fx);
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
            Action::NetworkChanged => self.dial_each(Entry::redial),
            Action::Background(background) => self.shares.set_background(background),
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
                if entry(&mut self.servers, server).is_none() {
                    return;
                }
                if self.shares.watch_layer(server, layer) {
                    self.fx.server_changed();
                }
            }
            Action::Transport { server, transport } => {
                if entry(&mut self.servers, server).is_some() {
                    self.fx
                        .out(Out::Plane(server, share::ToPlane::Transport(transport)));
                }
            }
            Action::ShowStats(on) => self.shares.set_show_stats(on),
            Action::RefreshAudio => {
                self.fx.out(Out::RefreshAudio);
            }
            Action::SetTransmit(transmit) => {
                if self.keys.set_transmit(transmit) {
                    self.save_settings();
                }
            }
            Action::SetTalkKey(key) => {
                if self.keys.set_key(key) {
                    self.save_settings();
                }
            }
            Action::CaptureTalkKey(on) => self.keys.capture(on),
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

    /// A report from the talk key's listener.
    pub fn on_key(&mut self, report: Report) {
        if self.keys.report(report) {
            self.save_settings();
        }
        self.reconcile();
    }

    /// The talk key's listener could not start.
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
            LinkEvent::Msg(_) | LinkEvent::Rtt(_) | LinkEvent::Plane(_) | LinkEvent::Blob(_)
                if !live => {}
            LinkEvent::Welcome {
                users,
                server,
                version,
            } => e.welcome(
                self.me,
                users,
                server,
                version,
                &mut self.voices,
                now,
                &mut self.fx,
            ),
            LinkEvent::Msg(msg) => self.on_msg(key, msg, now),
            LinkEvent::Rtt(rtt) => {
                if let Some(room) = e.room.as_mut() {
                    room.set_latency(rtt);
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
        self.reconcile();
    }

    /// The one source this user shares, on any server, from the request
    /// to its end, also while its link is down: what `Video::hold` takes.
    pub fn share_goal(&self) -> Option<&ShareSource> {
        self.shares.goal()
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
        let Some(c) = entry(&mut self.servers, key).and_then(|e| e.conn.session_mut()) else {
            return;
        };
        match c.outbox.on_blob(event, now) {
            outbox::Landed::Nothing => {}
            outbox::Landed::Lost(lost) => self.unsent(key, lost),
            outbox::Landed::Missing(hash) => {
                self.fx.chat_changed(key);
                let e = entry(&mut self.servers, key).unwrap();
                e.asked.unfetched(key, hash, Unfetched::Gone, &mut self.fx);
            }
            outbox::Landed::Fetched(hash, content) => {
                self.save(hash, content);
                self.evict();
            }
        }
    }

    /// What the files task did with a file: the images it names show, or
    /// go, in any server's blocks.
    pub fn on_file(&mut self, done: FileDone, now: Instant) {
        // A disk that fails to write is not asked again at once, and a file
        // the user asked for is not asked again until they ask.
        if let FileDone::Saved(hash, false) = done {
            for e in &mut self.servers {
                (e.asked).unfetched(e.saved.key, hash, Unfetched::Failed, &mut self.fx);
                if let Some(c) = e.conn.session_mut() {
                    c.outbox.unwritten(hash, now);
                }
            }
        }
        self.images.done(done);
        self.fx.server_changed();
        let rooms = self.servers.iter().filter(|e| e.room.is_some());
        self.fx.chats_changed(rooms.map(|e| e.saved.key));
        self.reconcile();
    }

    /// Ends the messages that cannot go: a line fails, and an image
    /// setting says it was not saved.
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
        | ServerMsg::Page { .. } = msg
        {
            if e.on_chat(msg, &mut self.lines, &mut self.fx) {
                self.flush(key);
            }
            return;
        }
        let Entry {
            saved,
            conn: Conn::Online(s),
            room: Some(room),
            want,
            lists,
            messages,
            started,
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
        // A message that names a blob again asks for it again.
        let named: Vec<Hash> = match &msg {
            ServerMsg::Joined(user) => user.avatar.into_iter().collect(),
            ServerMsg::Avatar { avatar, .. } => avatar.iter().copied().collect(),
            ServerMsg::Server(info) => (info.icon.iter())
                .chain(info.channels.iter().filter_map(|c| c.icon.as_ref()))
                .copied()
                .collect(),
            _ => Vec::new(),
        };
        s.outbox.renew(named);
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
                if saved.title != title {
                    saved.title = title;
                    self.fx.write(Write::Server(saved.clone()));
                }
                messages.forget_gone(room, &mut self.fx);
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
            | ServerMsg::Denied(_)) => {
                let own_admin = match msg {
                    ServerMsg::Admin { id: who, admin } if who == me => Some(admin),
                    _ => None,
                };
                let own_state = matches!(msg, ServerMsg::State { id: who, .. } if who == me);
                noticed = room.on_msg(key, msg, lists, &mut self.voices, id, now, &mut self.fx);
                // The token saved for a `Redeem` did its work.
                if own_admin == Some(true) && saved.invite.take().is_some() {
                    self.fx.write(Write::Server(saved.clone()));
                }
                // Which invites the server lists goes by this user's role.
                if own_admin.is_some() && lists.asked_invites() {
                    self.fx.send(key, ClientMsg::Invites);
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
            | ServerMsg::ShareRefused(_)) => {
                noticed = (self.shares).on_msg(key, msg, room, started, &mut s.shares, id, now);
            }
            // Kept by the link, whose lanes they are.
            ServerMsg::Lane { .. }
            | ServerMsg::Candidates { .. }
            | ServerMsg::LaneClosed(_)
            | ServerMsg::Relayed(_)
            | ServerMsg::RelayFull(_) => {}
        }
        if noticed {
            self.next_notice += 1;
        }
    }

    /// Keeps the message, shown at once as sending, and sends it, only
    /// while this user is in `channel`, and the server will put it
    /// there: a move on its way would take it to the next channel. With
    /// the link down it is kept as failed. The text goes as
    /// `chat_text_within` makes it.
    pub fn say(&mut self, key: ServerKey, channel: ChannelId, text: &str) -> Sent {
        let text = chat_text_within(text, MAX_CHAT_CHARS)?;
        self.say_now(key, channel, text, None, None)
    }

    /// Keeps what the user chose as a message of its own: a picture if
    /// the core can make one of it, else a file under the name `chat_file`
    /// makes. The core makes it off its thread, and the user may move
    /// meanwhile, so the answer comes later.
    pub fn attach(
        &mut self,
        key: ServerKey,
        channel: ChannelId,
        name: String,
        source: Source,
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
        };
        Answer::Later(self.images.make(job, source, &mut self.fx))
    }

    /// Whether a message to `channel` may be kept now: with no room there
    /// is no channel to say it in.
    fn here(&self, key: ServerKey, channel: ChannelId) -> Sent {
        let e = self.servers.iter().find(|e| e.saved.key == key);
        let Some(room) = e.and_then(|e| e.room.as_ref()) else {
            return Err(NotSent::NotHere);
        };
        let sent = (e.unwrap().conn.session()).is_none_or(|c| c.presence.channel() == channel);
        match room.here() == channel && sent {
            true => Ok(()),
            false => Err(NotSent::NotHere),
        }
    }

    fn say_now(
        &mut self,
        key: ServerKey,
        channel: ChannelId,
        text: String,
        image: Option<Picture>,
        file: Option<ChatFile>,
    ) -> Sent {
        self.here(key, channel)?;
        let e = entry(&mut self.servers, key).unwrap();
        let mentions = chat::mentions(&text, &e.people());
        let me = &e.room.as_ref().unwrap().me().user;
        let line = messages::own(&mut self.lines, me, text, mentions, image, file);
        let outbox = e.conn.session_mut().map(|c| &mut c.outbox);
        e.messages.say(key, channel, line, outbox, &mut self.fx);
        self.flush(key);
        Ok(())
    }

    /// Sends a failed message again, in the channel it was written for,
    /// if the user is there.
    fn resend(&mut self, id: i64) {
        let Some(e) = self.servers.iter_mut().find(|e| e.messages.holds(id)) else {
            return;
        };
        let (Some(_), Some(c)) = (&e.room, e.conn.session_mut()) else {
            return;
        };
        let key = e.saved.key;
        if e.messages.resend(key, id, c, &mut self.fx) {
            self.flush(key);
        }
    }

    /// Sends what in the outbox may go, and starts the uploads the rest
    /// wait for. A line goes only to the channel it was written for, which
    /// the user may have left meanwhile; there it fails, as does a message
    /// whose blob the cache lost.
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
        let (here, chats, cache) = (c.presence.channel(), messages.chats(), self.images.cache());
        let (unsent, avatars) = (c.outbox).flush(key, here, chats, room, cache, &mut self.fx);
        self.images.sent(key, &avatars);
        self.unsent(key, unsent);
    }

    /// What the job's image made, or why it made nothing. For a chat
    /// message, the answer `say` left for later.
    pub fn made(&mut self, job: u64, made: Result<Made, ImageError>) -> Option<Sent> {
        let job = self.images.made(job, &mut self.fx)?;
        let answer = match (job, made) {
            // A later change made it moot.
            (None, _) => None,
            // Neither a picture nor within `MAX_FILE`, or not read or kept.
            (Some(Job::Attach { .. }), Err(e)) => Some(Err(match e {
                ImageError::TooLarge => NotSent::TooLarge,
                ImageError::Unreadable => NotSent::Unreadable,
                ImageError::NotSaved => NotSent::NotSaved,
            })),
            (Some(_), Err(e)) => {
                self.fx.answer(Update::BadImage(e));
                None
            }
            (
                Some(Job::Attach {
                    server, channel, ..
                }),
                Ok(Made::Picture(picture, [full, thumb])),
            ) => {
                self.save(picture.full, Content::Bytes(full));
                self.save(picture.thumb, Content::Bytes(thumb));
                Some(self.say_now(server, channel, String::new(), Some(picture), None))
            }
            (
                Some(Job::Attach {
                    server,
                    channel,
                    name,
                }),
                Ok(Made::File(hash, content)),
            ) => {
                let file = chat_file(&name, hash, content.len(), MAX_FILE);
                if file.is_ok() {
                    self.save(hash, content);
                }
                Some(file.and_then(|f| self.say_now(server, channel, String::new(), None, Some(f))))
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

    /// Keeps the image or file in the cache, written off the core's thread.
    fn save(&mut self, hash: Hash, content: Content) {
        self.images.save(hash, content, &mut self.fx);
    }

    /// An avatar made for `scope`: it becomes the setting at once if no
    /// online server takes it, else once each of them stored it.
    fn new_avatar(&mut self, scope: Option<ServerKey>, hash: Hash) {
        let own = |e: &Entry| e.saved.avatar.is_some();
        let waiting: Vec<_> = (self.servers.iter())
            .filter(|e| e.conn.session().is_some())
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

    /// Lets the files go that no block names, once over the quota.
    fn evict(&mut self) {
        if !self.images.over() {
            return;
        }
        let pinned = self.pinned();
        self.images.evict(&pinned, &mut self.fx);
    }

    /// The images a block names, or may name at once, and this user's own,
    /// which no server may have yet.
    fn pinned(&self) -> HashSet<Hash> {
        let mut pins: HashSet<Hash> = self.prefs.avatar.into_iter().collect();
        pins.extend(self.images.pending_hashes());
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
                pins.extend(r.members.iter().filter_map(|m| m.user.avatar));
                r.here()
            });
            pins.extend(e.messages.pins(here));
        }
        pins
    }

    /// Expires notices, share problems, device holds and the waits of
    /// watches, and starts the retries that are due.
    pub fn on_time(&mut self, now: Instant) {
        if let Some((key, gone)) = self.shares.wait_over(now) {
            if let Some(room) = entry(&mut self.servers, key).and_then(|e| e.room.as_mut()) {
                gone.stopped(room, self.next_notice, now);
                self.next_notice += 1;
            }
            self.fx.server_changed();
        }
        for e in &mut self.servers {
            e.expire_hold(now);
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
        let waits = self.shares.wait_until();
        (notices
            .chain(problems)
            .chain(retries)
            .chain(holds)
            .chain(waits)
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

    /// The media's speaker for a voice datagram from this link.
    pub fn speaker(&self, key: ServerKey, link: u64, voice: VoiceId) -> Option<u32> {
        let e = self.servers.iter().find(|e| e.saved.key == key)?;
        if e.conn.session()?.link != link {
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

    /// The media's speaker for the sound of the share this link watches.
    pub fn share_speaker(&self, key: ServerKey, link: u64) -> Option<u32> {
        let e = self.servers.iter().find(|e| e.saved.key == key)?;
        if e.conn.session()?.link != link {
            return None;
        }
        e.room.as_ref()?.shares.sound
    }

    /// Where the microphone's packets go: the active server, once it has
    /// echoed every state and move sent. Then it holds the user unmuted in
    /// the channel they chose, so it relays the packets to the people
    /// they expect. A server that holds the user silenced relays none.
    pub fn uplink(&self) -> Option<ServerKey> {
        let key = self.prefs.active?;
        let e = self.servers.iter().find(|e| e.saved.key == key)?;
        let settled = e.conn.session().is_some_and(|c| c.presence.settled());
        let silenced = (e.room.as_ref()).is_some_and(|r| r.me().user.silenced);
        (settled && !self.prefs.mic.muted() && !silenced).then_some(key)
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
            talk_key: self.keys.talk_key,
            ..self.prefs.clone()
        }));
    }

    /// What to keep since the last call, in order.
    pub fn take_writes(&mut self) -> Vec<Write> {
        self.fx.take_writes()
    }

    /// Hangs up `key` and drops it from the list, with what the window
    /// was told of it; returns where it was. The caller says what the
    /// store does with it.
    fn forget(&mut self, key: ServerKey) -> Option<usize> {
        let at = self.servers.iter().position(|e| e.saved.key == key)?;
        let asked = self.servers[at].lists.asked_members();
        self.servers[at].hang(&mut self.shares, &mut self.fx);
        self.servers.retain(|e| e.saved.key != key);
        self.shown.forget_members(key);
        if asked {
            self.fx.members_changed(key);
        }
        if self.prefs.active == Some(key) {
            self.prefs.active = None;
            self.save_settings();
        }
        Some(at)
    }

    /// The server trusted again, now under the key it proved: a new
    /// server without the old one's chat, in its place in the list. A key
    /// already saved keeps its own place, and the old server goes.
    fn replace(&mut self, old: ServerKey, key: ServerKey, addr: &str) {
        let Some(at) = self.forget(old) else { return };
        if entry(&mut self.servers, key).is_some() {
            self.fx.write(Write::RemoveServer(old));
            return;
        }
        let saved = Saved::new(key, addr.to_owned());
        self.servers.insert(at, Entry::new(saved));
        self.fx.write(Write::Rekey { old, new: key });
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
        let (muted, deafened) = (self.prefs.mic.muted(), self.prefs.mic.sound_off());
        for (e, want_avatar) in self.servers.iter_mut().zip(wants) {
            let key = e.saved.key;
            used.extend(e.saved.avatar);
            let Some(Session {
                presence,
                shares,
                outbox,
                ..
            }) = e.conn.session_mut()
            else {
                continue;
            };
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
                    .map(|h| (h, Purpose::Avatar));
                let opened = e.asked.opened().map(|h| (h, Purpose::Full));
                let files = e.asked.files().map(|h| (h, Purpose::File));
                // Shown, so used: each is fetched, or touched.
                for (blob, purpose) in faces.chain(thumbs).chain(opened).chain(files) {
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
            };
            presence.reconcile(key, name, state, want, &mut self.fx);
        }
        for blob in used {
            self.images.touch(blob, &mut self.fx);
        }
        let online: Vec<_> = (self.servers.iter())
            .filter(|e| e.conn.session().is_some())
            .map(|e| e.saved.key)
            .collect();
        for key in online {
            self.flush(key);
        }
        self.settle_avatars();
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
}

impl Entry {
    fn new(saved: Saved) -> Self {
        Self {
            saved,
            conn: Conn::Off,
            room: None,
            want: Want::First,
            messages: messages::Messages::default(),
            lists: admin::Lists::default(),
            asked: images::Asked::default(),
            device_until: None,
            started: shares::Starts::default(),
        }
    }

    /// Who this user may mention: everyone online, by the name they have
    /// now, and the members the server last listed who are not.
    fn people(&self) -> Vec<chat::Person<'_>> {
        let online = self.room.iter().flat_map(|r| &r.members);
        let mut people: Vec<_> = online.map(|m| (m.user.id, m.user.name.as_str())).collect();
        for m in self.lists.list().into_iter().flatten() {
            if !people.iter().any(|(id, _)| *id == m.id) {
                people.push((m.id, m.name.as_str()));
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

impl Model {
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
