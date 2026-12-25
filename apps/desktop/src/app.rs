//! The root: the core started with what the entry configured, and the
//! main window.

use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use howl_ui::core::{Media, Video};
use howl_ui::invite::Invite;
use howl_ui::language;
use howl_ui::live::{self, NoCore, core, end_core};
use howl_ui::media;
use howl_ui::onboarding::{Layout, Target};
use howl_ui::strings;
use howl_ui::task;
use howl_ui::theme::{self, colors};
use howl_ui::update::RELEASES_URL;
use nsh_core::desktop::{
    Backdrop, QuitMode, QuitRequestOptions, TitleBarOptions, TitleBarStyle, WindowAttributes,
};
use nsh_core::element::Root;
use nsh_core::element::desktop::{
    OpenChange, current_window, on_app_quit, on_quit_request, on_reopen, quit, set_quit_mode,
    set_quit_request_options, window,
};
use nsh_core::platform::Os;
use nsh_core::prelude::*;

use crate::controls::{Button, button};
use crate::layer::{Layer, on};
use crate::parts::{Typeset, base, card_fill, fluent, mica};
use crate::player::{Place, player};
use crate::state::State;
use crate::{chat, column, dock, drag, kept, rail, stage, tray, volume, welcome};

/// Whether the system opened the app as the user logged in. macOS says so
/// only as it finishes the launch, when the app already runs.
pub type AtLogin = Pin<Box<dyn Future<Output = bool> + Send>>;

/// Where the client keeps its files, the name to set, a server to add at
/// start, and optional media: `None` runs silent `()` so tests never open real
/// audio devices; `Config::from_env()` wires the platform's voice media.
/// `video` shares and watches; `None` runs `()`, which does neither, and
/// the platform entry sets the device's. `at_login`: the system opened the
/// app as the user logged in, so it starts with no window, in the menu bar
/// or the tray; the platform entry sets it. The main window waits for it.
pub struct Config {
    pub dir: PathBuf,
    pub name: Option<String>,
    pub server: Option<Invite>,
    pub media: Option<Box<dyn Media>>,
    pub video: Option<Arc<dyn Video>>,
    pub at_login: AtLogin,
    pub check_updates: bool,
}

impl Config {
    /// `HOWL_DIR`, else the platform's place for app data; `HOWL_NAME`;
    /// and `HOWL_INVITE`, an invite link. Wires real platform voice media.
    pub fn from_env() -> Config {
        let var = |name| std::env::var(name).ok();
        Config {
            dir: var("HOWL_DIR").map_or_else(howl_ui::core::config_dir, PathBuf::from),
            name: var("HOWL_NAME"),
            server: var("HOWL_INVITE").and_then(|link| Invite::parse(&link)),
            media: Some(Box::new(
                media::Voice::new().expect("audio media initializes"),
            )),
            video: None,
            at_login: Box::pin(std::future::ready(false)),
            check_updates: true,
        }
    }
}

/// The config the next app takes as it starts, on the engine's thread
/// after the platform or a test launched it.
static CONFIG: Mutex<Option<Config>> = Mutex::new(None);
/// An app took its config.
static TAKEN: Condvar = Condvar::new();
/// The platform draws the window's title bar, as Windows does; else the
/// rail's top holds the window's buttons, as on macOS.
static SYSTEM_TITLE_BAR: OnceLock<()> = OnceLock::new();

/// The platform entry calls it before the app runs where the window keeps
/// the system's title bar.
pub fn use_system_title_bar() {
    let _ = SYSTEM_TITLE_BAR.set(());
}

/// The most bytes a watch keeps to go back in: about a minute of the
/// 8 Mbit/s a 1080p60 share is given.
pub const REWIND: usize = 64 << 20;

/// The size the platform's first window opens at, in points, as the main
/// window's.
pub fn window_size() -> (i32, i32) {
    (theme::WINDOW_WIDTH as i32, theme::WINDOW_HEIGHT as i32)
}

/// The app as a platform runs it: it claims invite links, so the core
/// passes on the ones the system opens it with.
pub fn root() -> Root {
    Root::of::<App>().url_schemes([howl_ui::invite::SCHEME])
}

/// Leaves `config` for the next app that starts. An app takes its config
/// only once it runs, after its launch returned, so one launched next, as
/// a test may, waits for that: a second config overwrote the first, and
/// left the second app none.
pub fn configure(config: Config) {
    let slot = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    let mut slot = TAKEN
        .wait_while(slot, |s| s.is_some())
        .unwrap_or_else(|e| e.into_inner());
    *slot = Some(config);
}

fn start() -> Result<State, NoCore> {
    let config = CONFIG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .expect("the entry configures the app before it runs");
    TAKEN.notify_all();
    // NSH keeps up to 256 MiB of decoded pictures by default. The pictures of
    // a moving sticker take tens of MiB, and a chat closed keeps them.
    nsh_core::image::budget().set_limit(64 << 20);
    theme::start_pick(&config.dir);
    language::start_pick(&config.dir);
    let state = State::new(
        kept::chat_open(&config.dir),
        kept::keep_running(&config.dir),
        config.dir.clone(),
    );
    task::owned(async move {
        if !config.at_login.await {
            state.window_open.set(true);
        }
    });
    state.updater.start_silent_check(config.check_updates);
    // The client makes the identity when the window first starts.
    let audio_media: Box<dyn Media> = config.media.unwrap_or_else(|| Box::new(()));
    let video = config.video.unwrap_or_else(|| Arc::new(()));
    live::start(state, &config.dir, audio_media, video)?;
    state.guide.started(&config.dir);
    if let Some(name) = config.name {
        // A name the core would refuse is the user's to fix on the card.
        let _ = core(|c| c.set_name(&name));
    }
    if let Some(invite) = config.server {
        state.live.adding.set(true);
        state.joining.set(Some(invite.key));
        core(|c| c.add_server(invite));
    }
    Ok(state)
}

#[component]
pub fn App() -> impl IntoElement {
    let started = start();
    // Closing the main window keeps the app and its call running while
    // 关闭窗口后继续在后台运行 holds: the menu bar or tray icon, the Dock
    // and a later launch open it again. Off, or with no core, closing it
    // ends the app on every platform. However the app ends (its last
    // window, Quit, the icon's 退出 Howl, the system), the core ends first,
    // as nothing drops what a process holds at its exit.
    effect(move || {
        let runs_on = |s: State| s.keep_running.get() && !s.live.died.get();
        set_quit_mode(if started.is_ok_and(runs_on) {
            QuitMode::Explicit
        } else {
            QuitMode::LastWindowClosed
        });
    });
    on_app_quit(|| {
        end_core();
        async {}
    });
    if os() == Os::MacOs {
        // NSH refuses a log out, restart or shut down no listener answers,
        // and macOS then cancels it. Windows ends the session unasked.
        on_quit_request(quit);
        set_quit_request_options(QuitRequestOptions::default().system(true));
    }
    if let Ok(state) = started {
        // The share's own window closes with the main one, so with that
        // closed nothing shows a watch.
        effect(move || {
            let open = state.window_open.get();
            core(|c| c.show_watch(open));
        });
        on_reopen(move || state.show_window());
        // A call that ran on with no window has stopped: the window says so.
        effect(move || {
            if state.live.died.get() {
                state.window_open.set(true);
            }
        });
        tray::tray(state);
        crate::idle::watch();
        crate::playing::watch(state);
    }
    let mut attributes = WindowAttributes::default();
    if SYSTEM_TITLE_BAR.get().is_none() {
        let mut bar = TitleBarOptions::default();
        bar.style = TitleBarStyle::Hidden;
        // The window's buttons keep the system's place, inside the rail's
        // top inset, as v0.1.2's do.
        attributes.title_bar = Some(bar);
    }
    // The rail and the column, the stage's call bar and the chat panel.
    attributes.min_size = Some(Some(size(
        px(theme::SIDEBAR_WIDTH + theme::STAGE_MIN + theme::CHAT_WIDTH + theme::CARD_INSET),
        px(theme::WINDOW_MIN_HEIGHT),
    )));
    let window = window()
        .id("main")
        .title(strings::APP_NAME)
        .default_size(size(px(theme::WINDOW_WIDTH), px(theme::WINDOW_HEIGHT)))
        .attributes(attributes)
        // Bound apart from the rest: a pick turns Mica on or off while the
        // window is open.
        .attributes(|| {
            let mut asked = WindowAttributes::default();
            asked.backdrop = Some(if mica() {
                Backdrop::Window
            } else {
                Backdrop::None
            });
            asked
        });
    let launch = Rc::new(howl_ui::onboarding::launch(Layout::Desktop));
    match started {
        Ok(state) => window
            .open(state.window_open)
            .on_open_change(move |e: &OpenChange| {
                state.window_open.set(e.open);
                if !e.open {
                    state.main_focused.set(false);
                }
            })
            .content(move || {
                let launch = Rc::clone(&launch);
                let died = move || {
                    crate::state::hold_window(state.window);
                    no_core(NoCore::Died)
                };
                when(move || state.live.died.get(), died)
                    .otherwise(move || main(state).child(launch()))
            }),
        Err(why) => window.content(move || no_core(why)),
    }
}

/// The window while no core runs: it says why and what to do. Nothing in
/// it starts one.
fn no_core(why: NoCore) -> impl IntoElement {
    let (wrong, remedy) = why.lines();
    // Windows sends each later launch here, where this window may lie
    // under others.
    let window = current_window();
    on_reopen(move || window.focus());
    view()
        .flex_1()
        .justify_center()
        .items_center()
        .gap(px(theme::SPACE_3))
        .bg(move || colors().surface_window)
        .child(
            text(wrong)
                .font(theme::FONT_BODY_STRONG)
                .font_weight(theme::weight(theme::WEIGHT_STRONG))
                .text_color(move || colors().text_primary)
                .role(AccessibilityRole::Text),
        )
        .child(
            text(remedy)
                .font(theme::FONT_BODY)
                .text_color(move || colors().text_secondary)
                .role(AccessibilityRole::Text),
        )
        .child(why.needs_update().then(|| {
            button(Button::Primary, strings::OPEN_RELEASE_PAGE)
                .mt(px(theme::SPACE_6))
                .on_press(|| drop(open_url(RELEASES_URL)))
        }))
}

/// Settings and notifications stay available before the first server joins.
fn main(state: State) -> View {
    let window = crate::state::hold_window(state.window);
    effect(move || {
        let focused = window.state().is_some_and(|s| s.focused);
        state.main_focused.set(focused);
    });
    effect(move || state.watch_when_asked());
    crate::call::mute_key(state);
    crate::share::media(state);
    view()
        .flex_1()
        .flex_row()
        .relative()
        .bg(base)
        .text_color(move || colors().text_primary)
        .child(
            when(
                move || state.live.servers.with(Vec::is_empty),
                move || welcome::page(state),
            )
            .otherwise(move || servers(state)),
        )
        .child(when(
            move || crate::dock::guided(state),
            move || {
                state
                    .guide
                    .tour(Layout::Desktop, [((), Target::Dock)], || Some(()), |_| {})
            },
        ))
        .child(when(
            move || state.guide.settings() && state.settings_open.get(),
            || {
                view()
                    .absolute()
                    .inset_0()
                    .bg(move || colors().guide_veil)
                    .pointer_events(PointerEvents::None)
                    .accessibility_elements_hidden(true)
            },
        ))
        .child(crate::settings::settings(state))
        .child(crate::server_settings::dialog(state))
        .child(crate::invites::dialog(state))
        .child(crate::share::own_window(state))
        .child(crate::picker::picker(state))
}

fn servers(state: State) -> View {
    let picture = howl_ui::motion::Presence::new(move || {
        state.live.viewed().map(|i| howl_ui::images::opened(&i))
    });
    view()
        .flex_1()
        .flex_row()
        .relative()
        .child(on(
            under(state, rail::rail(state, SYSTEM_TITLE_BAR.get().is_some())),
            Layer::Base,
        ))
        .child(on(under(state, card(state)), Layer::Base))
        .child(on(under(state, dock::dock(state)), Layer::Controls))
        .child(volume::popover(state))
        .child(crate::bot_card::popover(state, state.bot, || {}))
        .child(drag::chip(state.mover))
        .child(when(
            move || state.main_full(),
            move || on(picture_page(state), Layer::Cover),
        ))
        .child(when(
            move || picture.mounted(),
            move || on(crate::viewer::viewer(state, picture), Layer::Cover),
        ))
}

/// The card on the base: inset and rounded on macOS; on Windows, under
/// the system's title bar, flush with the window's right and bottom and
/// rounded at its top left, as WinUI's content area is.
fn card(state: State) -> View {
    let card = view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .overflow_hidden()
        .bg(card_fill)
        .test_id("card")
        .map(move |v| howl_ui::motion::change(v, move || state.live.server().map(|s| s.key)))
        .child(column::column(state))
        .child(stage::stage(state))
        // 全屏 has it beside the picture.
        .child(when(move || !state.main_full(), move || chat::panel(state)));
    if fluent() {
        return card
            .rounded_tl(px(theme::RADIUS_FLUENT))
            .border_t(px(theme::SPACE_HAIRLINE))
            .border_l(px(theme::SPACE_HAIRLINE))
            .border_color(move || colors().line);
    }
    view()
        .flex_1()
        .min_w(px(0.0))
        .pt(px(theme::CARD_INSET))
        .pr(px(theme::CARD_INSET))
        .pb(px(theme::CARD_INSET))
        .child(card.rounded(px(theme::RADIUS_SHELL)))
}

/// The main window's page while the watched picture covers it.
fn picture_page(state: State) -> View {
    // The stage arranges its own panel. Full screen has a separate row.
    howl_ui::motion::arrange_on(move || state.chat_open.get());
    view()
        .absolute()
        .inset_0()
        .flex_row()
        .bg(move || colors().surface_media)
        .test_id("fullscreen")
        .child(player(state, Place::Full).flex_1().min_w(px(0.0)))
        .child(chat::panel(state))
}

/// `v` out of reach while the picture covers the main window: it keeps
/// its place and what it holds, and takes neither presses nor the focus.
fn under(state: State, v: View) -> View {
    v.style_with(move |s| if state.main_full() { s.invisible() } else { s })
}
