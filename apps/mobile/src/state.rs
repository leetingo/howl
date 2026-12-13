//! The core's latest state, with what only the phone decides: the pages
//! pushed over the root, the sheet, the audio panel and the floating
//! window's corner. What the phone decides never outlives the server,
//! room or person it is about.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use howl_ui::core::{
    Card, ChannelId, Chat, FieldProblem, Joined, Media, Member, Server, ServerKey, ShareId, UserId,
    Video, check_join,
};
use howl_ui::drafts::Place;
use howl_ui::images::Face;
use howl_ui::inbox::NoteTarget;
use howl_ui::language::Word;
use howl_ui::live::{self, Live, Shell, core};
use howl_ui::media::Voice;
use howl_ui::onboarding::Guide;
use howl_ui::scene::{self, Phase};
use howl_ui::share::{self, Watch};
use howl_ui::task::outlive;
use howl_ui::theme::DURATION_NOTICE;
use howl_ui::update::Updater;

use crate::corner::Corner;
use crate::platform::{self, MicAnswer};
use nsh_core::platform::Lifecycle;
use nsh_core::prelude::*;

/// Where the client keeps its files, its media and the device's video: the
/// platform's data directory, voice and video, unless a test gives them.
pub struct Config {
    pub dir: PathBuf,
    /// `None` opens the platform's microphone and speaker when a call
    /// needs them.
    pub media: Option<Box<dyn Media>>,
    pub video: Option<Arc<dyn Video>>,
    pub check_updates: bool,
}

static CONFIG: Mutex<Option<Config>> = Mutex::new(None);

pub fn configure(config: Config) {
    *CONFIG.lock().unwrap() = Some(config);
}

/// What a sheet shows; one at a time, as the platforms present them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sheet {
    Join,
    Volume(ServerKey, UserId),
    ServerSettings(ServerKey),
    /// Every member, offline ones too, for a member who is no admin.
    Members(ServerKey),
    /// The invite links still open that this user sees.
    Invites(ServerKey),
    /// Over the watch page, which takes it along as it goes.
    ShareVolume,
}

/// That the clipboard took an invite link: for which server, and which
/// copy, so only the newest one's while ends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Copied {
    pub server: ServerKey,
    pub copy: u64,
}

/// The audio panel under the call bar's keys: down, or open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Down,
    Open,
}

/// A room page: the channel it shows, on its server, whose chat it opens.
/// What is typed there goes to that server only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomPage {
    pub server: ServerKey,
    pub channel: ChannelId,
}

/// The pages the dock opens; 我 with the page of one of its settings
/// over it, if one is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Inbox,
    Me(Option<Setting>),
}

impl Side {
    /// The pages it stands for, bottom to top.
    fn pages(self) -> impl Iterator<Item = Page> {
        let setting = match self {
            Side::Me(setting) => setting.map(Page::Setting),
            Side::Inbox => None,
        };
        std::iter::once(self.into()).chain(setting)
    }

    /// What stays once its top page went back: 我 under a setting's page.
    fn back(self) -> Option<Side> {
        match self {
            Side::Me(Some(_)) => Some(Side::Me(None)),
            Side::Me(None) | Side::Inbox => None,
        }
    }
}

/// A page that 我 opens, a row each on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    Identity,
    Voice,
    Notifications,
    Look,
    Language,
    Update,
}

/// What stands over a room page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Over {
    Chat,
    /// The watch, `fullscreen` in landscape with no system bars or header.
    Watch {
        fullscreen: bool,
    },
    /// This user's own share, large.
    Preview,
    Side(Side),
}

/// One page of the stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Root,
    Room,
    Chat,
    Watch,
    Preview,
    Inbox,
    Me,
    Setting(Setting),
}

impl From<Side> for Page {
    fn from(side: Side) -> Page {
        match side {
            Side::Inbox => Page::Inbox,
            Side::Me(_) => Page::Me,
        }
    }
}

/// The one stack of pages over the root: the root alone or with 通知 or
/// 我 over it, or a room page with at most one page over it; a setting's
/// page may stand over 我. A chat or a watch stands only over its room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Root(Option<Side>),
    Room(RoomPage, Option<Over>),
}

impl Route {
    /// The pages over the root, bottom to top.
    pub fn pages(self) -> Vec<Page> {
        match self {
            Route::Root(side) => side.into_iter().flat_map(Side::pages).collect(),
            Route::Room(_, over) => {
                let mut pages = vec![Page::Room];
                match over {
                    Some(Over::Chat) => pages.push(Page::Chat),
                    Some(Over::Watch { .. }) => pages.push(Page::Watch),
                    Some(Over::Preview) => pages.push(Page::Preview),
                    Some(Over::Side(side)) => pages.extend(side.pages()),
                    None => {}
                }
                pages
            }
        }
    }

    pub fn top(self) -> Page {
        self.pages().last().copied().unwrap_or(Page::Root)
    }

    fn has_me(self) -> bool {
        matches!(
            self,
            Route::Root(Some(Side::Me(_))) | Route::Room(_, Some(Over::Side(Side::Me(_))))
        )
    }

    pub fn room(self) -> Option<RoomPage> {
        match self {
            Route::Room(room, _) => Some(room),
            Route::Root(_) => None,
        }
    }

    /// The route once `page` went back, when it is on top; else as it is.
    pub fn back_from(self, page: Page) -> Route {
        if self.top() != page {
            return self;
        }
        match self {
            Route::Room(room, Some(Over::Side(side))) => {
                Route::Room(room, side.back().map(Over::Side))
            }
            Route::Room(room, Some(_)) => Route::Room(room, None),
            Route::Root(side) => Route::Root(side.and_then(Side::back)),
            Route::Room(_, None) => Route::Root(None),
        }
    }

    /// `setting`'s page over 我, while 我 is on top; else as it is.
    pub fn with_setting(self, setting: Setting) -> Route {
        let me = Side::Me(Some(setting));
        match self {
            Route::Root(Some(Side::Me(None))) => Route::Root(Some(me)),
            Route::Room(room, Some(Over::Side(Side::Me(None)))) => {
                Route::Room(room, Some(Over::Side(me)))
            }
            other => other,
        }
    }

    /// The dock's `side` on top: in place of the one there, else over
    /// what shows.
    pub fn with_side(self, side: Side) -> Route {
        match self {
            Route::Root(_) => Route::Root(Some(side)),
            Route::Room(room, _) => Route::Room(room, Some(Over::Side(side))),
        }
    }

    /// The watch page in or out of fullscreen; without it, as it is.
    pub fn fullscreen(self, fullscreen: bool) -> Route {
        match self {
            Route::Room(room, Some(Over::Watch { .. })) => {
                Route::Room(room, Some(Over::Watch { fullscreen }))
            }
            other => other,
        }
    }

    /// `over` on the room page, in place of what stood there; without a
    /// room page, as it is.
    pub fn over_room(self, over: Over) -> Route {
        match self {
            Route::Room(room, _) => Route::Room(room, Some(over)),
            root => root,
        }
    }

    /// The route without its room page: 通知 or 我 over it stays.
    pub fn without_room(self) -> Route {
        match self {
            Route::Room(_, Some(Over::Side(side))) => Route::Root(Some(side)),
            Route::Room(..) => Route::Root(None),
            root => root,
        }
    }
}

#[derive(Clone, Copy)]
pub struct State {
    pub live: Live,
    pub guide: Guide,
    pub sheet: Signal<Option<Sheet>>,
    /// The pages over the root. A room page shows the channel tapped,
    /// then follows `scene::destination`, and closes when this user
    /// leaves its room.
    pub route: Signal<Route>,
    /// A room page whose chat page opens once this user is in its channel.
    chat_asked: Signal<Option<RoomPage>>,
    pub panel: Signal<Panel>,
    /// The floating window's corner, kept across launches.
    pub corner: Signal<Corner>,
    /// A sharer a notification asked to watch, until the watch can start.
    pub watch_asked: Signal<Option<(ServerKey, ShareId)>>,
    /// The last invite link the clipboard took, while the phone says so.
    pub copied: Signal<Option<Copied>>,
    /// A link opened outside the app, until the card that adds a server
    /// takes it into its field.
    pub opened: Signal<Option<String>>,
    /// 统计信息 over the large pictures, for this run only.
    pub stats: Signal<bool>,
    pub updater: Updater,
}

impl Shell for State {
    fn live(self) -> Live {
        self.live
    }

    /// Says for a while that `server`'s invite link is on the clipboard; a
    /// later copy keeps it up for its own while.
    fn copied(self, server: ServerKey) {
        static COPIES: AtomicU64 = AtomicU64::new(0);
        let copy = COPIES.fetch_add(1, Ordering::Relaxed);
        self.copied.set(Some(Copied { server, copy }));
        outlive(async move {
            timer(Duration::from_millis(DURATION_NOTICE as u64)).await;
            if self.copied.get_untracked().is_some_and(|c| c.copy == copy) {
                self.copied.set(None);
            }
        });
    }

    fn pressed(self, place: &Place) {
        self.live.picked.set(Some(place.server));
        self.show_server(place.server);
    }

    /// The room page of its channel opens, and its chat page over it once
    /// the move there lands for a mention. A watch goes on in its tile.
    fn opens(self, place: &Place, target: NoteTarget) {
        self.open_note_page(place, target);
    }

    fn opened(self, link: String) {
        self.opened.set(Some(link));
    }

    /// A server added by its address alone comes into view as the core
    /// saved it, as one added by an invite does, unless the user went to a
    /// room page or another sheet meanwhile.
    fn added(self, server: ServerKey) {
        let away = self.route.get_untracked().room().is_some()
            || self.sheet.get_untracked().is_some_and(|s| s != Sheet::Join);
        if !away {
            self.show_server(server);
        }
    }

    /// Its page is on top, with no sheet over it, and this user is in its
    /// channel. The notes and the read marks go by it, so a chat counts as
    /// seen only while the phone shows it.
    fn chat_shown(self) -> Option<ServerKey> {
        let covered = self.sheet.get().is_some() || self.top() != Page::Chat;
        self.chat_server_key()
            .filter(|_| !covered && self.in_open_channel())
    }

    /// Home counts down to the retry of the server in view, the dock
    /// to the call's.
    fn shows_time(self) -> bool {
        self.live.phase().is_waiting_to_retry() || self.live.call_phase().is_waiting_to_retry()
    }

    fn hand_off(self, path: PathBuf) -> impl Future<Output = bool> + 'static {
        platform::hand_off(path)
    }
}

impl State {
    #[cfg(test)]
    fn new() -> State {
        State::with_dir(PathBuf::new())
    }

    fn with_dir(dir: PathBuf) -> State {
        let live = Live::default();
        State {
            live,
            guide: Guide::new(&dir, live),
            sheet: signal(None),
            route: signal(Route::Root(None)),
            chat_asked: signal(None),
            panel: signal(Panel::Down),
            corner: signal(Corner::default()),
            watch_asked: signal(None),
            copied: signal(None),
            opened: signal(None),
            stats: signal(false),
            updater: Updater::new(dir),
        }
    }

    /// The page on top of the stack.
    pub fn top(&self) -> Page {
        self.route.get().top()
    }

    /// The room page in the stack.
    pub fn room_page(&self) -> Option<RoomPage> {
        self.route.get().room()
    }

    /// The channel of the room page.
    pub fn channel_open(&self) -> Option<ChannelId> {
        self.room_page().map(|r| r.channel)
    }

    /// The server of the room page, whose chat the chat page shows.
    pub fn chat_server_key(&self) -> Option<ServerKey> {
        self.room_page().map(|r| r.server)
    }

    /// Moves the stack by `to`; only a change tells the pages, so the
    /// effects that move it settle. What the phone decided for a room page
    /// goes with the last one, however it went: the audio panel.
    fn reroute(&self, to: impl FnOnce(Route) -> Route) {
        let now = self.route.get_untracked();
        let next = to(now);
        batch(|| {
            if next != now {
                if now.has_me() && !next.has_me() {
                    self.guide.leave_settings();
                }
                self.route.set(next);
            }
            if now.room().is_some() && next.room().is_none() {
                self.panel.set(Panel::Down);
            }
        });
    }

    /// `page` went back, by the system's back or the user's swipe.
    pub fn back_from(&self, page: Page) {
        self.reroute(|r| r.back_from(page));
    }

    /// Shows 通知 or 我, as the dock opens them.
    pub fn show_side(&self, side: Side) {
        batch(|| {
            self.sheet.set(None);
            self.reroute(|r| r.with_side(side));
        });
    }

    /// Opens `setting`'s page over 我.
    pub fn open_setting(&self, setting: Setting) {
        self.reroute(|r| r.with_setting(setting));
    }

    /// Opens the chat page over the room page.
    pub fn open_chat(&self) {
        self.reroute(|r| r.over_room(Over::Chat));
    }

    /// The watch in view fills its own page over the room page.
    pub fn open_watch(&self) {
        self.reroute(|r| r.over_room(Over::Watch { fullscreen: false }));
    }

    /// This user's own share fills its own page over the room page.
    pub fn open_preview(&self) {
        self.reroute(|r| r.over_room(Over::Preview));
    }

    /// The preview fills its own page while this user shares.
    pub fn preview_shown(&self) -> bool {
        let big = matches!(self.route.get(), Route::Room(_, Some(Over::Preview)));
        big && self.live.sharing().is_some()
    }

    /// Watches `m`'s share on the server in view; one watch at a time, so
    /// it ends the one before.
    pub fn watch_share(&self, m: &Member) {
        if let (Some(server), Some(share)) = (untracked(|| self.live.server()), m.sharing) {
            core(|c| c.watch(server.key, share.id));
        }
    }

    /// The watch that fills its own page.
    pub fn watch_shown(&self) -> Option<Watch> {
        let big = matches!(self.route.get(), Route::Room(_, Some(Over::Watch { .. })));
        self.live.watch().filter(|_| big)
    }

    /// Whether the watch page fills the screen. It goes with the page,
    /// however the page goes.
    pub fn fullscreen(&self) -> bool {
        let route = self.route.get();
        matches!(
            route,
            Route::Room(_, Some(Over::Watch { fullscreen: true }))
        )
    }

    pub fn set_fullscreen(&self, on: bool) {
        self.reroute(|r| r.fullscreen(on));
    }

    /// Opens the room page for `place` (falling back to this user's current
    /// channel when `place.channel` no longer exists), and asks for its chat
    /// page when `target == NoteTarget::Chat`.
    pub fn open_note_page(self, place: &Place, target: NoteTarget) {
        let mine = self.live.servers.with_untracked(|all| {
            let room = all.iter().find(|s| s.key == place.server)?.room.as_ref()?;
            scene::destination(room)
        });
        let channel = self.channel_of(place).or(mine);
        let page = channel.map(|channel| RoomPage {
            server: place.server,
            channel,
        });
        batch(|| {
            self.sheet.set(None);
            self.reroute(|_| page.map_or(Route::Root(None), |p| Route::Room(p, None)));
            self.chat_asked
                .set((target == NoteTarget::Chat).then_some(page).flatten());
        });
    }

    /// Puts `key`'s channel tree on top, with no page or sheet over it,
    /// as the rail shows it. Showing moves no call: opening a room does.
    pub fn show_server(&self, key: ServerKey) {
        batch(|| {
            self.live.picked.set(Some(key));
            self.sheet.set(None);
            self.reroute(|_| Route::Root(None));
        });
    }

    /// Opens the room page of this user's channel in the call, as the
    /// floating window does: the call's server comes into view, whichever
    /// one was. Before its first room comes no channel is known: the
    /// call's server shows on the root.
    pub fn open_call(&self) {
        let Some(call) = untracked(|| self.live.call()) else {
            return;
        };
        if call.room.as_ref().and_then(scene::destination).is_some() {
            self.open_room(call);
        } else {
            self.show_server(call.key);
        }
    }

    /// Opens the room page of this user's channel on `server`, with no
    /// page or sheet over it. The call comes along, as to a channel
    /// opened.
    pub fn open_room(&self, server: Server) {
        let Some(channel) = server.room.as_ref().and_then(scene::destination) else {
            return;
        };
        core(|c| c.take_call(&server));
        batch(|| {
            self.live.picked.set(Some(server.key));
            self.sheet.set(None);
            self.show_room(server.key, channel);
        });
    }

    /// The server holds this user in the channel of the room page. Until a
    /// move there lands, the page shows no chat: no message of theirs could
    /// go there yet.
    pub fn in_open_channel(&self) -> bool {
        let open = self.channel_open();
        open.is_some() && self.live.me().map(|m| m.channel) == open
    }

    /// Takes the room page and the pages over it away; 通知 or 我 over
    /// it stays.
    pub fn close_room(&self) {
        self.reroute(Route::without_room);
    }

    /// Joins `channel` and opens its page; the call comes along. Every tap
    /// counts, even one back to the channel this user is leaving before
    /// the move echoed. While no move can go, only this user's own channel
    /// opens, as the room last seen.
    pub fn open_channel(&self, channel: ChannelId) {
        let Some(server) = untracked(|| self.live.server()) else {
            return;
        };
        let here = server.room.as_ref().and_then(scene::destination);
        if Phase::of(Some(&server)).can_join_channel() {
            core(|c| c.join(&server, channel));
        } else if here != Some(channel) {
            return;
        }
        self.show_room(server.key, channel);
    }

    /// Opens the page of `channel` on `server`, where a move asked for
    /// goes: the core then names it as `Room::going` until it lands.
    pub fn show_room(&self, server: ServerKey, channel: ChannelId) {
        self.reroute(|_| Route::Room(RoomPage { server, channel }, None));
    }

    /// 离开 on the room page: the call on its server ends and the channel
    /// tree shows again, where the server says 已离开.
    pub fn leave(&self) {
        let page = untracked(|| self.room_page()).map(|p| p.server);
        if let Some(key) = page.or_else(|| untracked(|| self.live.call()).map(|s| s.key)) {
            core(|c| c.leave(key));
        }
        self.close_room();
    }

    pub fn stop_watching(&self) {
        if let Some(server) = untracked(|| self.live.server()) {
            core(|c| c.stop_watching(server.key));
        }
    }

    pub fn member(&self, user: UserId) -> Option<Member> {
        self.live.room()?.members.into_iter().find(|m| m.id == user)
    }

    /// `m`'s face on `server`: this user's own as `my_face` shows it, so
    /// a new avatar shows before the server echoes it.
    pub fn face_on(&self, server: &Server, m: &Member) -> Face {
        self.live.face_on(server, m)
    }

    /// `user`'s face on the server shown, the initial on no color while
    /// they are gone.
    pub fn face(&self, user: UserId) -> Face {
        let server = self.live.server();
        match (server, self.member(user)) {
            (Some(s), Some(m)) => self.face_on(&s, &m),
            _ => Face::default(),
        }
    }

    /// Member `user` on `server`, while `server` still shows its room.
    pub fn member_on(&self, server: ServerKey, user: UserId) -> Option<Member> {
        self.live.servers.with(|all| {
            all.iter()
                .find(|s| s.key == server && Phase::of(Some(s)).shows_room())
                .and_then(|s| s.room.as_ref())
                .and_then(|r| r.members.iter().find(|m| m.id == user))
                .cloned()
        })
    }

    pub fn chat_server(&self) -> Option<Server> {
        let key = self.chat_server_key()?;
        self.live
            .servers
            .with(|all| all.iter().find(|s| s.key == key).cloned())
    }

    /// The conversation the chat page is open on: its server and this
    /// user's channel there.
    pub fn chat_place(&self) -> Option<Place> {
        Place::of(&self.chat_server()?)
    }

    pub fn chat(&self) -> Option<Chat> {
        let key = self.chat_server_key()?;
        self.live.chats.with(|c| c.get(&key).cloned())
    }

    /// The chat of the server home shows has a message newer than this
    /// user read.
    pub fn unread(&self) -> bool {
        self.live
            .server()
            .is_some_and(|s| self.live.chat_unread(&s))
    }

    /// The channel of `place`, while its server shows a room that has it.
    pub fn channel_of(&self, place: &Place) -> Option<ChannelId> {
        self.live.channel_of(place)
    }

    /// Whether `Core::join_card` would accept `card`, or why not.
    pub fn check_join(&self, shown: Option<&Server>, card: Card) -> Result<(), FieldProblem> {
        let global = self.live.global_name();
        self.live
            .servers
            .with(|all| check_join(all, shown, &global, card))
    }

    /// Joins through the core's card rule, and shows the channel tree of
    /// the server it joined; one named by its address alone shows once
    /// the core saved it (`Shell::added`).
    pub fn join_card(
        &self,
        shown: Option<&Server>,
        card: Card,
    ) -> Option<Result<Joined, FieldProblem>> {
        let global = untracked(|| self.live.global_name());
        let result = self
            .live
            .servers
            .with_untracked(|all| core(|c| c.join_card(all, shown, &global, card)))?;
        match result {
            Ok(Joined::Saved(key) | Joined::New(key)) => self.show_server(key),
            Ok(Joined::Address(asked)) => self.live.address.set(Some(asked)),
            Err(_) => {}
        }
        Some(result)
    }

    /// Why the server named by its address alone was not reached, until
    /// the user edits the address.
    pub fn address_line(&self) -> Option<Word> {
        self.live.address.get().and_then(|a| a.line_on(None))
    }

    /// The address field changed: why the last address was not reached
    /// no longer holds. One still on its way stays, so its answer lands.
    pub fn address_edited(&self) {
        self.live.clear_failed_address();
    }
}

/// The app's state, or `None` when a later build wrote the app's data.
pub fn start() -> Option<State> {
    platform::register_updater();
    let config = CONFIG.lock().unwrap().take().unwrap_or_else(|| Config {
        dir: data_dir().unwrap_or_default(),
        media: None,
        video: crate::platform::video(),
        check_updates: true,
    });
    let mut state = State::with_dir(config.dir.clone());
    state.corner = crate::corner::start(&config.dir);
    state.updater.start_silent_check(config.check_updates);
    // Opens no device until a server is online (at launch for saved servers,
    // or on join). iOS prompts on first recording; Android asks in
    // `ask_for_mic`.
    let media = config
        .media
        .unwrap_or_else(|| Box::new(Voice::new().expect("audio media initializes")));
    let video = config.video.unwrap_or_else(|| Arc::new(()));
    howl_ui::theme::start_pick(&config.dir);
    howl_ui::language::start_pick(&config.dir);
    match live::start(state, &config.dir, media, video) {
        Ok(()) => state.guide.started(&config.dir),
        Err(live::NotStarted::NewerData) => return None,
        Err(live::NotStarted::Io(e)) => panic!("the app's data directory is writable: {e}"),
    }
    effect(move || settle(state));
    follow_my_channel(state);
    open_asked_chat(state);
    ask_for_mic(state);
    Some(state)
}

/// The app is in front, with the system's nothing over it: a feed of
/// `Live::shows` runs only for a view of the app seen so.
pub fn seen() -> bool {
    lifecycle() == Lifecycle::Active
}

/// The chat page asked for opens once this user is in its room page's
/// channel; a route away from that room page drops the ask.
fn open_asked_chat(state: State) {
    effect(move || {
        let Some(asked) = state.chat_asked.get() else {
            return;
        };
        let there = matches!(state.route.get(), Route::Room(page, None) if page == asked);
        if there && !state.in_open_channel() {
            return;
        }
        untracked(|| {
            state.chat_asked.set(None);
            if there {
                state.open_chat();
            }
        });
    });
}

/// The room page follows this user to `scene::destination`: the channel
/// a move of theirs goes to, or else the one someone moved them to. The
/// core keeps a tap's move over an admin's while it is on its way.
fn follow_my_channel(state: State) {
    let last = Cell::new(None::<ChannelId>);
    effect(move || {
        let mine = state.live.room().and_then(|r| scene::destination(&r));
        if mine == last.replace(mine) {
            return;
        }
        if let Some(channel) = mine {
            state.reroute(|r| match r {
                Route::Room(room, over) => Route::Room(RoomPage { channel, ..room }, over),
                root => root,
            });
        }
    });
}

/// Asks for the microphone each time a call wants it: a join, or a saved
/// server's reconnect at launch. The system asks only from the front: a
/// call that began in the back, or an ask that got no answer, asks once
/// the app is in front again.
fn ask_for_mic(state: State) {
    // The call asked for, and the answer: `None` while the prompt shows,
    // which leaves the app out of front without ending the ask.
    let asked = Rc::new(Cell::new(None::<(ServerKey, Option<MicAnswer>)>));
    effect(move || {
        let Some(call) = state.live.call().map(|s| s.key) else {
            asked.set(None);
            return;
        };
        if lifecycle() != Lifecycle::Active {
            if asked.get() == Some((call, Some(MicAnswer::Unasked))) {
                asked.set(None);
            }
            return;
        }
        if asked.get().is_some_and(|(k, _)| k == call) {
            return;
        }
        asked.set(Some((call, None)));
        let asked = asked.clone();
        let answer = crate::platform::ask_mic();
        outlive(async move {
            let answer = answer.await;
            if asked.get() == Some((call, None)) {
                asked.set(Some((call, Some(answer))));
            }
        });
    });
}

/// Drops what the phone decided about a server, room or person that is
/// gone: the room page of a server no longer shown or a room this user
/// left; a room page of a channel the server no longer has, which the
/// user's own channel takes over; a
/// person's volume after they or their server left, the server's
/// settings once its server went off past a drop's grace or out of view
/// or this user is no admin there, the share's volume and page once the
/// watch goes, any open sheet when no servers remain, and a
/// notification's watch once its share ended; it starts that watch once
/// it can.
fn settle(state: State) {
    let empty = state.live.servers.with(Vec::is_empty);
    let shown = state.live.server();
    let kept = state.live.kept_open();
    let watching = state.watch_shown().is_some();
    let in_view = state.live.watch().is_some();
    let sharing = state.live.sharing().is_some();
    let in_room = shown
        .as_ref()
        .is_some_and(|s| Phase::of(Some(s)).shows_room())
        && state.live.me().is_some();
    let opened = state.opened.with(Option::is_some);
    let asked = state.watch_asked.get();
    let route = state.route.get();
    let room_of = route.room().map(|p| p.server);
    let mine = state.live.room().and_then(|r| scene::destination(&r));
    untracked(|| {
        let elsewhere = room_of.is_some_and(|k| shown.as_ref().is_none_or(|s| s.key != k));
        if room_of.is_some() && (!in_room || elsewhere) {
            state.close_room();
        }
        // An admin may delete a channel as the user taps it: the server
        // then refuses the move, and this user stays where they are.
        let channels = shown
            .as_ref()
            .and_then(|s| s.room.as_ref())
            .map(|r| &r.channels);
        let gone = |c: ChannelId| channels.is_some_and(|all| all.iter().all(|x| x.id != c));
        if let (Route::Room(page, over), Some(mine)) = (state.route.get(), mine)
            && in_room
            && !elsewhere
            && gone(page.channel)
        {
            state.reroute(|_| {
                Route::Room(
                    RoomPage {
                        channel: mine,
                        ..page
                    },
                    over,
                )
            });
        }
        if !in_view {
            state.back_from(Page::Watch);
        }
        if !sharing {
            state.back_from(Page::Preview);
        }
        if let Some((server, share)) = asked {
            let decodes = state.live.decodes.get();
            let pending =
                (state.live.servers).with(|all| share::pending(all, server, share, decodes));
            match pending {
                share::Pending::Watch(m) if shown.as_ref().is_some_and(|s| s.key == server) => {
                    state.watch_asked.set(None);
                    state.watch_share(&m);
                }
                share::Pending::Watch(_) | share::Pending::Wait => {}
                share::Pending::Forget => state.watch_asked.set(None),
            }
        }
        let stale = match state.sheet.get() {
            None => false,
            Some(_) if empty => true,
            Some(Sheet::Volume(server, user)) => {
                shown.as_ref().is_none_or(|s| s.key != server)
                    || state.member_on(server, user).is_none()
            }
            Some(Sheet::ServerSettings(server)) => {
                shown.as_ref().is_none_or(|s| s.key != server) || !kept.server_settings
            }
            // A member made an admin finds the list in the settings.
            Some(Sheet::Members(server)) => {
                shown.as_ref().is_none_or(|s| s.key != server) || !kept.members
            }
            Some(Sheet::Invites(server)) => {
                shown.as_ref().is_none_or(|s| s.key != server) || !kept.invites
            }
            Some(Sheet::ShareVolume) => !watching,
            Some(Sheet::Join) => false,
        };
        if stale {
            state.sheet.set(None);
        }
        // Without a server, the first-launch screen takes the link.
        if opened && !empty {
            state.sheet.set(Some(Sheet::Join));
        }
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use howl_ui::core::{Channel, ChannelId, Status, Update, VoiceQuality};
    use howl_ui::fixture::{member, room, server};
    use nsh_engine::{EngineConfig, Root};
    use nsh_testing::Headless;

    use super::*;

    pub(crate) fn mk_server(key: u8, peer_id: u8, status: Status) -> Server {
        let on = matches!(status, Status::Online);
        let mut s = server(
            ServerKey([key; 32]),
            status,
            on.then(|| {
                let mut r = room(vec![member(1, 1), member(peer_id, 1)]);
                r.channels.truncate(1);
                r
            }),
        );
        s.label = format!("S{key}");
        s
    }

    /// Runs `body` where signals and effects work, and fails with its
    /// panic.
    fn in_app(body: impl FnOnce() + Send + 'static) {
        type Body = Box<dyn FnOnce() + Send>;
        type Done = std::sync::mpsc::Sender<Result<(), String>>;
        static RUN: Mutex<Option<(Body, Done)>> = Mutex::new(None);
        static ONE: Mutex<()> = Mutex::new(());

        #[component]
        fn Harness() -> impl IntoElement {
            if let Some((body, tx)) = RUN.lock().unwrap().take() {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
                let _ = tx.send(result.map_err(|e| {
                    e.downcast_ref::<&str>()
                        .map(|s| (*s).to_owned())
                        .or_else(|| e.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "panic".to_owned())
                }));
            }
            nsh_core::element::desktop::window()
                .id("main")
                .content(|| text("ok").test_id("done"))
        }

        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let (tx, rx) = std::sync::mpsc::channel();
        *RUN.lock().unwrap() = Some((Box::new(body), tx));
        let mut app = Headless::start(EngineConfig::new(Root::of::<Harness>())).unwrap();
        let _ = app.wait(Duration::from_millis(50));
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {}
            Ok(Err(msg)) => panic!("state assertion failed: {msg}"),
            Err(e) => panic!("harness never ran: {e}"),
        }
    }

    #[test]
    fn removing_a_server_cleans_volume_chat_and_empty_settings() {
        in_app(|| {
            let state = State::new();
            let apply = |update| state.live.apply(state, update);
            let a = mk_server(1, 2, Status::Online);
            let b = mk_server(2, 2, Status::Online);
            let peer = UserId([2; 32]);
            apply(Update::Servers(vec![a.clone(), b.clone()]));

            // A's volume (the same peer is also on B) and A's chat are
            // open; then A goes.
            state.live.picked.set(Some(a.key));
            state.sheet.set(Some(Sheet::Volume(a.key, peer)));
            state.route.set(Route::Room(
                RoomPage {
                    server: a.key,
                    channel: ChannelId(1),
                },
                Some(Over::Chat),
            ));
            settle(state);
            assert_eq!(
                state.sheet.get_untracked(),
                Some(Sheet::Volume(a.key, peer))
            );
            assert_eq!(untracked(|| state.chat_server_key()), Some(a.key));

            apply(Update::Servers(vec![b.clone()]));
            settle(state);
            assert_eq!(
                state.sheet.get_untracked(),
                None,
                "volume closes when its source server is removed even if peer is on B"
            );
            assert_eq!(
                untracked(|| state.chat_server_key()),
                None,
                "chat closes when its source server is removed even while B is online"
            );

            // Emptying the server list closes the sheet so adding a server
            // later does not reopen it.
            state.sheet.set(Some(Sheet::Join));
            settle(state);
            assert_eq!(state.sheet.get_untracked(), Some(Sheet::Join));
            apply(Update::Servers(vec![]));
            settle(state);
            assert_eq!(
                state.sheet.get_untracked(),
                None,
                "emptying the server list closes the sheet"
            );
            apply(Update::Servers(vec![b]));
            settle(state);
            assert_eq!(state.sheet.get_untracked(), None);
        });
    }

    fn on(server: &Server, channel: u32) -> RoomPage {
        RoomPage {
            server: server.key,
            channel: ChannelId(channel),
        }
    }

    /// A room page, however it goes, takes its audio panel along: the
    /// next one opens with the panel down.
    #[test]
    fn a_room_page_that_goes_takes_its_panel() {
        in_app(|| {
            let state = State::new();
            let a = mk_server(1, 2, Status::Online);
            state.live.apply(state, Update::Servers(vec![a.clone()]));
            for leave in [
                (|s: &State| s.back_from(Page::Room)) as fn(&State),
                |s| s.close_room(),
                |s| s.show_side(Side::Me(None)),
            ] {
                state.route.set(Route::Room(on(&a, 1), None));
                state.panel.set(Panel::Open);
                leave(&state);
                let room = state.route.get_untracked().room();
                if room.is_none() {
                    assert_eq!(state.panel.get_untracked(), Panel::Down);
                } else {
                    assert_eq!(state.panel.get_untracked(), Panel::Open, "still there");
                }
            }
        });
    }

    /// A setting's page opens over 我 alone. Back shows 我 again, the
    /// dock's 我 goes back to 我 itself, and the room page under it may go
    /// while it stays.
    #[test]
    fn a_setting_s_page_stands_over_me() {
        let room = on(&mk_server(1, 2, Status::Online), 1);
        let me = |s| Some(Side::Me(s));
        let voice = Route::Root(me(None)).with_setting(Setting::Voice);
        assert_eq!(voice, Route::Root(me(Some(Setting::Voice))));
        assert_eq!(voice.pages(), [Page::Me, Page::Setting(Setting::Voice)]);
        assert_eq!(
            voice.back_from(Page::Setting(Setting::Voice)),
            Route::Root(me(None))
        );
        assert_eq!(voice.back_from(Page::Me), voice, "not on top");
        assert_eq!(voice.with_side(Side::Me(None)), Route::Root(me(None)));

        let over_room = Route::Room(room, me(None).map(Over::Side)).with_setting(Setting::Look);
        let look = me(Some(Setting::Look)).map(Over::Side);
        assert_eq!(over_room, Route::Room(room, look));
        assert_eq!(
            over_room.without_room(),
            Route::Root(me(Some(Setting::Look)))
        );

        for elsewhere in [
            Route::Root(None),
            Route::Root(Some(Side::Inbox)),
            Route::Room(room, Some(Over::Chat)),
        ] {
            assert_eq!(elsewhere.with_setting(Setting::Voice), elsewhere);
        }
    }

    fn with_channel(mut a: Server, id: u32, name: &str) -> Server {
        a.room.as_mut().unwrap().channels.push(Channel {
            id: ChannelId(id),
            name: name.into(),
            icon: None,
            quality: VoiceQuality::Standard,
            unread: false,
        });
        a
    }

    /// The room page goes by the channel a move goes to, which holds while
    /// an admin's move comes first; its chat and field wait until the
    /// server holds this user in its channel.
    #[test]
    fn the_room_page_goes_by_the_move_on_its_way_and_its_chat_waits_for_it() {
        in_app(|| {
            let state = State::new();
            let a = with_channel(mk_server(1, 2, Status::Online), 2, "游戏开黑");
            let a = with_channel(a, 3, "会议室");
            state.live.apply(state, Update::Servers(vec![a.clone()]));
            state.live.picked.set(Some(a.key));
            let followed = || state.live.room().and_then(|r| scene::destination(&r));
            state.route.set(Route::Room(on(&a, 1), None));
            assert!(state.in_open_channel());

            let mut going = a.clone();
            going.room.as_mut().unwrap().going = Some(ChannelId(2));
            state
                .live
                .apply(state, Update::Servers(vec![going.clone()]));
            state.route.set(Route::Room(on(&a, 2), None));
            assert_eq!(followed(), Some(ChannelId(2)));
            assert!(
                !state.in_open_channel(),
                "the server holds the user in 大厅"
            );

            // An admin moves the user to 会议室 while the move to 游戏开黑
            // is on its way: the core keeps the user's choice.
            let me = UserId([1; 32]);
            let set_mine = |s: &mut Server, c: u32| {
                let room = s.room.as_mut().unwrap();
                room.members
                    .iter_mut()
                    .find(|m| m.id == me)
                    .unwrap()
                    .channel = ChannelId(c);
            };
            set_mine(&mut going, 3);
            state
                .live
                .apply(state, Update::Servers(vec![going.clone()]));
            assert_eq!(followed(), Some(ChannelId(2)));
            assert!(!state.in_open_channel());

            let mut landed = going;
            landed.room.as_mut().unwrap().going = None;
            set_mine(&mut landed, 2);
            state.live.apply(state, Update::Servers(vec![landed]));
            assert_eq!(followed(), Some(ChannelId(2)));
            assert!(state.in_open_channel());
        });
    }

    /// A room page of a channel an admin deleted: this user's own channel
    /// takes the page over.
    #[test]
    fn a_deleted_channel_s_page_turns_to_this_users_channel() {
        in_app(|| {
            let state = State::new();
            let mut a = with_channel(mk_server(1, 2, Status::Online), 2, "游戏开黑");
            state.live.apply(state, Update::Servers(vec![a.clone()]));
            state.live.picked.set(Some(a.key));
            // The tap on 游戏开黑 has not landed.
            state.route.set(Route::Room(on(&a, 2), Some(Over::Chat)));
            settle(state);
            assert_eq!(state.route.get_untracked().room(), Some(on(&a, 2)));

            a.room
                .as_mut()
                .unwrap()
                .channels
                .retain(|c| c.id == ChannelId(1));
            state.live.apply(state, Update::Servers(vec![a.clone()]));
            settle(state);
            assert_eq!(
                state.route.get_untracked(),
                Route::Room(on(&a, 1), Some(Over::Chat)),
                "the page shows this user's channel"
            );
        });
    }

    #[test]
    fn opens_sets_chat_asked_only_for_chat_target() {
        in_app(|| {
            let state = State::new();
            let a = with_channel(mk_server(1, 2, Status::Online), 2, "游戏开黑");
            state.live.apply(state, Update::Servers(vec![a.clone()]));
            let place = Place {
                server: a.key,
                channel: ChannelId(2),
            };
            state.opens(&place, NoteTarget::Channel);
            assert_eq!(state.route.get_untracked(), Route::Room(on(&a, 2), None));
            assert_eq!(state.chat_asked.get_untracked(), None);

            state.opens(&place, NoteTarget::Chat);
            assert_eq!(state.chat_asked.get_untracked(), Some(on(&a, 2)));
        });
    }
}
