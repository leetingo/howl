//! The core's latest state as every app holds it, and the one loop that
//! keeps it: the running core, its blocks as signals, the chat drafts,
//! the clock, a pressed note's conversation, the invite link asked for,
//! and the server in view. Each app adds only what it alone decides,
//! through [`Shell`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use howl_client::{CallControl, CallNotice, ImgState, MicNotice, NewerStore, ShareNotice};
use nsh_core::element::set_clipboard_text;
use nsh_core::platform::{Lifecycle, NetworkKind};
use nsh_core::prelude::*;

use crate::core::{
    AddressJoin, Audio, Ban, CanShare, ChannelId, Chat, Core, Event, FieldProblem, Hash, Held,
    ImageError, InviteCopy, InviteInfo, Lens, Linked, Media, Member, MemberInfo, Message,
    MessageFile, MessageImage, MicLevel, NotAdded, NotSent, Pick, Room, Sent, Server, ServerKey,
    Set, Settings, ShareBitrate, ShareFps, ShareProblem, ShareQuality, ShareSource, ShareStats,
    ShownSticker, Sticker, Talk, Unfetched, Update, UserId, Video, Volume, address_answer,
    invite_to_copy, now_ms,
};
use crate::cues::{self, Heard};
use crate::drafts::{self, Drafts, Fill, Place, Told};
use crate::extensions::{
    self, ExtensionButton, ExtensionInfo, ExtensionLinkAsk, ExtensionPage, ExtensionSheet,
    ExtensionSwitches, Scopes,
};
use crate::feeds::{Feed, Feeds};
use crate::files::{self, FileProblem};
use crate::images::{self, Chosen, Target};
use crate::inbox::{self, Inbox, NoteTarget};
use crate::language::Word;
use crate::notify::{self, Looking, Notes, Open};
use crate::scene::{
    self, Answer, ChatPowers, Confirm, Leave, Mark, MessageAction, MessageItem, MicButton,
    Original, PersonAction, Phase, VoiceSettings,
};
use crate::share::{self, Asked, PhoneShare, ShareButton, Watch};
use crate::stickers;
use crate::task::{outlive, owned};
use crate::theme;
use crate::transfer::Transfer;
use crate::{stats, strings};

thread_local! {
    /// The app's core, on the thread its views run on: it owns the
    /// identity file and the store.
    // Clippy misreads a const initializer on Android, whose TLS is emulated.
    #[allow(clippy::missing_const_for_thread_local)]
    static CORE: RefCell<Option<Core>> = const { RefCell::new(None) };
    // The same misread as on `CORE`.
    #[allow(clippy::missing_const_for_thread_local)]
    #[cfg(feature = "testing")]
    static LIVE: std::cell::Cell<Option<Live>> = const { std::cell::Cell::new(None) };
}

/// The state of the app that runs, for a test of the real app, which no
/// view gives it.
#[cfg(feature = "testing")]
pub fn running() -> Option<Live> {
    LIVE.get()
}

/// Why the last message, picture or file went nowhere, or a sticker of the
/// chat did not join 我的表情: what the app found, or what the core said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatProblem {
    File(FileProblem),
    Unsent(NotSent),
    NotKept(NotAdded),
}

impl ChatProblem {
    fn line(self) -> String {
        match self {
            ChatProblem::File(why) => files::problem_line(why),
            ChatProblem::Unsent(why) => drafts::unsent_line(why),
            ChatProblem::NotKept(why) => stickers::not_added_line(why).get().to_owned(),
        }
    }
}

fn active_notice<T: Clone + 'static>(now: Signal<u64>, sig: Signal<Option<(T, u64)>>) -> Option<T> {
    let (val, until) = sig.get()?;
    (now.get() < until).then_some(val)
}

/// Drops what `all` holds under each key that is `gone`. With none, its
/// readers do not wake.
fn forget<K: Clone + Eq + std::hash::Hash + 'static, V: Clone + 'static>(
    all: Signal<HashMap<K, V>>,
    gone: impl Fn(&K) -> bool,
) {
    if all.with_untracked(|all| all.keys().any(&gone)) {
        all.update(|all| all.retain(|k, _| !gone(k)));
    }
}

/// Runs one of the core's intents; `None` before the core starts and
/// after it ends.
pub fn core<R>(intent: impl FnOnce(&Core) -> R) -> Option<R> {
    CORE.with_borrow(|c| c.as_ref().map(intent))
}

impl Live {
    /// One of `scene::person_menu` on `user` of `server`, named `name`
    /// with `suffix`. What it was chosen in closes at once, as the
    /// question it may ask stands alone; it runs as the user answered
    /// that question. `ask` shows the question and resolves to the button
    /// the user pressed.
    pub fn person_action<F>(
        self,
        server: ServerKey,
        user: UserId,
        (name, suffix): (&str, Option<&str>),
        action: PersonAction,
        close: impl FnOnce(),
        ask: impl FnOnce(Confirm) -> F,
    ) where
        F: Future<Output = Answer> + 'static,
    {
        close();
        let run = move |action| {
            core(|c| c.person_action(server, user, action));
        };
        let open = self.servers.with_untracked(|all| {
            let room = all
                .iter()
                .find(|s| s.key == server)
                .and_then(|s| s.room.as_ref());
            room.is_some_and(|r| r.open)
        });
        match action.confirm(name, suffix, open) {
            None => run(action),
            Some(question) => {
                let answer = ask(question);
                outlive(async move {
                    if let Some(action) = action.answered(answer.await) {
                        run(action);
                    }
                });
            }
        }
    }
}

/// Runs `then` once the user confirmed `question`; `ask` shows it and
/// resolves to the button the user pressed.
pub fn confirmed<F>(
    question: Confirm,
    ask: impl FnOnce(Confirm) -> F,
    then: impl FnOnce() + 'static,
) where
    F: Future<Output = Answer> + 'static,
{
    let answer = ask(question);
    outlive(async move {
        if answer.await == Answer::Action {
            then();
        }
    });
}

/// Forgets `server` on this device once the user confirmed it; `ask`
/// shows the question and resolves to the button the user pressed.
pub fn remove_server<F>(server: &Server, ask: impl FnOnce(Confirm) -> F)
where
    F: Future<Output = Answer> + 'static,
{
    let key = server.key;
    confirmed(scene::remove_server_confirm(server), ask, move || {
        core(|c| c.remove_server(key));
    });
}

/// How far the chat shown is read: its newest message the server
/// numbered. A chat that shows none of the server's marks nothing, as its
/// page may still be on its way.
fn read_mark(chat: &Chat) -> Option<(ChannelId, u64)> {
    let newest = chat.messages.iter().filter_map(|m| m.seq).max()?;
    Some((chat.channel, newest))
}

/// The server whose chat this user reads now: on screen with nothing
/// over it, in the app's main window while the app is in front with the
/// focus. Notes and read marks both go by it.
pub fn reading(shell: impl Shell) -> Option<ServerKey> {
    looking(shell).reads()
}

/// Where this user can read now: in both apps, a picture opened whole
/// covers the chat.
fn looking(shell: impl Shell) -> Looking {
    let covered = shell.live().viewed().is_some();
    Looking::now(shell.focused(), shell.chat_shown().filter(|_| !covered))
}

/// Ends the core: every link closes and the store keeps what it holds.
pub fn end_core() {
    let core = CORE.take();
    drop(core);
}

/// The conversation of a pressed note or inbox entry waiting for its
/// server, and whether it opens the chat or just the channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opening {
    pub place: Place,
    pub target: NoteTarget,
}

/// What only one app decides as the core's state comes.
pub trait Shell: Copy + 'static {
    fn live(self) -> Live;

    /// A server the user added by its address alone is saved, under
    /// `server`, and listed.
    fn added(self, _server: ServerKey) {}

    /// The core lists `servers`, before they land.
    fn listed(self, _servers: &[Server]) {}

    /// Each change's blocks landed together.
    fn landed(self) {}

    /// The clipboard took the invite link of `server`.
    fn copied(self, server: ServerKey);

    /// The user pressed a note of `place`: the app shows its server.
    fn pressed(self, place: &Place);

    /// The conversation of a pressed note or inbox entry, once its server is
    /// online.
    fn opens(self, _place: &Place, _target: NoteTarget) {}

    /// A `howl:` link opened outside the app.
    fn opened(self, link: String);

    /// The app's main window has the focus. A phone's app is its one
    /// window.
    fn focused(self) -> bool {
        true
    }

    /// The server whose chat is on screen, with nothing over it but a
    /// picture opened whole.
    fn chat_shown(self) -> Option<ServerKey>;

    /// Hands `path`, a chat file's copy under its own name, to another
    /// app: the system opens it in its default app. False if none took it.
    fn hand_off(self, path: PathBuf) -> impl Future<Output = bool> + 'static {
        let opening = open_path(path);
        async move { opening.await.is_ok() }
    }

    /// Lets the user keep `path`, the identity file Howl made, where they
    /// choose: the desktop's save dialog, which offers the file's name and
    /// adds its type to a name typed without one, then a copy there. A
    /// phone shows the share sheet instead. After `Kept::Shared` the app
    /// the user chose still reads `path`.
    fn keep_file(self, path: PathBuf) -> impl Future<Output = Kept> + 'static {
        let words = |part: Option<&OsStr>| part.map(|p| p.to_string_lossy().into_owned());
        let kind = FileFilter::new(strings::IDENTITY_FILE.get(), words(path.extension()));
        let asking = file_dialog()
            .file_name(words(path.file_name()).unwrap_or_default())
            .filter(kind)
            .save_file();
        async move {
            let to = match asking.await {
                Ok(Some(to)) => to,
                Ok(None) => return Kept::Cancelled,
                Err(_) => return Kept::Failed,
            };
            match copied(move || std::fs::copy(path, to)).await {
                Some(_) => Kept::Kept,
                None => Kept::Failed,
            }
        }
    }
}

/// What `copy` gives, `None` if it failed. It runs off the app's thread,
/// which a large file or a slow disk would hold for as long.
async fn copied<T: Send + 'static>(
    copy: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Option<T> {
    blocking(copy).await.ok()?.ok()
}

/// How `Shell::keep_file` ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    /// The file is where the user chose: copied there, or the app it went
    /// to finished with it.
    Kept,
    /// The user chose an app, which reads the file after this answer and
    /// may not keep it. Android tells no more.
    Shared,
    Cancelled,
    Failed,
}

#[derive(Clone, Copy)]
pub struct Live {
    /// The servers as the apps show them: online while held through a drop.
    pub servers: Signal<Vec<Server>>,
    /// The servers held through a drop. Only `linked` reads it.
    pub(crate) held: Signal<Held>,
    pub settings: Signal<Option<Settings>>,
    pub audio: Signal<Audio>,
    pub talk: Signal<Talk>,
    /// The microphone, while a page shows the meter: `Core::show_meter`.
    pub meter: Signal<MicLevel>,
    pub chats: Signal<HashMap<ServerKey, Chat>>,
    /// Only messages already in the open chat before this batch can fade.
    pub(crate) recalls: Stored<Vec<i64>>,
    /// Each server's member list as it last gave it, once this user asked
    /// for it: every member to an admin, those online then to anyone else.
    pub members: Signal<HashMap<ServerKey, Vec<MemberInfo>>>,
    pub drafts: Signal<Drafts>,
    /// The mentions and shares this run saw, for the notifications page.
    pub inbox: Signal<Inbox>,
    /// The server the user picked last, which stays in view after 离开.
    pub picked: Signal<Option<ServerKey>>,
    /// No server is in view: this user's card asks where to connect, for
    /// a server to add.
    pub adding: Signal<bool>,
    /// The conversation of the note pressed last, until its server is
    /// online to open it.
    pub opening: Signal<Option<Opening>>,
    /// The invite link the user asked to copy, until its answer comes.
    invite: Signal<Option<InviteCopy>>,
    /// The server added by its address alone, from 加入 or 重新信任 until
    /// the core saved it; a failure stays for its line.
    pub address: Signal<Option<AddressJoin>>,
    /// Each server's bans, as the server last answered an admin.
    pub bans: Signal<HashMap<ServerKey, Vec<Ban>>>,
    /// Each server's invite links still open that this user sees, as the
    /// server last answered.
    pub invites: Signal<HashMap<ServerKey, Vec<InviteInfo>>>,
    /// Each server's extensions, as the server last told them.
    pub extensions: Signal<HashMap<ServerKey, Vec<ExtensionInfo>>>,
    /// Each server's set of stickers, in the order added, and 我的表情,
    /// newest first, as the core last told them. A set that is not here is
    /// empty.
    pub stickers: Signal<HashMap<Set, Vec<ShownSticker>>>,
    /// What became of the images the user chose for each set.
    adding_stickers: Signal<HashMap<Set, stickers::Adding>>,
    /// The extension link 添加扩展 asked for, until its sheet closes.
    pub extension_link: Signal<Option<ExtensionLinkAsk>>,
    /// A command a bot's card wrote into a draft, until its composer
    /// takes the focus and the caret.
    pub fill: Signal<Option<Fill>>,
    /// Now in ms since the Unix epoch: as each change lands, and a few
    /// times a second while a line on screen shows time. Else it stands
    /// still, so a deadline counts from `now_ms`, not from it.
    pub now: Signal<u64>,
    /// False until the core first lists its servers, so a returning user
    /// never sees the first launch flash by.
    pub loaded: Signal<bool>,
    /// This device shows a watched share; false until `Event::Device`.
    pub decodes: Signal<bool>,
    /// What this device may share; `None` until `Event::Device`.
    pub shares: Signal<Option<CanShare>>,
    /// The most pictures a second this device's shares send; 60 until
    /// `Event::Device`.
    pub most_fps: Signal<u32>,
    /// The newest stats of each server's shares, while `Core::show_stats`
    /// is on.
    pub stats: Signal<HashMap<ServerKey, ShareStats>>,
    /// Why the picker or the camera could not open, until when in ms
    /// since the Unix epoch.
    pub pick_problem: Signal<Option<(ShareProblem, u64)>>,
    /// The size in pixels of what this user picked to share last, which
    /// the quality menu's choices follow; `None` before the first pick,
    /// and for a window, which the user can resize while it is shared.
    pub picked_size: Signal<Option<(u32, u32)>>,
    /// Why an image the user chose was of no use, until the time in ms
    /// since the Unix epoch.
    pub bad_image: Signal<Option<(ImageError, u64)>>,
    /// The picture opened whole: its server and its message.
    pub viewing: Signal<Option<(ServerKey, i64)>>,
    /// Why the last message, picture or file the user sent, or file they
    /// asked for, went nowhere, and in which chat, until the time in ms
    /// since the Unix epoch.
    chat_problem: Signal<Option<((Place, ChatProblem), u64)>>,
    /// The core died, for good: the app shows `NoCore::Died`.
    pub died: Signal<bool>,
    /// When the last line that shows for a while ends: the clock ticks
    /// until then.
    notices_until: Signal<u64>,
    /// The files the user asked to save or open, until they are here.
    handing: Signal<Vec<Handing>>,
    /// Where 导出身份 or 导入身份 stands.
    pub transfer: Signal<Transfer>,
    /// The views that show each `Feed`.
    feeds: Feeds,
}

/// A file the user asked for, which goes on once the core has it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Handing {
    /// The chat they pressed it in.
    at: Place,
    file: Hash,
    name: String,
    /// The path a desktop's save dialog gave; `None` on a phone, which
    /// opens it in another app.
    to: Option<PathBuf>,
}

impl Default for Live {
    fn default() -> Live {
        Live {
            servers: signal(Vec::new()),
            held: signal(Held::default()),
            settings: signal(None),
            audio: signal(Audio::default()),
            talk: signal(Talk::default()),
            meter: signal(MicLevel::default()),
            chats: signal(HashMap::new()),
            recalls: stored(Vec::new()),
            members: signal(HashMap::new()),
            drafts: signal(Drafts::default()),
            inbox: signal(Inbox::default()),
            picked: signal(None),
            adding: signal(false),
            opening: signal(None),
            invite: signal(None),
            address: signal(None),
            bans: signal(HashMap::new()),
            invites: signal(HashMap::new()),
            extensions: signal(HashMap::new()),
            stickers: signal(HashMap::new()),
            adding_stickers: signal(HashMap::new()),
            extension_link: signal(None),
            fill: signal(None),
            now: signal(now_ms()),
            loaded: signal(false),
            decodes: signal(false),
            shares: signal(None),
            most_fps: signal(ShareFps::F60.fps()),
            stats: signal(HashMap::new()),
            pick_problem: signal(None),
            picked_size: signal(None),
            bad_image: signal(None),
            viewing: signal(None),
            chat_problem: signal(None),
            died: signal(false),
            notices_until: signal(0),
            handing: signal(Vec::new()),
            transfer: signal(Transfer::default()),
            feeds: Feeds::new(),
        }
    }
}

/// What the phone's call notification or Live Activity shows of the
/// call, apart from its words: `Live::call_notice`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CallShown {
    /// The call's server; `None` out of a call.
    key: Option<ServerKey>,
    channel: String,
    /// The call's server's name; `""` out of a call.
    server: String,
    /// Whether the microphone is muted; `None` for no mic key.
    mic: Option<bool>,
    leave: Option<Leave>,
}

impl CallShown {
    /// The notification in the language shown, of a call that began at
    /// `since`.
    fn words(&self, since: Option<u64>) -> CallNotice<'_> {
        CallNotice {
            title: strings::CALL_TITLE.get(),
            category: strings::CALL_CATEGORY.get(),
            channel: &self.channel,
            server: &self.server,
            since,
            mic: self.mic.map(|muted| MicNotice {
                muted,
                label: MicButton::Toggle { muted }.label().get(),
            }),
            leave: self.leave.map(|l| l.label().get()),
        }
    }
}

/// When this user's voice began on each server that keeps it, in ms by
/// this device's clock: the start of the call on that server. Within one
/// server's voice a mute, a language, a channel or a reconnect keeps it.
#[derive(Debug, Default)]
struct VoiceStarts(HashMap<ServerKey, u64>);

impl VoiceStarts {
    /// Drops the start of each server whose voice ended, so a later join
    /// there begins a new call.
    fn keep(&mut self, voiced: &[ServerKey]) {
        self.0.retain(|key, _| voiced.contains(key));
    }

    /// The start of the call on `call`'s server: the one it kept, else
    /// `now`, where the call on that server begins.
    fn of(&mut self, call: Option<ServerKey>, now: u64) -> Option<u64> {
        call.map(|key| *self.0.entry(key).or_insert(now))
    }
}

/// Hands `send` each change of the call's notice, with when the call
/// began by `now`, and the notice again once the app may notify,
/// `granted`: Android drops a call's notification posted before that.
fn call_notices(
    live: Live,
    granted: impl Fn() -> bool + 'static,
    now: impl Fn() -> u64 + 'static,
    send: impl Fn(CallNotice<'_>) + 'static,
) {
    let granted = computed(granted);
    let notice = computed(move || live.call_notice());
    let voiced = computed(move || live.voiced());
    let starts = Rc::new(RefCell::new(VoiceStarts::default()));
    // The call's server is always one in voice, so the two effects may
    // run in either order.
    effect({
        let starts = Rc::clone(&starts);
        move || voiced.with(|v| starts.borrow_mut().keep(v))
    });
    effect(move || {
        // Read only to send the same notice again.
        granted.get();
        notice.with(|n| {
            let since = starts.borrow_mut().of(n.key, now());
            send(n.words(since));
        })
    });
}

/// How the device reaches the network, as the platform tells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reach {
    kind: NetworkKind,
    wakes: u32,
    front: bool,
}

impl Reach {
    fn now() -> Reach {
        Reach {
            kind: network().kind,
            wakes: wake_count(),
            front: lifecycle() == Lifecycle::Active,
        }
    }

    /// Whether links waiting to retry may dial now, and those online must
    /// show they still work: a new network, a wake from sleep, or a phone
    /// back in front (phones sleep into the background). With no network
    /// there is nothing to dial, and the core lets one such dial in per
    /// wait: the network's return takes it.
    fn redials(self, now: Reach) -> bool {
        now.kind != NetworkKind::None
            && (now.wakes != self.wakes || (now.front && !self.front) || now.kind != self.kind)
    }
}

/// Why no core runs: `start` started none, or it died. The app then shows
/// one page, which says `lines`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoCore {
    /// A later build of Howl wrote the client's data. The core reads none
    /// of it and leaves it as it is; only an update gets past it.
    NewerData,
    /// The client's data does not open: a full disk is enough, as is a
    /// damaged file, which the core never replaces.
    Unreadable,
    /// The core started and died: `Live::died`.
    Died,
}

impl NoCore {
    /// What is wrong, then what to do about it.
    pub fn lines(self) -> (Word, Word) {
        match self {
            NoCore::NewerData => (strings::NEWER_DATA, strings::UPDATE_HOWL),
            NoCore::Unreadable => (strings::UNREADABLE_DATA, strings::CHECK_STORAGE),
            NoCore::Died => (strings::CORE_DIED, strings::RESTART_HOWL),
        }
    }

    /// An update gets past it, so the page has 打开发布页: the updater in
    /// the settings is out of reach.
    pub fn needs_update(self) -> bool {
        self == NoCore::NewerData
    }
}

/// Starts the core on `dir` with the voice `media` and the share and
/// watch `video`, and keeps `shell`'s `Live` as the core changes: one
/// batch per change, so no view sees half of it. Each change then plays
/// its cue, shows its notes and keeps the call notification, whose keys
/// act as the call bar's.
pub fn start(
    shell: impl Shell,
    dir: &Path,
    media: Box<dyn Media>,
    video: Arc<dyn Video>,
) -> Result<(), NoCore> {
    let live = shell.live();
    let (started, mut updates) =
        Core::start(dir, media, video).map_err(|e| match NewerStore::of(&e) {
            Some(_) => NoCore::NewerData,
            None => {
                howl_client::log(format_args!("howl: the data does not open: {e}"));
                NoCore::Unreadable
            }
        })?;
    CORE.set(Some(started));
    #[cfg(feature = "testing")]
    LIVE.set(Some(live));
    notify::on_press(move |place| {
        batch(|| {
            shell.pressed(&place);
            live.opening.set(Some(Opening {
                place,
                target: NoteTarget::Chat,
            }));
        });
        live.open_pressed(shell);
    });
    let notes = Notes::start((live.servers, live.settings), move || looking(shell));
    effect(move || live.mark_read(reading(shell)));
    live.feeds.follow(|feed, on| {
        core(|c| match feed {
            Feed::Preview => c.set_preview(on),
            Feed::Stats => c.show_stats(on),
            Feed::Meter => c.show_meter(on),
        });
    });
    let told = RefCell::new(Told::default());
    effect(move || {
        for (at, draft) in live.drafts.with(|d| told.borrow_mut().changes(d)) {
            core(|c| c.keep_draft(at, draft));
        }
    });
    let reach = RefCell::new(None::<Reach>);
    effect(move || {
        let now = Reach::now();
        if reach.replace(Some(now)).is_some_and(|was| was.redials(now)) {
            core(|c| c.network_changed());
        }
    });
    // The servers where this user can use a share: those that keep them in
    // voice, while the app is in front.
    let shares_in = computed(move || match lifecycle() {
        Lifecycle::Active => live.voiced(),
        _ => Vec::new(),
    });
    effect(move || {
        if !shares_in.get().is_empty() && untracked(|| live.lacks_shares()) {
            core(|c| c.learn_device());
        }
    });
    // The words go before the first block, and again in each language the
    // user picks: the notification can show as soon as a server is online,
    // before the room names a channel. Only a change, or the grant to
    // notify, goes to the system, which drops a notification's updates
    // beyond a few a second.
    let answer = notes.answer();
    call_notices(
        live,
        move || answer.get() == Some(notify::Permission::Granted),
        now_ms,
        howl_client::set_call_notice,
    );
    effect(|| {
        howl_client::set_share_notice(ShareNotice {
            channel: strings::SHARE_NOTICE_CATEGORY.get(),
            title: strings::SHARE_NOTICE_TITLE.get(),
        });
    });
    owned(async move {
        while let Some(event) = updates.next().await {
            let (blocks, held) = match event {
                Event::Blocks { blocks, held } => (blocks, held),
                Event::Answer(answer) => {
                    live.answer(answer);
                    continue;
                }
                Event::Control(control) => {
                    live.call_control(control);
                    continue;
                }
                Event::Device(device) => {
                    batch(|| {
                        live.decodes.set(device.decodes);
                        live.shares.set(Some(device.shares));
                        live.most_fps.set(device.most_fps);
                    });
                    continue;
                }
            };
            let was = live.heard();
            notes.pass(&blocks);
            let mut inbox = live.inbox.get_untracked();
            inbox.pass(&blocks);
            if live.inbox.with_untracked(|i| *i != inbox) {
                live.inbox.set(inbox);
            }
            batch(|| {
                // A retry's time arrives with its block: its countdown
                // starts from now, not from the last tick.
                live.now.set(now_ms());
                live.recalls.with(Vec::clear);
                for block in blocks {
                    live.apply(shell, block);
                }
                if let Some(held) = held {
                    live.held.set(held);
                }
                shell.landed();
            });
            if let Some(cue) = cues::cue(&was, &live.heard()) {
                core(|c| c.play(cue));
            }
            notes.settle(false);
            live.open_pressed(shell);
        }
        // `end_core` takes the core before it ends it, so one still here
        // died. What is left of it ends, and with the servers the call goes
        // from the tray and from the phone's notification.
        if CORE.take().is_some() {
            batch(|| {
                live.servers.set(Vec::new());
                live.died.set(true);
            });
        }
    });
    effect(move || {
        let background = lifecycle() == Lifecycle::Background;
        core(|c| c.set_background(background));
    });
    live.close_gone_viewer();
    live.forget_opening_elsewhere();
    let ticks = computed(move || live.ticks());
    effect(move || {
        if ticks.get() {
            live.now.set(now_ms());
            // Owned by this run of the effect, so it ends as the effect
            // runs again.
            set_interval(Duration::from_millis(250), move || live.now.set(now_ms()));
        }
    });
    owned(async move {
        loop {
            shell.opened(next_url_scheme_open().await);
        }
    });
    Ok(())
}

impl Live {
    /// While the calling view is mounted, it shows `feed` whenever `seen`
    /// holds: the core gathers a feed while any view shows it.
    pub fn shows(self, feed: Feed, seen: impl Fn() -> bool + 'static) {
        self.feeds.shows(feed, seen);
    }

    /// Takes in one of the core's blocks. The loop does it for each; a
    /// test hands them in itself.
    pub fn apply(self, shell: impl Shell, block: Update) {
        match block {
            Update::Servers(servers) => {
                // What the app keeps about a server goes with it.
                if self.drafts.with_untracked(|d| d.outlives(&servers)) {
                    self.drafts.update(|d| d.retain(&servers));
                }
                if (self.picked.get_untracked())
                    .is_some_and(|k| !servers.iter().any(|s| s.key == k))
                {
                    self.picked.set(None);
                }
                let was_admin = |key: ServerKey| -> Option<bool> {
                    self.servers.with_untracked(|prev| {
                        prev.iter()
                            .find(|s| s.key == key)
                            .and_then(|s| s.room.as_ref().map(scene::is_admin))
                    })
                };
                let gone = |k: &ServerKey| !servers.iter().any(|s| s.key == *k);
                // What a role saw goes with it, until the core's answer
                // for the new role.
                let changed: Vec<_> = (servers.iter())
                    .filter(|s| was_admin(s.key) != s.room.as_ref().map(scene::is_admin))
                    .map(|s| s.key)
                    .collect();
                let unseen = |k: &ServerKey| gone(k) || changed.contains(k);
                forget(self.invites, unseen);
                forget(self.bans, unseen);
                forget(self.extensions, gone);
                forget(self.stats, gone);
                // `adding_stickers` stays: it counts what is still on its
                // way, and each such image counts it down.
                forget(self.stickers, |set| set.is_some_and(|k| gone(&k)));
                shell.listed(&servers);
                self.servers.set(servers);
                self.loaded.set(true);
            }
            Update::Drafts(kept) => self.drafts.update(|d| d.load(kept)),
            Update::Settings(settings) => self.settings.set(Some(settings)),
            Update::Audio(audio) => self.audio.set(audio),
            Update::Talk(talk) => self.talk.set(talk),
            Update::Meter(level) => self.meter.set(level),
            Update::Chat { server, chat } => {
                self.chats.update(|all| match chat {
                    Some(chat) => {
                        all.insert(server, chat);
                    }
                    None => {
                        all.remove(&server);
                    }
                });
            }
            Update::Recalled {
                server,
                which,
                live,
            } => {
                if live && untracked(|| shell.chat_shown()) == Some(server) {
                    self.chats.with_untracked(|chats| {
                        if let Some(chat) = chats.get(&server) {
                            self.recalls.with(|heard| {
                                heard.extend(chat.messages.iter().filter_map(|m| {
                                    which.takes(chat.channel, m.seq?).then_some(m.id)
                                }));
                            });
                        }
                    });
                }
                if (self.drafts).with_untracked(|d| !d.answering(server, &which).is_empty()) {
                    self.drafts.update(|d| d.recalled(server, &which));
                }
            }
            Update::Stickers { server, stickers } => self.stickers.update(|all| {
                if stickers.is_empty() {
                    all.remove(&server);
                } else {
                    all.insert(server, stickers);
                }
            }),
            Update::Invite { server, .. } => {
                // A list of the server's invites asked for before goes
                // on to show the new one.
                if self.invites.with_untracked(|all| all.contains_key(&server)) {
                    core(|c| c.list_invites(server));
                }
                let mut waiting = self.invite.get_untracked();
                let shown = untracked(|| self.server());
                let link = invite_to_copy(&mut waiting, &block, shown.as_ref());
                self.invite.set(waiting);
                if let Some(link) = link {
                    drop(set_clipboard_text(link));
                    shell.copied(server);
                }
            }
            Update::Members { server, members } => self.members.update(|all| {
                if members.is_empty() {
                    all.remove(&server);
                } else {
                    all.insert(server, members);
                }
            }),
            Update::Added { .. } => {
                let mut waiting = self.address.get_untracked();
                let saved = address_answer(&mut waiting, &block);
                self.address.set(waiting);
                if let Some(server) = saved {
                    shell.added(server);
                }
            }
            Update::Bans { server, bans } => self.bans.update(|all| {
                all.insert(server, bans);
            }),
            Update::Invites { server, invites } => self.invites.update(|all| {
                all.insert(server, invites);
            }),
            Update::Extensions { server, extensions } => self.extensions.update(|all| {
                all.insert(server, extensions);
            }),
            Update::ExtensionLink { .. } => {
                let mut asked = self.extension_link.get_untracked();
                if asked.as_mut().is_some_and(|a| a.answer(&block)) {
                    self.extension_link.set(asked);
                }
            }
            Update::BadImage(why) => self.refuse_image(why),
            Update::Fetched { server, file, got } => {
                let mut asked = self.handing.get_untracked();
                let (done, left) = asked
                    .drain(..)
                    .partition(|h: &Handing| (h.at.server, h.file) == (server, file));
                self.handing.set(left);
                for h in done {
                    match &got {
                        Ok(path) => self.hand(shell, h, path.clone()),
                        Err(Unfetched::Gone) => self.refuse_file(&h.at, FileProblem::Expired),
                        Err(Unfetched::Failed) => self.refuse_file(&h.at, FileProblem::NotSaved),
                    }
                }
            }
            Update::Stats { server, stats } => self.stats.update(|all| {
                all.insert(server, stats);
            }),
        }
    }

    /// Whether something on screen follows the clock: a wait for a retry,
    /// also of the server in view with no call, or a line that ends.
    fn ticks(&self) -> bool {
        self.phase().is_waiting_to_retry()
            || self.call_phase().is_waiting_to_retry()
            || self.now.get() < self.notices_until.get()
    }

    /// Until when, on [`Live::now`], a line that shows for a while from now
    /// shows.
    pub fn notice_until(self) -> u64 {
        let until = now_ms() + theme::DURATION_NOTICE as u64;
        self.notices_until.set(until);
        until
    }

    /// Shows why an image the user chose was of no use, for a while.
    fn refuse_image(self, why: ImageError) {
        self.bad_image.set(Some((why, self.notice_until())));
    }

    /// The line that says why the last image the user chose was of no
    /// use, while it shows.
    pub fn bad_image_line(&self) -> Option<Word> {
        active_notice(self.now, self.bad_image).map(images::bad_image_line)
    }

    /// Uses the images the user chose as `to` says, each in turn; the
    /// line says why one was of no use.
    pub fn use_images(self, to: &Target, chosen: Vec<Chosen>) {
        if !chosen.is_empty() {
            self.bad_image.set(None);
        }
        for image in chosen {
            match image {
                Ok(bytes) => {
                    core(|c| c.use_image(to, bytes));
                }
                Err(why) => self.refuse_image(why),
            }
        }
    }

    /// Shows the system's picker for `to`, and uses what the user picks.
    pub fn pick_image(self, to: Target) {
        let picking = pick_images(to.request());
        outlive(async move {
            let files = picking.await;
            self.use_images(&to, images::picked(files));
        });
    }

    /// Shows for a while, under the chat at `at` alone, why what the user
    /// asked for there went nowhere.
    fn refuse(self, at: &Place, why: ChatProblem) {
        (self.chat_problem).set(Some(((*at, why), self.notice_until())));
    }

    /// Shows why a file the user chose or asked for went nowhere.
    fn refuse_file(self, at: &Place, why: FileProblem) {
        self.refuse(at, ChatProblem::File(why));
    }

    /// The core's answer to a draft sent: the draft goes, or stays and a
    /// line says why.
    fn answer(self, answer: drafts::Answer) {
        if let Err(why) = answer.kept {
            self.refuse(&answer.sent.at, ChatProblem::Unsent(why));
        }
        self.drafts.update(|d| d.answer(answer));
    }

    /// Runs `action`, one of `scene::message_menu`, on message `id` of the
    /// chat at `at`, as that menu would offer it now: a menu keeps the
    /// items it opened with, also for a message recalled since.
    pub fn message_action(self, at: &Place, id: i64, action: MessageAction) {
        let server = untracked(|| self.linked_on(at.server));
        let message = self.chats.with_untracked(|all| {
            let chat = all.get(&at.server).filter(|c| c.channel == at.channel)?;
            chat.messages.iter().find(|m| m.id == id).cloned()
        });
        let Some(m) = message else { return };
        let run = MessageItem {
            action,
            enabled: true,
        };
        let powers = ChatPowers::of(server.as_deref());
        if !untracked(|| self.message_menu(powers, &m)).contains(&run) {
            return;
        }
        match action {
            MessageAction::Reply => self.reply_to(at, Original::of(&m)),
            MessageAction::Copy => drop(set_clipboard_text(m.text)),
            MessageAction::KeepSticker => {
                if let Some(shown) = m.sticker {
                    self.keep_sticker(at, shown.sticker);
                }
            }
            MessageAction::Recall(_) => {
                core(|c| c.recall(id));
            }
            MessageAction::Resend => {
                if let Some(server) = server {
                    self.resend(at, &server, &m);
                }
            }
            MessageAction::Discard => {
                core(|c| c.discard(id));
            }
        }
    }

    /// What the messages of `server`'s chat offer now. What needs the
    /// link dims as it drops, held or not.
    pub fn chat_powers(&self, server: Option<Server>) -> ChatPowers {
        let mut powers = ChatPowers::of(server.as_ref());
        powers.online &= server.is_some_and(|s| self.linked(s).is_some());
        powers
    }

    /// `scene::message_menu` of `m` in a chat of `powers`, for this user's
    /// 我的表情.
    pub fn message_menu(&self, powers: ChatPowers, m: &Message) -> Vec<MessageItem> {
        // Only a sticker's menu follows the set.
        if m.sticker.is_none() {
            return scene::message_menu(powers, m, &[]);
        }
        self.stickers.with(|all| {
            let mine = all.get(&None).map_or(&[][..], Vec::as_slice);
            scene::message_menu(powers, m, mine)
        })
    }

    /// The draft at `at` answers `original`, and the field takes the focus
    /// at the draft's end; `None` drops what it answers.
    pub fn reply_to(self, at: &Place, original: Option<Original>) {
        let fill = original.is_some().then(|| Fill {
            at: *at,
            caret: (self.drafts).with_untracked(|d| d.get(at).encode_utf16().count()),
        });
        self.drafts.update(|d| d.answers(*at, original));
        if fill.is_some() {
            self.fill.set(fill);
        }
    }

    /// Sends a failed message of the chat at `at`, on `server`, again; the
    /// line says why it stays failed, as for a new message.
    fn resend(self, at: &Place, server: &Linked, m: &Message) {
        let Some(sent) = core(|c| c.resend(server, m)).flatten() else {
            return;
        };
        let at = *at;
        outlive(async move {
            if let Err(why) = sent.await {
                self.refuse(&at, ChatProblem::Unsent(why));
            }
        });
    }

    /// The runs of message `m` in the chat of `server`, as
    /// `scene::text_runs` cuts them by the bots the server lists.
    pub fn text_runs(&self, server: Option<ServerKey>, m: &Message) -> Vec<scene::TextRun> {
        self.extensions.with(|all| {
            let bots = server.and_then(|s| all.get(&s));
            scene::text_runs(m, bots.map_or(&[], Vec::as_slice))
        })
    }

    /// The line under the chat's field at `at`: why the last message or
    /// file there went nowhere, while it shows, else why the draft cannot
    /// go.
    pub fn composer_line(&self, at: Option<&Place>) -> Option<String> {
        let at = at?;
        match active_notice(self.now, self.chat_problem) {
            Some((place, why)) if place == *at => Some(why.line()),
            _ => self.drafts.with(|d| drafts::draft_line(d.get(at))),
        }
    }

    /// Has the core send a picture, a file or a sticker to `at` as `send`
    /// says, given the message it answers: the one the draft there answers,
    /// which goes with it. If it goes nowhere, a line says why, and the draft
    /// has its reply again. The draft's text stays.
    fn send_alone<F>(self, at: &Place, send: impl FnOnce(&Core, Option<u64>) -> F)
    where
        F: Future<Output = Sent> + 'static,
    {
        let mut reply = None;
        if (self.drafts).with_untracked(|d| d.reply(at).is_some()) {
            self.drafts.update(|d| reply = d.take_reply(at));
        }
        let seq = reply.as_ref().map(|o| o.seq);
        let Some(sent) = core(|c| send(c, seq)) else {
            return;
        };
        let at = *at;
        outlive(async move {
            if let Err(why) = sent.await {
                self.refuse(&at, ChatProblem::Unsent(why));
                self.drafts.update(|d| d.give_back(&at, reply));
            }
        });
    }

    /// Sends `shown` to `at` as a message of its own, once its picture is
    /// here for the user to see; whether it is.
    pub fn send_sticker(self, at: &Place, shown: &ShownSticker) -> bool {
        let here = matches!(shown.state, ImgState::Ready(_));
        if here {
            self.chat_problem.set(None);
            self.send_alone(at, |c, reply| c.say_sticker(at, shown.sticker, reply));
        }
        here
    }

    fn keep_sticker(self, at: &Place, sticker: Sticker) {
        let Some(added) = core(|c| c.keep_sticker(sticker)) else {
            return;
        };
        let at = *at;
        outlive(async move {
            if let Err(why) = added.await {
                self.refuse(&at, ChatProblem::NotKept(why));
            }
        });
    }

    /// Whether the server in view takes stickers, as the apps show it.
    pub fn sends_stickers(&self) -> bool {
        (self.server().and_then(|s| s.room)).is_some_and(|room| room.rights.send_stickers)
    }

    /// The stickers of `set`.
    pub fn stickers_in(&self, set: Set) -> Vec<ShownSticker> {
        (self.stickers).with(|all| all.get(&set).cloned().unwrap_or_default())
    }

    /// How many images the user chose for `set` have not joined it yet.
    pub fn adding_to(&self, set: Set) -> usize {
        (self.adding_stickers).with(|all| all.get(&set).map_or(0, |a| a.left))
    }

    /// The line that says why not all the images the user chose for `set`
    /// join it, while it shows.
    pub fn sticker_line(&self, set: Set) -> Option<String> {
        let now = self.now.get();
        (self.adding_stickers).with(|all| all.get(&set)?.line(now))
    }

    /// Makes a sticker of each image the user chose and adds it to `set`,
    /// one after another. A line says why one did not join.
    pub fn add_stickers(self, set: Set, chosen: Vec<files::Chosen>) {
        if chosen.is_empty() {
            return;
        }
        // One batch, as `notice_until` starts the clock, and the line that
        // reads it must not read `adding_stickers` in the middle of a change.
        let adding = move |change: &dyn Fn(&mut stickers::Adding)| {
            batch(|| (self.adding_stickers).update(|all| change(all.entry(set).or_default())));
        };
        adding(&stickers::Adding::pick);
        for one in chosen {
            let source = match one {
                Ok((_, source)) => source,
                Err(FileProblem::TooMany(most)) => {
                    adding(&|a| a.cut(most, self.notice_until()));
                    continue;
                }
                Err(why) => {
                    let why = match why {
                        FileProblem::TooLarge => strings::IMAGE_TOO_LARGE,
                        _ => strings::IMAGE_UNREADABLE,
                    };
                    adding(&|a| a.fail(why, self.notice_until()));
                    continue;
                }
            };
            let Some(added) = core(|c| c.make_sticker(set, source)) else {
                continue;
            };
            adding(&|a| a.left += 1);
            outlive(async move {
                let added = added.await;
                adding(&|a| a.settle(added, self.notice_until()));
            });
        }
    }

    /// On the desktop: shows the system's dialog that opens files, and adds
    /// what the user chooses to `set`. The answer comes as the dialog closes:
    /// it gives paths, which the core reads after that.
    pub fn choose_sticker_files(self, set: Set) -> impl Future<Output = ()> + 'static {
        let asking = file_dialog().open_files();
        async move {
            // A dialog that failed chose nothing.
            let chosen = files::chosen(asking.await.unwrap_or_default(), stickers::AT_ONCE);
            self.add_stickers(set, chosen);
        }
    }

    /// On a phone: shows the system's picker of files, and adds what the user
    /// picks to `set`.
    pub fn pick_sticker_files(self, set: Set) {
        self.pick_stickers(set, pick_files(stickers::files()));
    }

    /// Shows the system's photo picker, as `pick_sticker_files` does.
    pub fn pick_sticker_photos(self, set: Set) {
        self.pick_stickers(set, pick_images(stickers::photos()));
    }

    fn pick_stickers(
        self,
        set: Set,
        picking: impl Future<Output = Vec<nsh_core::picker::PickedFile>> + 'static,
    ) {
        outlive(async move {
            let picked = picking.await;
            self.add_stickers(set, files::picked(picked, stickers::AT_ONCE));
        });
    }

    /// Sends each file the user chose to `at`, in a message of its own: the
    /// core makes a picture of it if it can, else sends it as a file. The
    /// first answers what the draft there answers. A line says why one went
    /// nowhere.
    pub fn send_chosen(self, at: &Place, chosen: Vec<files::Chosen>) {
        if !chosen.is_empty() {
            self.chat_problem.set(None);
        }
        for one in chosen {
            match one {
                Ok((name, source)) => {
                    self.send_alone(at, |c, reply| c.attach(at, name, source, reply));
                }
                Err(why) => self.refuse_file(at, why),
            }
        }
    }

    fn pick_attach(
        self,
        at: Place,
        picking: impl Future<Output = Vec<nsh_core::picker::PickedFile>> + 'static,
    ) {
        outlive(async move {
            let picked = picking.await;
            self.send_chosen(&at, files::picked(picked, files::AT_ONCE));
        });
    }

    /// Shows the system's picker for files of any type, as Discord's +,
    /// and sends what the user picks to `at`.
    pub fn pick_file(self, at: Place) {
        self.pick_attach(at, pick_files(files::request()));
    }

    /// Shows the system's photo picker, and sends what the user picks to
    /// `at`, as `pick_file` does.
    pub fn pick_photos(self, at: Place) {
        self.pick_attach(at, pick_images(files::photos()));
    }

    /// On a phone: fetches the file of `m`, in the chat at `at`, then opens
    /// it in another app under its own name.
    pub fn open_file(self, at: &Place, m: &Message) {
        if let Some(file) = &m.file {
            self.fetch_file(at, file, None);
        }
    }

    /// On the desktop: asks where to save the file of `m`, in the chat at
    /// `at`, with the system's save dialog, which offers its name, and saves
    /// it there once fetched. The fetch starts at once, while the dialog
    /// shows.
    pub fn save_file(self, at: &Place, m: &Message) {
        let Some(file) = m.file.clone() else { return };
        if !files::reachable(&file) {
            return self.refuse_file(at, FileProblem::Expired);
        }
        core(|c| c.fetch_file(at.server, &file));
        let asking = file_dialog().file_name(&file.name).save_file();
        let at = *at;
        outlive(async move {
            match asking.await {
                Ok(Some(to)) => self.fetch_file(&at, &file, Some(to)),
                Ok(None) => {}
                Err(_) => self.refuse_file(&at, FileProblem::NotSaved),
            }
        });
    }

    /// Fetches the file and waits for it, to hand it on as `to` says.
    fn fetch_file(self, at: &Place, file: &MessageFile, to: Option<PathBuf>) {
        if !files::reachable(file) {
            return self.refuse_file(at, FileProblem::Expired);
        }
        core(|c| c.fetch_file(at.server, file));
        let handing = Handing {
            at: *at,
            file: file.hash,
            name: file.name.clone(),
            to,
        };
        // A second press while it loads hands it on once, not twice.
        if !self.handing.with_untracked(|all| all.contains(&handing)) {
            self.handing.update(|all| all.push(handing));
        }
    }

    /// Hands a file asked for on, once the core has it: to the path the
    /// user chose, or to another app.
    fn hand(self, shell: impl Shell, h: Handing, path: PathBuf) {
        let Handing { at, name, to, .. } = h;
        outlive(async move {
            if let Some(to) = to {
                if copied(move || std::fs::copy(path, to)).await.is_none() {
                    self.refuse_file(&at, FileProblem::NotSaved);
                }
                return;
            }
            let Some(dir) = core(|c| c.handed_dir().to_owned()) else {
                return;
            };
            match copied(move || files::named_copy(&path, &dir, &name)).await {
                None => self.refuse_file(&at, FileProblem::NotSaved),
                Some(copy) => {
                    if !shell.hand_off(copy).await {
                        self.refuse_file(&at, FileProblem::NotOpened);
                    }
                }
            }
        });
    }

    /// Opens `m`'s picture whole; the core fetches the full one.
    pub fn open_picture(self, server: ServerKey, m: &Message) {
        if let Some(image) = &m.image {
            core(|c| c.open_image(server, image));
            self.viewing.set(Some((server, m.id)));
        }
    }

    /// The picture opened whole, while its server is in view and its
    /// message is still in the chat.
    pub fn viewed(&self) -> Option<MessageImage> {
        let (server, id) = self.viewing.get()?;
        if self.server()?.key != server {
            return None;
        }
        self.chats.with(|all| {
            let messages = &all.get(&server)?.messages;
            messages.iter().find(|m| m.id == id)?.image.clone()
        })
    }

    /// Closes the viewer for good once its picture leaves the screen:
    /// another server or chat in view, or its message gone. It never
    /// opens again by itself as the picture comes back.
    fn close_gone_viewer(self) {
        effect(move || {
            if self.viewing.with(Option::is_some) && self.viewed().is_none() {
                self.viewing.set(None);
            }
        });
    }

    /// Forgets the note pressed last once the user picks another server
    /// before its own is online: it opens only where the user still
    /// looks, and never takes the microphone from there.
    fn forget_opening_elsewhere(self) {
        effect(move || {
            let picked = self.picked.get();
            let opening = self.opening.get_untracked();
            if opening.is_some_and(|o| Some(o.place.server) != picked) {
                self.opening.set(None);
            }
        });
    }

    /// Opens `place`, the conversation of a pressed note or inbox entry,
    /// by the rule every app shares: once its server is online, the call
    /// goes there and this user to its channel in voice, and out of voice
    /// only its chat shows, as `notify::open` tells; until then it waits,
    /// through a start too. True if it opened now.
    pub fn open_note(self, place: Place, target: NoteTarget) -> bool {
        self.opening.set(Some(Opening { place, target }));
        self.open_waiting().is_some()
    }

    /// `open_waiting`, and the app opens the conversation's page.
    fn open_pressed(self, shell: impl Shell) {
        if let Some(opening) = self.open_waiting() {
            shell.opens(&opening.place, opening.target);
        }
    }

    /// Opens the conversation waiting in `opening` once its server is
    /// online, and names it.
    fn open_waiting(self) -> Option<Opening> {
        let opening = self.opening.get_untracked()?;
        let open = self
            .servers
            .with_untracked(|all| notify::open(&opening.place, all));
        let server = untracked(|| self.linked_on(opening.place.server));
        // Held through a drop, it waits for the link.
        if open == Open::Wait || (open == Open::Now && server.is_none()) {
            return None;
        }
        self.opening.set(None);
        let server = server.filter(|_| open == Open::Now)?;
        core(|c| c.open_note(&server, &opening.place));
        Some(opening)
    }

    /// Marks the chat of `reading`, the server whose chat this user reads,
    /// read up to its newest message shown, as each of its messages comes.
    fn mark_read(self, reading: Option<ServerKey>) {
        let Some(key) = reading else { return };
        let shown = self.chats.with(|c| c.get(&key).and_then(read_mark));
        let Some((channel, newest)) = shown else {
            return;
        };
        let unread = self.servers.with(|all| {
            let server = all.iter().find(|s| s.key == key);
            let room = server.and_then(|s| s.room.as_ref());
            room.and_then(|r| r.channel(channel))
                .is_some_and(|c| c.unread)
        });
        if unread {
            core(|c| c.read(key, channel, newest));
        }
    }

    /// A channel on `server` has a message newer than this user read,
    /// while this user is connected to it: a server this user is not on
    /// shows no state, nor what it missed.
    pub fn unread(&self, server: &Server) -> bool {
        let mut channels = server.room.iter().flat_map(|r| &r.channels);
        self.connected(server) && channels.any(|c| c.unread)
    }

    /// `channel` on `server` has a message newer than this user read, as
    /// for `unread`.
    pub fn channel_unread(&self, server: &Server, channel: ChannelId) -> bool {
        let room = server.room.as_ref();
        let channel = room.and_then(|r| r.channel(channel));
        self.connected(server) && channel.is_some_and(|c| c.unread)
    }

    /// Whether the status and its text show for this user to set, as
    /// `scene::shows_status` tells.
    pub fn shows_status(&self) -> bool {
        let settings = self.settings.get();
        self.servers
            .with(|all| scene::shows_status(all, settings.as_ref()))
    }

    /// The chat that shows for `server` has a message newer than this user
    /// read, as for `unread`.
    pub fn chat_unread(&self, server: &Server) -> bool {
        let channel = self.chats.with(|c| c.get(&server.key).map(|c| c.channel));
        channel.is_some_and(|c| self.channel_unread(server, c))
    }

    fn connected(&self, server: &Server) -> bool {
        Phase::of(Some(server)) == Phase::Online
    }

    /// Marks the notification `id` read, or every one for `None`; a
    /// mention's channel is read up to it, on every device of this user,
    /// and a share's start on this device.
    pub fn read_inbox(self, id: Option<u64>) {
        let mut marks = Vec::new();
        self.inbox.update(|i| marks = i.read(id));
        for mark in marks {
            match mark {
                inbox::Mark::Chat {
                    server,
                    channel,
                    seq,
                } => {
                    core(|c| c.read(server, channel, seq));
                }
                inbox::Mark::Share { server, share } => {
                    core(|c| c.read_start(server, share));
                }
            }
        }
    }

    /// What the phone's call notification or Live Activity shows, all of
    /// one call: this user's channel while the call's room shows, the
    /// call's server, and the mic key and the leave key as the call bar
    /// has them. Out of a call it shows none of them, also while another
    /// server keeps this user in its voice: the keys act on the call only.
    /// A call that holds no audio device shows none either: a phone may
    /// sleep then, and what it shows would stay and its keys do nothing.
    /// A failing device gives no mic key, as only the app says why.
    pub(crate) fn call_notice(&self) -> CallShown {
        let held = self.audio.with(|a| a.call);
        let call = self.call().filter(|_| held);
        let mic = match self.mic() {
            MicButton::Toggle { muted } => Some(muted),
            MicButton::Error(_) => None,
        };
        let channel = (call.as_ref())
            .filter(|s| Phase::of(Some(s)).shows_room())
            .and_then(|s| scene::my_channel(s.room.as_ref()?))
            .unwrap_or_default();
        CallShown {
            key: call.as_ref().map(|s| s.key),
            channel: channel.to_owned(),
            server: call.as_ref().map(|s| s.label.clone()).unwrap_or_default(),
            mic: mic.filter(|_| call.is_some()),
            leave: call.map(|s| Leave::of(&s)),
        }
    }

    /// The call's leave key, on the call's server as the apps show it:
    /// which went, on which server; `None` out of a call.
    pub fn leave_call(&self) -> Option<(ServerKey, Leave)> {
        let server = untracked(|| self.call())?;
        let leave = core(|c| c.leave_call(&server))?;
        Some((server.key, leave))
    }

    /// A press on the system's call controls does what the call bar's key
    /// does. Out of a call it does nothing: the press came from a
    /// notification the call left behind.
    fn call_control(&self, control: CallControl) {
        match control {
            CallControl::SetMuted(muted) => {
                if untracked(|| self.call()).is_some() {
                    core(|c| c.set_muted(muted));
                }
            }
            CallControl::Leave => {
                self.leave_call();
            }
        }
    }

    pub(crate) fn heard(&self) -> Heard {
        self.servers.with_untracked(|all| {
            self.settings
                .with_untracked(|settings| Heard::of(all, settings.as_ref()))
        })
    }

    /// The server in view, by the rule every app shares; none while one is
    /// added.
    pub fn server(&self) -> Option<Server> {
        if self.adding.get() {
            return None;
        }
        let picked = self.picked.get();
        self.settings.with(|settings| {
            self.servers
                .with(|all| scene::shown(all, settings.as_ref(), picked))
        })
    }

    /// `server`, one of `servers`, if its link is up now, which a join or a
    /// message needs.
    pub fn linked(&self, server: Server) -> Option<Linked> {
        self.held.with(|h| h.linked(server))
    }

    /// `linked` of the server `key`.
    pub fn linked_on(&self, key: ServerKey) -> Option<Linked> {
        let server = (self.servers).with(|all| all.iter().find(|s| s.key == key).cloned())?;
        self.linked(server)
    }

    pub fn phase(&self) -> Phase {
        Phase::of(self.server().as_ref())
    }

    /// Which of the server menu's windows and sheets stay open on the
    /// server in view, and what they show. A drop held through its grace
    /// keeps them and what the user typed in them.
    pub fn kept_open(&self) -> scene::ServerMenu {
        scene::server_menu(self.server().as_ref())
    }

    /// `Core::rename_server` while this user administers `server`, online
    /// as the apps show it; `None` once not, as when its page closed
    /// because of that.
    pub fn rename_server(self, server: ServerKey, name: &str) -> Option<Result<(), FieldProblem>> {
        core(|c| (self.administers(server)).then(|| c.rename_server(server, name))).flatten()
    }

    /// `Core::rename_channel`, as `rename_server`; the core drops a name
    /// for a channel the server no longer has.
    pub fn rename_channel(
        self,
        server: ServerKey,
        channel: ChannelId,
        name: &str,
    ) -> Option<Result<(), FieldProblem>> {
        core(|c| (self.administers(server)).then(|| c.rename_channel(server, channel, name)))
            .flatten()
    }

    fn administers(self, server: ServerKey) -> bool {
        let server =
            (self.servers).with_untracked(|all| all.iter().find(|s| s.key == server).cloned());
        scene::server_menu(server.as_ref()).server_settings
    }

    /// The picker opened at `asked` stays open: this user is still there,
    /// online as the apps show it.
    pub fn keeps_picker(&self, asked: Asked) -> bool {
        let server = (self.servers).with(|all| all.iter().find(|s| s.key == asked.server).cloned());
        server.is_some_and(|s| asked.holds(&[s]))
    }

    /// The rows of `server`'s ban list, once the server answered with it;
    /// `None` until then, which no list may show as empty.
    pub fn ban_rows(&self, server: ServerKey) -> Option<Vec<scene::BanRow>> {
        (self.bans).with(|all| all.get(&server).map(|b| scene::ban_rows(b)))
    }

    pub fn member_rows(&self, server: ServerKey) -> Vec<scene::MemberRow> {
        let shown = self.server().filter(|s| s.key == server);
        let Some(room) = shown.and_then(|s| s.room) else {
            return Vec::new();
        };
        self.members.with(|all| {
            let list = all.get(&server).map_or(&[][..], Vec::as_slice);
            scene::member_list(list, &room)
        })
    }

    /// The 扩展 page of `server`, or the members page's group of its
    /// extensions, while it shows: `None` until the server listed them,
    /// which no page may show as empty, and on a server older than
    /// extensions.
    pub fn extension_page(&self, server: ServerKey) -> Option<ExtensionPage> {
        let shown = self.server().filter(|s| s.key == server)?;
        (self.extensions).with(|all| extensions::extension_page(&shown, all.get(&server)?))
    }

    /// The sheet of the extension `id` of `server`, while its page shows
    /// it.
    pub fn extension_sheet(&self, server: ServerKey, id: UserId) -> Option<ExtensionSheet> {
        let shown = self.server().filter(|s| s.key == server)?;
        (self.extensions).with(|all| extensions::extension_sheet(&shown, all.get(&server)?, id))
    }

    /// Asks for an invite link of `server`, an admin's if `admin`; the
    /// clipboard takes it as it comes.
    pub fn copy_invite(self, server: ServerKey, admin: bool) {
        self.invite.set(core(|c| c.copy_invite(server, admin)));
    }

    /// `Core::trust_again`; the window waits for its answer.
    pub fn trust_again(self, server: &Server, name: Option<String>) {
        self.address.set(core(|c| c.trust_again(server, name)));
    }

    /// 添加扩展 on `server`: its sheet shows `extension_link` from now.
    pub fn add_extension(self, server: ServerKey) {
        self.extension_link.set(core(|c| c.add_extension(server)));
    }

    pub fn extension_switch(
        self,
        server: ServerKey,
        switches: ExtensionSwitches,
        scope: Scopes,
        on: bool,
    ) {
        let (chosen, sheet) = switches.turn(scope, on);
        if let Some(sheet) = sheet {
            core(|c| c.extension_switched(server, &sheet, chosen));
        }
    }

    /// `button` of `sheet` on `server`, with `chosen` the scopes switched
    /// on, as the user answered what `ExtensionButton::confirm` asks;
    /// `ask` shows it and resolves to the button the user pressed.
    pub fn extension_button<F>(
        self,
        server: ServerKey,
        sheet: ExtensionSheet,
        button: ExtensionButton,
        chosen: Scopes,
        ask: impl FnOnce(Confirm) -> F,
    ) where
        F: Future<Output = Answer> + 'static,
    {
        let question = button.confirm(&sheet.row.name);
        let run = move || {
            core(|c| c.extension_button(server, &sheet, button, chosen));
        };
        match question {
            None => run(),
            Some(question) => confirmed(question, ask, run),
        }
    }

    /// 邀请链接 of `server` opens: it asks for the links, and for the
    /// members, which name to an admin a maker who is offline.
    pub fn invites_open(self, server: ServerKey) {
        core(|c| {
            c.list_invites(server);
            c.list_members(server);
        });
    }

    pub fn invite_rows(&self, server: ServerKey) -> Option<Vec<crate::invite::InviteRow>> {
        let shown = self.server().filter(|s| s.key == server)?;
        let now = self.now.get();
        let members = self.members.with(|all| all.get(&server).cloned());
        self.invites.with(|all| {
            let open = all.get(&server)?;
            Some(crate::invite::invite_rows(
                open,
                &shown,
                members.as_deref(),
                now,
            ))
        })
    }

    pub fn face_on(&self, server: &Server, m: &Member) -> images::Face {
        let me = server.room.as_ref().is_some_and(|r| r.me == m.id);
        match self.settings.get().filter(|_| me) {
            Some(s) => images::my_face(Some(&s), Some(server), &m.name),
            None => images::member_face(m),
        }
    }

    pub fn member_face_on(&self, server: ServerKey, r: &scene::MemberRow) -> images::Face {
        self.server()
            .filter(|s| s.key == server)
            .and_then(|s| {
                let m = s.room.as_ref()?.members.iter().find(|m| m.id == r.id)?;
                Some(self.face_on(&s, m))
            })
            .unwrap_or_else(|| images::Face {
                picture: None,
                initial: scene::initial(&r.name),
                color: r.color,
            })
    }

    pub fn clear_failed_address(self) {
        if self
            .address
            .with_untracked(|a| a.is_some_and(|a| a.failed.is_some()))
        {
            self.address.set(None);
        }
    }

    pub fn channel_of(&self, place: &Place) -> Option<ChannelId> {
        self.servers.with_untracked(|all| {
            let room = all.iter().find(|s| s.key == place.server)?.room.as_ref()?;
            room.channel(place.channel).map(|c| c.id)
        })
    }

    pub fn ask_older(&self, key: Option<ServerKey>) {
        let Some(key) = key else { return };
        if let Some(chat) = self.chats.with_untracked(|all| all.get(&key).cloned()) {
            core(|c| c.older(key, &chat));
        }
    }

    /// The link to the server in view is up, held or not: only then can
    /// a message go out, or a join.
    pub fn online(&self) -> bool {
        self.server().and_then(|s| self.linked(s)).is_some()
    }

    /// The room in view while its phase shows it, dimmed or not: the core
    /// keeps it while it retries.
    pub fn room(&self) -> Option<Room> {
        self.server()
            .filter(|s| Phase::of(Some(s)).shows_room())
            .and_then(|s| s.room)
    }

    /// The server of the call: the microphone's, whatever the window
    /// shows, also while one is added.
    pub fn call(&self) -> Option<Server> {
        self.settings.with(|settings| {
            (self.servers).with(|all| scene::call(all, settings.as_ref()).cloned())
        })
    }

    /// The servers that keep this user in their voice, the call's among
    /// them.
    fn voiced(&self) -> Vec<ServerKey> {
        (self.servers).with(|all| {
            all.iter()
                .filter(|s| scene::holds_voice(s))
                .map(|s| s.key)
                .collect()
        })
    }

    pub fn call_phase(&self) -> Phase {
        Phase::of(self.call().as_ref())
    }

    fn setting<T>(&self, f: impl FnOnce(&Settings) -> T, default: T) -> T {
        self.settings.with(|s| s.as_ref().map(f).unwrap_or(default))
    }

    fn with_room<R>(&self, server: ServerKey, f: impl FnOnce(&Room) -> R) -> Option<R> {
        self.servers.with(|all| {
            let room = all.iter().find(|s| s.key == server)?.room.as_ref()?;
            Some(f(room))
        })
    }

    /// The largest picture this user's shares send, as the core keeps it.
    pub fn share_quality(&self) -> ShareQuality {
        self.setting(|s| s.share_quality, ShareQuality::default())
    }

    /// The pictures a second this user's shares send, as the core keeps
    /// them.
    pub fn share_fps(&self) -> ShareFps {
        self.setting(|s| s.share_fps, ShareFps::default())
    }

    /// The most bits a second this user's shares send, as the core keeps
    /// it.
    pub fn share_bitrate(&self) -> ShareBitrate {
        self.setting(|s| s.share_bitrate, ShareBitrate::default())
    }

    pub fn me(&self) -> Option<Member> {
        self.room().and_then(|r| scene::me(&r).cloned())
    }

    /// The share this user watches in the room in view.
    pub fn watch(&self) -> Option<Watch> {
        self.room().and_then(|r| share::watch(&r))
    }

    /// The server this user shares on, if any.
    pub fn sharing(&self) -> Option<ServerKey> {
        self.servers.with(|all| share::my_share(all))
    }

    /// 统计信息 over the share this user watches on `server`.
    pub fn watch_overlay(&self, server: ServerKey) -> stats::Overlay {
        let (layers, comes) = self
            .with_room(server, |r| {
                (r.watch_layers.clone(), r.watching.map(|f| f.sharer))
            })
            .unwrap_or_default();
        // The stats of the share whose pictures come now: the last ones of
        // a share that ended, or of a lost link, stay in `stats`.
        (self.stats).with(|all| {
            let watched = all.get(&server).and_then(|s| s.watch.as_ref());
            stats::watched(watched.filter(|w| Some(w.sharer) == comes), &layers)
        })
    }

    /// 统计信息 over the preview of this user's share.
    pub fn send_overlay(&self) -> stats::Overlay {
        let server = self.sharing();
        (self.servers).with(|servers| {
            let shared = servers.iter().find(|s| Some(s.key) == server);
            let room = shared.and_then(|s| s.room.as_ref());
            // Nothing goes out while the link is lost, and `stats` keeps
            // the last numbers.
            let sends = shared.filter(|s| Phase::of(Some(s)) == Phase::Online);
            (self.stats).with(|all| {
                let sent = sends.and_then(|s| all.get(&s.key)?.send.as_ref());
                stats::sent(sent, room)
            })
        })
    }

    /// What the share button of the room page in view offers.
    pub fn phone_choices(&self) -> Vec<PhoneShare> {
        let (page, call) = (self.server().map(|s| s.key), self.call());
        let shares = self.shares.get().unwrap_or_default();
        (self.servers).with(|all| share::phone_choices(all, page, call.as_ref(), shares))
    }

    /// Where a share starts that the room page in view asks for now: in
    /// its call, where this user is.
    pub fn phone_asked(&self) -> Option<Asked> {
        let (page, call) = untracked(|| (self.server().map(|s| s.key), self.call()));
        share::page_call(page, call.as_ref()).and_then(Asked::of)
    }

    /// One of `phone_choices` pressed where `asked`, as `phone_asked`
    /// gave it at the press: a pick shares there only, also one that
    /// waits for the system to let the app use the camera. Why the picker
    /// or the camera could not open floats over the room for a while.
    pub fn phone_share(self, choice: PhoneShare, asked: Option<Asked>) {
        let servers = self.servers.get_untracked();
        let (page, call) = untracked(|| (self.server().map(|s| s.key), self.call()));
        let call = share::page_call(page, call.as_ref()).cloned();
        let starts = untracked(|| self.starts());
        let shared = match share::share_button(&servers, call.as_ref(), starts) {
            ShareButton::Stop(key) => servers.iter().find(|s| s.key == key),
            _ => None,
        };
        let source = share::my_source(&servers).map(|(_, s)| s);
        let picked: Pin<Box<dyn Future<Output = _>>> = match choice {
            PhoneShare::Stop => {
                if let Some(s) = shared {
                    core(|c| c.stop_share(s.key));
                }
                return;
            }
            PhoneShare::SwitchLens => {
                if let (Some(s), Some(other)) = (shared, source.and_then(share::switched)) {
                    Asked::of(s).map(|asked| core(|c| c.share(asked, other)));
                }
                return;
            }
            PhoneShare::Screen => match core(Core::pick_source) {
                Some(picked) => Box::pin(picked),
                None => return,
            },
            PhoneShare::Camera => match core(|c| c.pick_camera(Lens::Front)) {
                Some(picked) => Box::pin(picked),
                None => return,
            },
        };
        if let Some(asked) = asked {
            self.share_picked(asked, picked);
        }
    }

    /// Shares what the system's picker or camera gives, where `asked`.
    pub fn share_picked(
        self,
        asked: Asked,
        picked: impl Future<Output = Result<Option<Pick>, ShareProblem>> + 'static,
    ) {
        self.pick_problem.set(None);
        outlive(async move {
            match picked.await {
                Ok(Some(pick)) => self.share_pick(asked, pick),
                Ok(None) => {}
                Err(why) => self.pick_failed(why),
            }
        });
    }

    /// Shares `pick` where `asked`.
    pub fn share_pick(self, asked: Asked, pick: Pick) {
        let all = self.servers.get_untracked();
        if asked.holds(&all) {
            let keeps = !matches!(pick.source, ShareSource::Window(_));
            (self.picked_size).set(keeps.then_some((pick.width, pick.height)));
        }
        core(|c| c.share(asked, pick.source));
    }

    /// Why the picker or the camera could not open, which shows for a
    /// while.
    pub fn pick_failed(self, why: ShareProblem) {
        let shown = theme::DURATION_NOTICE as u64;
        let until = now_ms() + shown;
        self.pick_problem.set(Some((why, until)));
        outlive(async move {
            timer(Duration::from_millis(shown)).await;
            if (self.pick_problem.get_untracked()).is_some_and(|(_, u)| u == until) {
                self.pick_problem.set(None);
            }
        });
    }

    /// Whether the badge on `m`'s row in view watches them.
    pub fn can_watch(&self, m: &Member) -> bool {
        self.room()
            .is_some_and(|r| share::can_watch(&r, m, self.decodes.get()))
    }

    /// The mark of `m` on `server`: this user's own mute shows before the
    /// server echoes it.
    pub fn mark(&self, server: &Server, m: &Member) -> Mark {
        self.settings
            .with(|s| Mark::in_server(server, m, s.as_ref()))
    }

    /// This user's voice goes out now: the microphone is on and works, and
    /// the talk key is down, or the call's server hears them speak.
    pub fn sending(&self) -> bool {
        if self.mic() != (MicButton::Toggle { muted: false }) {
            return false;
        }
        if self.talk.with(|t| t.held) {
            return true;
        }
        let Some(call) = self.call() else {
            return false;
        };
        let me = call.room.as_ref().and_then(scene::me).cloned();
        me.is_some_and(|m| self.mark(&call, &m) == Mark::Speaking)
    }

    pub fn global_name(&self) -> String {
        self.setting(|s| s.name.clone(), String::new())
    }

    /// How loud a watched share plays.
    pub fn share_volume(&self) -> Volume {
        self.setting(|s| s.share_volume, Volume::default())
    }

    /// Whether everyone sees which game this user plays, off until the
    /// core says otherwise.
    pub fn share_game(&self) -> bool {
        self.setting(|s| s.share_game, false)
    }

    /// 共享声音, on until the core says otherwise, as the core starts.
    pub fn share_sound(&self) -> bool {
        self.setting(|s| s.share_sound, true)
    }

    /// What this device may share, as the core says; `None` until
    /// `Event::Device`.
    pub fn can_share(&self) -> Option<CanShare> {
        self.shares.get()
    }

    /// Whether this device can start a share: `share::starts`; `None`
    /// until `Event::Device`.
    pub fn starts(&self) -> Option<bool> {
        self.can_share().map(share::starts)
    }

    /// Whether `Event::Device` told of no share to start or to watch, on a
    /// system that is not too old for one.
    fn lacks_shares(&self) -> bool {
        (self.shares.get())
            .is_some_and(|can| !can.system_too_old && !(share::starts(can) && self.decodes.get()))
    }

    /// Whether 共享声音 shows for a share of `source`, or with none for
    /// the next share: see `share::offers_share_sound`.
    pub fn offers_share_sound(&self, source: Option<&ShareSource>) -> bool {
        share::offers_share_sound(self.shares.get().unwrap_or_default(), source)
    }

    /// The core decodes this user's share for its preview: until then
    /// the preview's place waits.
    pub fn previewing(&self) -> bool {
        self.sharing()
            .and_then(|server| self.with_room(server, |r| r.previewing))
            .unwrap_or(false)
    }

    /// 预览 as the user asked for it, off until then.
    pub fn preview(&self) -> bool {
        self.setting(|s| s.preview, false)
    }

    /// What the 语音 settings and the device menus show.
    pub fn voice_settings(&self) -> VoiceSettings {
        self.audio
            .with(|a| self.settings.with(|s| scene::voice_settings(a, s.as_ref())))
    }

    /// A press of 试音: it ends a test that runs, else starts one, where
    /// `MicTestButton::ask` says so only once the user confirmed
    /// `scene::mic_test_confirm`, which `ask` shows. The user's word is
    /// for this start alone.
    pub fn press_mic_test<F>(self, ask: impl FnOnce(Confirm) -> F)
    where
        F: Future<Output = Answer> + 'static,
    {
        let test = untracked(move || self.voice_settings().mic_test);
        let start = || {
            core(|c| c.set_mic_test(true));
        };
        match (test.running, test.ask) {
            (true, _) => {
                core(|c| c.set_mic_test(false));
            }
            (false, false) => start(),
            (false, true) => confirmed(scene::mic_test_confirm(), ask, start),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use howl_client::{ChannelId, Failure, Status};
    use nsh_core::element::Runtime;

    use super::*;
    use crate::fixture::{self, Bare, member};

    const A: ServerKey = ServerKey([1; 32]);
    const B: ServerKey = ServerKey([2; 32]);

    fn with_live(f: impl FnOnce(Live, Bare)) {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let live = Live::default();
        f(live, Bare(live));
    }

    fn online(key: ServerKey) -> Server {
        fixture::server(key, Status::Online, Some(fixture::room(vec![member(1, 1)])))
    }

    fn in_voice() -> Audio {
        Audio {
            call: true,
            ..Audio::default()
        }
    }

    /// The clock starts as the end of a line is noted, and what shows the
    /// line then reads it: never while the line is still being changed.
    #[test]
    fn a_line_shown_as_the_clock_starts_reads_whole() {
        with_live(|live, _app| {
            let (reads, read) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
            let (began, ended) = (Rc::clone(&reads), Rc::clone(&read));
            effect(move || {
                began.set(began.get() + 1);
                live.sticker_line(None);
                ended.set(ended.get() + 1);
            });
            effect(move || {
                if live.ticks() {
                    live.now.set(now_ms());
                }
            });
            // The clock stood still since the last line.
            live.now.set(0);
            live.add_stickers(None, vec![Err(FileProblem::TooLarge)]);
            let line = untracked(|| live.sticker_line(None));
            assert_eq!(line.as_deref(), Some(strings::IMAGE_TOO_LARGE.get()));
            assert_eq!(reads.get(), read.get(), "no read panicked");
        });
    }

    /// A new network, a wake, or a phone back in front redials links that
    /// wait; losing the network, or the app going to the back, does not.
    /// Nor does a wake or the front with no network: the redial goes with
    /// the network, once it is back.
    #[test]
    fn a_new_network_a_wake_or_the_front_redials() {
        let at = Reach {
            kind: NetworkKind::Wifi,
            wakes: 0,
            front: true,
        };
        let with = |f: fn(&mut Reach)| {
            let mut r = at;
            f(&mut r);
            r
        };
        assert!(!at.redials(at));
        assert!(at.redials(with(|r| r.kind = NetworkKind::Cellular)));
        assert!(!at.redials(with(|r| r.kind = NetworkKind::None)));
        assert!(with(|r| r.kind = NetworkKind::None).redials(at));
        assert!(at.redials(with(|r| r.wakes = 1)));
        assert!(!at.redials(with(|r| r.front = false)));
        assert!(with(|r| r.front = false).redials(at));
        let off = with(|r| {
            r.kind = NetworkKind::None;
            r.front = false;
        });
        let looks = Reach { front: true, ..off };
        assert!(!off.redials(looks), "a look with no network");
        assert!(!off.redials(Reach { wakes: 1, ..off }), "a wake with none");
        assert!(looks.redials(at), "the network is back");
    }

    /// The call notification has the call bar's keys, in a call only: the
    /// mic key says what a press does and sets that state, and the leave
    /// key says 离开语音, or 离开 on a server that knows no voice apart
    /// from being online. A failing device shows no mic key.
    #[test]
    fn the_call_notice_follows_the_mic_and_the_leave_key() {
        with_live(|live, _| {
            // The mic key's state and label, and the leave key's label.
            let keys = || {
                let state = untracked(|| live.call_notice());
                let n = state.words(None);
                let mic = n.mic.map(|m| (m.muted, m.label.to_owned(), m.press()));
                (mic, n.leave.map(str::to_owned))
            };
            let mic = |muted: bool, label: &str| {
                Some((muted, label.to_owned(), CallControl::SetMuted(!muted)))
            };
            let leave = |label: &str| Some(label.to_owned());
            let in_call = |muted| {
                live.settings.set(Some(Settings {
                    active: Some(A),
                    muted,
                    ..fixture::settings()
                }));
            };
            live.audio.set(in_voice());
            live.settings.set(Some(fixture::settings()));
            live.servers.set(vec![online(A)]);
            assert_eq!(keys(), (None, None), "out of a call");
            in_call(false);
            // A start after 离开语音: the server is on its way, or down.
            let mut left = fixture::server(A, Status::Connecting { attempt: 3 }, None);
            fixture::leave_voice(&mut left);
            live.servers.set(vec![left]);
            assert_eq!(keys(), (None, None), "out of voice, no room yet");
            live.servers.set(vec![online(A)]);
            assert_eq!(keys(), (mic(false, "闭麦"), leave("离开语音")));
            in_call(true);
            assert_eq!(keys(), (mic(true, "取消闭麦"), leave("离开语音")));
            let mut old = online(A);
            old.room.as_mut().unwrap().presence = false;
            live.servers.set(vec![old]);
            assert_eq!(keys().1, leave("离开"));
            live.audio.set(Audio {
                mic_denied: true,
                ..in_voice()
            });
            assert_eq!(keys(), (None, leave("离开")), "only the app says why");
        });
    }

    /// A call whose link stays down until the core lets the device go
    /// shows no notice, though the app retries on: a phone may sleep now.
    /// The link back shows it again, from the call's own start.
    #[test]
    fn the_call_notice_goes_with_the_device_and_comes_back_with_the_link() {
        with_live(|live, app| {
            let clock = Rc::new(Cell::new(5));
            let sent = Rc::new(RefCell::new(Vec::new()));
            let now = Rc::clone(&clock);
            call_notices(live, || false, move || now.get(), {
                let sent = Rc::clone(&sent);
                move |n| {
                    let keys = (n.mic.is_some(), n.leave.is_some());
                    sent.borrow_mut().push((keys, n.since));
                }
            });
            let after = |updates: Vec<Update>| {
                batch(|| updates.into_iter().for_each(|u| live.apply(app, u)));
                sent.borrow().last().copied().unwrap()
            };
            let down = Server {
                status: Status::Retrying {
                    attempt: 9,
                    retry_at_ms: 1,
                    error: Failure::Dropped,
                },
                ..online(A)
            };
            live.settings.set(Some(Settings {
                active: Some(A),
                ..fixture::settings()
            }));
            let shown = ((true, true), Some(5));
            let joined = vec![Update::Servers(vec![online(A)]), Update::Audio(in_voice())];
            assert_eq!(after(joined), shown);
            clock.set(40_000);
            assert_eq!(after(vec![Update::Servers(vec![down])]), shown, "held");
            let let_go = vec![Update::Audio(Audio::default())];
            assert_eq!(after(let_go), ((false, false), None));
            let back = vec![Update::Servers(vec![online(A)]), Update::Audio(in_voice())];
            assert_eq!(after(back), shown);
        });
    }

    /// Leaving keeps a server's drafts and the pick; once the core no
    /// longer lists it, both go, and the others' stay.
    #[test]
    fn a_server_gone_takes_its_drafts_and_its_pick_along() {
        with_live(|live, app| {
            let (a, b) = (online(A), online(B));
            let (at_a, at_b) = (Place::of(&a).unwrap(), Place::of(&b).unwrap());
            live.apply(app, Update::Servers(vec![a.clone(), b.clone()]));
            live.picked.set(Some(A));
            live.drafts.update(|d| {
                d.write(at_a, "给A的草稿");
                d.write(at_b, "给B的草稿");
            });
            let draft = |at: &Place| live.drafts.with_untracked(|d| d.get(at).to_owned());

            let a_off = fixture::server(A, Status::Off, None);
            live.apply(app, Update::Servers(vec![a_off, b.clone()]));
            assert_eq!(draft(&at_a), "给A的草稿");
            assert_eq!(live.picked.get_untracked(), Some(A));

            live.apply(app, Update::Servers(vec![b]));
            assert_eq!(draft(&at_a), "");
            assert_eq!(draft(&at_b), "给B的草稿");
            assert_eq!(live.picked.get_untracked(), None);
        });
    }

    /// The drafts the last run kept come with the first servers, before any
    /// field shows. A reply recalled meanwhile goes, and the text stays.
    #[test]
    fn the_drafts_of_the_last_run_come_back() {
        with_live(|live, app| {
            let at = Place::of(&online(A)).unwrap();
            let original = Original::of(&fixture::message(4, 2)).unwrap();
            let draft = howl_client::Draft {
                text: "上次的话".into(),
                command: None,
                reply: Some(original.quote()),
            };
            let kept = vec![(at.server, at.channel, draft)];
            live.apply(app, Update::Servers(vec![online(A)]));
            live.apply(app, Update::Drafts(kept));
            let draft =
                || (live.drafts).with_untracked(|d| (d.get(&at).to_owned(), d.reply(&at).cloned()));
            assert_eq!(draft(), ("上次的话".into(), Some(original)));
            let which = howl_client::Recalled::Any;
            let recalled = Update::Recalled {
                server: A,
                which,
                live: false,
            };
            live.apply(app, recalled);
            assert_eq!(draft(), ("上次的话".into(), None));
        });
    }

    /// The talk key held sends only through a microphone that works, as
    /// the mic key shows it.
    #[test]
    fn a_held_key_sends_only_with_a_microphone() {
        with_live(|live, _| {
            let sends = |muted, mic_denied| {
                live.settings.set(Some(Settings {
                    active: Some(A),
                    muted,
                    ..fixture::settings()
                }));
                live.audio.set(Audio {
                    mic_denied,
                    ..Audio::default()
                });
                untracked(|| live.sending())
            };
            live.servers.set(vec![online(A)]);
            assert!(!sends(false, false), "silent");
            live.talk.set(Talk {
                held: true,
                ..Talk::default()
            });
            assert!(sends(false, false));
            assert!(!sends(false, true), "no microphone");
            assert!(!sends(true, false), "muted");
        });
    }

    /// The ban list is empty only once the server said so.
    #[test]
    fn the_ban_list_waits_for_the_servers_answer() {
        with_live(|live, app| {
            assert_eq!(live.ban_rows(A), None, "asked, not answered");
            live.apply(
                app,
                Update::Bans {
                    server: A,
                    bans: Vec::new(),
                },
            );
            assert_eq!(live.ban_rows(A), Some(Vec::new()));
            assert_eq!(live.ban_rows(B), None);
        });
    }

    /// The extensions show once the server told them, kept as it tells
    /// each change, and go with their server; the link asked for takes
    /// its own answer.
    #[test]
    fn the_extensions_show_once_told_and_go_with_their_server() {
        with_live(|live, app| {
            live.apply(app, Update::Servers(vec![online(A), online(B)]));
            live.picked.set(Some(A));
            assert_eq!(live.extension_page(A), None, "not told yet");
            let dice = ExtensionInfo {
                id: UserId([5; 32]),
                name: "Dice".into(),
                avatar: None,
                version: "1.0".into(),
                wants: Scopes::PRESENCE,
                grant: Scopes::NONE,
                decided: Scopes::NONE,
                enabled: true,
                online: true,
                by: None,
                at: 0,
                new_name: None,
                about: String::new(),
                commands: Vec::new(),
            };
            let told = |extensions| Update::Extensions {
                server: A,
                extensions,
            };
            live.apply(app, told(vec![dice.clone()]));
            let page = live.extension_page(A).unwrap();
            assert_eq!(page.rows.len(), 1);
            assert!(!page.add, "a member");
            assert!(live.extension_sheet(A, dice.id).is_some());
            assert_eq!(live.extension_page(B), None, "not in view");
            live.apply(app, told(Vec::new()));
            assert_eq!(live.extension_page(A).unwrap().rows, []);
            assert_eq!(live.extension_sheet(A, dice.id), None);
            live.apply(app, Update::Servers(vec![online(B)]));
            assert!(live.extensions.with_untracked(|all| all.is_empty()));

            let asked = crate::extensions::ExtensionLinkAsk::new(B, 9);
            live.extension_link.set(Some(asked));
            let link = Err(howl_client::Denied::NotAdmin);
            let answer = |request| Update::ExtensionLink {
                server: B,
                request,
                link: link.clone(),
            };
            live.apply(app, answer(8));
            let made = || live.extension_link.get_untracked().unwrap().made;
            assert_eq!(made(), crate::extensions::Made::Waiting);
            live.apply(app, answer(9));
            assert_eq!(
                made(),
                crate::extensions::Made::Refused(howl_client::Denied::NotAdmin)
            );
        });
    }

    /// A row offers a join only while the link is up, though the window
    /// shows a server held online through a drop.
    #[test]
    fn a_held_server_shows_online_but_takes_no_join() {
        with_live(|live, app| {
            live.apply(app, Update::Servers(vec![online(A)]));
            live.picked.set(Some(A));
            assert!(live.online());
            // `grace` gives a held server online.
            live.held.set(crate::grace::Held([A].into()));
            assert_eq!(live.phase(), Phase::Online, "held");
            assert!(!live.online());
            assert!(!live.chat_powers(live.server()).online, "no reply");
        });
    }

    /// A drop held through its grace keeps the server menu's windows and
    /// the share picker open; past the grace they close.
    #[test]
    fn a_held_server_keeps_its_open_windows() {
        with_live(|live, app| {
            let mut admin = online(A);
            admin.room.as_mut().unwrap().members[0].admin = true;
            let asked = Asked::of(&admin).unwrap();
            live.apply(app, Update::Servers(vec![admin.clone()]));
            live.held.set(crate::grace::Held([A].into()));
            live.picked.set(Some(A));
            let kept =
                || untracked(|| (live.kept_open().server_settings, live.keeps_picker(asked)));
            assert_eq!(kept(), (true, true), "held");
            admin.status = Status::Retrying {
                attempt: 1,
                retry_at_ms: 0,
                error: Failure::Dropped,
            };
            live.apply(app, Update::Servers(vec![admin]));
            live.held.set(crate::grace::Held::default());
            assert_eq!(kept(), (false, false), "down past the grace");
        });
    }

    /// 预览 shows as the core keeps it: off until the user asks for it.
    #[test]
    fn the_preview_follows_the_core() {
        with_live(|live, _app| {
            assert!(!untracked(|| live.preview()));
            live.settings.set(Some(Settings {
                preview: true,
                ..fixture::settings()
            }));
            assert!(untracked(|| live.preview()));
        });
    }

    /// A share asked for shows its preview's place at once, but the
    /// picture only once the core decodes it.
    #[test]
    fn the_preview_waits_for_the_core_to_decode_it() {
        with_live(|live, _app| {
            let mut room = fixture::room(vec![member(1, 1)]);
            room.share = Some(crate::core::ShareSource::Window(7));
            let set = |room: &Room| {
                live.servers
                    .set(vec![fixture::server(A, Status::Online, Some(room.clone()))]);
            };
            set(&room);
            assert!(!untracked(|| live.previewing()), "asked, not decoded");
            room.previewing = true;
            set(&room);
            assert!(untracked(|| live.previewing()));
        });
    }

    /// 统计信息 reads the share whose pictures show: while a new watch
    /// connects, the stats of another sharer's share say nothing of it.
    #[test]
    fn the_watch_stats_are_those_of_the_share_that_shows() {
        with_live(|live, _app| {
            let (two, three) = (UserId([2; 32]), UserId([3; 32]));
            let mut room = fixture::room(vec![member(1, 1), member(2, 1), member(3, 1)]);
            room.members[1].sharing = Some(fixture::sharing(2, 1));
            room.members[2].sharing = Some(fixture::sharing(3, 1));
            room.watch = Some(howl_client::WatchGoal {
                share: fixture::sharing(3, 1).id,
                sharer: three,
                kind: howl_client::ShareKind::Screen,
                name: "m3".into(),
                suffix: None,
                size: None,
            });
            room.watching = Some(howl_client::Feed {
                sharer: three,
                ready: true,
            });
            live.servers
                .set(vec![fixture::server(A, Status::Online, Some(room))]);
            let stats = |sharer| ShareStats {
                watch: Some(howl_client::WatchStats {
                    sharer,
                    layer: None,
                    size: None,
                    fps: 30,
                    bitrate: 2_000_000,
                    loss_permille: 0,
                    rtt_ms: Some(10),
                    via: None,
                    offered: None,
                    history: Vec::new(),
                }),
                send: None,
            };
            let round_trip = || untracked(|| live.watch_overlay(A)).lines[2].value.clone();
            live.stats.set(HashMap::from([(A, stats(two))]));
            assert_eq!(round_trip(), "—", "another sharer's numbers");
            live.stats.set(HashMap::from([(A, stats(three))]));
            assert_eq!(round_trip(), "10 ms");
            live.servers.update(|all| {
                let room = all[0].room.as_mut().expect("in the room");
                room.watching = None;
            });
            assert_eq!(round_trip(), "—", "no pictures come");
        });
    }

    /// 统计信息 over this user's own share tells who watches it only while
    /// the link to its server is up.
    #[test]
    fn the_stats_of_a_share_go_with_its_link() {
        with_live(|live, _app| {
            let mut room = fixture::room(vec![member(1, 1)]);
            room.share = Some(ShareSource::Screen(1));
            let server = fixture::server(A, Status::Online, Some(room));
            live.stats.set(HashMap::from([(
                A,
                ShareStats {
                    watch: None,
                    send: Some(howl_client::SendStats {
                        fps: 60,
                        bitrate: 8_000_000,
                        layers: Vec::new(),
                        watchers: Vec::new(),
                        history: Vec::new(),
                    }),
                },
            )]));
            let watchers = || untracked(|| live.send_overlay()).lines[0].value.clone();
            live.servers.set(vec![server.clone()]);
            assert_eq!(watchers(), "0");
            live.servers.set(vec![Server {
                status: Status::Off,
                ..server
            }]);
            assert_eq!(watchers(), "—");
        });
    }

    /// A window shared can grow, so its 画质 offers each size, and shows
    /// the one chosen; a display offers those that shrink it.
    #[test]
    fn a_shared_window_offers_every_quality() {
        with_live(|live, _app| {
            let server = online(A);
            let asked = Asked::of(&server).expect("in a channel");
            live.servers.set(vec![server]);
            let pick = |source| Pick {
                source,
                width: 1200,
                height: 700,
            };
            let offered = || share::qualities(live.picked_size.get_untracked()).len();
            live.share_pick(asked, pick(ShareSource::Screen(1)));
            assert_eq!(offered(), 1);
            live.share_pick(asked, pick(ShareSource::Window(1)));
            assert_eq!(offered(), 3);
        });
    }

    /// The share's volume and sound show as the core keeps them, and
    /// before its first word, as it starts: at 0 dB, with sound.
    #[test]
    fn the_share_sound_and_volume_follow_the_core() {
        with_live(|live, _app| {
            let read = || untracked(|| (live.share_volume(), live.share_sound()));
            assert_eq!(read(), (Volume::default(), true));
            let quiet = Volume {
                db: -6,
                muted: true,
            };
            live.settings.set(Some(Settings {
                share_volume: quiet,
                share_sound: false,
                ..fixture::settings()
            }));
            assert_eq!(read(), (quiet, false));
        });
    }

    /// The call bar follows the microphone's server alone, while it
    /// connects, is online or retries, in its voice: a server in view,
    /// joined or on its way, holds no call until 加入.
    #[test]
    fn the_call_is_the_microphones_server_whatever_is_in_view() {
        with_live(|live, _app| {
            let connecting = fixture::server(B, Status::Connecting { attempt: 0 }, None);
            live.servers.set(vec![online(A), connecting]);
            let call = || untracked(|| live.call()).map(|s| s.key);
            live.settings.set(Some(fixture::settings()));
            assert_eq!(call(), None, "the microphone goes nowhere yet");
            let active = |key| Settings {
                active: Some(key),
                ..fixture::settings()
            };
            live.settings.set(Some(active(B)));
            assert_eq!(call(), Some(B), "on its way");
            live.picked.set(Some(B));
            live.settings.set(Some(active(A)));
            assert_eq!(call(), Some(A), "B in view, the call A's");
            let mut out = online(A);
            fixture::leave_voice(&mut out);
            live.servers.set(vec![out]);
            assert_eq!(call(), None, "out of voice, the microphone goes nowhere");
            live.servers
                .set(vec![fixture::server(A, Status::Off, None)]);
            assert_eq!(call(), None, "a server off has no call");
        });
    }

    /// A chat is read up to its newest message shown: none while it shows
    /// nothing of the server's, as its page is on its way, and not past a
    /// message this user still sends.
    #[test]
    fn a_chat_is_read_up_to_its_newest_message_shown() {
        let chat = |messages| Chat {
            events: Vec::new(),
            channel: ChannelId(2),
            older: Default::default(),
            messages,
        };
        assert_eq!(read_mark(&chat(Vec::new())), None);
        let sending = Message {
            seq: None,
            ..fixture::message(9, 1)
        };
        assert_eq!(read_mark(&chat(vec![sending.clone()])), None);
        let shown = vec![fixture::message(4, 2), fixture::message(6, 2), sending];
        assert_eq!(read_mark(&chat(shown)), Some((ChannelId(2), 6)));
    }

    /// A server shows what this user missed there only while connected:
    /// the core keeps the room and the chat of one that retries. The chat
    /// shows the dot of its own channel.
    #[test]
    fn only_a_connected_server_is_unread() {
        with_live(|live, _app| {
            let chat = Chat {
                events: Vec::new(),
                channel: ChannelId(1),
                older: Default::default(),
                messages: Vec::new(),
            };
            live.chats.set([(B, chat)].into());
            let mut room = fixture::room(vec![member(1, 1), member(2, 1)]);
            room.channels[1].unread = true;
            let room = Some(room);
            let b = |status| fixture::server(B, status, room.clone());
            let unread = |s: Server| untracked(|| live.unread(&s));
            assert!(unread(b(Status::Online)), "a server in the back");
            let online = b(Status::Online);
            assert!(
                !untracked(|| live.chat_unread(&online)),
                "the chat's own read"
            );
            assert!(untracked(|| live.channel_unread(&online, ChannelId(2))));
            let retrying = Status::Retrying {
                attempt: 1,
                retry_at_ms: 0,
                error: Failure::Unreachable,
            };
            assert!(!unread(b(retrying)), "not connected");
            assert!(!unread(b(Status::Off)), "left");
        });
    }

    /// Each set shows as the core last told it. An empty one, and the set of
    /// a server that is gone, hold nothing.
    #[test]
    fn a_set_of_stickers_shows_as_the_core_told_it() {
        with_live(|live, _app| {
            let shell = fixture::Bare(live);
            let one = vec![fixture::sticker(320, 200)];
            let told = |server, stickers| live.apply(shell, Update::Stickers { server, stickers });
            live.apply(shell, Update::Servers(vec![online(A)]));
            told(Some(A), one.clone());
            told(None, one.clone());
            assert_eq!(untracked(|| live.stickers_in(Some(A))), one);
            told(None, Vec::new());
            assert_eq!(untracked(|| live.stickers_in(None)), []);
            live.apply(shell, Update::Servers(vec![online(B)]));
            assert_eq!(untracked(|| live.stickers_in(Some(A))), []);
        });
    }

    /// An image too large to read says so at the set it was chosen for, and
    /// at no other. A pick for another set does not end the line, nor does an
    /// avatar's failure show at a set or a sticker's at the avatar.
    #[test]
    fn an_image_that_did_not_join_a_set_says_so_there() {
        with_live(|live, app| {
            live.add_stickers(None, vec![Err(FileProblem::TooLarge)]);
            let line = |set| untracked(|| live.sticker_line(set));
            let too_large = Some(strings::IMAGE_TOO_LARGE.get().to_owned());
            assert_eq!((line(None), line(Some(A))), (too_large.clone(), None));
            assert_eq!(untracked(|| live.bad_image_line()), None);
            live.apply(app, Update::BadImage(ImageError::NotSaved));
            live.add_stickers(Some(A), vec![Err(FileProblem::TooMany(30))]);
            let cut = Some(strings::only_first(30));
            assert_eq!((line(None), line(Some(A))), (too_large, cut));
        });
    }

    /// A note pressed for a server still on its way opens only while the
    /// user looks at that server: picking another forgets it.
    #[test]
    fn a_pressed_note_is_forgotten_once_another_server_is_picked() {
        with_live(|live, _app| {
            live.forget_opening_elsewhere();
            let at_b = Opening {
                place: Place::of(&online(B)).unwrap(),
                target: NoteTarget::Chat,
            };
            batch(|| {
                live.picked.set(Some(B));
                live.opening.set(Some(at_b.clone()));
            });
            assert_eq!(live.opening.get_untracked(), Some(at_b), "its own server");
            live.picked.set(Some(A));
            assert_eq!(live.opening.get_untracked(), None, "another server");
        });
    }

    #[test]
    fn delayed_note_preserves_target_across_reconnect() {
        #[derive(Clone, Copy)]
        struct Capture(Live, Signal<Vec<(Place, NoteTarget)>>);
        impl Shell for Capture {
            fn live(self) -> Live {
                self.0
            }
            fn copied(self, _: ServerKey) {}
            fn pressed(self, _: &Place) {}
            fn opens(self, place: &Place, target: NoteTarget) {
                self.1.update(|v| v.push((*place, target)));
            }
            fn opened(self, _: String) {}
            fn chat_shown(self) -> Option<ServerKey> {
                None
            }
        }

        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let live = Live::default();
        let opened = signal(Vec::new());
        let shell = Capture(live, opened);

        let retrying = fixture::server(
            A,
            Status::Retrying {
                attempt: 1,
                retry_at_ms: 0,
                error: Failure::Dropped,
            },
            None,
        );
        live.apply(shell, Update::Servers(vec![retrying]));
        let place = Place {
            server: A,
            channel: ChannelId(1),
        };
        assert!(!live.open_note(place, NoteTarget::Channel));
        assert!(opened.get_untracked().is_empty());

        live.apply(shell, Update::Servers(vec![online(A)]));
        live.open_pressed(shell);
        assert_eq!(opened.get_untracked(), [(place, NoteTarget::Channel)]);
    }

    /// A press in a drop the apps hide is not lost: it opens once the link
    /// is back.
    #[test]
    fn a_note_pressed_in_a_held_drop_waits_for_the_link() {
        with_live(|live, app| {
            live.apply(app, Update::Servers(vec![online(A)]));
            live.held.set(crate::grace::Held([A].into()));
            let place = Place::of(&online(A)).unwrap();
            assert!(!live.open_note(place, NoteTarget::Chat), "held");
            live.held.set(crate::grace::Held::default());
            assert!(live.open_waiting().is_some(), "the link is back");
        });
    }

    #[test]
    fn role_change_clears_cached_invites() {
        with_live(|live, app| {
            let mut s_a = online(A);
            s_a.room.as_mut().unwrap().members[0].admin = true;
            let s_b = online(B);
            live.apply(app, Update::Servers(vec![s_a.clone(), s_b.clone()]));
            live.apply(
                app,
                Update::Invites {
                    server: A,
                    invites: Vec::new(),
                },
            );
            live.apply(
                app,
                Update::Invites {
                    server: B,
                    invites: Vec::new(),
                },
            );

            s_a.room.as_mut().unwrap().members[0].admin = false;
            live.apply(app, Update::Servers(vec![s_a, s_b]));
            assert!(live.invites.with_untracked(|m| !m.contains_key(&A)));
            assert!(live.invites.with_untracked(|m| m.contains_key(&B)));
        });
    }

    #[test]
    fn the_bans_an_admin_saw_go_with_the_role_and_the_server() {
        with_live(|live, app| {
            let mut s_a = online(A);
            s_a.room.as_mut().unwrap().members[0].admin = true;
            let s_b = online(B);
            let bans = |server| Update::Bans {
                server,
                bans: Vec::new(),
            };
            live.apply(app, Update::Servers(vec![s_a.clone(), s_b.clone()]));
            live.apply(app, bans(A));
            live.apply(app, bans(B));
            assert!(untracked(|| live.ban_rows(A)).is_some());
            s_a.room.as_mut().unwrap().members[0].admin = false;
            live.apply(app, Update::Servers(vec![s_a.clone(), s_b.clone()]));
            assert!(untracked(|| live.ban_rows(A)).is_none(), "demoted");
            assert!(untracked(|| live.ban_rows(B)).is_some());
            live.apply(app, Update::Servers(vec![s_a.clone()]));
            live.apply(app, Update::Servers(vec![s_a, s_b]));
            assert!(
                untracked(|| live.ban_rows(B)).is_none(),
                "removed and added again"
            );
        });
    }

    /// 回复 writes what the draft answers and puts the caret at its end; a
    /// menu kept open past a recall does nothing, and the recall takes the
    /// reply from the draft.
    #[test]
    fn a_reply_waits_in_the_draft_until_its_original_is_recalled() {
        with_live(|live, app| {
            let mut server = online(A);
            server.room.as_mut().unwrap().replies = true;
            let at = Place {
                server: A,
                channel: ChannelId(1),
            };
            let chat = |recalled| Update::Chat {
                server: A,
                chat: Some(Chat {
                    events: Vec::new(),
                    channel: at.channel,
                    older: Default::default(),
                    messages: vec![Message {
                        text: "人齐了吗？".into(),
                        recalled,
                        ..fixture::message(4, 2)
                    }],
                }),
            };
            live.apply(app, Update::Servers(vec![server]));
            live.apply(app, chat(None));
            live.drafts.update(|d| d.write(at, "快了🙂"));
            live.message_action(&at, 4, MessageAction::Reply);
            let answers = || (live.drafts).with_untracked(|d| d.reply(&at).map(|o| o.seq));
            assert_eq!(answers(), Some(4));
            let fill = Fill { at, caret: 4 };
            assert_eq!(live.fill.get_untracked(), Some(fill), "in UTF-16 units");

            // The chat may hold its line no longer.
            let which = howl_client::Recalled::These(vec![(at.channel, 4)]);
            live.apply(
                app,
                Update::Recalled {
                    server: A,
                    which,
                    live: false,
                },
            );
            assert_eq!(answers(), None);
            live.apply(app, chat(Some(howl_client::RecalledBy::Author)));
            live.message_action(&at, 4, MessageAction::Reply);
            assert_eq!(answers(), None, "recalled since the menu opened");
        });
    }

    /// A picture opened whole closes for good once its server leaves the
    /// view or its chat changes channel: it never opens again by itself.
    #[test]
    fn the_viewer_closes_for_good_once_its_picture_leaves() {
        with_live(|live, _app| {
            live.close_gone_viewer();
            let picture = Message {
                image: Some(fixture::picture()),
                ..fixture::message(7, 2)
            };
            let chat = |messages| Update::Chat {
                server: A,
                chat: Some(Chat {
                    events: Vec::new(),
                    channel: howl_client::ChannelId(1),
                    older: Default::default(),
                    messages,
                }),
            };
            live.settings.set(Some(fixture::settings()));
            live.apply(Bare(live), Update::Servers(vec![online(A), online(B)]));
            live.apply(Bare(live), chat(vec![picture.clone()]));
            live.picked.set(Some(A));
            let open = || untracked(|| live.viewed()).is_some();

            live.open_picture(A, &picture);
            assert!(open());
            live.picked.set(Some(B));
            assert!(!open(), "not over another server");
            live.picked.set(Some(A));
            assert!(!open(), "closed for good");

            live.open_picture(A, &picture);
            live.apply(Bare(live), chat(Vec::new()));
            live.apply(Bare(live), chat(vec![picture]));
            assert!(!open(), "closed with its chat");
        });
    }

    /// The core's answer for a file asked for finds it by its hash, though
    /// the chat shows another channel by then: one the server let go of, or
    /// this device could not keep, says so.
    #[test]
    fn a_file_asked_for_hears_why_it_failed_whatever_chat_shows() {
        with_live(|live, _app| {
            let file = MessageFile {
                hash: Hash([1; 32]),
                name: "a.txt".into(),
                size: 5,
                state: howl_client::FileState::Remote,
            };
            let failed = |why| Update::Fetched {
                server: A,
                file: Hash([1; 32]),
                got: Err(why),
            };
            let at = Place {
                server: A,
                channel: ChannelId(1),
            };
            live.fetch_file(&at, &file, Some("saved.txt".into()));
            // The user moved: the chat of the new channel lacks the file.
            let moved = Chat {
                events: Vec::new(),
                channel: howl_client::ChannelId(2),
                older: Default::default(),
                messages: Vec::new(),
            };
            let chat = Some(moved);
            live.apply(Bare(live), Update::Chat { server: A, chat });
            live.apply(Bare(live), failed(Unfetched::Gone));
            let line = untracked(|| live.composer_line(Some(&at)));
            assert_eq!(line.as_deref(), Some(crate::strings::FILE_EXPIRED.get()));
            assert!(live.handing.get_untracked().is_empty());

            live.fetch_file(&at, &file, Some("unsaved.txt".into()));
            live.apply(Bare(live), failed(Unfetched::Failed));
            let line = untracked(|| live.composer_line(Some(&at)));
            assert_eq!(line.as_deref(), Some(crate::strings::FILE_NOT_SAVED.get()));
            assert!(live.handing.get_untracked().is_empty());

            let stats = howl_client::ShareStats::default();
            let block = Update::Stats {
                server: A,
                stats: stats.clone(),
            };
            live.apply(Bare(live), block);
            assert_eq!(live.stats.get_untracked().get(&A), Some(&stats));
        });
    }

    /// A draft the core refused stays, and the line says why for a while,
    /// in its own chat alone.
    #[test]
    fn a_refused_draft_stays_and_says_why() {
        with_live(|live, _app| {
            let at = Place {
                server: A,
                channel: ChannelId(1),
            };
            live.drafts.update(|d| d.write(at, "长"));
            let mut sent = None;
            live.drafts.update(|d| sent = d.submit(&at));
            let sent = sent.unwrap();
            let kept = Err(NotSent::TooLong);
            live.answer(drafts::Answer { sent, kept });
            assert_eq!(live.drafts.with_untracked(|d| d.get(&at).to_owned()), "长");
            let line = |at: &Place| untracked(|| live.composer_line(Some(at)));
            let why = Some(crate::strings::MESSAGE_TOO_LONG.get());
            assert_eq!(line(&at).as_deref(), why);
            let beside = Place {
                channel: ChannelId(2),
                ..at
            };
            let other = Place { server: B, ..at };
            assert_eq!([line(&beside), line(&other)], [None, None]);
            live.now.set(live.chat_problem.get_untracked().unwrap().1);
            assert_eq!(line(&at), None);
        });
    }

    /// A file pressed again while it loads is handed on once: a second
    /// copy would replace the first while another app reads it.
    #[test]
    fn a_file_pressed_twice_while_it_loads_is_handed_on_once() {
        with_live(|live, _app| {
            let file = MessageFile {
                hash: Hash([1; 32]),
                name: "a.txt".into(),
                size: 5,
                state: howl_client::FileState::Loading,
            };
            let at = Place {
                server: A,
                channel: ChannelId(1),
            };
            live.fetch_file(&at, &file, None);
            live.fetch_file(&at, &file, None);
            assert_eq!(live.handing.get_untracked().len(), 1);
        });
    }

    /// Why an image was of no use shows for a while, whether the app or
    /// the core found it.
    #[test]
    fn a_bad_image_says_why_until_its_time() {
        with_live(|live, _app| {
            let line = || untracked(|| live.bad_image_line());
            let ticks = || untracked(|| live.ticks());
            assert_eq!((line(), ticks()), (None, false));
            live.apply(Bare(live), Update::BadImage(ImageError::NotSaved));
            assert_eq!(line(), Some(crate::strings::IMAGE_NOT_SAVED));
            let to = Target::Avatar(None);
            live.use_images(&to, vec![Err(ImageError::TooLarge)]);
            assert_eq!(line(), Some(crate::strings::IMAGE_TOO_LARGE));
            assert!(ticks(), "the clock runs to its end");
            let until = live.bad_image.get_untracked().unwrap().1;
            live.now.set(until);
            assert_eq!((line(), ticks()), (None, false));
        });
    }

    /// The call's timer counts from when this user's voice began on the
    /// call's server: a mute, a channel or a reconnect keeps it; another
    /// server's call has its own; a server kept in voice keeps its start
    /// for a return; a new join on a server begins anew.
    #[test]
    fn the_call_notice_counts_from_the_voice_on_the_calls_server() {
        with_live(|live, _| {
            let clock = Rc::new(Cell::new(0));
            let sent = Rc::new(RefCell::new(Vec::new()));
            call_notices(
                live,
                || false,
                {
                    let c = Rc::clone(&clock);
                    move || c.get()
                },
                {
                    let sent = Rc::clone(&sent);
                    move |n| sent.borrow_mut().push((n.server.to_owned(), n.since))
                },
            );
            // The call's server and start as last sent, after `change` at `at`.
            live.audio.set(in_voice());
            let at = |at: u64, change: &dyn Fn()| {
                clock.set(at);
                batch(change);
                sent.borrow().last().cloned().unwrap()
            };
            let voice_in = |key, channel, status| {
                fixture::server(key, status, Some(fixture::room(vec![member(1, channel)])))
            };
            let mut out_of_voice = online(A);
            fixture::leave_voice(&mut out_of_voice);
            let set = |active, muted, servers: Vec<Server>| {
                live.settings.set(Some(Settings {
                    active,
                    muted,
                    ..fixture::settings()
                }));
                live.servers.set(servers);
            };
            let a = online(A).label;
            let b = online(B).label;
            let retrying = Status::Retrying {
                attempt: 1,
                retry_at_ms: 1,
                error: Failure::Dropped,
            };
            let a_in = || voice_in(A, 1, Status::Online);
            let b_in = || voice_in(B, 1, Status::Online);

            assert_eq!(
                at(1, &|| set(None, false, vec![a_in()])),
                (String::new(), None)
            );
            assert_eq!(
                at(5, &|| set(Some(A), false, vec![a_in()])),
                (a.clone(), Some(5))
            );
            let kept = (a.clone(), Some(5));
            assert_eq!(at(6, &|| set(Some(A), true, vec![a_in()])), kept, "a mute");
            let moved = || set(Some(A), true, vec![voice_in(A, 2, Status::Online)]);
            assert_eq!(at(7, &moved), kept, "a channel");
            let dropped = || set(Some(A), true, vec![voice_in(A, 2, retrying.clone())]);
            assert_eq!(at(8, &dropped), kept, "a reconnect");

            assert_eq!(
                at(20, &|| set(Some(B), false, vec![a_in(), b_in()])),
                (b.clone(), Some(20)),
                "B's call"
            );
            assert_eq!(
                at(30, &|| set(Some(A), false, vec![a_in(), b_in()])),
                (a.clone(), Some(5)),
                "back to A"
            );
            assert_eq!(
                at(40, &|| set(Some(B), false, vec![a_in(), b_in()])),
                (b.clone(), Some(20))
            );
            at(45, &|| {
                set(Some(B), false, vec![out_of_voice.clone(), b_in()])
            });
            assert_eq!(
                at(50, &|| set(Some(A), false, vec![a_in(), b_in()])),
                (a.clone(), Some(50)),
                "A's voice ended"
            );

            assert_eq!(
                at(60, &|| set(Some(A), false, vec![out_of_voice.clone()])),
                (String::new(), None),
                "left"
            );
            assert_eq!(
                at(70, &|| set(Some(A), false, vec![a_in()])),
                (a, Some(70)),
                "joined again"
            );
        });
    }

    /// The grant to notify sends the call's notice again as it was:
    /// Android dropped the one before.
    #[test]
    fn a_grant_sends_the_call_notice_again() {
        with_live(|live, _| {
            let granted = signal(false);
            let sent = Rc::new(RefCell::new(Vec::new()));
            call_notices(live, move || granted.get(), || 5, {
                let sent = Rc::clone(&sent);
                move |n| sent.borrow_mut().push((n.server.to_owned(), n.since))
            });
            live.settings.set(Some(Settings {
                active: Some(A),
                ..fixture::settings()
            }));
            live.servers.set(vec![online(A)]);
            live.audio.set(in_voice());
            let call = (online(A).label, Some(5));
            assert_eq!(sent.borrow().last(), Some(&call));
            let before = sent.borrow().len();
            granted.set(true);
            assert_eq!(sent.borrow().len(), before + 1);
            assert_eq!(sent.borrow().last(), Some(&call));
        });
    }

    /// The call notification names this user's channel in the call while
    /// its room shows, else nothing. Voice on another server names nothing
    /// and gives no keys, as they act on the call only.
    #[test]
    fn the_notification_names_this_users_channel_in_the_call() {
        with_live(|live, _app| {
            live.audio.set(in_voice());
            let notice = |active, servers| {
                let settings = Settings {
                    active,
                    ..fixture::settings()
                };
                live.settings.set(Some(settings));
                live.servers.set(servers);
                untracked(|| live.call_notice())
            };
            let channel = |active, server| notice(active, vec![server]).channel;
            let a_in = |status, channel| {
                fixture::server(A, status, Some(fixture::room(vec![member(1, channel)])))
            };
            let dropped = Status::Retrying {
                attempt: 1,
                retry_at_ms: 1,
                error: Failure::Dropped,
            };
            assert_eq!(channel(None, a_in(Status::Online, 1)), "", "no mic");
            assert_eq!(channel(Some(A), a_in(Status::Online, 1)), "大厅");
            assert_eq!(channel(Some(A), a_in(Status::Online, 2)), "游戏");
            assert_eq!(channel(Some(A), a_in(dropped, 2)), "游戏", "the room shows");
            assert_eq!(channel(Some(A), online(B)), "", "left");

            let b_in = fixture::server(B, Status::Online, Some(fixture::room(vec![member(1, 2)])));
            let both = notice(Some(A), vec![a_in(Status::Online, 1), b_in.clone()]);
            assert_eq!(both.channel, "大厅", "the call's, not the other voice's");
            let mut a_left = a_in(Status::Online, 1);
            fixture::leave_voice(&mut a_left);
            let left = CallShown {
                key: None,
                channel: String::new(),
                server: String::new(),
                mic: None,
                leave: None,
            };
            assert_eq!(
                notice(Some(A), vec![a_left, b_in]),
                left,
                "left the call's voice"
            );
        });
    }
}
