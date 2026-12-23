//! What every part of the window reads: the core's latest state, what
//! only the window decides, and the window's frame.

use howl_ui::core::{ChannelId, Core, Member, Server, ServerKey, ShareId, UserId, now_ms};
use howl_ui::drafts::Place;
use howl_ui::images;
use howl_ui::inbox::NoteTarget;
use howl_ui::live::{Live, Shell, core};
use howl_ui::onboarding::{Guide, JoinDraft};
use howl_ui::scene::{self, Mark, Phase, TalkLine, TalkSettings};
use howl_ui::share::{self, Asked, ShareChoices, Watch};
use howl_ui::stickers::Tab;
use howl_ui::theme;
use howl_ui::update::Updater;
use nsh_core::element::desktop::{WindowRef, current_window};
use nsh_core::overlay::OverlayAnchor;
use nsh_core::prelude::*;

use crate::drag::Mover;
use crate::fullscreen::FullScreen;
use crate::parts::{Face, face};

/// The bot whose card is open, on which server, and what the card is
/// placed against.
pub type BotCardAt = (ServerKey, UserId, OverlayAnchor);

/// What the dock opens above itself; one at a time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DockPopover {
    Inbox,
    Network,
}

/// A page of the settings window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Profile,
    Voice,
    Notifications,
    Look,
    General,
}

#[derive(Clone, Copy)]
pub struct State {
    pub live: Live,
    pub guide: Guide,
    /// The user opened the chat panel at the card's right; the app keeps
    /// it across launches. It shows only over a room: `Shell::chat_shown`.
    pub chat_open: Signal<bool>,
    pub picture_source: Signal<Option<Bounds<Points>>>,
    /// The popover open over the dock: the notifications or the network.
    pub dock_popover: Signal<Option<DockPopover>>,
    /// The tab the sticker picker shows, kept while the app runs.
    pub sticker_tab: Signal<Tab>,
    /// The share a notification's 观看 asked for, until this user can
    /// watch it there or it ends.
    pub watch_asked: Signal<Option<(ServerKey, ShareId)>>,
    /// Whose popover is open, and what it is placed against.
    pub volume: Signal<Option<(UserId, OverlayAnchor)>>,
    /// The bot whose card is open in the main window.
    pub bot: Signal<Option<BotCardAt>>,
    /// The server just added, which comes into view once the core lists
    /// it.
    pub joining: Signal<Option<ServerKey>>,
    pub settings_open: Signal<bool>,
    /// The settings window's page; it opens on the one it showed last.
    pub settings_page: Signal<Page>,
    pub server_settings_open: Signal<bool>,
    /// The extension whose page a bot card's 管理扩展 asked the server
    /// settings to open, until they open it.
    pub extension_asked: Signal<Option<UserId>>,
    /// The window of the shown server's invite links still open.
    pub invites_open: Signal<bool>,
    /// The main window has the keyboard focus, and not settings.
    pub main_focused: Signal<bool>,
    /// The main window is open. Closed, Howl runs on in the menu bar or
    /// the tray while `keep_running` holds.
    pub window_open: Signal<bool>,
    /// The open main window, which 打开 Howl brings to the front.
    pub window: Stored<Option<WindowRef>>,
    /// The open settings window, which 设置… brings to the front.
    pub settings_window: Stored<Option<WindowRef>>,
    /// 关闭窗口后继续在后台运行; the app keeps it across launches.
    pub keep_running: Signal<bool>,
    /// Server whose invite was just copied, with expiry timestamp in ms.
    pub invite_copied: Signal<Option<(ServerKey, u64)>>,
    pub lobby: JoinDraft,
    /// The watched share shows in a window of its own, not the main area.
    pub popped: Signal<bool>,
    /// 全屏: the watched picture covers the window that holds it.
    pub full_screen: FullScreen,
    /// The share's own window stays above every other window.
    pub on_top: Signal<bool>,
    /// The app's picker of what to share, open for where 共享屏幕 was
    /// pressed.
    pub picking: Signal<Option<(Asked, ShareChoices)>>,
    /// 我的直播 is open, against the call bar's 共享屏幕.
    pub my_live: Signal<Option<OverlayAnchor>>,
    /// 统计信息 is on: a plate over each big picture.
    pub stats: Signal<bool>,
    /// The preview of this user's share shows big on the stage, not in
    /// their card.
    pub preview_big: Signal<bool>,
    /// 设置状态文字… asked for the status text's field: 个人资料 focuses it.
    pub note_asked: Signal<bool>,
    pub updater: Updater,
    /// A person dragged onto a channel.
    pub mover: Mover,
}

impl Shell for State {
    fn live(self) -> Live {
        self.live
    }

    /// A server the user just added comes into view when the core first
    /// lists it.
    fn listed(self, servers: &[Server]) {
        if let Some(new) = self.joining.get_untracked()
            && servers.iter().any(|s| s.key == new)
        {
            self.joining.set(None);
            self.live.adding.set(false);
            self.live.picked.set(Some(new));
        }
    }

    /// A server added by its address alone comes into view as the core
    /// saved it, as one added by an invite does.
    fn added(self, server: ServerKey) {
        if self.live.adding.get_untracked() {
            self.show(Some(server));
        }
    }

    fn landed(self) {
        self.drop_gone_volume();
        self.drop_gone_bot();
        self.drop_gone_server_windows();
        self.drop_gone_picking();
    }

    fn copied(self, server: ServerKey) {
        let until = now_ms() + theme::DURATION_NOTICE as u64;
        self.invite_copied.set(Some((server, until)));
    }

    /// A note pressed while the main window is closed opens it.
    fn pressed(self, place: &Place) {
        self.show_window();
        self.show(Some(place.server));
    }

    fn opens(self, _place: &Place, target: NoteTarget) {
        if target == NoteTarget::Chat {
            self.chat_open.set(true);
        }
    }

    fn opened(self, link: String) {
        self.open_link(link);
    }

    fn focused(self) -> bool {
        self.main_focused.get()
    }

    /// The chat panel is open on a room: none while adding a server,
    /// while this user's card asks to join, or before the first room
    /// comes. The panel, the stage and the notes all read it, so a note
    /// counts a chat as seen only while the window shows it.
    fn chat_shown(self) -> Option<ServerKey> {
        let server = self.live.server()?;
        (self.chat_open.get() && self.live.room().is_some()).then_some(server.key)
    }

    /// The call bar counts down to its retry; 已复制邀请链接 shows until
    /// its time.
    fn shows_time(self) -> bool {
        let copied = self.invite_copied.get();
        self.live.call_phase().is_waiting_to_retry()
            || copied.is_some_and(|(_, until)| self.live.now.get() < until)
    }
}

impl State {
    /// Nothing from the core yet; the chat panel and 关闭窗口后继续在后台
    /// 运行 as the app keeps them, and the main window open unless
    /// `window_open` says otherwise.
    pub fn new(
        chat_open: Signal<bool>,
        keep_running: Signal<bool>,
        window_open: bool,
        dir: std::path::PathBuf,
    ) -> State {
        let live = Live::default();
        State {
            live,
            guide: Guide::new(&dir, live),
            chat_open,
            dock_popover: signal(None),
            sticker_tab: signal(Tab::default()),
            watch_asked: signal(None),
            volume: signal(None),
            bot: signal(None),
            joining: signal(None),
            settings_open: signal(false),
            settings_page: signal(Page::Voice),
            server_settings_open: signal(false),
            extension_asked: signal(None),
            invites_open: signal(false),
            main_focused: signal(window_open),
            window_open: signal(window_open),
            window: stored(None),
            settings_window: stored(None),
            keep_running,
            invite_copied: signal(None),
            lobby: JoinDraft::default(),
            popped: signal(false),
            full_screen: FullScreen::new(),
            on_top: signal(false),
            picking: signal(None),
            my_live: signal(None),
            stats: signal(false),
            preview_big: signal(false),
            note_asked: signal(false),
            picture_source: signal(None),
            updater: Updater::new(dir),
            mover: Mover::new(live),
        }
    }

    /// Opens the main window, or brings it to the front: the Dock, the
    /// menu bar or tray icon, a pressed note, a later launch.
    pub fn show_window(&self) {
        match self.window.get() {
            Some(window) if self.window_open.get_untracked() => window.focus(),
            _ => self.window_open.set(true),
        }
    }

    /// 提示音 and 消息通知 as the core keeps them; off until it says.
    pub fn switches(&self) -> (bool, bool) {
        self.live
            .settings
            .with(|s| s.as_ref().map_or((false, false), |s| (s.cues, s.notify)))
    }

    /// What the 按键说话 rows show.
    pub fn talk_settings(&self) -> TalkSettings {
        self.live.talk.with(|talk| {
            self.live
                .settings
                .with(|s| scene::talk_settings(s.as_ref(), talk))
        })
    }

    /// The line under this user's name in a call, in the key mode.
    pub fn talk_line(&self) -> Option<TalkLine> {
        self.live.talk.with(|talk| {
            self.live
                .settings
                .with(|s| scene::talk_line(s.as_ref(), talk))
        })
    }

    /// While a binding waits for a key, the settings window keeps every
    /// key, so the press that binds does nothing else there.
    pub fn key_capture(&self) -> KeyCapture {
        if self.live.talk.with(|t| t.capturing.is_some()) {
            KeyCapture::All
        } else {
            KeyCapture::None
        }
    }

    pub fn server_untracked(&self) -> Option<Server> {
        untracked(|| self.live.server())
    }

    /// The call is on the server in view: the stage holds the call bar.
    pub fn call_here(&self) -> bool {
        let call = self.live.call().map(|s| s.key);
        call.is_some() && call == self.live.server().map(|s| s.key)
    }

    /// The call as the window shows it. Out of voice there is none: the
    /// column's 加入语音 brings it back.
    pub fn voice_call(&self) -> Option<Server> {
        self.live.call().map(|s| self.live.shown(s))
    }

    /// The stage's 加入 takes the call to the server in view, where this
    /// user is in voice. Out of voice the column holds 加入语音 instead.
    pub fn joins_here(&self) -> bool {
        !self.call_here() && self.live.room().is_some_and(|r| scene::in_voice(&r))
    }

    /// Shows the call's server, as a press on the dock's voice line does.
    pub fn back_to_call(&self) {
        if let Some(call) = untracked(|| self.live.call()) {
            self.view(call.key);
        }
    }

    /// The watched picture covers the window that holds it.
    pub fn full(&self) -> bool {
        self.full_screen.on()
    }

    /// It covers the main window.
    pub fn main_full(&self) -> bool {
        self.full() && !self.popped.get()
    }

    /// The watch on any server, which its own window shows.
    pub fn watch_anywhere(&self) -> Option<Watch> {
        (self.live.servers).with(|all| share::watch_away(all, None).map(|(_, w)| w))
    }

    /// Watches `m`'s share on the server in view: the stage's large tile
    /// shows it.
    pub fn watch_share(&self, m: &Member) {
        if let (Some(server), Some(share)) = (self.server_untracked(), m.sharing) {
            self.popped.set(false);
            core(|c| c.watch(server.key, share.id));
        }
    }

    /// 停止观看, wherever the share shows.
    pub fn stop_watching(&self) {
        let servers = self.live.servers.get_untracked();
        if let Some((server, _)) = share::watch_away(&servers, None) {
            core(|c| c.stop_watching(server));
        }
    }

    /// The menu of the largest picture this user's shares send.
    pub fn quality_menu(&self) {
        let size = self.live.picked_size.get_untracked();
        let shown = share::quality_shown(untracked(|| self.live.share_quality()), size);
        crate::controls::choice_popup(
            share::qualities(size),
            shown,
            |q| share::quality_label(q).get(),
            |q| {
                core(|c| c.set_share_quality(q));
            },
        );
    }

    /// The menu of the pictures a second this user's shares send.
    pub fn fps_menu(&self) {
        let most = self.live.most_fps.get_untracked();
        let shown = share::fps_shown(untracked(|| self.live.share_fps()), most);
        crate::controls::choice_popup(share::fps_choices(most), shown, share::fps_label, |f| {
            core(|c| c.set_share_fps(f));
        });
    }

    /// The menu of the most bits a second this user's shares send.
    pub fn bitrate_menu(&self) {
        let shown = untracked(|| self.live.share_bitrate());
        crate::controls::choice_popup(share::bitrate_choices(), shown, share::bitrate_label, |b| {
            core(|c| c.set_share_bitrate(b));
        });
    }

    /// Goes back to the share this user watches on `server`, out of view.
    pub fn back_to_watch(&self, server: ServerKey) {
        if self
            .live
            .servers
            .with_untracked(|all| all.iter().any(|s| s.key == server))
        {
            self.view(server);
        }
    }

    /// 共享屏幕 on `call`: the system's picker, or where the system has
    /// none, the app's own, whose pick shares where the user pressed. Why
    /// it could not open shows beside the button for a while.
    pub fn pick_source(&self, call: &Server) {
        let live = self.live;
        live.pick_problem.set(None);
        let Some(asked) = Asked::of(call) else { return };
        match core(Core::share_choices).flatten() {
            Some(Ok(choices)) => self.picking.set(Some((asked, choices))),
            Some(Err(why)) => live.pick_failed(why),
            None => {
                if let Some(picked) = core(Core::pick_source) {
                    live.share_picked(asked, picked);
                }
            }
        }
    }

    pub fn my_name(&self) -> String {
        self.name_on(self.live.server())
    }

    /// The name on the dock, without surrounding spaces: the one the
    /// call's server knows; with no call, what this user's card shows, as
    /// the user types it. Empty while there is none.
    pub fn own_name(&self) -> String {
        let name = match self.live.call() {
            Some(call) => self.name_on(Some(call)),
            None => self.card_name(),
        };
        name.trim().to_owned()
    }

    /// The name on this user's card: what the user typed, else the one the
    /// server in view knows.
    pub fn card_name(&self) -> String {
        self.lobby.name.get().unwrap_or_else(|| self.my_name())
    }

    fn name_on(&self, server: Option<Server>) -> String {
        server
            .and_then(|s| s.name)
            .unwrap_or_else(|| self.live.global_name())
    }

    /// This user's face on `server` (none: every server's), with the
    /// initial of `name`.
    pub fn my_face(&self, server: Option<&Server>, name: &str) -> Face {
        self.live
            .settings
            .with(|s| face(images::my_face(s.as_ref(), server, name)))
    }

    pub fn mark(&self, m: &Member) -> Mark {
        (self.live.server()).map_or(Mark::of(m, None), |s| self.live.mark(&s, m))
    }

    /// The chat field's place: the server in view and this user's
    /// channel there.
    pub fn conversation(&self) -> Option<Place> {
        Place::of(&self.live.server()?)
    }

    /// The channel the stage shows, as `scene::stage_channel` tells.
    pub fn stage_channel(&self) -> Option<ChannelId> {
        scene::stage_channel(&self.live.room()?)
    }

    /// The name of `stage_channel`.
    pub fn channel_name(&self) -> String {
        self.name_of(self.stage_channel())
    }

    /// The name of the channel whose chat shows, where a message goes.
    pub fn chat_channel_name(&self) -> String {
        let viewed = self.live.room().and_then(|r| scene::viewed(&r));
        self.name_of(viewed)
    }

    fn name_of(&self, channel: Option<ChannelId>) -> String {
        let room = self.live.room();
        (room.zip(channel))
            .and_then(|(r, c)| r.channel(c).map(|c| c.name.clone()))
            .unwrap_or_default()
    }

    /// Shows `server`; the server already shown keeps what its card holds.
    /// Showing moves no call: 加入 and opening a channel do.
    pub fn view(&self, server: ServerKey) {
        if self.server_untracked().map(|s| s.key) != Some(server) {
            self.show(Some(server));
        }
    }

    /// The welcome page and the + form both accept a new server.
    pub fn adds_server(&self) -> bool {
        self.live.phase() == Phase::Welcome
    }

    /// This user's card asks where to connect, for a server to add; while
    /// it does, it keeps what the user typed.
    pub fn add_server(&self) {
        if untracked(|| self.adds_server()) {
            return;
        }
        self.show(None);
        self.live.adding.set(true);
    }

    /// Only 加入 can submit an invitation opened by another app.
    pub fn open_link(&self, link: String) {
        self.add_server();
        self.lobby.set_address(link);
        self.card_edited();
    }

    /// The card changed: why the last 加入 did nothing, and why an address
    /// was not reached, no longer hold. An address still on its way stays,
    /// so its answer still lands.
    pub fn card_edited(&self) {
        self.lobby.problem.set(None);
        self.live.clear_failed_address();
    }

    /// Shows `server`, or none while one is added. What the card and the
    /// popover held for the server shown before stays behind.
    pub fn show(&self, server: Option<ServerKey>) {
        self.live.adding.set(false);
        self.joining.set(None);
        if server.is_some() {
            self.live.picked.set(server);
        }
        self.lobby.clear();
        self.card_edited();
        self.volume.set(None);
        self.bot.set(None);
        self.server_settings_open.set(false);
        self.invites_open.set(false);
    }

    pub fn drop_gone_volume(&self) {
        let Some((user, _)) = self.volume.get_untracked() else {
            return;
        };
        let here =
            untracked(|| self.live.room()).is_some_and(|r| r.members.iter().any(|m| m.id == user));
        if !here {
            self.volume.set(None);
        }
    }

    /// Closes the bot's card once the server lists it neither among its
    /// extensions nor in the room.
    pub fn drop_gone_bot(&self) {
        let Some((server, id, _)) = self.bot.get_untracked() else {
            return;
        };
        if untracked(|| self.live.bot_card(server, id)).is_none() {
            self.bot.set(None);
        }
    }

    /// Closes server settings once they may show neither the settings nor
    /// the member list on the shown server (for example after a removal or
    /// a disconnect), and the invite links once the shown server is not
    /// online, both as `Live::kept_open` reads it. A demoted admin keeps
    /// the member list.
    pub fn drop_gone_server_windows(&self) {
        let menu = untracked(|| self.live.kept_open());
        if self.server_settings_open.get_untracked() && !(menu.server_settings || menu.members) {
            self.server_settings_open.set(false);
        }
        if self.invites_open.get_untracked() && !menu.invites {
            self.invites_open.set(false);
        }
    }

    /// Closes the app's picker once a pick there would share nothing.
    pub fn drop_gone_picking(&self) {
        let Some((asked, _)) = self.picking.get_untracked() else {
            return;
        };
        if !untracked(|| self.live.keeps_picker(asked)) {
            self.picking.set(None);
        }
    }

    /// Watches the share a notification's 观看 asked for once the server
    /// shows and this user can watch it; forgets it once it ends.
    pub fn watch_when_asked(&self) {
        let Some((server, share)) = self.watch_asked.get() else {
            return;
        };
        let decodes = self.live.decodes.get();
        let pending = (self.live.servers).with(|all| share::pending(all, server, share, decodes));
        let shown = self.live.server().is_some_and(|s| s.key == server);
        untracked(|| match pending {
            share::Pending::Watch(m) if shown => {
                self.watch_asked.set(None);
                self.watch_share(&m);
            }
            share::Pending::Watch(_) | share::Pending::Wait => {}
            share::Pending::Forget => self.watch_asked.set(None),
        });
    }

    /// What a press on `m` opens against `at`: a bot's card, or a
    /// person's popover.
    pub fn open_member(&self, m: &Member, at: OverlayAnchor) {
        match self.server_untracked() {
            Some(s) if m.bot => self.open_bot_card(self.bot, s.key, m.id, at),
            _ => self.open_volume(m, at),
        }
    }

    /// Opens the card of `id` on `server` against `anchor`, in the card
    /// `at` holds, and asks for what it shows.
    pub fn open_bot_card(
        &self,
        at: Signal<Option<BotCardAt>>,
        server: ServerKey,
        id: UserId,
        anchor: OverlayAnchor,
    ) {
        at.set(Some((server, id, anchor)));
        self.live.bot_card_opens(server);
    }

    /// Opens the person's popover against `at`. This user has none.
    pub fn open_volume(&self, m: &Member, at: OverlayAnchor) {
        if self.live.room().is_some_and(|r| r.me != m.id) {
            self.volume.set(Some((m.id, at)));
        }
    }
}

/// Keeps the window this renders in, in `slot`, while it is open, and
/// gives it the key focus as it opens. The main and settings windows open
/// only as the user asks, often from the menu bar or the tray, where
/// macOS 14 and Windows would leave the keyboard in the app before.
pub fn hold_window(slot: Stored<Option<WindowRef>>) -> WindowRef {
    let window = current_window();
    window.focus();
    slot.replace(Some(window.clone()));
    cleanup(move || {
        slot.try_with(|w| *w = None);
    });
    window
}
