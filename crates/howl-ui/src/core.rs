//! The apps' one door to the client core: the read-only state it sends,
//! and intents that state what the user wants. Apps never build the
//! core's requests, so a rule such as where a switch moves the microphone
//! lives here
//! once for every platform.

use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

pub use howl_client::trigger::{Hotkey, Key};
use howl_client::{
    Action, Added, AdminChange, CallControl, Client, Codec, Draft, IdentityError, Imported,
    NewSticker, Opened, valid_name,
};
pub use howl_client::{
    Audio, AudioDevice, AudioDirection, AudioError, AudioEvent, AudioPlayback, Availability, Ban,
    BanTarget, CanShare, Channel, ChannelId, Chat, Color, Cue, DEFAULT_RELAY_BITRATE, Delivery,
    Denied, DeviceKind, DeviceName, Failure, FileState, Game, Hash, ImageError, Img, ImgState,
    Invite, LEVEL_FLOOR, Lens, MAX_CHAT_CHARS, MAX_DB, MAX_FILE, MAX_IMAGE_BYTES, MAX_NAME_CHARS,
    MAX_PIXELS, MAX_REACH, MAX_STICKERS, MIN_DB, Media, Member, MemberInfo, Message, MessageFile,
    MessageImage, MicLevel, NotAdded, NotSent, Notice, NoticeKind, Older, Pick, Playback, Playing,
    RELAY_BITRATES, RecalledBy, Refusal, Room, STATS_HISTORY, Sample, SendStats, Sent, Server,
    ServerKey, Settings, ShareBitrate, ShareFps, ShareId, ShareKind, ShareLayer, ShareProblem,
    ShareQuality, ShareSource, ShareStats, Sharing, ShownSticker, Source, Status, Sticker, Still,
    Talk, Threshold, Token, Transmit, Transport, Unfetched, Update, UserId, VERSION, Version,
    Video, VoiceQuality, Volume, WatchLayers, WatchStats, WatcherStats, config_dir,
    jpeg_dimensions, log, now_ms,
};
use tokio::sync::{mpsc, oneshot};

use crate::drafts::{Answer, Drafts, Place, Sending};
use crate::extensions::{ExtensionButton, ExtensionLinkAsk, ExtensionSheet, Scopes};
pub use crate::grace::{Held, Linked};
use crate::images::Target;
use crate::invite::Named;
pub use crate::invite::{FieldProblem, InviteInfo};
use crate::language::Word;
use crate::scene::{ChatPowers, Leave, MicButton, PersonAction, Phase, VoiceSettings};
use crate::share::{Asked, ShareChoices};
use crate::{grace, invite, scene, strings, theme};

/// The most characters a status text holds, as a name does: its field
/// takes no more, so `Core::set_note` never drops one for its length.
pub const STATUS_TEXT_CHARS: u32 = 32;

/// A switch of the 语音 page and of the call's audio settings.
#[derive(Clone, Copy)]
pub struct VoiceSwitch {
    pub name: Word,
    pub id: &'static str,
    pub on: fn(&VoiceSettings) -> bool,
    pub set: fn(&Core, bool),
}

pub const VOICE_SWITCHES: [VoiceSwitch; 2] = [
    VoiceSwitch {
        name: strings::NOISE_SUPPRESSION,
        id: "denoise",
        on: |v| v.denoise,
        set: Core::set_denoise,
    },
    VoiceSwitch {
        name: strings::ECHO_CANCELLATION,
        id: "echo",
        on: |v| v.echo_cancel,
        set: Core::set_echo_cancel,
    },
];

/// Under the core's directory: the one file a phone handed to another app
/// last, under its own name.
const HANDED_DIR: &str = "handed";

/// Under the core's directory: the identity file of the last export, which
/// an app the user chose may still read.
const EXPORTED_DIR: &str = "exported";

/// Each invite link stays valid for two weeks, within the days a server
/// allows. The user picks no other.
const INVITE_DAYS: u8 = 14;

/// Whose set of stickers: a server's, or 我的表情 for `None`, as the core
/// names them.
pub type Set = Option<ServerKey>;

/// Names each request, so its answer finds the window that asked.
static REQUESTS: AtomicU64 = AtomicU64::new(0);

/// The running client. Dropping it ends every link.
pub struct Core {
    client: Client,
    sending: mpsc::UnboundedSender<Waiting>,
    /// The device the client shares and watches with, which shows the
    /// picker.
    video: Arc<dyn Video>,
    /// For `learn_device`.
    found: mpsc::UnboundedSender<Device>,
    /// Where a phone puts a file it hands to another app.
    handed: PathBuf,
    /// Where an export puts the identity file: `identity::write_export`.
    exported: PathBuf,
}

/// A draft sent, and the core's answer to come.
type Waiting = (Sending, Pin<Box<dyn Future<Output = Sent> + Send>>);

/// What the core tells the app, in order: its blocks of state, its
/// answers to drafts sent, what the device shows and shares, and the
/// presses on the system's call controls. The app's one loop over them
/// outlives every page, so an answer lands even after the page that sent
/// it closed.
pub struct Updates {
    blocks: mpsc::UnboundedReceiver<(Vec<Update>, Option<Held>)>,
    controls: mpsc::UnboundedReceiver<CallControl>,
    sending: mpsc::UnboundedReceiver<Waiting>,
    waiting: Vec<Waiting>,
    device: mpsc::UnboundedReceiver<Device>,
}

/// What this device does with shares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Device {
    /// It shows a watched share: it decodes H.264, which every sharer
    /// can send.
    pub decodes: bool,
    /// What a phone may share; a desktop picks in the system's picker.
    pub shares: CanShare,
    /// The most pictures a second its shares send: 120 on a desktop, 60
    /// on a phone.
    pub most_fps: u32,
}

impl Default for Device {
    fn default() -> Self {
        Self {
            decodes: false,
            shares: CanShare::default(),
            most_fps: ShareFps::F60.fps(),
        }
    }
}

pub enum Event {
    /// The blocks one change made, to apply together, with the servers
    /// held through a drop when that set changed.
    Blocks {
        blocks: Vec<Update>,
        held: Option<Held>,
    },
    /// For `Drafts::answer`.
    Answer(Answer),
    /// Comes soon after the start, and for each `Core::learn_device`:
    /// learning it may start the GPU, its decoders and encoders, which must
    /// not hold up the first window. Until the first a sharer's badge does not watch, and the share
    /// button does nothing.
    Device(Device),
    /// A press on the system's controls of the call: Android's call
    /// notification or iOS's Live Activity.
    Control(CallControl),
}

impl Updates {
    /// The next event; `None` once the core has stopped or died.
    pub async fn next(&mut self) -> Option<Event> {
        std::future::poll_fn(|cx| self.poll(cx)).await
    }

    fn poll(&mut self, cx: &mut Context) -> Poll<Option<Event>> {
        if let Poll::Ready(Some(device)) = self.device.poll_recv(cx) {
            return Poll::Ready(Some(Event::Device(device)));
        }
        // Before the blocks, which a call may send without a pause.
        if let Poll::Ready(Some(control)) = self.controls.poll_recv(cx) {
            return Poll::Ready(Some(Event::Control(control)));
        }
        while let Poll::Ready(Some(w)) = self.sending.poll_recv(cx) {
            self.waiting.push(w);
        }
        for i in 0..self.waiting.len() {
            if let Poll::Ready(kept) = self.waiting[i].1.as_mut().poll(cx) {
                let (sent, _) = self.waiting.swap_remove(i);
                return Poll::Ready(Some(Event::Answer(Answer { sent, kept })));
            }
        }
        self.blocks.poll_recv(cx).map(|b| {
            b.map(|(blocks, held)| Event::Blocks {
                blocks: in_order(blocks),
                held,
            })
        })
    }
}

/// Every room's people as the lists show them, whatever order the server
/// sent them in.
fn in_order(mut blocks: Vec<Update>) -> Vec<Update> {
    for block in &mut blocks {
        if let Update::Servers(all) = block {
            for room in all.iter_mut().filter_map(|s| s.room.as_mut()) {
                scene::in_order(&mut room.members);
            }
        }
    }
    blocks
}

macro_rules! acts {
    ($($(#[$meta:meta])* $vis:vis fn $name:ident($($arg:ident: $ty:ty),*) => $action:expr;)*) => {
        $(
            $(#[$meta])*
            $vis fn $name(&self $(, $arg: $ty)*) {
                self.client.act($action);
            }
        )*
    };
}

impl Core {
    /// Starts the client on `dir`, which holds the identity and the store,
    /// with the voice `media` and the share and watch `video`. The blocks
    /// pass through `grace`, which holds a dropped link, so one back at
    /// once never shows down.
    pub fn start(
        dir: &Path,
        media: Box<dyn Media>,
        video: Arc<dyn Video>,
    ) -> io::Result<(Core, Updates)> {
        let (tx, from_core) = std::sync::mpsc::channel();
        let (to_app, blocks) = mpsc::unbounded_channel();
        // Ends as the core does: its end drops `tx`.
        std::thread::Builder::new()
            .name("howl-grace".into())
            .spawn(move || grace::run(&from_core, &to_app))?;
        let client = Client::start(dir, media, video.clone(), move |u| {
            let _ = tx.send(u);
        })?;
        // The app the user chose had the last run to read its export.
        let exported = dir.join(EXPORTED_DIR);
        let _ = std::fs::remove_dir_all(&exported);
        let (found, device) = mpsc::unbounded_channel();
        let (sending, waiting) = mpsc::unbounded_channel();
        let (pressed, controls) = mpsc::unbounded_channel();
        howl_client::on_call_control(move |control| {
            let _ = pressed.send(control);
        });
        let updates = Updates {
            blocks,
            controls,
            sending: waiting,
            waiting: Vec::new(),
            device,
        };
        let core = Core {
            client,
            sending,
            video,
            found,
            handed: dir.join(HANDED_DIR),
            exported,
        };
        core.learn_device();
        Ok((core, updates))
    }

    /// Asks what the device shows and shares, on a thread of its own:
    /// `Event::Device` tells. Again when it lacked something, as hardware
    /// that was busy or away for a moment looks like none.
    pub fn learn_device(&self) {
        let (video, found) = (self.video.clone(), self.found.clone());
        let ask = move || {
            let learn = || Device {
                decodes: video.decodes().has(Codec::H264),
                shares: video.can_share(),
                most_fps: video.most_fps(),
            };
            let device = catch_unwind(AssertUnwindSafe(learn)).unwrap_or_default();
            let _ = found.send(device);
        };
        let probe = std::thread::Builder::new().name("howl-probe".into());
        // Without a thread it lacks all, until the next ask.
        if probe.spawn(ask).is_err() {
            let _ = self.found.send(Device::default());
        }
    }

    pub fn play(&self, cue: Cue) {
        self.client.chime().play(cue);
    }

    fn run(&self, actions: Vec<Action>) {
        for a in actions {
            self.client.act(a);
        }
    }

    /// Saves the server, connects to it and gives it the microphone: the
    /// user chose it. A saved key takes the invite's address.
    pub fn add_server(&self, invite: Invite) {
        self.run(plan::add(invite));
    }

    /// 重新信任 on a server refused for a changed key, once the user
    /// confirmed `scene::trust_again_confirm`: trusts the key the server
    /// has now, and forgets the server and its chat once its address
    /// answers with that key. A failed try keeps the server. The user joins
    /// under `name`, one `typed_name` gave, or for `None` under the name
    /// they had there. The window waits for the answer as for
    /// `Joined::Address`.
    pub fn trust_again(&self, server: &Server, name: Option<String>) -> AddressJoin {
        let request = REQUESTS.fetch_add(1, Ordering::Relaxed);
        let (actions, asked) = plan::trust_again(server, name, request);
        self.run(actions);
        asked
    }

    acts! {
        /// 断开连接: disconnects; the server stays saved and off until the user
        /// joins it again. With the microphone there, it goes nowhere.
        pub fn leave(server: ServerKey) => Action::Disconnect(server);
        /// 离开语音: this user stays online on `server`, in their channel, to
        /// read and write the chat, and leaves its voice: they neither talk
        /// nor hear there, and their share and watch end. It holds through
        /// dropped links and restarts; connecting again by hand starts in
        /// voice. Only while `scene::can_leave_voice`.
        pub fn leave_voice(server: ServerKey) => Action::LeaveVoice(server);
        /// 在线, 暂离 or 请勿打扰 on every server that knows it, kept on this
        /// device. 请勿打扰 also shows no message notifications here.
        pub fn set_availability(availability: Availability) => Action::SetAvailability(availability);
        /// No input reached the device for a while (`true`), or it came
        /// back: meanwhile 在线 shows as 暂离.
        pub fn set_idle(idle: bool) => Action::SetIdle(idle);
        /// Whether everyone sees which game this user plays. Off, every
        /// server hears at once that they play none.
        pub fn set_share_game(on: bool) => Action::SetShareGame(on);
        /// The game this device runs now, or none: `Game::new` makes it of
        /// the names Steam gives it. Its pictures may come later, in the
        /// same game again. Nothing while the user shares none.
        pub fn set_playing(playing: Option<Game>) => Action::SetPlaying(playing);
        pub fn set_muted(muted: bool) => Action::SetMuted(muted);
        /// Sound off also mutes; sound on brings the microphone back as it was.
        pub fn set_sound_off(off: bool) => Action::SetSoundOff(off);
        /// Fetches a file of the chat. The core answers with
        /// `Update::Fetched`.
        pub fn fetch_file(server: ServerKey, file: &MessageFile) => Action::FetchFile { server, file: file.hash };
        /// This user's avatar, from the bytes of an image file, of which the
        /// core takes the middle square: on `server` alone, or with `None` on
        /// every server without one of its own. No image removes it.
        pub fn set_avatar(server: Option<ServerKey>, image: Option<Vec<u8>>) => Action::SetAvatar { server, image };
        /// The chat of `server` shows `channel`, wherever this user is; `None`
        /// shows this user's own.
        pub fn view_chat(server: ServerKey, channel: Option<ChannelId>) => Action::ViewChat { server, channel };
        /// This user saw that `share` started on `server`.
        pub fn read_start(server: ServerKey, share: ShareId) => Action::ReadStart { server, share };
        /// This user read `channel` on `server` up to the message `seq`, or
        /// all of it for `u64::MAX`.
        pub fn read(server: ServerKey, channel: ChannelId, seq: u64) => Action::Read { server, channel, seq };
        /// Fetches the picture whole; `images::opened` shows it meanwhile.
        pub fn open_image(server: ServerKey, image: &MessageImage) => Action::OpenImage { server, image: image.full.hash };
        /// The server's icon from an image file's bytes, or none (admins only).
        pub fn set_server_icon(server: ServerKey, image: Option<Vec<u8>>) => Action::Admin { server, change: AdminChange::ServerIcon(image) };
        /// A channel's icon from an image file's bytes, or none (admins only).
        pub fn set_channel_icon(server: ServerKey, channel: ChannelId, image: Option<Vec<u8>>) => Action::Admin { server, change: AdminChange::ChannelIcon { channel, image } };
        /// The voice quality of everyone in a channel (admins only).
        pub fn set_channel_quality(server: ServerKey, channel: ChannelId, quality: VoiceQuality) => Action::Admin { server, change: AdminChange::ChannelQuality { channel, quality } };
        /// The bound of each share the server relays (admins only).
        pub fn set_relay_bitrate(server: ServerKey, bitrate: u32) => Action::Admin { server, change: AdminChange::RelayBitrate(bitrate) };
        /// Deletes a channel and its chat (admins only); its people move to
        /// the first channel left.
        pub fn delete_channel(server: ServerKey, channel: ChannelId) => Action::Admin { server, change: AdminChange::DeleteChannel(channel) };
        /// Puts a channel before `before`, or last for `None` (admins only).
        pub fn place_channel(server: ServerKey, channel: ChannelId, before: Option<ChannelId>) => Action::Admin { server, change: AdminChange::PlaceChannel { channel, before } };
        /// Moves someone online to a channel (admins only).
        pub fn move_user(server: ServerKey, user: UserId, channel: ChannelId) => Action::Admin { server, change: AdminChange::MoveUser { user, channel } };
        pub fn discard(message: i64) => Action::Discard(message);
        /// The stickers of `server` are open to send or to manage: the core
        /// fetches the files of its set, which come one by one.
        pub fn open_stickers(server: ServerKey) => Action::OpenStickers(server);
        /// One person's level and 只对我静音, for this user only.
        pub fn set_volume(user: UserId, volume: Volume) => Action::SetVolume { user, volume };
        /// How loud every share this user watches plays, and 只对我静音.
        pub fn set_share_volume(volume: Volume) => Action::SetShareVolume(volume);
        /// 共享声音: whether this user's share carries the sound of what it
        /// shows, now and for later shares.
        pub fn set_share_sound(on: bool) => Action::SetShareSound(on);
        /// 预览: whether the screen of `Shows::Preview` shows this user's own
        /// share, beside any watch. It keeps the share's encoder running;
        /// `feeds::Feed::Preview` turns it on and off.
        pub(crate) fn set_preview(on: bool) => Action::Preview(on);
        /// The network changed or the device woke: links waiting to retry
        /// dial now rather than at the end of their backoff, and one online
        /// that hears nothing from its server for 3 s drops and dials.
        pub fn network_changed() => Action::NetworkChanged;
        /// Forgets `server` on this device: it hangs up there and leaves the
        /// list. The shown server falls back to the next by `scene::shown`.
        pub fn remove_server(server: ServerKey) => Action::RemoveServer(server);
        /// 立即重试: this server tries now, and its count of failures goes on.
        /// A dial on its way goes on, and no other server's link changes.
        pub fn retry_now(server: ServerKey) => Action::Connect(server);
        /// Chooses the microphone by UID, or `None` to follow the system default.
        pub fn set_input_device(uid: Option<String>) => Action::SetInputDevice(uid);
        /// Chooses the speaker by UID, or `None` to follow the system default.
        pub fn set_output_device(uid: Option<String>) => Action::SetOutputDevice(uid);
        pub fn set_denoise(on: bool) => Action::SetDenoise(on);
        pub fn set_echo_cancel(on: bool) => Action::SetEchoCancel(on);
        /// How loud speech must be for 语音激活 to send, as `GateControl`
        /// and `threshold_at` give it.
        pub fn set_threshold(threshold: Threshold) => Action::SetThreshold(threshold);
        /// The page shows the microphone's meter, or no longer does. While it
        /// does, `Live::meter` follows the microphone, also out of a call and
        /// while muted, and the microphone is in use. `feeds::Feed::Meter`
        /// turns it on and off.
        pub(crate) fn show_meter(on: bool) => Action::Meter(on);
        /// 试音: starts or ends it. It starts only while the meter shows and
        /// `scene::MicTestButton::blocked` is `None`; it ends by itself with
        /// the meter, voice, a failed device, or a move to an output that
        /// may play into the room. A press goes through
        /// `Live::press_mic_test`, which asks first where it must.
        pub(crate) fn set_mic_test(on: bool) => Action::MicTest(on);
        /// 语音激活 or 按键说话. A new mode starts with nothing held.
        pub fn set_transmit(transmit: Transmit) => Action::SetTransmit(transmit);
        /// The next key or mouse button pressed, in any app, binds the
        /// hotkey, and leaves another hotkey that had it; Escape binds
        /// nothing. The press reaches the app it went to. Where the system
        /// has not asked the user for access yet (macOS), it asks now.
        pub fn bind_key(hotkey: Hotkey) => Action::CaptureKey(Some(hotkey));
        pub fn cancel_binding() => Action::CaptureKey(None);
        /// Unbinds the hotkey. Without a talk key, the key mode waits for
        /// a new one.
        pub fn clear_key(hotkey: Hotkey) => Action::SetKey(hotkey, None);
        /// Asks the system to let Howl see keys pressed in other apps. On
        /// macOS the system asks the user once; call it only on their press.
        pub fn request_key_access() => Action::RequestKeyAccess;
        /// The talk button is down. Send `false` also when the button loses
        /// the pointer and when the app goes to the background, or the
        /// microphone stays on.
        pub fn talk(held: bool) => Action::Talk(held);
        /// 提示音: whether short sounds mark what happens in a call.
        pub fn set_cues(on: bool) => Action::SetCues(on);
        /// 消息通知: whether a new message shows a system notification.
        pub fn set_notify(on: bool) => Action::SetNotify(on);
        /// Requests the invite links still open that this user sees: their
        /// own, and an admin's every one. `Update::Invites` carries them.
        pub(crate) fn list_invites(server: ServerKey) => Action::ListInvites(server);
        /// Ends an invite link still open; `Update::Invites` carries the ones
        /// left.
        pub fn revoke_invite(server: ServerKey, token: Token) => Action::RevokeInvite { server, token };
        /// Requests the member list: every member for an admin, and those
        /// online for anyone else. `Update::Members` carries it.
        pub fn list_members(server: ServerKey) => Action::ListMembers(server);
        /// Requests the server's bans (admins only; `Update::Bans` carries
        /// them).
        pub fn list_bans(server: ServerKey) => Action::ListBans(server);
        /// Asks for the server's extensions, which every member sees; the
        /// core keeps asking at each new session.
        pub fn list_extensions(server: ServerKey) => Action::ListExtensions(server);
        /// Lifts one ban (admins only); `Update::Bans` carries the bans after.
        pub fn unban(server: ServerKey, target: BanTarget) => Action::Admin { server, change: AdminChange::Unban(target) };
        /// Whether anyone with the address joins as a member without an invite
        /// (admins only). `Room::open` shows it.
        pub fn set_open(server: ServerKey, open: bool) => Action::Admin { server, change: AdminChange::Open(open) };
        /// The app went to the background, or came back: a camera share
        /// pauses there.
        pub fn set_background(background: bool) => Action::Background(background);
        /// Shares the pick where 共享屏幕 was pressed, in place of any share
        /// before; the core shares it only while the user is still in that
        /// channel.
        pub fn share(asked: Asked, source: ShareSource) => Action::Share { server: asked.server, channel: asked.channel, source };
        /// The largest picture this user's shares send, from now on; a share
        /// that runs starts again at it.
        pub fn set_share_quality(quality: ShareQuality) => Action::ShareQuality(quality);
        /// The pictures a second this user's shares send, from now on, at
        /// most `Live::most_fps`; a share that runs starts again at it.
        pub fn set_share_fps(fps: ShareFps) => Action::ShareFps(fps);
        /// The most bits a second this user's shares send, from now on; a
        /// share that runs starts again at it.
        pub fn set_share_bitrate(bitrate: ShareBitrate) => Action::ShareBitrate(bitrate);
        /// The layer of the share this user watches on `server`, by its place
        /// in `WatchLayers::offered`; `None` is 自动. A new watch starts at
        /// 自动.
        pub fn watch_layer(server: ServerKey, layer: Option<u8>) => Action::WatchLayer { server, layer };
        /// Moves where the share this user watches on `server` plays, as
        /// `Watch::playback` then says.
        pub fn transport(server: ServerKey, transport: Transport) => Action::Transport { server, transport };
        /// Whether a window shows the picture of the share this user
        /// watches; on at first. Off, the watch keeps only its sound.
        pub fn show_watch(on: bool) => Action::ShowWatch(on);
        /// Whether the stats of the shares this user sends and watches come,
        /// once a second, into `Live::stats`. Off at first; reading them costs
        /// next to nothing while off. `feeds::Feed::Stats` turns it on and
        /// off.
        pub(crate) fn show_stats(on: bool) => Action::ShowStats(on);
        pub fn stop_share(server: ServerKey) => Action::StopShare(server);
        /// Watches the share on `server`, in place of any other watch on any
        /// server; the main area shows it.
        pub fn watch(server: ServerKey, share: ShareId) => Action::Watch { server, share: Some(share) };
        /// 停止观看.
        pub fn stop_watching(server: ServerKey) => Action::Watch { server, share: None };
    }

    /// 加入 on a room in view: the call, which is where the microphone
    /// goes, comes to `server` while the user joined it, online or on its
    /// way. Showing a server is the window's alone and moves nothing; the
    /// core never moves the microphone by itself.
    pub fn take_call(&self, server: &Server) {
        self.run(plan::take_call(server));
    }

    /// 加入 on this user's own card. `shown` is the server in view, `None`
    /// while adding one; then the card's fields name it, and an invite to
    /// a saved server joins that one. The name goes first, and nothing
    /// happens unless all of it is usable.
    pub fn join_card(
        &self,
        servers: &[Server],
        shown: Option<&Server>,
        global: &str,
        card: Card,
    ) -> Result<Joined, FieldProblem> {
        let request = REQUESTS.fetch_add(1, Ordering::Relaxed);
        let (actions, joined) = plan::join(servers, shown, global, card, request)?;
        self.run(actions);
        Ok(joined)
    }

    /// Opening a channel: this user goes into the voice of `channel` on
    /// `server`, from out of voice too, the call comes with them, and the
    /// chat shows it. Only while `server` is online.
    pub fn join(&self, server: &Linked, channel: ChannelId) {
        self.run(plan::enter_channel(server, channel));
    }

    /// 加入语音: back into the voice of `server`, in the channel whose chat
    /// shows (`scene::viewed`); the call comes with this user. Only while
    /// `scene::can_join_voice`.
    pub fn join_voice(&self, server: &Linked) {
        self.run(plan::join_voice(server));
    }

    /// 状态文字: the line shown with the availability, on every server
    /// that knows it; empty clears it. One the core would refuse is not
    /// kept.
    pub fn set_note(&self, note: &str) -> Result<(), FieldProblem> {
        self.client.act(Action::SetNote(plan::status_text(note)?));
        Ok(())
    }

    /// Opens `place`, a pressed note's conversation, unless its chat shows
    /// already: in voice, the call comes to its server, and this user
    /// moves to the channel; out of voice, only its chat shows. Only while
    /// its server is online, as `notify::open` tells.
    pub fn open_note(&self, server: &Linked, place: &Place) {
        self.run(plan::open_note(server, place));
    }

    /// Sends the draft written at `at` to that place, and only there,
    /// unless this version of it is on its way already. The core answers
    /// once it has read it, as `Event::Answer`: it kept the message, and
    /// the draft goes; or it says why not, and the draft stays. The core
    /// decides what of the text goes, as `drafts::sendable` tells, and a
    /// command the user picked goes to its bot.
    pub(crate) fn send(&self, drafts: &mut Drafts, at: &Place) {
        let Some(sent) = drafts.submit(at) else {
            return;
        };
        let kept = (self.client).say(
            at.server,
            at.channel,
            sent.text.clone(),
            sent.command.clone(),
            sent.reply.as_ref().map(|o| o.seq),
        );
        let _ = self.sending.send((sent, Box::pin(kept)));
    }

    /// Keeps the draft at `at` for the next start, `None` for none:
    /// `Client::set_draft`.
    pub(crate) fn keep_draft(&self, at: Place, draft: Option<Draft>) {
        self.client.set_draft(at.server, at.channel, draft);
    }

    /// Sends a file the user chose, as its name and its bytes or path, to
    /// `at`, and only there: as a picture if the core can make one of it,
    /// else as a file. With `reply` it answers the message of that number.
    /// The core answers once it has made the picture or named the file:
    /// kept, or why not.
    pub fn attach(
        &self,
        at: &Place,
        name: String,
        source: Source,
        reply: Option<u64>,
    ) -> impl Future<Output = Sent> + use<> {
        (self.client).attach(at.server, at.channel, name, source, reply)
    }

    /// Sends a sticker to `at`, and only there, as `attach` sends a file.
    pub(crate) fn say_sticker(
        &self,
        at: &Place,
        sticker: Sticker,
        reply: Option<u64>,
    ) -> impl Future<Output = Sent> + use<> {
        (self.client).say_sticker(at.server, at.channel, sticker, reply)
    }

    /// Adds a sticker made of a file the user chose to `set`, which takes
    /// seconds for a long moving one: `Client::add_sticker`.
    pub(crate) fn make_sticker(
        &self,
        set: Set,
        image: Source,
    ) -> impl Future<Output = Added> + use<> {
        self.client.add_sticker(set, NewSticker::Image(image))
    }

    /// 添加到我的表情: keeps a sticker of a message.
    pub(crate) fn keep_sticker(&self, sticker: Sticker) -> impl Future<Output = Added> + use<> {
        self.client.add_sticker(None, NewSticker::Shown(sticker))
    }

    /// Takes a sticker from `set`: a server's as an admin. Messages keep
    /// theirs.
    pub fn remove_sticker(&self, set: Set, hash: Hash) {
        self.client.act(match set {
            None => Action::RemoveSticker(hash),
            Some(server) => Action::Admin {
                server,
                change: AdminChange::RemoveSticker(hash),
            },
        });
    }

    /// Where a phone puts the file it hands to another app: only the last
    /// stays there.
    pub fn handed_dir(&self) -> &Path {
        &self.handed
    }

    /// Where an export puts the identity file.
    pub fn exported_dir(&self) -> &Path {
        &self.exported
    }

    /// This user's key as an identity file sealed with `passphrase`:
    /// `Client::export_identity`.
    pub fn export_identity(
        &self,
        passphrase: &str,
    ) -> impl Future<Output = Result<Vec<u8>, IdentityError>> + use<> {
        self.client.export_identity(passphrase)
    }

    /// Opens an identity file with its passphrase: `Client::open_identity`.
    pub fn open_identity(
        &self,
        file: Vec<u8>,
        passphrase: &str,
    ) -> impl Future<Output = Result<Opened, IdentityError>> + use<> {
        self.client.open_identity(file, passphrase)
    }

    /// Makes this device the user of `opened`: `Client::use_identity`.
    pub fn use_identity(
        &self,
        opened: Opened,
    ) -> impl Future<Output = Result<Imported, IdentityError>> + use<> {
        self.client.use_identity(opened)
    }

    /// Uses an image file's bytes as the user chose: the core says by
    /// `Update::BadImage` why it cannot.
    pub fn use_image(&self, to: &Target, image: Vec<u8>) {
        match to {
            Target::Avatar(server) => self.set_avatar(*server, Some(image)),
            Target::ServerIcon(server) => self.set_server_icon(*server, Some(image)),
            Target::ChannelIcon(server, channel) => {
                self.set_channel_icon(*server, *channel, Some(image));
            }
        }
    }

    /// Asks for the page of the chat before its oldest message, while
    /// `scene::older` is `Older::More`: as the user scrolls near the top,
    /// or taps `scene::older_line`. One page is on its way at a time.
    pub fn older(&self, server: ServerKey, chat: &Chat) {
        self.run(plan::older(server, chat));
    }

    /// A new channel after the others (admins only). A name another
    /// channel has comes back as the room's notice.
    pub fn create_channel(&self, server: ServerKey, name: &str) -> Result<(), FieldProblem> {
        self.run(vec![plan::create_channel(server, name)?]);
        Ok(())
    }

    /// As `create_channel` names one.
    pub fn rename_channel(
        &self,
        server: ServerKey,
        channel: ChannelId,
        name: &str,
    ) -> Result<(), FieldProblem> {
        self.run(vec![plan::rename_channel(server, channel, name)?]);
        Ok(())
    }

    /// Sends `m`, a failed message of the chat of `server`, again, only
    /// while `ChatPowers::resends` lets it: a menu keeps the items it
    /// opened with. The core answers as it does a new message.
    pub fn resend(
        &self,
        server: &Linked,
        m: &Message,
    ) -> Option<impl Future<Output = Sent> + use<>> {
        ChatPowers::of(Some(server))
            .resends(m)
            .then(|| self.client.resend(m.id))
    }

    /// 撤回 or an admin's 删除: takes message `id` of the chat shown from
    /// everyone. The core drops it while the server is not online.
    pub(crate) fn recall(&self, id: i64) {
        self.run(vec![Action::Recall(id)]);
    }

    /// The name for every server without one of its own. A name the
    /// core would refuse is not kept.
    pub fn set_name(&self, name: &str) -> Result<(), FieldProblem> {
        let name = checked_name(name)?;
        self.client.act(Action::SetName(name));
        Ok(())
    }

    /// The name on one server; empty or the global name clears it. A
    /// name the core would refuse is not kept.
    pub fn set_server_name(
        &self,
        server: ServerKey,
        name: &str,
        global: &str,
    ) -> Result<(), FieldProblem> {
        self.run(vec![plan::server_name(server, name, global)?]);
        Ok(())
    }

    /// The app shows settings.
    pub fn open_settings(&self) {
        self.run(plan::open_settings());
    }

    /// The call's leave key on `server`, by `Leave::of`; returns which
    /// went.
    pub fn leave_call(&self, server: &Server) -> Leave {
        let (action, leave) = plan::leave_call(server);
        self.run(vec![action]);
        leave
    }

    /// A press of the mic button; true when the app shows settings.
    pub fn press_mic(&self, button: MicButton) -> bool {
        let (actions, settings) = plan::press_mic(button);
        self.run(actions);
        settings
    }
    /// Asks the server for an invite link to copy, valid for two weeks:
    /// this user's one member link, or with `admin` (admins only) a new
    /// link that makes one admin. The window
    /// keeps what this returns and hands each `Update::Invite` to
    /// `invite_to_copy`.
    pub fn copy_invite(&self, server: ServerKey, admin: bool) -> InviteCopy {
        let (action, copy) = plan::copy_invite(server, admin);
        self.run(vec![action]);
        copy
    }

    /// One of `scene::person_menu` on `user` (admins only), once the
    /// user confirmed what `PersonAction::confirm` asks.
    pub fn person_action(&self, server: ServerKey, user: UserId, action: PersonAction) {
        self.run(vec![plan::person_action(server, user, action)]);
    }

    /// 添加扩展 (admins only): asks the server for a link that lets one
    /// extension register. The window keeps what this returns, and hands
    /// each update to `ExtensionLinkAsk::answer`.
    pub fn add_extension(&self, server: ServerKey) -> ExtensionLinkAsk {
        let (action, asked) = plan::add_extension(server);
        self.run(vec![action]);
        asked
    }

    /// `button` of `sheet` on `server` (admins only), with `chosen` the
    /// scopes switched on, once the user confirmed what
    /// `ExtensionButton::confirm` asks.
    pub fn extension_button(
        &self,
        server: ServerKey,
        sheet: &ExtensionSheet,
        button: ExtensionButton,
        chosen: Scopes,
    ) {
        self.run(vec![plan::extension_button(server, sheet, button, chosen)]);
    }

    /// A switch of `sheet` on `server` turned, which leaves `chosen` on:
    /// it goes to the server only while `ExtensionSheet::at_once`.
    pub fn extension_switched(&self, server: ServerKey, sheet: &ExtensionSheet, chosen: Scopes) {
        self.run(Vec::from_iter(plan::extension_switched(
            server, sheet, chosen,
        )));
    }

    fn pick_cb(
        tx: oneshot::Sender<Result<Option<Pick>, ShareProblem>>,
    ) -> Box<dyn FnOnce(Result<Option<Pick>, ShareProblem>) + Send> {
        Box::new(move |picked| {
            let _ = tx.send(picked);
        })
    }

    async fn pick_done(
        rx: oneshot::Receiver<Result<Option<Pick>, ShareProblem>>,
    ) -> Result<Option<Pick>, ShareProblem> {
        rx.await.unwrap_or(Ok(None))
    }

    /// 共享屏幕: the system's picker of what to share. The future gives
    /// the pick, `None` once the user closed the picker or pressed again,
    /// or why the picker could not open. The window never waits for it:
    /// the user picks at their own pace.
    pub fn pick_source(&self) -> impl Future<Output = Result<Option<Pick>, ShareProblem>> + use<> {
        let (tx, rx) = oneshot::channel();
        self.video.pick(Self::pick_cb(tx));
        Self::pick_done(rx)
    }

    /// 摄像头 on a phone: the system asks the first time whether the app
    /// may use the camera. The future gives the camera share of `lens`,
    /// or why it may not.
    pub fn pick_camera(
        &self,
        lens: Lens,
    ) -> impl Future<Output = Result<Option<Pick>, ShareProblem>> + use<> {
        let (tx, rx) = oneshot::channel();
        self.video.camera(lens, Self::pick_cb(tx));
        Self::pick_done(rx)
    }

    /// 共享屏幕 on a device whose system has no picker: the tiles of the
    /// app's own picker, of what may be shared now. `None` where the
    /// system's picker shows instead, through `pick_source`.
    pub fn share_choices(&self) -> Option<Result<ShareChoices, ShareProblem>> {
        let listed = self.video.sources()?;
        Some(listed.map(crate::share::choices))
    }

    /// A picture of each of `sources`, one after another, for its tile in
    /// the app's picker, as each comes. They stop once the receiver goes.
    pub fn stills(
        &self,
        sources: Vec<ShareSource>,
    ) -> mpsc::UnboundedReceiver<(ShareSource, Still)> {
        // Twice the tile's points, for a 2x screen.
        let largest = (2.0 * theme::STILL_WIDTH) as u32;
        let largest = (largest, (2.0 * theme::STILL_HEIGHT) as u32);
        let (tx, rx) = mpsc::unbounded_channel();
        let video = self.video.clone();
        std::thread::spawn(move || {
            for source in sources {
                if tx.is_closed() {
                    return;
                }
                if let Some(still) = video.still(&source, largest) {
                    let _ = tx.send((source, still));
                }
            }
        });
        rx
    }

    /// Sets the server's display name (admins only). Rejects invalid names
    /// before sending.
    pub fn rename_server(&self, server: ServerKey, name: &str) -> Result<(), FieldProblem> {
        self.run(vec![plan::rename_server(server, name)?]);
        Ok(())
    }
}

/// An invite link a window asked for, to copy once it comes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InviteCopy {
    pub server: ServerKey,
    request: u64,
}

/// What a window does with `update` while it waits for `waiting`: the
/// answer ends the wait, whether a link or a refusal, and only that
/// answer copies. It copies the link only while the window still shows
/// the server it asked, online, so a late answer never takes the
/// clipboard from what the user did since.
pub fn invite_to_copy(
    waiting: &mut Option<InviteCopy>,
    update: &Update,
    shown: Option<&Server>,
) -> Option<String> {
    let Update::Invite {
        server,
        request,
        invite,
    } = update
    else {
        return None;
    };
    let asked = waiting.take_if(|w| w.server == *server && w.request == *request)?;
    shown.filter(|s| s.key == asked.server && Phase::of(Some(s)) == Phase::Online)?;
    Some(invite.as_ref().ok()?.link())
}

/// A server the user added by its address alone, or trusted again, until
/// the core answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddressJoin {
    request: u64,
    /// The saved server 重新信任 asked for; `None` for the add form.
    replaces: Option<ServerKey>,
    /// Why the core saved no server, once it answered so.
    pub failed: Option<Failure>,
}

impl AddressJoin {
    fn new(request: u64) -> Self {
        Self {
            request,
            replaces: None,
            failed: None,
        }
    }

    /// The address is being dialed for `card`, as in `line_on`: the card
    /// takes no second press until the answer.
    pub fn waits_on(self, card: Option<ServerKey>) -> bool {
        self.replaces == card && self.failed.is_none()
    }

    /// The line on the card that asked, once the server was not reached:
    /// the saved server's `card`, or `None` for the add form.
    pub fn line_on(self, card: Option<ServerKey>) -> Option<Word> {
        (self.replaces == card).then_some(())?;
        self.failed.map(scene::add_failure_line)
    }
}

/// What a window does with `update` while it waits for `waiting`: only
/// the answer to its own request counts. A server saved ends the wait and
/// comes back, to show; a failure stays for its line until the user tries
/// again.
pub fn address_answer(waiting: &mut Option<AddressJoin>, update: &Update) -> Option<ServerKey> {
    let Update::Added { request, server } = update else {
        return None;
    };
    let asked = waiting.as_mut().filter(|w| w.request == *request)?;
    match server {
        Ok(key) => {
            *waiting = None;
            Some(*key)
        }
        Err(failure) => {
            asked.failed = Some(*failure);
            None
        }
    }
}

/// Whether [`Core::join_card`] would accept `card`, or why not. Uses the same `plan::join` rule that `join_card` runs.
pub fn check_join(
    servers: &[Server],
    shown: Option<&Server>,
    global: &str,
    card: Card,
) -> Result<(), FieldProblem> {
    plan::join(servers, shown, global, card, 0).map(|_| ())
}

/// `name` as the core takes it, without surrounding spaces, or why not.
pub fn checked_name(name: &str) -> Result<String, FieldProblem> {
    match name.trim() {
        "" => Err(FieldProblem::NeedName),
        n if valid_name(n) => Ok(n.to_owned()),
        _ => Err(FieldProblem::BadName),
    }
}

/// The name the user typed on a card, checked: `Card::name`. A name the
/// user did not edit stays as it is, on `server` or `global`; it only has to
/// exist.
pub fn typed_name(
    server: Option<&Server>,
    name: Option<&str>,
    global: &str,
) -> Result<Option<String>, FieldProblem> {
    let Some(name) = name else {
        let kept = server.and_then(|s| s.name.as_deref()).unwrap_or(global);
        return checked_name(kept).map(|_| None);
    };
    checked_name(name).map(Some)
}

/// What this user's own card holds when they press 加入.
#[derive(Clone, Copy, Debug)]
pub struct Card<'a> {
    /// `None` until the user edits it: the name the server has stays.
    pub name: Option<&'a str>,
    /// An invite link, or a server's address.
    pub addr: &'a str,
    /// The key of the server at `addr`, if the user has it.
    pub key: &'a str,
}

/// The server 加入 joined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Joined {
    /// One saved already, to show now.
    Saved(ServerKey),
    /// A new one, to show once the core lists it.
    New(ServerKey),
    /// One by its address alone, whose key the core learns first: the
    /// window waits for `Update::Added` with `address_answer`.
    Address(AddressJoin),
}

/// What each intent asks of the core, apart from sending it.
mod plan {
    use super::*;

    pub fn add(invite: Invite) -> Vec<Action> {
        let key = invite.key;
        vec![
            Action::AddServer {
                key,
                addr: invite.addr,
                invite: invite.token,
                channel: invite.channel,
            },
            Action::Connect(key),
            Action::SetActive(key),
        ]
    }

    /// Settings list the devices as they are when they open, without
    /// opening one.
    pub fn open_settings() -> Vec<Action> {
        vec![Action::RefreshAudio]
    }

    pub fn leave_call(server: &Server) -> (Action, Leave) {
        let leave = Leave::of(server);
        let action = match leave {
            Leave::Voice => Action::LeaveVoice(server.key),
            Leave::Server => Action::Disconnect(server.key),
        };
        (action, leave)
    }

    /// The mic button mutes and unmutes. While the device is broken it
    /// opens settings instead, where the user picks another; the flag says
    /// so.
    pub fn press_mic(button: MicButton) -> (Vec<Action>, bool) {
        match button {
            MicButton::Toggle { muted } => (vec![Action::SetMuted(!muted)], false),
            MicButton::Error(_) => (Vec::new(), true),
        }
    }

    pub fn older(server: ServerKey, chat: &Chat) -> Vec<Action> {
        match scene::older(chat) {
            Some(Older::More) => vec![Action::Older(server)],
            Some(Older::Loading | Older::Start) | None => Vec::new(),
        }
    }

    /// A server off or refused takes no call: it stays as it is until
    /// its card's 加入.
    pub fn take_call(server: &Server) -> Vec<Action> {
        match server.status {
            Status::Off | Status::Refused(_) => Vec::new(),
            _ => vec![Action::SetActive(server.key)],
        }
    }

    /// A note's channel opened: out of voice the call stays where it is,
    /// as the microphone would go nowhere here, and only the chat shows.
    pub fn join_channel(server: &Server, channel: ChannelId) -> Vec<Action> {
        if !scene::Phase::of(Some(server)).can_join_channel() {
            return Vec::new();
        }
        let key = server.key;
        if (server.room.as_ref()).is_some_and(|r| !scene::in_voice(r)) {
            let channel = Some(channel);
            return vec![Action::ViewChat {
                server: key,
                channel,
            }];
        }
        let mut out = take_call(server);
        out.push(Action::Join {
            server: key,
            channel,
        });
        out
    }

    /// As `join_channel`, but out of voice it joins `channel`'s voice: an
    /// open channel is its voice, and 查看消息 reads a chat without it.
    pub fn enter_channel(server: &Server, channel: ChannelId) -> Vec<Action> {
        if !scene::can_join_voice(server) {
            return join_channel(server, channel);
        }
        let mut out = take_call(server);
        out.push(Action::JoinVoice {
            server: server.key,
            channel,
        });
        out
    }

    pub fn join_voice(server: &Server) -> Vec<Action> {
        let room = server.room.as_ref();
        let Some(channel) = room.and_then(scene::viewed) else {
            return Vec::new();
        };
        if !scene::can_join_voice(server) {
            return Vec::new();
        }
        let mut out = take_call(server);
        out.push(Action::JoinVoice {
            server: server.key,
            channel,
        });
        out
    }

    /// A status text as the core keeps it: without surrounding spaces,
    /// none for an empty one.
    pub fn status_text(text: &str) -> Result<Option<String>, FieldProblem> {
        match text.trim() {
            "" => Ok(None),
            n if valid_name(n) => Ok(Some(n.to_owned())),
            _ => Err(FieldProblem::BadName),
        }
    }

    /// A note's conversation shows; in voice, as opening its channel does.
    pub fn open_note(server: &Server, place: &Place) -> Vec<Action> {
        let Some(room) = server.room.as_ref() else {
            return Vec::new();
        };
        if server.status != Status::Online {
            return Vec::new();
        }
        let shown = Place::of(server).is_some_and(|p| p.channel == place.channel);
        let known = room.channel(place.channel).is_some();
        if known && !shown {
            join_channel(server, place.channel)
        } else if scene::in_voice(room) {
            let mut out = take_call(server);
            // A chat read with 查看消息 ends as its page goes, which the
            // press may have done just now: `room` does not say so yet.
            if room.viewing == Some(place.channel) {
                out.push(Action::ViewChat {
                    server: server.key,
                    channel: room.viewing,
                });
            }
            out
        } else {
            Vec::new()
        }
    }

    pub fn trust_again(
        server: &Server,
        name: Option<String>,
        request: u64,
    ) -> (Vec<Action>, AddressJoin) {
        let asked = AddressJoin {
            replaces: Some(server.key),
            ..AddressJoin::new(request)
        };
        let actions = vec![Action::TrustAgain {
            server: server.key,
            name,
            request,
        }];
        (actions, asked)
    }

    /// `request` names the answer to an address alone.
    pub fn join(
        servers: &[Server],
        shown: Option<&Server>,
        global: &str,
        card: Card,
        request: u64,
    ) -> Result<(Vec<Action>, Joined), FieldProblem> {
        if let Some(s) = shown {
            let pasted = card.addr.trim();
            if pasted.is_empty() {
                let mut out = name_for(s.key, Some(s), card.name, global)?;
                out.extend([Action::Connect(s.key), Action::SetActive(s.key)]);
                return Ok((out, Joined::Saved(s.key)));
            }
            let invite = Invite::parse(pasted).ok_or(FieldProblem::BadLink)?;
            if invite.key != s.key {
                return Err(FieldProblem::WrongServerLink);
            }
            let mut out = name_for(s.key, Some(s), card.name, global)?;
            out.extend(add(invite));
            return Ok((out, Joined::Saved(s.key)));
        }
        let invite = match invite::from_fields(card.addr, card.key)? {
            Named::Invite(invite) => invite,
            // The handshake names the server: the core gives the name
            // once it knows which one it is.
            Named::Address(addr) => {
                let name = typed_name(None, card.name, global)?;
                let add = Action::AddAddress {
                    addr,
                    channel: None,
                    name,
                    request,
                };
                return Ok((vec![add], Joined::Address(AddressJoin::new(request))));
            }
        };
        let saved = servers.iter().find(|s| s.key == invite.key);
        let mut out = name_for(invite.key, saved, card.name, global)?;
        let key = invite.key;
        out.extend(add(invite));
        let joined = match saved {
            Some(_) => Joined::Saved(key),
            None => Joined::New(key),
        };
        Ok((out, joined))
    }

    pub fn copy_invite(server: ServerKey, admin: bool) -> (Action, InviteCopy) {
        let request = REQUESTS.fetch_add(1, Ordering::Relaxed);
        let action = Action::CreateInvite {
            server,
            days: INVITE_DAYS,
            admin,
            request,
        };
        let copy = InviteCopy { server, request };
        (action, copy)
    }

    pub fn person_action(server: ServerKey, user: UserId, action: PersonAction) -> Action {
        let change = match action {
            PersonAction::GrantAdmin => AdminChange::SetAdmin { user, admin: true },
            PersonAction::RevokeAdmin => AdminChange::SetAdmin { user, admin: false },
            PersonAction::Silence => AdminChange::Silence {
                user,
                silenced: true,
            },
            PersonAction::Unsilence => AdminChange::Silence {
                user,
                silenced: false,
            },
            PersonAction::Kick => AdminChange::Kick(user),
            PersonAction::Remove => AdminChange::Remove(user),
            PersonAction::Ban { ip } => AdminChange::Ban { user, ip },
        };
        Action::Admin { server, change }
    }

    pub fn rename_server(server: ServerKey, name: &str) -> Result<Action, FieldProblem> {
        Ok(admin(server, AdminChange::ServerName(checked_name(name)?)))
    }

    pub fn add_extension(server: ServerKey) -> (Action, ExtensionLinkAsk) {
        let request = REQUESTS.fetch_add(1, Ordering::Relaxed);
        let action = Action::CreateExtensionLink { server, request };
        (action, ExtensionLinkAsk::new(server, request))
    }

    pub fn extension_button(
        server: ServerKey,
        sheet: &ExtensionSheet,
        button: ExtensionButton,
        chosen: Scopes,
    ) -> Action {
        admin(server, sheet.asks(button, chosen))
    }

    pub fn extension_switched(
        server: ServerKey,
        sheet: &ExtensionSheet,
        chosen: Scopes,
    ) -> Option<Action> {
        Some(admin(server, sheet.switched(chosen)?))
    }

    pub fn admin(server: ServerKey, change: AdminChange) -> Action {
        Action::Admin { server, change }
    }

    pub fn create_channel(server: ServerKey, name: &str) -> Result<Action, FieldProblem> {
        let name = checked_name(name)?;
        Ok(admin(server, AdminChange::CreateChannel(name)))
    }

    pub fn rename_channel(
        server: ServerKey,
        channel: ChannelId,
        name: &str,
    ) -> Result<Action, FieldProblem> {
        let name = checked_name(name)?;
        Ok(admin(server, AdminChange::RenameChannel { channel, name }))
    }

    pub fn server_name(
        server: ServerKey,
        name: &str,
        global: &str,
    ) -> Result<Action, FieldProblem> {
        let name = match name.trim() {
            "" => None,
            n if n == global => None,
            n => Some(checked_name(n)?),
        };
        Ok(Action::SetServerName { server, name })
    }

    /// The name typed to join the server `key`, `saved` or not yet: the
    /// core picks whose name it becomes.
    pub fn name_for(
        key: ServerKey,
        saved: Option<&Server>,
        name: Option<&str>,
        global: &str,
    ) -> Result<Vec<Action>, FieldProblem> {
        let name = typed_name(saved, name, global)?;
        Ok(Vec::from_iter(
            name.map(|name| Action::JoinName { server: key, name }),
        ))
    }
}

#[cfg(test)]
mod tests {

    use super::plan;
    use super::*;
    use crate::fixture;

    const A: ServerKey = ServerKey([1; 32]);
    const B: ServerKey = ServerKey([2; 32]);

    fn server(key: ServerKey, status: Status, room: bool) -> Server {
        let room = room.then(|| Room {
            version: howl_client::VERSION,
            link: [howl_client::LinkMark::Pong {
                at_ms: 0,
                rtt_ms: 5,
                due: 0,
                lost: 0,
            }]
            .into(),
            ..fixture::room(vec![fixture::member(1, 1)])
        });
        fixture::server(key, status, room)
    }

    /// A button of an extension's sheet asks the server for the grant
    /// it names, on what the sheet showed it ask for, and a switch goes at
    /// once only on an approved extension with nothing new to decide.
    #[test]
    fn an_extension_sheet_asks_for_the_grant_it_shows() {
        use crate::extensions::{ExtensionButton, ExtensionInfo, Scopes, extension_sheet};
        let id = UserId([5; 32]);
        let wants = Scopes::PRESENCE | Scopes::CHAT_WRITE;
        let info = |grant, by: Option<UserId>, enabled| ExtensionInfo {
            id,
            name: "Dice".into(),
            avatar: None,
            version: "1.0".into(),
            wants,
            grant,
            decided: by.map_or(Scopes::NONE, |_| wants),
            enabled,
            online: false,
            by,
            at: 0,
            new_name: None,
            about: String::new(),
            commands: Vec::new(),
        };
        let mut admin = server(A, Status::Online, true);
        admin.room.as_mut().unwrap().members[0].admin = true;
        let sheet = |e: ExtensionInfo| extension_sheet(&admin, &[e], id).unwrap();
        let set = |scopes, enabled| Action::Admin {
            server: A,
            change: AdminChange::SetExtension {
                id,
                scopes,
                enabled,
                wants,
                name: "Dice".into(),
            },
        };
        let pending = sheet(info(Scopes::NONE, None, true));
        let chosen = Scopes::PRESENCE;
        let press = |s, b| plan::extension_button(A, s, b, chosen);
        assert_eq!(press(&pending, ExtensionButton::Approve), set(chosen, true));
        assert_eq!(plan::extension_switched(A, &pending, chosen), None);
        let remove = AdminChange::RemoveExtension(id);
        assert_eq!(
            press(&pending, ExtensionButton::Remove),
            plan::admin(A, remove)
        );

        let by = Some(UserId([2; 32]));
        let active = sheet(info(Scopes::PRESENCE | Scopes::CHAT_WRITE, by, true));
        let all = Scopes::PRESENCE | Scopes::CHAT_WRITE;
        assert_eq!(press(&active, ExtensionButton::Disable), set(all, false));
        assert_eq!(
            plan::extension_switched(A, &active, Scopes::CHAT_WRITE),
            Some(set(Scopes::CHAT_WRITE, true))
        );
        let off = sheet(info(Scopes::PRESENCE, by, false));
        assert_eq!(
            press(&off, ExtensionButton::Enable),
            set(Scopes::PRESENCE, true)
        );

        // It asks for a new name and `CHAT_WRITE`. Only 批准 names them,
        // for a server that approves all a request names.
        let few = Scopes::PRESENCE;
        let asking = |enabled| ExtensionInfo {
            decided: few,
            new_name: Some("Admin".into()),
            ..info(few, by, enabled)
        };
        let set = |scopes, enabled, wants, name: &str| Action::Admin {
            server: A,
            change: AdminChange::SetExtension {
                id,
                scopes,
                enabled,
                wants,
                name: name.into(),
            },
        };
        let (on, off) = (sheet(asking(true)), sheet(asking(false)));
        assert_eq!(
            press(&on, ExtensionButton::Disable),
            set(few, false, few, "Dice")
        );
        assert_eq!(
            press(&off, ExtensionButton::Enable),
            set(few, true, few, "Dice")
        );
        assert_eq!(
            plan::extension_switched(A, &off, Scopes::NONE),
            Some(set(Scopes::NONE, false, few, "Dice"))
        );
        assert_eq!(
            plan::extension_switched(A, &off, all),
            Some(set(all, false, all, "Dice")),
            "a scope switched on is answered"
        );
        assert_eq!(
            press(&on, ExtensionButton::Approve),
            set(chosen, true, wants, "Admin")
        );
    }

    /// A pressed note takes the call to its server, and moves this user
    /// to its channel only when they are elsewhere, all while its server
    /// is online.
    #[test]
    fn a_pressed_note_opens_its_own_channel() {
        let place = |channel| Place {
            server: A,
            channel: ChannelId(channel),
        };
        let online = [server(A, Status::Online, true)];
        assert_eq!(
            plan::open_note(&online[0], &place(2)),
            [
                Action::SetActive(A),
                Action::Join {
                    server: A,
                    channel: ChannelId(2)
                }
            ]
        );
        assert_eq!(
            plan::open_note(&online[0], &place(1)),
            [Action::SetActive(A)],
            "already there"
        );
        // A note of the chat read with 查看消息 keeps it, and moves no one.
        let mut reads = server(A, Status::Online, true);
        reads.room.as_mut().unwrap().viewing = Some(ChannelId(2));
        let view = |channel| Action::ViewChat {
            server: A,
            channel: Some(ChannelId(channel)),
        };
        assert_eq!(
            plan::open_note(&reads, &place(2)),
            [Action::SetActive(A), view(2)]
        );
        let on_its_way = [server(A, Status::Connecting { attempt: 1 }, true)];
        assert_eq!(plan::open_note(&on_its_way[0], &place(2)), []);
        // Out of voice the note's chat shows, and the call stays.
        let out = [out_of_voice(A)];
        assert_eq!(plan::open_note(&out[0], &place(2)), [view(2)]);
        assert_eq!(plan::open_note(&out[0], &place(1)), [], "it shows");
    }

    /// `server(.., true)` with this user out of voice.
    fn out_of_voice(key: ServerKey) -> Server {
        let mut s = server(key, Status::Online, true);
        fixture::leave_voice(&mut s);
        s
    }

    /// In voice, a note's channel moves there with the call; out of it,
    /// it shows the channel's chat and takes no call, and 加入语音 comes
    /// back in that channel with the call.
    #[test]
    fn out_of_voice_a_notes_channel_opens_its_chat_and_join_voice_comes_back_there() {
        let online = server(A, Status::Online, true);
        let join = Action::Join {
            server: A,
            channel: ChannelId(2),
        };
        assert_eq!(
            plan::join_channel(&online, ChannelId(2)),
            [Action::SetActive(A), join]
        );
        assert_eq!(plan::join_voice(&online), [], "in voice already");
        let mut out = out_of_voice(A);
        let view = Action::ViewChat {
            server: A,
            channel: Some(ChannelId(2)),
        };
        assert_eq!(plan::join_channel(&out, ChannelId(2)), [view]);
        out.room.as_mut().unwrap().viewing = Some(ChannelId(2));
        let back = Action::JoinVoice {
            server: A,
            channel: ChannelId(2),
        };
        assert_eq!(plan::join_voice(&out), [Action::SetActive(A), back]);
        let down = Server {
            status: Status::Off,
            ..out
        };
        assert_eq!(plan::join_voice(&down), []);
    }

    /// Opening a channel goes into its voice, out of voice too, with the
    /// call; in voice it moves there as a note's channel does.
    #[test]
    fn opening_a_channel_goes_into_its_voice() {
        let online = server(A, Status::Online, true);
        assert_eq!(
            plan::enter_channel(&online, ChannelId(2)),
            plan::join_channel(&online, ChannelId(2))
        );
        let out = out_of_voice(A);
        let into = Action::JoinVoice {
            server: A,
            channel: ChannelId(2),
        };
        assert_eq!(
            plan::enter_channel(&out, ChannelId(2)),
            [Action::SetActive(A), into]
        );
        let down = Server {
            status: Status::Off,
            ..out
        };
        assert_eq!(plan::enter_channel(&down, ChannelId(2)), []);
    }

    /// 状态文字 goes without surrounding spaces; empty clears it, and one
    /// the core would refuse goes nowhere.
    #[test]
    fn a_status_text_is_checked_as_a_name() {
        assert_eq!(plan::status_text("  开会 "), Ok(Some("开会".into())));
        assert_eq!(plan::status_text("  "), Ok(None));
        // Past the characters a name takes.
        let most = STATUS_TEXT_CHARS as usize;
        assert!(plan::status_text(&"长".repeat(most)).is_ok_and(|t| t.is_some()));
        let long = "长".repeat(most + 1);
        assert_eq!(plan::status_text(&long), Err(FieldProblem::BadName));
        assert_eq!(plan::status_text("a\nb"), Err(FieldProblem::BadName));
    }

    /// The chat asks for older messages only while there may be some and
    /// no page is on its way, however often the scroll asks. An empty chat
    /// asks for none and shows no line, also before its history comes.
    #[test]
    fn older_messages_are_asked_for_once_until_the_start() {
        let chat = |older| Chat {
            events: Vec::new(),
            channel: ChannelId(1),
            messages: vec![fixture::message(1, 2)],
            older,
        };
        assert_eq!(plan::older(A, &chat(Older::More)), [Action::Older(A)]);
        assert_eq!(plan::older(A, &chat(Older::Loading)), []);
        assert_eq!(plan::older(A, &chat(Older::Start)), []);
        let empty = |older| Chat {
            messages: Vec::new(),
            ..chat(older)
        };
        for older in [Older::More, Older::Start] {
            assert_eq!(plan::older(A, &empty(older)), [], "{older:?}");
            assert_eq!(scene::older(&empty(older)), None, "{older:?}");
        }
        assert_eq!(scene::older(&chat(Older::Start)), Some(Older::Start));
        assert_eq!(scene::older_line(Older::Loading), strings::OLDER_LOADING);
        assert_eq!(scene::older_line(Older::Start), strings::CHAT_START);
    }

    #[test]
    fn a_channel_name_goes_trimmed_or_not_at_all() {
        let admin = |change| Action::Admin { server: A, change };
        assert_eq!(
            plan::create_channel(A, " 游戏 "),
            Ok(admin(AdminChange::CreateChannel("游戏".into())))
        );
        assert_eq!(plan::create_channel(A, "  "), Err(FieldProblem::NeedName));
        let side = ChannelId(2);
        assert_eq!(
            plan::rename_channel(A, side, "闲聊"),
            Ok(admin(AdminChange::RenameChannel {
                channel: side,
                name: "闲聊".into()
            }))
        );
        let long = "名".repeat(1000);
        assert_eq!(
            plan::rename_channel(A, side, &long),
            Err(FieldProblem::BadName)
        );
    }

    #[test]
    fn the_mic_button_toggles_or_opens_settings_that_list_the_devices() {
        let toggle = |muted| plan::press_mic(MicButton::Toggle { muted });
        assert_eq!(toggle(true), (vec![Action::SetMuted(false)], false));
        assert_eq!(toggle(false), (vec![Action::SetMuted(true)], false));
        let broken = MicButton::Error(strings::AUDIO_NO_INPUT);
        assert_eq!(plan::press_mic(broken), (vec![], true));
        assert_eq!(plan::open_settings(), [Action::RefreshAudio]);
    }

    /// A failed message goes again only while its server is online, so a
    /// menu that opened online sends nothing after the link drops. Only
    /// its author sends it: one of the identity this device used before an
    /// import stays failed.
    #[test]
    fn a_resend_goes_only_while_online_and_as_its_author() {
        let mine = fixture::message(1, 1);
        let online = server(A, Status::Online, true);
        assert!(ChatPowers::of(Some(&online)).resends(&mine));
        let before_import = fixture::message(2, 7);
        assert!(!ChatPowers::of(Some(&online)).resends(&before_import));
        let retrying = Status::Retrying {
            attempt: 1,
            retry_at_ms: 0,
            error: Failure::Dropped,
        };
        let down = server(A, retrying, true);
        assert!(!ChatPowers::of(Some(&down)).resends(&mine));
        assert!(!ChatPowers::of(None).resends(&mine));
    }

    /// The call's leave key, on the call bar and on the system's call
    /// controls alike: 离开语音 where the server knows voice apart from
    /// being online, else 离开, which disconnects.
    #[test]
    fn the_leave_key_leaves_the_voice_where_it_can_else_disconnects() {
        let online = server(A, Status::Online, true);
        assert!(scene::can_leave_voice(&online));
        assert_eq!(
            plan::leave_call(&online),
            (Action::LeaveVoice(A), Leave::Voice)
        );
        let mut old = online.clone();
        old.room.as_mut().unwrap().presence = false;
        assert_eq!(
            plan::leave_call(&old),
            (Action::Disconnect(A), Leave::Server)
        );
        let connecting = server(A, Status::Connecting { attempt: 0 }, true);
        assert_eq!(
            plan::leave_call(&connecting),
            (Action::Disconnect(A), Leave::Server)
        );
        assert_eq!(Leave::Voice.label(), strings::LEAVE_VOICE);
        assert_eq!(Leave::Server.label(), strings::LEAVE);
    }

    /// With the sound off, the mic offers to unmute, and a press brings
    /// the sound back with the mic, even one muted before.
    #[test]
    fn the_mic_with_the_sound_off_brings_back_both() {
        let off = Settings {
            muted: true,
            sound_off: true,
            ..fixture::settings()
        };
        let button = scene::voice_status(&Audio::default(), Some(&off), false).mic;
        assert_eq!(button.label(), strings::UNMUTE);
        assert_eq!(plan::press_mic(button).0, [Action::SetMuted(false)]);
    }

    #[test]
    fn the_call_comes_only_to_a_server_joined() {
        let off = server(B, Status::Off, false);
        assert_eq!(plan::take_call(&off), [], "never connects");
        let refused = server(B, Status::Refused(Refusal::Full), false);
        assert_eq!(plan::take_call(&refused), [], "and keeps the reason");
        let retrying = Status::Retrying {
            attempt: 1,
            retry_at_ms: 1,
            error: Failure::Unreachable,
        };
        for status in [retrying, Status::Connecting { attempt: 0 }, Status::Online] {
            let s = server(B, status, false);
            assert_eq!(plan::take_call(&s), [Action::SetActive(B)], "at once");
        }
    }

    fn card<'a>(name: Option<&'a str>, addr: &'a str) -> Card<'a> {
        Card {
            name,
            addr,
            key: "",
        }
    }

    /// `plan::join` as the card's request 0.
    fn join(
        servers: &[Server],
        shown: Option<&Server>,
        global: &str,
        card: Card,
    ) -> Result<(Vec<Action>, Joined), FieldProblem> {
        plan::join(servers, shown, global, card, 0)
    }

    /// An address alone, its port left out, asks the core to learn the
    /// key; the window waits for that request's answer, keeps a failure
    /// for its line, and shows the server saved.
    #[test]
    fn an_address_alone_joins_once_the_core_learned_the_key() {
        let (actions, joined) = plan::join(&[], None, "林", card(None, " hz.example "), 4).unwrap();
        let add = Action::AddAddress {
            addr: "hz.example:7878".into(),
            channel: None,
            name: None,
            request: 4,
        };
        assert_eq!(actions, [add]);
        let Joined::Address(asked) = joined else {
            panic!("{joined:?}")
        };
        assert_eq!(asked.line_on(None), None, "nothing to say while it waits");
        let mut waiting = Some(asked);
        let answer = |request, server| Update::Added { request, server };
        let other = answer(3, Ok(B));
        assert_eq!(address_answer(&mut waiting, &other), None);
        assert_eq!(waiting, Some(asked), "another window's answer");
        for (failure, line) in [
            (Failure::Unreachable, strings::ADD_UNREACHABLE),
            (Failure::Timeout, strings::ADD_UNREACHABLE),
            (Failure::Protocol, strings::ADD_NOT_HOWL),
        ] {
            waiting = Some(asked);
            assert_eq!(address_answer(&mut waiting, &answer(4, Err(failure))), None);
            assert_eq!(waiting.and_then(|w| w.line_on(None)), Some(line));
            assert_eq!(
                waiting.and_then(|w| w.line_on(Some(A))),
                None,
                "no saved card"
            );
        }
        waiting = Some(asked);
        assert_eq!(address_answer(&mut waiting, &answer(4, Ok(A))), Some(A));
        assert_eq!(waiting, None);
        assert_eq!(address_answer(&mut waiting, &answer(4, Ok(A))), None);

        // A key with the address joins as an invite does; a bad address
        // or key asks for nothing.
        let key = "00".repeat(32);
        let keyed = Card {
            key: &key,
            ..card(None, "hz.example")
        };
        let (_, joined) = join(&[], None, "林", keyed).unwrap();
        assert!(matches!(joined, Joined::New(_)));
        assert_eq!(
            join(&[], None, "林", card(None, "hz example")),
            Err(FieldProblem::BadAddress)
        );
        let bad_key = Card {
            key: "abc",
            ..card(None, "hz.example")
        };
        assert_eq!(join(&[], None, "林", bad_key), Err(FieldProblem::BadKey));
    }

    /// 重新信任 asks the core to learn the server's key anew, which keeps
    /// the server until its address answers; a failure shows on that
    /// server's card, not on the add form. The lobby offers it only for a
    /// changed key.
    #[test]
    fn trusting_again_learns_the_key_at_the_address() {
        let changed = server(A, Status::Refused(Refusal::KeyChanged), false);
        let (actions, asked) = plan::trust_again(&changed, Some("老林".into()), 7);
        assert_eq!(
            actions,
            [Action::TrustAgain {
                server: A,
                name: Some("老林".into()),
                request: 7
            }]
        );
        let mut waiting = Some(asked);
        let failed = Update::Added {
            request: 7,
            server: Err(Failure::Unreachable),
        };
        assert_eq!(address_answer(&mut waiting, &failed), None);
        let line = |card| waiting.and_then(|w| w.line_on(card));
        assert_eq!(line(Some(A)), Some(strings::ADD_UNREACHABLE));
        assert_eq!(line(None), None, "not on the add form");
        assert_eq!(line(Some(B)), None, "not on another card");
        assert!(scene::needs_trust(&Phase::of(Some(&changed))));
        assert_eq!(
            scene::refusal_line(Refusal::KeyChanged),
            strings::REFUSED_KEY_CHANGED
        );
        let banned = server(A, Status::Refused(Refusal::Banned), false);
        let phase = Phase::of(Some(&banned));
        assert!(!scene::needs_trust(&phase) && !scene::needs_invite(&phase));
        assert_eq!(scene::refusal_line(Refusal::Banned), "已被封禁");
    }

    /// A refusal for the build names the version that gets past it, and
    /// offers neither a new invite nor a new key.
    #[test]
    fn a_refusal_for_the_build_names_the_version() {
        let v = |minor| howl_client::Version {
            major: 0,
            minor,
            patch: 1,
        };
        let line = |r| {
            let phase = Phase::of(Some(&server(A, Status::Refused(r), false)));
            assert!(!scene::needs_trust(&phase) && !scene::needs_invite(&phase));
            scene::refusal_line(r)
        };
        assert_eq!(
            line(Refusal::ClientTooOld { need: v(3) }),
            "需要 Howl 0.3.1 或更新"
        );
        assert_eq!(
            line(Refusal::ServerTooOld { server: v(1) }),
            "服务器版本 0.1.1 过旧"
        );
    }

    #[test]
    fn join_connects_the_server_in_view_and_gives_it_the_microphone() {
        let off = server(A, Status::Off, false);
        assert_eq!(
            join(&[], Some(&off), "林", card(None, "")),
            Ok((
                vec![Action::Connect(A), Action::SetActive(A)],
                Joined::Saved(A)
            ))
        );
        assert_eq!(
            join(&[], Some(&off), "", card(None, "")),
            Err(FieldProblem::NeedName),
            "no name to join with"
        );
    }

    #[test]
    fn an_invite_to_a_saved_server_keeps_its_own_name_unless_edited() {
        let link = Invite {
            addr: "h:1".into(),
            key: A,
            token: Some(Token([7; 16])),
            channel: None,
        }
        .link();
        let mut own = server(A, Status::Online, true);
        own.name = Some("小林".into());
        let saved = [own];
        let (actions, joined) = join(&saved, None, "林", card(None, &link)).unwrap();
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a, Action::SetServerName { .. } | Action::SetName(_))),
            "{actions:?}"
        );
        assert_eq!(joined, Joined::Saved(A));
        let (actions, _) = join(&saved, None, "林", card(Some("阿林"), &link)).unwrap();
        assert_eq!(
            actions[0],
            Action::JoinName {
                server: A,
                name: "阿林".into()
            }
        );
        let (actions, joined) = join(&[], None, "林", card(None, &link)).unwrap();
        assert_eq!(joined, Joined::New(A));
        assert_eq!(actions[1..], [Action::Connect(A), Action::SetActive(A)]);
        assert_eq!(
            join(&[], None, "林", card(None, "")),
            Err(FieldProblem::NeedAddress)
        );
    }

    #[test]
    fn a_name_the_core_would_refuse_is_never_kept() {
        assert_eq!(checked_name(" 林舟 "), Ok("林舟".into()));
        assert_eq!(checked_name(" "), Err(FieldProblem::NeedName));
        assert_eq!(checked_name(&"长".repeat(32)), Ok("长".repeat(32)));
        assert_eq!(checked_name(&"长".repeat(33)), Err(FieldProblem::BadName));
        assert_eq!(checked_name("a\u{7}b"), Err(FieldProblem::BadName));
        assert_eq!(
            checked_name("\u{3164}"),
            Err(FieldProblem::BadName),
            "a blank letter"
        );
        assert_eq!(
            plan::server_name(A, &"长".repeat(33), "林"),
            Err(FieldProblem::BadName)
        );
        assert_eq!(
            plan::server_name(A, " 林 ", "林"),
            Ok(Action::SetServerName {
                server: A,
                name: None
            })
        );
        assert_eq!(
            plan::name_for(A, None, Some(""), "林"),
            Err(FieldProblem::NeedName),
            "an empty name never clears the global one"
        );
    }

    /// A server added by its address alone is known only once the core
    /// learned its key, which may be a saved server's under another
    /// spelling: the name typed goes with the address, and the core
    /// gives it to that server.
    #[test]
    fn a_name_typed_with_an_address_waits_for_the_server_s_key() {
        let mut own = server(A, Status::Off, false);
        own.name = Some("小林".into());
        own.addr = "Example.com:7878".into();
        let typed = card(Some("阿林"), "example.com");
        let (actions, _) = plan::join(&[own], None, "林", typed, 5).unwrap();
        assert_eq!(
            actions,
            [Action::AddAddress {
                addr: "example.com:7878".into(),
                channel: None,
                name: Some("阿林".into()),
                request: 5,
            }]
        );
    }

    /// Opening a channel joins it, and the call comes along, from any
    /// server; only while its server is online.
    #[test]
    fn channel_join_takes_the_call_only_while_online() {
        let online = server(A, Status::Online, true);
        assert_eq!(
            plan::join_channel(&online, ChannelId(2)),
            [
                Action::SetActive(A),
                Action::Join {
                    server: A,
                    channel: ChannelId(2)
                }
            ]
        );
        let retrying = server(
            A,
            Status::Retrying {
                attempt: 1,
                retry_at_ms: 1000,
                error: Failure::Dropped,
            },
            true,
        );
        assert_eq!(plan::join_channel(&retrying, ChannelId(2)), []);
        let off = server(A, Status::Off, false);
        assert_eq!(plan::join_channel(&off, ChannelId(2)), []);
    }

    #[test]
    fn check_join_matches_plan_join() {
        let link = crate::invite::Invite {
            addr: "h:1".into(),
            key: A,
            token: None,
            channel: None,
        }
        .link();
        assert_eq!(check_join(&[], None, "", card(Some("林"), &link)), Ok(()));
        assert_eq!(
            check_join(&[], None, "", card(Some(&"甲".repeat(33)), &link)),
            Err(FieldProblem::BadName)
        );
        assert_eq!(
            check_join(&[], None, "", card(Some("林"), "howl://bad/00")),
            Err(FieldProblem::BadLink)
        );
    }

    #[test]
    fn pasting_an_invite_on_a_refused_server_carries_its_token() {
        let refused = server(A, Status::Refused(Refusal::NotMember), false);
        let token = Token([9; 16]);
        let link = Invite {
            addr: "h:1".into(),
            key: A,
            token: Some(token),
            channel: None,
        }
        .link();
        let (actions, joined) = join(
            std::slice::from_ref(&refused),
            Some(&refused),
            "林",
            card(None, &link),
        )
        .unwrap();
        assert_eq!(joined, Joined::Saved(A));
        assert_eq!(
            actions,
            vec![
                Action::AddServer {
                    key: A,
                    addr: "h:1".into(),
                    invite: Some(token),
                    channel: None,
                },
                Action::Connect(A),
                Action::SetActive(A),
            ]
        );
        assert_eq!(
            join(
                std::slice::from_ref(&refused),
                Some(&refused),
                "林",
                card(None, "bad")
            ),
            Err(FieldProblem::BadLink)
        );
        // Pasting another server's link on A's refusal card is rejected rather
        // than silently adding or switching to server B.
        let other_link = Invite {
            addr: "other:7878".into(),
            key: B,
            token: Some(Token([8; 16])),
            channel: None,
        }
        .link();
        assert_eq!(
            join(
                std::slice::from_ref(&refused),
                Some(&refused),
                "林",
                card(None, &other_link)
            ),
            Err(FieldProblem::WrongServerLink)
        );
    }

    #[test]
    fn admin_intents_validate_and_emit_the_right_actions() {
        let bob = UserId([2; 32]);
        // Every link asks two weeks.
        let (action, copy) = plan::copy_invite(A, false);
        let asked = Action::CreateInvite {
            server: A,
            days: 14,
            admin: false,
            request: copy.request,
        };
        assert_eq!(action, asked);
        assert!(matches!(
            plan::copy_invite(A, true).0,
            Action::CreateInvite { admin: true, .. }
        ));
        let with_channel = Invite {
            addr: "h:7878".into(),
            key: A,
            token: Some(Token([1; 16])),
            channel: Some("游戏".into()),
        };
        assert!(matches!(
            &plan::add(with_channel)[0],
            Action::AddServer { channel, .. } if channel.as_deref() == Some("游戏")
        ));
        let changes = [
            PersonAction::GrantAdmin,
            PersonAction::RevokeAdmin,
            PersonAction::Silence,
            PersonAction::Unsilence,
            PersonAction::Kick,
            PersonAction::Remove,
            PersonAction::Ban { ip: true },
        ]
        .map(|a| match plan::person_action(A, bob, a) {
            Action::Admin { server: A, change } => change,
            other => panic!("{other:?}"),
        });
        assert_eq!(
            changes,
            [
                AdminChange::SetAdmin {
                    user: bob,
                    admin: true
                },
                AdminChange::SetAdmin {
                    user: bob,
                    admin: false
                },
                AdminChange::Silence {
                    user: bob,
                    silenced: true
                },
                AdminChange::Silence {
                    user: bob,
                    silenced: false
                },
                AdminChange::Kick(bob),
                AdminChange::Remove(bob),
                AdminChange::Ban {
                    user: bob,
                    ip: true
                },
            ]
        );
        assert_eq!(
            plan::rename_server(A, " 杭州 "),
            Ok(Action::Admin {
                server: A,
                change: AdminChange::ServerName("杭州".into()),
            })
        );
        assert_eq!(plan::rename_server(A, " "), Err(FieldProblem::NeedName));
    }

    /// Of two requests, only the answer to the one the window waits for
    /// copies, and only while the window shows that server online; any
    /// answer to it, a refusal too, ends the wait.
    #[test]
    fn only_the_awaited_answer_copies_while_its_server_is_shown_online() {
        let online = server(A, Status::Online, true);
        let answer = |server, request, invite| Update::Invite {
            server,
            request,
            invite,
        };
        let link = Invite {
            addr: "h:1".into(),
            key: A,
            token: Some(Token([3; 16])),
            channel: None,
        };
        let ok = || Ok(link.clone());
        let (_, admin) = plan::copy_invite(A, true);
        let (_, member) = plan::copy_invite(A, false);
        let mut waiting = Some(member);
        let older = answer(A, admin.request, ok());
        assert_eq!(invite_to_copy(&mut waiting, &older, Some(&online)), None);
        let elsewhere = answer(B, member.request, ok());
        assert_eq!(
            invite_to_copy(&mut waiting, &elsewhere, Some(&online)),
            None
        );
        assert_eq!(waiting, Some(member));
        let awaited = answer(A, member.request, ok());
        let copied = invite_to_copy(&mut waiting, &awaited, Some(&online));
        assert_eq!(copied, Some(link.link()));
        assert_eq!(waiting, None);

        let refused = answer(A, admin.request, Err(Denied::NotAdmin));
        let mut waiting = Some(admin);
        assert_eq!(invite_to_copy(&mut waiting, &refused, Some(&online)), None);
        assert_eq!(waiting, None);

        let retrying = Status::Retrying {
            attempt: 1,
            retry_at_ms: 1,
            error: Failure::Dropped,
        };
        let away = server(B, Status::Online, true);
        for shown in [Some(&away), Some(&server(A, retrying, true)), None] {
            let mut waiting = Some(member);
            assert_eq!(invite_to_copy(&mut waiting, &awaited, shown), None);
            assert_eq!(waiting, None);
        }
    }
}
