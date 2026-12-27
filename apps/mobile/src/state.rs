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
use howl_ui::live::{self, Kept, Live, NoCore, Shell, core};
use howl_ui::media::Voice;
use howl_ui::onboarding::Guide;
use howl_ui::scene::{self, Mark, Phase};
use howl_ui::share::{self, Watch};
use howl_ui::stickers::Tab;
use howl_ui::task::outlive;
use howl_ui::theme::{DURATION_NOTICE, PHONE};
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

/// A person as their row and their card show them.
#[derive(Clone, PartialEq)]
pub struct Person {
    pub member: Member,
    pub mark: Mark,
    pub face: Face,
    /// This user.
    pub me: bool,
}

/// What a sheet shows; one at a time, as the platforms present them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sheet {
    Join,
    Volume(ServerKey, UserId),
    /// A bot's card, on the server shown.
    Bot(ServerKey, UserId),
    ServerSettings(ServerKey),
    /// The members online, for a member who is no admin.
    Members(ServerKey),
    /// The invite links still open that this user sees.
    Invites(ServerKey),
    /// Over the watch page, which takes it along as it goes.
    ShareVolume,
    /// 网络: the link of the server whose room page opened it.
    Network(ServerKey),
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

/// The pages the dock opens, with the page one of them opened over it, if
/// one is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Inbox,
    /// 我, with 个人资料 over it while `profile`.
    Me {
        profile: bool,
    },
    Settings(Option<Setting>),
}

impl Side {
    /// The pages it stands for, bottom to top.
    fn pages(self) -> impl Iterator<Item = Page> {
        let over = match self {
            Side::Inbox => None,
            Side::Me { profile } => profile.then_some(Page::Profile),
            Side::Settings(setting) => setting.map(Page::Setting),
        };
        std::iter::once(self.into()).chain(over)
    }

    /// What stays once `page`, one of its pages, went back: the page under
    /// the one that went, or nothing.
    fn back_from(self, page: Page) -> Option<Side> {
        match page {
            Page::Profile => Some(Side::Me { profile: false }),
            Page::Setting(_) => Some(Side::Settings(None)),
            _ => None,
        }
    }
}

/// A page that 设置 opens, a row each on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    Voice,
    Notifications,
    Look,
    Language,
    Update,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WatchView {
    /// With chat open, an upright share temporarily returns to the page to keep the draft in view.
    fullscreen: bool,
    /// Portrait pages always show chat below the picture, independent of this choice.
    beside: bool,
}

pub fn wide() -> bool {
    window().width.0 > window().height.0
}

/// A watch this user pressed 观看 for, until the core says it is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WatchAsked {
    server: ServerKey,
    share: ShareId,
    /// The core heard of it. One from a notification waits until this
    /// user is in the share's channel.
    sent: bool,
}

/// What stands over a room page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Over {
    Chat,
    Watch(WatchView),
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
    Profile,
    Settings,
    Setting(Setting),
}

impl From<Side> for Page {
    fn from(side: Side) -> Page {
        match side {
            Side::Inbox => Page::Inbox,
            Side::Me { .. } => Page::Me,
            Side::Settings(_) => Page::Settings,
        }
    }
}

/// The one stack of pages over the root: the root alone or with one of the
/// dock's pages over it, or a room page with at most one page over it;
/// 个人资料 may stand over 我, and a setting's page over 设置. A chat or a
/// watch stands only over its room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Root(Option<Side>),
    Room(Place, Option<Over>),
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
                    Some(Over::Watch(_)) => pages.push(Page::Watch),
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

    /// The page on top shows the chat of the room page's channel: the chat
    /// page, or the watch page with its chat.
    pub fn shows_chat(self) -> bool {
        match self {
            Route::Room(_, Some(Over::Chat)) => true,
            Route::Room(_, Some(Over::Watch(view))) => view.beside || (!view.fullscreen && !wide()),
            _ => false,
        }
    }

    fn has_settings(self) -> bool {
        self.pages().contains(&Page::Settings)
    }

    pub fn room(self) -> Option<Place> {
        match self {
            Route::Room(room, _) => Some(room),
            Route::Root(_) => None,
        }
    }

    /// The route once `page` went back; without it, as it is. A page the
    /// app pushed while a pop ran stands over the popped one here but not
    /// on the screen: iOS reports the popped pages after the pop, bottom
    /// to top, so the report can name a page that is not on top. So a page
    /// that went takes along the pages that stand only on it, in any
    /// report order, and a page of the dock's over a room page stays on
    /// the root.
    pub fn back_from(self, page: Page) -> Route {
        if !self.pages().contains(&page) {
            return self;
        }
        match self {
            Route::Room(..) if page == Page::Room => self.without_room(),
            Route::Room(room, Some(Over::Side(side))) => {
                Route::Room(room, side.back_from(page).map(Over::Side))
            }
            Route::Room(room, _) => Route::Room(room, None),
            Route::Root(side) => Route::Root(side.and_then(|s| s.back_from(page))),
        }
    }

    /// `side` with the page over it, while its own page is on top; else as
    /// it is.
    pub fn deeper(self, side: Side) -> Route {
        if self.top() == side.into() {
            self.with_side(side)
        } else {
            self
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

    /// The watch page showing `view`; without the page, as it is.
    pub fn watching(self, view: WatchView) -> Route {
        match self {
            Route::Room(room, Some(Over::Watch(_))) => Route::Room(room, Some(Over::Watch(view))),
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

    /// The route without its room page: a page of the dock's over it stays.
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
    chat_asked: Signal<Option<Place>>,
    pub panel: Signal<Panel>,
    /// The conversation whose sticker picker stands in place of the
    /// keyboard, under the composer of its chat.
    pub stickers: Signal<Option<Place>>,
    /// The tab it shows, kept while the app runs.
    pub sticker_tab: Signal<Tab>,
    /// The floating window's corner, kept across launches.
    pub corner: Signal<Corner>,
    /// The watch asked for keeps its page until the core has it.
    watch_asked: Signal<Option<WatchAsked>>,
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

    /// The page on top shows it, with no sheet over it, and it is the chat
    /// of the room page's channel. The notes and the read marks go by it,
    /// so a chat counts as seen only while the phone shows it.
    fn chat_shown(self) -> Option<ServerKey> {
        let covered = self.sheet.get().is_some() || !self.route.get().shows_chat();
        self.chat_server_key()
            .filter(|_| !covered && self.chat_open())
    }

    fn hand_off(self, path: PathBuf) -> impl Future<Output = bool> + 'static {
        platform::hand_off(path)
    }

    fn keep_file(self, path: PathBuf) -> impl Future<Output = Kept> + 'static {
        platform::keep_file(path)
    }
}

impl State {
    #[cfg(test)]
    pub(crate) fn new() -> State {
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
            stickers: signal(None),
            sticker_tab: signal(Tab::default()),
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
    pub fn room_page(&self) -> Option<Place> {
        self.route.get().room()
    }

    /// The channel of the room page.
    pub fn channel_open(&self) -> Option<ChannelId> {
        self.room_page().map(|r| r.channel)
    }

    /// The server of the room page, whose chat its pages show.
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
                if now.has_settings() && !next.has_settings() {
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

    /// Shows a page of the dock's, as the dock opens it.
    pub fn show_side(&self, side: Side) {
        batch(|| {
            self.sheet.set(None);
            self.reroute(|r| r.with_side(side));
        });
    }

    /// Opens 个人资料 over 我.
    pub fn open_profile(&self) {
        self.reroute(|r| r.deeper(Side::Me { profile: true }));
    }

    /// Opens `setting`'s page over 设置.
    pub fn open_setting(&self, setting: Setting) {
        self.reroute(|r| r.deeper(Side::Settings(Some(setting))));
    }

    /// Opens the card of the bot `id` on `server`, the server shown.
    pub fn open_bot(&self, server: ServerKey, id: UserId) {
        self.sheet.set(Some(Sheet::Bot(server, id)));
    }

    /// A command on the card of `bot` on `server`, the server shown: the
    /// chat this user writes to there shows, on the page that shows it
    /// now or else over its room page, with `/name ` in its field and the
    /// caret after it. Nothing is sent.
    pub fn fill_command(&self, server: ServerKey, bot: UserId, name: &str) {
        let shown = untracked(|| self.live.server()).filter(|s| s.key == server);
        let Some(place) = shown.as_ref().and_then(Place::of) else {
            return;
        };
        self.live.fill_command(place, bot, name);
        batch(|| {
            self.sheet.set(None);
            self.reroute(|r| match r {
                Route::Room(shown, _) if shown == place && r.shows_chat() => r,
                _ => Route::Room(place, Some(Over::Chat)),
            });
        });
    }

    /// Opens the chat page over the room page.
    pub fn open_chat(&self) {
        self.reroute(|r| r.over_room(Over::Chat));
    }

    /// The watch on the server in view: the one asked for last, from the
    /// press on 观看 on.
    pub fn watch(&self) -> Option<Watch> {
        let room = self.live.room()?;
        let server = self.live.server().map(|s| s.key);
        (self.watch_asked.get())
            .filter(|a| Some(a.server) == server)
            .and_then(|a| share::watch_asked(&room, a.share))
            .or_else(|| share::watch(&room))
    }

    /// The watch in view gets its own page over the room page.
    pub fn open_watch(&self) {
        self.reroute(|r| r.over_room(Over::Watch(WatchView::default())));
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

    /// 观看: watches `m`'s share on the server in view, on its own page
    /// over the room page at once. One watch at a time, so it ends the one
    /// before.
    pub fn watch_share(&self, m: &Member) {
        if let (Some(server), Some(share)) = (untracked(|| self.live.server()), m.sharing) {
            batch(|| {
                self.ask_watch(Some((server.key, share.id)));
                self.open_watch();
            });
        }
    }

    /// Watches the share of a server, once this user is in its channel
    /// there, in place of any other asked for; `None` asks for none.
    pub fn ask_watch(&self, watch: Option<(ServerKey, ShareId)>) {
        self.watch_asked
            .set(watch.map(|(server, share)| WatchAsked {
                server,
                share,
                sent: false,
            }));
    }

    /// How the watch page shows the watch, while it is in the stack.
    fn watch_view(&self) -> Option<WatchView> {
        match self.route.get() {
            Route::Room(_, Some(Over::Watch(view))) => Some(view),
            _ => None,
        }
    }

    /// The watch page is in the stack.
    pub fn watch_shown(&self) -> bool {
        self.watch_view().is_some()
    }

    /// How the watch page lies while it fills the screen, as its picture
    /// does; `None` out of fullscreen.
    pub fn fullscreen(&self) -> Option<Orientation> {
        let view = self.watch_view().filter(|view| view.fullscreen)?;
        match self.watch().is_some_and(|w| w.upright()) {
            true if view.beside => None,
            true => Some(Orientation::Portrait),
            false => Some(Orientation::Landscape),
        }
    }

    /// Turns the watch page into fullscreen, its chat closed, or back,
    /// where a chat beside the picture stays open.
    pub fn set_fullscreen(&self, on: bool) {
        let beside = !on && untracked(|| wide() && self.side_chat());
        self.reroute(|r| {
            r.watching(WatchView {
                fullscreen: on,
                beside,
            })
        });
    }

    pub fn side_chat(&self) -> bool {
        self.watch_view().is_some_and(|view| view.beside)
    }

    pub fn set_side_chat(&self, beside: bool) {
        let Some(view) = untracked(|| self.watch_view()) else {
            return;
        };
        let view = match untracked(|| self.fullscreen()) {
            // A tablet may stay wide as the page comes back.
            Some(Orientation::Portrait) if beside => WatchView {
                fullscreen: false,
                beside: untracked(wide),
            },
            Some(_) => WatchView { beside, ..view },
            // A share that turned upright left fullscreen for its chat:
            // closing the chat must not fill the screen again.
            None => WatchView {
                fullscreen: view.fullscreen && beside,
                beside,
            },
        };
        self.reroute(|r| r.watching(view));
    }

    /// Opens the room page for `place` (falling back to this user's current
    /// channel when `place.channel` no longer exists), and asks for its chat
    /// page when `target == NoteTarget::Chat`; else a watch asked for there
    /// has its page over it.
    pub fn open_note_page(self, place: &Place, target: NoteTarget) {
        let mine = self.live.servers.with_untracked(|all| {
            let room = all.iter().find(|s| s.key == place.server)?.room.as_ref()?;
            scene::destination(room)
        });
        let channel = self.channel_of(place).or(mine);
        let page = channel.map(|channel| Place {
            server: place.server,
            channel,
        });
        let watch = (self.watch_asked.get_untracked())
            .filter(|a| a.server == place.server && target != NoteTarget::Chat)
            .map(|_| Over::Watch(WatchView::default()));
        batch(|| {
            self.sheet.set(None);
            self.reroute(|_| page.map_or(Route::Root(None), |p| Route::Room(p, watch)));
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

    /// Whether the root shows all there is of the call: its server is in
    /// view and no channel of it is known yet, so [`Self::open_call`] has
    /// nowhere to go.
    pub fn call_here(&self) -> bool {
        self.live.call().is_some_and(|call| {
            call.room.as_ref().and_then(scene::destination).is_none()
                && self.live.server().is_some_and(|s| s.key == call.key)
        })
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

    /// The chat of the room page's channel shows: the core shows that
    /// channel's chat, and a message written there goes there
    /// (`scene::can_post`). A server before wire revision 3 takes one only
    /// once this user's move there lands.
    pub fn chat_open(&self) -> bool {
        let (Some(open), Some(room)) = (self.channel_open(), self.live.room()) else {
            return false;
        };
        scene::viewed(&room) == Some(open) && scene::can_post(&room, open)
    }

    /// Takes the room page and the pages over it away; a page of the
    /// dock's over it stays.
    pub fn close_room(&self) {
        self.reroute(Route::without_room);
    }

    /// Opens `channel`'s page alone: this user goes into its voice, from
    /// out of voice too, and the call comes along. Every tap counts, even
    /// one back to the channel this user is leaving before the move
    /// echoed. While no move can go, only this user's own channel opens,
    /// as the room last seen.
    pub fn open_channel(&self, channel: ChannelId) {
        let Some(server) = untracked(|| self.live.server()) else {
            return;
        };
        let here = server.room.as_ref().and_then(scene::destination);
        if let Some(linked) = untracked(|| self.live.linked(server.clone())) {
            core(|c| c.join(&linked, channel));
        } else if here != Some(channel) {
            return;
        }
        self.show_room(server.key, channel);
    }

    /// 查看消息 on a channel: its chat opens over its page, and this user
    /// stays where they are, in voice or out of it. Their messages go to
    /// that chat while its page shows.
    pub fn view_messages(&self, channel: ChannelId) {
        let Some(server) = untracked(|| self.live.server()) else {
            return;
        };
        core(|c| c.view_chat(server.key, Some(channel)));
        let page = Place {
            server: server.key,
            channel,
        };
        self.reroute(|_| Route::Room(page, Some(Over::Chat)));
    }

    /// Opens the page of `channel` on `server`, where a move asked for
    /// goes: the core then names it as `Room::going` until it lands.
    pub fn show_room(&self, server: ServerKey, channel: ChannelId) {
        self.reroute(|_| Route::Room(Place { server, channel }, None));
    }

    /// 断开连接, or 离开 on a server that knows no voice apart from being
    /// online: the link to `server` ends with its call, and the channel
    /// tree shows again, where the server says 已离开.
    pub fn disconnect(&self, server: ServerKey) {
        core(|c| c.leave(server));
        self.room_left(server);
    }

    /// The link to `server` ended at this user's press: its room page goes
    /// at once, before the core says the server is off.
    pub fn room_left(&self, server: ServerKey) {
        if untracked(|| self.room_page()).is_some_and(|p| p.server == server) {
            self.close_room();
        }
    }

    /// 加入语音 on the room page: back into the voice of its server, in its
    /// channel, with the call.
    pub fn join_voice(&self) {
        let linked = untracked(|| self.live.linked(self.chat_server()?));
        if let Some(server) = linked {
            core(|c| c.join_voice(&server));
        }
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

    /// `user` on the server shown. Each read of the server copies it, and a
    /// row has many properties, so they ask it once for each change.
    pub fn person(self, user: UserId) -> Memo<Option<Person>> {
        computed(move || {
            let server = self.live.server()?;
            let room = (server.room.as_ref()).filter(|_| Phase::of(Some(&server)).shows_room())?;
            let member = room.members.iter().find(|m| m.id == user)?;
            Some(Person {
                mark: self.live.mark(&server, member),
                face: self.face_on(&server, member),
                me: room.me == user,
                member: member.clone(),
            })
        })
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

    /// The conversation the room page's chat is open on: its server and
    /// the channel there.
    pub fn chat_place(&self) -> Option<Place> {
        Place::of(&self.chat_server()?)
    }

    /// How much higher the composer is while its draft is a reply: what
    /// floats over it stands on the bar.
    pub fn reply_height(&self) -> f32 {
        let at = self.chat_place();
        match at.is_some_and(|at| self.live.drafts.with(|d| d.reply(&at).is_some())) {
            true => PHONE.reply_bar,
            false => 0.0,
        }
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

    /// The chat of the room page's channel holds what this user has not
    /// seen. While the core shows another channel's chat, the news would
    /// be that channel's.
    pub fn chat_news(&self) -> bool {
        self.chat_open() && self.unread()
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

    /// The address field changed: the last address, and why it was not
    /// reached, no longer hold. The user cannot type while it is dialed; a
    /// link opened then takes its place. 重新信任 on its way stays.
    pub fn address_edited(&self) {
        self.live.clear_failed_address();
        let address = self.live.address;
        if address.get().is_some_and(|a| a.waits_on(None)) {
            address.set(None);
        }
    }
}

pub fn start() -> Result<State, NoCore> {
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
    // Opens no device until a call or the level meter needs one. iOS
    // prompts on first recording; Android asks in `ask_for_mic`.
    let media = config
        .media
        .unwrap_or_else(|| Box::new(Voice::new().expect("audio media initializes")));
    let video = config.video.unwrap_or_else(|| Arc::new(()));
    howl_ui::theme::start_pick(&config.dir);
    howl_ui::language::start_pick(&config.dir);
    live::start(state, &config.dir, media, video)?;
    state.guide.started(&config.dir);
    // A turn ends the landscape choice. Fullscreen follows the sharer independently of the window.
    effect(move || {
        if state
            .watch_view()
            .is_some_and(|v| !v.fullscreen && v.beside)
            && !wide()
        {
            state.set_side_chat(false);
        }
    });
    effect(move || settle(state));
    follow_my_channel(state);
    end_peek(state);
    open_asked_chat(state);
    ask_for_mic(state);
    Ok(state)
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
        if there && !state.chat_open() {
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

/// The room page follows the channel whose chat shows, `scene::viewed`:
/// the one a move of this user's goes to, or else the one someone moved
/// them to, unless they chose another chat to read. The core keeps a
/// tap's move over an admin's while it is on its way.
fn follow_my_channel(state: State) {
    let last = Cell::new(None::<(ServerKey, Option<ChannelId>)>);
    effect(move || {
        let mine = (state.live.server()).map(|s| (s.key, s.room.as_ref().and_then(scene::viewed)));
        let before = last.replace(mine);
        // Another server came into view: what showed it chose its page,
        // and its channels are not those of the last one.
        if mine == before || mine.map(|m| m.0) != before.map(|b| b.0) {
            return;
        }
        if let Some((_, Some(channel))) = mine {
            state.reroute(|r| match r {
                Route::Room(room, over) => Route::Room(Place { channel, ..room }, over),
                root => root,
            });
        }
    });
}

/// In voice, a chat read with 查看消息 lasts while its page shows, or is
/// asked for again: then the chat, and the room page with it, follow this
/// user's own channel again. Out of voice the chat read is what the room
/// page shows, and stays.
fn end_peek(state: State) {
    effect(move || {
        let chat = state.route.get().pages().contains(&Page::Chat);
        let asked = state.chat_asked.get();
        let Some(server) = state.live.server() else {
            return;
        };
        let read = (server.room.as_ref())
            .filter(|r| scene::in_voice(r))
            .and_then(|r| r.viewing);
        let Some(channel) = read else {
            return;
        };
        let page = Place {
            server: server.key,
            channel,
        };
        if !chat && asked != Some(page) {
            untracked(|| core(|c| c.view_chat(server.key, None)));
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
/// watch goes, any open sheet when no servers remain, and a watch asked
/// for once its share ended; it starts that watch once it can.
fn settle(state: State) {
    let empty = state.live.servers.with(Vec::is_empty);
    let shown = state.live.server();
    let kept = state.live.kept_open();
    // A bot out of the room leaves its card when it leaves the list alone.
    state.live.extensions.with(|_| ());
    let watched = state.live.room().and_then(|r| r.watch).map(|w| w.share);
    let sharing = state.live.sharing().is_some();
    let in_room = shown
        .as_ref()
        .is_some_and(|s| Phase::of(Some(s)).shows_room())
        && state.live.me().is_some();
    let opened = state.opened.with(Option::is_some);
    let asked = state.watch_asked.get();
    let route = state.route.get();
    let room_of = route.room().map(|p| p.server);
    let mine = state.live.room().and_then(|r| scene::viewed(&r));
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
                    Place {
                        channel: mine,
                        ..page
                    },
                    over,
                )
            });
        }
        if !sharing {
            state.back_from(Page::Preview);
        }
        if let Some(ask) = asked {
            let here = shown.as_ref().is_some_and(|s| s.key == ask.server);
            let decodes = state.live.decodes.get();
            let pending = (state.live.servers)
                .with(|all| share::pending(all, ask.server, ask.share, decodes));
            match pending {
                _ if here && watched == Some(ask.share) => state.watch_asked.set(None),
                share::Pending::Watch(_) if here && !ask.sent => {
                    state
                        .watch_asked
                        .set(Some(WatchAsked { sent: true, ..ask }));
                    core(|c| c.watch(ask.server, ask.share));
                }
                share::Pending::Watch(_) | share::Pending::Wait => {}
                share::Pending::Forget => state.watch_asked.set(None),
            }
        }
        if watched.is_none() && state.watch_asked.get().is_none() {
            state.back_from(Page::Watch);
        }
        let watching = state.watch_shown();
        let stale = match state.sheet.get() {
            None => false,
            Some(_) if empty => true,
            Some(Sheet::Volume(server, user)) => {
                shown.as_ref().is_none_or(|s| s.key != server)
                    || state.member_on(server, user).is_none()
            }
            // Gone from the room and from the extension list.
            Some(Sheet::Bot(server, id)) => {
                shown.as_ref().is_none_or(|s| s.key != server)
                    || state.live.bot_card(server, id).is_none()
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
            Some(Sheet::Network(server)) => room_of != Some(server),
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
    use howl_ui::core::Settings;
    use howl_ui::core::{Channel, ChannelId, ShareProblem, Status, Update, VoiceQuality};
    use howl_ui::fixture::{self, member, room, server};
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

    /// A server removed takes its chat and its sheets with it, though the
    /// server that then shows would offer the same sheet; the last one
    /// takes any sheet.
    #[test]
    fn removing_a_server_closes_its_chat_and_its_sheets() {
        in_app(|| {
            let state = State::new();
            let apply = |update| state.live.apply(state, update);
            let peer = UserId([2; 32]);
            let mk = |key| {
                let mut s = mk_server(key, 2, Status::Online);
                let room = s.room.as_mut().unwrap();
                let me = room.me;
                for m in &mut room.members {
                    m.admin = m.id == me;
                }
                s
            };
            let (a, b) = (mk(1), mk(2));
            let mut member_a = a.clone();
            let mut member_b = b.clone();
            for s in [&mut member_a, &mut member_b] {
                for m in &mut s.room.as_mut().unwrap().members {
                    m.admin = false;
                }
            }

            for (a, b, sheet) in [
                (&a, &b, Sheet::Volume(a.key, peer)),
                (&a, &b, Sheet::ServerSettings(a.key)),
                (&a, &b, Sheet::Invites(a.key)),
                (&member_a, &member_b, Sheet::Members(a.key)),
            ] {
                apply(Update::Servers(vec![a.clone(), b.clone()]));
                state.live.picked.set(Some(a.key));
                state.sheet.set(Some(sheet));
                let place = Place {
                    server: a.key,
                    channel: ChannelId(1),
                };
                state.route.set(Route::Room(place, Some(Over::Chat)));
                settle(state);
                assert_eq!(state.sheet.get_untracked(), Some(sheet));
                assert_eq!(untracked(|| state.chat_server_key()), Some(a.key));

                apply(Update::Servers(vec![b.clone()]));
                settle(state);
                assert_eq!(state.sheet.get_untracked(), None, "{sheet:?}");
                assert_eq!(untracked(|| state.chat_server_key()), None, "{sheet:?}");
            }

            // Else the sheet would open again with the next server added.
            state.sheet.set(Some(Sheet::Join));
            settle(state);
            assert_eq!(state.sheet.get_untracked(), Some(Sheet::Join));
            apply(Update::Servers(vec![]));
            settle(state);
            assert_eq!(state.sheet.get_untracked(), None, "the last server went");
            apply(Update::Servers(vec![b]));
            settle(state);
            assert_eq!(state.sheet.get_untracked(), None);
        });
    }

    /// Why a share or a watch ended shows also while another server is in
    /// view, as the desktop shows it.
    #[test]
    fn a_share_that_ends_out_of_view_says_why() {
        #[component]
        fn Page() -> impl IntoElement {
            let state = State::new();
            let mut a = mk_server(1, 2, Status::Online);
            let b = mk_server(2, 2, Status::Online);
            a.room.as_mut().unwrap().share_problem = Some(ShareProblem::Unreachable);
            (state.live).apply(state, Update::Servers(vec![a, b.clone()]));
            state.live.picked.set(Some(b.key));
            nsh_core::element::desktop::window()
                .id("main")
                .content(move || view().flex_1().child(crate::home::notes(state)))
        }
        let mut app = Headless::start(EngineConfig::new(Root::of::<Page>())).unwrap();
        app.settle();
        let texts = app.screen().texts();
        assert_eq!(app.screen().count("id:note").unwrap(), 1, "{texts:?}");
    }

    fn on(server: &Server, channel: u32) -> Place {
        Place {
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
                |s| s.show_side(Side::Settings(None)),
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

    /// A setting's page opens over 设置 alone, and 个人资料 over 我 alone.
    /// Back shows the page under it again, the dock goes back to that page
    /// itself, and the room page under them may go while they stay.
    #[test]
    fn a_page_opens_over_the_dock_s_page_that_leads_to_it() {
        let room = on(&mk_server(1, 2, Status::Online), 1);
        let voice = Side::Settings(Some(Setting::Voice));
        let profile = Side::Me { profile: true };
        for (side, under, pages) in [
            (
                voice,
                Side::Settings(None),
                [Page::Settings, Page::Setting(Setting::Voice)],
            ),
            (
                profile,
                Side::Me { profile: false },
                [Page::Me, Page::Profile],
            ),
        ] {
            let deep = Route::Root(Some(under)).deeper(side);
            assert_eq!(deep.pages(), pages);
            assert_eq!(deep.back_from(pages[1]), Route::Root(Some(under)));
            assert_eq!(deep.back_from(pages[0]), Route::Root(None), "both go");
            assert_eq!(deep.with_side(under), Route::Root(Some(under)));

            let over_room = Route::Room(room, Some(Over::Side(under))).deeper(side);
            assert_eq!(over_room, Route::Room(room, Some(Over::Side(side))));
            assert_eq!(over_room.without_room(), Route::Root(Some(side)));
        }
        for elsewhere in [
            Route::Root(None),
            Route::Root(Some(Side::Inbox)),
            Route::Room(room, Some(Over::Chat)),
        ] {
            assert_eq!(elsewhere.deeper(voice), elsewhere);
            assert_eq!(elsewhere.deeper(profile), elsewhere);
        }
        let me = Route::Root(Some(Side::Me { profile: false }));
        assert_eq!(me.deeper(voice), me, "我 opens no setting");
    }

    /// A page the stack reports gone takes the pages over it along, on
    /// top or not: a page of the dock's over a room page stays on the
    /// root, a page that stands only on it goes. A page not in the route
    /// changes nothing.
    #[test]
    fn a_page_that_went_back_takes_the_pages_over_it() {
        let room = on(&mk_server(1, 2, Status::Online), 1);
        let settings = |s| Some(Side::Settings(s));
        let over_room = |side: Option<Side>| Route::Room(room, side.map(Over::Side));
        for (route, page, then) in [
            (
                over_room(settings(None)),
                Page::Room,
                Route::Root(settings(None)),
            ),
            (
                over_room(settings(Some(Setting::Look))),
                Page::Room,
                Route::Root(settings(Some(Setting::Look))),
            ),
            (
                over_room(Some(Side::Inbox)),
                Page::Room,
                Route::Root(Some(Side::Inbox)),
            ),
            (
                Route::Room(room, Some(Over::Chat)),
                Page::Room,
                Route::Root(None),
            ),
            (
                Route::Room(
                    room,
                    Some(Over::Watch(WatchView {
                        fullscreen: true,
                        beside: true,
                    })),
                ),
                Page::Room,
                Route::Root(None),
            ),
            (
                over_room(settings(Some(Setting::Look))),
                Page::Settings,
                Route::Room(room, None),
            ),
            (
                Route::Root(settings(Some(Setting::Voice))),
                Page::Settings,
                Route::Root(None),
            ),
            (
                Route::Root(settings(None)),
                Page::Room,
                Route::Root(settings(None)),
            ),
            (
                Route::Room(room, Some(Over::Chat)),
                Page::Watch,
                Route::Room(room, Some(Over::Chat)),
            ),
        ] {
            assert_eq!(route.back_from(page), then, "{page:?} from {route:?}");
        }
    }

    /// The tap that opens 我 can land while the room page's pop runs: the
    /// stack pushes 我 over the root and reports the room page gone. Back
    /// from 我 then shows the root, and a channel tap opens its room page
    /// again.
    #[test]
    fn a_channel_opens_its_page_after_me_came_during_the_room_page_s_pop() {
        in_app(|| {
            let state = State::new();
            let a = with_channel(mk_server(1, 2, Status::Online), 2, "游戏开黑");
            state.live.apply(state, Update::Servers(vec![a.clone()]));
            state.live.picked.set(Some(a.key));
            state.open_channel(ChannelId(1));
            assert_eq!(state.route.get_untracked(), Route::Room(on(&a, 1), None));

            // Back pops the room page; before the pop ends, the user's own
            // row on the root opens 我.
            state.show_side(Side::Me { profile: false });
            state.back_from(Page::Room);
            assert_eq!(
                state.route.get_untracked().pages(),
                [Page::Me],
                "我 over the root, as the stack shows it"
            );
            state.back_from(Page::Me);
            assert_eq!(state.route.get_untracked(), Route::Root(None));

            state.open_channel(ChannelId(2));
            assert_eq!(state.route.get_untracked(), Route::Room(on(&a, 2), None));
        });
    }

    /// A command on a bot's card goes to the chat in view: beside a watch
    /// it stays there; where no chat shows, the chat page opens.
    #[test]
    fn a_command_goes_to_the_chat_in_view() {
        in_app(|| {
            let state = State::new();
            let a = mk_server(1, 2, Status::Online);
            state.live.apply(state, Update::Servers(vec![a.clone()]));
            state.live.picked.set(Some(a.key));
            let over = |over| Route::Room(on(&a, 1), Some(over));
            let chat = over(Over::Chat);
            let full = |beside| {
                over(Over::Watch(WatchView {
                    fullscreen: true,
                    beside,
                }))
            };
            let page = over(Over::Watch(WatchView::default()));
            for (from, to) in [
                (page, page),
                (full(true), full(true)),
                (full(false), chat),
                (chat, chat),
                (Route::Root(None), chat),
            ] {
                state.route.set(from);
                state.fill_command(a.key, UserId([2; 32]), "roll");
                assert_eq!(state.route.get_untracked(), to, "from {from:?}");
            }
        });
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
    /// an admin's move comes first. A server that knows voice apart from
    /// being online takes a message there at once, so its chat shows; one
    /// before that waits until the server holds this user there.
    #[test]
    fn the_room_page_goes_by_the_move_on_its_way_and_its_chat_waits_for_it() {
        in_app(|| {
            let state = State::new();
            let mut a = with_channel(mk_server(1, 2, Status::Online), 2, "游戏开黑");
            a = with_channel(a, 3, "会议室");
            a.room.as_mut().unwrap().presence = false;
            state.live.apply(state, Update::Servers(vec![a.clone()]));
            state.live.picked.set(Some(a.key));
            let followed = || state.live.room().and_then(|r| scene::viewed(&r));
            state.route.set(Route::Room(on(&a, 1), None));
            assert!(state.chat_open());

            let mut going = a.clone();
            going.room.as_mut().unwrap().going = Some(ChannelId(2));
            state
                .live
                .apply(state, Update::Servers(vec![going.clone()]));
            state.route.set(Route::Room(on(&a, 2), None));
            assert_eq!(followed(), Some(ChannelId(2)));
            assert!(!state.chat_open(), "the server holds the user in 大厅");
            let mut known = going.clone();
            known.room.as_mut().unwrap().presence = true;
            state.live.apply(state, Update::Servers(vec![known]));
            assert!(state.chat_open(), "a message goes to 游戏开黑 at once");
            state
                .live
                .apply(state, Update::Servers(vec![going.clone()]));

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
            assert!(!state.chat_open());

            let mut landed = going;
            landed.room.as_mut().unwrap().going = None;
            set_mine(&mut landed, 2);
            state.live.apply(state, Update::Servers(vec![landed]));
            assert_eq!(followed(), Some(ChannelId(2)));
            assert!(state.chat_open());
        });
    }

    /// Out of voice a tap opens a channel's room page alone, with no chat
    /// over it; 查看消息 opens its chat, with 加入语音 on its page, and in
    /// voice another channel's chat.
    #[test]
    fn a_tap_opens_the_room_page_alone_and_view_messages_its_chat() {
        in_app(|| {
            let state = State::new();
            let a = with_channel(mk_server(1, 2, Status::Online), 2, "游戏开黑");
            let mut out = a.clone();
            fixture::leave_voice(&mut out);
            state.live.apply(state, Update::Servers(vec![out.clone()]));
            state.live.picked.set(Some(a.key));
            state.open_channel(ChannelId(2));
            assert_eq!(
                state.route.get_untracked(),
                Route::Room(on(&a, 2), None),
                "its page alone"
            );
            state.route.set(Route::Root(None));
            state.view_messages(ChannelId(2));
            assert_eq!(
                state.route.get_untracked(),
                Route::Room(on(&a, 2), Some(Over::Chat)),
                "its chat over its page"
            );
            out.room.as_mut().unwrap().viewing = Some(ChannelId(2));
            state.live.apply(state, Update::Servers(vec![out]));
            assert!(state.chat_open());
            assert!(untracked(|| crate::dock::joins_voice(state)));

            state.live.apply(state, Update::Servers(vec![a.clone()]));
            state.route.set(Route::Root(None));
            state.view_messages(ChannelId(2));
            assert_eq!(
                state.route.get_untracked(),
                Route::Room(on(&a, 2), Some(Over::Chat))
            );
            assert!(!untracked(|| crate::dock::joins_voice(state)), "in voice");
        });
    }

    /// The room page's foot holds one control: out of the voice of the
    /// page's server, 加入语音 alone, though a call on another server goes
    /// on; the room the page reserves is its height.
    #[test]
    fn a_room_page_out_of_voice_holds_join_voice_alone_beside_a_call_elsewhere() {
        use crate::dock::{Foot, room, room_foot};
        in_app(|| {
            let state = State::new();
            let a = mk_server(1, 2, Status::Online);
            let mut out = a.clone();
            fixture::leave_voice(&mut out);
            let b = mk_server(3, 4, Status::Online);
            state.live.settings.set(Some(Settings {
                active: Some(b.key),
                ..fixture::settings()
            }));
            state
                .live
                .apply(state, Update::Servers(vec![out, b.clone()]));
            state.live.picked.set(Some(a.key));
            state.route.set(Route::Room(on(&a, 1), None));
            assert!(untracked(|| state.live.call()).is_some(), "a call on B");
            assert_eq!(untracked(|| room_foot(state)), Some(Foot::JoinVoice));
            let join = untracked(|| room(state, Page::Room));
            state.live.picked.set(Some(b.key));
            state.route.set(Route::Room(on(&b, 1), None));
            assert_eq!(untracked(|| room_foot(state)), Some(Foot::Call));
            assert_ne!(untracked(|| room(state, Page::Room)), join);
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
