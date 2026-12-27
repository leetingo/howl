//! What the core takes from a front end and what it gives back: plain Rust
//! data, which an app may also clone and compare.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use howl_audio::trigger::{Access, Bindings, Hotkey, Trigger};
pub use howl_audio::{
    Cue, Device as AudioDevice, DeviceError as AudioError, DeviceEvent as AudioEvent, DeviceKind,
    DeviceName, Direction as AudioDirection, LEVEL_FLOOR, MicLevel, Playback as AudioPlayback,
    Threshold,
};
pub use howl_proto::{
    Availability, Ban, BanTarget, ChannelId, Color, Command, DEFAULT_RELAY_BITRATE, Denied,
    Excerpt, ExtensionInfo, Hash, Invite, InviteInfo, Invoke, MemberInfo, Mention, PING_INTERVAL,
    Presence, Quote, RELAY_BITRATES, Reach, RecalledBy, Scopes, ServerKey, ShareId, ShareKind,
    Spot, Sticker, Token, UserId, Version, Via, VoiceQuality, command_char, invoked,
    relay_bitrates,
};
use unicode_normalization::UnicodeNormalization;

/// A request from the front end. A setting or a switch states a goal,
/// not a toggle, so sending it twice changes nothing more. A chat
/// message goes by `Client::say`, which answers whether the core kept it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Saves a server, or updates the one with this key; a new address
    /// applies from the next connection. Until the server gives its own
    /// name, it goes by the host of its address. The invite goes with each
    /// connection until a login that carries it succeeds, or until the
    /// server makes this user an admin; `None` keeps one saved before. A session already online uses the invite at once,
    /// so an admin invite makes the member an admin. Enters `channel` after
    /// joining, or at once if online; with none, or one the server lacks,
    /// the first one.
    AddServer {
        key: ServerKey,
        addr: String,
        invite: Option<Token>,
        channel: Option<String>,
    },
    /// Trust on first use: learns the key of the server at `addr`, which
    /// `dial_addr` reads, with one handshake, and saves the server with
    /// it as `AddServer` does, without an invite. Once the key is known,
    /// `name` applies as `JoinName` does, before the server connects and
    /// takes the microphone, as the user chose it. Every later link
    /// expects that key. The answer is the `Update::Added` with the same
    /// `request`; a server not reached is not saved.
    AddAddress {
        addr: String,
        channel: Option<String>,
        name: Option<String>,
        request: u64,
    },
    /// 重新信任 on a saved server: learns the key at its address as
    /// `AddAddress` does. Once the handshake proves another key, the server
    /// and its chat are forgotten and the server is saved under the new
    /// key, with the user's own name and avatar there, and `name` applies
    /// as `JoinName` does; then it connects and takes the microphone. Until
    /// then, and after a handshake that fails, the server stays as it was.
    /// The answer is the `Update::Added` with the same `request`.
    TrustAgain {
        server: ServerKey,
        name: Option<String>,
        request: u64,
    },
    /// Disconnects the server and forgets it and its chat.
    RemoveServer(ServerKey),
    /// Connects, and reconnects whenever the link fails, until `Disconnect`
    /// or a refusal.
    Connect(ServerKey),
    Disconnect(ServerKey),
    /// The server the microphone goes to, any saved one. While it is not
    /// online the microphone goes nowhere; the core never picks another.
    SetActive(ServerKey),
    /// Moves to a channel of the room shown, and back to it after each
    /// reconnect. The chat shows that channel. Out of voice, the user
    /// stays out of it.
    Join {
        server: ServerKey,
        channel: ChannelId,
    },
    /// Leaves the voice of `server` and stays online there, in the same
    /// channel, to read and write its chat: the server relays no voice
    /// from or to this user, and their share and watch there end. With no
    /// other call the audio device closes. Its sound stops here at once.
    /// It holds through dropped links and restarts until the user's own
    /// `Disconnect`, or a refusal, ends the session. Only where
    /// `Room::presence` holds.
    LeaveVoice(ServerKey),
    /// Moves to `channel`, as `Join` does, and back into its voice.
    JoinVoice {
        server: ServerKey,
        channel: ChannelId,
    },
    /// What this user tells everyone of whether to reach them, on every
    /// server where `Room::presence` holds. Saved in the store.
    SetAvailability(Availability),
    /// The line shown with the availability, or `None` for none. One that
    /// fails `valid_name` changes nothing. Saved in the store.
    SetNote(Option<String>),
    /// No input reached the device for a while, or input came back: while
    /// idle, an availability of `Online` goes out as `Away`. Not kept.
    SetIdle(bool),
    /// Whether everyone sees which game this user plays, on every server
    /// that knows of games (wire revision 6). Off, each server hears at
    /// once that they play nothing. Saved in the store.
    SetShareGame(bool),
    /// The game this device runs now, or `None` for none. Its names go to
    /// the servers at once, and its pictures once they are there, on each
    /// server that knows of them (wire revision 10). It changes nothing
    /// while `Settings::share_game` is off. Not kept.
    SetPlaying(Option<Game>),
    SetMuted(bool),
    /// Sound off also mutes; sound on brings the microphone back as it was.
    SetSoundOff(bool),
    /// Forgets a failed message.
    Discard(i64),
    /// Recalls the message of this id for everyone, while its server is
    /// online and `Message::may_recall` lets this user: offline nothing
    /// goes, now or later. The message shows as recalled once the server
    /// says so; one it refuses gives a notice.
    Recall(i64),
    /// How loud this user plays on every server. `db` is clamped to
    /// `MIN_DB..=MAX_DB`.
    SetVolume {
        user: UserId,
        volume: Volume,
    },
    /// The name for every server without a name of its own. An online
    /// server gets it at once if `valid_name` holds, else at the next
    /// connection, which then fails.
    SetName(String),
    /// This server's own name for the user, or `None` for the global one;
    /// it applies as `SetName` does.
    SetServerName {
        server: ServerKey,
        name: Option<String>,
    },
    /// The name the user gave as they join `server`: it becomes the
    /// server's own name where the server has one, else the global name.
    /// The global name on a server with a name of its own drops that one.
    JoinName {
        server: ServerKey,
        name: String,
    },
    /// The avatar for every server without one of its own, for `server`
    /// `None`, else this server's own. The core makes it from the middle
    /// square of `image`, any picture `Client::attach` takes; `None`
    /// removes it, and this server then shows the global one. A new avatar
    /// becomes the setting once every online server it applies to stored
    /// it, the others get it at their next connection; one not stored
    /// leaves the setting as it was, with `ImageError::NotSaved`.
    SetAvatar {
        server: Option<ServerKey>,
        image: Option<Vec<u8>>,
    },
    /// Fetches a picture of this server's chat at its full size, which
    /// the core does not fetch by itself.
    OpenImage {
        server: ServerKey,
        image: Hash,
    },
    /// Fetches a file of this server's chat, which the core does not fetch
    /// by itself, and answers with `Update::Fetched`, whatever channel the
    /// user is in by then.
    FetchFile {
        server: ServerKey,
        file: Hash,
    },
    /// The user opened the stickers they may send or manage on `server`:
    /// the files of its set, which the core does not fetch by itself, come
    /// to this device from now on, while it has a room, and those of
    /// 我的表情 are made ready.
    OpenStickers(ServerKey),
    /// Takes a sticker out of 我的表情. `Client::add_sticker` adds one.
    RemoveSticker(Hash),
    /// Asks the server for the page of the chat shown before its oldest
    /// message, while `Chat::older` is `More`.
    Older(ServerKey),
    /// The chat of `server` shows `channel`, any one this user may read,
    /// wherever this user is; `None` shows this user's own channel.
    ViewChat {
        server: ServerKey,
        channel: Option<ChannelId>,
    },
    /// This user saw the news that `share` started: `Started::read`.
    ReadStart {
        server: ServerKey,
        share: ShareId,
    },
    /// This user read the channel up to the message `seq`, or up to its
    /// newest for a larger one. The mark goes to the server, which gives it
    /// to this user's other devices.
    Read {
        server: ServerKey,
        channel: ChannelId,
        seq: u64,
    },
    /// The network changed or the device woke: every link waiting to retry
    /// or still dialing starts again now, unless a change did so since its
    /// last wait ran its course. One online must hear from its server
    /// within 3 s, or it drops and starts again.
    NetworkChanged,
    /// The app is in the background, or back in front. A camera share
    /// pauses there, as the system stops the camera of an app it cannot
    /// see; its watchers wait for it. The drafts go to the store at once, as
    /// the system may end the app there without a word.
    Background(bool),
    /// Chooses the input device by UID; `None` follows the system default.
    SetInputDevice(Option<String>),
    /// Chooses the output device by UID; `None` follows the system default.
    SetOutputDevice(Option<String>),
    /// Whether RNNoise removes background noise from the microphone.
    SetDenoise(bool),
    /// Whether the speaker's echo is removed from the microphone.
    SetEchoCancel(bool),
    /// Whether short sounds mark what happens in a call.
    SetCues(bool),
    /// Whether a new message shows a system notification.
    SetNotify(bool),
    /// Refreshes the platform's available audio device lists without opening a
    /// duplex stream (used by settings while not in a channel).
    RefreshAudio,
    SetTransmit(Transmit),
    /// How loud speech must be for the voice gate to open; a level
    /// outside `LEVEL_FLOOR` to 0 is moved within it.
    SetThreshold(Threshold),
    /// A page shows the microphone's meter, or no longer does. While one
    /// does, the device stays open out of a call, the muted microphone is
    /// rated too, and `Update::Meter` comes up to 25 times a second.
    Meter(bool),
    /// Starts or ends 试音. It starts only while a meter runs and
    /// `Audio::mic_test` is not `Blocked`. At `MicTest::Ask`, the front end
    /// asks the user first.
    MicTest(bool),
    /// Binds the hotkey, or with `None` unbinds it, as `Bindings::set`
    /// does: a trigger another hotkey has moves to this one. It ends a
    /// capture.
    SetKey(Hotkey, Option<Trigger>),
    /// While `Some`, the next key or button the user presses binds this
    /// hotkey; Escape ends the capture and binds nothing. Where the
    /// system has not asked the user for access yet (macOS), a capture
    /// asks.
    CaptureKey(Option<Hotkey>),
    /// Asks the system to let Howl see keys pressed in other apps, where
    /// it asks the user (macOS), and only while a listener runs.
    RequestKeyAccess,
    /// The talk button on screen is down. It talks in the key mode only;
    /// the front end sends `false` also when the button loses the pointer
    /// or the app goes to the background.
    Talk(bool),
    /// Asks an online server for an invite link that stays open for
    /// `days` days, clamped to what a server takes; the answer is the
    /// `Update::Invite` with the same `request`. A member gets their one
    /// link, open now for `days` days at least; an admin link is a new one
    /// that lets one admin in. A server whose link dropped, also after the
    /// request and before its answer, gets it once its next session starts,
    /// if it starts within the hold of the drop, 3 s; else the room's
    /// notice says it went nowhere, and no answer comes. One not connected
    /// gets none.
    CreateInvite {
        server: ServerKey,
        days: u8,
        admin: bool,
        request: u64,
    },
    /// Asks an online server for its members: every one for an admin, and
    /// those online for anyone else. They arrive as `Update::Members`, and
    /// again as this user's role changes. The core asks again at each new session for
    /// each list asked for once (`ListMembers`, `ListBans`, `ListInvites`
    /// and `ListExtensions`): a list open through a dropped link may have
    /// lost its answer. It asks for the bans only while this user is an
    /// admin.
    ListMembers(ServerKey),
    /// Asks an online server for its bans; they arrive as `Update::Bans`.
    ListBans(ServerKey),
    /// Asks an online server for the invites still open that this user
    /// sees: their own, and an admin's every one. They arrive as
    /// `Update::Invites`, and again as this user's role changes.
    ListInvites(ServerKey),
    /// Ends an invite still open that this user sees, as `ListInvites`
    /// says; the server answers with the invites left, as
    /// `Update::Invites`.
    RevokeInvite {
        server: ServerKey,
        token: Token,
    },
    /// Asks an online server for its extensions, which every member sees;
    /// they arrive as `Update::Extensions`, and again whenever one
    /// registers, changes, comes, goes or is removed. The core asks again
    /// at each new session once asked. A server without
    /// `Room::extensions` has none and gets nothing.
    ListExtensions(ServerKey),
    /// Asks an online server for a link that lets one extension register
    /// within a day (admins only); the answer is the
    /// `Update::ExtensionLink` with the same `request`. It goes as
    /// `CreateInvite` does, and only to a server with `Room::extensions`.
    CreateExtensionLink {
        server: ServerKey,
        request: u64,
    },
    /// A change only an admin may make. A server that does not allow it
    /// says so in a notice. Asked after the server's link dropped, it goes
    /// as `CreateInvite` does, and so does `RevokeInvite`; one asked
    /// before does not go again.
    Admin {
        server: ServerKey,
        change: AdminChange,
    },
    /// Shares `source` with `channel` on `server`, the channel where the
    /// user asked to share, until `StopShare`, a move to another channel,
    /// or leaving the server; after a dropped link it shares again once
    /// back in that channel. It does nothing unless `channel` is where the
    /// room holds this user now, or where a move of theirs goes
    /// (`Room::going`), so a pick that comes after a move or after leaving
    /// the call shares nowhere. One share at a time: a share on
    /// one server ends the share on any other. A channel that has
    /// `MAX_SHARES` takes no other, which ends the goal.
    Share {
        server: ServerKey,
        channel: ChannelId,
        source: ShareSource,
    },
    /// Ends this user's share on the server, also while its link is down.
    StopShare(ServerKey),
    /// Watches the share on `server` until `None`, a move to another
    /// channel, leaving the server, or the end of that share; after a
    /// dropped link it watches again once back. A share that does not run
    /// in this user's channel is not watched. One share at a time, on any
    /// server; a refusal ends the goal.
    Watch {
        server: ServerKey,
        share: Option<ShareId>,
    },
    /// The largest picture this user's shares send, from now on: a share
    /// that runs starts its encoder again at the new size.
    ShareQuality(ShareQuality),
    /// The pictures a second this user's shares send, from now on, at
    /// most what the device makes: a share that runs starts its encoder
    /// again.
    ShareFps(ShareFps),
    /// The most bits a second this user's shares send, from now on: a
    /// share that runs starts its encoder again. A slow path still sends
    /// less.
    ShareBitrate(ShareBitrate),
    /// The layer of the watched share on `server` this user sees, by its
    /// place in `WatchLayers::offered`; `None` is the largest the path
    /// carries. The choice is that layer's size, also as the sharer
    /// offers others. A new watch starts at `None`.
    WatchLayer {
        server: ServerKey,
        layer: Option<u8>,
    },
    /// Moves where the watched share on `server` plays: `Room::playback`
    /// says where. A new watch starts live.
    Transport {
        server: ServerKey,
        transport: Transport,
    },
    /// Whether the front end shows the picture of the share this user
    /// watches; on at first, and not kept. While off, the watch goes on
    /// with its sound alone, and its sharer sends no picture, or its
    /// smallest if it is too old for that. On again, the picture comes
    /// live from a keyframe, or a paused watch shows its place.
    ShowWatch(bool),
    /// Whether `Update::Stats` comes, once a second, for each server with
    /// a share this user sends or watches. Not kept.
    ShowStats(bool),
    /// How loud the sound of a watched share plays, on every server. Saved
    /// in the store.
    SetShareVolume(Volume),
    /// Whether this user's share carries the sound of what it shows, now
    /// and for later shares, where the device has it (`CanShare::sound`).
    /// On at first; saved in the store.
    SetShareSound(bool),
    /// Whether the device's preview screen (`Shows::Preview`) shows this
    /// user's own share, its top layer as it goes out, beside any watch, while
    /// the user shares on any server. It keeps the share's encoder running
    /// with no watcher. Off at first; not kept.
    Preview(bool),
}

/// What a share shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareSource {
    /// A window, by its window server number.
    Window(u32),
    /// A whole display, by the number its device lists it with; a phone's
    /// own screen, by its pick's number.
    Screen(u32),
    Camera(Lens),
    /// Moving test pictures, each stamped with its frame number and time.
    #[cfg(feature = "measure")]
    Test {
        width: u32,
        height: u32,
        fps: u32,
    },
}

impl ShareSource {
    pub fn kind(&self) -> ShareKind {
        match self {
            Self::Window(_) => ShareKind::Window,
            Self::Screen(_) => ShareKind::Screen,
            Self::Camera(_) => ShareKind::Camera,
            #[cfg(feature = "measure")]
            Self::Test { .. } => ShareKind::Screen,
        }
    }
}

/// A phone's camera.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lens {
    Front,
    Back,
}

/// A share, from its start to its end, as the server states it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sharing {
    pub id: ShareId,
    /// Where it runs: its sharer's channel. A move ends it.
    pub channel: ChannelId,
    pub kind: ShareKind,
    /// Sends no pictures for now; its watchers keep watching.
    pub paused: bool,
    /// It has as many watchers as it may: the server refuses another.
    pub full: bool,
}

/// What the sharer picked in the system's picker, with its size in
/// pixels then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    pub source: ShareSource,
    pub width: u32,
    pub height: u32,
}

/// The largest picture this user's shares send. The bitrate follows the
/// size the encoder makes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShareQuality {
    /// The source's own size.
    Original,
    #[default]
    P1080,
    P720,
}

impl ShareQuality {
    pub const ALL: [ShareQuality; 3] = [
        ShareQuality::Original,
        ShareQuality::P1080,
        ShareQuality::P720,
    ];

    /// The 16:9 box a share's picture is scaled down to fit, in pixels;
    /// `None` for the source's own size.
    pub fn largest(self) -> Option<(u32, u32)> {
        let lines = match self {
            ShareQuality::Original => return None,
            ShareQuality::P1080 => 1080,
            ShareQuality::P720 => 720,
        };
        Some((lines * 16 / 9, lines))
    }

    /// The smaller of the two.
    pub(crate) fn at_most(self, other: Self) -> Self {
        let rank = |q| Self::ALL.iter().position(|a| *a == q);
        if rank(self) >= rank(other) {
            self
        } else {
            other
        }
    }

    /// Whether a share of a `width` x `height` source comes out smaller at
    /// this quality: one that would not is the same as `Original`.
    pub fn shrinks(self, width: u32, height: u32) -> bool {
        (self.largest()).is_some_and(|most| !fits((width, height), most))
    }
}

/// Whether a picture of `size` fits within the box `most`, either way up.
pub(crate) fn fits(size: (u32, u32), most: (u32, u32)) -> bool {
    let (long, short) = (size.0.max(size.1), size.0.min(size.1));
    long <= most.0.max(most.1) && short <= most.0.min(most.1)
}

/// The pictures a second this user's shares send.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShareFps {
    F15,
    F30,
    #[default]
    F60,
    /// Only where the device makes it: `Video::most_fps`.
    F120,
}

impl ShareFps {
    pub const ALL: [ShareFps; 4] = [ShareFps::F15, ShareFps::F30, ShareFps::F60, ShareFps::F120];

    pub fn fps(self) -> u32 {
        match self {
            ShareFps::F15 => 15,
            ShareFps::F30 => 30,
            ShareFps::F60 => 60,
            ShareFps::F120 => 120,
        }
    }
}

/// The most bits a second this user's shares send, for the largest
/// layer; each smaller one gets its share by its pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShareBitrate {
    /// What the picture's size and frame rate are given: 8 Mbit/s at
    /// 1080p and 60 fps.
    #[default]
    Auto,
    M2,
    M4,
    M8,
    M16,
    M30,
}

impl ShareBitrate {
    pub const ALL: [ShareBitrate; 6] = [
        ShareBitrate::Auto,
        ShareBitrate::M2,
        ShareBitrate::M4,
        ShareBitrate::M8,
        ShareBitrate::M16,
        ShareBitrate::M30,
    ];

    /// In Mbit/s; `None` for `Auto`.
    pub fn mbps(self) -> Option<u32> {
        match self {
            ShareBitrate::Auto => None,
            ShareBitrate::M2 => Some(2),
            ShareBitrate::M4 => Some(4),
            ShareBitrate::M8 => Some(8),
            ShareBitrate::M16 => Some(16),
            ShareBitrate::M30 => Some(30),
        }
    }

    pub fn bps(self) -> Option<u32> {
        self.mbps().map(|m| m * 1_000_000)
    }
}

/// One layer a watched share is sent in: its picture's size in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShareLayer {
    pub width: u32,
    pub height: u32,
}

/// The layers of the share this user watches on a server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WatchLayers {
    /// Largest first, as the sharer offers them; empty until it does.
    pub offered: Vec<ShareLayer>,
    /// The one this user sees now, by its place in `offered`.
    pub getting: Option<u8>,
    /// The one this user chose, by its place in `offered`, or where the
    /// sharer no longer offers that size, the one that comes in its place;
    /// `None` is the largest the path carries.
    pub chosen: Option<u8>,
}

/// The furthest behind live a watch plays, in seconds.
pub const MAX_REACH: u32 = 60;

/// What the user does to where the watched share plays, as a remote's
/// keys and its progress line do. Where the app's `Video::rewinds`, the
/// device keeps up to the last minute of the share to go back in;
/// elsewhere it does nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// Holds the picture and silences the sound.
    Pause,
    Play,
    /// 10 s back, at most to the oldest place kept.
    Back,
    /// 10 s on; a step that would end under a second behind live goes
    /// live.
    Forward,
    Live,
    /// To this many seconds behind live, at most to the oldest place
    /// kept; 0 is `Live`. A held picture stays held at the new place.
    To(u32),
}

/// Where the share this user watches plays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Playback {
    /// As it comes.
    #[default]
    Live,
    /// This many seconds behind live, rounded up, at most a minute.
    Behind { seconds: u32, paused: bool },
}

/// What one second of a share came to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sample {
    pub fps: u32,
    /// In bits per second.
    pub bitrate: u32,
}

/// The newest `Sample`s a share's stats keep: a minute of them.
pub const STATS_HISTORY: usize = 60;

/// What happened on a server's link, at `at_ms` by this device's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkMark {
    /// A ping came back after `rtt_ms`. Since the mark before, the server
    /// sent this device `due` voice datagrams, and `lost` of them never
    /// came, before FEC restored any. Only the server's way to this
    /// device: the server numbers what it sends each listener.
    Pong {
        at_ms: u64,
        rtt_ms: u16,
        due: u32,
        lost: u32,
    },
    /// The online link dropped: it was down until the next `Pong`.
    Dropped { at_ms: u64 },
}

impl LinkMark {
    pub fn at_ms(self) -> u64 {
        match self {
            LinkMark::Pong { at_ms, .. } | LinkMark::Dropped { at_ms } => at_ms,
        }
    }

    pub fn rtt_ms(self) -> Option<u16> {
        match self {
            LinkMark::Pong { rtt_ms, .. } => Some(rtt_ms),
            LinkMark::Dropped { .. } => None,
        }
    }
}

/// The newest `LinkMark`s a server keeps: an hour of pings.
pub const LINK_HISTORY: usize = 360;

/// The share this user watches on a server, over the last second.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchStats {
    pub sharer: UserId,
    /// By its place in `WatchLayers::offered`.
    pub layer: Option<u8>,
    pub size: Option<ShareLayer>,
    /// The frames shown.
    pub fps: u32,
    /// What came, in bits per second.
    pub bitrate: u32,
    /// Of the datagrams the sharer sent, those that never came, even
    /// asked for again, per thousand.
    pub loss_permille: u32,
    /// The round trip the sharer measures, in milliseconds.
    pub rtt_ms: Option<u32>,
    /// The path the share comes on; `None` until one opens.
    pub via: Option<Via>,
    /// The best path the sharer's candidates offer, which may not open.
    pub offered: Option<Reach>,
    /// Oldest first, one a second, at most `STATS_HISTORY`, since the
    /// stats were asked for.
    pub history: Vec<Sample>,
}

/// One layer of this user's share, over the last second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayerStats {
    pub size: ShareLayer,
    /// A layer no watcher gets is paused.
    pub running: bool,
    pub fps: u32,
    /// What its encoder made, in bits per second.
    pub bitrate: u32,
}

/// One watcher of this user's share, as `Room::watchers` names them: its
/// lane has a path or still looks for one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatcherStats {
    pub user: UserId,
    /// The layer it gets, by its place in `SendStats::layers`.
    pub layer: Option<u8>,
    /// What its path carries, as the sharer estimates it, in bits per
    /// second.
    pub estimate: u32,
    pub rtt_ms: Option<u32>,
    /// The path it watches on; `None` until one opens.
    pub via: Option<Via>,
    /// The best path the watcher's candidates offer, which may not open.
    pub offered: Option<Reach>,
}

/// This user's share on a server, over the last second.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendStats {
    /// The frames the busiest layer made.
    pub fps: u32,
    /// What all layers made, in bits per second.
    pub bitrate: u32,
    /// Largest first: fewer than the device's most where its hardware
    /// runs fewer encoders at once.
    pub layers: Vec<LayerStats>,
    pub watchers: Vec<WatcherStats>,
    /// As `WatchStats::history`.
    pub history: Vec<Sample>,
}

/// A server's shares this user sends and watches, over the last second.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShareStats {
    pub watch: Option<WatchStats>,
    pub send: Option<SendStats>,
}

/// A screen or a window this device may share, and its size in pixels
/// now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shareable {
    pub source: ShareSource,
    /// The app that shows the window; empty for a screen.
    pub app: String,
    /// The window's title, or the screen's own name; empty where it has
    /// none.
    pub title: String,
    pub width: u32,
    pub height: u32,
    /// The main screen; false for a window.
    pub main: bool,
}

/// One picture of a screen or a window for the app's picker, or of a share
/// for its card: straight RGBA, rows top to bottom with no padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Still {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminChange {
    SetAdmin {
        user: UserId,
        admin: bool,
    },
    /// The member comes back with an invite still open, unless banned.
    Remove(UserId),
    /// Mutes a member for everyone, or lifts it; it lasts across their
    /// sessions.
    Silence {
        user: UserId,
        silenced: bool,
    },
    /// Ends the session of someone online, who stays a member and may
    /// connect again.
    Kick(UserId),
    /// Ignored unless `valid_name` holds.
    ServerName(String),
    /// Made as `Action::SetAvatar` makes an avatar; `None` removes it.
    ServerIcon(Option<Vec<u8>>),
    ChannelIcon {
        channel: ChannelId,
        image: Option<Vec<u8>>,
    },
    ChannelQuality {
        channel: ChannelId,
        quality: VoiceQuality,
    },
    /// Sent only within `Room::relay_ceiling`.
    RelayBitrate(u32),
    /// Whether anyone who has the address becomes a member, without an
    /// invite.
    Open(bool),
    /// Bans the member and ends their membership; with `ip`, also new links
    /// from where they last came. The server answers with its bans, as
    /// `Update::Bans`.
    Ban {
        user: UserId,
        ip: bool,
    },
    /// The server answers with its bans, as `Update::Bans`.
    Unban(BanTarget),
    /// Adds a channel after the others. Ignored unless `valid_name`
    /// holds.
    CreateChannel(String),
    /// Deletes a channel and its chat; the people in it move to the first
    /// channel left.
    DeleteChannel(ChannelId),
    /// Ignored unless `valid_name` holds.
    RenameChannel {
        channel: ChannelId,
        name: String,
    },
    /// Puts the channel before `before`, or after the others for `None`.
    PlaceChannel {
        channel: ChannelId,
        before: Option<ChannelId>,
    },
    /// Moves someone online to a channel.
    MoveUser {
        user: UserId,
        channel: ChannelId,
    },
    /// Grants the extension `scopes`, within what it asks for, and
    /// enables or disables it; a disabled one keeps its grant and may not
    /// connect. `wants` and `name` are what the admin answers of what it
    /// asks for: all of it to approve it, and else only what was answered
    /// before, with the scopes granted now. Sent only to a server with
    /// `Room::extensions`. The news is `Update::Extensions`.
    SetExtension {
        id: UserId,
        scopes: Scopes,
        enabled: bool,
        wants: Scopes,
        name: String,
    },
    /// Takes a sticker out of the server's set; messages with it stay.
    /// `Client::add_sticker` adds one. Sent only with
    /// `Rights::send_stickers`.
    RemoveSticker(Hash),
    /// Removes the extension and its grant: only a new extension link
    /// lets it register again. Sent as `SetExtension` is.
    RemoveExtension(UserId),
}

/// A whole block of the state. The front end replaces its copy of the
/// block, so it never merges changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    /// Every saved server, in the order they were added.
    Servers(Vec<Server>),
    Settings(Settings),
    /// The chat of the channel `Room::viewing` names on `server`; `None`
    /// once the server has no room.
    Chat {
        server: ServerKey,
        chat: Option<Chat>,
    },
    /// The set of stickers of `server`, in its order, or for `None`
    /// 我的表情, newest first. One not told of yet is empty, and a server's
    /// is again once it has no room.
    Stickers {
        server: Option<ServerKey>,
        stickers: Vec<ShownSticker>,
    },
    /// Messages of `server` were recalled, in any channel, now or while this
    /// device was away. It comes before the blocks that show them gone. Not
    /// state: it comes once.
    Recalled {
        server: ServerKey,
        which: Recalled,
        /// The server sent this after the login catch-up.
        live: bool,
    },
    /// The drafts the last run kept, in the first updates. Not state: it
    /// comes once, and not at all for none.
    Drafts(Vec<(ServerKey, ChannelId, Draft)>),
    /// The platform's audio devices, what is running, and any failure.
    Audio(Audio),
    Talk(Talk),
    /// The microphone as the meter shows it, while `Action::Meter` is on
    /// and the level or the gate changed. Not kept.
    Meter(MicLevel),
    /// The server's answer to the `CreateInvite` with this `request`: the
    /// link, or why the server refused it, which the room's notice also
    /// shows. Not state: it comes once, or never where the request says so.
    Invite {
        server: ServerKey,
        request: u64,
        invite: Result<Invite, Denied>,
    },
    /// The server's member list, refreshed after reconnect. Live events
    /// keep names and roles current, and `seen` of one who leaves; a new
    /// member comes only with the server's list, which the core asks for
    /// as an admin hears of them. Empty once the server is removed, if
    /// the front end asked for this server's members.
    Members {
        server: ServerKey,
        members: Vec<MemberInfo>,
    },
    /// The answer to the `AddAddress` with this `request`: the key of the
    /// server saved, or why no handshake reached it. Not state: it comes
    /// once.
    Added {
        request: u64,
        server: Result<ServerKey, Failure>,
    },
    /// The server's bans, as it answered a ban request or `ListBans`,
    /// also one asked again at a new session. Not state: it comes with
    /// each answer.
    Bans {
        server: ServerKey,
        bans: Vec<Ban>,
    },
    /// The invites still open that this user sees, as the server answered
    /// `ListInvites`, one asked again, or `RevokeInvite`. Not state: it
    /// comes with each answer.
    Invites {
        server: ServerKey,
        invites: Vec<InviteInfo>,
    },
    /// The server's extensions, in no set order, as it answered
    /// `ListExtensions` or told a change. Not state: it comes with each.
    Extensions {
        server: ServerKey,
        extensions: Vec<ExtensionInfo>,
    },
    /// The server's answer to the `CreateExtensionLink` with this
    /// `request`: the link, which an extension's runner takes, or why the
    /// server refused it, which the room's notice also shows. Not state: it
    /// comes once, or never, as for `CreateInvite`.
    ExtensionLink {
        server: ServerKey,
        request: u64,
        link: Result<Invite, Denied>,
    },
    /// The core could not use an image the user picked, and changed
    /// nothing. Not state: it comes once.
    BadImage(ImageError),
    /// The answer to each `Action::FetchFile`, whatever chat shows: where
    /// the file is on this device, or why it is not there. Asking again
    /// fetches it again. Not state: it comes once.
    Fetched {
        server: ServerKey,
        file: Hash,
        got: Result<PathBuf, Unfetched>,
    },
    /// Once a second while `Action::ShowStats` is on, for each server
    /// with a share this user sends or watches. Not state: each replaces
    /// the last.
    Stats {
        server: ServerKey,
        stats: ShareStats,
    },
}

/// What the user typed in a channel and has not sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    /// As typed. The store keeps the first `MAX_DRAFT_CHARS` of it.
    pub text: String,
    /// The bot command the user picked.
    pub command: Option<Invoke>,
    /// The message it answers. A draft may be this alone.
    pub reply: Option<Quote>,
}

/// The most characters of a draft the store keeps. It is far over
/// `MAX_CHAT_CHARS`, so a draft cut here still shows as too long to send
/// after a restart, unless nearly all it kept is white space.
pub const MAX_DRAFT_CHARS: usize = 10 * howl_proto::MAX_CHAT_CHARS;

/// The messages an `Update::Recalled` tells of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recalled {
    These(Vec<(ChannelId, u64)>),
    /// More than the server tells one by one: any message from before this
    /// session may be one.
    Any,
}

impl Recalled {
    /// Whether the message `seq` of `channel` is one, or may be.
    pub fn takes(&self, channel: ChannelId, seq: u64) -> bool {
        match self {
            Recalled::These(all) => all.contains(&(channel, seq)),
            Recalled::Any => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// This user on every server.
    pub me: UserId,
    /// The name for every server without a name of its own.
    pub name: String,
    pub muted: bool,
    /// Nothing plays. Always muted too.
    pub sound_off: bool,
    /// The server the user chose for the microphone, kept until they
    /// choose another or remove it. Every connected server plays.
    pub active: Option<ServerKey>,
    /// The active server once it holds the user unmuted in the channel
    /// chosen: the mic's voice reaches it.
    pub talking_to: Option<ServerKey>,
    /// Chosen input device UID; `None` follows the system default.
    pub input_device: Option<String>,
    /// Chosen output device UID; `None` follows the system default.
    pub output_device: Option<String>,
    /// Whether microphone audio goes out denoised. On by default.
    pub denoise: bool,
    /// Whether the speaker's echo is removed from the microphone. On by
    /// default.
    pub echo_cancel: bool,
    /// Whether short sounds mark what happens in a call. On by default.
    pub cues: bool,
    /// Whether a new message shows a system notification. On by default.
    pub notify: bool,
    /// What this user chose to tell others of whether to reach them.
    /// `Online` by default.
    pub availability: Availability,
    /// The line this user shows with it.
    pub note: Option<String>,
    /// Whether everyone sees which game this user plays. Off by default.
    pub share_game: bool,
    /// The avatar for every server without one of its own.
    pub avatar: Option<Img>,
    pub transmit: Transmit,
    /// How loud speech must be for the voice gate to open.
    pub threshold: Threshold,
    /// The talk key acts in the key mode only; the mute and deafen keys
    /// act in both modes.
    pub keys: Bindings,
    /// The largest picture this user's shares send.
    pub share_quality: ShareQuality,
    pub share_fps: ShareFps,
    pub share_bitrate: ShareBitrate,
    /// How loud the sound of a watched share plays.
    pub share_volume: Volume,
    /// Whether this user's share carries its sound.
    pub share_sound: bool,
    /// Whether the user asked to see their own share: `Action::Preview`.
    pub preview: bool,
}

/// How the open microphone decides when to send.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Transmit {
    /// Whenever it hears speech.
    #[default]
    Voice,
    /// While the talk key or the talk button is down, and 200 ms after.
    Key,
}

/// The hotkeys and the talk button now; not kept.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Talk {
    /// `None` while no listener runs, and until it says. One runs in the
    /// key mode, while a mute or deafen key is bound, and while a capture
    /// waits.
    pub access: Option<Access>,
    /// The next key or button pressed binds this hotkey.
    pub capturing: Option<Hotkey>,
    /// In the key mode, the talk key or the talk button is down and the
    /// microphone sends: the user talks. Muted or between servers, a
    /// press shows nothing.
    pub held: bool,
    /// The bindings of keys this device cannot see, such as Caps Lock on
    /// macOS.
    pub unseen: Bindings,
}

/// What the client's audio device lists, runs on, or failed with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Audio {
    /// Input devices available now; empty where the platform lists none.
    pub inputs: Vec<AudioDevice>,
    /// Output devices (or active route on iOS); empty where the platform lists none.
    pub outputs: Vec<AudioDevice>,
    /// Input device currently running, once audio is up; `None` too while
    /// `error` keeps it out.
    pub active_input: Option<AudioDevice>,
    /// Output device currently running, once audio is up.
    pub active_output: Option<AudioDevice>,
    /// Why audio is stopped or, with an `active_output`, why the speaker
    /// plays without a microphone; until both run.
    pub error: Option<AudioError>,
    /// The user denied the app the microphone: it hears silence while the
    /// speaker plays on.
    pub mic_denied: bool,
    /// The output chosen carries the microphone too, and `inputs` stays
    /// empty: one choice routes the whole call.
    pub output_carries_mic: bool,
    /// A call holds the device: this user is in voice on a server, or its
    /// link dropped less than 30 s ago. Without it a phone may put the app
    /// in the background to sleep, so nothing runs a call there.
    pub call: bool,
    pub mic_test: MicTest,
}

/// 试音: the user hears their own voice as a call would send it, through
/// the meter's microphone. It keeps nothing: it ends with the meter, voice,
/// a device that fails, the app going to the background, or a move to an
/// output that may play into the room.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MicTest {
    /// A press starts it.
    #[default]
    Off,
    /// The output's type does not say whether the microphone hears it, so
    /// the user confirms they wear headphones before a press starts it.
    Ask,
    Running,
    /// It cannot start now, nor run.
    Blocked(MicTestBlock),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicTestBlock {
    /// The user is in voice on a server, which has the microphone.
    InVoice,
    /// The output plays into the room, where the microphone would hear it
    /// and feed back.
    Loudspeaker,
    /// The device failed, or the user took the microphone from the app.
    Device,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    pub key: ServerKey,
    pub addr: String,
    /// The server's name, as an admin set it and the server last told it,
    /// or else the host of `addr`.
    pub label: String,
    /// This server's own name for the user.
    pub name: Option<String>,
    /// This server's own avatar for the user.
    pub avatar: Option<Img>,
    /// The user's color on this server, as it gave it at the last join;
    /// none before the first.
    pub color: Option<Color>,
    pub status: Status,
    /// This user is in its voice while they are on it: false from 离开语音
    /// until they join a voice there or the session ends. Kept across
    /// runs, and known before the room comes.
    pub voice: bool,
    /// The room as last seen online; it stays while the link retries.
    pub room: Option<Room>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Off,
    /// `attempt` counts the failures since the link last held online for
    /// the longest wait, 30 s.
    Connecting {
        attempt: u32,
    },
    Online,
    Retrying {
        attempt: u32,
        /// Milliseconds since the Unix epoch, by this device's clock.
        retry_at_ms: u64,
        error: Failure,
    },
    /// The core does not retry; a `Connect` tries again.
    Refused(Refusal),
}

/// Why a link failed. The core retries after each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The address did not resolve, or nothing there took the connection.
    Unreachable,
    Timeout,
    /// The link broke once online.
    Dropped,
    /// The server broke the protocol, or said this client did.
    Protocol,
    /// The server closed the link, as this client fell too far behind.
    TooSlow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// This identity logged in elsewhere.
    Replaced,
    /// The name is empty, too long or badly formed.
    BadName,
    Full,
    /// The user is not a member, and brought no invite.
    NotMember,
    /// The invite is used up, expired, or unknown.
    BadInvite,
    /// An admin removed the user.
    Removed,
    /// An admin banned the user, or the address they connect from.
    Banned,
    /// An admin ended the user's session; they are still a member, and a
    /// `Connect` brings them back.
    Kicked,
    /// The server's key is not the one saved for it: another server
    /// answers at the address, or the server has a new key. Only
    /// `Action::TrustAgain`, or removing the server and adding it again,
    /// trusts the new key.
    KeyChanged,
    /// The server needs a build of at least `need`. Only an update of this
    /// app gets past it, so the client connects again by itself only at its
    /// next start.
    ClientTooOld {
        need: Version,
    },
    /// The server, at `server`, is older than any build this one talks to.
    ServerTooOld {
        server: Version,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Room {
    pub me: UserId,
    /// The server's build, as it told it at this session's start.
    pub version: Version,
    /// The server marks bots and lists its extensions: its session is of
    /// `EXTENSIONS_REV` at least. An older one's bots show as people.
    pub extensions: bool,
    /// The server writes who comes and goes into each channel's history:
    /// its session is of `PRESENCE_REV` at least, and `Chat::events`
    /// holds those lines. An older one's chat has none.
    pub presence_lines: bool,
    /// The server knows of replies and recalls: its session is of
    /// `RECALL_REV` at least. To an older one a reply is a plain message,
    /// and nothing can be recalled there.
    pub replies: bool,
    /// The link since it last came up from off, oldest first. Time with
    /// no mark, as while this device slept, has no data.
    pub link: Arc<[LinkMark]>,
    /// When this session came online, by this device's clock; `None` while
    /// the link is down.
    pub online_ms: Option<u64>,
    /// The server's UDP port does not answer this device, so no voice gets
    /// through; only ever while online.
    pub voice_blocked: bool,
    /// The server's icon, as an admin set it.
    pub icon: Option<Img>,
    /// In the order shown.
    pub channels: Vec<Channel>,
    /// The messages that mention this user, newest first: those this
    /// device heard, and those its logins learned it had not read.
    pub mentions: Vec<Mentioned>,
    /// The shares that others started in this user's channel, while this
    /// user was there and this device online, newest first. A share that
    /// ran before this user came is no news, so it is not here.
    pub started: Vec<Started>,
    /// Each relayed share lane's bound, in bits per second, as an admin
    /// set it.
    pub relay_bitrate: u32,
    /// The most an admin may set `relay_bitrate` to: below
    /// `RELAY_BITRATES` when the server relays none.
    pub relay_ceiling: u32,
    /// Anyone who has the address becomes a member, without an invite.
    pub open: bool,
    /// Everyone online, this user included. The order means nothing: the
    /// server lists those online in no set order.
    pub members: Vec<Member>,
    /// The channel a move of this user's is on its way to: one they
    /// joined, or the one a login goes back to. `None` once the server
    /// holds them where they chose. Until then their `Member::channel`
    /// stays where the server holds them: whom they hear, and where a
    /// message of theirs may go.
    pub going: Option<ChannelId>,
    /// The channel whose chat the user chose to see with
    /// `Action::ViewChat`; `None` shows the one `going` names, else their
    /// own. A message goes to the channel its chat shows.
    pub viewing: Option<ChannelId>,
    /// The server knows of voice apart from being online and of
    /// availability (wire revision 3): `Action::LeaveVoice` and the
    /// availability work here.
    pub presence: bool,
    pub rights: Rights,
    /// Someone entered or left this user's channel, or the server denied
    /// this user a request. The core removes it when it expires; a newer
    /// one replaces it.
    pub notice: Option<Notice>,
    /// What this user shares here, as they asked, from the request until
    /// they stop, move to another channel, or a problem ends it; the
    /// server's word that it shares is `sharing` on their member.
    pub share: Option<ShareSource>,
    /// The server listed its shares to this session: until then the
    /// members' `sharing` is what an earlier session last heard, or none,
    /// so a share missing there may still run.
    pub shares_known: bool,
    /// The share this user asked to watch here, until it ends, this user
    /// moves to another channel, or leaves the server. A share lost with
    /// its sharer's link, or one no path reaches its sharer for any more,
    /// ends it after a wait for them to come back.
    pub watch: Option<WatchGoal>,
    /// The share whose pictures this device shows: its lane is open. A
    /// watch asked for shows here once the server opens it; until then
    /// the share watched before may still show.
    pub watching: Option<Feed>,
    /// Who sees this user's share here: each one's lane is open, or still
    /// looks for a path. In no set order.
    pub watchers: Vec<UserId>,
    /// The device's preview screen shows this user's share here, its top
    /// layer as it goes out: the user asked for `Action::Preview`, and the
    /// share runs, not paused.
    pub previewing: bool,
    /// The layers of the share `watching` shows.
    pub watch_layers: WatchLayers,
    /// Where the share `watching` shows plays.
    pub playback: Playback,
    /// How many whole seconds behind live the watch can go now, at most
    /// `MAX_REACH`: 0 while nothing is kept to go back in.
    pub reach: u32,
    /// Why this user's last share or watch here ended or never began, for
    /// 3 s, or until the user shares or watches again.
    pub share_problem: Option<ShareProblem>,
}

impl Room {
    pub fn channel(&self, id: ChannelId) -> Option<&Channel> {
        self.channels.iter().find(|c| c.id == id)
    }

    /// Whether this user's channel takes a share of theirs, by the
    /// server's rule over the shares it states.
    pub fn takes_share(&self) -> bool {
        let Some(here) = self
            .members
            .iter()
            .find(|m| m.id == self.me)
            .map(|m| m.channel)
        else {
            return false;
        };
        let others = (self.members.iter())
            .filter(|m| m.id != self.me && m.sharing.is_some_and(|s| s.channel == here))
            .count();
        howl_proto::share_fits(others)
    }
}

/// A share this user asked to watch. The core keeps it while the share
/// runs, and while it waits for one lost with its sharer's link to run
/// again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchGoal {
    pub share: ShareId,
    pub sharer: UserId,
    /// As it was when the watch began, also while the room does not
    /// know whether it still runs.
    pub kind: ShareKind,
    /// The sharer's, as the room showed them when the watch began, also
    /// while they are away.
    pub name: String,
    pub suffix: Option<String>,
    /// The size of its picture as it shows here: another layer of the
    /// same picture keeps it, and a sharer whose phone turns changes it
    /// as the turned picture shows. `None` until a picture came. It stays
    /// over a dropped link.
    pub size: Option<ShareLayer>,
}

/// The share whose pictures this device shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Feed {
    pub sharer: UserId,
    /// A path to the sharer carries the pictures, straight or through the
    /// server; until then the lane looks for one.
    pub ready: bool,
}

/// What the server's rules let this user ask for in the room now. The
/// server checks each again, as the room may change on the way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rights {
    /// An admin, on a server below `MAX_CHANNELS` channels.
    pub create_channel: bool,
    /// An admin, on a server with another channel left.
    pub delete_channel: bool,
    /// An admin who is not the server's last one may stop being one.
    pub drop_admin: bool,
    /// The server takes stickers in messages and has a set of them: its
    /// session is of `STICKERS_REV` at least. An older one's chat shows none.
    pub send_stickers: bool,
    /// An admin where `send_stickers` holds. The set may be full.
    pub manage_stickers: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareProblem {
    /// The channel holds as many shares as it may.
    TooManyShares,
    /// The share has as many watchers as it may.
    TooManyWatchers,
    /// The user to watch does not share in this user's channel.
    NotSharing,
    /// No path reached the sharer, straight or through the server.
    Unreachable,
    /// No direct path reached the sharer, and the server relays as many
    /// watches as it may.
    RelayFull,
    /// The path to the sharer stayed too slow for the share.
    TooSlow,
    /// This device may not record the screen.
    NoPermission,
    /// This device may not use its camera.
    NoCamera,
    /// The window to share is gone.
    NoWindow,
    /// The screen to share is gone, as unplugged or with its laptop shut.
    NoScreen,
    /// The channel shared to is gone: deleted while the link was down.
    NoChannel,
    /// This device has no hardware to encode the share.
    Unsupported,
    /// The user stopped the capture in the system's controls.
    Stopped,
    /// The device failed in some other way.
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel {
    pub id: ChannelId,
    pub name: String,
    /// As an admin set it.
    pub icon: Option<Img>,
    /// As an admin set it: everyone's voice in the channel goes at its
    /// bitrate.
    pub quality: VoiceQuality,
    /// The channel has a message newer than the newest this user read
    /// there, by the server's order of messages.
    pub unread: bool,
}

/// The server's word that someone else started a share where this user
/// was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Started {
    pub share: ShareId,
    pub channel: ChannelId,
    pub sharer: UserId,
    /// The sharer's name and color when they started it.
    pub name: String,
    pub color: Color,
    pub kind: ShareKind,
    /// Milliseconds since the Unix epoch, by the server's clock.
    pub at_ms: u64,
    /// This user saw it, on this device: `Action::ReadStart`.
    pub read: bool,
}

/// A message from someone else that mentions this user, or replies to one
/// of theirs, in any channel of the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mentioned {
    pub channel: ChannelId,
    /// The server's number of the message: one server's messages go in
    /// its order.
    pub seq: u64,
    pub author: UserId,
    /// The author's name and color when they sent it.
    pub name: String,
    pub color: Color,
    /// Milliseconds since the Unix epoch, by the server's clock.
    pub at_ms: u64,
    /// Empty for a picture, a file or a sticker, which may reply to a
    /// message of this user's.
    pub text: String,
    pub picture: bool,
    /// The file's name.
    pub file: Option<String>,
    pub sticker: bool,
    /// This user read its channel up to it, on this device or another.
    pub read: bool,
    /// News to this run: it came while this device was online, or in the
    /// summary of a login after the link dropped; not in the first login's.
    pub live: bool,
    /// An extension's program said it, as the server marked it.
    pub bot: bool,
    /// It replies to a message of theirs, and its text does not name them.
    pub reply: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub id: UserId,
    /// As the server recorded it.
    pub name: String,
    /// Shown after the name, such as "#3f2a", while another person
    /// present on the server has the same name.
    pub suffix: Option<String>,
    /// Where the server holds them.
    pub channel: ChannelId,
    /// As the server recorded it.
    pub muted: bool,
    pub deafened: bool,
    /// An admin muted them for everyone: the server relays none of their
    /// voice, whatever `muted` says, until an admin lifts it.
    pub silenced: bool,
    pub speaking: bool,
    /// The share they run, in any channel, as the server states it.
    pub sharing: Option<Sharing>,
    /// What their share showed when it last took a picture, for its card
    /// until this user watches; a paused share takes none. Only of a share in this user's channel, once the
    /// server has one. In memory only.
    pub still: Option<Still>,
    pub volume: Volume,
    /// May run the server.
    pub admin: bool,
    /// An extension's program, not a person, as the server says.
    pub bot: bool,
    /// As the server gave it: one person's on that server.
    pub color: Color,
    pub avatar: Option<Img>,
    /// In the voice of their channel, as the server recorded it; for
    /// this user, their choice, which the server holds once it echoes.
    /// A person out of voice is online, reads and writes the chat, and
    /// neither talks nor hears. A bot is never in it: no scope lets one speak, and
    /// its wire state does not say so.
    pub in_voice: bool,
    pub availability: Availability,
    /// The line they show with it.
    pub note: Option<String>,
    /// The Steam game they play now, as their device found it, while they
    /// share it.
    pub playing: Option<Playing>,
}

/// A game someone plays, as everyone sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Playing {
    pub name: String,
    /// The game's name in simplified Chinese, where it has one.
    pub name_zh: Option<String>,
    /// A square picture, of 32 pixels a side. `None` until it is known, and
    /// for a game that has none.
    pub icon: Option<Img>,
    /// A wide picture, of 460 by 215 pixels, or `None` as for `icon`.
    pub wide: Option<Img>,
}

/// The game this device runs, for `Action::SetPlaying`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Game {
    /// With no picture named: each server has its own word on those.
    pub(crate) named: howl_proto::Game,
    /// Pictures of it from this device, each a whole JPEG file of any shape,
    /// or `None`. One that does not read counts as none.
    pub icon: Option<Arc<[u8]>>,
    pub wide: Option<Arc<[u8]>>,
}

impl Game {
    /// The game with this AppID, by the names Steam gives it, and with no
    /// pictures yet. `None` for no app of Steam's, or a name with nothing to
    /// show.
    pub fn new(app: u32, name: &str, name_zh: Option<&str>) -> Option<Self> {
        Some(Self {
            named: howl_proto::Game::new(app, name, name_zh)?,
            icon: None,
            wide: None,
        })
    }
}

/// How loud one person plays for this user, the same on every server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Volume {
    /// In whole dB, `MIN_DB` to `MAX_DB`; 0 plays them as they arrive.
    pub db: i8,
    /// Silent for this user only; `db` stays for when the mute ends.
    pub muted: bool,
}

impl Volume {
    /// The factor the media applies to the person's samples.
    pub fn gain(self) -> f32 {
        if self.muted {
            0.0
        } else {
            10f32.powf(f32::from(self.db) / 20.0)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    /// Tells a new notice from the one it replaced.
    pub id: u64,
    pub kind: NoticeKind,
    /// Who entered or left, or whose watched share stopped; this user for
    /// `Denied`, `InviteGone` and `NotDone`.
    pub user: UserId,
    pub name: String,
    /// As `Member::suffix`, among the people present as it happened, the
    /// one it names among them.
    pub suffix: Option<String>,
    pub color: Color,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    Entered,
    Left,
    Denied(Denied),
    /// The invite this user opened is no longer open, and changed nothing.
    /// The server cannot tell a member's invite from an admin's by then.
    InviteGone,
    /// The share this user watched ended, and with it the watch; the name
    /// is the one the sharer had when the watch began.
    StoppedSharing,
    /// The admin named moved this user to the channel.
    Moved(ChannelId),
    /// An admin removed or banned the member, who left the channel so.
    Removed,
    /// What this user asked of the server as its link dropped went
    /// nowhere: no session started within the hold of the drop.
    NotDone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chat {
    pub channel: ChannelId,
    /// Oldest first.
    pub messages: Vec<Message>,
    /// Who came online, went offline, joined or left voice, or changed
    /// channel here, oldest first. Between the oldest line held of either
    /// kind and the newest, none is left out.
    pub events: Vec<Presence>,
    /// What comes before the oldest line of either kind.
    pub older: Older,
}

/// What comes before the oldest line of a chat, message or presence
/// line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Older {
    /// Older lines may exist: `Action::Older` asks for them.
    #[default]
    More,
    /// The page asked for is on its way.
    Loading,
    /// The chat starts at the oldest line.
    Start,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// Stays the same from sending to sent.
    pub id: i64,
    /// The server's number for it, once sent: a chat shown is read up to
    /// its newest.
    pub seq: Option<u64>,
    pub author: UserId,
    /// The author's name and color when they sent it.
    pub name: String,
    pub color: Color,
    /// As for a member, while another person present has the name.
    pub suffix: Option<String>,
    /// Milliseconds since the Unix epoch: the server's stamp once sent;
    /// before, this device's clock, but no earlier than the lines above it.
    pub at_ms: u64,
    /// Empty for a picture, a file or a sticker alone.
    pub text: String,
    /// The members the text names with `@`, by the bytes of the text each
    /// spans, in its order. Their names there are as the author wrote them.
    pub mentions: Vec<Mention>,
    /// Another person's message mentions this user, or replies to one of
    /// theirs.
    pub mentions_me: bool,
    pub image: Option<MessageImage>,
    pub file: Option<MessageFile>,
    /// It then says nothing else, but may reply to a message.
    pub sticker: Option<ShownSticker>,
    pub delivery: Delivery,
    /// An extension's program said it, as the server marked it then.
    pub bot: bool,
    /// The bot command it invokes, as the server kept it: its text starts
    /// with `/` and the command's name.
    pub command: Option<Invoke>,
    /// The message of the same channel it replies to; its `said` is `None`
    /// once that is recalled.
    pub reply: Option<Quote>,
    /// Who recalled it. It then says nothing: no text, mentions, picture,
    /// file, sticker, command or reply.
    pub recalled: Option<RecalledBy>,
    /// As whom this user may recall it with `Action::Recall`, online or
    /// not: their own as its author, another's as an admin. `None` for one
    /// not sent, one recalled, and on a server where `Room::replies` does
    /// not hold.
    pub may_recall: Option<RecalledBy>,
    /// News to this run in the chat shown: it came while its channel was
    /// the one viewed, as the server got it or in the history that caught
    /// up after the link dropped. Not news: what came to a channel not
    /// viewed then, the first history of a channel, a page, and what local
    /// storage held.
    pub live: bool,
}

/// A picture in a message. The core fetches the thumbnail of each one in
/// the chat shown, and the full one on `Action::OpenImage`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageImage {
    pub thumb: Img,
    pub full: Img,
    /// The full picture's sides, so its box keeps its shape before either
    /// file arrives; the thumbnail has the same shape.
    pub width: u16,
    pub height: u16,
}

/// A sticker as a block shows it. The core fetches the file of each one in
/// the chat shown, and those of a server's set on `Action::OpenStickers`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownSticker {
    /// What `Client::say_sticker` and `Client::add_sticker` take.
    pub sticker: Sticker,
    /// The file is a WebP, moving or still, though its name ends in `jpg`.
    pub state: ImgState,
}

/// A file in a message, which the core fetches on `Action::FetchFile`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageFile {
    pub hash: Hash,
    /// As the sender named it, without a path.
    pub name: String,
    /// In bytes.
    pub size: u64,
    pub state: FileState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileState {
    /// Not asked for, and not ready on this device.
    Remote,
    /// On its way, or waiting for the server to come online.
    Loading,
    /// On this device, under its hash: a name of the core's, not the
    /// file's own. The cache may let the file go: `Action::FetchFile`
    /// gets it again.
    Ready(PathBuf),
    /// Neither the server nor this device has it any longer.
    Gone,
}

/// An image, a JPEG file once the core has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Img {
    pub hash: Hash,
    pub state: ImgState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImgState {
    /// On its way, or waiting for the server to come online.
    Loading,
    /// The file stays while any block names the image, but that of a full
    /// picture may go once another is opened.
    Ready(PathBuf),
    /// Neither the server nor this device has it any longer.
    Gone,
}

/// The answer to a message the user sent: kept, to send or as failed, or
/// why not.
pub type Sent = Result<(), NotSent>;

/// Why the core kept no message the user sent; the draft or the file
/// stays with the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotSent {
    /// The server has no such channel. One before wire revision 3 puts a
    /// message where it holds the user: there the user is not in that
    /// channel, or is on the way to another. Or the message is a sticker
    /// and the server's `Rights::send_stickers` does not hold.
    NotHere,
    /// No text but white space.
    Empty,
    /// Over `MAX_CHAT_CHARS` characters.
    TooLong,
    /// A file of no bytes.
    EmptyFile,
    /// Over `max` bytes, the most the server takes, and no picture the
    /// core can make.
    TooLarge { max: u64 },
    /// An image over `MAX_PIXELS` whose metadata would go with it as a file.
    ImageTooLarge,
    /// A file name of dots and spaces alone, which no device saves under.
    BadName,
    /// The file at the path the system gave could not be read, or the
    /// sticker has sides none may have.
    Unreadable,
    /// This device could not keep a copy of the file to send.
    NotSaved,
}

/// Why `Client::add_sticker` added nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotAdded {
    /// The core could not make a sticker of the image, or the one shown has
    /// sides none may have.
    Image(ImageError),
    /// The set holds `MAX_STICKERS`.
    Full,
    /// Only an admin changes a server's set.
    NotAdmin,
    /// The server is not online, or takes no stickers.
    Unavailable,
    /// The sticker's file is not on this device.
    NoFile,
}

/// The answer to `Client::add_sticker`.
pub type Added = Result<(), NotAdded>;

/// What the user chose to send: its bytes, as some systems give them, or
/// the path of a file, which the core reads only as far as it must.
#[derive(Debug, PartialEq, Eq)]
pub enum Source {
    Bytes(Vec<u8>),
    Path(PathBuf),
}

/// What the user adds to a set of stickers.
#[derive(Debug, PartialEq, Eq)]
pub enum NewSticker {
    /// An image of any format the core reads, still or moving, which it
    /// turns into a small WebP.
    Image(Source),
    /// One a block shows, in a message or a set.
    Shown(Sticker),
}

/// Why a file the user asked for with `Action::FetchFile` is not on this
/// device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unfetched {
    /// The server let go of it.
    Gone,
    /// This device could not keep it, or the link ended for good first.
    Failed,
}

/// Why the core could not use an image the user picked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageError {
    /// Not a JPEG, PNG, WebP or GIF the core reads.
    Unreadable,
    /// Over `MAX_PIXELS` or `MAX_IMAGE_BYTES`, or too detailed to fit a
    /// server's bound.
    TooLarge,
    /// A chat file over `MAX_FILE`, of which no picture is made.
    FileTooLarge,
    /// This device could not save what the core made of it, or the server
    /// would not keep it. An avatar, an icon or a set of stickers stays as
    /// it was.
    NotSaved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Delivery {
    Sending,
    Sent,
    Failed,
}

pub const MIN_DB: i8 = -30;
pub const MAX_DB: i8 = 10;

/// The names of a group of people, so that two with the same name can be
/// told apart. Names that differ in case or width look different, so they
/// do not count as the same.
#[derive(Clone, Debug, Default)]
pub struct Names(HashMap<String, Vec<UserId>>);

impl Names {
    pub fn of<'a>(people: impl IntoIterator<Item = (UserId, &'a str)>) -> Names {
        let mut names: HashMap<String, Vec<UserId>> = HashMap::new();
        for (id, name) in people {
            names.entry(name.nfc().collect()).or_default().push(id);
        }
        Names(names)
    }

    /// A short part of `id` after `name`, such as "#3f2a", while another
    /// person of the group has that name.
    pub fn suffix(&self, id: UserId, name: &str) -> Option<String> {
        let holders = self.0.get(&name.nfc().collect::<String>())?;
        let shared = holders.iter().any(|h| *h != id);
        shared.then(|| id_suffix(id))
    }
}

/// The short part of `id` that tells it from others of the same name.
pub(crate) fn id_suffix(id: UserId) -> String {
    format!("#{:02x}{:02x}", id.0[0], id.0[1])
}
