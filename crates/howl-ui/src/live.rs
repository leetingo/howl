//! The core's latest state as every app holds it, and the one loop that
//! keeps it: the running core, its blocks as signals, the chat drafts,
//! the clock, a pressed note's conversation, the invite link asked for,
//! and the server in view. Each app adds only what it alone decides,
//! through [`Shell`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use howl_client::{CallNotice, NewerStore, ShareNotice};
use nsh_core::element::set_clipboard;
use nsh_core::file_dialog::SaveDialog;
use nsh_core::platform::{Lifecycle, NetworkKind};
use nsh_core::prelude::*;

use crate::core::{
    AddressJoin, Audio, Ban, CanShare, ChannelId, Chat, Core, Event, Hash, Held, ImageError,
    InviteCopy, InviteInfo, Lens, Media, Member, MemberInfo, Message, MessageFile, MessageImage,
    MicLevel, NotSent, Pick, Room, Server, ServerKey, Settings, ShareBitrate, ShareFps,
    ShareProblem, ShareQuality, ShareSource, ShareStats, Talk, Unfetched, Update, UserId, Video,
    Volume, address_answer, invite_to_copy, now_ms,
};
use crate::cues::{self, Heard};
use crate::drafts::{self, Drafts, Place};
use crate::feeds::{Feed, Feeds};
use crate::files::{self, FileProblem};
use crate::images::{self, Chosen, Target};
use crate::inbox::{self, Inbox, NoteTarget};
use crate::language::Word;
use crate::notify::{self, Looking, Notes, Open};
use crate::scene::{self, Answer, Confirm, Mark, PersonAction, Phase, VoiceSettings};
use crate::share::{self, Asked, PhoneShare, ShareButton, Watch};
use crate::task::{outlive, owned};
use crate::theme;
use crate::{stats, strings};

thread_local! {
    /// The app's core, on the thread its views run on: it owns the
    /// identity file and the store.
    // Clippy misreads a const initializer on Android, whose TLS is emulated.
    #[allow(clippy::missing_const_for_thread_local)]
    static CORE: RefCell<Option<Core>> = const { RefCell::new(None) };
}

fn notice_until() -> u64 {
    now_ms() + theme::DURATION_NOTICE as u64
}

fn active_notice<T: Copy + 'static>(now: Signal<u64>, sig: Signal<Option<(T, u64)>>) -> Option<T> {
    let (val, until) = sig.get()?;
    (now.get() < until).then_some(val)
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

/// The server whose chat this user reads now: on screen with nothing
/// over it, in the app's main window while the app is in front with the
/// focus. Notes and read marks both go by it.
pub fn reading(shell: impl Shell) -> Option<ServerKey> {
    Looking::now(shell.focused(), shell.chat_shown()).reads()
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

    /// The server whose chat is on screen, with nothing over it.
    fn chat_shown(self) -> Option<ServerKey>;

    /// A line on screen shows time: a retry's countdown, or a line that
    /// shows until a time on [`Live::now`]. The clock ticks only then.
    fn shows_time(self) -> bool;

    /// Hands `path`, a chat file's copy under its own name, to another
    /// app: the system opens it in its default app. False if none took it.
    fn hand_off(self, path: PathBuf) -> impl Future<Output = bool> + 'static {
        let opening = open_path(path);
        async move { opening.await.is_ok() }
    }
}

#[derive(Clone, Copy)]
pub struct Live {
    pub servers: Signal<Vec<Server>>,
    /// The servers held through a drop, which show online.
    pub held: Signal<Held>,
    pub settings: Signal<Option<Settings>>,
    pub audio: Signal<Audio>,
    pub talk: Signal<Talk>,
    /// The microphone, while a page shows the meter: `Core::show_meter`.
    pub meter: Signal<MicLevel>,
    pub chats: Signal<HashMap<ServerKey, Chat>>,
    /// Each server's full member list, once this user asked for it.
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
    pub invite: Signal<Option<InviteCopy>>,
    /// The server added by its address alone, from 加入 or 重新信任 until
    /// the core saved it; a failure stays for its line.
    pub address: Signal<Option<AddressJoin>>,
    /// Each server's bans, as the server last answered an admin.
    pub bans: Signal<HashMap<ServerKey, Vec<Ban>>>,
    /// Each server's invite links still open that this user sees, as the
    /// server last answered.
    pub invites: Signal<HashMap<ServerKey, Vec<InviteInfo>>>,
    /// Now in ms since the Unix epoch: as each change lands, and a few
    /// times a second while [`Shell::shows_time`]. Else it stands still,
    /// so a deadline counts from `now_ms`, not from it.
    pub now: Signal<u64>,
    /// False until the core first lists its servers, so a returning user
    /// never sees the first launch flash by.
    pub loaded: Signal<bool>,
    /// Whether this device encodes H.264; `None` until `Event::Device`,
    /// which sets `shares` too.
    pub encodes: Signal<Option<bool>>,
    /// This device shows a watched share; false until `Event::Device`.
    pub decodes: Signal<bool>,
    /// What this device may share; nothing until `Event::Device`.
    pub shares: Signal<CanShare>,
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
    /// the quality menu's choices follow; `None` before the first pick.
    pub picked_size: Signal<Option<(u32, u32)>>,
    /// Why an image the user chose was of no use, until the time in ms
    /// since the Unix epoch.
    pub bad_image: Signal<Option<(ImageError, u64)>>,
    /// The picture opened whole: its server and its message.
    pub viewing: Signal<Option<(ServerKey, i64)>>,
    /// Why the last message, picture or file the user sent, or file they
    /// asked for, went nowhere, until the time in ms since the Unix epoch.
    pub chat_problem: Signal<Option<(Word, u64)>>,
    /// The files the user asked to save or open, until they are here.
    handing: Signal<Vec<Handing>>,
    /// The views that show each `Feed`.
    feeds: Feeds,
}

/// A file the user asked for, which goes on once the core has it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Handing {
    server: ServerKey,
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
            now: signal(now_ms()),
            loaded: signal(false),
            encodes: signal(None),
            decodes: signal(false),
            shares: signal(CanShare::default()),
            most_fps: signal(ShareFps::F60.fps()),
            stats: signal(HashMap::new()),
            pick_problem: signal(None),
            picked_size: signal(None),
            bad_image: signal(None),
            viewing: signal(None),
            chat_problem: signal(None),
            handing: signal(Vec::new()),
            feeds: Feeds::new(),
        }
    }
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

    /// Whether links waiting to retry may dial now: a new network, a wake
    /// from sleep, or a phone back in front (phones sleep into the
    /// background). Losing the network gives nothing to dial. The core
    /// lets one such dial in per wait.
    fn redials(self, now: Reach) -> bool {
        now.wakes != self.wakes
            || (now.front && !self.front)
            || (now.kind != self.kind && now.kind != NetworkKind::None)
    }
}

/// Why `start` started no core.
#[derive(Debug)]
pub enum NotStarted {
    /// A later build of Howl wrote the client's data. The core reads none
    /// of it and leaves it as it is; the app says so, and only an update
    /// gets past it.
    NewerData,
    Io(io::Error),
}

/// Starts the core on `dir` with the voice `media` and the share and
/// watch `video`, and keeps `shell`'s `Live` as the core changes: one
/// batch per change, so no view sees half of it. Each change then plays
/// its cue, shows its notes and names the call notification's channel.
pub fn start(
    shell: impl Shell,
    dir: &Path,
    media: Box<dyn Media>,
    video: Arc<dyn Video>,
) -> Result<(), NotStarted> {
    let live = shell.live();
    let (started, mut updates) =
        Core::start(dir, media, video).map_err(|e| match NewerStore::of(&e) {
            Some(_) => NotStarted::NewerData,
            None => NotStarted::Io(e),
        })?;
    CORE.set(Some(started));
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
    let notes = Notes::start((live.servers, live.settings), move || {
        Looking::now(shell.focused(), shell.chat_shown())
    });
    effect(move || live.mark_read(reading(shell)));
    live.feeds.follow(|feed, on| {
        core(|c| match feed {
            Feed::Preview => c.set_preview(on),
            Feed::Stats => c.show_stats(on),
            Feed::Meter => c.show_meter(on),
        });
    });
    let reach = RefCell::new(None::<Reach>);
    effect(move || {
        let now = Reach::now();
        if reach.replace(Some(now)).is_some_and(|was| was.redials(now)) {
            core(|c| c.network_changed());
        }
    });
    // The words go before the first block, and again in each language the
    // user picks: the notification can show as soon as a server is online,
    // before the room names a channel.
    let channel = computed(move || live.call_channel());
    effect(move || {
        howl_client::set_call_notice(CallNotice {
            title: strings::CALL_TITLE.get(),
            category: strings::CALL_CATEGORY.get(),
            channel: &channel.get(),
        });
    });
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
                Event::Device(device) => {
                    batch(|| {
                        live.encodes.set(Some(device.encodes));
                        live.decodes.set(device.decodes);
                        live.shares.set(device.shares);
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
    });
    effect(move || {
        let background = lifecycle() == Lifecycle::Background;
        core(|c| c.set_background(background));
    });
    live.close_gone_viewer();
    live.forget_opening_elsewhere();
    let ticks = computed(move || {
        let lines = live.bad_image_line().is_some() || live.chat_problem_line().is_some();
        shell.shows_time() || lines
    });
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
                // The invites a role saw go with it, until the core's
                // answer for the new role.
                let drop_invites: Vec<_> = (servers.iter())
                    .filter(|s| was_admin(s.key) != s.room.as_ref().map(scene::is_admin))
                    .map(|s| s.key)
                    .collect();
                if self.invites.with_untracked(|all| {
                    drop_invites.iter().any(|k| all.contains_key(k))
                        || all.keys().any(|k| !servers.iter().any(|s| s.key == *k))
                }) {
                    self.invites.update(|all| {
                        all.retain(|k, _| servers.iter().any(|s| s.key == *k));
                        for key in &drop_invites {
                            all.remove(key);
                        }
                    });
                }
                shell.listed(&servers);
                self.servers.set(servers);
                self.loaded.set(true);
            }
            Update::Settings(settings) => self.settings.set(Some(settings)),
            Update::Audio(audio) => self.audio.set(audio),
            Update::Talk(talk) => self.talk.set(talk),
            Update::Meter(level) => self.meter.set(level),
            Update::Chat { server, chat } => self.chats.update(|all| match chat {
                Some(chat) => {
                    all.insert(server, chat);
                }
                None => {
                    all.remove(&server);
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
                    drop(set_clipboard(link));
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
            Update::BadImage(why) => self.refuse_image(why),
            Update::Fetched { server, file, got } => {
                let mut asked = self.handing.get_untracked();
                let (done, left) = asked
                    .drain(..)
                    .partition(|h: &Handing| (h.server, h.file) == (server, file));
                self.handing.set(left);
                for h in done {
                    match &got {
                        Ok(path) => self.hand(shell, &h, path),
                        Err(Unfetched::Gone) => self.refuse_file(FileProblem::Expired),
                        Err(Unfetched::Failed) => self.refuse_file(FileProblem::NotSaved),
                    }
                }
            }
            Update::Stats { server, stats } => self.stats.update(|all| {
                all.insert(server, stats);
            }),
        }
    }

    /// Shows why an image the user chose was of no use, for a while.
    fn refuse_image(self, why: ImageError) {
        self.bad_image.set(Some((why, notice_until())));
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

    /// Shows `line` under the chat's field for a while.
    fn chat_problem(self, line: Word) {
        self.chat_problem.set(Some((line, notice_until())));
    }

    /// Shows why a file the user chose or asked for went nowhere.
    fn refuse_file(self, why: FileProblem) {
        self.chat_problem(files::problem_line(why));
    }

    /// The core's answer to a draft sent: the draft goes, or stays and a
    /// line says why.
    fn answer(self, answer: drafts::Answer) {
        if let Err(why) = answer.kept {
            self.refuse_send(why);
        }
        self.drafts.update(|d| d.answer(answer));
    }

    /// Shows why the core kept no message the user sent.
    fn refuse_send(self, why: NotSent) {
        self.chat_problem(drafts::unsent_line(why));
    }

    /// The line that says why the last message or file went nowhere, while
    /// it shows.
    pub fn chat_problem_line(&self) -> Option<Word> {
        active_notice(self.now, self.chat_problem)
    }

    /// The line under the chat's field at `at`: why the last message or
    /// file went nowhere, while it shows, else why the draft cannot go.
    pub fn composer_line(&self, at: Option<&Place>) -> Option<Word> {
        self.chat_problem_line().or_else(|| {
            let at = at?;
            self.drafts.with(|d| drafts::draft_line(d.get(at)))
        })
    }

    /// Sends each file the user chose to `at`, in a message of its own: the
    /// core makes a picture of it if it can, else sends it as a file. A
    /// line says why one went nowhere.
    pub fn send_chosen(self, at: &Place, chosen: Vec<files::Chosen>) {
        if !chosen.is_empty() {
            self.chat_problem.set(None);
        }
        for one in chosen {
            let (name, source) = match one {
                Ok(file) => file,
                Err(why) => {
                    self.refuse_file(why);
                    continue;
                }
            };
            let Some(sent) = core(|c| c.attach(at, name, source)) else {
                continue;
            };
            outlive(async move {
                if let Err(why) = sent.await {
                    self.refuse_send(why);
                }
            });
        }
    }

    fn pick_attach(
        self,
        at: Place,
        picking: impl Future<Output = Vec<nsh_core::picker::PickedFile>> + 'static,
    ) {
        outlive(async move {
            let picked = picking.await;
            self.send_chosen(&at, files::picked(picked));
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

    /// On a phone: fetches `m`'s file, then opens it in another app under
    /// its own name.
    pub fn open_file(self, server: ServerKey, m: &Message) {
        if let Some(file) = &m.file {
            self.fetch_file(server, file, None);
        }
    }

    /// On the desktop: asks where to save `m`'s file with the system's save
    /// dialog, which offers its name, and saves it there once fetched. The
    /// fetch starts at once, while the dialog shows.
    pub fn save_file(self, server: ServerKey, m: &Message) {
        let Some(file) = m.file.clone() else { return };
        if !files::reachable(&file) {
            return self.refuse_file(FileProblem::Expired);
        }
        core(|c| c.fetch_file(server, &file));
        let asking = pick_save_path(SaveDialog::new().file_name(&file.name));
        outlive(async move {
            match asking.await {
                Ok(Some(to)) => self.fetch_file(server, &file, Some(to)),
                Ok(None) => {}
                Err(_) => self.refuse_file(FileProblem::NotSaved),
            }
        });
    }

    /// Fetches the file and waits for it, to hand it on as `to` says.
    fn fetch_file(self, server: ServerKey, file: &MessageFile, to: Option<PathBuf>) {
        if !files::reachable(file) {
            return self.refuse_file(FileProblem::Expired);
        }
        core(|c| c.fetch_file(server, file));
        let handing = Handing {
            server,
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
    fn hand(self, shell: impl Shell, h: &Handing, path: &Path) {
        if let Some(to) = &h.to {
            if std::fs::copy(path, to).is_err() {
                self.refuse_file(FileProblem::NotSaved);
            }
            return;
        }
        let Some(dir) = core(|c| c.handed_dir().to_owned()) else {
            return;
        };
        let Ok(copy) = files::named_copy(path, &dir, &h.name) else {
            return self.refuse_file(FileProblem::NotSaved);
        };
        let handing = shell.hand_off(copy);
        outlive(async move {
            if !handing.await {
                self.refuse_file(FileProblem::NotOpened);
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
    /// goes there and this user to its channel, as `notify::open` tells;
    /// until then it waits, through a start too. True if it opened now.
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
        if open == Open::Wait {
            return None;
        }
        self.opening.set(None);
        if open != Open::Now {
            return None;
        }
        self.servers
            .with_untracked(|all| core(|c| c.open_note(all, &opening.place)));
        Some(opening)
    }

    /// Marks the chat of `reading`, the server whose chat this user reads,
    /// read, as each of its messages comes.
    fn mark_read(self, reading: Option<ServerKey>) {
        let Some(key) = reading else { return };
        let Some(channel) = self.chats.with(|c| c.get(&key).map(|c| c.channel)) else {
            return;
        };
        let unread = self.servers.with(|all| {
            let server = all.iter().find(|s| s.key == key);
            let room = server.and_then(|s| s.room.as_ref());
            room.and_then(|r| r.channel(channel))
                .is_some_and(|c| c.unread)
        });
        if unread {
            core(|c| c.read(key, channel, u64::MAX));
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

    /// The chat that shows for `server` has a message newer than this user
    /// read, as for `unread`.
    pub fn chat_unread(&self, server: &Server) -> bool {
        let channel = self.chats.with(|c| c.get(&server.key).map(|c| c.channel));
        channel.is_some_and(|c| self.channel_unread(server, c))
    }

    fn connected(&self, server: &Server) -> bool {
        Phase::of(Some(&self.shown(server.clone()))) == Phase::Online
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

    /// This user's channel in the active server's call while its room
    /// shows, else `""`: what the phone's call notification names.
    fn call_channel(&self) -> String {
        let active = (self.settings).with(|s| s.as_ref().and_then(|s| s.active));
        self.servers.with(|all| {
            (all.iter())
                .find(|s| Some(s.key) == active && Phase::of(Some(s)).shows_room())
                .and_then(|s| scene::my_channel(s.room.as_ref()?))
                .unwrap_or_default()
                .to_owned()
        })
    }

    pub(crate) fn heard(&self) -> Heard {
        self.servers.with_untracked(|all| {
            self.settings.with_untracked(|settings| {
                self.held
                    .with_untracked(|held| Heard::of(all, held, settings.as_ref()))
            })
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

    /// `server` as the apps show it: online while held through a drop.
    pub fn shown(&self, server: Server) -> Server {
        self.held.with(|h| h.shown(server))
    }

    pub fn phase(&self) -> Phase {
        Phase::of(self.server().map(|s| self.shown(s)).as_ref())
    }

    /// Which of the server menu's windows and sheets stay open on the
    /// server in view, and what they show. It reads the server as the
    /// apps show it, so a drop held through its grace keeps them and what
    /// the user typed in them. Opening one reads `scene::server_menu` on
    /// the link as the core sent it.
    pub fn kept_open(&self) -> scene::ServerMenu {
        scene::server_menu(self.server().map(|s| self.shown(s)).as_ref())
    }

    /// The picker opened at `asked` stays open: this user is still there,
    /// online as the apps show it.
    pub fn keeps_picker(&self, asked: Asked) -> bool {
        let server = (self.servers).with(|all| all.iter().find(|s| s.key == asked.server).cloned());
        server.is_some_and(|s| asked.holds(&[self.shown(s)]))
    }

    /// The rows of `server`'s ban list, once the server answered with it;
    /// `None` until then, which no list may show as empty.
    pub fn ban_rows(&self, server: ServerKey) -> Option<Vec<scene::BanRow>> {
        (self.bans).with(|all| all.get(&server).map(|b| scene::ban_rows(b)))
    }

    pub fn member_rows(&self, server: ServerKey) -> Vec<scene::MemberRow> {
        let Some(shown) = self.server().filter(|s| s.key == server) else {
            return Vec::new();
        };
        self.members.with(|all| {
            let list = all.get(&server).map_or(&[][..], Vec::as_slice);
            scene::member_list(list, shown.room.as_ref())
        })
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

    /// The server in view takes a join now. It reads the link as the
    /// core sent it, as `Core::join` does: a server held online after a
    /// drop takes none.
    pub fn can_join_channel(&self) -> bool {
        Phase::of(self.server().as_ref()).can_join_channel()
    }

    /// The link to the server in view is up, held or not: only then can
    /// a message go out.
    pub fn online(&self) -> bool {
        Phase::of(self.server().as_ref()) == Phase::Online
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

    pub fn call_phase(&self) -> Phase {
        Phase::of(self.call().map(|s| self.shown(s)).as_ref())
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
        let (layers, shows) = self
            .with_room(server, |r| {
                (r.watch_layers.clone(), share::watch(r).map(|w| w.shows))
            })
            .unwrap_or_default();
        // The stats of the share whose pictures show, not of one shown
        // before on the server.
        (self.stats).with(|all| {
            let watched = all.get(&server).and_then(|s| s.watch.as_ref());
            stats::watched(watched.filter(|w| Some(w.sharer) == shows), &layers)
        })
    }

    /// 统计信息 over the preview of this user's share.
    pub fn send_overlay(&self) -> stats::Overlay {
        let server = self.sharing();
        (self.servers).with(|servers| {
            let shared = servers.iter().find(|s| Some(s.key) == server);
            let room = shared.and_then(|s| s.room.as_ref());
            (self.stats).with(|all| {
                let sent = server.and_then(|k| all.get(&k)?.send.as_ref());
                stats::sent(sent, room)
            })
        })
    }

    /// What the share button of the room page in view offers.
    pub fn phone_choices(&self) -> Vec<PhoneShare> {
        let (page, call) = (self.server().map(|s| s.key), self.call());
        let shares = self.shares.get();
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
            self.picked_size.set(Some((pick.width, pick.height)));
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

    /// This user's voice goes out now: the talk key is down, or the call's
    /// server hears them speak, unmuted.
    pub fn sending(&self) -> bool {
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

    /// 共享声音, on until the core says otherwise, as the core starts.
    pub fn share_sound(&self) -> bool {
        self.setting(|s| s.share_sound, true)
    }

    /// What this device may share, as the core says; `None` until
    /// `Event::Device`.
    pub fn can_share(&self) -> Option<CanShare> {
        self.encodes.get().map(|_| self.shares.get())
    }

    /// Whether this device can start a share: `share::starts`; `None`
    /// until `Event::Device`.
    pub fn starts(&self) -> Option<bool> {
        self.can_share().map(share::starts)
    }

    /// Whether 共享声音 shows for a share of `source`, or with none for
    /// the next share: see `share::offers_share_sound`.
    pub fn offers_share_sound(&self, source: Option<&ShareSource>) -> bool {
        share::offers_share_sound(self.shares.get(), source)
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
}

#[cfg(test)]
mod tests {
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

    /// A new network, a wake, or a phone back in front redials links that
    /// wait; losing the network, or the app going to the back, does not.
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
                d.write(at_a.clone(), "给A的草稿");
                d.write(at_b.clone(), "给B的草稿");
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

    /// A row offers a join only while the link is up, though the window
    /// shows a server held online through a drop.
    #[test]
    fn a_held_server_shows_online_but_takes_no_join() {
        with_live(|live, app| {
            live.apply(app, Update::Servers(vec![online(A)]));
            live.picked.set(Some(A));
            assert!(live.can_join_channel());
            let mut dropped = online(A);
            dropped.status = Status::Retrying {
                attempt: 1,
                retry_at_ms: 0,
                error: Failure::Dropped,
            };
            live.apply(app, Update::Servers(vec![dropped]));
            live.held.set(crate::grace::Held([A].into()));
            assert_eq!(live.phase(), Phase::Online, "held");
            assert!(!live.can_join_channel());
        });
    }

    /// A drop held through its grace keeps the server menu's windows and
    /// the share picker open, though the menu offers none of them anew;
    /// past the grace they close.
    #[test]
    fn a_held_server_keeps_its_open_windows_but_opens_none() {
        with_live(|live, app| {
            let mut admin = online(A);
            admin.room.as_mut().unwrap().members[0].admin = true;
            let asked = Asked::of(&admin).unwrap();
            let mut dropped = admin;
            dropped.status = Status::Retrying {
                attempt: 1,
                retry_at_ms: 0,
                error: Failure::Dropped,
            };
            live.apply(app, Update::Servers(vec![dropped.clone()]));
            live.picked.set(Some(A));
            let kept =
                || untracked(|| (live.kept_open().server_settings, live.keeps_picker(asked)));
            assert_eq!(kept(), (false, false), "down past the grace");
            live.held.set(crate::grace::Held([A].into()));
            assert_eq!(kept(), (true, true), "held");
            let menu = scene::server_menu(Some(&dropped));
            assert!(
                !menu.server_settings && !menu.invites,
                "the menu opens none"
            );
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
    /// connects, is online or retries: a server in view, joined or on its
    /// way, holds no call until 加入.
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
            live.servers
                .set(vec![fixture::server(A, Status::Off, None)]);
            assert_eq!(call(), None, "a server off has no call");
        });
    }

    /// A server shows what this user missed there only while connected:
    /// the core keeps the room and the chat of one that retries. The chat
    /// shows the dot of its own channel.
    #[test]
    fn only_a_connected_server_is_unread() {
        with_live(|live, _app| {
            let chat = Chat {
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
                self.1.update(|v| v.push((place.clone(), target)));
            }
            fn opened(self, _: String) {}
            fn chat_shown(self) -> Option<ServerKey> {
                None
            }
            fn shows_time(self) -> bool {
                false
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
        assert!(!live.open_note(place.clone(), NoteTarget::Channel));
        assert!(opened.get_untracked().is_empty());

        live.apply(shell, Update::Servers(vec![online(A)]));
        live.open_pressed(shell);
        assert_eq!(opened.get_untracked(), [(place, NoteTarget::Channel)]);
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

    /// A file asked for goes where the user chose once the core answers
    /// for its hash, though the chat shows another channel by then; one
    /// the server let go of, or this device could not keep, says so
    /// instead.
    #[test]
    fn a_file_asked_for_is_saved_on_the_cores_answer_whatever_chat_shows() {
        with_live(|live, _app| {
            let dir = std::env::temp_dir().join(format!("howl-hand-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let blob = dir.join("blob");
            std::fs::write(&blob, b"bytes").unwrap();
            let file = MessageFile {
                hash: Hash([1; 32]),
                name: "a.txt".into(),
                size: 5,
                state: howl_client::FileState::Remote,
            };
            let fetched = |got| Update::Fetched {
                server: A,
                file: Hash([1; 32]),
                got,
            };
            let to = dir.join("saved.txt");
            live.fetch_file(A, &file, Some(to.clone()));
            // The user moved: the chat of the new channel lacks the file.
            let moved = Chat {
                channel: howl_client::ChannelId(2),
                older: Default::default(),
                messages: Vec::new(),
            };
            let chat = Some(moved);
            live.apply(Bare(live), Update::Chat { server: A, chat });
            assert!(!to.exists(), "not here yet");
            live.apply(Bare(live), fetched(Ok(blob)));
            assert_eq!(std::fs::read(&to).unwrap(), b"bytes");
            assert!(live.handing.get_untracked().is_empty());

            let later = dir.join("later.txt");
            live.fetch_file(A, &file, Some(later.clone()));
            live.apply(Bare(live), fetched(Err(Unfetched::Gone)));
            let line = untracked(|| live.chat_problem_line());
            assert_eq!(line, Some(crate::strings::FILE_EXPIRED));
            assert!(live.handing.get_untracked().is_empty());
            assert!(!later.exists());

            live.fetch_file(A, &file, Some(dir.join("unsaved.txt")));
            live.apply(Bare(live), fetched(Err(Unfetched::Failed)));
            let line = untracked(|| live.chat_problem_line());
            assert_eq!(line, Some(crate::strings::FILE_NOT_SAVED));
            assert!(live.handing.get_untracked().is_empty());
            std::fs::remove_dir_all(dir).unwrap();
            let stats = howl_client::ShareStats::default();
            let block = Update::Stats {
                server: A,
                stats: stats.clone(),
            };
            live.apply(Bare(live), block);
            assert_eq!(live.stats.get_untracked().get(&A), Some(&stats));
        });
    }

    /// A draft the core refused stays, and the line says why for a while.
    #[test]
    fn a_refused_draft_stays_and_says_why() {
        with_live(|live, _app| {
            let at = Place {
                server: A,
                channel: ChannelId(1),
            };
            live.drafts.update(|d| d.write(at.clone(), "长"));
            let mut sent = None;
            live.drafts.update(|d| sent = d.submit(&at));
            let sent = sent.unwrap();
            let kept = Err(NotSent::TooLong);
            live.answer(drafts::Answer { sent, kept });
            assert_eq!(live.drafts.with_untracked(|d| d.get(&at).to_owned()), "长");
            let line = || untracked(|| live.chat_problem_line());
            assert_eq!(line(), Some(crate::strings::MESSAGE_TOO_LONG));
            live.now.set(live.chat_problem.get_untracked().unwrap().1);
            assert_eq!(line(), None);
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
            live.fetch_file(A, &file, None);
            live.fetch_file(A, &file, None);
            assert_eq!(live.handing.get_untracked().len(), 1);
        });
    }

    /// Why an image was of no use shows for a while, whether the app or
    /// the core found it.
    #[test]
    fn a_bad_image_says_why_until_its_time() {
        with_live(|live, _app| {
            let line = || untracked(|| live.bad_image_line());
            assert_eq!(line(), None);
            live.apply(Bare(live), Update::BadImage(ImageError::NotSaved));
            assert_eq!(line(), Some(crate::strings::IMAGE_NOT_SAVED));
            let to = Target::Avatar(None);
            live.use_images(&to, vec![Err(ImageError::TooLarge)]);
            assert_eq!(line(), Some(crate::strings::IMAGE_TOO_LARGE));
            let until = live.bad_image.get_untracked().unwrap().1;
            live.now.set(until);
            assert_eq!(line(), None);
        });
    }

    /// The call notification names this user's channel on the
    /// microphone's server while its room shows, else nothing.
    #[test]
    fn the_notification_names_this_users_channel_in_the_active_call() {
        with_live(|live, _app| {
            let channel = |active, server| {
                let settings = Settings {
                    active,
                    ..fixture::settings()
                };
                live.settings.set(Some(settings));
                live.servers.set(vec![server]);
                live.call_channel()
            };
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
        });
    }
}
