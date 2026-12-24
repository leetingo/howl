//! Every popup of `howl_desktop`'s tables, opened over the smallest window
//! and a large one, in Chinese with a short name and in English with a long
//! one, and measured against the rules `src/popup.rs` states. A new entry of a table
//! needs a way to open it here before this file compiles. `pages` measures
//! the settings pages under them in the same windows.

mod support;

#[path = "popups/pages.rs"]
mod pages;

use howl_client::harness::{Extension, FakeVideo, Wants};
use howl_client::{Scopes, ShareSource};
use howl_desktop::{ActionMenu, Config, Popover, ValueMenu};
use howl_server::Keypair;
use howl_ui::core::{AudioDevice, AudioEvent, AudioPlayback, DeviceName, Media};
use howl_ui::theme;
use nsh_core::EllipsizeMode;
use nsh_core::platform::Os;
use nsh_core::prelude::{AccessibilityRole, Bounds, Points, Size, point, px, size};

use support::drive::{Driver, open_chat, place, point_at_picture, start_speaking, until};
use support::{Peer, config, keep_invites, members_only_server_granting};

/// A maker's name, a model and what tells two of them apart, at the end.
const LONG_DEVICE: &str =
    "Studio Display Speakers, USB Audio Class 2.0, Front Left and Right (Meeting Room)";

/// The devices each start tells of: two short names and a long one.
struct Devices(Vec<AudioEvent>);

impl Devices {
    fn new() -> Self {
        let all = |kind: &str| {
            [("one", kind, true), ("two", LONG_DEVICE, false)]
                .map(|(uid, name, default)| AudioDevice {
                    uid: format!("{kind}-{uid}"),
                    name: DeviceName::Given(name.into()),
                    default,
                    playback: AudioPlayback::Unknown,
                })
                .to_vec()
        };
        Self(vec![AudioEvent::Devices {
            inputs: all("Mic"),
            outputs: all("Out"),
        }])
    }
}

impl Media for Devices {
    fn events(&mut self, report: &mut dyn FnMut(AudioEvent)) {
        self.0.drain(..).for_each(report);
    }
}

/// One run: a language, and names as short or as long as they come.
struct Case {
    language: &'static str,
    zh: bool,
    peer: &'static str,
}

const CASES: [Case; 2] = [
    Case {
        language: "zh-Hans-CN",
        zh: true,
        peer: "夏",
    },
    Case {
        language: "en-US",
        zh: false,
        peer: "Maximiliana Wolfeschlegelstein-H",
    },
];

impl Case {
    fn say(&self, zh: &'static str, en: &'static str) -> &'static str {
        if self.zh { zh } else { en }
    }

    fn tab(&self, zh: &'static str, en: &'static str) -> String {
        format!("role:tab[{}]", self.say(zh, en))
    }
}

/// The least width the app gives its main window.
const LEAST_WIDTH: f32 =
    theme::SIDEBAR_WIDTH + theme::STAGE_MIN + theme::CHAT_WIDTH + theme::CARD_INSET;

fn main_windows() -> [Size<Points>; 2] {
    [
        size(px(LEAST_WIDTH), px(theme::WINDOW_MIN_HEIGHT)),
        size(px(1720.0), px(1080.0)),
    ]
}

fn settings_windows() -> [Size<Points>; 2] {
    [
        size(
            px(theme::SETTINGS_MIN_WIDTH),
            px(theme::SETTINGS_MIN_HEIGHT),
        ),
        size(px(1400.0), px(1000.0)),
    ]
}

/// A view's sides.
#[derive(Clone, Copy, Debug)]
struct Sides {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Sides {
    fn of(app: &Driver, selector: &str) -> Self {
        let (x, y, w, h) = place(app, selector);
        Self {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }

    fn width(self) -> f32 {
        self.right - self.left
    }

    fn middle(self) -> f32 {
        f32::midpoint(self.left, self.right)
    }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.6
}

/// Rule 5: `popup` is in `window`, the margin from each side.
fn stays_in(popup: Sides, window: Size<Points>, what: &str) {
    let m = theme::POPUP_MARGIN - 0.6;
    assert!(
        popup.left >= m
            && popup.top >= m
            && popup.right <= window.width.0 - m
            && popup.bottom <= window.height.0 - m,
        "{what}: {popup:?} in {window:?}"
    );
}

/// Rules 1 and 3: the gap to the key, on the side it is `over` or not, and
/// on the other only where that has no room for it.
fn hangs_on(popup: Sides, key: Sides, over: bool, window: Size<Points>, what: &str) {
    let takes = popup.bottom - popup.top + theme::SPACE_2 + theme::POPUP_MARGIN;
    let has_room = if over {
        key.top >= takes
    } else {
        window.height.0 - key.bottom >= takes
    };
    let gap = if over == has_room {
        key.top - popup.bottom
    } else {
        popup.top - key.bottom
    };
    assert!(near(gap, theme::SPACE_2), "{what}: {popup:?} on {key:?}");
}

/// How the text `words` is cut where it does not fit.
fn cut(app: &Driver, words: &str) -> EllipsizeMode {
    let nodes = app.screen().layout_nodes();
    let text = nodes.iter().find_map(|n| {
        let text = &n.text.as_ref()?.text;
        (text.text == words).then_some(text.ellipsize)
    });
    text.expect(words)
}

/// Gives the popups of the window `selector` is in the whole screen, as the
/// desktops do: what keeps them in the window is the app's then.
fn on_a_screen(app: &Driver, selector: &str) {
    let nodes = app.screen().layout_nodes();
    let screen = Bounds::new(
        point(px(-2000.0), px(-2000.0)),
        size(px(6000.0), px(6000.0)),
    );
    let control = app.engine().control();
    let mut at = app.screen().id(selector).unwrap();
    while let Some(node) = nodes.iter().find(|n| n.id == at) {
        control.set_root_overlay_area(at, Some(screen));
        at = node.parent;
    }
}

/// Opens the menu of `key`, runs `check` over the menu's and the key's
/// sides, and closes it.
fn with_menu(app: &mut Driver, key: &str, what: &str, check: impl Fn(&Driver, Sides, Sides)) {
    app.press(key).unwrap_or_else(|e| panic!("{what}: {e}"));
    until(app, what, |a| a.screen().count("id:menu").unwrap() == 1);
    app.settle();
    check(app, Sides::of(app, "id:menu"), Sides::of(app, key));
    app.press_key("escape").unwrap();
    until(app, "the menu closed", |a| {
        a.screen().count("id:menu").unwrap() == 0
    });
}

fn check_value_menu(app: &mut Driver, which: ValueMenu, key: &str, window: Size<Points>) {
    let what = format!("{which:?} in {window:?}");
    let column = match which {
        ValueMenu::InputDevice | ValueMenu::OutputDevice | ValueMenu::RelayLimit => {
            theme::VALUE_WIDTH
        }
        ValueMenu::VoiceQuality => theme::VALUE_WIDTH_CHANNELS,
        ValueMenu::AudioInput
        | ValueMenu::AudioOutput
        | ValueMenu::ShareQuality
        | ValueMenu::FrameRate
        | ValueMenu::Bitrate => theme::VALUE_WIDTH_POPOVER,
    };
    with_menu(app, key, &what, |app, menu, key| {
        assert!(
            near(menu.left, key.left) && near(menu.right, key.right),
            "{what}: {menu:?} on {key:?}"
        );
        assert!(near(key.width(), column), "{what}: {key:?}, not {column}");
        hangs_on(menu, key, false, window, &what);
        stays_in(menu, window, &what);
        // Nothing in a row, a long name cut, ends past the menu.
        for n in 0..app.count("id:menu-item") {
            let row = Sides::of(app, &format!("id:menu-item >> nth={n}"));
            assert!(row.left > menu.left && row.right < menu.right, "{what}");
        }
        let long = format!("id:menu >> text:{LONG_DEVICE}");
        if app.count(&long) > 0 {
            let text = Sides::of(app, &long);
            assert!(text.right < menu.right, "{what}: {text:?} in {menu:?}");
            assert_eq!(cut(app, LONG_DEVICE), EllipsizeMode::Middle);
        }
    });
}

fn check_action_menu(app: &mut Driver, which: ActionMenu, key: &str, window: Size<Points>) {
    let what = format!("{which:?} in {window:?}");
    with_menu(app, key, &what, |_, menu, key| {
        let wide = menu.width();
        assert!(
            (theme::MENU_MIN_WIDTH - 0.6..=theme::MENU_MAX_WIDTH + 0.6).contains(&wide),
            "{what}: {menu:?}"
        );
        // The edge it shares is the one from which it opens inward, but for
        // the window's own edge.
        let least = theme::POPUP_MARGIN;
        let most = window.width.0 - theme::POPUP_MARGIN;
        if key.middle() < window.width.0 / 2.0 {
            assert!(
                near(menu.left, key.left.max(least)),
                "{what}: {menu:?} on {key:?}"
            );
        } else {
            assert!(
                near(menu.right, key.right.min(most)),
                "{what}: {menu:?} on {key:?}"
            );
        }
        let over = matches!(which, ActionMenu::Status | ActionMenu::Player);
        hangs_on(menu, key, over, window, &what);
        stays_in(menu, window, &what);
    });
}

/// Opens `which` with `key`, checks it, and runs `inside` before it closes.
fn check_popover(
    app: &mut Driver,
    which: Popover,
    key: &str,
    window: Size<Points>,
    inside: impl FnOnce(&mut Driver),
) {
    let what = format!("{which:?} in {window:?}");
    let id = match which {
        Popover::Person => "id:popover",
        Popover::Bot => "id:bot-card",
        Popover::Inbox | Popover::WelcomeInbox => "id:inbox",
        Popover::Network => "id:network",
        Popover::Live => "id:my-live",
        Popover::Audio => "id:audio-settings",
        Popover::Stickers => "id:sticker-picker",
    };
    app.press(key).unwrap_or_else(|e| panic!("{what}: {e}"));
    until(app, &what, |a| a.screen().count(id).unwrap() == 1);
    app.settle();
    let popup = Sides::of(app, id);
    stays_in(popup, window, &what);
    // The screen reader finds the id where it finds the dialog.
    if !matches!(which, Popover::Person | Popover::Bot | Popover::Live) {
        let surface = app.screen().accessibility(Some(id)).unwrap().unwrap();
        assert_eq!(surface.role, Some(AccessibilityRole::Dialog), "{what}");
        assert!(!surface.name.is_empty(), "{what} has no name");
    }
    let key = Sides::of(app, key);
    assert!(
        popup.left <= key.middle() && key.middle() <= popup.right,
        "{what}: {popup:?} on {key:?}"
    );
    inside(app);
    app.press_key("escape").unwrap();
    until(app, "the popover closed", |a| {
        a.screen().count(id).unwrap() == 0
    });
}

/// The app as an admin in 大厅 with devices, a peer who shares and one who
/// does not, and a bot.
struct Room {
    app: Driver,
    video: FakeVideo,
    _others: ([Peer; 2], Extension, tempfile::TempDir),
}

fn room(case: &Case) -> Room {
    let scopes = Scopes(Scopes::PRESENCE.0 | Scopes::CHAT_WRITE.0);
    let bot = Keypair::generate();
    let granted = Some((*bot.public(), "Dice", scopes));
    let (addr, key, admin, invites) = members_only_server_granting(2, granted);
    keep_invites(addr, invites);
    let dirs = tempfile::tempdir().unwrap();
    let dir = |name: &str| dirs.path().join(name);
    let sharer = Peer::sharing(
        &dir("xu"),
        addr,
        key,
        "Xu",
        0,
        FakeVideo::with_layers(3),
        ShareSource::Screen(1),
    );
    let quiet = Peer::join(&dir("quiet"), addr, key, case.peer, 0, false);
    let video = FakeVideo::default();
    let mut app = launch(
        case,
        Config {
            video: Some(std::sync::Arc::new(video.clone())),
            ..config(dir("me"), addr, key, Some(admin))
        },
    );
    let wants = Wants {
        api: 1,
        version: "1.0".into(),
        scopes,
        about: "Rolls dice, and says so where it is asked to".into(),
        commands: Vec::new(),
    };
    let dice = Extension::open_with(addr, key, bot, None, "Dice", wants);
    until(&mut app, "everyone in", |a| {
        a.screen().count("id:tree >> role:button[/^Dice/]").unwrap() == 1
            && a.screen().count(&person(case)).unwrap() == 1
            && a.screen().count(WATCH).unwrap() == 1
    });
    skip_guide(&mut app);
    Room {
        app,
        video,
        _others: ([sharer, quiet], dice, dirs),
    }
}

fn launch(case: &Case, config: Config) -> Driver {
    start_speaking(
        case.language,
        Config {
            media: Some(Box::new(Devices::new())),
            ..config
        },
    )
}

/// The first launch's guide lies over the keys it does not point to.
fn skip_guide(app: &mut Driver) {
    if app.count("id:guide-skip") > 0 {
        app.press("id:guide-skip").unwrap();
    }
}

fn person(case: &Case) -> String {
    format!("id:tree >> role:button[/^{}/]", case.peer)
}

/// The sharer's row in the tree, which starts the watch.
const WATCH: &str = "id:tree >> role:button[/^(观看|Watch )/]";

/// Opens the popover of the share key unless it is open.
fn open_live(app: &mut Driver) {
    if app.count("id:my-live") == 0 {
        app.press("id:share").unwrap();
    }
    app.wait_id("id:my-live");
}

/// The popups of the main window. One of the settings' is the other test's.
#[test]
fn the_main_windows_popups_keep_the_rules() {
    for case in &CASES {
        let mut room = room(case);
        open_chat(&mut room.app);
        let app = &mut room.app;
        on_a_screen(app, "id:server");
        for window in main_windows() {
            app.set_viewport(window).unwrap();
            app.settle();
            for &which in Popover::ALL {
                let key = match which {
                    Popover::Person => person(case),
                    Popover::Bot => "id:tree >> role:button[/^Dice/]".into(),
                    Popover::Inbox => "id:bell".into(),
                    Popover::Network => "id:signal".into(),
                    Popover::Live => "id:share".into(),
                    Popover::Audio => "id:audio".into(),
                    Popover::Stickers => "id:stickers".into(),
                    // `the_first_windows_inbox_stays_in_it` has it.
                    Popover::WelcomeInbox => continue,
                };
                check_popover(app, which, &key, window, |app| {
                    let inside: &[ValueMenu] = match which {
                        Popover::Audio => &[ValueMenu::AudioInput, ValueMenu::AudioOutput],
                        Popover::Live => &[ValueMenu::FrameRate, ValueMenu::Bitrate],
                        _ => &[],
                    };
                    for &menu in inside {
                        check_value_menu(app, menu, &format!("id:{}", menu.id()), window);
                    }
                });
            }
            for (which, key) in [
                (ActionMenu::Server, "id:server"),
                (ActionMenu::Status, "id:dock-avatar"),
            ] {
                check_action_menu(app, which, key, window);
            }
            // Beside the rail, whose keys are too near the edge for a hint
            // over them.
            app.hover("id:add").unwrap();
            let hint = format!("text:{}", case.say("添加服务器", "Add server"));
            until(app, "the hint", |a| a.screen().count(&hint).unwrap() == 1);
            let (hint, add) = (Sides::of(app, &hint), Sides::of(app, "id:add"));
            stays_in(hint, window, "the rail's hint");
            assert!(hint.left > add.right, "{hint:?} beside {add:?}");
            app.hover("id:server").unwrap();
        }
        a_press_beside_the_docks_popover_closes_it(app);
        // With this user's own share big beside the one watched.
        open_live(app);
        app.press("id:start-share").unwrap();
        until(app, "the picker", |_| room.video.picking());
        room.video.answer(Ok(Some(ShareSource::Screen(1))));
        until(app, "the preview", |a| {
            a.screen().count("id:preview").unwrap() == 1
        });
        app.press(WATCH).unwrap();
        until(app, "the watch", |_| room.video.decoded() > 0);
        app.press("id:preview").unwrap();
        app.wait_id("id:preview-more");
        for window in main_windows() {
            app.set_viewport(window).unwrap();
            app.settle();
            open_live(app);
            check_value_menu(app, ValueMenu::ShareQuality, "id:quality", window);
            app.press_key("escape").unwrap();
            app.wait_for_gone("id:my-live", support::drive::WAIT)
                .unwrap();
            point_at_picture(app);
            check_action_menu(app, ActionMenu::Player, "id:more", window);
            check_action_menu(app, ActionMenu::Preview, "id:preview-more", window);
        }
        // The share's own window: as it opens, and as low as the menu asks.
        point_at_picture(app);
        app.press("id:pop-out").unwrap();
        app.wait_id("id:popped");
        on_a_screen(app, "id:player");
        for window in [
            size(px(theme::POP_OUT_WIDTH), px(theme::POP_OUT_HEIGHT)),
            size(px(400.0), px(240.0)),
        ] {
            app.set_viewport(window).unwrap();
            app.settle();
            point_at_picture(app);
            check_action_menu(app, ActionMenu::Player, "id:more", window);
        }
        // On or off alone, not one of a choice.
        point_at_picture(app);
        with_menu(app, "id:more", "the statistics", |app, _, _| {
            assert_eq!(app.count("role:menuitemcheckbox"), 1);
        });
    }
}

/// The rest of the dock is not the key of a popover over it.
fn a_press_beside_the_docks_popover_closes_it(app: &mut Driver) {
    for (key, opens) in [
        ("id:dock-avatar", "id:menu"),
        ("id:own-name", "id:input-device"),
    ] {
        app.press("id:bell").unwrap();
        app.wait_id("id:inbox");
        app.press(key).unwrap();
        app.wait_id(opens);
        app.wait_for_gone("id:inbox", support::drive::WAIT).unwrap();
        if opens == "id:menu" {
            app.press_key("escape").unwrap();
        } else {
            app.press_window_close("settings").unwrap();
        }
        app.wait_for_gone(opens, support::drive::WAIT).unwrap();
    }
}

/// Before there is a server, the inbox opens under the bell at the top.
#[test]
fn the_first_windows_inbox_stays_in_it() {
    for case in &CASES {
        let dirs = tempfile::tempdir().unwrap();
        let mut app = launch(case, support::first_launch(dirs.path().join("me")));
        app.wait_id("id:name");
        until(&mut app, "the guide", |a| {
            a.screen().count("id:guide-skip").unwrap() == 1
        });
        skip_guide(&mut app);
        on_a_screen(&app, "id:bell");
        for window in main_windows() {
            app.set_viewport(window).unwrap();
            app.settle();
            check_popover(&mut app, Popover::WelcomeInbox, "id:bell", window, |_| {});
        }
    }
}

/// Each menu of the settings and the server's settings, and rule 2: on each
/// page the controls end on one line, and nothing passes it.
#[test]
fn the_settings_menus_keep_the_rules() {
    for case in &CASES {
        let mut room = room(case);
        let app = &mut room.app;
        app.press("id:settings").unwrap();
        app.wait_id("role:tab[/^(语音|Voice)$/]");
        on_a_screen(app, "role:tab[/^(语音|Voice)$/]");
        for window in settings_windows() {
            app.set_viewport(window).unwrap();
            app.press(&case.tab("语音", "Voice")).unwrap();
            app.wait_id("id:input-device");
            app.settle();
            for which in [ValueMenu::InputDevice, ValueMenu::OutputDevice] {
                check_value_menu(app, which, &format!("id:{}", which.id()), window);
            }
            let button = Sides::of(app, "id:input-device");
            for id in ["output-device", "mute-key", "deafen-key"] {
                let s = Sides::of(app, &format!("id:{id}"));
                assert!(
                    near(s.left, button.left) && near(s.right, button.right),
                    "{id}: {s:?} in the column of {button:?}"
                );
            }
            app.press(&case.tab("个人资料", "Profile")).unwrap();
            app.wait_id("id:server-names");
            app.settle();
            let (name, status) = (
                Sides::of(app, "id:profile-name"),
                Sides::of(app, "id:status-text"),
            );
            let form = Sides::of(app, "id:server-names");
            assert!(
                near(status.width(), theme::VALUE_WIDTH) && status.right < window.width.0,
                "{status:?} in {window:?}"
            );
            assert!(
                near(name.middle(), f32::midpoint(form.left, form.right)),
                "{name:?} over {form:?}"
            );
            let avatar = "role:button[/(的头像$|^Avatar on )/]";
            if app.count(avatar) == 0 {
                app.press("id:server-names").unwrap();
            }
            app.wait_id(avatar);
            app.settle();
            // Down to it: the smallest window shows the page's top only.
            let below = Sides::of(app, avatar).bottom - window.height.0;
            if below > 0.0 {
                app.wheel(
                    "id:profile-name",
                    point(px(0.0), px(below + theme::SPACE_12)),
                )
                .unwrap();
                app.settle();
            }
            check_action_menu(app, ActionMenu::Avatar, avatar, window);
        }
        app.press_window_close("settings").unwrap();
        app.set_viewport(main_windows()[1]).unwrap();

        app.press("id:server").unwrap();
        app.choose_menu_item(case.say("服务器设置…", "Server settings…"))
            .unwrap();
        app.wait_id("id:server-name");
        on_a_screen(app, "id:server-name");
        for window in settings_windows() {
            app.set_viewport(window).unwrap();
            for &which in ActionMenu::ALL {
                let (tab, key) = match which {
                    ActionMenu::ServerIcon => (
                        case.tab("概览", "Overview"),
                        format!("role:button[{}]", case.say("服务器图标", "Server icon")),
                    ),
                    ActionMenu::ChannelIcon => (
                        case.tab("频道", "Channels"),
                        format!("role:button[{}]", case.say("闲聊的图标", "Icon of 闲聊")),
                    ),
                    ActionMenu::Channel => (
                        case.tab("频道", "Channels"),
                        format!("role:button[{}]", case.say("闲聊，更多", "闲聊, More")),
                    ),
                    ActionMenu::Member => (
                        case.tab("成员", "Members"),
                        format!("role:button[/^{}.*(更多|More)$/]", case.peer),
                    ),
                    // Of the main window, and of the settings above.
                    ActionMenu::Server
                    | ActionMenu::Status
                    | ActionMenu::Player
                    | ActionMenu::Preview
                    | ActionMenu::Avatar => continue,
                };
                app.press(&tab).unwrap();
                app.wait_id(&key);
                app.settle();
                check_action_menu(app, which, &key, window);
            }
            app.press(&case.tab("概览", "Overview")).unwrap();
            app.wait_id("id:relay-limit");
            app.settle();
            check_value_menu(app, ValueMenu::RelayLimit, "id:relay-limit", window);
            app.press(&case.tab("频道", "Channels")).unwrap();
            app.wait_id("id:channel-create");
            app.settle();
            // The first row's and the last's, one with room below it and
            // one that may have none.
            for id in [1, 4] {
                let key = format!("id:voice-quality-{id}");
                check_value_menu(app, ValueMenu::VoiceQuality, &key, window);
            }
            let more = format!("role:button[{}]", case.say("闲聊，更多", "闲聊, More"));
            let (create, more) = (Sides::of(app, "id:channel-create"), Sides::of(app, &more));
            assert!(
                near(create.right, more.right) && create.right < window.width.0,
                "{create:?} under {more:?}"
            );
        }
    }
}

/// The menu has room over its button and not under it: every row shows, at
/// 150%, where the room under it rounds one way or the other by the window's
/// height.
#[test]
fn a_menu_opens_where_it_shows_whole_at_any_height_of_the_window() {
    let device = |n: usize| AudioDevice {
        uid: format!("out-{n}"),
        name: DeviceName::Given(format!("Device {n}")),
        default: n == 0,
        playback: AudioPlayback::Unknown,
    };
    let media = Devices(vec![AudioEvent::Devices {
        inputs: vec![device(0)],
        outputs: (0..6).map(device).collect(),
    }]);
    let (addr, key) = support::server();
    let dirs = tempfile::tempdir().unwrap();
    let mut engine = support::drive::engine(
        Os::Windows,
        Config {
            media: Some(Box::new(media)),
            ..config(
                dirs.path().join("me"),
                addr,
                key,
                Some(support::invite(addr)),
            )
        },
    );
    engine.environment.pixel_ratio = 1.5;
    let mut app = Driver::launch(engine);
    app.wait_id("id:audio");
    skip_guide(&mut app);
    on_a_screen(&app, "id:server");
    for pixels in [1180.0, 1181.0, 1182.0, 1183.0] {
        let window = size(px(LEAST_WIDTH), px(pixels / 1.5));
        app.set_viewport(window).unwrap();
        app.settle();
        app.press("id:audio").unwrap();
        app.wait_id("id:audio-output");
        app.settle();
        let what = format!("{pixels} pixels high");
        with_menu(&mut app, "id:audio-output", &what, |app, menu, key| {
            let last = app.count("id:menu-item") - 1;
            let last = Sides::of(app, &format!("id:menu-item >> nth={last}"));
            assert!(last.bottom < menu.bottom, "{what}: {last:?} in {menu:?}");
            hangs_on(menu, key, false, window, &what);
            stays_in(menu, window, &what);
        });
        app.press_key("escape").unwrap();
        app.wait_for_gone("id:audio-settings", support::drive::WAIT)
            .unwrap();
    }
}
