//! The phone app's flows on NSH's headless driver, against local servers
//! with people in them: first launch, join, the mic, sound off from the
//! call bar, chat, a picture, the avatar, one person's volume,
//! watching a share and its volume, sharing the screen and the camera,
//! switching servers, leaving, older messages, an admin's channels,
//! moves and bans, a server joined by its address, one trusted again, an
//! admin's server menu and settings, and the server's extensions and bots.
//! Everything is found the way assistive technology finds it, and each
//! flow names its id in `howl_ui::flows`.

#[path = "../../../tests/hidden_drop.rs"]
mod hidden;
mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use howl_client::harness::{Dying, Extension, Wants, with_art};
use howl_client::{
    Action, AudioDevice, AudioError, AudioEvent, CallControl, Choice, Client, Cue, DeviceName,
    Game, Lens, Media, ShareKind, ShareSource, host_of,
};
use howl_mobile::{App, Config, configure};
use howl_ui::invite::Invite;
use howl_ui::media::{Shows, screen_view};
use howl_ui::{flows, strings};
use nsh_core::notifications::{NotificationCommand, NotificationEvent};
use nsh_core::platform::{Environment, Languages, Lifecycle, Locale, Os};
use nsh_core::prelude::*;
use nsh_core::{Checked, PayloadValue};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::{DialogAnswer, DragOptions, Headless, TouchAction, TouchPointer};
use support::video::FakeVideo;
use support::{
    Peer, Pipe, System, admin_bot_server, admin_server, bot_server, crowded_server,
    extension_server, id_of, join_by_address, open_server, server, staffed_server,
    stoppable_server, without_udp,
};

const WAIT: Duration = Duration::from_secs(10);

/// What the microphone hook gives: the system's answer, when it comes.
type MicAsk = std::pin::Pin<Box<dyn std::future::Future<Output = howl_mobile::MicAnswer>>>;

/// One app at a time: `configure` and the camera and microphone hooks are
/// per process. The app's core is per thread (`thread_local!` in howl-ui),
/// so it stays with the thread that launched the app.
static ONE_APP: Mutex<()> = Mutex::new(());

/// Set in the process a test runs alone in.
const ALONE: &str = "HOWL_UI_ALONE";

#[derive(Clone, Debug)]
struct Node {
    role: Option<AccessibilityRole>,
    name: String,
    selected: bool,
    disabled: bool,
    checked: Option<Checked>,
    pressed: Option<Checked>,
    value: Option<String>,
}

/// Every node of the screen's accessibility tree, flattened.
fn nodes(app: &Headless) -> Vec<Node> {
    let mut out = Vec::new();
    let mut stack: Vec<_> = app
        .screen()
        .accessibility(None)
        .unwrap()
        .into_iter()
        .collect();
    while let Some(n) = stack.pop() {
        out.push(Node {
            role: n.role,
            name: n.name.clone(),
            selected: n.selected,
            disabled: n.disabled,
            checked: n.checked,
            pressed: n.pressed,
            value: n.value.clone(),
        });
        stack.extend(n.children);
    }
    out
}

fn named(app: &Headless, name: &str) -> Option<Node> {
    nodes(app).into_iter().find(|n| n.name == name)
}

fn until(app: &mut Headless, what: &str, done: impl Fn(&Headless) -> bool) {
    let deadline = std::time::Instant::now() + WAIT;
    while !done(app) {
        if std::time::Instant::now() > deadline {
            let tree: Vec<_> = nodes(app)
                .into_iter()
                .filter(|n| n.role.is_some() || !n.name.is_empty())
                .collect();
            let ids: Vec<_> = app
                .screen()
                .layout_nodes()
                .into_iter()
                .filter_map(|n| n.test_id)
                .collect();
            panic!("{what} never happened; ids {ids:?}; the tree: {tree:#?}");
        }
        app.wait(Duration::from_millis(50)).unwrap();
    }
}

/// Whether what the app holds of the system by the view `id`, which has
/// no size and so is on no screen, is held.
fn held(app: &Headless, id: &str) -> bool {
    let nodes = app.screen().layout_nodes();
    nodes.iter().any(|n| n.test_id.as_deref() == Some(id))
}

/// The pages pushed over the root, by their ids.
const PAGES: [&str; 12] = [
    "id:page-watch",
    "id:page-chat",
    "id:page-channel",
    "id:page-inbox",
    "id:page-me",
    "id:page-me-identity",
    "id:page-settings",
    "id:page-settings-voice",
    "id:page-settings-notifications",
    "id:page-settings-look",
    "id:page-settings-language",
    "id:page-settings-update",
];

/// Shows the root, the rail and the channel tree of the server shown:
/// back past the pages over it.
fn to_channels(app: &mut Headless) {
    until(app, "the root", |a| {
        a.screen().count("id:page-home").unwrap() > 0
            || PAGES.iter().any(|p| a.screen().count(p).unwrap() > 0)
    });
    for _ in 0..8 {
        if PAGES.iter().any(|p| app.screen().count(p).unwrap() > 0) {
            app.back().unwrap();
        } else {
            return;
        }
        app.wait(Duration::from_millis(50)).unwrap();
    }
    panic!("the channel list never showed");
}

/// Shows the rail: a mark per saved server, on the root.
fn to_servers(app: &mut Headless) {
    to_channels(app);
}

/// Opens 我 from the dock.
fn open_me(app: &mut Headless) {
    to_channels(app);
    app.press("id:dock-me").unwrap();
    app.wait_for_within("id:page-me", WAIT).unwrap();
}

/// Opens 个人资料 through 我.
fn open_profile(app: &mut Headless) {
    open_me(app);
    app.press("id:me-identity").unwrap();
    app.wait_for_within("id:page-me-identity", WAIT).unwrap();
}

/// Opens 设置 from the dock's gear.
fn open_settings(app: &mut Headless) {
    to_channels(app);
    app.press("id:dock-settings").unwrap();
    app.wait_for_within("id:page-settings", WAIT).unwrap();
}

/// Opens the setting at `row` through 设置.
fn open_setting(app: &mut Headless, row: &str) {
    open_settings(app);
    app.press(&format!("id:{row}")).unwrap();
    app.wait_for_within(&format!("id:page-{row}"), WAIT)
        .unwrap();
}

/// Opens 通知 from the dock's bell.
fn open_inbox(app: &mut Headless) {
    to_channels(app);
    app.press("id:dock-inbox").unwrap();
    app.wait_for_within("id:page-inbox", WAIT).unwrap();
}

/// Opens the room page of this user's channel from the channel list.
fn open_my_channel(app: &mut Headless) {
    if app.screen().count("id:page-channel").unwrap() > 0 {
        return;
    }
    if app.screen().count("id:page-home").unwrap() == 0 {
        to_channels(app);
    }
    // The rail's mark of the server in view is selected too.
    let mine = |a: &Headless| {
        let marks = rail_names(a);
        nodes(a).into_iter().find(|n| {
            n.role == Some(AccessibilityRole::Button) && n.selected && !marks.contains(&n.name)
        })
    };
    // A page going back still covers the row for a moment, and a message
    // may rename the row meanwhile.
    let deadline = std::time::Instant::now() + WAIT;
    loop {
        until(app, "this user's channel", |a| mine(a).is_some());
        let row = mine(app).unwrap().name;
        match app.press(&format!("role:button[{row}]")) {
            Ok(()) => break,
            Err(e) => assert!(std::time::Instant::now() < deadline, "{e}"),
        }
        app.wait(Duration::from_millis(50)).unwrap();
    }
    app.wait_for_within("id:page-channel", WAIT).unwrap();
}

/// Shows the chat page of this user's channel, over its room page.
fn open_chat(app: &mut Headless) {
    if app.screen().count("id:page-chat").unwrap() > 0 {
        return;
    }
    open_my_channel(app);
    app.press("id:open-chat").unwrap();
    app.wait_for_within("id:page-chat", WAIT).unwrap();
}

/// Chooses `label` in the server menu of the card's title.
fn server_menu(app: &mut Headless, label: &str) {
    let id = match label {
        "邀请链接…" => "invites".to_owned(),
        "服务器设置…" => "settings".to_owned(),
        "成员" => "members".to_owned(),
        "移除服务器" => "remove-server".to_owned(),
        "复制管理员邀请链接" => "admin-invite".to_owned(),
        _ => panic!("the server menu has no {label}"),
    };
    to_channels(app);
    until(app, "the server menu", |a| {
        a.screen().enabled("id:server-menu").unwrap()
    });
    choose(app, "id:server-menu", &id);
    app.wait(Duration::from_millis(50)).unwrap();
}

/// Copies a new member's invite link of the shown server with the card's
/// invite key.
fn copy_invite(app: &mut Headless) {
    to_channels(app);
    app.wait_for_within("id:home-invite", WAIT).unwrap();
    app.press("id:home-invite").unwrap();
}

/// The system's menu of the menu key `selector` names, or of the one
/// around it; `None` where it offers no menu.
fn menu_of(app: &Headless, selector: &str) -> Option<nsh_core::NodeId> {
    let at = app.screen().id(selector).expect(selector);
    let nodes = app.screen().layout_nodes();
    let native = |parent| {
        nodes
            .iter()
            .find(|n| n.parent == parent && n.kind == nsh_core::ViewKind::Native)
    };
    let around = nodes.iter().find(|n| n.id == at).map(|n| n.parent);
    native(at).or_else(|| around.and_then(native)).map(|n| n.id)
}

/// Chooses `choice` in the system's menu of the menu key `selector`
/// names, or of the one around it: dispatches the native `select` event
/// UIKit's `UIMenu` or Android's popup menu sends.
fn choose(app: &mut Headless, selector: &str, choice: &str) {
    let native_id = menu_of(app, selector).expect("a menu key");
    app.engine().control().dispatch_event(
        native_id,
        nsh_core::EventKind::NativeEvent,
        nsh_core::EventPayload::Native {
            name: "select".into(),
            data: nsh_core::JsonValue::from(choice),
        },
    );
}

/// Chooses `choice` in the menu a long press on what `selector` names
/// opens: the system's context menu beside it, as UIKit's
/// `UIContextMenuInteraction` or Android's popup sends.
fn choose_held(app: &mut Headless, selector: &str, choice: &str) {
    let menu = held_menu(app, selector);
    app.engine().control().dispatch_event(
        menu,
        nsh_core::EventKind::NativeEvent,
        nsh_core::EventPayload::Native {
            name: "select".into(),
            data: nsh_core::JsonValue::from(choice),
        },
    );
}

/// The native view of the menu a long press on what `selector` names
/// opens.
fn held_menu(app: &Headless, selector: &str) -> nsh_core::NodeId {
    let at = app.screen().id(selector).expect(selector);
    let nodes = app.screen().layout_nodes();
    let parent = |id| nodes.iter().find(|n| n.id == id).map(|n| n.parent);
    let inside = |mut id, top| loop {
        if id == top {
            return true;
        }
        match parent(id) {
            Some(p) if p != id => id = p,
            _ => return false,
        }
    };
    // The nearest view around the trigger that holds the menu's native
    // component.
    let mut up = at;
    loop {
        let native = nodes
            .iter()
            .find(|n| n.kind == nsh_core::ViewKind::Native && inside(n.id, up));
        if let Some(menu) = native {
            return menu.id;
        }
        let next = parent(up).expect("a context menu");
        assert_ne!(next, up, "a context menu");
        up = next;
    }
}

/// One item of a system menu, as the user sees it: its label, a
/// submenu's after the submenu's (`帧率 > 30 fps`); a section's in place.
#[derive(Clone, Debug, PartialEq)]
struct Item {
    label: String,
    id: String,
    checked: Option<bool>,
    destructive: bool,
    disabled: bool,
}

/// The items and the words of each system menu as the app last gave
/// them, by the native view that shows the menu and the prop's name.
/// The words are the native button's: the one element screen readers
/// reach on the key.
#[derive(Clone, Default)]
struct Menus(
    Arc<Mutex<std::collections::HashMap<(nsh_core::NodeId, &'static str), nsh_core::JsonValue>>>,
);

impl Menus {
    /// Starts keeping the menus `app` gives from now on.
    fn keep(app: &mut Headless) -> Menus {
        let menus = Menus::default();
        let kept = menus.0.clone();
        app.observe(move |_, batch| {
            for item in &batch.items {
                let nsh_core::MountItem::ComponentProps { id, props } = item else {
                    continue;
                };
                for (name, value) in props {
                    let Some(name) = ["items", "title", "accessibilityLabel"]
                        .into_iter()
                        .find(|n| *n == &**name)
                    else {
                        continue;
                    };
                    let mut kept = kept.lock().unwrap();
                    match value {
                        Some(v) => kept.insert((*id, name), v.clone()),
                        None => kept.remove(&(*id, name)),
                    };
                }
            }
        });
        menus
    }

    /// The prop `name` of the native view of the menu key `selector`
    /// names.
    fn prop(
        &self,
        app: &Headless,
        selector: &str,
        name: &'static str,
    ) -> Option<nsh_core::JsonValue> {
        let at = app.screen().id(selector).ok()?;
        let nodes = app.screen().layout_nodes();
        let native = nodes
            .iter()
            .find(|n| n.parent == at && n.kind == nsh_core::ViewKind::Native)?;
        self.0.lock().unwrap().get(&(native.id, name)).cloned()
    }

    /// What screen readers say for the menu key `selector` names.
    fn label(&self, app: &Headless, selector: &str) -> Option<String> {
        self.prop(app, selector, "accessibilityLabel")?
            .as_str()
            .map(str::to_owned)
    }

    /// The items of the menu of the menu key `selector` names.
    fn of(&self, app: &Headless, selector: &str) -> Vec<Item> {
        let mut out = Vec::new();
        if let Some(items) = self.prop(app, selector, "items") {
            flatten(&items, "", &mut out);
        }
        out
    }

    /// The title and the items of the menu a long press on what
    /// `selector` names opens.
    fn held(&self, app: &Headless, selector: &str) -> (Option<String>, Vec<Item>) {
        let menu = held_menu(app, selector);
        let kept = self.0.lock().unwrap();
        let title = kept.get(&(menu, "title")).and_then(|t| t.as_str());
        let mut out = Vec::new();
        if let Some(items) = kept.get(&(menu, "items")) {
            flatten(items, "", &mut out);
        }
        (title.map(str::to_owned), out)
    }
}

fn flatten(items: &nsh_core::JsonValue, prefix: &str, out: &mut Vec<Item>) {
    for item in items.as_array().into_iter().flatten() {
        let text = |k: &str| item[k].as_str().unwrap_or_default().to_owned();
        let label = text("label");
        if let Some(inner) = item.get("items") {
            let inline = item["inline"].as_bool() == Some(true);
            let prefix = if inline {
                prefix.to_owned()
            } else {
                format!("{prefix}{label} > ")
            };
            flatten(inner, &prefix, out);
            continue;
        }
        out.push(Item {
            label: format!("{prefix}{label}"),
            id: text("id"),
            checked: item["checked"].as_bool(),
            destructive: item["destructive"].as_bool() == Some(true),
            disabled: item["disabled"].as_bool() == Some(true),
        });
    }
}

/// The labels of `items` that are checked.
fn checked(items: &[Item]) -> Vec<&str> {
    (items.iter())
        .filter(|i| i.checked == Some(true))
        .map(|i| i.label.as_str())
        .collect()
}

fn labels(items: &[Item]) -> Vec<&str> {
    items.iter().map(|i| i.label.as_str()).collect()
}

fn choose_failed_menu(app: &mut Headless, choice: &str) {
    choose(app, "id:failed", choice);
}

/// Waits until the app put the caret at `at` of the field in view, with the
/// focus, as 回复 and a bot card's command do a frame after they show.
/// `settle` does not wait for a frame that a busy machine draws late, and a
/// key typed while the caret is on its way to the field ends up after it.
fn caret_put(app: &mut Headless, at: u32) {
    let caret = nsh_core::Command::SetSelection { start: at, end: at };
    until(app, "the caret in the field", |a| a.screen().sent(&caret));
}

fn input_role(app: &Headless, selector: &str) -> Option<AccessibilityRole> {
    let label = match selector {
        "id:name" => "名字",
        "id:invite" => "地址",
        "id:message" => "发消息",
        _ => selector,
    };
    named(app, label).and_then(|n| n.role)
}
fn pressed(app: &Headless, name: &str) -> Option<Checked> {
    named(app, name).and_then(|n| n.pressed)
}

fn place(app: &Headless, selector: &str) -> (f32, f32, f32, f32) {
    let b = app
        .screen()
        .layout(selector)
        .unwrap()
        .expect(selector)
        .bounds;
    (b.origin.x.0, b.origin.y.0, b.size.width.0, b.size.height.0)
}

#[path = "../../../tests/guide.rs"]
mod guide;
use guide::{guide_clear, points_to};

/// Taps the watch badge `badge` on the channel list. The call's float
/// starts in the top right corner, over the first rows' badges, so the
/// user drags it to the bottom left corner first when it covers the badge.
fn watch_from_list(app: &mut Headless, badge: &str) {
    let selector = format!("role:button[{badge}]");
    let covers = |a: &Headless| {
        a.count("id:float") == 1 && {
            let (x, y, w, h) = place(a, "id:float");
            let (left, top, cw, ch) = place(a, &selector);
            x < left + cw && left < x + w && y < top + ch && top < y + h
        }
    };
    if covers(app) {
        let (_, _, width, height) = place(app, "id:page-home");
        app.drag(
            "id:float",
            Point::new(px(-width / 2.0), px(height / 2.0)),
            DragOptions::default(),
        )
        .unwrap();
        until(app, "the float clear of the badge", |a| !covers(a));
    }
    app.tap(&selector);
}

/// From the watch page back to the channel's, with the watch in its tile.
fn to_tile(app: &mut Headless) {
    app.back().unwrap();
    until(app, "the watch in its tile", |a| {
        a.count("id:page-watch") == 0 && a.count("id:share-view") == 1
    });
}

/// A photo as the system's picker gives it: a small real PNG.
fn photo() -> nsh_core::picker::PickedFile {
    let pixels =
        image::RgbImage::from_fn(64, 48, |x, y| image::Rgb([x as u8 * 4, y as u8 * 5, 90]));
    let mut png = std::io::Cursor::new(Vec::new());
    pixels.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let data = nsh_core::ImageData::from(png.into_inner());
    nsh_core::picker::PickedFile::new("IMG_0042.png", "image/png", data)
}

/// A file that says it is a picture and is none.
fn broken() -> nsh_core::picker::PickedFile {
    let data = nsh_core::ImageData::from(b"not a picture".to_vec());
    nsh_core::picker::PickedFile::new("broken.png", "image/png", data)
}

/// Starts the app on `os` as a new user named 林舟 and joins the server of
/// `link` from the first-launch screen.
fn enter(os: Os, dir: &std::path::Path, link: &str) -> Headless {
    let mut app = start(os, dir);
    welcome(&mut app, link);
    app
}

fn shows_destination(app: &Headless, link: &str) -> bool {
    let addr = Invite::parse(link).unwrap().addr;
    app.screen().shows(&addr) && app.screen().input_text("id:invite").unwrap() == Some(link)
}

/// Joins the server of `link` from the first-launch screen as 林舟.
fn welcome(app: &mut Headless, link: &str) {
    welcome_by(app, link, "加入", "粘贴");
}

/// `welcome` in a language that calls its two buttons `join` and `paste`.
fn welcome_by(app: &mut Headless, link: &str, join: &str, paste: &str) {
    let join = format!("role:button[{join}]");
    app.wait_for_within(&join, WAIT).unwrap();
    app.type_text("id:name", "林舟").unwrap();
    app.set_clipboard(Some(link.to_owned()));
    app.press(&format!("role:button[{paste}]")).unwrap();
    until(app, "the link pasted", |a| shows_destination(a, link));
    app.press(&join).unwrap();
    until(app, "the room", |a| named(a, "大厅").is_some());
}

fn start(os: Os, dir: &std::path::Path) -> Headless {
    boot(os, dir, Device::default())
}

/// `start` on a device with `video`, or with none.
fn launch(os: Os, dir: &std::path::Path, video: Option<FakeVideo>) -> Headless {
    boot(
        os,
        dir,
        Device {
            video,
            ..Device::default()
        },
    )
}

/// `start` on `media`.
fn start_on(os: Os, dir: &std::path::Path, media: Box<dyn Media>) -> Headless {
    boot(
        os,
        dir,
        Device {
            media,
            ..Device::default()
        },
    )
}

/// `start`, as the system starts the app to open `link`.
fn start_with_link(os: Os, dir: &std::path::Path, link: &str) -> Headless {
    let engine = engine(os, dir, Device::default());
    Headless::start_with_link(engine, link).unwrap()
}

/// The phone a test starts the app on.
struct Device {
    /// The software keyboard's height.
    keyboard: f32,
    /// The height of the system's bar under the app, as Android's
    /// three-button navigation.
    bottom_bar: f32,
    media: Box<dyn Media>,
    /// The device's video, or none.
    video: Option<FakeVideo>,
    /// Whether the system opens Howl's page in its settings.
    app_settings: bool,
    /// The system's language, a BCP 47 tag.
    language: &'static str,
}

impl Default for Device {
    fn default() -> Self {
        Device {
            keyboard: 0.0,
            bottom_bar: 0.0,
            media: Box::new(howl_ui::media::Silent::default()),
            video: Some(FakeVideo::phone()),
            app_settings: true,
            language: "zh-Hans-CN",
        }
    }
}

fn boot(os: Os, dir: &std::path::Path, device: Device) -> Headless {
    Headless::start(engine(os, dir, device)).unwrap()
}

/// The app on `device`, with the links nsh.json claims, as the packages'
/// generated root has them.
fn engine(os: Os, dir: &std::path::Path, device: Device) -> EngineConfig {
    configure(Config {
        dir: dir.into(),
        media: Some(device.media),
        video: device
            .video
            .map(|v| Arc::new(v) as Arc<dyn howl_client::Video>),
        check_updates: false,
    });
    let root = Root::of::<App>().links_json(include_str!("../nsh.json"));
    let mut config = EngineConfig {
        viewport: if os == Os::Ios {
            size(px(390.0), px(844.0))
        } else {
            size(px(412.0), px(915.0))
        },
        // Its fake share sheet stands in for the system's.
        ui_sets: vec![nsh_extra::registry()],
        ..EngineConfig::new(root)
    };
    config.environment.os = os;
    config.environment.keyboard_height = Points(device.keyboard);
    let locale = Locale::parse(device.language).expect(device.language);
    config.environment.locale = locale;
    config.environment.locale_settings.languages = Languages::one(locale);
    config.environment.safe_area.bottom = Points(device.bottom_bar);
    config.environment.app_settings = device.app_settings;
    config
}

trait DriveExt {
    fn wait_id(&mut self, selector: &str);
    fn wait_gone(&mut self, selector: &str);
    fn count(&self, selector: &str) -> usize;
    fn tap(&mut self, selector: &str);
    fn tick(&mut self, ms: u64);
}

impl DriveExt for Headless {
    fn wait_id(&mut self, selector: &str) {
        self.wait_for_within(selector, WAIT).unwrap();
    }

    fn wait_gone(&mut self, selector: &str) {
        self.wait_for_gone(selector, WAIT).unwrap();
    }

    fn count(&self, selector: &str) -> usize {
        self.screen().count(selector).unwrap()
    }

    fn tap(&mut self, selector: &str) {
        self.press(selector).unwrap();
    }

    fn tick(&mut self, ms: u64) {
        self.wait(Duration::from_millis(ms)).unwrap();
    }
}

/// Holds the process's one app for the calling test. A test that runs
/// beside others runs again alone, in a process of its own, so the tests
/// run side by side; `None` means it passed there. libtest names each
/// test's thread after the test, also with `--test-threads=1`, so every
/// test starts that process. A test in that process takes the lock, as
/// does one on a thread named `main`, where libtest runs a test when it
/// cannot start a thread. The parent prints the child's log, so libtest
/// shows it on a failure or with `--nocapture`.
fn own_app() -> Option<std::sync::MutexGuard<'static, ()>> {
    let current = std::thread::current();
    match current.name() {
        Some(name) if name != "main" && std::env::var_os(ALONE).is_none() => {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([name, "--exact", "--include-ignored", "--test-threads=1"])
                .env(ALONE, "1")
                .output()
                .unwrap();
            let log = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
            print!("{log}");
            // A name the filter missed would pass with no test run.
            assert!(
                out.status.success() && log.contains("test result: ok. 1 passed"),
                "{name} failed alone; its log is above"
            );
            None
        }
        _ => Some(ONE_APP.lock().unwrap_or_else(|e| e.into_inner())),
    }
}

fn both_os(mut f: impl FnMut(Os, &std::path::Path)) {
    let Some(_one) = own_app() else { return };
    for os in [Os::Ios, Os::Android] {
        let dirs = tempfile::tempdir().unwrap();
        f(os, dirs.path());
    }
}

fn both_room(mut f: impl FnMut(Os, Headless, &str, &std::path::Path)) {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let app = enter(os, &dir.join("me"), &link);
        f(os, app, &link, dir);
    });
}

/// Runs every flow on `os`; returns the ids it covered, in order.
fn flows(os: Os) -> Vec<&'static str> {
    let mut covered = Vec::new();
    let (hangzhou, _) = server("杭州");
    let (weekend, _) = server("周末车队");
    let dirs = tempfile::tempdir().unwrap();
    let peer = |name: &str, link: &str, channel, talking| {
        Peer::join(&dirs.path().join(name), link, name, channel, talking)
    };
    let _peers = [
        peer("阿岚", &hangzhou, 0, true),
        peer("Bob", &hangzhou, 0, false),
        Peer::sharing(&dirs.path().join("老许"), &hangzhou, "老许", 1),
        peer("小周", &weekend, 0, false),
    ];
    _peers[1].client.act(Action::SetMuted(true));
    let video = FakeVideo::phone();
    let mut app = launch(os, &dirs.path().join("me"), Some(video.clone()));
    let menus = Menus::keep(&mut app);

    covered.push(flows::FIRST_LAUNCH);
    app.wait_id("role:button[加入]");
    app.type_text("id:name", "林舟").unwrap();
    app.set_clipboard(Some(hangzhou.clone()));
    app.tap("role:button[粘贴]");
    until(&mut app, "the link pasted", |a| {
        shows_destination(a, &hangzhou)
    });
    assert!(!held(&app, "call-volume-keys"), "{os:?}: no call yet");
    app.tap("role:button[加入]");
    until(&mut app, "the room", |a| {
        named(a, "大厅").is_some()
            && named(a, "阿岚，正在说话").is_some()
            && named(a, "Bob，已闭麦").is_some()
    });
    // Every member sees the server's version, last, where no one chooses it.
    let version = strings::server_version(howl_client::VERSION);
    let last = menus.of(&app, "id:server-menu").pop();
    assert!(
        last.as_ref()
            .is_some_and(|v| v.label == version && v.disabled && v.id == "version"),
        "{os:?}: {last:?}"
    );

    // A tap on a channel moves this user there and opens its page.
    covered.push(flows::JOIN);
    app.tap("role:button[游戏开黑]");
    until(&mut app, "the join", |a| {
        a.count("id:page-channel") == 1
            && named(a, "老许").is_some()
            && named(a, "林舟（你）").is_some()
    });

    // The room page's title says the latency and opens 网络: the latency
    // now with its grade, the span's numbers and the server's address.
    // 1 小时 switches the span; the close closes the sheet.
    covered.push(flows::NETWORK);
    until(&mut app, "the latency in the title", |a| {
        let title = room_title(a);
        title.starts_with("游戏开黑，延迟 ") && title.ends_with(" ms")
    });
    app.tap("id:room-title");
    let address = howl_ui::invite::Invite::parse(&hangzhou).unwrap().addr;
    let stat = |a: &Headless, name: &str, unit: &str| {
        nodes(a)
            .iter()
            .any(|n| n.name.starts_with(&format!("{name}，")) && n.name.ends_with(unit))
    };
    until(&mut app, "the network sheet", |a| {
        let now = a.screen().accessibility(Some("id:net-now")).ok().flatten();
        let now = now.map(|n| n.name).unwrap_or_default();
        now.starts_with("延迟 ")
            && now.contains(" ms，良好")
            && stat(a, "平均延迟", " ms")
            && stat(a, "抖动", " ms")
            && stat(a, "丢包", " %")
            && named(a, "重连，0 次").is_some()
            && named(a, &format!("服务器，{address}")).is_some()
            && nodes(a).iter().any(|n| {
                n.role == Some(AccessibilityRole::Image) && n.name.starts_with("近期：平均延迟 ")
            })
    });
    let span = |a: &Headless, name: &str| {
        nodes(a)
            .into_iter()
            .find(|n| n.role == Some(AccessibilityRole::Radio) && n.name == name)
            .and_then(|n| n.checked)
    };
    assert_eq!(span(&app, "10 分钟"), Some(Checked::True), "{os:?}");
    app.tap("role:radio[1 小时]");
    until(&mut app, "the hour's span", |a| {
        span(a, "1 小时") == Some(Checked::True) && span(a, "10 分钟") == Some(Checked::False)
    });
    app.tap("role:button[关闭]");
    until(&mut app, "the network sheet closed", |a| {
        a.count("id:page-network") == 0 && a.count("id:page-channel") == 1
    });

    // The mic says what a tap does; the button keeps its place.
    covered.push(flows::MUTE);
    assert_eq!(pressed(&app, "闭麦"), Some(Checked::False));
    let mic = place(&app, "id:mic");
    app.tap("role:button[闭麦]");
    until(&mut app, "the mic off", |a| {
        pressed(a, "取消闭麦") == Some(Checked::True) && named(a, "林舟（你），已闭麦").is_some()
    });
    assert_eq!(place(&app, "id:mic"), mic, "the mic keeps its place");
    app.tap("role:button[取消闭麦]");
    until(&mut app, "the mic on", |a| {
        pressed(a, "闭麦") == Some(Checked::False)
    });

    // Sound off from the bar's own button. A tap on the mic brings back
    // the sound and the mic, even one muted before, as on the desktop;
    // 打开声音 brings back the sound alone.
    covered.push(flows::SOUND_OFF);
    let sound_off = |a: &Headless| named(a, "林舟（你），已关闭声音").is_some();
    app.tap("role:button[闭麦]");
    until(&mut app, "the mic off first", |a| {
        pressed(a, "取消闭麦") == Some(Checked::True)
    });
    app.tap("role:button[关闭声音]");
    until(&mut app, "the sound off", sound_off);
    assert_eq!(pressed(&app, "取消闭麦"), Some(Checked::True));
    app.tap("role:button[取消闭麦]");
    until(&mut app, "the sound and the mic on by tap", |a| {
        pressed(a, "闭麦") == Some(Checked::False) && !sound_off(a)
    });
    app.tap("role:button[关闭声音]");
    until(&mut app, "the sound off again", sound_off);
    app.tap("role:button[打开声音]");
    until(&mut app, "the sound on", |a| {
        pressed(a, "闭麦") == Some(Checked::False)
    });

    // One person's volume, for this user only: slider step persists and is
    // described by the dB label.
    covered.push(flows::PERSON_VOLUME);
    app.tap("role:button[老许]");
    until(&mut app, "the volume", |a| {
        nodes(a)
            .iter()
            .any(|n| n.role == Some(AccessibilityRole::Adjustable) && n.name == "老许的音量")
    });
    assert!(
        app.screen()
            .accessibility_described_by("role:adjustable[老许的音量]")
            .unwrap()
            .is_some(),
        "{os:?}: the slider names its dB text"
    );
    let slider = app.screen().id("role:adjustable[老许的音量]").unwrap();
    app.engine().control().dispatch_event(
        slider,
        nsh_core::EventKind::AccessibilityAction,
        nsh_core::EventPayload::Map(vec![(
            "actionName",
            nsh_core::PayloadValue::Str("increment".into()),
        )]),
    );
    until(&mut app, "the volume raised", |a| a.screen().shows("+1 dB"));
    app.tap("role:switch[只对我静音]");
    until(&mut app, "the mute for me", |a| {
        nodes(a).iter().any(|n| {
            n.role == Some(AccessibilityRole::Switch)
                && n.name == "只对我静音"
                && n.checked == Some(Checked::True)
        })
    });
    app.back().unwrap();
    until(&mut app, "the volume closed", |a| {
        named(a, "老许的音量").is_none()
    });
    app.tap("role:button[老许]");
    until(&mut app, "the volume kept", |a| a.screen().shows("+1 dB"));
    app.back().unwrap();
    until(&mut app, "the volume closed again", |a| {
        named(a, "老许的音量").is_none()
    });

    // 老许's tile shows a picture of his share before anyone watches it.
    covered.push(flows::SHARE_PICTURE);
    until(&mut app, "the picture", |a| a.count("id:share-still") == 1);

    // 观看 on 老许's tile opens his share's page at once. Back leaves it in
    // its tile, with the call bar where it was; the tile's close button
    // ends the watch.
    covered.push(flows::WATCH);
    let bar = place(&app, "id:call");
    app.tap("id:watch");
    app.wait_id("id:page-watch");
    until(&mut app, "the share", |_| video.decoded() > 0);
    to_tile(&mut app);
    assert_eq!(place(&app, "id:call"), bar, "the call bar keeps its place");
    app.tap("id:stop-watching");
    until(&mut app, "the tile again", |a| {
        a.count("id:share-view") == 0 && a.count("id:watch") == 1
    });

    // 更多 on the watch page offers 观看画质 for a share of three layers,
    // 自动 checked and naming what comes; a layer chosen is checked.
    covered.push(flows::WATCH_QUALITY);
    app.tap("id:watch");
    app.wait_id("id:page-watch");
    let more = |a: &Headless| menus.of(a, "id:more");
    until(&mut app, "two layers offered", |a| {
        let items = more(a);
        labels(&items)[1..] == ["观看画质 > 1080p", "观看画质 > 720p", "统计信息"]
            && items[0].label.starts_with("观看画质 > 自动（")
            && checked(&items) == [items[0].label.as_str()]
    });
    choose(&mut app, "id:more", "layer-1");
    until(&mut app, "720p chosen", |a| {
        let items = more(a);
        checked(&items) == ["观看画质 > 720p"] && items[0].label == "观看画质 > 自动"
    });

    // 统计信息 puts the plate over the watch, with what comes: the layer
    // chosen, the path, and the charts. The tile's picture has none.
    covered.push(flows::STATS);
    assert_eq!(app.count("id:stats"), 0, "{os:?}");
    choose(&mut app, "id:more", "stats");
    until(&mut app, "the plate", |a| {
        a.count("id:stats") == 1
            && checked(&more(a)).contains(&"统计信息")
            && a.screen().shows("1280×720")
            && a.screen().shows("720p")
            && a.screen().shows("IPv6 直连")
            && a.screen().shows("帧率")
            && a.screen().shows("码率")
    });
    app.back().unwrap();
    until(&mut app, "the tile again", |a| {
        a.count("id:page-watch") == 0 && a.count("id:share-view") == 1
    });
    assert_eq!(app.count("id:stats"), 0, "{os:?}: no plate on the tile");
    app.tap("id:stop-watching");
    until(&mut app, "the watch ended", |a| {
        a.count("id:share-view") == 0
    });

    // 共享音量 among the picture's keys opens the share's volume and mute;
    // the core keeps both, and the sheet goes with the watch.
    covered.push(flows::SHARE_VOLUME);
    let share_volume = |a: &Headless| {
        nodes(a)
            .iter()
            .any(|n| n.role == Some(AccessibilityRole::Adjustable) && n.name == "共享音量")
    };
    let muted = |a: &Headless| {
        nodes(a).iter().any(|n| {
            n.role == Some(AccessibilityRole::Switch)
                && n.name == "只对我静音"
                && n.checked == Some(Checked::True)
        })
    };
    app.tap("id:watch");
    app.wait_id("id:page-watch");
    watch_key(&mut app, "共享音量");
    until(&mut app, "the share's volume", share_volume);
    assert!(app.screen().shows("0 dB"), "{os:?}");
    let slider = app.screen().id("role:adjustable[共享音量]").unwrap();
    app.engine().control().dispatch_event(
        slider,
        nsh_core::EventKind::AccessibilityAction,
        nsh_core::EventPayload::Map(vec![(
            "actionName",
            nsh_core::PayloadValue::Str("increment".into()),
        )]),
    );
    until(&mut app, "the share louder", |a| a.screen().shows("+1 dB"));
    app.tap("role:switch[只对我静音]");
    until(&mut app, "the share muted", muted);
    app.back().unwrap();
    until(&mut app, "the sheet closed", |a| !share_volume(a));
    assert_eq!(app.count("id:share-view"), 1, "{os:?}");
    watch_key(&mut app, "共享音量");
    until(&mut app, "the share's volume kept", |a| {
        a.screen().shows("+1 dB") && muted(a)
    });
    let xu = &_peers[2];
    xu.client.act(Action::StopShare(xu.server));
    until(&mut app, "the sheet gone with the watch", |a| {
        !share_volume(a) && a.count("id:share-view") == 0 && a.count("id:page-watch") == 0
    });
    // 共享 offers the phone's screen and its camera. The screen shares
    // from the picker and stops at a tap. Without the system's leave the
    // camera says so; with it, it shares at once, 直播 marks this user's
    // row, 老许 sees it, and the bar names who watches. It pauses while
    // the app is in the background, switches lenses where it is, and
    // stops. The device holds each goal, and the bar never moves.
    covered.push(flows::SHARE);
    open_my_channel(&mut app);
    share(&mut app, &video, &_peers[2]);

    // The share key's menu holds the share's options after its choices:
    // 帧率 and 码率, the current one checked. A choice before a share is
    // kept for it; one during a share starts it again.
    covered.push(flows::SHARE_OPTIONS);
    let options = |a: &Headless| menus.of(a, "id:share");
    until(&mut app, "the share's options", |a| {
        let items = options(a);
        labels(&items)[..2] == ["屏幕", "摄像头"]
            && checked(&items) == ["帧率 > 60 fps", "码率 > 自动", "共享声音"]
    });
    let fps: Vec<_> = (options(&app).into_iter())
        .filter(|i| i.label.starts_with("帧率 > "))
        .map(|i| i.label)
        .collect();
    assert_eq!(fps, ["帧率 > 15 fps", "帧率 > 30 fps", "帧率 > 60 fps"]);
    choose(&mut app, "id:share", "fps-30");
    until(&mut app, "30 fps kept", |a| {
        checked(&options(a)).contains(&"帧率 > 30 fps")
    });
    choose(&mut app, "id:share", "screen");
    until(&mut app, "the screen shared", |a| {
        sharing(a) == Some(Checked::True) && video.starts() > 0
    });
    let items = options(&app);
    let stop = items.last().unwrap();
    assert_eq!((stop.label.as_str(), stop.destructive), ("停止共享", true));
    let rate = (items.iter())
        .find(|i| i.label.starts_with("码率 > ") && i.checked == Some(false))
        .unwrap()
        .clone();
    let starts = video.starts();
    choose(&mut app, "id:share", &rate.id);
    until(&mut app, "the share again at the new bitrate", |a| {
        checked(&options(a)).contains(&rate.label.as_str())
            && video.starts() > starts
            && sharing(a) == Some(Checked::True)
    });

    // 共享声音, checked while the share carries the screen's sound, turns
    // it off and on.
    covered.push(flows::SHARE_SOUND);
    choose(&mut app, "id:share", "sound");
    until(&mut app, "the sound off", |a| {
        let items = options(a);
        labels(&items).contains(&"共享声音") && !checked(&items).contains(&"共享声音")
    });
    choose(&mut app, "id:share", "sound");
    until(&mut app, "the sound on", |a| {
        checked(&options(a)).contains(&"共享声音")
    });

    // This user's own tile shows the preview while the room page shows;
    // a tap fills a page with it, under one line on what it shows, with
    // 统计信息 still on from the watch. The preview stops while the app
    // is in the back, while a page covers the tile, and once the room
    // page goes.
    covered.push(flows::PREVIEW);
    until(&mut app, "the preview on the tile", |a| {
        a.count("id:preview-tile") == 1 && video.previewed() > 0
    });
    app.tap("id:preview");
    app.wait_id("id:page-preview");
    assert!(
        app.screen()
            .shows("预览显示最高画质，观看者收到的画质可能更低"),
        "{os:?}"
    );
    let shown = video.previewed();
    until(&mut app, "the preview on its page", |a| {
        video.previewed() > shown
            && a.count("id:stats") == 1
            && a.screen().shows("观看人数")
            && a.screen().shows("已暂停")
    });
    assert_eq!(labels(&menus.of(&app, "id:more")), ["统计信息"], "{os:?}");
    choose(&mut app, "id:more", "stats");
    until(&mut app, "the plate gone", |a| a.count("id:stats") == 0);
    let away = |e: &mut Environment| e.lifecycle = Lifecycle::Background;
    app.set_environment("background", away).unwrap();
    until(&mut app, "no preview in the back", |_| !video.previewing());
    app.set_environment("active", |e| e.lifecycle = Lifecycle::Active)
        .unwrap();
    until(&mut app, "the preview again", |_| video.previewing());
    app.back().unwrap();
    until(&mut app, "the tile again", |a| {
        a.count("id:page-preview") == 0 && a.count("id:preview-tile") == 1 && video.previewing()
    });
    // A page over the room page covers the tile: no preview under it.
    open_chat(&mut app);
    until(&mut app, "no preview under the chat", |_| {
        !video.previewing()
    });
    app.back().unwrap();
    until(&mut app, "the preview back on the tile", |a| {
        a.count("id:page-chat") == 0 && video.previewing()
    });
    to_channels(&mut app);
    until(&mut app, "no preview without the room page", |_| {
        !video.previewing()
    });
    open_my_channel(&mut app);
    until(&mut app, "the preview with the room page", |_| {
        video.previewing()
    });
    choose(&mut app, "id:share", "stop");
    until(&mut app, "the share stopped", |a| {
        sharing(a) == Some(Checked::False) && !video.previewing()
    });

    // Enter sends to this channel once.
    covered.push(flows::CHAT_SEND);
    open_chat(&mut app);
    app.wait_id("id:message");
    // The chat has no message yet, only who came and went: the line over
    // it says the chat starts there.
    until(&mut app, "the chat's start", |a| {
        older_line(a).as_deref() == Some("没有更早的消息") && a.count("id:presence") > 0
    });
    assert_eq!(
        input_role(&app, "id:message"),
        Some(AccessibilityRole::Textbox),
        "{os:?}: chat input role"
    );
    // A draft the core would refuse leaves the send key off and says why.
    let long = "长".repeat(howl_ui::core::MAX_CHAT_CHARS + 1);
    app.paste("id:message", &nsh_core::PasteEvent::new(&long))
        .unwrap();
    until(&mut app, "the send key off, and why", |a| {
        named(a, howl_ui::strings::MESSAGE_TOO_LONG.get()).is_some()
            && named(a, howl_ui::strings::SEND.get()).is_some_and(|n| n.disabled)
    });
    app.clear("id:message").unwrap();
    until(&mut app, "the line gone", |a| {
        named(a, howl_ui::strings::MESSAGE_TOO_LONG.get()).is_none()
    });
    app.type_text("id:message", "我先进来等你们").unwrap();
    app.submit("id:message").unwrap();
    until(&mut app, "the message sent", |a| {
        nodes(a)
            .iter()
            .any(|n| n.name.starts_with("林舟 ") && n.name.ends_with("：我先进来等你们"))
    });
    app.tick(150);
    assert_eq!(
        nodes(&app)
            .iter()
            .filter(|n| n.name.starts_with("林舟 ") && n.name.ends_with("：我先进来等你们"))
            .count(),
        1,
        "{os:?}: one submit sends one message"
    );
    assert_eq!(app.screen().input_text("id:message").unwrap(), Some(""));
    assert_eq!(
        app.count("id:day"),
        1,
        "{os:?}: the day is named once, over its first message"
    );

    // The photo picker's pick goes to this channel as a picture alone,
    // shows there, and opens whole over everything until closed.
    covered.push(flows::PICTURE);
    // One the core makes no picture of goes as a file, whatever its name.
    app.answer_picks_myself();
    app.tap("id:attach-image");
    until(&mut app, "the photo picker", |a| a.pending_pick().is_some());
    app.answer_pick(vec![broken()]).unwrap();
    until(&mut app, "the file in the chat", |a| {
        a.count("id:file") == 1
    });
    app.tap("id:attach-image");
    until(&mut app, "the photo picker again", |a| {
        a.pending_pick().is_some()
    });
    app.answer_pick(vec![photo()]).unwrap();
    until(&mut app, "the picture in the chat", |a| {
        a.count("id:thumbnail") == 1
            && nodes(a)
                .iter()
                .any(|n| n.name.starts_with("林舟 ") && n.name.ends_with("：图片"))
    });
    app.tap("role:button[查看图片]");
    until(&mut app, "the picture opened", |a| {
        a.count("id:opened") == 1
    });
    app.tap("role:button[关闭]");
    until(&mut app, "the picture closed", |a| {
        a.count("id:opened") == 0
    });
    // A swipe down takes it away too.
    app.tap("role:button[查看图片]");
    until(&mut app, "the picture opened again", |a| {
        a.count("id:opened") == 1
    });
    app.drag(
        "id:opened",
        Point::new(px(0.0), px(320.0)),
        DragOptions::default(),
    )
    .unwrap();
    until(&mut app, "the picture swiped away", |a| {
        a.count("id:opened") == 0
    });
    app.back().unwrap();
    app.wait_gone("id:message");

    // 更换头像 takes a picture, which becomes this user's face on 我, on
    // the server's own row there, in the channel tree and on the dock.
    covered.push(flows::AVATAR);
    let count = |a: &Headless, s: &str| a.screen().count(s).unwrap();
    let faces = |a: &Headless| {
        count(a, "id:face-picture")
            - count(a, "id:dock >> id:face-picture")
            - count(a, "id:float >> id:face-picture")
    };
    assert_eq!(faces(&app), 0, "{os:?}: no one has an avatar yet");
    open_me(&mut app);
    until(&mut app, "the avatar's key", |a| a.count("id:avatar") == 1);
    // A file the core cannot read says so on the page.
    choose(&mut app, "id:avatar", "choose");
    until(&mut app, "the avatar picker", |a| {
        a.pending_pick().is_some()
    });
    app.answer_pick(vec![broken()]).unwrap();
    until(&mut app, "why the avatar was of no use", |a| {
        named(a, howl_ui::strings::IMAGE_UNREADABLE.get()).is_some()
    });
    choose(&mut app, "id:avatar", "choose");
    until(&mut app, "the avatar picker again", |a| {
        a.pending_pick().is_some()
    });
    app.answer_pick(vec![photo()]).unwrap();
    until(&mut app, "the avatar on 我", |a| {
        count(a, "id:page-me >> id:face-picture") == 1
    });
    // The server's row in 个人资料 shows the global avatar.
    app.tap("id:me-identity");
    until(&mut app, "the avatar on the server's row", |a| {
        count(a, "id:page-me-identity >> id:face-picture") == 1
    });
    to_channels(&mut app);
    app.wait_gone("id:avatar");
    // This user's row in the channel tree.
    until(
        &mut app,
        "this user's face in the channel tree and the dock",
        |a| faces(a) == 1 && count(a, "id:dock >> id:face-picture") == 1,
    );

    // A link without an invite, opened outside the app: the sheet that
    // adds a server holds it. The members-only server turns this user
    // away and home says why.
    covered.push(flows::INVITE_JOIN);
    covered.push(flows::OPEN_LINK);
    let bare = howl_ui::invite::Invite {
        token: None,
        ..howl_ui::invite::Invite::parse(&weekend).unwrap()
    }
    .link();
    app.open_with_url(&bare).unwrap();
    until(&mut app, "the opened link in the sheet", |a| {
        a.screen().input_text("id:invite").unwrap() == Some(bare.as_str())
    });
    app.tap("role:button[加入] >> nth=0");
    until(&mut app, "the refusal", |a| {
        a.count("id:invite") == 0
            && a.screen().shows("此服务器仅限受邀加入")
            && named(a, "小周").is_none()
    });

    // Another server from the rail's add key, its link with an invite; then
    // back to the first.
    covered.push(flows::SERVER_SWITCH);
    press_add(&mut app);
    app.set_clipboard(Some(weekend.clone()));
    app.tap("role:button[粘贴]");
    until(&mut app, "the second link pasted", |a| {
        a.screen().input_text("id:invite").unwrap() == Some(weekend.as_str())
    });
    // The sheet's 加入; home's, under the sheet, only opens the sheet.
    app.tap("role:button[加入] >> nth=0");
    until(&mut app, "the second server", |a| {
        a.count("id:invite") == 0 && named(a, "小周").is_some()
    });
    // A member who opens a link that no longer works stays in and hears so.
    let gone = howl_ui::invite::Invite {
        token: Some(howl_client::Token([0x55; 16])),
        ..howl_ui::invite::Invite::parse(&weekend).unwrap()
    };
    add_server(&mut app, &gone.link());
    until(&mut app, "the word that the link is gone", |a| {
        named(a, "邀请链接已失效，成员身份不变").is_some() && named(a, "小周").is_some()
    });
    pick_server(&mut app, "杭州");
    until(&mut app, "the first server again", |a| {
        named(a, "老许").is_some()
    });

    // 离开语音 keeps 杭州 connected: the call bar goes, 加入语音 takes its
    // place, and this user shows under 不在语音. Android's volume keys stay
    // on the call, as the other server still plays. Out of voice 查看消息
    // opens a channel's chat, which takes a message there, and moves no
    // one; 加入语音 comes back in the voice of the channel shown. Out of
    // voice a tap on a channel joins its voice and opens its room page
    // alone. In voice, 查看消息 reads another channel's chat, a message
    // goes there, and this user stays where they are.
    covered.push(flows::VOICE_OFF);
    open_my_channel(&mut app);
    let cards = |a: &Headless| a.count("id:page-channel >> id:card");
    let in_voice = cards(&app);
    assert_eq!(held(&app, "call-volume-keys"), os == Os::Android);
    app.tap("role:button[离开语音]");
    until(&mut app, "out of voice, connected", |a| {
        a.count("id:call") == 0
            && a.count("id:join-voice") == 1
            && a.count("id:page-channel") == 1
            && cards(a) == in_voice - 1
    });
    let keys = held(&app, "call-volume-keys");
    assert_eq!(keys, os == Os::Android, "周末车队 still plays its voice");
    to_channels(&mut app);
    until(&mut app, "this user under 不在语音", |a| {
        named(a, "不在语音，1").is_some()
            && named(a, "林舟（你）").is_some()
            && a.count("id:dock-place") == 0
            && a.count("id:float") == 0
    });
    let hall = channel_key(&app, "大厅");
    choose_held(&mut app, &hall, "view-messages");
    app.wait_id("id:page-chat");
    app.wait_id("id:message");
    app.type_text("id:message", "我先看看消息").unwrap();
    app.submit("id:message").unwrap();
    until(&mut app, "the message in 大厅", |a| {
        nodes(a)
            .iter()
            .any(|n| n.name.starts_with("林舟 ") && n.name.ends_with("：我先看看消息"))
    });
    assert_eq!(
        _peers[0].sees_in("林舟"),
        Some(support::id_of(1)),
        "{os:?}: the chat moved no one"
    );
    app.back().unwrap();
    // Out of voice no one's voice comes: 阿岚 shows without her speech.
    until(&mut app, "大厅's page with 加入语音", |a| {
        a.count("id:page-chat") == 0 && a.count("id:join-voice") == 1 && named(a, "阿岚").is_some()
    });
    app.tap("id:join-voice");
    let back_in_hall = |a: &Headless| {
        a.count("id:call") == 1
            && a.count("id:join-voice") == 0
            && named(a, "林舟（你）").is_some()
            && named(a, "阿岚，正在说话").is_some()
    };
    until(&mut app, "back in voice in 大厅", back_in_hall);
    let title = |a: &Headless| {
        let title = a.screen().accessibility(Some("id:room-title"));
        title.ok().flatten().map(|n| n.name).unwrap_or_default()
    };
    let one_back_is_the_root = |app: &mut Headless| {
        app.back().unwrap();
        until(app, "one back is the root", |a| {
            a.count("id:page-home") > 0 && PAGES.iter().all(|p| a.count(p) == 0)
        });
    };
    app.tap("role:button[离开语音]");
    until(&mut app, "out of voice in 大厅", |a| {
        a.count("id:call") == 0 && a.count("id:join-voice") == 1
    });
    to_channels(&mut app);
    app.tap(&channel_key(&app, "游戏开黑"));
    until(&mut app, "in voice in 游戏开黑, its page alone", |a| {
        a.count("id:call") == 1
            && a.count("id:page-channel") == 1
            && a.count("id:page-chat") == 0
            && title(a).starts_with("游戏开黑，")
            && named(a, "林舟（你）").is_some()
    });
    one_back_is_the_root(&mut app);
    app.tap(&channel_key(&app, "大厅"));
    until(&mut app, "in voice in 大厅, its page alone", |a| {
        back_in_hall(a) && a.count("id:page-channel") == 1 && a.count("id:page-chat") == 0
    });
    one_back_is_the_root(&mut app);
    until(&mut app, "no one out of voice", |a| {
        a.count("id:not-in-voice") == 0
    });
    let games = channel_key(&app, "游戏开黑");
    choose_held(&mut app, &games, "view-messages");
    app.wait_id("id:page-chat");
    until(&mut app, "游戏开黑's chat", |a| {
        named(a, "聊天，游戏开黑").is_some() && a.count("id:message") == 1
    });
    app.type_text("id:message", "这边也看一眼").unwrap();
    app.submit("id:message").unwrap();
    until(&mut app, "the message in 游戏开黑", |a| {
        nodes(a)
            .iter()
            .any(|n| n.name.starts_with("林舟 ") && n.name.ends_with("：这边也看一眼"))
    });
    assert!(
        !nodes(&app)
            .iter()
            .any(|n| n.name.ends_with("：我先看看消息")),
        "{os:?}: 大厅's message stays in 大厅"
    );
    app.back().unwrap();
    until(&mut app, "this user's own room again", |a| {
        a.count("id:page-chat") == 0
            && title(a).starts_with("大厅，")
            && named(a, "阿岚，正在说话").is_some()
            && a.count("id:call") == 1
    });
    // Back into the voice of the channel left, 阿岚 speaks again.
    app.tap("role:button[离开语音]");
    until(&mut app, "out of voice in 大厅", |a| {
        a.count("id:call") == 0 && a.count("id:join-voice") == 1
    });
    app.tap("id:join-voice");
    until(
        &mut app,
        "back in voice in 大厅, where 阿岚 speaks",
        back_in_hall,
    );

    // 我 checks one of 在线, 暂离 and 请勿打扰, and takes a status text.
    // The server shows the dot on this user's face; another's status shows
    // on their row, their card and under their name in their sheet.
    covered.push(flows::STATUS);
    open_me(&mut app);
    until(&mut app, "在线 checked", |a| {
        named(a, "在线").and_then(|n| n.checked) == Some(Checked::True)
    });
    app.tap("role:radio[请勿打扰，不显示消息通知]");
    until(&mut app, "请勿打扰 checked", |a| {
        named(a, "请勿打扰，不显示消息通知").and_then(|n| n.checked) == Some(Checked::True)
            && named(a, "在线").and_then(|n| n.checked) == Some(Checked::False)
    });
    app.type_text("id:status-text", "开会").unwrap();
    app.submit("id:status-text").unwrap();
    until(&mut app, "the text kept", |a| {
        a.screen().input_text("id:status-text").unwrap() == Some("开会")
    });
    until(&mut app, "the server's dot", |a| {
        a.count("id:page-me >> id:status-dot") == 1
    });
    let lan = &_peers[0];
    lan.client
        .act(Action::SetAvailability(howl_client::Availability::Away));
    lan.client.act(Action::SetNote(Some("午饭".into())));
    to_channels(&mut app);
    until(&mut app, "阿岚 away, this user's dot on the dock", |a| {
        named(a, "阿岚，正在说话，暂离").is_some() && a.count("id:dock >> id:status-dot") == 1
    });
    app.tap("role:button[阿岚，正在说话，暂离]");
    until(&mut app, "阿岚's status in her sheet", |a| {
        nodes(a)
            .iter()
            .any(|n| n.role == Some(AccessibilityRole::Header) && n.name == "阿岚，暂离 · 午饭")
            && a.count("id:person-status") == 1
    });
    app.back().unwrap();
    until(&mut app, "the sheet closed", |a| {
        a.count("id:person-status") == 0
    });
    lan.client
        .act(Action::SetAvailability(howl_client::Availability::Online));
    lan.client.act(Action::SetNote(None));
    open_me(&mut app);
    app.tap("role:radio[在线]");
    app.clear("id:status-text").unwrap();
    app.submit("id:status-text").unwrap();
    until(&mut app, "在线 again", |a| {
        named(a, "在线").and_then(|n| n.checked) == Some(Checked::True)
    });
    to_channels(&mut app);
    until(&mut app, "no dot", |a| {
        a.count("id:status-dot") == 0 && named(a, "阿岚，正在说话").is_some()
    });

    // The game a person plays shows under their name in the list, and in
    // their sheet after 在线; the row says it once.
    covered.push(flows::NOW_PLAYING);
    let bob = &_peers[1];
    let row = |s: &str| format!("id:page-home >> {s}");
    assert_eq!(app.count(&row("id:game")), 0, "{os:?}: no one plays");
    let play = |game| bob.client.act(Action::SetPlaying(game));
    bob.client.act(Action::SetShareGame(true));
    play(Game::new(
        2183900,
        "Warhammer 40,000: Space Marine 2",
        Some("战锤40K：星际战士2，一个比这一行更长的名字"),
    ));
    let plays = "正在玩 战锤40K：星际战士2，一个比这一行更长的名字";
    until(&mut app, "Bob's game", |a| {
        a.count(&row("id:game")) == 1 && named(a, &format!("Bob，已闭麦，{plays}")).is_some()
    });
    let said = nodes(&app)
        .iter()
        .filter(|n| n.name.contains("战锤"))
        .count();
    assert_eq!(said, 1, "{os:?}: the row alone says it");
    app.tap(&format!("role:button[Bob，已闭麦，{plays}]"));
    until(&mut app, "the game in Bob's sheet", |a| {
        nodes(a).iter().any(|n| {
            n.role == Some(AccessibilityRole::Header) && n.name == format!("Bob，在线 · {plays}")
        }) && a.count("id:person-status") == 1
    });
    play(None);
    until(&mut app, "在线 alone says nothing in the sheet", |a| {
        a.count("id:person-status") == 0
    });
    app.back().unwrap();
    until(&mut app, "no game in the list", |a| {
        a.count(&row("id:game")) == 0 && named(a, "Bob，已闭麦").is_some()
    });

    // 断开连接 in the rail's menu ends the link and the call; the mark says
    // 已离开, and the channel list has 加入 to come back. The core clears
    // the microphone rather than moving it to another server.
    covered.push(flows::LEAVE);
    disconnect(&mut app, "杭州");
    until(&mut app, "the server left", |a| {
        server_row(a, "杭州").as_deref() == Some("杭州，已离开") && a.count("id:dock-place") == 0
    });
    pick_server(&mut app, "杭州");
    until(&mut app, "the lobby", |a| named(a, "加入").is_some());
    app.tap("role:button[加入]");
    until(&mut app, "the server back", |a| {
        named(a, "老许").is_some() && a.count("id:dock-place") == 1
    });

    // 按键说话 from settings makes the mic key 按住说话 in its place: a
    // hold talks while the finger stays down, and the app leaving the
    // foreground lets go.
    covered.push(flows::PUSH_TO_TALK);
    let mode = |app: &mut Headless, name: &str| {
        open_setting(app, "settings-voice");
        app.press(&format!("role:radio[{name}]")).unwrap();
        until(app, "the mode", |a| {
            named(a, name).and_then(|n| n.checked) == Some(Checked::True)
        });
        open_my_channel(app);
        app.wait_for_gone(&format!("role:radio[{name}]"), WAIT)
            .unwrap();
    };
    open_my_channel(&mut app);
    let mic = place(&app, "id:mic");
    mode(&mut app, "按键说话");
    until(&mut app, "the talk button", |a| {
        pressed(a, "按住说话") == Some(Checked::False)
    });
    assert_eq!(
        place(&app, "id:mic"),
        mic,
        "{os:?}: the mic keeps its place"
    );
    let hold = |app: &mut Headless| {
        let still = point(px(0.0), px(0.0));
        app.drag_and_hold("id:mic", still, DragOptions::default())
            .unwrap();
        until(app, "talking", |a| {
            pressed(a, "按住说话") == Some(Checked::True)
        });
    };
    hold(&mut app);
    app.drop_held().unwrap();
    until(&mut app, "the finger lifted", |a| {
        pressed(a, "按住说话") == Some(Checked::False)
    });
    hold(&mut app);
    let away = |e: &mut Environment| e.lifecycle = Lifecycle::Background;
    app.set_environment("background", away).unwrap();
    until(&mut app, "the app away", |a| {
        pressed(a, "按住说话") == Some(Checked::False)
    });
    app.drop_held().unwrap();
    app.set_environment("active", |e| e.lifecycle = Lifecycle::Active)
        .unwrap();
    mode(&mut app, "语音激活");
    until(&mut app, "the mic key back", |a| {
        named(a, "按住说话").is_none() && pressed(a, "闭麦") == Some(Checked::False)
    });

    // In 语音激活 only, 激活阈值 offers 自动 and a mark across the
    // microphone's level; a move of the mark sets the threshold there and
    // turns 自动 off, and 自动 comes back from its switch.
    covered.push(flows::VOICE_THRESHOLD);
    open_setting(&mut app, "settings-voice");
    let auto = |a: &Headless| {
        let switch = |n: &Node| n.role == Some(AccessibilityRole::Switch);
        let mut all = nodes(a).into_iter();
        all.find(|n| switch(n) && n.name == "自动")
            .and_then(|n| n.checked)
    };
    until(&mut app, "the threshold", |a| {
        auto(a) == Some(Checked::True) && a.count("id:meter") == 1
    });
    assert!(app.screen().shows("\u{2212}50 dB"), "{os:?}");
    let mark = app.screen().id("role:adjustable[激活阈值]").unwrap();
    app.engine().control().dispatch_event(
        mark,
        nsh_core::EventKind::AccessibilityAction,
        nsh_core::EventPayload::Map(vec![(
            "actionName",
            nsh_core::PayloadValue::Str("increment".into()),
        )]),
    );
    until(&mut app, "the mark moved", |a| {
        a.screen().shows("\u{2212}49 dB") && auto(a) == Some(Checked::False)
    });
    app.tap("role:switch[自动]");
    until(&mut app, "自动 again", |a| auto(a) == Some(Checked::True));
    app.tap("role:radio[按键说话]");
    until(&mut app, "no threshold for the key", |a| {
        named(a, "激活阈值").is_none() && a.count("id:meter") == 0
    });
    app.tap("role:radio[语音激活]");
    until(&mut app, "the threshold back", |a| a.count("id:meter") == 1);

    covered.push(flows::OLDER_MESSAGES);
    older_messages(&mut app, os, dirs.path());
    covered.extend([flows::CHANNEL_ADMIN, flows::OPEN_SERVER]);
    channels_and_open(&mut app, os, dirs.path());
    covered.extend([flows::MODERATE, flows::MOVE_USER, flows::BAN]);
    moderate_move_and_ban(&mut app, os, dirs.path());
    join_by_addresses(&mut app, &menus, dirs.path());
    covered.push(flows::TRUST_AGAIN);
    trust_again(&mut app);

    covered.push(flows::MEMBER_LIST);
    member_list(&mut app, os, dirs.path());
    covered.push(flows::ADMIN_MANAGE);
    admin_manage(&mut app, os, dirs.path());
    covered.push(flows::INVITE_LINKS);
    invite_links(&mut app, &menus, os);

    // 移除服务器 in the server menu forgets the server shown once the user
    // confirms; a long press on another server's mark on the rail offers
    // the same.
    covered.push(flows::REMOVE_SERVER);
    let shows = |a: &Headless, server: &str| server_row(a, server).is_some();
    server_menu(&mut app, "移除服务器");
    until(&mut app, "the question", |a| a.pending_dialog().is_some());
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some("移除服务器“断桥”？"),
        "{os:?}"
    );
    app.answer_dialog(DialogAnswer::Press("移除服务器".into()))
        .unwrap();
    until(&mut app, "the question closed", |a| {
        a.pending_dialog().is_none()
    });
    to_servers(&mut app);
    until(&mut app, "the saved servers", |a| {
        shows(a, "杭州") && !shows(a, "断桥")
    });
    let row = |a: &Headless| server_row(a, "周末车队");
    until(&mut app, "the rail's mark", |a| row(a).is_some());
    let mark = format!("role:button[{}]", row(&app).unwrap());
    choose_held(&mut app, &mark, "remove-server");
    until(&mut app, "the question of the mark", |a| {
        a.pending_dialog().is_some()
    });
    app.answer_dialog(DialogAnswer::Press("取消".into()))
        .unwrap();
    assert!(row(&app).is_some(), "{os:?}: cancel keeps it");
    let mark = format!("role:button[{}]", row(&app).unwrap());
    choose_held(&mut app, &mark, "remove-server");
    until(&mut app, "the question again", |a| {
        a.pending_dialog().is_some()
    });
    app.answer_dialog(DialogAnswer::Press("移除服务器".into()))
        .unwrap();
    until(&mut app, "the row gone", |a| row(a).is_none());

    covered.extend([
        flows::ADD_EXTENSION,
        flows::APPROVE_EXTENSION,
        flows::BOT_MARK,
    ]);
    extensions(&mut app, os);
    covered
}

/// Whether the switch named `name` is on.
fn switch(app: &Headless, name: &str) -> Option<Checked> {
    nodes(app)
        .into_iter()
        .find(|n| n.role == Some(AccessibilityRole::Switch) && n.name == name)
        .and_then(|n| n.checked)
}

/// Goes back past the `depth` pages pushed in a sheet and closes it, and
/// waits for `root`, on its first page, to go.
fn close_sheet(app: &mut Headless, depth: usize, root: &str) {
    for _ in 0..depth {
        app.back().unwrap();
        app.settle();
    }
    app.back().unwrap();
    app.wait_gone(root);
}

/// As the admin of a new server: 扩展 in its settings lists nothing yet,
/// and 添加扩展 shows a link with what it is for and copies it. The
/// program that registers with it waits for an admin, marked so; its page
/// starts the switches at what it asks for, and 批准 lets it in, where the
/// server marks it 机器人 in the tree's group of bots, after the people,
/// and on its messages. 停用 and 启用 follow, and 移除扩展 once confirmed. As a member
/// of another server: the members page lists an extension apart from the
/// members, and it opens the bot's card, with nothing to manage.
fn extensions(app: &mut Headless, os: Os) {
    let west = admin_server();
    let key = Invite::parse(&west).unwrap().key;
    add_server(app, &west);
    let me = "role:button[林舟（你），管理员]";
    until(app, "this user, its admin", |a| a.count(me) == 1);
    server_menu(app, "服务器设置…");
    app.wait_id("id:settings-extensions");
    app.tap("id:settings-extensions");
    until(app, "no extension yet", |a| {
        a.screen().shows("没有扩展") && a.count("id:add-extension") == 1
    });

    app.tap("id:add-extension");
    let note = strings::EXTENSION_LINK_NOTE.get();
    until(app, "the link and what it is for", |a| {
        a.count("id:extension-link") == 1 && a.screen().shows(note)
    });
    app.set_clipboard(None);
    app.tap("role:button[复制]");
    until(app, "the link copied", |a| {
        (a.screen().clipboard().and_then(Invite::parse))
            .is_some_and(|i| i.key == key && i.token.is_some())
    });
    let link = app.screen().clipboard().unwrap().to_owned();
    assert!(app.screen().shows(&link), "{os:?}: the link copied shows");
    let invite = Invite::parse(&link).unwrap();
    let dice_key = howl_server::Keypair::generate();
    let asks = howl_client::Scopes::PRESENCE | howl_client::Scopes::CHAT_WRITE;
    let _first = Extension::open(
        invite.addr.parse().unwrap(),
        invite.key,
        dice_key.clone(),
        invite.token,
        "Dice",
        asks,
    );
    app.back().unwrap();
    let waiting = "role:button[Dice，机器人，v1.0 · 待批准 · 在线]";
    until(app, "Dice waits for an admin", |a| a.count(waiting) == 1);

    app.tap(waiting);
    until(app, "the switches at what Dice asks for", |a| {
        switch(a, "显示在机器人列表") == Some(Checked::True)
            && switch(a, "发消息") == Some(Checked::True)
            && named(a, "批准").is_some()
            && named(a, "移除扩展").is_some()
    });
    assert!(
        named(app, "停用").is_none(),
        "{os:?}: nothing to disable yet"
    );
    // The key's fingerprint, as its runner prints it, and the whole key
    // to copy.
    let print = howl_client::fingerprint(dice_key.public());
    assert!(app.screen().shows(&print), "{os:?}: {print}");
    app.set_clipboard(None);
    app.tap("role:button[复制完整密钥]");
    let full = howl_client::hex(dice_key.public());
    until(app, "the key copied", |a| {
        a.screen().clipboard() == Some(full.as_str())
    });

    // A switch the admin turned stays so as the program asks anew.
    app.tap("role:switch[发消息]");
    until(app, "发消息 off", |a| {
        switch(a, "发消息") == Some(Checked::False)
    });
    // The new link takes the old one's place.
    let dice = Extension::open(
        invite.addr.parse().unwrap(),
        invite.key,
        dice_key,
        None,
        "Dice",
        asks | howl_client::Scopes::CHAT_READ,
    );
    until(app, "读取所有消息 asked for", |a| {
        switch(a, "读取所有消息") == Some(Checked::True)
    });
    assert_eq!(switch(app, "发消息"), Some(Checked::False), "{os:?}");
    app.tap("role:switch[发消息]");
    until(app, "发消息 on", |a| {
        switch(a, "发消息") == Some(Checked::True)
    });
    app.tap("role:button[批准]");
    until(app, "Dice approved", |a| {
        a.screen().shows("v1.0 · 已启用 · 在线")
            && named(a, "停用").is_some()
            && named(a, "批准").is_none()
    });
    close_sheet(app, 2, "id:settings-extensions");

    let bot = "role:button[Dice，机器人]";
    until(app, "Dice in the bots' group alone, marked", |a| {
        a.count(bot) == 1
            && a.count(&format!("id:bots >> {bot}")) == 1
            && a.count("id:bots >> text:机器人") == 2
    });
    assert!(
        place(app, me).1 < place(app, bot).1,
        "{os:?}: the bot after the people"
    );
    dice.say(support::id_of(0), "掷出 6 点");
    open_chat(app);
    until(app, "Dice's message, marked", |a| {
        a.count("text:机器人") == 1
            && nodes(a)
                .iter()
                .any(|n| n.name.starts_with("Dice 机器人 ") && n.name.ends_with("：掷出 6 点"))
    });

    to_channels(app);
    server_menu(app, "服务器设置…");
    app.wait_id("id:settings-extensions");
    app.tap("id:settings-extensions");
    app.wait_id("role:button[Dice，机器人，v1.0 · 已启用 · 在线]");
    app.tap("role:button[Dice，机器人，v1.0 · 已启用 · 在线]");
    app.wait_id("role:button[停用]");
    app.tap("role:button[停用]");
    until(app, "Dice disabled", |a| {
        a.screen().shows("v1.0 · 已停用 · 离线") && named(a, "启用").is_some()
    });
    app.tap("role:button[启用]");
    until(app, "Dice enabled, its program gone", |a| {
        a.screen().shows("v1.0 · 已启用 · 离线") && named(a, "停用").is_some()
    });
    app.answer_dialogs_myself();
    app.tap("role:button[移除扩展]");
    until(app, "the question", |a| a.pending_dialog().is_some());
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some("移除扩展“Dice”？"),
        "{os:?}"
    );
    app.answer_dialog(DialogAnswer::Press("移除扩展".into()))
        .unwrap();
    until(app, "back on 扩展, none left", |a| {
        a.screen().shows("没有扩展") && named(a, "停用").is_none()
    });
    close_sheet(app, 1, "id:settings-extensions");
    drop(dice);

    let east = extension_server("Echo");
    add_server(app, &east);
    until(app, "this user, a member", |a| {
        a.count("role:button[林舟（你）]") == 1
    });
    server_menu(app, "成员");
    let echo = "role:button[Echo，机器人，离线]";
    until(app, "Echo apart from the members", |a| {
        a.count(echo) == 1 && a.count("label:林舟（你），在线") == 1
    });
    app.tap(echo);
    until(app, "Echo's card", |a| {
        a.count("role:header[Echo，机器人，离线]") == 1
    });
    assert!(
        named(app, "管理扩展").is_none() && named(app, "显示在机器人列表").is_none(),
        "{os:?}: a member reads the card, with nothing to manage"
    );
    close_sheet(app, 1, echo);
}

/// The selector of channel `name`'s row in the tree, which may say it
/// holds news.
fn channel_key(app: &Headless, name: &str) -> String {
    let news = format!("{name}，");
    let row = nodes(app).into_iter().find(|n| {
        n.role == Some(AccessibilityRole::Button) && (n.name == name || n.name.starts_with(&news))
    });
    format!("role:button[{}]", row.expect(name).name)
}

/// The text of the line over the oldest message.
fn older_line(app: &Headless) -> Option<String> {
    let line = app.screen().accessibility(Some("id:older")).ok()??;
    Some(line.name)
}

/// A chat with more than a page before this user came: it opens at its end
/// and stays there as the keyboard comes and goes. Scrolled up near its top, it asks for the page before, the message in view stays in
/// place as the page lands, and the line at the top says the chat starts
/// there.
fn older_messages(app: &mut Headless, os: Os, dirs: &std::path::Path) {
    // Long enough to wrap, so one page fills the chat more than twice.
    let said = |i: usize| format!("旧事{i}：{}", "很久以前的一段往事".repeat(5));
    let (link, _) = server("书房");
    let scribe = Peer::join(&dirs.join("scribe"), &link, "书童", 0, false);
    for i in 1..=40 {
        scribe.say(&said(i));
    }
    until(app, "the server kept them all", |_| scribe.sent() == 40);
    add_server(app, &link);
    until(app, "书房 in view", |a| named(a, "书童").is_some());
    open_chat(app);
    // The chat opens on its last page: 旧事16 to 旧事40.
    until(app, "the last page", |a| a.screen().shows(&said(40)));
    assert_eq!(older_line(app).as_deref(), Some("加载更早的消息"), "{os:?}");
    // It opens at its end, which the list cannot pass.
    until(app, "the end", |a| a.screen().shows(&said(40)));
    assert!(
        app.scroll("id:messages", px(10.0)).is_err(),
        "{os:?}: the chat opens at its end"
    );
    // The keyboard takes from the list, which still shows its end.
    for high in [336.0, 0.0] {
        app.set_environment("the keyboard", |e| e.keyboard_height = px(high))
            .unwrap();
        app.settle();
        assert!(
            app.scroll("id:messages", px(10.0)).is_err(),
            "{os:?}: at its end with a keyboard {high} high"
        );
    }
    let text = |i| format!("text:{}", said(i));
    assert!(app.screen().count(&text(15)).unwrap() == 0, "{os:?}");
    // Up a step at a time, until the chat asks: the page lands without a
    // finger on the list.
    let kept = &text(17);
    let more = |a: &Headless| older_line(a).as_deref() == Some("加载更早的消息");
    let offset = |a: &Headless| {
        place(a, "id:messages").1 + howl_ui::theme::PHONE.message_list_y - place(a, "id:older").1
    };
    let mut before = place(app, kept).1;
    for step in 0.. {
        if !more(app) {
            break;
        }
        assert!(step < 400, "{os:?}: the chat never asked for older lines");
        before = place(app, kept).1;
        // A drag (`scroll`) runs over frames toward the offset it started
        // for, so a page landing meanwhile would be dragged back: one
        // wheel step moves 10 points in one frame.
        app.wheel("id:messages", point(px(0.0), px(-10.0))).unwrap();
        // A step near the top asks, and the core's answer comes back from
        // its own threads frames later: no next step before it.
        until(app, "the step settled", |a| {
            !more(a) || offset(a) > howl_ui::theme::OLDER_EDGE
        });
    }
    // The page before is the first: fewer than a page.
    until(app, "the page before", |a| {
        older_line(a).as_deref() == Some("没有更早的消息")
    });
    // The step that asked moved the list by 10 points; the page moved
    // nothing.
    let after = place(app, kept).1;
    assert!(
        (after - (before + 10.0)).abs() < 1.0,
        "{os:?}: 旧事17 went from {before} to {after}"
    );
    app.scroll("id:messages", px(-100_000.0)).unwrap();
    until(app, "the first message, at the start", |a| {
        a.screen().shows(&said(1)) && a.screen().shows("没有更早的消息")
    });
    drop(scribe);
}

/// The selector of the view of `id` whose name is `name`.
fn nth_named(app: &Headless, id: &str, name: &str) -> Option<String> {
    let count = app.screen().count(id).ok()?;
    (0..count).map(|i| format!("{id} >> nth={i}")).find(|at| {
        let node = app.screen().accessibility(Some(at)).ok().flatten();
        node.is_some_and(|n| n.name == name)
    })
}

/// The channels on the settings' 频道 page, in order.
fn channel_list(app: &Headless) -> Vec<String> {
    let count = app.count("id:settings-channel");
    (0..count)
        .filter_map(|i| {
            let at = format!("id:settings-channel >> nth={i}");
            app.screen().accessibility(Some(&at)).ok().flatten()
        })
        .map(|n| n.name)
        .collect()
}

/// Answers the alert that asks a channel's name with `name`, pressed on
/// `button`.
fn name_channel(app: &mut Headless, title: &str, name: &str, button: &str) {
    until(app, "the name asked", |a| {
        a.pending_dialog()
            .is_some_and(|d| d.title.as_deref() == Some(title))
    });
    app.answer_dialog(DialogAnswer::TypeAndPress {
        text: name.into(),
        button: button.into(),
    })
    .unwrap();
}

/// On a server this user runs: the settings' 频道 page creates, renames,
/// reorders in its edit mode and deletes (confirmed) channels; a name the
/// core refuses asks again with why, one the server refuses shows its
/// notice. Back goes up from the page to the settings, and from there
/// closes them. Then 允许凭地址加入 lets someone in by the address alone.
fn channels_and_open(app: &mut Headless, os: Os, dirs: &std::path::Path) {
    let (admin, _) = staffed_server(0);
    app.answer_dialogs_myself();
    add_server(app, &admin);
    until(app, "this user, its admin", |a| {
        named(a, "林舟（你），管理员").is_some()
    });
    server_menu(app, "服务器设置…");
    app.wait_id("id:settings-channels");
    app.tap("id:settings-channels");
    fn all(names: &'static [&'static str]) -> impl Fn(&Headless) -> bool {
        move |a| channel_list(a) == names
    }
    until(app, "the channels", all(&support::CHANNELS));

    app.tap("id:new-channel");
    name_channel(app, "新建频道", "电台", "创建");
    until(
        app,
        "电台 last",
        all(&["大厅", "游戏开黑", "自习室", "闲聊", "电台"]),
    );

    app.tap("id:new-channel");
    name_channel(app, "新建频道", "大厅", "创建");
    until(app, "the name taken, said in the sheet", |a| {
        a.count("id:denied") == 1 && a.screen().shows("频道名称已被使用")
    });

    app.tap("id:new-channel");
    name_channel(app, "新建频道", &"长".repeat(33), "创建");
    until(app, "the name asked again, with why", |a| {
        a.pending_dialog()
            .is_some_and(|d| d.message.as_deref() == Some("名字不可用"))
    });
    app.answer_dialog(DialogAnswer::Press("取消".into()))
        .unwrap();

    choose_held(app, "id:settings-channel >> nth=4", "rename");
    name_channel(app, "重命名", "播客", "重命名");
    until(
        app,
        "电台 renamed",
        all(&["大厅", "游戏开黑", "自习室", "闲聊", "播客"]),
    );

    app.tap("id:channels-edit");
    until(app, "the edit mode", |a| named(a, "上移，播客").is_some());
    assert!(
        named(app, "上移，大厅").is_some_and(|n| n.disabled)
            && named(app, "下移，播客").is_some_and(|n| n.disabled),
        "{os:?}: the ends stay"
    );
    app.tap("role:button[上移，播客]");
    until(
        app,
        "播客 up",
        all(&["大厅", "游戏开黑", "自习室", "播客", "闲聊"]),
    );
    app.tap("id:channels-edit");
    until(app, "the edit mode done", |a| {
        named(a, "上移，播客").is_none()
    });

    choose_held(app, "id:settings-channel >> nth=4", "delete");
    until(app, "the question", |a| {
        a.pending_dialog()
            .is_some_and(|d| d.title.as_deref() == Some("删除频道“闲聊”？"))
    });
    app.answer_dialog(DialogAnswer::Press("删除频道".into()))
        .unwrap();
    until(
        app,
        "闲聊 gone",
        all(&["大厅", "游戏开黑", "自习室", "播客"]),
    );

    // Back goes up a page; from the main page it closes the sheet.
    app.back().unwrap();
    app.wait_id("id:settings-channels");
    assert!(
        app.screen().shows(howl_ui::strings::OPEN_SERVER_DESC.get()),
        "{os:?}: the switch says what it does"
    );
    let version = format!("服务器版本 {}", howl_client::VERSION);
    assert!(app.screen().shows(&version), "{os:?}: {version}");
    let open = |a: &Headless| named(a, "允许凭地址加入").and_then(|n| n.checked);
    assert_eq!(open(app), Some(Checked::False), "{os:?}");
    app.tap("role:switch[允许凭地址加入]");
    until(app, "the server open", |a| open(a) == Some(Checked::True));
    app.back().unwrap();
    until(app, "the settings closed", |a| {
        a.count("id:settings-channels") == 0
    });
    assert!(
        named(app, "播客").is_some() && named(app, "闲聊").is_none(),
        "{os:?}: the tree has the channels as set"
    );
    let addr = Invite::parse(&admin).unwrap().addr;
    let _deer = join_by_address(&dirs.join("deer"), &addr, "小鹿");
    until(app, "小鹿 in by the address", |a| {
        named(a, "小鹿").is_some()
    });
}

/// A member who is no admin chooses 成员 in the server menu: the members
/// online, and no admin's action.
fn member_list(app: &mut Headless, os: Os, dirs: &std::path::Path) {
    let (link, _) = server("西溪");
    let _qing = Peer::join(&dirs.join("qing"), &link, "阿青", 0, false);
    add_server(app, &link);
    until(app, "阿青", |a| named(a, "阿青").is_some());
    let zhou = Peer::join(&dirs.join("zhou"), &link, "小舟", 0, false);
    until(app, "小舟", |a| named(a, "小舟").is_some());
    drop(zhou);
    until(app, "小舟 gone", |a| named(a, "小舟").is_none());
    server_menu(app, "成员");
    until(app, "the members online", |a| {
        a.count("label:林舟（你），在线") == 1 && a.count("label:阿青，在线") == 1
    });
    assert!(
        !nodes(app).iter().any(|n| n.name.starts_with("小舟，")),
        "{os:?}: no one offline"
    );
    assert!(
        named(app, "设为管理员").is_none() && named(app, "禁麦").is_none(),
        "{os:?}: a member has no admin's actions"
    );
    app.back().unwrap();
    until(app, "the list closed", |a| a.count("label:阿青，在线") == 0);
}

/// On a server this user runs: a long press on a person's row mutes them
/// for everyone until lifted, and ends their call; it, or one on their
/// card in the room, moves them to another channel;
/// 封禁… is among a person's actions, and in the settings it bans them
/// (the address too is refused here, as it is this user's own); the ban
/// list shows the ban, and 解除封禁 lifts it.
fn moderate_move_and_ban(app: &mut Headless, os: Os, dirs: &std::path::Path) {
    let (admin, members) = staffed_server(2);
    let mu = Peer::join_by_link(&dirs.join("mu"), &members[0], "阿木");
    let deer = Peer::join_by_link(&dirs.join("lu"), &members[1], "小鹿");
    add_server(app, &admin);
    until(app, "both in, this user their admin", |a| {
        named(a, "林舟（你），管理员").is_some()
            && named(a, "阿木").is_some()
            && named(a, "小鹿").is_some()
    });
    app.tap("role:button[阿木]");
    until(app, "阿木's sheet, with 封禁…", |a| {
        named(a, "阿木的音量").is_some() && named(a, "封禁…").is_some()
    });
    app.back().unwrap();
    until(app, "the sheet closed", |a| {
        named(a, "阿木的音量").is_none()
    });

    // 禁麦 shows on the row for everyone until 解除禁麦; 移出通话 ends the
    // call of a member, who joins again.
    choose_held(app, "role:button[阿木]", "silence");
    until(app, "阿木 muted by an admin", |a| {
        named(a, "阿木，已被管理员禁麦").is_some() && a.count("id:silenced") > 0
    });
    until(app, "阿木 sees it too", |_| {
        mu.sees_silenced("阿木") == Some(true)
    });
    choose_held(app, "role:button[阿木，已被管理员禁麦]", "unsilence");
    until(app, "the mute lifted", |a| {
        named(a, "阿木").is_some() && a.count("id:silenced") == 0
    });
    choose_held(app, "role:button[阿木]", "kick");
    until(app, "阿木 out of the call", |a| {
        named(a, "阿木").is_none()
    });
    mu.client.act(Action::Connect(mu.server));
    until(app, "阿木 back, still a member", |a| {
        named(a, "阿木").is_some()
    });

    let to = |at: u16| format!("move-{}", support::id_of(at).0);
    choose_held(app, "role:button[阿木]", &to(1));
    until(app, "阿木 moved from the tree", |_| {
        mu.sees_in("阿木") == Some(support::id_of(1))
    });
    open_my_channel(app);
    until(app, "小鹿's card", |a| {
        nth_named(a, "id:card", "小鹿").is_some()
    });
    let card = nth_named(app, "id:card", "小鹿").unwrap();
    choose_held(app, &card, &to(2));
    until(app, "小鹿 moved from the card", |a| {
        deer.sees_in("小鹿") == Some(support::id_of(2)) && nth_named(a, "id:card", "小鹿").is_none()
    });

    to_channels(app);
    server_menu(app, "服务器设置…");
    let row = "label:小鹿，在线";
    until(app, "小鹿 in the settings", |a| {
        a.screen().count(row).unwrap() == 1
    });
    choose(app, row, "ban");
    until(app, "the question, with the address", |a| {
        a.pending_dialog().is_some_and(|d| {
            d.title.as_deref() == Some("封禁 小鹿？")
                && d.buttons.iter().any(|b| b.text == "同时封禁其 IP 地址")
        })
    });
    app.answer_dialog(DialogAnswer::Press("同时封禁其 IP 地址".into()))
        .unwrap();
    until(app, "this user's own address refused", |a| {
        a.screen().shows("不能封禁自己或自己的地址")
    });
    assert_eq!(app.screen().count(row).unwrap(), 1, "{os:?}: 小鹿 stays");
    choose(app, row, "ban");
    until(app, "the question again", |a| a.pending_dialog().is_some());
    app.answer_dialog(DialogAnswer::Press("封禁".into()))
        .unwrap();
    until(app, "小鹿 out", |a| a.screen().count(row).unwrap() == 0);

    app.tap("id:settings-bans");
    until(app, "the ban listed", |a| named(a, "小鹿").is_some());
    app.tap("role:button[解除封禁，小鹿]");
    until(app, "the ban lifted", |a| a.screen().shows("没有封禁"));
    app.back().unwrap();
    app.wait_id("id:settings-bans");
    until(app, "封禁列表 gone", |a| !a.screen().shows("没有封禁"));
    app.back().unwrap();
    until(app, "the settings closed", |a| {
        a.count("id:settings-bans") == 0
    });
}

/// The sheet that adds a server takes an address alone: while it is
/// dialed, 正在连接 shows and 加入 is off; one nothing answers at says so
/// until edited, a server that lets no one in by it shows its refusal on
/// its card, its menu holding only 移除服务器, whose 加入 opens the sheet
/// for the link it needs, and an open one comes into view.
fn join_by_addresses(app: &mut Headless, menus: &Menus, dirs: &std::path::Path) {
    let (behind, _) = server("无人");
    let silent = Pipe::to(&behind);
    silent.hold();
    let dead = silent.inner.addr.to_string();
    let unreached = "无法连接到此地址";
    press_add(app);
    app.wait_id("id:invite");
    app.type_text("id:invite", &dead).unwrap();
    app.tap("id:join");
    until(app, "the dial", |a| {
        a.screen().shows("正在连接") && !a.screen().enabled("id:join").unwrap()
    });
    silent.cut(true);
    until(app, "why it failed", |a| {
        a.screen().shows(unreached) && !a.screen().shows("正在连接")
    });
    app.clear("id:invite").unwrap();
    until(app, "the line gone", |a| !a.screen().shows(unreached));

    let (closed, _) = server("闭门");
    let closed = Invite::parse(&closed).unwrap().addr;
    app.type_text("id:invite", &closed).unwrap();
    app.tap("id:join");
    until(app, "the refusal on its card", |a| {
        a.count("id:invite") == 0 && a.screen().shows("此服务器仅限受邀加入")
    });
    assert_eq!(labels(&menus.of(app, "id:server-menu")), ["移除服务器"]);

    let open = open_server("127.0.0.1:0");
    let _host = join_by_address(&dirs.join("host"), &open, "东道");
    app.tap("role:button[加入]");
    app.wait_id("id:invite");
    app.type_text("id:invite", &open).unwrap();
    app.tap("id:join");
    until(app, "the open server in view", |a| {
        a.count("id:invite") == 0
            && named(a, "东道").is_some()
            && !a.screen().shows("此服务器仅限受邀加入")
    });
}

/// A saved server whose key changed says so on its card with 重新信任,
/// which asks first, then joins the server at its address again. While
/// the address is dialed the key says 正在连接 and is off; one that does
/// not answer says so.
fn trust_again(app: &mut Headless) {
    let (old, _, stop) = stoppable_server("旧址");
    let pipe = Pipe::to(&old);
    add_server(app, &pipe.link);
    until(app, "旧址 in view", |a| {
        server_row(a, "旧址").is_some() && named(a, "林舟（你）").is_some()
    });
    drop(stop);
    let addr = Invite::parse(&old).unwrap().addr;
    open_server(&addr);
    let changed = "服务器身份已变化，可能不是原来的服务器";
    let deadline = std::time::Instant::now() + WAIT;
    while !app.screen().shows(changed) {
        assert!(
            std::time::Instant::now() < deadline,
            "the key change never showed"
        );
        if named(app, "立即重试").is_some() {
            let _ = app.press("role:button[立即重试]");
        }
        app.tick(50);
    }
    let trust = |app: &mut Headless| {
        app.tap("role:button[重新信任]");
        until(app, "the question", |a| {
            a.pending_dialog()
                .is_some_and(|d| d.title.as_deref() == Some("重新信任“旧址”？"))
        });
        app.answer_dialog(DialogAnswer::Press("重新信任".into()))
            .unwrap();
    };
    pipe.hold();
    trust(app);
    until(app, "the dial", |a| {
        let key = nodes(a)
            .into_iter()
            .find(|n| n.role == Some(AccessibilityRole::Button) && n.name == "正在连接");
        key.is_some_and(|k| k.disabled) && named(a, "重新信任").is_none()
    });
    pipe.cut(true);
    until(app, "why it failed", |a| {
        a.screen().shows("无法连接到此地址")
    });
    pipe.resume();
    trust(app);
    until(app, "the server again, by its address", |a| {
        server_row(a, "旧址").is_none()
            && !a.screen().shows(changed)
            && named(a, "林舟（你）").is_some()
    });
}

/// A server this user made: its tag, no step down for its last admin,
/// the server menu's invite link, which
/// lets a person in, their admin rights given from their sheet and taken
/// in the server's settings, two people of one name told apart up to the
/// question before a removal, an admin's invite link that makes another
/// admin, the server's new name, and this user stepping down, which closes
/// the settings.
fn admin_manage(app: &mut Headless, os: Os, dirs: &std::path::Path) {
    let west = admin_server();
    let key = Invite::parse(&west).unwrap().key;
    add_server(app, &west);
    until(app, "this user, its admin, with the tag", |a| {
        named(a, "林舟（你），管理员").is_some() && a.count("text:管理员") == 1
    });

    // The room says the server keeps its last admin, so this user's row
    // offers no step down.
    let me = "label:林舟（你），管理员，在线";
    server_menu(app, "服务器设置…");
    until(app, "the settings", |a| a.screen().count(me).unwrap() == 1);
    assert!(menu_of(app, me).is_none(), "{os:?}: the last admin stays");
    app.back().unwrap();
    until(app, "the settings closed", |a| {
        a.count("id:server-name") == 0
    });
    copy_invite(app);
    until(app, "the invite copied", |a| {
        a.screen()
            .clipboard()
            .and_then(Invite::parse)
            .is_some_and(|i| {
                i.key == key && i.token.is_some() && i.token != Invite::parse(&west).unwrap().token
            })
    });
    let link = app.screen().clipboard().unwrap().to_owned();
    let _cy = Peer::join_by_link(&dirs.join("cy"), &link, "Cy");
    until(app, "Cy in, the notice gone", |a| {
        named(a, "Cy").is_some() && !a.screen().shows("已复制邀请链接")
    });

    app.tap("role:button[Cy]");
    app.tap("role:button[设为管理员]");
    until(app, "Cy an admin, the sheet closed", |a| {
        named(a, "Cy，管理员").is_some() && named(a, "Cy的音量").is_none()
    });

    // Two people named 老许 come in with the same link: a copy again gives
    // this user's one member link.
    app.set_clipboard(None);
    copy_invite(app);
    let token = |l: &str| Invite::parse(l).and_then(|i| i.token);
    until(app, "the same link copied again", |a| {
        a.screen()
            .clipboard()
            .is_some_and(|l| token(l).is_some() && token(l) == token(&link))
    });
    let last = app.screen().clipboard().unwrap().to_owned();
    let xu: Vec<_> = ["xu1", "xu2"]
        .map(|dir| Peer::join_by_link(&dirs.join(dir), &last, "老许"))
        .into();
    let twins = |a: &Headless| {
        let mut names: Vec<String> = nodes(a)
            .into_iter()
            .filter(|n| n.role == Some(AccessibilityRole::Button) && n.name.starts_with("老许 #"))
            .map(|n| n.name.split('，').next().unwrap().to_owned())
            .collect();
        names.sort();
        names
    };
    until(app, "both 老许 in, told apart", |a| twins(a).len() == 2);
    let twins = twins(app);

    server_menu(app, "复制管理员邀请链接");
    until(app, "the admin's invite copied", |a| {
        a.screen().clipboard().is_some_and(|l| l != last)
    });
    let admin_link = app.screen().clipboard().unwrap().to_owned();
    let _dee = Peer::join_by_link(&dirs.join("dee"), &admin_link, "Dee");
    until(app, "Dee in, an admin", |a| {
        named(a, "Dee，管理员").is_some()
    });

    // A removal chosen in a person's sheet closes the sheet at once, as
    // the desktop's popover does: the question stands alone, and
    // cancelling it leaves the person and no sheet.
    app.answer_dialogs_myself();
    app.tap("role:button[Dee，管理员]");
    app.tap("role:button[移出服务器]");
    until(app, "the question alone", |a| {
        a.pending_dialog().is_some() && named(a, "Dee的音量").is_none()
    });
    app.answer_dialog(DialogAnswer::Press("取消".into()))
        .unwrap();
    assert!(
        named(app, "Dee，管理员").is_some() && named(app, "Dee的音量").is_none(),
        "{os:?}: cancel keeps Dee and opens no sheet"
    );
    // Confirmed, the removal goes through, though the sheet that chose it
    // is gone by then.
    copy_invite(app);
    until(app, "an invite for Eve", |a| {
        a.screen().clipboard().is_some_and(|l| l != admin_link)
    });
    let eve_link = app.screen().clipboard().unwrap().to_owned();
    let _eve = Peer::join_by_link(&dirs.join("eve"), &eve_link, "Eve");
    until(app, "Eve in", |a| named(a, "Eve").is_some());
    app.tap("role:button[Eve]");
    app.tap("role:button[移出服务器]");
    until(app, "the question on Eve", |a| a.pending_dialog().is_some());
    app.answer_dialog(DialogAnswer::Press("移出服务器".into()))
        .unwrap();
    until(app, "Eve out", |a| named(a, "Eve").is_none());

    server_menu(app, "服务器设置…");
    let cy = "label:Cy，管理员，在线";
    until(app, "the members, 老许 told apart", |a| {
        a.screen().count(cy).unwrap() == 1
            && twins
                .iter()
                .all(|t| a.screen().count(&format!("label:{t}，在线")).unwrap() == 1)
    });

    app.clear("id:server-name").unwrap();
    app.type_text("id:server-name", "断桥").unwrap();
    app.submit("id:server-name").unwrap();
    // The question before 移除服务器 names it 断桥 too.
    until(app, "the server renamed", |a| {
        a.screen().input_text("id:server-name").unwrap() == Some("断桥")
    });

    // A channel's voice quality and the relay's bitrate go to the server,
    // which sends them back to every member.
    choose(app, "label:大厅的音质，标准", "2");
    until(app, "the lobby's voice at its highest", |a| {
        a.count("label:大厅的音质，最高") == 1
    });
    choose(app, "label:中转上限，4 Mbps", "6");
    until(app, "the relay at 8 Mbps", |a| {
        a.count("label:中转上限，8 Mbps") == 1
    });

    // An icon the core cannot read says so in the sheet.
    choose(app, "label:服务器图标", "choose");
    until(app, "the icon picker", |a| a.pending_pick().is_some());
    app.answer_pick(vec![broken()]).unwrap();
    until(app, "why the icon was of no use", |a| {
        named(a, howl_ui::strings::IMAGE_UNREADABLE.get()).is_some()
    });

    choose(app, cy, "revoke");
    until(app, "Cy no admin", |a| a.count("label:Cy，在线") == 1);

    app.answer_dialogs_myself();
    let gone = format!("label:{}，在线", twins[0]);
    choose(app, &gone, "remove");
    until(app, "the question", |a| a.pending_dialog().is_some());
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some(format!("移出 {}？", twins[0]).as_str()),
        "{os:?}: the question names the one chosen"
    );
    app.answer_dialog(DialogAnswer::Press("取消".into()))
        .unwrap();
    app.tick(200);
    assert!(
        app.screen().count(&gone).unwrap() == 1,
        "{os:?}: cancel keeps {}",
        twins[0]
    );
    choose(app, &gone, "remove");
    until(app, "the question again", |a| a.pending_dialog().is_some());
    app.answer_dialog(DialogAnswer::Press("移出服务器".into()))
        .unwrap();
    until(app, "one 老许 out, the other's suffix gone", |a| {
        a.screen().count(&gone).unwrap() == 0 && a.count("label:老许，在线") == 1
    });

    // With Dee an admin too, this user steps down and loses the settings
    // and the full list.
    choose(app, me, "revoke");
    until(app, "the settings closed by the step down", |a| {
        a.count("id:server-name") == 0 && named(a, "林舟（你）").is_some()
    });
    drop(xu);
}

/// As a member: the card's invite key is the one entry that copies a
/// link, valid for 14 days with no choice; 邀请链接… lists this user's own
/// link, and 撤销 ends it.
fn invite_links(app: &mut Headless, menus: &Menus, os: Os) {
    let link = |a: &Headless| a.screen().clipboard().and_then(Invite::parse);
    to_channels(app);
    let menu = menus.of(app, "id:server-menu");
    let copies: Vec<_> = (labels(&menu).into_iter())
        .filter(|l| l.starts_with("复制"))
        .collect();
    assert!(copies.is_empty(), "{os:?}: a member's menu copies nothing");
    app.set_clipboard(None);
    copy_invite(app);
    until(app, "the link copied", |a| {
        link(a).is_some_and(|l| l.token.is_some())
    });
    server_menu(app, "邀请链接…");
    until(app, "this user's own link alone", |a| {
        a.count("id:invite-row") == 1 && a.count("label:成员邀请，14 天后过期") == 1
    });
    if os == Os::Ios {
        under_ios_bar(app, "id:invite-row");
    }
    app.press("role:button[撤销，成员邀请，14 天后过期]")
        .unwrap();
    until(app, "no link left", |a| {
        a.screen().shows("没有有效的邀请链接")
    });
    app.back().unwrap();
    until(app, "the sheet closed", |a| {
        !a.screen().shows("没有有效的邀请链接")
    });
}

/// Whether this user shares: the share key says so when it is a plain
/// key; as the system's menu, which the headless engine shows no label
/// for, this user's own tile with who watches it does.
fn sharing(app: &Headless) -> Option<Checked> {
    let key = app.screen().accessibility(Some("id:share")).ok()??;
    if key.pressed.is_some() {
        return key.pressed;
    }
    let own = app.screen().count("id:watchers").ok()? > 0;
    Some(if own { Checked::True } else { Checked::False })
}

/// What the dock's text says of the call to a screen reader: the channel,
/// then the server or what is wrong, then the signal.
fn call_line(app: &Headless) -> String {
    app.screen()
        .accessibility(Some("id:dock-line"))
        .ok()
        .flatten()
        .map(|n| n.name)
        .unwrap_or_default()
}

/// 共享屏幕 on the call bar: 屏幕 shares the pick and 停止共享 stops it at
/// once; 摄像头 asks for the camera and says so when refused, and a camera
/// shared offers 切换镜头 and 停止共享, keeps the phone's screen on, and
/// pauses while the app is in the back, as `xu`, in the channel, sees.
/// While a share runs, its tile names who watches; the call bar keeps its
/// place.
fn share(app: &mut Headless, video: &FakeVideo, xu: &Peer) {
    use howl_ui::core::{Lens, ShareSource};
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            howl_mobile::set_camera_hook(None);
        }
    }
    let _reset = Reset;
    let sees = |paused| {
        move |_: &Headless| {
            xu.sees_sharing("林舟")
                .is_some_and(|s| s.kind == ShareKind::Camera && s.paused == paused)
        }
    };
    let bar = place(app, "id:call");
    let goals = video.goals().len();
    let choose = |app: &mut Headless, item: &str| {
        let id = match item {
            "屏幕" => "screen",
            "摄像头" => "camera",
            "切换镜头" => "switch-lens",
            "停止共享" => "stop",
            _ => panic!("no share choice {item}"),
        };
        choose(app, "id:share", id);
        app.tick(50);
    };
    assert_eq!(sharing(app), Some(Checked::False));
    choose(app, "屏幕");
    until(app, "the screen shared", |a| {
        sharing(a) == Some(Checked::True)
    });
    assert!(!held(app, "screen-kept-on"), "a share of the screen");
    choose(app, "停止共享");
    until(app, "the share stopped at once", |a| {
        sharing(a) == Some(Checked::False)
    });

    howl_mobile::set_camera_hook(Some(Box::new(|| false)));
    choose(app, "摄像头");
    until(app, "no camera", |a| named(a, "没有摄像头权限").is_some());
    howl_mobile::set_camera_hook(Some(Box::new(|| true)));
    choose(app, "摄像头");
    until(app, "the camera shared, the screen kept on", |a| {
        sharing(a) == Some(Checked::True) && held(a, "screen-kept-on")
    });
    until(app, "老许 sees the camera", sees(false));
    // While it shares, its tile names who watches.
    let line = |a: &Headless, who: &str| named(a, who).is_some();
    until(app, "no watchers", |a| line(a, "无人观看"));
    let mine = xu.sees_sharing("林舟").unwrap().id;
    let watch = |share| Action::Watch {
        server: xu.server,
        share,
    };
    xu.client.act(watch(Some(mine)));
    until(app, "老许 watches", |a| line(a, "老许 正在观看"));
    xu.client.act(watch(None));
    until(app, "老许 left", |a| line(a, "无人观看"));
    let away = |e: &mut Environment| e.lifecycle = Lifecycle::Background;
    app.set_environment("background", away).unwrap();
    until(app, "老许 sees it paused", sees(true));
    app.set_environment("active", |e| e.lifecycle = Lifecycle::Active)
        .unwrap();
    until(app, "老许 sees it again", sees(false));
    choose(app, "切换镜头");
    until(app, "the back camera", |a| {
        named(a, "切换镜头").is_none()
            && video.goals().last() == Some(&Some(ShareSource::Camera(Lens::Back)))
    });
    choose(app, "停止共享");
    until(app, "the camera stopped", |a| {
        sharing(a) == Some(Checked::False) && !held(a, "screen-kept-on")
    });
    until(app, "老许 sees it end", |_| {
        xu.sees_sharing("林舟").is_none()
    });
    let front = Some(ShareSource::Camera(Lens::Front));
    let back = Some(ShareSource::Camera(Lens::Back));
    let screen = Some(ShareSource::Screen(0));
    assert_eq!(
        video.goals()[goals..],
        [screen, None, front, back, None],
        "the goals the device held"
    );
    assert_eq!(place(app, "id:call"), bar, "the call bar keeps its place");
}

#[test]
fn a_dead_core_shows_a_page() {
    both_os(|os, _| core_died(os));
}

#[test]
fn every_flow_on_an_iphone() {
    every_flow(Os::Ios);
}

#[test]
fn every_flow_on_an_android_phone() {
    every_flow(Os::Android);
}

fn every_flow(os: Os) {
    let Some(_one) = own_app() else { return };
    let mut covered = flows(os);
    newer_data(os);
    covered.push(flows::NEWER_DATA);
    unreadable_data(os);
    covered.push(flows::UNREADABLE_DATA);
    core_died(os);
    covered.push(flows::CORE_DIED);
    language(os);
    covered.push(flows::LANGUAGE);
    check_update(os);
    covered.push(flows::CHECK_UPDATE);
    mic_test(os);
    covered.push(flows::MIC_TEST);
    identity_file(os);
    covered.push(flows::IDENTITY_FILE);
    mention_list(os);
    covered.push(flows::MENTION_LIST);
    command_list(os);
    covered.push(flows::COMMAND_LIST);
    bot_card(os);
    covered.push(flows::BOT_CARD);
    reply(os);
    covered.push(flows::REPLY);
    recall(os);
    covered.push(flows::RECALL);
    covered.extend(stickers(os));
    covered.sort_unstable();
    // The phone has no windows, no tray and no login item. Once it
    // drives one of these, this fails until the exception goes.
    let desktop = [
        flows::SHARE_QUALITY,
        flows::POP_OUT,
        flows::TRAY_MENU,
        flows::KEEP_RUNNING,
        flows::LAUNCH_AT_LOGIN,
    ];
    let mut all: Vec<_> = flows::FLOWS
        .iter()
        .copied()
        .filter(|f| !desktop.contains(f))
        .collect();
    all.sort_unstable();
    assert_eq!(covered, all, "{os:?} runs every flow");
}

/// The heads and the rows of the mention list, in its order.
fn mentions(app: &Headless) -> Vec<String> {
    listed(app, "id:mentions")
}

/// The heads and the rows of the list `list`, in its order.
fn listed(app: &Headless, list: &str) -> Vec<String> {
    let root = app.screen().accessibility(Some(list)).ok().flatten();
    let mut stack: Vec<_> = root.into_iter().collect();
    let mut out = Vec::new();
    while let Some(n) = stack.pop() {
        let item = matches!(
            n.role,
            Some(AccessibilityRole::Header | AccessibilityRole::Button)
        );
        if item {
            out.push(n.name.clone());
        }
        stack.extend(n.children.into_iter().rev());
    }
    out
}

/// `@` in the chat's field lists who is online over the composer: the
/// people in this channel, then the others, then the bots. Typing
/// filters it, by pinyin too; a tap writes the mention, and the message
/// mentions the one picked.
fn mention_list(os: Os) {
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path();
    let dice = howl_server::Keypair::generate();
    let scopes = howl_client::Scopes::PRESENCE | howl_client::Scopes::CHAT_WRITE;
    let (link, key) = bot_server("杭州", vec![(*dice.public(), "Dice", scopes)]);
    let lan = Peer::join(&dir.join("lan"), &link, "阿岚", 0, false);
    let _chen = Peer::join(&dir.join("chen"), &link, "老陈", 1, false);
    let addr = Invite::parse(&link).unwrap().addr.parse().unwrap();
    let _dice = Extension::open(addr, key, dice, None, "Dice", scopes);
    let mut app = start(os, &dir.join("me"));
    welcome(&mut app, &link);
    open_chat(&mut app);
    let field = |a: &Headless| {
        let text = a.screen().input_text("id:message").unwrap();
        text.unwrap_or_default().to_owned()
    };

    app.type_text("id:message", "@").unwrap();
    until(&mut app, "everyone in the list", |a| {
        mentions(a)
            == [
                "这个频道",
                "阿岚",
                "其他在线",
                "老陈",
                "机器人",
                "Dice，机器人",
            ]
    });
    app.type_text("id:message", "a").unwrap();
    until(&mut app, "阿岚 by pinyin", |a| {
        mentions(a) == ["这个频道", "阿岚"]
    });
    app.tap("id:mentions >> role:button[阿岚]");
    until(&mut app, "the mention written", |a| field(a) == "@阿岚 ");
    assert_eq!(app.count("id:mentions"), 0, "{os:?}: the list goes");
    app.type_text("id:message", "八点见").unwrap();
    app.submit("id:message").unwrap();
    until(&mut app, "阿岚 mentioned, the draft gone", |a| {
        lan.mentioned().iter().any(|t| t == "@阿岚 八点见") && field(a).is_empty()
    });

    app.type_text("id:message", "@D").unwrap();
    until(&mut app, "Dice alone", |a| {
        mentions(a) == ["机器人", "Dice，机器人"]
    });
    app.tap("id:mentions >> role:button[Dice，机器人]");
    until(&mut app, "the bot's mention", |a| field(a) == "@Dice ");
}

/// `/` at the start of the chat's field lists the commands of the bots
/// that hear them, each with its bot. A tap writes the command, and the
/// message goes to the bot picked, though another declares the name too.
/// The command shows as a chip, and its message's menu says whose it is.
fn command_list(os: Os) {
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path();
    let (dice, toss) = (
        howl_server::Keypair::generate(),
        howl_server::Keypair::generate(),
    );
    let scopes = howl_client::Scopes::PRESENCE
        | howl_client::Scopes::CHAT_COMMANDS
        | howl_client::Scopes::CHAT_WRITE;
    let (link, key) = bot_server(
        "杭州",
        vec![
            (*dice.public(), "Dice", scopes),
            (*toss.public(), "Toss", scopes),
        ],
    );
    let addr = Invite::parse(&link).unwrap().addr.parse().unwrap();
    let wants = || Wants {
        api: 1,
        version: "1.0".into(),
        scopes,
        about: String::new(),
        commands: vec![howl_client::Command {
            name: "roll".into(),
            args: "[NdM]".into(),
            about: "掷骰子".into(),
        }],
    };
    let dice = Extension::open_with(addr, key, dice, None, "Dice", wants());
    let toss = Extension::open_with(addr, key, toss, None, "Toss", wants());
    let mut app = start(os, &dir.join("me"));
    let menus = Menus::keep(&mut app);
    welcome(&mut app, &link);
    open_chat(&mut app);
    let field = |a: &Headless| {
        let text = a.screen().input_text("id:message").unwrap();
        text.unwrap_or_default().to_owned()
    };
    let sent = |a: &mut Headless| until(a, "the draft gone", |a| field(a).is_empty());
    let roll = |a: &mut Headless, bot: usize, args: &str| {
        sent(a);
        a.type_text("id:message", "/ro").unwrap();
        until(a, "each bot's /roll", |a| {
            listed(a, "id:commands") == ["/roll [NdM]，掷骰子，Dice", "/roll [NdM]，掷骰子，Toss"]
        });
        a.tap(&format!("id:command-row >> nth={bot}"));
        until(a, "the command written", |a| field(a) == "/roll ");
        assert_eq!(a.count("id:commands"), 0, "{os:?}: the list goes");
        a.type_text("id:message", args).unwrap();
        a.submit("id:message").unwrap();
    };

    roll(&mut app, 1, "2d20");
    let heard = Some(("roll".to_owned(), "/roll 2d20".to_owned()));
    assert_eq!(toss.command(), heard, "{os:?}: the bot picked hears it");
    until(&mut app, "the command's chip", |a| {
        let chip = a.screen().span_style("id:command");
        chip.is_ok_and(|c| c.background.is_some())
    });
    let (title, _) = menus.held(&app, "id:said");
    assert_eq!(title.as_deref(), Some("Toss的命令"), "{os:?}: whose it is");

    // A name two bots declare, typed whole, waits for a pick: send sends
    // nothing, and the list stays.
    sent(&mut app);
    app.type_text("id:message", "/roll 3d6").unwrap();
    app.submit("id:message").unwrap();
    until(&mut app, "the pick waits", |a| {
        field(a) == "/roll 3d6" && listed(a, "id:commands").len() == 2
    });
    app.tap("id:command-row >> nth=0");
    until(&mut app, "the pick kept the args", |a| {
        field(a) == "/roll 3d6"
    });
    app.submit("id:message").unwrap();
    // What Dice hears first is the one sent to it: the first went to
    // Toss alone.
    let heard = Some(("roll".to_owned(), "/roll 3d6".to_owned()));
    assert_eq!(dice.command(), heard, "{os:?}: the pick decides");
    roll(&mut app, 0, "1d6");
    let heard = Some(("roll".to_owned(), "/roll 1d6".to_owned()));
    assert_eq!(dice.command(), heard, "{os:?}: Dice heard its own");

    // An `@` in the arguments of a command that waits for a pick: the @
    // list takes the place of the / list, until send asks for the pick.
    sent(&mut app);
    app.type_text("id:message", "/roll @").unwrap();
    until(&mut app, "the @ list", |a| a.count("id:mentions") == 1);
    assert_eq!(app.count("id:commands"), 0, "{os:?}: one list at a time");
    app.submit("id:message").unwrap();
    until(&mut app, "the pick asked for", |a| {
        listed(a, "id:commands").len() == 2 && a.count("id:mentions") == 0
    });
    assert_eq!(field(&app), "/roll @", "{os:?}: the draft stays");
}

/// The selector of the message that says `text`, if it shows.
fn message_of(app: &Headless, text: &str) -> Option<String> {
    (nodes(app).into_iter())
        .filter(|n| n.role == Some(AccessibilityRole::Text))
        .map(|n| n.name)
        .find(|n| n.ends_with(&format!("：{text}")) || n.ends_with(&format!("，{text}")))
        .map(|n| format!("label:{n}"))
}

/// The selector of the message that says `text`, once it shows.
fn said(app: &mut Headless, text: &str) -> String {
    until(app, text, |a| message_of(a, text).is_some());
    message_of(app, text).unwrap()
}

/// The menu a long press on a message opens, a red item with a `!`.
fn held_items(menus: &Menus, app: &mut Headless, text: &str) -> Vec<String> {
    let at = said(app, text);
    let (_, items) = menus.held(app, &at);
    let item = |i: Item| match i.destructive {
        true => format!("{}!", i.label),
        false => i.label,
    };
    items.into_iter().map(item).collect()
}

/// What the line over the field says the draft answers.
fn answering(app: &Headless) -> Option<String> {
    (nodes(app).into_iter())
        .map(|n| n.name)
        .find(|n| n.starts_with("正在回复 "))
}

/// A message held opens its menu; 回复 puts what it answers over the
/// field, and the reply sent has it over its words. A press there pages
/// back to the original and marks it for a while.
fn reply(os: Os) {
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path();
    let (link, _) = server("杭州");
    let lan = Peer::join(&dir.join("lan"), &link, "阿岚", 0, false);
    lan.say("人齐了吗？");
    let mut app = start(os, &dir.join("me"));
    let menus = Menus::keep(&mut app);
    welcome(&mut app, &link);
    open_chat(&mut app);

    assert_eq!(
        held_items(&menus, &mut app, "人齐了吗？"),
        ["回复", "复制"],
        "{os:?}"
    );
    let asked = said(&mut app, "人齐了吗？");
    let field = place(&app, "id:message");
    choose_held(&mut app, &asked, "reply");
    app.wait_id("id:reply-bar");
    let line = "正在回复 阿岚：人齐了吗？";
    assert_eq!(answering(&app).as_deref(), Some(line), "{os:?}");
    assert_eq!(place(&app, "id:message"), field, "{os:?}: the field stays");
    let bar = place(&app, "id:reply-bar");
    assert!(bar.1 + bar.3 <= field.1, "{os:?}: over the field");
    caret_put(&mut app, 0);
    app.type_text("id:message", "@").unwrap();
    app.wait_id("id:mentions");
    let list = place(&app, "id:mentions");
    assert!(list.1 + list.3 <= bar.1, "{os:?}: a list over the bar");
    app.clear("id:message").unwrap();
    // The × takes it back, and the draft stays.
    app.type_text("id:message", "快了").unwrap();
    app.tap("id:cancel-reply");
    until(&mut app, "the reply dropped", |a| answering(a).is_none());
    choose_held(&mut app, &asked, "reply");
    app.wait_id("id:reply-bar");
    app.submit("id:message").unwrap();
    let answer = said(&mut app, "快了");
    assert!(
        answer.ends_with("：回复 阿岚：人齐了吗？，快了"),
        "{os:?}: {answer}"
    );
    until(&mut app, "the reply gone with its draft", |a| {
        answering(a).is_none()
    });

    // Then enough for a page more, and a reply to a line before it.
    let line = |i: usize| format!("旧事{i}：{}", "很久以前的一段往事".repeat(5));
    for i in 1..=40 {
        lan.say(&line(i));
    }
    lan.reply(&line(5), "说的是这条");
    said(&mut app, "说的是这条");
    // A phone that joins now holds the last page alone.
    drop(app);
    let mut app = start(os, &dir.join("late"));
    welcome(&mut app, &link);
    open_chat(&mut app);
    said(&mut app, "说的是这条");
    let older = message_of(&app, &line(5));
    assert_eq!(older, None, "{os:?}: older than the page");
    let quote = (nodes(&app).into_iter())
        .map(|n| n.name)
        .find(|n| n.starts_with("回复 阿岚：旧事5：") && n.ends_with("，跳到原消息"));
    app.tap(&format!("role:button[{}]", quote.expect("its quote")));
    let original = said(&mut app, &line(5));
    until(&mut app, "the original in the middle", |a| {
        let (_, top, _, height) = place(a, "id:messages");
        let (_, y, _, h) = place(a, &original);
        ((y + h / 2.0) - (top + height / 2.0)).abs() < 2.0
    });
    let fill = |a: &Headless| {
        let style = a.screen().view_style(&original).unwrap();
        style.and_then(|s| s.background_color)
    };
    let flash = Some(
        howl_ui::theme::Theme::Light
            .palette()
            .fill_mention
            .to_packed()
            .0,
    );
    until(&mut app, "the original marked", |a| fill(a) == flash);
    until(&mut app, "as any other", |a| fill(a) != flash);

    // A screen reader goes there with the reply's action.
    app.scroll("id:messages", px(100_000.0)).unwrap();
    let reply = said(&mut app, "说的是这条");
    app.engine().control().dispatch_event(
        app.screen().id(&reply).unwrap(),
        nsh_core::EventKind::AccessibilityAction,
        nsh_core::EventPayload::Map(vec![(
            "actionName",
            nsh_core::PayloadValue::Str("original".into()),
        )]),
    );
    until(&mut app, "the original marked again", |a| fill(a) == flash);
}

/// 撤回 in a message's menu leaves a gray line in its place for all; a
/// reply to it no longer says what it was, and an admin deletes others'.
fn recall(os: Os) {
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path();
    let (admin, mut links) = staffed_server(1);
    let lan = Peer::join_by_link(&dir.join("lan"), &links.pop().unwrap(), "阿岚");
    let mut app = start(os, &dir.join("me"));
    let menus = Menus::keep(&mut app);
    welcome(&mut app, &admin);
    open_chat(&mut app);
    app.type_text("id:message", "发错了").unwrap();
    app.submit("id:message").unwrap();
    lan.reply("发错了", "啥意思");
    let theirs = said(&mut app, "啥意思");
    assert_eq!(
        held_items(&menus, &mut app, "啥意思"),
        ["回复", "复制", "删除!"],
        "{os:?}: an admin's"
    );
    choose_held(&mut app, &theirs, "reply");
    app.wait_id("id:reply-bar");

    let mine = "id:said >> nth=0";
    assert_eq!(
        held_items(&menus, &mut app, "发错了"),
        ["回复", "复制", "撤回!"],
        "{os:?}"
    );
    choose_held(&mut app, mine, "recall");
    let line = |a: &Headless, words: &str| nodes(a).iter().any(|n| n.name.starts_with(words));
    until(&mut app, "the gray line", |a| {
        line(a, "林舟 撤回了一条消息，")
    });
    until(&mut app, "the quote without its words", |a| {
        (nodes(a).iter()).any(|n| n.name.ends_with("：原消息已撤回，啥意思"))
    });
    assert!(!nodes(&app).iter().any(|n| n.name.contains("发错了")));
    app.wait_gone("text:发错了");
    assert_eq!(
        app.count("text:发错了"),
        0,
        "{os:?}: gone from the quote too"
    );

    // The draft drops a reply to a message deleted while it is written.
    app.type_text("id:message", "没事").unwrap();
    let theirs = said(&mut app, "啥意思");
    choose_held(&mut app, &theirs, "recall");
    until(&mut app, "the admin's gray line", |a| {
        line(a, "阿岚 的消息已被管理员删除，")
    });
    assert!(answering(&app).is_none(), "{os:?}");
    assert_eq!(
        app.screen().input_text("id:message").unwrap(),
        Some("没事"),
        "{os:?}"
    );
}

/// A PNG of `width` × `height` as the system's picker gives it.
fn picked(width: u32, height: u32) -> nsh_core::picker::PickedFile {
    let pixels = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([x as u8, y as u8, (width / 2) as u8])
    });
    let mut png = std::io::Cursor::new(Vec::new());
    pixels.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let data = nsh_core::ImageData::from(png.into_inner());
    nsh_core::picker::PickedFile::new("sticker.png", "image/png", data)
}

/// An admin fills the server's set on its settings page. The key in the
/// field puts the set in place of the keyboard, where a tap sends one, with
/// the reply and without the text of the draft. Another's joins 我的表情 from
/// the message's menu, and leaves it from its own.
fn stickers(os: Os) -> [&'static str; 3] {
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path();
    let (admin, mut links) = staffed_server(1);
    let lan = Peer::join_by_link(&dir.join("lan"), &links.pop().unwrap(), "阿岚");
    let mut app = start(os, &dir.join("me"));
    app.answer_picks_myself();
    let menus = Menus::keep(&mut app);
    welcome(&mut app, &admin);
    open_my_channel(&mut app);
    to_channels(&mut app);
    server_menu(&mut app, "服务器设置…");
    app.wait_id("id:settings-stickers");
    app.tap("id:settings-stickers");
    app.wait_id("id:add-stickers");
    let shows = |a: &Headless, words: &str| a.screen().shows(words);
    until(&mut app, "an empty set", |a| shows(a, "0 / 200"));
    choose(&mut app, "id:add-stickers", "files");
    until(&mut app, "the picker of files", |a| {
        a.pending_pick().is_some()
    });
    app.answer_pick(vec![picked(300, 200), picked(48, 40), broken()])
        .unwrap();
    until(&mut app, "two of the three, and why one is not", |a| {
        a.count("id:sticker-tile") == 2
            && shows(a, "2 / 200")
            && shows(a, "无法读取这张图片")
            && a.count("id:stickers-left") == 0
    });
    choose(&mut app, "id:add-stickers", "photos");
    until(&mut app, "the photo picker", |a| a.pending_pick().is_some());
    app.answer_pick(vec![picked(90, 90)]).unwrap();
    until(&mut app, "a third", |a| a.count("id:sticker-tile") == 3);
    choose(&mut app, "id:sticker-tile >> nth=2", "remove");
    until(&mut app, "it taken out", |a| {
        a.count("id:sticker-tile") == 2 && shows(a, "2 / 200")
    });
    close_sheet(&mut app, 1, "id:settings-stickers");

    lan.say("人齐了吗？");
    open_chat(&mut app);
    let asked = said(&mut app, "人齐了吗？");
    choose_held(&mut app, &asked, "reply");
    app.wait_id("id:reply-bar");
    caret_put(&mut app, 0);
    app.type_text("id:message", "先说一句").unwrap();
    let field = place(&app, "id:message");
    app.tap("id:stickers");
    app.wait_id("id:sticker-picker");
    until(&mut app, "the set", |a| a.count("id:sticker-cell") == 2);
    for name in ["表情 1", "表情 2"] {
        assert!(nodes(&app).iter().any(|n| n.name == name), "{os:?}: {name}");
    }
    let (_, top, _, high) = place(&app, "id:sticker-picker");
    let page = place(&app, "id:page-chat");
    assert_eq!(top + high, page.1 + page.3, "{os:?}: to the page's end");
    let over = place(&app, "id:message");
    assert!(
        over.1 < field.1 && over.1 + over.3 <= top,
        "{os:?}: under the field"
    );
    // The keyboard comes back in its place.
    app.tap("id:stickers");
    app.wait_gone("id:sticker-picker");
    app.tap("id:stickers");
    app.wait_id("id:sticker-cell");
    if os == Os::Android {
        app.back().unwrap();
        app.wait_gone("id:sticker-picker");
        app.wait_id("id:message");
        app.tap("id:stickers");
        app.wait_id("id:sticker-cell");
    }
    app.tap("id:sticker-cell >> nth=1");
    until(&mut app, "it sent with the reply", |a| {
        a.count("id:sticker") == 1 && a.count("id:quote") == 1 && answering(a).is_none()
    });
    assert_eq!(app.count("id:sticker-picker"), 0, "{os:?}: closed");
    let (_, _, w, h) = place(&app, "id:sticker");
    assert_eq!((w, h), (48.0, 40.0), "{os:?}: a small one keeps its size");
    let text = app.screen().input_text("id:message").unwrap();
    assert_eq!(text, Some("先说一句"), "{os:?}: the text stays");

    lan.say_sticker(lan.stickers()[0]);
    let hers = "id:sticker >> nth=1";
    until(&mut app, "hers", |a| a.count("id:sticker") == 2);
    let (_, _, w, h) = place(&app, hers);
    assert_eq!((w, h), (120.0, 80.0), "{os:?}");
    let label = "添加到我的表情";
    let offered = |a: &Headless, enabled: bool| {
        let (_, items) = menus.held(a, hers);
        (items.iter()).any(|i| i.label == label && i.disabled != enabled)
    };
    until(&mut app, "its file here", |a| offered(a, true));
    choose_held(&mut app, hers, "keep-sticker");
    until(&mut app, "it kept", |a| {
        !offered(a, true) && !offered(a, false)
    });
    app.tap("id:stickers");
    app.wait_id("id:sticker-picker");
    app.tap("role:tab[我的]");
    app.wait_id("id:add-stickers");
    until(&mut app, "mine", |a| a.count("id:sticker-cell") == 1);
    choose_held(&mut app, "id:sticker-cell", "remove");
    until(&mut app, "none of mine", |a| {
        a.count("id:sticker-cell") == 0 && shows(a, "没有表情")
    });
    [flows::STICKER_SEND, flows::STICKER_KEEP, flows::STICKER_SET]
}

/// An admin moves this user while the picker is open: it closes, as it
/// offered the stickers to the chat before.
#[test]
fn the_sticker_picker_closes_with_its_conversation() {
    both_os(|os, dir| {
        let (admin, mut links) = staffed_server(1);
        let lan = Peer::join_by_link(&dir.join("lan"), &admin, "阿岚");
        lan.add_sticker(howl_client::harness::face(1, 60));
        let mut app = enter(os, &dir.join("me"), &links.pop().unwrap());
        open_chat(&mut app);
        app.wait_id("id:stickers");
        app.tap("id:stickers");
        app.wait_id("id:sticker-cell");
        lan.client.act(howl_client::Action::Admin {
            server: lan.server,
            change: howl_client::AdminChange::MoveUser {
                user: lan.user("林舟").unwrap(),
                channel: id_of(1),
            },
        });
        app.wait_gone("id:sticker-picker");
    });
}

/// A sticker whose picture did not come yet is not sent: the user did not
/// see it. The picker stays, and once the picture is here a tap sends it.
#[test]
fn a_sticker_goes_only_once_its_picture_shows() {
    both_os(|os, dir| {
        let (admin, mut links) = staffed_server(1);
        let lan = Peer::join_by_link(&dir.join("lan"), &admin, "阿岚");
        lan.add_sticker(howl_client::harness::face(1, 60));
        let pipe = Pipe::to(&links.pop().unwrap());
        let mut app = enter(os, &dir.join("me"), &pipe.link);
        open_chat(&mut app);
        app.wait_id("id:stickers");
        pipe.hold();
        app.tap("id:stickers");
        app.wait_id("id:sticker-cell");
        app.tap("id:sticker-cell");
        let shown = |a: &Headless| (a.count("id:sticker-picker"), a.count("id:sticker"));
        assert_eq!(shown(&app), (1, 0), "{os:?}: nothing sent");
        // A new link brings what the held one lost.
        pipe.cut(false);
        let deadline = std::time::Instant::now() + WAIT;
        while shown(&app) != (0, 1) {
            assert!(std::time::Instant::now() < deadline, "{os:?}: never sent");
            if app.count("id:sticker-cell") == 1 {
                app.tap("id:sticker-cell");
            }
            app.wait(Duration::from_millis(50)).unwrap();
        }
    });
}

/// A drop the app hides changes nothing in an open chat: the sticker
/// picker stays, and the field and its keys do not dim. A sticker tapped
/// meanwhile goes nowhere and closes nothing; once the link is back it goes.
#[test]
fn a_link_back_within_the_grace_keeps_the_sticker_picker() {
    const GRACE: Duration = Duration::from_secs(1);
    both_os(|os, dir| {
        let (admin, mut links) = staffed_server(1);
        let lan = Peer::join_by_link(&dir.join("lan"), &admin, "阿岚");
        lan.add_sticker(howl_client::harness::face(1, 60));
        let pipe = Pipe::to(&links.pop().unwrap());
        let mut app = enter(os, &dir.join("me"), &pipe.link);
        open_chat(&mut app);
        app.wait_id("id:stickers");
        app.tap("id:stickers");
        app.wait_id("id:sticker-cell");
        let look = |a: &Headless| {
            let of = |id: &str| a.screen().view_style(id).unwrap().map(|s| s.opacity);
            [
                "id:message",
                "id:stickers",
                "id:attach-image",
                "id:attach-file",
            ]
            .map(of)
        };
        let lit = look(&app);
        let linked = |a: &Headless| a.screen().enabled("id:stickers").unwrap_or(false);
        let cut = std::time::Instant::now();
        pipe.cut(false);
        let mut dropped = false;
        while cut.elapsed() < GRACE + Duration::from_millis(500) {
            app.tick(10);
            assert_eq!(
                app.count("id:sticker-picker"),
                1,
                "{os:?}: {:?}",
                cut.elapsed()
            );
            assert_eq!(look(&app), lit, "{os:?}: {:?}", cut.elapsed());
            if !linked(&app) && !dropped {
                dropped = true;
                app.tap("id:sticker-cell");
            }
        }
        assert!(dropped, "{os:?}: the link never dropped");
        assert_eq!(app.count("id:sticker"), 0, "{os:?}: nothing sent");
        until(&mut app, "the link back", linked);
        app.tap("id:sticker-cell");
        until(&mut app, "it sent, the picker closed", |a| {
            a.count("id:sticker") == 1 && a.count("id:sticker-picker") == 0
        });
    });
}

/// A drop the app hides takes no action from the open sheet of a person;
/// while the link is down they take no press.
#[test]
fn a_link_back_within_the_grace_keeps_an_admin_s_actions() {
    const GRACE: Duration = Duration::from_secs(1);
    both_os(|os, dir| {
        let (admin, members) = staffed_server(1);
        let _xu = Peer::join_by_link(&dir.join("xu"), &members[0], "老许");
        let pipe = Pipe::to(&admin);
        let mut app = enter(os, &dir.join("me"), &pipe.link);
        until(&mut app, "老许 there", |a| named(a, "老许").is_some());
        app.tap("role:button[老许]");
        let ban = "role:button[封禁…]";
        until(&mut app, "the sheet", |a| a.count(ban) == 1);
        let cut = std::time::Instant::now();
        pipe.cut(false);
        let mut dropped = false;
        while cut.elapsed() < GRACE + Duration::from_millis(500) {
            app.tick(10);
            assert_eq!(app.count(ban), 1, "{os:?}: {:?}", cut.elapsed());
            dropped |= !app.screen().enabled(ban).unwrap();
        }
        assert!(dropped, "{os:?}: the link never dropped");
        until(&mut app, "the link back", |a| {
            a.screen().enabled(ban).unwrap()
        });
    });
}

/// The keys at the field's end take their full 44 points side by side, and
/// leave the field room on the narrowest phone.
#[test]
fn the_keys_in_the_field_do_not_overlap() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let mut app = enter(os, &dir.join("me"), &link);
        open_chat(&mut app);
        app.wait_id("id:stickers");
        for width in [320.0, 393.0] {
            Phone::upright(width, 700.0, 20.0, 0.0).apply(&mut app);
            let (smile, _, w, h) = place(&app, "id:stickers");
            let (send, _, sw, sh) = place(&app, "id:send");
            assert_eq!((w, h, sw, sh), (44.0, 44.0, 44.0, 44.0), "{os:?} {width}");
            assert!(smile + w <= send, "{os:?} {width}: {smile} {send}");
            let (field, _, room, _) = place(&app, "id:message");
            assert!(field + room <= smile, "{os:?} {width}: under the key");
        }
    });
}

/// The dice bot, which says what it does and has `/roll`, on the server
/// at `addr`, whose operator granted it `dice_scopes`.
fn open_dice(addr: &str, key: howl_client::ServerKey, me: howl_server::Keypair) -> Extension {
    let wants = howl_client::harness::Wants {
        api: 1,
        version: "1.0".into(),
        scopes: dice_scopes(),
        about: "掷骰子，结果发在频道里".into(),
        commands: vec![howl_client::Command {
            name: "roll".into(),
            args: "[NdM]".into(),
            about: "掷骰子，默认 1d6".into(),
        }],
    };
    Extension::open_with(addr.parse().unwrap(), key, me, None, "Dice", wants)
}

/// What the dice bot asks for and the operator grants it.
fn dice_scopes() -> howl_client::Scopes {
    use howl_client::Scopes;
    Scopes::PRESENCE | Scopes::CHAT_COMMANDS | Scopes::CHAT_WRITE
}

/// The card of the dice bot, by its header.
const DICE_CARD: &str = "role:header[Dice，机器人，在线]";

/// A tap on a bot opens its card, never the volume: what it does, its
/// command, what it may do. The command opens the chat with `/roll ` in
/// the field, the caret after it, and sends nothing. The room page gives
/// a bot no card; a bot's face in the chat opens its card too. Only an
/// admin has 管理扩展, which opens the extension's page.
fn bot_card(os: Os) {
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path();
    let key = howl_server::Keypair::generate();
    let (link, server) = bot_server("杭州", vec![(*key.public(), "Dice", dice_scopes())]);
    let addr = Invite::parse(&link).unwrap().addr;
    let dice = open_dice(&addr, server, key);
    let mut app = start(os, &dir.join("me"));
    welcome(&mut app, &link);

    let row = "role:button[Dice，机器人]";
    until(&mut app, "Dice in the tree", |a| a.count(row) == 1);
    app.tap(row);
    let roll = "role:button[填入 /roll [NdM]，掷骰子，默认 1d6]";
    until(&mut app, "the card", |a| {
        a.count(DICE_CARD) == 1
            && a.screen().shows("掷骰子，结果发在频道里")
            && a.count(roll) == 1
            && a.screen().shows("接收发给它的命令")
            && a.screen().shows("发消息")
    });
    assert_eq!(app.count("id:volume"), 0, "{os:?}: no volume for a bot");
    assert!(
        named(&app, "管理扩展").is_none(),
        "{os:?}: a member does not manage it"
    );

    app.tap(roll);
    app.wait_for_within("id:page-chat", WAIT).unwrap();
    let field = |a: &Headless| {
        let text = a.screen().input_text("id:message").unwrap();
        text.unwrap_or_default().to_owned()
    };
    until(&mut app, "the command in the field", |a| {
        field(a) == "/roll " && a.count(DICE_CARD) == 0
    });
    // The field has the focus with the caret at its end: keys go after
    // the command.
    caret_put(&mut app, 6);
    app.press_keys(&["2", "d", "6"]).unwrap();
    until(&mut app, "the arguments typed", |a| field(a) == "/roll 2d6");
    app.submit("id:message").unwrap();
    // The first command the bot hears is this one, so the card sent nothing.
    assert_eq!(
        dice.command(),
        Some(("roll".to_owned(), "/roll 2d6".to_owned())),
        "{os:?}"
    );

    app.back().unwrap();
    app.wait_gone("id:page-chat");
    until(&mut app, "the room page with this user alone", |a| {
        a.count("id:card") == 1
    });

    dice.say(support::id_of(0), "掷出 6 点");
    open_chat(&mut app);
    until(&mut app, "Dice's message", |a| {
        a.screen().shows("掷出 6 点")
    });
    app.tap("id:author-bot");
    until(&mut app, "the card from the chat", |a| {
        a.count(DICE_CARD) == 1
    });
    app.back().unwrap();
    app.wait_gone(DICE_CARD);

    let key = howl_server::Keypair::generate();
    let (link, server) = admin_bot_server((*key.public(), "Dice", dice_scopes()));
    let addr = Invite::parse(&link).unwrap().addr;
    let _admins = open_dice(&addr, server, key);
    to_channels(&mut app);
    add_server(&mut app, &link);
    until(&mut app, "Dice on the admin's server", |a| {
        a.count(row) == 1
    });
    app.tap(row);
    until(&mut app, "the admin's card", |a| {
        a.count(DICE_CARD) == 1 && named(a, "管理扩展").is_some()
    });
    app.tap("role:button[管理扩展]");
    until(&mut app, "the extension's page", |a| {
        a.count("id:extension-fingerprint") == 1
    });
    close_sheet(&mut app, 1, DICE_CARD);
}

/// A phone that cannot show a share marks the sharer with 直播, which is
/// no button, so no tap ends in a share it cannot show.
#[test]
fn a_share_this_phone_cannot_show_is_only_marked() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let _peer = Peer::sharing(&dir.join("xu"), &link, "老许", 0);
        let mut app = launch(os, &dir.join("me"), None);
        welcome(&mut app, &link);
        until(&mut app, "the badge", |a| {
            nodes(a).iter().any(|n| n.name == "直播")
        });
        let badge = nodes(&app).into_iter().find(|n| n.name == "直播").unwrap();
        assert_eq!(badge.role, Some(AccessibilityRole::Text), "{os:?}");
        assert!(named(&app, "观看老许的窗口").is_none(), "{os:?}");
    });
}

/// 激活阈值 is a group with 自动 written beside its switch. Its meter
/// rates the microphone only while the group shows and the app is in
/// front, and fills to the level, here a voice at -15 dBFS.
#[test]
fn the_threshold_meter_runs_only_while_it_shows() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let system = System::default();
        let mut app = start_on(os, &dir.join("me"), system.media(os));
        welcome(&mut app, &link);
        assert!(!system.metering(), "{os:?}");
        open_setting(&mut app, "settings-voice");
        let width = |a: &Headless, id| {
            let at = a.screen().layout(id).ok().flatten();
            at.map_or(0.0, |l| l.bounds.size.width.0)
        };
        let filled = |a: &Headless| {
            let bar = width(a, "id:meter");
            bar > 0.0 && (width(a, "id:meter-level") / bar - 0.75).abs() < 0.01
        };
        until(&mut app, "the meter", |a| system.metering() && filled(a));
        // The group says what 自动 decides, and 自动 is written on its
        // switch's row.
        assert!(
            nodes(&app)
                .iter()
                .any(|n| n.role == Some(AccessibilityRole::Header) && n.name == "激活阈值"),
            "{os:?}: the group's header"
        );
        let middle = |a: &Headless, at| {
            let (_, y, _, h) = place(a, at);
            y + h / 2.0
        };
        assert!(
            (middle(&app, "text:自动") - middle(&app, "role:switch[自动]")).abs() < 1.0,
            "{os:?}: 自动 beside its switch"
        );
        // The voice goes out, so the level shows in the accent color.
        let accent = howl_ui::theme::Theme::Light.palette().accent;
        let accent = [accent.r, accent.g, accent.b, accent.a]
            .map(|v| (v * 255.0).round() as u32)
            .into_iter()
            .fold(0, |n, v| n << 8 | v);
        let fill = app.screen().view_style("id:meter-level").unwrap();
        assert_eq!(
            fill.and_then(|s| s.background_color),
            Some(accent),
            "{os:?}"
        );
        let away = |e: &mut Environment| e.lifecycle = Lifecycle::Background;
        app.set_environment("background", away).unwrap();
        until(&mut app, "no meter in the back", |_| !system.metering());
        app.set_environment("active", |e| e.lifecycle = Lifecycle::Active)
            .unwrap();
        until(&mut app, "the meter again", |_| system.metering());
        to_channels(&mut app);
        until(&mut app, "no meter once the page went", |_| {
            !system.metering()
        });
    });
}

/// A phone with one camera has no other lens: while its camera shares,
/// 共享's menu has no 切换镜头, and 停止共享 stops it at once.
#[test]
fn a_phone_with_one_camera_offers_no_other_lens() {
    let Some(_one) = own_app() else { return };
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            howl_mobile::set_camera_hook(None);
        }
    }
    let _reset = Reset;
    howl_mobile::set_camera_hook(Some(Box::new(|| true)));
    for os in [Os::Ios, Os::Android] {
        let (link, _) = server("杭州");
        let dirs = tempfile::tempdir().unwrap();
        let mut app = launch(os, &dirs.path().join("me"), Some(FakeVideo::one_camera()));
        let menus = Menus::keep(&mut app);
        welcome(&mut app, &link);
        open_my_channel(&mut app);
        until(&mut app, "the share key", |a| a.count("id:share") == 1);
        choose(&mut app, "id:share", "camera");
        // A camera carries no sound of what it shows: no 共享声音.
        until(&mut app, "the camera shared", |a| {
            let items = menus.of(a, "id:share");
            sharing(a) == Some(Checked::True)
                && labels(&items).last() == Some(&"停止共享")
                && !labels(&items).contains(&"切换镜头")
                && !labels(&items).contains(&"共享声音")
        });
        choose(&mut app, "id:share", "stop");
        until(&mut app, "the share stopped at once", |a| {
            sharing(a) == Some(Checked::False)
        });
    }
}

/// A server's own avatar, from its row in 个人资料's 在各服务器显示为,
/// shows in that row. 移除头像 brings back the global face.
#[test]
fn a_server_s_own_avatar_shows_there_until_removed() {
    both_room(|os, mut app, _link, _dir| {
        // The floating window shows this user's face on the call's server too.
        let faces = |a: &Headless| {
            let all = a.count("id:face-picture");
            all - a.count("id:float >> id:face-picture")
        };
        open_profile(&mut app);
        until(&mut app, "the server's avatar", |a| {
            a.count("id:server-avatar") == 1
        });
        assert_eq!(faces(&app), 0, "{os:?}: no avatar yet");
        app.answer_picks_myself();
        choose(&mut app, "id:server-avatar", "choose");
        until(&mut app, "the avatar picker", |a| {
            a.pending_pick().is_some()
        });
        app.answer_pick(vec![photo()]).unwrap();
        // The server's row alone: the global avatar stays the initial.
        until(&mut app, "the server's avatar set", |a| faces(a) == 1);
        choose(&mut app, "id:server-avatar", "remove");
        until(&mut app, "the server's avatar removed", |a| faces(a) == 0);
    });
}

/// The call notification's keys act as the call bar's, through the app:
/// a second 闭麦 changes nothing, 离开 leaves the voice as 离开语音 does,
/// and 取消闭麦 unmutes. The presses stand in for the system's.
#[test]
fn the_call_notification_keys_act_as_the_call_bar() {
    both_room(|os, mut app, _link, _dir| {
        open_my_channel(&mut app);
        assert_eq!(pressed(&app, "闭麦"), Some(Checked::False), "{os:?}");
        let cards = |a: &Headless| a.count("id:page-channel >> id:card");
        let in_voice = cards(&app);
        howl_client::press_call_control(CallControl::SetMuted(true));
        until(&mut app, "the mic off", |a| {
            pressed(a, "取消闭麦") == Some(Checked::True)
        });
        // The app takes the presses in order, so the leave comes after
        // the second mute, and the next call shows what that left.
        howl_client::press_call_control(CallControl::SetMuted(true));
        howl_client::press_call_control(CallControl::Leave);
        until(&mut app, "out of voice, connected", |a| {
            a.count("id:call") == 0
                && a.count("id:join-voice") == 1
                && a.count("id:page-channel") == 1
                && cards(a) == in_voice - 1
        });
        app.tap("id:join-voice");
        until(&mut app, "back in voice, still muted", |a| {
            pressed(a, "取消闭麦") == Some(Checked::True)
                && named(a, "林舟（你），已闭麦").is_some()
        });
        howl_client::press_call_control(CallControl::SetMuted(false));
        until(&mut app, "the mic on", |a| {
            pressed(a, "闭麦") == Some(Checked::False)
        });
    });
}

/// A server's name of 32 characters, the most a name has, leaves the row
/// of 在各服务器显示为 usable: the name ends short, the nickname field
/// keeps room to type in, and the server's avatar stays whole on the card,
/// as wide as beside a short name.
#[test]
fn a_long_server_name_leaves_its_settings_row_usable() {
    let Some(_one) = own_app() else { return };
    let (latin, chinese) = ("A".repeat(32), "杭".repeat(32));
    for os in [Os::Ios, Os::Android] {
        let mut face_width = None;
        for name in ["杭州", &latin, &chinese] {
            let (link, _) = server(name);
            let dirs = tempfile::tempdir().unwrap();
            let mut app = enter(os, &dirs.path().join("me"), &link);
            open_profile(&mut app);
            until(&mut app, "the server's row", |a| {
                a.count("id:server-name") == 1
            });
            let nodes = app.screen().layout_nodes();
            let by_id = |id: &str| (nodes.iter()).find(|n| n.test_id.as_deref() == Some(id));
            let (field, face) = (
                by_id("server-name").unwrap(),
                by_id("server-avatar").unwrap(),
            );
            let row = nodes.iter().find(|n| n.id == field.parent).unwrap();
            let (field, face, row) = (field.bounds, face.bounds, row.bounds);
            // Room for some five characters.
            assert!(field.size.width.0 >= 90.0, "{os:?} {name}: {field:?}");
            let right = |b: Bounds<Points>| b.origin.x.0 + b.size.width.0;
            assert!(right(face) <= right(row), "{os:?} {name}: {face:?} {row:?}");
            let width = *face_width.get_or_insert(face.size.width.0);
            assert_eq!(face.size.width.0, width, "{os:?} {name}");
        }
    }
}

/// A watched share that ends leaves its tile on the channel page, where a
/// line floats over the call bar for 3 s to say whose stopped; the cards
/// only move up into the tile's place.
#[test]
fn a_watched_share_that_ends_returns_home_and_says_whose() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let peer = Peer::sharing(&dir.join("xu"), &link, "老许", 0);
        let video = FakeVideo::phone();
        let mut app = launch(os, &dir.join("me"), Some(video.clone()));
        welcome(&mut app, &link);
        until(&mut app, "the badge", |a| {
            named(a, "观看老许的窗口").is_some()
        });
        watch_from_list(&mut app, "观看老许的窗口");
        app.wait_id("id:page-watch");
        until(&mut app, "the share", |_| video.decoded() > 0);
        to_tile(&mut app);
        let cards = place(&app, "role:button[老许]");
        peer.client.act(Action::StopShare(peer.server));
        until(&mut app, "the tile gone and whose stopped", |a| {
            a.count("id:share-tile") == 0 && named(a, "老许 已停止共享").is_some()
        });
        assert!(
            place(&app, "role:button[老许]").1 <= cards.1,
            "{os:?}: the cards move only up, into the tile's place"
        );
        let shown = std::time::Instant::now();
        until(&mut app, "the line gone", |a| {
            named(a, "老许 已停止共享").is_none()
        });
        assert!(
            shown.elapsed() >= Duration::from_millis(2_500),
            "{os:?}: 3 s"
        );
    });
}

/// Back from a watch started on the channel list shows the channel's page
/// with its tile in full view, whichever tile of the strip it is.
#[test]
fn a_watch_from_the_list_shows_its_tile_in_full() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let _xu = Peer::sharing(&dir.join("xu"), &link, "老许", 0);
        let _lan = Peer::sharing(&dir.join("lan"), &link, "阿岚", 0);
        let mut app = launch(os, &dir.join("me"), Some(FakeVideo::phone()));
        welcome(&mut app, &link);
        for who in ["老许", "阿岚"] {
            to_channels(&mut app);
            let badge = format!("观看{who}的窗口");
            until(&mut app, "the badge", |a| named(a, &badge).is_some());
            watch_from_list(&mut app, &badge);
            app.wait_id("id:page-watch");
            to_tile(&mut app);
            until(&mut app, "the watched tile in full view", |a| {
                let screen = a.screen();
                let watched = screen.accessibility(Some("id:share-view")).unwrap();
                let layout = screen.layout("id:share-view").unwrap();
                watched.is_some_and(|w| w.name.contains(who))
                    && layout.is_some_and(|l| !l.clipped && !l.hidden)
            });
        }
    });
}

/// Wherever a watch shows, its sharer's face is under the picture, so it
/// shows until the screen paints one: the tile and the full page.
#[test]
fn a_watch_shows_its_sharer_under_the_picture() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let _xu = Peer::sharing(&dir.join("xu"), &link, "老许", 0);
        let mut app = launch(os, &dir.join("me"), Some(FakeVideo::phone()));
        welcome(&mut app, &link);
        until(&mut app, "the badge", |a| {
            named(a, "观看老许的窗口").is_some()
        });
        watch_from_list(&mut app, "观看老许的窗口");
        let face = |a: &Headless, around: &str| {
            a.screen()
                .count(&format!("id:{around} >> id:screen-face"))
                .unwrap()
                == 1
        };
        until(&mut app, "the face on the page", |a| {
            a.count("id:page-watch") == 1 && face(a, "page-watch")
        });
        to_tile(&mut app);
        until(&mut app, "the face in the tile", |a| face(a, "share-view"));
    });
}

/// How far behind live the watch plays, as 回到直播 says it to a screen
/// reader; `None` at live.
fn behind(app: &Headless) -> Option<u32> {
    let to_live = nodes(app)
        .into_iter()
        .find(|n| n.name.starts_with("回到直播，"))?;
    let seconds = to_live.name.trim_start_matches("回到直播，比直播晚 ");
    seconds.trim_end_matches(" 秒").parse().ok()
}

/// A tap on the watched picture shows its keys. 暂停 holds the picture
/// and keeps the keys up while it falls behind; 后退 10 秒 steps back,
/// 播放 plays on behind, and the keys go 3 s after the last touch.
/// 回到直播 goes live again, where 前进 10 秒 is off. The phone's screen
/// stays on while the picture moves, and not while it is held.
#[test]
fn the_watch_keys_pause_step_back_and_go_live() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let _xu = Peer::sharing(&dir.join("xu"), &link, "老许", 0);
        let video = FakeVideo::phone();
        let mut app = launch(os, &dir.join("me"), Some(video.clone()));
        welcome(&mut app, &link);
        until(&mut app, "the badge", |a| {
            named(a, "观看老许的窗口").is_some()
        });
        watch_from_list(&mut app, "观看老许的窗口");
        app.wait_id("id:page-watch");
        until(&mut app, "the share", |_| video.decoded() > 0);
        let keys = |a: &Headless| a.count("id:watch-keys") == 1;
        assert!(!keys(&app), "{os:?}: no keys until a tap");
        app.tap("id:share-view");
        until(&mut app, "the keys, live", |a| {
            keys(a)
                && named(a, "暂停").is_some()
                && named(a, "前进 10 秒").is_some_and(|n| n.disabled)
                && a.count("id:at-live") == 1
        });

        // A step back from the hold then goes back past the first second.
        until(&mut app, "two seconds of the share", |_| {
            video.decoded() >= 60
        });
        app.tap("role:button[暂停]");
        until(&mut app, "held, falling behind, the keys still up", |a| {
            named(a, "播放").is_some() && behind(a) >= Some(4)
        });
        assert!(!held(&app, "screen-kept-on"), "{os:?}");
        let lag = behind(&app).unwrap();
        app.tap("role:button[后退 10 秒]");
        until(&mut app, "further back", |a| behind(a) > Some(lag));
        app.tap("role:button[播放]");
        until(&mut app, "playing behind", |a| {
            named(a, "暂停").is_some() && behind(a).is_some() && held(a, "screen-kept-on")
        });
        let touched = std::time::Instant::now();
        until(&mut app, "the keys gone", |a| !keys(a));
        assert!(
            touched.elapsed() >= Duration::from_millis(2_500),
            "{os:?}: 3 s after the last touch"
        );

        app.tap("id:share-view");
        until(&mut app, "the keys again, still behind", |a| {
            keys(a) && behind(a).is_some()
        });
        app.tap("id:to-live");
        until(&mut app, "live again", |a| {
            a.count("id:at-live") == 1 && named(a, "前进 10 秒").is_some_and(|n| n.disabled)
        });
    });
}

/// The keys over the picture stand clear of each other, of the line under
/// them and of the picture's sides, and the line is high enough for a
/// finger.
fn keys_clear(app: &Headless, os: Os) {
    let of = |id: &str| {
        let (x, y, w, h) = place(app, id);
        (x, y, x + w, y + h)
    };
    let picture = of("id:share-view");
    let line = of("id:seek");
    assert!(line.3 - line.1 >= 44.0, "{os:?}: {line:?}");
    let at = match app.count("id:at-live") {
        1 => "id:at-live",
        _ => "id:to-live",
    };
    let corner = [at, "id:share-volume", "id:fullscreen"].map(of);
    let middle = ["id:back-10", "id:play-pause", "id:forward-10"].map(of);
    let mut all = vec![line];
    all.extend(corner);
    all.extend(middle);
    for (i, a) in all.iter().enumerate() {
        assert!(
            a.0 >= picture.0 && a.1 >= picture.1 && a.2 <= picture.2 && a.3 <= picture.3,
            "{os:?}: {a:?} in {picture:?}"
        );
        for b in &all[i + 1..] {
            let apart = a.2 <= b.0 || b.2 <= a.0 || a.3 <= b.1 || b.3 <= a.1;
            assert!(apart, "{os:?}: {a:?} over {b:?}");
        }
    }
}

/// The line under the picture's keys goes back to what is kept. A drag on
/// it says where it would play and keeps the keys up; the watch goes there
/// once the finger lifts, a paused one still paused, and at the right end
/// it is live. The keys and the line fit an upright phone's picture.
#[test]
fn a_drag_on_the_line_picks_where_the_watch_plays() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let (mut app, _xu, video) = watching(os, dir, &link);
        let off = |a: &Headless| named(a, "前进 10 秒").is_some_and(|n| n.disabled);
        let thumb = |a: &Headless| {
            let (x, _, w, _) = place(a, "id:seek-thumb");
            x + w / 2.0
        };
        // 暂停 keeps the keys up, so the line can be read.
        app.tap("id:share-view");
        app.wait_id("id:seek");
        app.tap("role:button[暂停]");
        until(&mut app, "held, with some seconds kept", |a| {
            // With nothing kept that part has no width, so no place.
            named(a, "播放").is_some()
                && a.count("id:seek-kept") == 1
                && place(a, "id:seek-kept").2 >= 40.0
        });
        keys_clear(&app, os);

        // The finger goes down in the middle, half a minute back.
        let (x, _, width, _) = place(&app, "id:seek");
        let minute = width - 20.0;
        let to = |seconds: f32| point(px(minute * (0.5 - seconds / 60.0)), px(0.0));
        app.drag_and_hold("id:seek", to(3.0), DragOptions::default())
            .unwrap();
        until(&mut app, "the place under the finger", |a| {
            behind(a) == Some(3)
        });
        let finger = x + width / 2.0 + to(3.0).x.0;
        assert!((thumb(&app) - finger).abs() <= 1.0, "{os:?}");
        app.drop_held().unwrap();
        until(&mut app, "there, still held", |a| {
            named(a, "播放").is_some() && !off(a) && behind(a) >= Some(4)
        });
        app.tap("role:button[播放]");
        until(&mut app, "playing behind", |a| named(a, "暂停").is_some());

        // The drag outlasts the wait that hides the keys.
        let touched = std::time::Instant::now();
        app.drag_and_hold("id:seek", to(2.0), DragOptions::default())
            .unwrap();
        let hidden = Duration::from_millis(howl_ui::theme::DURATION_CONTROLS as u64 + 500);
        let decoded = video.decoded();
        until(&mut app, "the share playing on past that wait", |_| {
            video.decoded() > decoded && touched.elapsed() > hidden
        });
        assert_eq!(behind(&app), Some(2), "{os:?}: the keys and the place stay");
        app.drop_held().unwrap();
        until(&mut app, "two seconds behind", |a| {
            !off(a) && behind(a).is_some_and(|s| (2..=3).contains(&s))
        });
        until(&mut app, "the keys gone", |a| a.count("id:watch-keys") == 0);
        assert_eq!(app.count("id:page-watch"), 1, "{os:?}: no swipe back");

        app.tap("id:share-view");
        app.wait_id("id:seek");
        app.drag("id:seek", to(-5.0), DragOptions::default())
            .unwrap();
        until(&mut app, "live at the right end", |a| {
            a.count("id:at-live") == 1 && off(a)
        });

        watch_key(&mut app, "全屏");
        app.set_viewport(size(px(844.0), px(390.0))).unwrap();
        until(&mut app, "the line in fullscreen", |a| {
            a.count("id:close-chat") == 0
                && a.count("id:seek") == 1
                && place(a, "id:seek").2 != width
        });
        keys_clear(&app, os);
    });
}

/// Back from the watch page while its keys show: their wait to hide
/// ends with the page, so nothing reads the page's state once it is gone.
#[test]
fn leaving_the_watch_page_with_its_keys_up_ends_their_wait() {
    let Some(_one) = own_app() else { return };
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let _xu = Peer::sharing(&dirs.path().join("xu"), &link, "老许", 0);
    let video = FakeVideo::phone();
    let mut app = launch(Os::Android, &dirs.path().join("me"), Some(video.clone()));
    welcome(&mut app, &link);
    until(&mut app, "the badge", |a| {
        named(a, "观看老许的窗口").is_some()
    });
    watch_from_list(&mut app, "观看老许的窗口");
    app.wait_id("id:page-watch");
    until(&mut app, "the share", |_| video.decoded() > 0);
    app.tap("id:share-view");
    app.wait_id("id:watch-keys");
    let touched = std::time::Instant::now();
    app.back().unwrap();
    until(&mut app, "the page gone", |a| a.count("id:page-watch") == 0);
    let hide = touched + Duration::from_millis(howl_ui::theme::DURATION_CONTROLS as u64);
    let due = next_due(&app);
    assert!(
        due.is_none_or(|at| at > hide),
        "{:?}",
        due.map(|at| at - touched)
    );
}

// A new native view loses the last frame of a paused share.
fn video_view(app: &Headless) -> nsh_core::NodeId {
    let (_, _, width, height) = place(app, "id:share-view");
    let shown = size(px(width), px(height));
    app.screen()
        .layout_nodes()
        .iter()
        .find(|n| n.kind == nsh_core::ViewKind::Native && n.bounds.size == shown)
        .expect("the video's view")
        .id
}

/// 全屏 turns the watch to landscape with no status bar or header, in
/// the same page. Back leaves fullscreen and keeps the page, as 退出全屏
/// does. A share that stops takes the page, and the app gets its own
/// orientations and status bar back.
#[test]
fn fullscreen_turns_the_watch_and_back_leaves_it() {
    let Some(_one) = own_app() else { return };
    for os in [Os::Ios, Os::Android] {
        let (link, _) = server("杭州");
        let dirs = tempfile::tempdir().unwrap();
        let xu = Peer::sharing(&dirs.path().join("xu"), &link, "老许", 0);
        let mut app = launch(os, &dirs.path().join("me"), Some(FakeVideo::phone()));
        welcome(&mut app, &link);
        until(&mut app, "the badge", |a| {
            named(a, "观看老许的窗口").is_some()
        });
        watch_from_list(&mut app, "观看老许的窗口");
        app.wait_id("id:page-watch");
        let page = app.screen().id("id:page-watch").unwrap();
        let picture = |a: &Headless| place(a, "id:share-view");
        let framed = picture(&app);
        let screen = video_view(&app);
        let normal = |a: &Headless| system_ui(a) == (0, false) && picture(a) == framed;
        assert!(normal(&app), "{os:?}: {:?}", system_ui(&app));
        assert!(
            named(&app, "全屏").is_none(),
            "{os:?}: it shows with the keys"
        );

        watch_key(&mut app, "全屏");
        let full = |a: &Headless| {
            let (_, top, _, height) = picture(a);
            system_ui(a) == LYING && top < framed.1 && height > framed.3
        };
        until(&mut app, "fullscreen", full);
        assert_eq!(app.screen().id("id:page-watch").unwrap(), page, "{os:?}");
        assert_eq!(video_view(&app), screen, "{os:?}: the video keeps its view");
        until(&mut app, "the keys still up, the key turned", |a| {
            named(a, "退出全屏").is_some()
        });

        app.back().unwrap();
        until(&mut app, "back out of fullscreen", normal);
        assert_eq!(app.screen().id("id:page-watch").unwrap(), page, "{os:?}");

        watch_key(&mut app, "全屏");
        until(&mut app, "fullscreen again", full);
        watch_key(&mut app, "退出全屏");
        until(&mut app, "the key out of fullscreen", normal);

        watch_key(&mut app, "全屏");
        until(&mut app, "fullscreen once more", full);
        xu.client.act(Action::StopShare(xu.server));
        until(&mut app, "the page gone with the share", |a| {
            a.count("id:page-watch") == 0 && system_ui(a) == (0, false)
        });
    }
}

/// What the app asks of the system in fullscreen, as `system_ui` reads
/// it.
const LYING: (u8, bool) = (4 | 8, true);
const UPRIGHT: (u8, bool) = (1, true);
const PAGE: (u8, bool) = (0, false);

/// The safe area of an iPhone held upright or on its side.
fn housing(app: &mut Headless, upright: bool) {
    let sides = if upright {
        [47.0, 0.0, 34.0, 0.0]
    } else {
        [0.0, 47.0, 21.0, 47.0]
    };
    app.set_environment("the safe area", |e| {
        let [top, right, bottom, left] = sides.map(px);
        (e.safe_area.top, e.safe_area.right) = (top, right);
        (e.safe_area.bottom, e.safe_area.left) = (bottom, left);
    })
    .unwrap();
}

/// Fullscreen takes the way an upright picture stands: the picture fills
/// the screen clear of the camera housing and the home indicator, with the
/// same keys and the mic key. 聊天 goes back to the page, whose chat is
/// under the picture; so do 退出全屏 and back.
#[test]
fn an_upright_picture_fills_an_upright_screen() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let (mut app, _xu, _) = watching_camera(os, dir, &link, &FakeVideo::phone());
        housing(&mut app, true);
        let (_, _, width, height) = place(&app, "id:page-watch");
        until(&mut app, "the page", |a| system_ui(a) == PAGE);
        // The keys stay up while the watch is paused.
        watch_key(&mut app, "暂停");
        watch_key(&mut app, "全屏");
        let full = |a: &Headless| {
            let (x, y, w, h) = place(a, "id:share-view");
            system_ui(a) == UPRIGHT
                && (x, w) == (0.0, width)
                && (y, y + h) == (47.0, height - 34.0)
                && a.count("id:messages") == 0
        };
        until(&mut app, "the whole screen", full);
        app.wait_id("id:watch-chat");
        keys_clear(&app, os);
        let mic = place(&app, "id:watch-mic");
        assert!(mic.1 >= 47.0 && mic.0 + mic.2 <= width, "{os:?}: {mic:?}");

        let page = |a: &Headless| {
            let (_, y, _, h) = place(a, "id:share-view");
            system_ui(a) == PAGE
                && a.count("id:page-watch") == 1
                && a.count("id:messages") == 1
                && place(a, "id:messages").1 >= y + h
        };
        watch_key(&mut app, "聊天");
        until(&mut app, "the page and its chat", page);
        watch_key(&mut app, "全屏");
        until(&mut app, "the whole screen again", full);
        watch_key(&mut app, "退出全屏");
        until(&mut app, "the key out of fullscreen", page);
        watch_key(&mut app, "全屏");
        until(&mut app, "the whole screen once more", full);
        app.back().unwrap();
        until(&mut app, "back out of fullscreen", page);
    });
}

/// Fullscreen follows a sharer whose phone turns, in the same page with
/// the same video, and the watch plays on where it was. A chat open beside
/// the picture goes under it while it stands upright, with what the user
/// typed, and beside it again as it lies.
#[test]
fn fullscreen_follows_a_sharer_who_turns_their_phone() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let phone = FakeVideo::phone();
        phone.turn();
        let (mut app, xu, video) = watching_camera(os, dir, &link, &phone);
        let page = app.screen().id("id:page-watch").unwrap();
        watch_key(&mut app, "全屏");
        until(&mut app, "landscape", |a| system_ui(a) == LYING);

        watch_key(&mut app, "暂停");
        until(&mut app, "a second behind", |a| behind(a) >= Some(2));
        watch_key(&mut app, "播放");
        until(&mut app, "playing behind", |a| named(a, "暂停").is_some());
        let lag = behind(&app).unwrap();
        phone.turn();
        let decoded = video.decoded();
        until(&mut app, "portrait", |a| system_ui(a) == UPRIGHT);
        assert!(video.decoded() > decoded, "{os:?}: as the turn plays");
        assert_eq!(app.screen().id("id:page-watch").unwrap(), page, "{os:?}");
        if named(&app, "退出全屏").is_none() {
            app.tap("id:share-view");
        }
        until(&mut app, "still as far behind", |a| behind(a) == Some(lag));
        app.tap("id:to-live");
        until(&mut app, "live", |a| a.count("id:at-live") == 1);
        phone.turn();
        until(&mut app, "landscape again", |a| system_ui(a) == LYING);

        watch_key(&mut app, "聊天");
        app.wait_id("id:close-chat");
        app.type_text("id:message", "没写完").unwrap();
        let draft = |a: &Headless| a.screen().input_text("id:message").unwrap() == Some("没写完");
        phone.turn();
        until(&mut app, "the page, the chat under the picture", |a| {
            let (_, y, _, h) = place(a, "id:share-view");
            system_ui(a) == PAGE
                && a.count("id:close-chat") == 0
                && a.count("id:messages") == 1
                && place(a, "id:messages").1 >= y + h
                && draft(a)
        });
        phone.turn();
        until(&mut app, "the chat beside the picture again", |a| {
            system_ui(a) == LYING && a.count("id:close-chat") == 1 && draft(a)
        });

        // On a page that stays wide, closing the chat of a share that
        // turned upright keeps the page, and 聊天 over an upright picture
        // in fullscreen opens the chat at once.
        let (_, _, width, height) = place(&app, "id:page-watch");
        app.set_viewport(size(px(width.max(height)), px(width.min(height))))
            .unwrap();
        phone.turn();
        until(&mut app, "the page with its chat", |a| {
            system_ui(a) == PAGE && a.count("id:close-chat") == 1
        });
        app.tap("id:close-chat");
        until(&mut app, "the page alone", |a| {
            system_ui(a) == PAGE && a.count("id:messages") == 0
        });
        watch_key(&mut app, "全屏");
        until(&mut app, "upright fullscreen", |a| system_ui(a) == UPRIGHT);
        watch_key(&mut app, "聊天");
        until(&mut app, "the page and its chat", |a| {
            system_ui(a) == PAGE && a.count("id:close-chat") == 1
        });
        assert_eq!(xu.watchers(), 1, "{os:?}: one watch all along");
    });
}

/// Over its chat an upright picture takes half the window's height, and
/// one that lies 16:9, also as the sharer's phone turns.
#[test]
fn an_upright_picture_over_the_chat_takes_half_the_window() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let phone = FakeVideo::phone();
        let (mut app, _xu, _) = watching_camera(os, dir, &link, &phone);
        let window = if os == Os::Ios { 844.0 } else { 915.0 };
        let high = |a: &Headless| place(a, "id:share-view").3;
        until(&mut app, "half the window", |a| {
            (high(a) - window / 2.0).abs() < 1.0
        });
        let (_, _, width, _) = place(&app, "id:page-watch");
        phone.turn();
        until(&mut app, "16:9", |a| {
            (high(a) - width * 9.0 / 16.0).abs() < 1.0
        });
    });
}

/// 观看 on the channel page's tile, on the channel list's badge and in 通知
/// opens the watch's page at once, and back shows the channel's page with
/// the watch in its tile. From 通知 it goes to the share's channel first.
#[test]
fn each_watch_key_opens_the_watch_page_and_back_leaves_its_tile() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let video = FakeVideo::phone();
        let mut app = launch(os, &dir.join("me"), Some(video.clone()));
        welcome(&mut app, &link);
        let xu = Peer::sharing(&dir.join("xu"), &link, "老许", 0);
        until(&mut app, "the badge", |a| {
            named(a, "观看老许的窗口").is_some()
        });
        let opened = |app: &mut Headless, from: &str| {
            app.wait_id("id:page-watch");
            assert!(
                named(app, "老许的窗口")
                    .or(named(app, "老许的窗口，正在连接"))
                    .is_some(),
                "{os:?}, {from}: it says what it shows"
            );
            let decoded = video.decoded();
            until(app, "the share", |_| video.decoded() > decoded);
            to_tile(app);
            assert_eq!(app.count("id:page-channel"), 1, "{os:?}, {from}");
            app.tap("id:stop-watching");
            until(app, "the watch ended", |a| {
                a.count("id:share-view") == 0 && xu.watchers() == 0
            });
        };
        watch_from_list(&mut app, "观看老许的窗口");
        opened(&mut app, "the badge");
        app.tap("id:watch");
        opened(&mut app, "the tile");
        open_inbox(&mut app);
        app.tap("id:note-watch");
        opened(&mut app, "通知");

        to_channels(&mut app);
        app.tap("role:button[游戏开黑]");
        until(&mut app, "in 游戏开黑", |a| in_channel(a, "游戏开黑"));
        open_inbox(&mut app);
        app.tap("id:note-watch");
        opened(&mut app, "通知, from another channel");
        assert!(in_channel(&app, "大厅"), "{os:?}");
    });
}

/// A watch in its tile goes on by itself once a dropped link is back, and
/// opens no page.
#[test]
fn a_watch_back_after_a_drop_stays_in_its_tile() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let pipe = Pipe::to(&link);
        let xu = Peer::sharing(&dir.join("xu"), &link, "老许", 0);
        let video = FakeVideo::phone();
        let mut app = launch(os, &dir.join("me"), Some(video.clone()));
        welcome(&mut app, &pipe.link);
        until(&mut app, "the badge", |a| {
            named(a, "观看老许的窗口").is_some()
        });
        watch_from_list(&mut app, "观看老许的窗口");
        app.wait_id("id:page-watch");
        until(&mut app, "the share", |_| video.decoded() > 0);
        to_tile(&mut app);
        let watches = video.watches.load(std::sync::atomic::Ordering::Relaxed);
        pipe.cut(true);
        until(&mut app, "the link down", |_| !xu.sees_name("林舟"));
        pipe.resume();
        until(&mut app, "the watch again, in its tile", |a| {
            video.watches.load(std::sync::atomic::Ordering::Relaxed) > watches
                && xu.watchers() == 1
                && a.count("id:share-view") == 1
        });
        assert_eq!(app.count("id:page-watch"), 0, "{os:?}");
    });
}

/// `watching`, of what 老许 shares with the front camera of the phone of
/// `phone`: an upright picture, until he turns it.
fn watching_camera(
    os: Os,
    dir: &std::path::Path,
    link: &str,
    phone: &FakeVideo,
) -> (Headless, Peer, FakeVideo) {
    let camera = ShareSource::Camera(Lens::Front);
    let xu = Peer::sharing_from(&dir.join("xu"), link, "老许", 0, phone.clone(), camera);
    let (app, video) = watching_of(os, dir, link, "观看老许的摄像头");
    (app, xu, video)
}

/// The app on `os` at the watch page of 老许's share, with his device and
/// this phone's, which already decoded some of the share.
fn watching(os: Os, dir: &std::path::Path, link: &str) -> (Headless, Peer, FakeVideo) {
    let xu = Peer::sharing(&dir.join("xu"), link, "老许", 0);
    let (app, video) = watching_of(os, dir, link, "观看老许的窗口");
    (app, xu, video)
}

fn watching_of(os: Os, dir: &std::path::Path, link: &str, badge: &str) -> (Headless, FakeVideo) {
    let video = FakeVideo::phone();
    let mut app = launch(os, &dir.join("me"), Some(video.clone()));
    welcome(&mut app, link);
    until(&mut app, "the badge", |a| named(a, badge).is_some());
    watch_from_list(&mut app, badge);
    app.wait_id("id:page-watch");
    until(&mut app, "the share", |_| video.decoded() > 0);
    (app, video)
}

/// Where the message field is, with the send key in it.
fn field_end(app: &Headless) -> f32 {
    let (_, top, _, height) = place(app, "id:send");
    top + height
}

/// On a small phone the keyboard leaves too little under the picture, which
/// then gets lower, however it stands: the composer stays whole over the keyboard, and the
/// newest message, which counts as read, is in view.
#[test]
fn a_small_phone_s_keyboard_leaves_the_watch_page_its_composer_and_newest_message() {
    both_os(|os, dir| {
        for upright in [false, true] {
            let dir = dir.join(if upright { "upright" } else { "lying" });
            let (link, _) = server("杭州");
            let (mut app, xu, _) = match upright {
                true => watching_camera(os, &dir, &link, &FakeVideo::phone()),
                false => watching(os, &dir, &link),
            };
            app.set_viewport(size(px(360.0), px(640.0))).unwrap();
            app.set_environment("the keyboard", |e| {
                e.safe_area.top = px(24.0);
                e.safe_area.bottom = px(0.0);
                e.keyboard_height = px(336.0);
            })
            .unwrap();
            app.settle();
            assert!(field_end(&app) <= 640.0 - 336.0, "{os:?}: the composer");
            xu.say("看这边");
            until(&mut app, "the message", |a| a.screen().shows("看这边"));
            app.settle();
            let (_, top, _, high) = place(&app, "text:看这边");
            let list = place(&app, "id:messages");
            assert!(
                top >= list.1 && top + high <= list.1 + list.3,
                "{os:?}: {top} and {high} in {list:?}"
            );
        }
    });
}

/// The watch page shows the picture at the full width in 16:9 with the
/// channel's chat under it. The keyboard takes from the messages alone. A
/// message goes out from there, and one that comes while it shows is read
/// and raises no note. A draft lives through the page's turn to
/// fullscreen and back, and goes along to the chat page.
#[test]
fn the_watch_page_has_the_channel_s_chat_under_the_picture() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let (mut app, xu, _) = watching(os, dir, &link);
        app.set_environment("a platform that shows notifications", |e| {
            e.notifications = true;
        })
        .unwrap();
        let picture = place(&app, "id:share-view");
        let (_, _, width, height) = place(&app, "id:page-watch");
        assert_eq!(
            (picture.0, picture.2),
            (0.0, width),
            "{os:?}: the full width"
        );
        assert!((picture.3 - width * 9.0 / 16.0).abs() < 1.0, "{os:?}: 16:9");
        let list = place(&app, "id:messages");
        assert!(list.1 >= picture.1 + picture.3, "{os:?}: under the picture");
        assert!(field_end(&app) <= height, "{os:?}");

        let keyboard = |app: &mut Headless, high: f32| {
            app.set_environment("the keyboard", |e| e.keyboard_height = px(high))
                .unwrap();
            app.settle();
        };
        keyboard(&mut app, 336.0);
        assert_eq!(place(&app, "id:share-view"), picture, "{os:?}: it stays");
        assert!(
            place(&app, "id:messages").3 < list.3,
            "{os:?}: it gives way"
        );
        assert!(
            field_end(&app) <= height - 336.0,
            "{os:?}: the field above the keyboard"
        );
        app.type_text("id:message", "打得好").unwrap();
        app.tap("id:send");
        until(&mut app, "the message sent", |a| sent(a, "打得好") == 1);
        keyboard(&mut app, 0.0);

        app.set_viewport(size(px(height), px(width))).unwrap();
        until(&mut app, "landscape without chat", |a| {
            a.count("id:messages") == 0 && place(a, "id:share-view").2 == height
        });
        watch_key(&mut app, "聊天");
        until(&mut app, "the chat beside the picture", |a| {
            let (x, _, w, _) = place(a, "id:share-view");
            x + w <= place(a, "id:messages").0
        });
        assert!(field_end(&app) <= width, "{os:?}: the field in view");
        app.set_viewport(size(px(width), px(height))).unwrap();
        until(&mut app, "upright again", |a| {
            place(a, "id:share-view") == picture
        });

        xu.say("再来一局");
        until(&mut app, "the message", |a| a.screen().shows("再来一局"));
        app.settle();
        assert_eq!(asked(&app).len(), 0, "{os:?}: no note for a chat in view");

        app.type_text("id:message", "没写完").unwrap();
        let draft = |a: &Headless| a.screen().input_text("id:message").unwrap() == Some("没写完");
        watch_key(&mut app, "全屏");
        until(&mut app, "fullscreen", |a| a.count("id:messages") == 0);
        app.back().unwrap();
        until(&mut app, "the page again, with the draft", |a| {
            a.count("id:messages") == 1 && draft(a)
        });
        app.back().unwrap();
        app.wait_gone("id:page-watch");
        open_chat(&mut app);
        until(&mut app, "the draft on the chat page", draft);
        to_channels(&mut app);
        until(&mut app, "all of it read", |a| named(a, "大厅").is_some());
    });
}

#[test]
fn landscape_watch_starts_closed_and_keeps_hidden_messages_unread() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let (mut app, xu, _) = watching(os, dir, &link);
        let (_, _, width, height) = place(&app, "id:page-watch");
        let landscape = size(px(height), px(width));
        let alone =
            |a: &Headless| a.count("id:messages") == 0 && place(a, "id:share-view").2 == height;
        app.set_viewport(landscape).unwrap();
        until(&mut app, "full width", alone);
        assert_eq!(app.count("id:watch-mic"), 1, "{os:?}");
        assert_eq!(app.count("id:page-watch >> id:more"), 1, "{os:?}");
        watch_key(&mut app, "暂停");
        xu.say("看这边");
        app.wait_id("id:chat-unread");
        watch_key(&mut app, "聊天，有新消息");
        until(&mut app, "chat with attachments", |a| {
            a.screen().shows("看这边")
                && a.count("id:attach-file") == 1
                && a.count("id:attach-image") == 1
        });
        let (x, _, w, _) = place(&app, "id:share-view");
        assert!(x + w <= place(&app, "id:messages").0, "{os:?}");
        app.tap("id:close-chat");
        until(&mut app, "closed on the page", alone);
        assert_eq!(system_ui(&app), PAGE);
        until(&mut app, "read", |a| {
            named(a, "聊天").is_some() && a.count("id:chat-unread") == 0
        });
        watch_key(&mut app, "聊天");
        app.wait_id("id:close-chat");
        app.set_viewport(size(px(width), px(height))).unwrap();
        until(&mut app, "chat below", |a| {
            a.count("id:close-chat") == 0
                && a.count("id:messages") == 1
                && place(a, "id:share-view").2 == width
        });
        app.set_viewport(landscape).unwrap();
        until(&mut app, "a new turn closes chat", alone);
        watch_key(&mut app, "聊天");
        app.wait_id("id:close-chat");
        watch_key(&mut app, "全屏");
        until(&mut app, "fullscreen starts closed", |a| {
            system_ui(a) == LYING && alone(a)
        });
        watch_key(&mut app, "聊天");
        app.wait_id("id:close-chat");
        assert_eq!(app.count("id:attach-file"), 0);
        watch_key(&mut app, "退出全屏");
        until(&mut app, "chat stays open on exit", |a| {
            system_ui(a) == PAGE && a.count("id:close-chat") == 1 && a.count("id:attach-file") == 1
        });
    });
}

#[test]
fn watch_chat_reverses_and_retiring_keys_reject_taps() {
    use howl_ui::theme;
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let _xu = Peer::sharing(&dir.join("xu"), &link, "老许", 0);
        let video = FakeVideo::phone();
        let mut config = engine(
            os,
            &dir.join("me"),
            Device {
                video: Some(video.clone()),
                ..Device::default()
            },
        );
        config.clock = nsh_core::time::Clock::manual(std::time::SystemTime::now());
        let mut app = Headless::start(config).unwrap();
        welcome(&mut app, &link);
        until(&mut app, "the badge", |a| {
            named(a, "观看老许的窗口").is_some()
        });
        watch_from_list(&mut app, "观看老许的窗口");
        app.wait_id("id:page-watch");
        until(&mut app, "the share", |_| video.decoded() > 0);
        let surface = video_view(&app);
        app.set_viewport(size(px(844.0), px(390.0))).unwrap();
        app.pause_clock().unwrap();
        let halfway = Duration::from_millis((theme::DURATION_CLOSE / 2.0) as u64);
        let open = Duration::from_millis(theme::DURATION_OPEN as u64);
        app.tap("id:share-view");
        app.run_for(open).unwrap();
        watch_key(&mut app, "暂停");
        until(&mut app, "paused", |a| named(a, "播放").is_some());
        app.press_at("id:share-view", point(px(0.0), px(0.0)))
            .unwrap();
        app.run_for(halfway).unwrap();
        assert_eq!(app.count("id:watch-chat"), 1);
        assert!(
            app.press("id:watch-chat").is_err(),
            "{os:?}: the key is disabled"
        );
        assert_eq!(app.count("id:messages"), 0);
        app.press_at("id:share-view", point(px(0.0), px(0.0)))
            .unwrap();
        app.run_for(open).unwrap();
        app.tap("id:watch-chat");
        app.run_for(halfway).unwrap();
        assert_eq!(app.count("id:watch-chat"), 1);
        assert!(
            app.press("id:watch-chat").is_err(),
            "{os:?}: chat is opening"
        );
        app.run_for(open).unwrap();
        let list = app.screen().id("id:messages").unwrap();
        app.tap("id:close-chat");
        app.run_for(halfway).unwrap();
        app.tap("id:watch-chat");
        app.run_for(open).unwrap();
        assert_eq!(app.screen().id("id:messages").unwrap(), list);
        assert_eq!(video_view(&app), surface);
        app.set_environment("reduced motion", |e| e.reduce_motion = true)
            .unwrap();
        app.tap("id:close-chat");
        assert_eq!(app.count("id:messages"), 0);
        assert_eq!(place(&app, "id:share-view").2, 844.0);
        app.tap("id:watch-chat");
        assert_eq!(app.count("id:watch-chat"), 0);
        assert_ne!(app.screen().id("id:messages").unwrap(), list);
        assert_eq!(video_view(&app), surface);
    });
}

/// Fullscreen has no chat until 聊天 among the picture's keys, which shows
/// a dot for a message that came meanwhile, opens it at the right: the
/// picture gives it the width, and both stay in view with the keyboard up.
/// Its own key closes it, and back leaves fullscreen with it open.
#[test]
fn the_fullscreen_chat_stands_beside_the_picture() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let (mut app, xu, _) = watching(os, dir, &link);
        let portrait = place(&app, "id:page-watch");
        choose(&mut app, "id:more", "stats");
        until(&mut app, "the plate", |a| a.count("id:stats") == 1);
        watch_key(&mut app, "全屏");
        app.set_viewport(size(px(844.0), px(390.0))).unwrap();
        app.set_environment("the camera housing", |e| {
            e.safe_area.left = px(59.0);
            e.safe_area.right = px(59.0);
        })
        .unwrap();
        until(&mut app, "the picture alone", |a| {
            a.count("id:messages") == 0 && place(a, "id:share-view").2 == 844.0
        });
        let mic = place(&app, "id:watch-mic");
        assert!(
            mic.0 + mic.2 <= 844.0 - 59.0,
            "{os:?}: clear of the housing"
        );
        let plate = place(&app, "id:stats");
        assert!(plate.0 > 59.0, "{os:?}: {plate:?} clear of the housing");

        // The keys stay up while the watch is paused.
        watch_key(&mut app, "暂停");
        assert_eq!(app.count("id:chat-unread"), 0, "{os:?}");
        xu.say("看这里");
        until(&mut app, "the dot", |a| a.count("id:chat-unread") == 1);
        watch_key(&mut app, "聊天，有新消息");
        until(&mut app, "the chat", |a| a.screen().shows("看这里"));
        let beside = |a: &Headless| {
            let (x, _, w, _) = place(a, "id:share-view");
            let (list, _, list_w, _) = place(a, "id:messages");
            x == 59.0 && x + w <= list && list_w == 300.0 && list + list_w == 844.0 - 59.0
        };
        assert!(beside(&app), "{os:?}: {:?}", place(&app, "id:messages"));
        assert_eq!(
            (app.count("id:watch-keys"), app.count("id:watch-chat")),
            (1, 0),
            "{os:?}: the chat's own key closes it"
        );
        app.set_environment("the keyboard", |e| e.keyboard_height = px(210.0))
            .unwrap();
        app.settle();
        assert!(beside(&app), "{os:?}");
        assert!(
            field_end(&app) <= 390.0 - 210.0,
            "{os:?}: the field in view"
        );
        app.type_text("id:message", "收到").unwrap();
        app.tap("id:send");
        until(&mut app, "the message sent", |a| sent(a, "收到") == 1);
        app.set_environment("no keyboard", |e| e.keyboard_height = px(0.0))
            .unwrap();

        app.tap("id:close-chat");
        until(&mut app, "the picture alone again", |a| {
            a.count("id:messages") == 0 && place(a, "id:share-view").2 == 844.0
        });
        watch_key(&mut app, "聊天");
        until(&mut app, "the chat again, read", |a| {
            a.count("id:messages") == 1 && a.count("id:chat-unread") == 0
        });
        app.back().unwrap();
        app.set_viewport(size(px(portrait.2), px(portrait.1 + portrait.3)))
            .unwrap();
        app.set_environment("upright", |e| {
            e.safe_area.left = px(0.0);
            e.safe_area.right = px(0.0);
        })
        .unwrap();
        until(&mut app, "the page with its chat under the picture", |a| {
            named(a, "退出全屏").is_none()
                && a.count("id:messages") == 1
                && place(a, "id:share-view").2 == portrait.2
        });
    });
}

/// The watch page's mic key is the call bar's: a tap mutes, in the header
/// and over the picture in fullscreen, where it stays as the other keys
/// hide; in 按键说话 a hold talks and lets go with the finger.
#[test]
fn the_watch_page_s_mic_key_is_the_call_bar_s() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let (mut app, _xu, _) = watching(os, dir, &link);
        let on = |a: &Headless| {
            let key = a.screen().accessibility(Some("id:watch-mic")).unwrap();
            key.map(|n| (n.name.clone(), n.pressed))
        };
        let muted = |a: &Headless| on(a).and_then(|(_, p)| p) == Some(Checked::True);
        assert!(!muted(&app), "{os:?}");
        app.tap("id:watch-mic");
        until(&mut app, "muted", muted);
        watch_key(&mut app, "全屏");
        until(&mut app, "the key over the picture", |a| {
            named(a, "退出全屏").is_some() && a.count("id:watch-mic") == 1 && muted(a)
        });
        until(&mut app, "the other keys gone", |a| {
            a.count("id:watch-keys") == 0
        });
        app.tap("id:watch-mic");
        until(&mut app, "the mic on", |a| !muted(a));
        app.back().unwrap();
        app.wait_id("id:messages");
        app.back().unwrap();
        app.wait_gone("id:page-watch");
        until(&mut app, "the call bar's key agrees", |a| {
            pressed(a, "闭麦") == Some(Checked::False)
        });

        open_setting(&mut app, "settings-voice");
        app.tap("role:radio[按键说话]");
        until(&mut app, "ptt selected", |a| {
            named(a, "按键说话").and_then(|n| n.checked) == Some(Checked::True)
        });
        open_my_channel(&mut app);
        until(&mut app, "the tile", |a| a.count("id:share-view") == 1);
        app.tap("id:share-view");
        app.wait_id("id:page-watch");
        let talks = |a: &Headless, down| on(a) == Some(("按住说话".to_owned(), Some(down)));
        until(&mut app, "hold to talk", |a| talks(a, Checked::False));
        let still = point(px(0.0), px(0.0));
        app.drag_and_hold("id:watch-mic", still, DragOptions::default())
            .unwrap();
        until(&mut app, "talking", |a| talks(a, Checked::True));
        app.drop_held().unwrap();
        until(&mut app, "the finger lifted", |a| talks(a, Checked::False));
    });
}

/// Presses the watch page's key `name`, after a tap on the picture shows
/// the keys if they are not up.
fn watch_key(app: &mut Headless, name: &str) {
    if named(app, name).is_none() {
        app.tap("id:share-view");
    }
    until(app, name, |a| named(a, name).is_some());
    app.press(&format!("role:button[{name}]")).unwrap();
}

/// What the app last asked the system for: the orientations, as
/// `ModalConfig` bits (0: the app's own), and whether the status bar
/// hides.
fn system_ui(app: &Headless) -> (u8, bool) {
    let commands = app.screen().commands();
    let turned = commands.iter().rev().find_map(|(_, c)| match c {
        nsh_core::Command::Orientations(bits) => Some(*bits),
        _ => None,
    });
    let hidden = commands.iter().rev().find_map(|(_, c)| match c {
        nsh_core::Command::StatusBar(bar) => Some(bar.hidden),
        _ => None,
    });
    (turned.unwrap_or(0), hidden.unwrap_or(false))
}

/// A member who is no admin: their server menu has no settings, and no
/// one's sheet offers an admin's action. The menu of a server that went
/// away offers only to disconnect it and to remove it. It checks each
/// choice again as it acts, so one made before the server went away opens
/// nothing.
#[test]
fn a_member_has_no_settings_and_an_away_server_offers_only_to_leave_it() {
    both_os(|os, dir| {
        let (link, key) = server("杭州");
        let pipe = Pipe::to(&link);
        let _xu = Peer::join(&dir.join("xu"), &link, "老许", 0, false);
        let mut app = start(os, &dir.join("me"));
        let menus = Menus::keep(&mut app);
        welcome(&mut app, &pipe.link);
        until(&mut app, "老许", |a| named(a, "老许").is_some());
        app.tap("role:button[老许]");
        until(&mut app, "老许's sheet", |a| {
            named(a, "老许的音量").is_some()
        });
        assert!(
            named(&app, "设为管理员").is_none() && named(&app, "移出服务器").is_none(),
            "{os:?}: a member has no admin's actions"
        );
        app.back().unwrap();
        until(&mut app, "the sheet closed", |a| {
            named(a, "老许的音量").is_none()
        });

        let copied = |a: &Headless| {
            a.screen()
                .clipboard()
                .and_then(Invite::parse)
                .is_some_and(|i| i.key == key && i.token.is_some())
                && a.screen().shows("已复制邀请链接")
        };
        // The menu asks again before it acts, as a stale choice would.
        server_menu(&mut app, "服务器设置…");
        app.tick(200);
        assert!(
            app.count("id:server-name") == 0,
            "{os:?}: no settings for a member"
        );
        copy_invite(&mut app);
        until(&mut app, "the invite copied", copied);
        assert!(
            app.count("id:server-name") == 0,
            "{os:?}: no settings for a member"
        );

        // What a choice of the menu opens.
        let opened = |a: &Headless| {
            a.count("label:林舟（你），在线") + a.count("id:invite-row") + a.count("id:server-name")
        };
        server_menu(&mut app, "成员");
        until(&mut app, "the members", |a| opened(a) == 1);
        app.back().unwrap();
        until(&mut app, "the members closed", |a| opened(a) == 0);
        let offered = |a: &Headless| -> Vec<String> {
            let items = menus.of(a, "id:server-menu").into_iter();
            items.filter(|i| !i.disabled).map(|i| i.label).collect()
        };
        assert_eq!(
            offered(&app),
            ["邀请链接…", "成员", "断开连接", "移除服务器"],
            "{os:?}"
        );

        pipe.cut(true);
        // Away, the server gives no invite, so the key goes.
        until(&mut app, "the server away, no invite key", |a| {
            nodes(a).iter().any(|n| n.name.contains("正在重连")) && a.count("id:home-invite") == 0
        });
        assert_eq!(offered(&app), ["断开连接", "移除服务器"], "{os:?}");
        app.set_clipboard(None);
        for stale in ["invites", "members", "settings", "admin-invite"] {
            choose(&mut app, "id:server-menu", stale);
            app.tick(200);
            assert_eq!(opened(&app), 0, "{os:?}: {stale} of an away server");
        }
        assert_eq!(app.screen().clipboard(), None, "{os:?}");
    });
}

/// An admin's 服务器设置, its rows and the name typed there stay through a
/// drop the app hides, as home's invite key does; a drop past the grace
/// closes them as it shows.
#[test]
fn a_link_back_within_the_grace_keeps_server_settings_and_the_name_typed() {
    let Some(_one) = own_app() else { return };
    const GRACE: Duration = Duration::from_secs(1);
    let down = |a: &Headless| {
        nodes(a)
            .iter()
            .any(|n| n.name == "立即重试" || n.name.contains("正在重连"))
    };
    for os in [Os::Ios, Os::Android] {
        let pipe = Pipe::to(&admin_server());
        let dirs = tempfile::tempdir().unwrap();
        let mut app = enter(os, &dirs.path().join("me"), &pipe.link);
        until(&mut app, "online as admin", |a| {
            named(a, "林舟（你），管理员").is_some()
        });
        server_menu(&mut app, "服务器设置…");
        app.wait_id("id:server-name");
        app.clear("id:server-name").unwrap();
        app.type_text("id:server-name", "西湖").unwrap();
        let rows = ["id:settings-stickers", "id:home-invite"];
        let kept = |a: &Headless| {
            a.screen().input_text("id:server-name").unwrap() == Some("西湖")
                && rows.iter().all(|id| a.count(id) == 1)
        };
        assert!(kept(&app), "{os:?}");

        let cut = std::time::Instant::now();
        pipe.cut(false);
        let (mut shown, mut lost) = (Vec::new(), Vec::new());
        while cut.elapsed() < GRACE + Duration::from_millis(500) {
            app.tick(10);
            if down(&app) {
                shown.push(cut.elapsed());
            }
            if !kept(&app) {
                lost.push(cut.elapsed());
            }
        }
        assert!(shown.is_empty(), "{os:?}: the drop showed at {shown:?}");
        assert!(
            lost.is_empty(),
            "{os:?}: the settings, a row or the name went at {lost:?}"
        );

        // A drop past the grace closes the settings, once it shows.
        let cut = std::time::Instant::now();
        pipe.cut(true);
        until(&mut app, "the settings closed", |a| {
            a.count("id:server-name") == 0
        });
        assert!(
            cut.elapsed() >= GRACE,
            "{os:?}: closed {:?} after the cut",
            cut.elapsed()
        );
        assert!(down(&app), "{os:?}: the app shows the drop");
    }
}

/// A drop the app hides changes nothing on it, whatever is open. 网络 counts
/// the drop, and what needs the link on a message or a person goes off with
/// it.
#[test]
fn a_hidden_drop_changes_nothing_on_any_page() {
    let pages: [fn(&mut Headless); 4] = [
        |app| {
            server_menu(app, "服务器设置…");
            app.wait_id("id:settings-channels");
            app.tap("id:settings-channels");
            app.wait_id("id:new-channel");
        },
        |app| {
            server_menu(app, "服务器设置…");
            app.wait_id("id:settings-channels");
        },
        |_| {},
        open_my_channel,
    ];
    both_os(|os, dir| {
        for (n, open) in pages.into_iter().enumerate() {
            let dir = dir.join(n.to_string());
            let (admin, members) = staffed_server(1);
            let _xu = Peer::join_by_link(&dir.join("xu"), &members[0], "老许");
            let pipe = Pipe::to(&admin);
            let mut app = start(os, &dir.join("me"));
            let watch = hidden::Watch::on(&mut app);
            welcome(&mut app, &pipe.link);
            until(&mut app, "老许 there", |a| named(a, "老许").is_some());
            open(&mut app);
            watch.holds_still(&mut app, &pipe.inner);
        }
    });
}

/// A launch invite previews its server and waits for 加入.
#[test]
fn a_launch_link_fills_the_first_launch_screen() {
    let Some(_one) = own_app() else { return };
    let dir = tempfile::tempdir().unwrap();
    for os in [Os::Ios, Os::Android] {
        let (hangzhou, _) = server("杭州");
        let mut app = start_with_link(os, &dir.path().join(format!("{os:?}")), &hangzhou);
        until(&mut app, "the launch link in the field", |a| {
            shows_destination(a, &hangzhou)
        });
        assert!(
            nodes(&app)
                .iter()
                .all(|n| n.value.as_deref() != Some(hangzhou.as_str()))
        );
        app.tap("id:invite-preview");
        app.wait_gone("id:invite-preview");
        app.type_text("id:invite", "voice.example.org").unwrap();
        assert_eq!(
            app.screen().input_text("id:invite").unwrap(),
            Some("voice.example.org")
        );
        app.wait_id("id:key");
        app.open_with_url(&hangzhou).unwrap();
        app.type_text("id:name", "林舟").unwrap();
        until(&mut app, "the invite preview returns", |a| {
            shows_destination(a, &hangzhou)
        });
        app.tap("id:guide-next");
        points_to(&app, "id:mute-row");
        let (_, y, _, h) = place(&app, "id:guide-next");
        assert!(y + h <= place(&app, "id:name-row").1);
        app.tap("role:button[加入]");
        until(&mut app, "the room", |a| named(a, "大厅").is_some());
    }
}

fn press_add(app: &mut Headless) {
    to_channels(app);
    app.tap("id:rail-add");
}

/// Adds the server of `link`; its channel list shows.
fn add_server(app: &mut Headless, link: &str) {
    press_add(app);
    app.set_clipboard(Some(link.to_owned()));
    app.tap("role:button[粘贴]");
    until(app, "the link pasted", |a| {
        a.screen().input_text("id:invite").unwrap() == Some(link)
    });
    app.tap("role:button[加入]");
    app.wait_gone("id:invite");
}

/// What the rail's marks say, top to bottom.
fn rail_names(app: &Headless) -> Vec<String> {
    let n = app.count("id:rail-server");
    (0..n)
        .filter_map(|i| {
            let mark = app
                .screen()
                .accessibility(Some(&format!("id:rail-server >> nth={i}")));
            mark.ok().flatten().map(|m| m.name)
        })
        .collect()
}

/// A server out of view that waits to reconnect has a dot on its mark,
/// which says why; both go once the link is back.
#[test]
fn a_server_out_of_view_that_retries_is_marked() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let (weekend, _) = server("周末车队");
        let pipe = Pipe::to(&weekend);
        let mut app = enter(os, &dir.join("me"), &link);
        add_server(&mut app, &pipe.link);
        take_call(&mut app, "杭州");
        let marked = |a: &Headless| {
            let says = rail_names(a)
                .into_iter()
                .find(|n| n.starts_with("周末车队"));
            (a.count("id:needs-user"), says.unwrap_or_default())
        };
        until(&mut app, "both online", |a| {
            marked(a) == (0, "周末车队".to_owned())
        });
        pipe.cut(true);
        until(&mut app, "周末车队 marked", |a| {
            marked(a) == (1, "周末车队，正在重连".to_owned())
        });
        pipe.resume();
        until(&mut app, "周末车队 back", |a| {
            marked(a) == (0, "周末车队".to_owned())
        });
    });
}

/// The name of the mark of `label` on the rail.
fn server_row(app: &Headless, label: &str) -> Option<String> {
    let prefix = format!("{label}，");
    nodes(app)
        .into_iter()
        .find(|n| {
            n.role == Some(AccessibilityRole::Button)
                && (n.name == label || n.name.starts_with(&prefix))
        })
        .map(|n| n.name)
}

/// Shows the channel tree of the saved server named `label` from the
/// rail.
fn pick_server(app: &mut Headless, label: &str) {
    to_servers(app);
    until(app, "the server's mark", |a| server_row(a, label).is_some());
    let row = server_row(app, label).unwrap();
    app.press(&format!("role:button[{row}]")).unwrap();
    until(app, "the server in view", |a| {
        nodes(a)
            .iter()
            .any(|n| n.selected && (n.name == label || n.name.starts_with(&format!("{label}，"))))
    });
}

/// Shows `label` and opens this user's channel there, which brings the
/// call: showing a server alone moves nothing. Back on the root after.
fn take_call(app: &mut Headless, label: &str) {
    pick_server(app, label);
    open_my_channel(app);
    to_servers(app);
}

/// 断开连接 in the menu a long press on the rail's mark of `label` opens:
/// the link ends, and the server stays saved. Back on the root after.
fn disconnect(app: &mut Headless, label: &str) {
    to_servers(app);
    until(app, "the server's mark", |a| server_row(a, label).is_some());
    let mark = format!("role:button[{}]", server_row(app, label).unwrap());
    choose_held(app, &mark, "disconnect");
    let left = format!("{label}，已离开");
    until(app, "the server left", |a| {
        server_row(a, label).as_deref() == Some(&left)
    });
}

/// The microphone goes only where the user chose: adding a server takes it
/// at once (even while unreachable), viewing a server that is off connects
/// nothing and moves nothing, joining an off server connects it and takes
/// the microphone, and 立即重试 stays 正在重连 rather than 正在连接.
#[test]
fn the_microphone_moves_only_with_the_users_choice() {
    both_os(|os, dir| {
        let (hangzhou, _) = server("杭州");
        let (weekend, _) = server("周末车队");
        let (behind, _) = server("无人");
        let gone = Pipe::to(&behind);
        gone.cut(true);
        // Never reached, 无人 goes by its host.
        let gone_addr = gone.inner.addr.to_string();
        let gone_row = format!("{}，正在重连", host_of(&gone_addr).unwrap());
        let peer = Peer::join(&dir.join("zhou"), &hangzhou, "小周", 0, false);
        let mut app = enter(os, &dir.join("me"), &hangzhou);
        until(&mut app, "mic in 杭州", |_| {
            peer.sees_muted("林舟") == Some(false)
        });

        // Adding an unreachable server gives it the microphone at once:
        // 杭州 hears 林舟 muted and the dock follows it as it retries.
        add_server(&mut app, &gone.link);
        until(&mut app, "the retry notice with countdown", |a| {
            named(a, "立即重试").is_some()
                && a.screen().shows("正在重连")
                && nodes(a)
                    .iter()
                    .any(|n| n.name.starts_with("正在重连，") && n.name.ends_with(" s"))
        });
        until(&mut app, "mic out of 杭州", |_| {
            peer.sees_muted("林舟") == Some(true)
        });
        assert_eq!(
            app.count("id:dock-place"),
            1,
            "{os:?}: the dock shows the chosen server before its room"
        );

        // Hold the next dial open: 立即重试 dials as a retry (正在重连),
        // never back to 正在连接.
        gone.hold();
        gone.resume();
        app.tap("role:button[立即重试]");
        until(&mut app, "dialing as a retry without retry button", |a| {
            named(a, "正在重连").is_some() && named(a, "立即重试").is_none()
        });
        to_servers(&mut app);
        until(&mut app, "its row retrying", |a| {
            nodes(a).iter().any(|n| n.name == gone_row)
        });
        assert!(
            !nodes(&app).iter().any(|n| n.name.contains("正在连接")),
            "{os:?}: retry never reads 正在连接"
        );

        // Showing joined 杭州 from the rail moves nothing; its channel takes
        // the microphone back.
        pick_server(&mut app, "杭州");
        app.tick(300);
        assert_eq!(
            peer.sees_muted("林舟"),
            Some(true),
            "{os:?}: the rail only shows a server"
        );
        open_my_channel(&mut app);
        until(&mut app, "mic back in 杭州", |_| {
            peer.sees_muted("林舟") == Some(false)
        });

        // Join 周末车队 then 离开 so it is Off; return to 杭州, then view
        // Off 周末车队: viewing connects nothing and leaves the mic in 杭州.
        add_server(&mut app, &weekend);
        until(&mut app, "in 周末车队", |a| online_on(a, "周末车队"));
        disconnect(&mut app, "周末车队");
        until(&mut app, "周末车队 off", |a| {
            server_row(a, "周末车队").as_deref() == Some("周末车队，已离开")
        });
        take_call(&mut app, "杭州");
        until(&mut app, "杭州 active again", |a| {
            a.count("id:dock-place") == 1 && peer.sees_muted("林舟") == Some(false)
        });
        pick_server(&mut app, "周末车队");
        until(&mut app, "viewing off 周末车队", |a| {
            named(a, "加入").is_some()
        });
        app.tick(300);
        // The dock still names the call's channel; no row lists one.
        assert!(
            named(&app, "加入").is_some() && !has(&app, AccessibilityRole::Button, "大厅"),
            "{os:?}: viewing an off server never connects"
        );
        assert_eq!(
            peer.sees_muted("林舟"),
            Some(false),
            "{os:?}: viewing an off server keeps the mic in 杭州"
        );
        assert_eq!(
            app.count("id:dock-place"),
            1,
            "{os:?}: the dock stays on 杭州"
        );

        // Tapping 加入 on the off server connects it and moves the mic there.
        app.tap("role:button[加入]");
        until(&mut app, "周末车队 joined with mic", |a| {
            named(a, "大厅").is_some() && peer.sees_muted("林舟") == Some(true)
        });
    });
}

/// A server that takes connections and never answers: its link and host.
fn silent_server() -> (String, String) {
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = silent.local_addr().unwrap();
    std::thread::spawn(move || {
        let held: Vec<_> = silent.incoming().collect();
        drop(held);
    });
    let link = howl_ui::invite::Invite {
        addr: addr.to_string(),
        key: howl_client::ServerKey([9; 32]),
        token: None,
        channel: None,
    }
    .link();
    (link, addr.ip().to_string())
}

/// Whether the dock's call is the current item.
fn call_is_here(app: &Headless) -> bool {
    let line = app.screen().accessibility(Some("id:dock-line")).unwrap();
    line.unwrap().selected
}

/// The call on a server that has not answered, with another in view: the
/// dock's text leads back to the call's server, and there is current.
#[test]
fn the_dock_leads_to_a_call_still_connecting() {
    both_os(|os, dir| {
        let (hangzhou, _) = server("杭州");
        let mut app = enter(os, &dir.join("me"), &hangzhou);
        to_channels(&mut app);
        until(&mut app, "the call in 大厅", |a| {
            call_line(a).starts_with("大厅，杭州")
        });
        assert!(!call_is_here(&app), "{os:?}: it opens the room");
        let (link, host) = silent_server();
        add_server(&mut app, &link);
        until(&mut app, "the call connecting", |a| {
            call_line(a) == format!("{host}，正在连接") && call_is_here(a)
        });
        pick_server(&mut app, "杭州");
        until(&mut app, "the way back", |a| !call_is_here(a));
        app.tap("id:dock-line");
        until(&mut app, "the call's server in view", call_is_here);
        assert_eq!(app.count("id:page-home"), 1, "{os:?}");
    });
}

/// A first connection (attempt 0) reads 正在连接 while dialing. The
/// dock's text stands for the call: before its room comes, it says the
/// call's server, and with that server in view it is the current item.
/// The face opens 我.
#[test]
fn first_connection_reads_connecting_while_dialing() {
    let Some(_one) = own_app() else { return };
    let (link, host) = silent_server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(Os::Ios, &dirs.path().join("me"));
    app.wait_id("role:button[加入]");
    app.type_text("id:name", "林舟").unwrap();
    app.set_clipboard(Some(link.clone()));
    app.tap("role:button[粘贴]");
    until(&mut app, "link pasted", |a| shows_destination(a, &link));
    app.tap("role:button[加入]");
    // Before it answers, the server goes by its host.
    let row = format!("{host}，正在连接");
    until(&mut app, "connecting on attempt 0", |a| {
        a.screen().shows("正在连接")
    });
    // The dock says the same, and the floating window waits for a room.
    until(&mut app, "the dock connecting", |a| call_line(a) == row);
    assert_eq!(app.count("id:float"), 0, "no room yet");
    assert!(call_is_here(&app), "the server's tree is in view");
    app.tap("id:dock-line");
    app.settle();
    assert_eq!(app.count("id:page-home"), 1, "nowhere else to go");
    app.tap("id:dock-me");
    app.wait_id("id:page-me");
    to_servers(&mut app);
    until(&mut app, "the server's row connecting", |a| {
        nodes(a).iter().any(|n| n.name == row)
    });
}

/// At start with a connected server and no active mic choice, the phone
/// shows the root page without picking a mic target until the user
/// opens a channel there.
#[test]
fn a_start_picks_no_server_for_the_microphone() {
    both_os(|os, dir| {
        let (hangzhou, key) = server("杭州");
        let invite = howl_ui::invite::Invite::parse(&hangzhou).unwrap();
        let peer = Peer::join(&dir.join("zhou"), &hangzhou, "小周", 0, false);
        let dir = dir.join("me");
        {
            let client = Client::start(&dir, Box::new(()), Arc::new(()), |_| {}).unwrap();
            client.act(Action::SetName("林舟".into()));
            client.act(Action::AddServer {
                key,
                addr: invite.addr,
                invite: Some(support::invite(key)),
                channel: None,
            });
            client.act(Action::Connect(key));
        }
        let mut app = start(os, &dir);
        to_servers(&mut app);
        // No call: the microphone goes nowhere, so the row names none.
        until(&mut app, "the rail with no call", |a| {
            server_row(a, "杭州").as_deref() == Some("杭州")
        });
        app.tick(300);
        assert_eq!(
            peer.sees_muted("林舟"),
            Some(true),
            "{os:?}: start never picks a mic target"
        );
        assert_eq!(
            app.count("id:dock-place"),
            0,
            "{os:?}: no call, no voice line"
        );

        // Showing 杭州 from the rail moves nothing; opening its channel
        // takes the microphone there.
        pick_server(&mut app, "杭州");
        app.tick(300);
        assert_eq!(peer.sees_muted("林舟"), Some(true), "{os:?}: only shown");
        open_my_channel(&mut app);
        until(&mut app, "mic moves after the channel opens", |_| {
            peer.sees_muted("林舟") == Some(false)
        });
        to_channels(&mut app);
        until(&mut app, "the call's voice line", |a| {
            a.count("id:dock-place") == 1
        });
    });
}

/// Joining a saved server again through the invite sheet keeps its own
/// server name because the sheet did not edit the name.
#[test]
fn rejoining_a_saved_server_via_invite_keeps_its_own_name() {
    let Some(_one) = own_app() else { return };
    let (hangzhou, hz_key) = server("杭州");
    let (weekend, wk_key) = server("周末车队");
    let hz = howl_ui::invite::Invite::parse(&hangzhou).unwrap();
    let wk = howl_ui::invite::Invite::parse(&weekend).unwrap();
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path().join("me");
    {
        let client = Client::start(&dir, Box::new(()), Arc::new(()), |_| {}).unwrap();
        client.act(Action::SetName("林舟".into()));
        client.act(Action::AddServer {
            key: hz_key,
            addr: hz.addr,
            invite: Some(support::invite(hz_key)),
            channel: None,
        });
        client.act(Action::SetServerName {
            server: hz_key,
            name: Some("小林".into()),
        });
        client.act(Action::AddServer {
            key: wk_key,
            addr: wk.addr,
            invite: Some(support::invite(wk_key)),
            channel: None,
        });
        client.act(Action::Connect(wk_key));
        client.act(Action::SetActive(wk_key));
        std::thread::sleep(Duration::from_millis(300));
    }
    let mut app = start(Os::Android, &dir);
    to_servers(&mut app);
    until(&mut app, "started on 周末车队", |a| {
        server_row(a, "周末车队").as_deref() == Some("周末车队，你在大厅")
    });
    add_server(&mut app, &hangzhou);
    until(&mut app, "杭州 joined with its own name", |a| {
        named(a, "小林（你）").is_some()
    });
}

/// Drafts belong to each channel, survive closing chat, and stay
/// through a pending channel switch, which shows no composer.
#[test]
fn drafts_stay_per_channel_and_through_a_pending_move() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let pipe = Pipe::to(&link);
        let mut app = enter(os, &dir.join("me"), &pipe.link);

        // Write separate drafts in 大厅 and 游戏开黑.
        open_chat(&mut app);
        app.wait_id("id:message");
        app.type_text("id:message", "给大厅的话").unwrap();
        app.back().unwrap();
        app.wait_gone("id:message");

        to_channels(&mut app);

        app.tap("role:button[游戏开黑]");
        until(&mut app, "in 游戏开黑", |a| in_channel(a, "游戏开黑"));
        open_chat(&mut app);
        app.wait_id("id:message");
        assert_eq!(
            app.screen().input_text("id:message").unwrap(),
            Some(""),
            "{os:?}: 游戏开黑 has its own empty draft"
        );
        app.type_text("id:message", "给开黑的话").unwrap();
        app.back().unwrap();
        app.wait_gone("id:message");

        // Return to 大厅: its draft is still there.
        to_channels(&mut app);
        app.tap("role:button[大厅]");
        until(&mut app, "back in 大厅", |a| in_channel(a, "大厅"));

        // Hold the channel move so the server has not echoed it yet: the
        // room page of 游戏开黑 has no composer until the move lands, so
        // nothing goes to 大厅 by mistake, and 大厅's draft stays.
        pipe.hold();
        to_channels(&mut app);
        app.tap("role:button[游戏开黑]");
        app.wait_id("id:page-channel");
        app.tick(300);
        assert_eq!(
            app.count("id:message"),
            0,
            "{os:?}: no composer while the move is pending"
        );

        // Drop and reconnect: the core reconnects to 游戏开黑 (the move
        // requested before the cut), and its own draft shows.
        pipe.cut(false);
        until(&mut app, "reconnected in 游戏开黑", |a| {
            named(a, "立即重试").is_none() && in_channel(a, "游戏开黑")
        });
        open_chat(&mut app);
        until(&mut app, "游戏开黑's draft", |a| {
            a.screen().input_text("id:message").ok().flatten() == Some("给开黑的话")
        });
        // Back in 大厅, its draft sends and clears.
        to_channels(&mut app);
        app.tap("role:button[大厅]");
        until(&mut app, "in 大厅", |a| in_channel(a, "大厅"));
        open_chat(&mut app);
        until(&mut app, "online with 大厅 draft", |a| {
            a.screen().enabled("id:message").unwrap_or(false)
                && a.screen().input_text("id:message").unwrap() == Some("给大厅的话")
        });
        app.submit("id:message").unwrap();
        until(&mut app, "sent in 大厅 and draft cleared", |a| {
            nodes(a).iter().any(|n| n.name.contains("：给大厅的话"))
                && a.screen().input_text("id:message").unwrap() == Some("")
        });

        // Sending in 大厅 never touched 游戏开黑's draft.
        app.back().unwrap();
        app.wait_gone("id:message");
        to_channels(&mut app);
        app.tap("role:button[游戏开黑]");
        until(&mut app, "back in 游戏开黑", |a| {
            in_channel(a, "游戏开黑")
        });
        open_chat(&mut app);
        until(&mut app, "游戏开黑 draft untouched", |a| {
            a.screen().input_text("id:message").unwrap() == Some("给开黑的话")
        });
    });
}

/// A draft and the message it answers are back after the app starts again
/// on its data, and go as one reply. Sent, neither comes back.
#[test]
fn a_draft_comes_back_after_a_restart_until_it_is_sent() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let lan = Peer::join(&dir.join("lan"), &link, "阿岚", 0, false);
        lan.say("人齐了吗？");
        let me = dir.join("me");
        let mut app = enter(os, &me, &link);
        open_chat(&mut app);
        let asked = said(&mut app, "人齐了吗？");
        choose_held(&mut app, &asked, "reply");
        app.wait_id("id:reply-bar");
        app.type_text("id:message", "快了").unwrap();
        app.set_environment("away", |e| e.lifecycle = Lifecycle::Background)
            .unwrap();
        drop(app);

        let written = |a: &Headless| {
            let text = a.screen().input_text("id:message").ok().flatten();
            text.map(str::to_owned)
        };
        let mut app = start(os, &me);
        open_chat(&mut app);
        until(&mut app, "the draft back", |a| {
            written(a).as_deref() == Some("快了")
                && a.screen().enabled("id:message").unwrap_or(false)
        });
        let line = "正在回复 阿岚：人齐了吗？";
        assert_eq!(answering(&app).as_deref(), Some(line), "{os:?}");
        app.submit("id:message").unwrap();
        let answer = said(&mut app, "快了");
        assert!(
            answer.ends_with("：回复 阿岚：人齐了吗？，快了"),
            "{os:?}: {answer}"
        );
        drop(app);

        let mut app = start(os, &me);
        open_chat(&mut app);
        said(&mut app, "快了");
        assert_eq!(written(&app).as_deref(), Some(""), "{os:?}");
        assert_eq!(answering(&app), None, "{os:?}");
    });
}

/// 身份文件: 导出身份… sends this user's key, sealed with a passphrase
/// typed twice, to the share sheet; 导入身份… opens 老许's file and, once
/// confirmed, makes this phone 老许, who logs in again.
fn identity_file(os: Os) {
    use howl_server::Keypair;
    use howl_ui::strings;
    use nsh_core::JsonValue;
    use nsh_testing::DialogAnswer;
    let dirs = tempfile::tempdir().unwrap();
    let (link, _) = server("杭州");
    let peer_dir = dirs.path().join("老许");
    let peer = Peer::join(&peer_dir, &link, "老许", 0, false);
    let me = dirs.path().join("me");
    let mut app = enter(os, &me, &link);
    let shows = |a: &Headless, line: howl_ui::language::Word| a.screen().shows(line.get());
    let on_disk = |dir: &std::path::Path| {
        let private = std::fs::read(dir.join(howl_client::IDENTITY_FILE)).unwrap();
        *Keypair::from_private(private.try_into().unwrap()).public()
    };
    let mine = on_disk(&me);
    open_profile(&mut app);
    assert!(shows(&app, strings::ONE_DEVICE_ONLINE));

    let shared = JsonValue::from_iter([("action", JsonValue::from("shared"))]);
    app.call_fake(SHARE, "answer", std::slice::from_ref(&shared))
        .unwrap();
    app.tap("id:export-identity");
    app.type_text("id:passphrase", "correct horse").unwrap();
    app.type_text("id:passphrase-again", "correct hors")
        .unwrap();
    app.tap("id:export");
    until(&mut app, "the passphrases differ", |a| {
        shows(a, strings::PASSPHRASE_MISMATCH)
    });
    app.type_text("id:passphrase-again", "e").unwrap();
    app.tap("id:export");
    // iOS answers once the app finished with the file; Android once the
    // user chose the app, which reads the file after, so it stays.
    let (done, stays) = match os {
        Os::Ios => (strings::IDENTITY_EXPORTED, false),
        _ => (strings::IDENTITY_SHARED, true),
    };
    until(&mut app, "exported", |a| shows(a, done));
    let files = shared_files(&mut app);
    assert_eq!(files.len(), 1, "{os:?}: {files:?}");
    assert!(files[0].ends_with(".howlid"), "{files:?}");
    let exists = |f: &String| std::path::Path::new(f).exists();
    assert_eq!(exists(&files[0]), stays, "{os:?}");
    if stays {
        // The next export takes a path of its own, and the first file goes.
        app.call_fake(SHARE, "answer", std::slice::from_ref(&shared))
            .unwrap();
        app.tap("id:export-identity");
        app.type_text("id:passphrase", "correct horse").unwrap();
        app.type_text("id:passphrase-again", "correct horse")
            .unwrap();
        app.tap("id:export");
        let mut files = Vec::new();
        for _ in 0..WAIT.as_millis() / 50 {
            files = shared_files(&mut app);
            if files.len() == 2 {
                break;
            }
            app.tick(50);
        }
        assert_eq!(files.len(), 2, "{files:?}");
        assert_ne!(files[0], files[1]);
        assert!(!exists(&files[0]) && exists(&files[1]), "{files:?}");
    }

    let file = Keypair::from_private(
        std::fs::read(peer_dir.join(howl_client::IDENTITY_FILE))
            .unwrap()
            .try_into()
            .unwrap(),
    )
    .export(b"other passphrase");
    app.answer_picks_myself();
    app.answer_dialogs_myself();
    app.tap("id:import-identity");
    until(&mut app, "the file picker", |a| a.pending_pick().is_some());
    let data = nsh_core::ImageData::from(file);
    let picked = nsh_core::picker::PickedFile::new("x.howlid", "application/octet-stream", data);
    app.answer_pick(vec![picked]).unwrap();
    app.type_text("id:passphrase", "other passphrase").unwrap();
    app.tap("id:import");
    until(&mut app, "the question", |a| a.pending_dialog().is_some());
    assert_eq!(on_disk(&me), mine, "nothing changes before the answer");
    let replace = DialogAnswer::Press(strings::REPLACE_IDENTITY.get().into());
    app.answer_dialog(replace).unwrap();
    until(&mut app, "imported", |a| {
        shows(a, strings::IDENTITY_IMPORTED)
    });
    assert_eq!(on_disk(&me), on_disk(&peer_dir), "{os:?}");
    drop(peer);
    // How it ended goes with the page.
    app.back().unwrap();
    app.wait_gone("id:page-me-identity");
    app.press("id:me-identity").unwrap();
    app.wait_for_within("id:page-me-identity", WAIT).unwrap();
    assert!(!shows(&app, strings::IDENTITY_IMPORTED), "{os:?}");
}

/// 试音 beside the meter: off in voice, with why under the group; out of
/// voice, still connected, a tap plays the microphone back, labelled 停止试音, after a
/// question where the output's type does not say where it plays. The
/// loudspeaker, the app going to the background and the page going each
/// end it.
fn mic_test(os: Os) {
    let dirs = tempfile::tempdir().unwrap();
    let (link, _) = server("杭州");
    let system = System::default();
    let mut app = start_on(os, &dirs.path().join("me"), system.media(os));
    welcome(&mut app, &link);
    let off =
        |a: &Headless, why| named(a, "试音").is_some_and(|n| n.disabled) && named(a, why).is_some();
    let on = |a: &Headless| named(a, "试音").is_some_and(|n| !n.disabled);
    open_setting(&mut app, "settings-voice");
    until(&mut app, "off in voice", |a| off(a, "语音中无法试音"));
    // 离开语音 keeps the server connected: 试音 needs no disconnect.
    open_my_channel(&mut app);
    app.tap("role:button[离开语音]");
    until(&mut app, "out of voice, connected", |a| {
        a.count("id:call") == 0 && a.count("id:join-voice") == 1
    });

    app.answer_dialogs_myself();
    open_setting(&mut app, "settings-voice");
    until(&mut app, "on out of voice", on);
    app.tap("role:button[试音]");
    until(&mut app, "the question", |a| a.pending_dialog().is_some());
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some("请先戴上耳机"),
        "{os:?}"
    );
    app.answer_dialog(DialogAnswer::Press("开始试音".into()))
        .unwrap();
    until(&mut app, "the test runs", |a| {
        system.loopback() && named(a, "停止试音").is_some()
    });
    system.say(System::on_loudspeaker());
    until(&mut app, "the loudspeaker ends it", |a| {
        !system.loopback() && off(a, "请戴上耳机再试音")
    });
    system.say(System::on_headset());
    until(&mut app, "on again", on);
    app.tap("role:button[试音]");
    until(&mut app, "the test runs again, unasked", |a| {
        system.loopback() && a.pending_dialog().is_none()
    });
    let away = |e: &mut Environment| e.lifecycle = Lifecycle::Background;
    app.set_environment("background", away).unwrap();
    until(&mut app, "the back ends it", |_| !system.loopback());
    app.set_environment("active", |e| e.lifecycle = Lifecycle::Active)
        .unwrap();
    // The device opens again on the phone's route, which asks again.
    until(&mut app, "on in front", on);
    app.tap("role:button[试音]");
    until(&mut app, "the question again", |a| {
        a.pending_dialog().is_some()
    });
    app.answer_dialog(DialogAnswer::Press("开始试音".into()))
        .unwrap();
    until(&mut app, "the test runs once more", |_| system.loopback());
    to_channels(&mut app);
    until(&mut app, "the page going ends it", |_| {
        !system.loopback() && !system.metering()
    });
}

/// Data a later build wrote: the app says so and asks for an update,
/// offers no way in, and leaves the data as it is.
fn newer_data(os: Os) {
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path().join("me");
    drop(Client::start(&dir, Box::new(()), Arc::new(()), |_| {}).unwrap());
    let store = dir.join(howl_client::STORE_FILE);
    let newer = rusqlite::Connection::open(&store).unwrap();
    newer.pragma_update(None, "user_version", 999).unwrap();
    drop(newer);
    let before = std::fs::read(&store).unwrap();

    let mut app = start(os, &dir);
    until(&mut app, "the request to update", |a| {
        named(a, "数据来自更新版本的 Howl").is_some() && named(a, "请更新 Howl").is_some()
    });
    assert!(named(&app, "加入").is_none(), "{os:?}: no way in");
    app.press("role:button[打开发布页]").unwrap();
    until(&mut app, "the newest release in the browser", |a| {
        a.screen().opened_urls() == ["https://github.com/leetingo/howl/releases/latest"]
    });
    drop(app);
    assert_eq!(
        std::fs::read(&store).unwrap(),
        before,
        "{os:?}: left as it was"
    );
}

/// A damaged data file: the app says that it cannot open the data and
/// what to do, and leaves the file as it is.
fn unreadable_data(os: Os) {
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path().join("me");
    std::fs::create_dir(&dir).unwrap();
    let store = dir.join(howl_client::STORE_FILE);
    let damaged = [0x5a; 4096];
    std::fs::write(&store, damaged).unwrap();

    let mut app = start(os, &dir);
    until(&mut app, "why Howl does not start", |a| {
        named(a, "无法打开 Howl 的数据").is_some()
            && named(a, "请检查存储空间，然后重新启动 Howl").is_some()
    });
    assert!(named(&app, "加入").is_none(), "{os:?}: no way in");
    drop(app);
    let after = std::fs::read(&store).unwrap();
    assert_eq!(after, damaged, "{os:?}: left as it was");
}

/// The core dies in a call: one page says so and what to do, in place of
/// the call and the server.
fn core_died(os: Os) {
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let media = Dying::default();
    let mut app = start_on(os, &dirs.path().join("me"), Box::new(media.clone()));
    welcome(&mut app, &link);
    open_my_channel(&mut app);
    until(&mut app, "the call", |a| a.count("id:call") == 1);
    media.die();
    until(&mut app, "what happened", |a| {
        named(a, "Howl 出错，通话和消息已停止").is_some() && named(a, "请重新启动 Howl").is_some()
    });
    let rest = app.count("id:page-home") + app.count("id:call");
    assert_eq!(rest, 0, "{os:?}: nothing else shows");
}

/// The words of this test's people, server and channels, which stay as
/// their users wrote them, and the name of the choice 中文.
const NOT_TRANSLATED: [&str; 7] = ["林舟", "杭州", "大厅", "游戏开黑", "自习室", "闲聊", "中文"];

/// What the screen shows or says in Chinese, besides `NOT_TRANSLATED`.
fn chinese_shown(app: &Headless) -> Vec<String> {
    let chinese = |s: &str| {
        // An avatar shows its name's first character.
        if NOT_TRANSLATED.iter().any(|k| k.starts_with(s)) {
            return false;
        }
        let mut rest = s.to_owned();
        for kept in NOT_TRANSLATED {
            rest = rest.replace(kept, "");
        }
        rest.chars()
            .any(|c| matches!(c, '\u{2e80}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}'))
    };
    let said = nodes(app).into_iter().flat_map(|n| [Some(n.name), n.value]);
    let shown = app.screen().texts().into_iter().map(|t| Some(t.to_owned()));
    said.chain(shown).flatten().filter(|s| chinese(s)).collect()
}

/// Drives `flows::LANGUAGE`: on an English system 跟随系统 speaks English
/// from the first launch on; 中文 in 设置 turns every word shown to Chinese
/// at once and holds at the next start; 跟随系统 gives English back.
fn language(os: Os) {
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path().join("me");
    let english = || Device {
        language: "en-US",
        ..Device::default()
    };
    let mut app = boot(os, &dir, english());
    app.wait_id("role:button[Join]");
    assert_eq!(chinese_shown(&app), Vec::<String>::new(), "{os:?}: welcome");
    app.type_text("id:name", "林舟").unwrap();
    app.set_clipboard(Some(link.clone()));
    app.tap("role:button[Paste]");
    until(&mut app, "the link pasted", |a| shows_destination(a, &link));
    app.tap("role:button[Join]");
    until(&mut app, "the room", |a| named(a, "大厅").is_some());
    assert_eq!(chinese_shown(&app), Vec::<String>::new(), "{os:?}: room");
    open_me(&mut app);
    assert_eq!(chinese_shown(&app), Vec::<String>::new(), "{os:?}: Me");
    open_settings(&mut app);
    assert_eq!(chinese_shown(&app), Vec::<String>::new(), "{os:?}: list");
    for row in ["Appearance", "Language"] {
        assert_eq!(
            named(&app, row).and_then(|n| n.value).as_deref(),
            Some("System"),
            "{os:?}: the system's look and language by default"
        );
    }

    app.tap("id:settings-language");
    app.wait_id("id:page-settings-language");
    app.tap("id:language >> role:radio[中文]");
    until(&mut app, "Chinese at once", |a| {
        named(a, "语言").is_some() && named(a, "Language").is_none()
    });
    app.back().unwrap();
    until(&mut app, "Chinese on 设置", |a| {
        named(a, "外观").is_some()
            && named(a, "语言").and_then(|n| n.value).as_deref() == Some("中文")
    });
    drop(app);
    let mut app = boot(os, &dir, english());
    until(&mut app, "Chinese at the next start", |a| {
        named(a, "大厅").is_some() && call_line(a).starts_with("大厅，杭州")
    });
    open_setting(&mut app, "settings-language");
    app.tap("id:language >> role:radio[跟随系统]");
    until(&mut app, "English again", |a| {
        named(a, "Language").is_some()
    });
    assert_eq!(chinese_shown(&app), Vec::<String>::new(), "{os:?}: back");
}

#[test]
fn the_launch_mark_does_not_block_the_form_or_repeat_on_resume() {
    both_os(|os, dir| {
        let mut config = engine(os, &dir.join("me"), Device::default());
        config.clock = nsh_core::time::Clock::manual(std::time::SystemTime::now());
        let mut app = Headless::start(config).unwrap();
        app.wait_id("id:launch");
        app.tick(160);
        assert_eq!(app.count("id:launch"), 1);
        app.type_text("id:name", "小满").unwrap();
        assert_eq!(app.screen().input_text("id:name").unwrap(), Some("小满"));
        app.tick(320);
        assert_eq!(app.count("id:launch"), 0);
        app.wait_id("id:name");
        app.set_environment("background", |e| e.lifecycle = Lifecycle::Background)
            .unwrap();
        app.set_environment("resume", |e| e.lifecycle = Lifecycle::Active)
            .unwrap();
        assert_eq!(app.count("id:launch"), 0);
    });
}

#[test]
fn first_launch_tour_follows_the_real_settings_and_stops_after_done() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let dir = dir.join("me");
        let mut app = enter(os, &dir, &link);
        app.wait_id("id:guide-veil");
        let screen = if os == Os::Ios {
            (390.0, 844.0)
        } else {
            (412.0, 915.0)
        };
        let veil = (0.0, 0.0, screen.0, screen.1);
        assert_eq!(place(&app, "id:guide-veil"), veil);
        points_to(&app, "id:dock-settings");
        // 我 is no step of the tour, which goes on past a visit there.
        app.tap("id:dock-me");
        app.wait_id("id:page-me");
        app.wait_gone("id:guide-veil");
        app.back().unwrap();
        app.wait_id("id:guide-veil");
        app.tap("id:dock-settings");
        app.wait_id("id:settings-voice");
        if os == Os::Ios {
            under_ios_bar(&mut app, "id:page-settings");
        }
        assert_eq!(app.count("id:guide-cursor"), 1);
        points_to(&app, "id:settings-voice");
        app.tap("id:settings-voice");
        for page in ["voice", "notifications", "look", "language", "update"] {
            let selector = format!("id:page-settings-{page}");
            app.wait_id(&selector);
            if os == Os::Ios {
                under_ios_bar(&mut app, &selector);
            }
            assert_eq!(place(&app, "id:guide-veil"), veil);
            assert_eq!(app.count("id:guide-cursor"), 1, "{os:?}: {page}");
            guide_clear(&app);
            if page == "voice" {
                points_to(&app, "role:radio[语音激活]");
                app.tap("role:switch[降噪]");
                until(&mut app, "the switch responds during the tour", |a| {
                    named(a, "降噪").and_then(|n| n.checked) == Some(Checked::False)
                });
            } else if page == "notifications" {
                points_to(&app, "role:switch[消息通知]");
            }
            app.tap("id:guide-next");
        }
        app.wait_gone("id:guide-veil");
        app.wait_gone("id:guide-cursor");
        app.wait_gone("id:page-settings-update");
        app.wait_gone("id:page-settings");
        app.wait_id("id:dock-me");
        drop(app);
        let mut returning = start(os, &dir);
        returning.wait_id("id:dock-me");
        open_setting(&mut returning, "settings-voice");
        assert_eq!(returning.count("id:guide-cursor"), 0);
        assert_eq!(returning.count("id:guide-veil"), 0);
        assert_eq!(
            named(&returning, "降噪").unwrap().checked,
            Some(Checked::False)
        );
    });
}

#[test]
fn first_launch_notification_leaves_the_settings_tour() {
    both_os(|os, dir| {
        let (link, key) = server("杭州");
        let dir = dir.join("me");
        let mut app = enter(os, &dir, &link);
        open_setting(&mut app, "settings-voice");
        app.wait_id("id:guide-next");
        app.back().unwrap();
        app.wait_id("id:page-settings");
        app.wait_gone("id:page-settings-voice");
        points_to(&app, "id:settings-voice");
        app.tap("id:settings-notifications");
        app.wait_id("id:guide-next");
        press_note(&mut app, &note_id(key, support::id_of(0)));
        app.wait_id("id:message");
        to_channels(&mut app);
        app.wait_id("id:dock-me");
        assert_eq!(app.count("id:guide-veil"), 0);
        drop(app);
        let mut back = start(os, &dir);
        back.wait_id("text:大厅");
        assert_eq!(back.count("id:guide-cursor"), 0);
    });
}

#[test]
fn first_launch_can_skip_without_changing_the_invite_or_the_microphone() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let mut config = engine(os, &dir.join("me"), Device::default());
        config.environment.reduce_motion = true;
        let mut app = Headless::start_with_link(config, &link).unwrap();
        app.wait_id("id:guide-cursor");
        assert_eq!(app.count("id:launch"), 0);
        app.type_text("id:name", "小满").unwrap();
        points_to(&app, "id:name-row");
        app.submit("id:name").unwrap();
        points_to(&app, "id:mute-row");
        app.tap("role:button[保持麦克风打开]");
        points_to(&app, "id:join");
        app.tap("id:guide-skip");
        app.wait_gone("id:guide-cursor");
        assert!(shows_destination(&app, &link));
        assert_eq!(
            named(&app, "加入时闭麦").unwrap().checked,
            Some(Checked::False)
        );
        app.tap("id:join");
        app.wait_id("text:大厅");
        assert_eq!(app.count("id:guide-veil"), 0);
    });
}

#[test]
fn first_launch_keyboard_keeps_guide_buttons_clear_of_the_form_controls() {
    both_os(|os, dir| {
        let device = Device {
            language: if os == Os::Ios { "en-US" } else { "zh-Hans-CN" },
            ..Device::default()
        };
        let mut config = engine(os, &dir.join("me"), device);
        config.environment.reduce_motion = true;
        let mut app = Headless::start(config).unwrap();
        app.wait_id("id:name");
        app.type_text("id:name", "小满").unwrap();
        for (width, height, keyboard, inset, right) in [
            (667.0, 375.0, 210.0, 0.0, 0.0),
            (568.0, 320.0, 178.0, 0.0, 0.0),
            (568.0, 320.0, 184.0, 24.0, 48.0),
            (480.0, 320.0, 178.0, 0.0, 0.0),
            (480.0, 320.0, 184.0, 24.0, 48.0),
            (630.0, 360.0, 210.0, 12.0, 0.0),
            (640.0, 360.0, 210.0, 0.0, 0.0),
            (640.0, 360.0, 210.0, 24.0, 0.0),
            (812.0, 375.0, 210.0, 0.0, 44.0),
            (375.0, 667.0, 300.0, 20.0, 0.0),
        ] {
            app.set_viewport(size(px(width), px(height))).unwrap();
            app.set_environment("software keyboard", |e| {
                e.safe_area.top = px(inset);
                e.safe_area.right = px(right);
                e.keyboard_height = px(keyboard);
            })
            .unwrap();
            app.wait_id("id:guide-next");
            let skip = if os == Os::Ios {
                "Skip guide"
            } else {
                "跳过引导"
            };
            assert!(named(&app, skip).is_some());
            guide_clear(&app);
            let buttons = ["id:guide-skip", "id:guide-next", "id:hide-keyboard"];
            for (i, button) in buttons.iter().enumerate() {
                let (x, y, w, h) = place(&app, button);
                assert!(
                    x >= 0.0 && x + w <= width - right && y >= inset && y + h <= height - keyboard,
                    "{width} {button} outside keyboard viewport: {x}, {y}, {w}, {h}"
                );
                let others = buttons[i + 1..]
                    .iter()
                    .copied()
                    .chain(["id:paste", "id:name-row"]);
                for id in others {
                    let (left, top, cw, ch) = place(&app, id);
                    assert!(
                        x + w <= left || x >= left + cw || y + h <= top || y >= top + ch,
                        "{width} {button} overlaps {id}: {:?} {:?}",
                        place(&app, button),
                        place(&app, id)
                    );
                }
            }
        }
    });
}

/// A phone's size and the system's insets on it, in points.
#[derive(Clone, Copy, Debug)]
struct Phone {
    width: f32,
    height: f32,
    top: f32,
    bottom: f32,
    left: f32,
    right: f32,
    keyboard: f32,
}

impl Phone {
    const fn upright(width: f32, height: f32, top: f32, keyboard: f32) -> Self {
        Phone {
            width,
            height,
            top,
            bottom: 0.0,
            left: 0.0,
            right: 0.0,
            keyboard,
        }
    }

    fn apply(self, app: &mut Headless) {
        app.set_viewport(size(px(self.width), px(self.height)))
            .unwrap();
        app.set_environment("the phone's insets", |e| {
            e.safe_area.top = px(self.top);
            e.safe_area.bottom = px(self.bottom);
            e.safe_area.left = px(self.left);
            e.safe_area.right = px(self.right);
            e.keyboard_height = px(self.keyboard);
        })
        .unwrap();
    }
}

#[test]
fn first_launch_manual_address_keeps_guide_buttons_clear_of_the_form() {
    both_os(|os, dir| {
        let mut app = start(os, &dir.join("me"));
        app.wait_id("id:name");
        app.type_text("id:name", "小满").unwrap();
        app.type_text("id:invite", "voice.example.org").unwrap();
        app.wait_id("id:key");
        for phone in [
            Phone::upright(390.0, 844.0, 47.0, 336.0),
            Phone::upright(393.0, 852.0, 59.0, 336.0),
            Phone::upright(375.0, 812.0, 50.0, 336.0),
            Phone::upright(320.0, 568.0, 20.0, 0.0),
            Phone::upright(360.0, 640.0, 24.0, 0.0),
        ] {
            phone.apply(&mut app);
            app.type_text("id:invite", "voice.example.org").unwrap();
            app.wait_id("id:guide-skip");
            guide_clear(&app);
            app.type_text("id:key", "abc").unwrap();
            app.wait_id("id:guide-skip");
            guide_clear(&app);
        }
    });
}

#[test]
fn first_launch_tour_keeps_guide_buttons_clear_on_small_and_turned_phones() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let mut app = enter(os, &dir.join("me"), &link);
        let first = if os == Os::Ios {
            Phone::upright(390.0, 844.0, 0.0, 0.0)
        } else {
            Phone::upright(412.0, 915.0, 0.0, 0.0)
        };
        // `focus`, when given, shows above the guide's buttons.
        let check = |app: &mut Headless, focus: Option<&str>| {
            for phone in [
                Phone {
                    bottom: 24.0,
                    ..Phone::upright(360.0, 640.0, 24.0, 0.0)
                },
                Phone::upright(320.0, 568.0, 20.0, 0.0),
                Phone {
                    bottom: 21.0,
                    left: 47.0,
                    right: 47.0,
                    ..Phone::upright(844.0, 390.0, 0.0, 0.0)
                },
                Phone::upright(640.0, 360.0, 24.0, 0.0),
                Phone {
                    left: 32.0,
                    right: 48.0,
                    ..Phone::upright(915.0, 412.0, 0.0, 0.0)
                },
            ] {
                phone.apply(app);
                app.wait_id("id:guide-skip");
                guide_clear(app);
                if let Some(focus) = focus {
                    let (_, top, _, height) = place(app, focus);
                    let (_, skip, _, _) = place(app, "id:guide-skip");
                    assert!(top + height <= skip, "{os:?} {phone:?}: {focus} hidden");
                }
            }
            first.apply(app);
        };
        app.wait_id("id:guide-veil");
        check(&mut app, None);
        app.tap("id:dock-settings");
        app.wait_id("id:settings-voice");
        check(&mut app, Some("id:settings-voice"));
        app.tap("id:settings-voice");
        for page in ["voice", "notifications", "look", "language", "update"] {
            app.wait_id(&format!("id:page-settings-{page}"));
            check(&mut app, None);
            app.tap("id:guide-next");
        }
        app.wait_gone("id:guide-veil");
    });
}

#[test]
fn first_launch_keeps_edits_across_rotation_and_a_small_keyboard_viewport() {
    both_os(|os, dir| {
        let mut app = start(os, &dir.join("me"));
        app.wait_id("id:welcome-art");
        app.type_text("id:name", "小满").unwrap();
        app.type_text("id:invite", "voice.example.org").unwrap();
        app.wait_id("id:key");
        app.set_viewport(size(px(667.0), px(375.0))).unwrap();
        let (left, _, width, _) = place(&app, "id:welcome-art");
        let (form, _, _, _) = place(&app, "id:welcome-form");
        assert!(width > 0.0 && left + width <= form);
        app.set_environment("landscape keyboard", |e| e.keyboard_height = px(210.0))
            .unwrap();
        app.wait_id("id:hide-keyboard");
        let (_, top, _, height) = place(&app, "id:hello");
        let (x, y, w, h) = place(&app, "id:hide-keyboard");
        assert!(height > 0.0 && top + height <= y);
        assert!(x >= left && x + w <= form && y + h <= 165.0);
        assert_eq!(app.count("id:hide-keyboard"), 1);
        app.set_viewport(size(px(375.0), px(667.0))).unwrap();
        app.set_environment("portrait keyboard", |e| e.keyboard_height = px(300.0))
            .unwrap();
        app.wait_gone("id:welcome-art");
        assert_eq!(app.count("id:hide-keyboard"), 1);
        assert_eq!(app.screen().input_text("id:name").unwrap(), Some("小满"));
        assert_eq!(
            app.screen().input_text("id:invite").unwrap(),
            Some("voice.example.org")
        );
        app.set_environment("keyboard dismissed", |e| e.keyboard_height = px(0.0))
            .unwrap();
        app.wait_id("id:welcome-art");
        assert_eq!(app.count("id:key"), 1);
    });
}

#[test]
fn first_launch_keeps_the_invite_and_joins_muted_above_the_keyboard() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let mut app = start(os, &dir.join("me"));
        app.wait_id("id:welcome-art");
        app.tap("id:paste");
        app.wait_id("text:剪贴板中没有文字");
        app.type_text("id:invite", "voice.example.org").unwrap();
        app.wait_id("id:key");
        app.type_text("id:key", "abc").unwrap();
        app.wait_id("text:密钥无效");
        app.open_with_url(&link).unwrap();
        app.type_text("id:name", "").unwrap();
        until(&mut app, "the invite without its key", |a| {
            shows_destination(a, &link) && !a.screen().shows("密钥无效")
        });
        assert_eq!(app.count("id:key"), 0);
        app.type_text("id:invite", "").unwrap();
        assert_eq!(
            app.screen().input_text("id:invite").unwrap(),
            Some(link.as_str())
        );
        app.type_text("id:name", "林舟").unwrap();
        assert!(!named(&app, "加入").unwrap().disabled);
        app.compose("id:name", "mi\u{2006}a").unwrap();
        assert!(named(&app, "加入").unwrap().disabled);
        assert!(!app.screen().shows("名字不可用"));
        app.compose("id:name", "").unwrap();
        assert!(!named(&app, "加入").unwrap().disabled);
        app.set_environment("keyboard", |e| e.keyboard_height = px(330.0))
            .unwrap();
        app.wait_id("id:hide-keyboard");
        assert!(place(&app, "id:welcome-art").3 > 0.0);
        let (_, top, _, height) = place(&app, "id:join");
        let (_, y, _, viewport) = place(&app, "id:welcome-scroll");
        assert!(
            top + height <= y + viewport,
            "{os:?}: the keyboard covers Join"
        );
        app.tap("role:switch[加入时闭麦]");
        until(&mut app, "mute selected", |a| {
            named(a, "加入时闭麦").and_then(|n| n.checked) == Some(Checked::True)
        });
        app.tap("id:join");
        until(&mut app, "muted on entry", |a| {
            named(a, "大厅").is_some() && named(a, "林舟（你），已闭麦").is_some()
        });
        app.wait_gone("id:welcome");
    });
}

/// The first-launch form takes only a name and a link the core accepts,
/// says what is wrong, and tells screen readers when 加入 cannot go.
#[test]
fn first_launch_takes_only_what_the_core_accepts() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let mut app = start(os, &dir.join("me"));
        app.wait_id("role:button[加入]");
        assert_eq!(
            input_role(&app, "id:name"),
            Some(AccessibilityRole::Textbox),
            "{os:?}: welcome name role"
        );
        assert_eq!(
            input_role(&app, "id:invite"),
            Some(AccessibilityRole::Textbox),
            "{os:?}: welcome invite role"
        );
        let join = |a: &Headless| named(a, "加入").expect("加入");
        assert!(join(&app).disabled, "{os:?}: nothing typed");
        app.type_text("id:name", &"甲".repeat(33)).unwrap();
        app.set_clipboard(Some(link.clone()));
        app.tap("role:button[粘贴]");
        until(&mut app, "the name refused", |a| {
            a.screen().shows("名字不可用") && join(a).disabled
        });
        app.set_clipboard(Some("howl://example.net:99999/00".into()));
        app.tap("role:button[粘贴]");
        until(&mut app, "the link refused", |a| {
            a.screen().shows("邀请链接无效")
        });
        // Stricter invite parsing rejects host delimiters like '?' or '%'.
        let key_hex = "00".repeat(32);
        app.set_clipboard(Some(format!("howl://a?b:4433/{key_hex}")));
        app.tap("role:button[粘贴]");
        until(&mut app, "stricter link refused", |a| {
            a.screen().shows("邀请链接无效") && join(a).disabled
        });
        app.clear("id:name").unwrap();
        app.type_text("id:name", "林舟").unwrap();
        app.set_clipboard(Some(link.clone()));
        app.tap("role:button[粘贴]");
        until(&mut app, "the form ready", |a| !join(a).disabled);
        app.tap("role:button[加入]");
        until(&mut app, "the room", |a| named(a, "大厅").is_some());
    });
}

/// A name typed on 个人资料 is kept when the page closes without Enter.
#[test]
fn a_name_typed_in_settings_is_kept() {
    both_room(|os, mut app, _link, _dir| {
        open_profile(&mut app);
        app.wait_id("id:name");
        assert_eq!(
            input_role(&app, "id:name"),
            Some(AccessibilityRole::Textbox),
            "{os:?}: settings name role"
        );
        app.clear("id:name").unwrap();
        app.type_text("id:name", "林小舟").unwrap();
        to_channels(&mut app);
        app.wait_gone("id:name");
        open_profile(&mut app);
        until(&mut app, "the new name", |a| {
            a.screen().input_text("id:name").unwrap() == Some("林小舟")
        });
    });
}

/// What the app asked the system so far: permissions and notes.
fn asked(app: &Headless) -> Vec<NotificationCommand> {
    (app.screen().commands().iter())
        .filter_map(|(_, c)| match c {
            nsh_core::Command::Notification(
                n @ (NotificationCommand::Permission { .. } | NotificationCommand::Show { .. }),
            ) => Some(n.clone()),
            _ => None,
        })
        .collect()
}

/// The system's answer to the permission request at `index` of `asked`.
fn permit(app: &mut Headless, index: usize, answer: &str) {
    let NotificationCommand::Permission { id, .. } = asked(app)[index] else {
        panic!("{:?}", asked(app));
    };
    app.engine().control().dispatch_event(
        nsh_core::ROOT_ID,
        nsh_core::EventKind::Notification,
        nsh_core::EventPayload::Map(vec![
            (NotificationEvent::ID, PayloadValue::Number(f64::from(id))),
            (
                NotificationEvent::PERMISSION,
                PayloadValue::Str(answer.into()),
            ),
        ]),
    );
}

/// The notes on the system's screen, by id: shown, and not taken away
/// since.
fn notes_shown(app: &Headless) -> Vec<String> {
    let mut shown = Vec::new();
    for (_, command) in app.screen().commands() {
        match command {
            nsh_core::Command::Notification(NotificationCommand::Show { notification, .. }) => {
                shown.retain(|id| *id != notification.id);
                shown.push(notification.id.clone());
            }
            nsh_core::Command::Notification(NotificationCommand::Close(id)) => {
                shown.retain(|s| s != id);
            }
            _ => {}
        }
    }
    shown
}

/// The user presses the note `id`, as the platform reports it.
fn press_note(app: &mut Headless, id: &str) {
    app.engine().control().dispatch_event(
        nsh_core::ROOT_ID,
        nsh_core::EventKind::Notification,
        nsh_core::EventPayload::Map(vec![(
            NotificationEvent::PRESSED,
            PayloadValue::Str(id.into()),
        )]),
    );
}

/// The id of the note of `channel` on `server`.
fn note_id(server: howl_client::ServerKey, channel: howl_client::ChannelId) -> String {
    format!("{}/{}", howl_client::hex(&server.0), channel.0)
}

/// What the room page's title says: the channel and the link's signal.
fn room_title(app: &Headless) -> String {
    let node = app
        .screen()
        .accessibility(Some("id:room-title"))
        .ok()
        .flatten();
    node.map(|n| n.name).unwrap_or_default()
}

/// On a network that blocks UDP, the link is up but takes no voice: the
/// room page's title and 网络 say so, not a good latency, and the sheet's
/// line stays within it in both languages.
#[test]
fn a_network_that_blocks_udp_shows_that_voice_does_not_work() {
    let says = [
        (
            "zh-Hans-CN",
            "加入",
            "粘贴",
            "语音不通",
            "无法与服务器传输语音数据",
        ),
        (
            "en-US",
            "Join",
            "Paste",
            "No voice",
            "No voice data to or from the server",
        ),
    ];
    both_os(|os, dir| {
        for (language, join, paste, word, line) in says {
            let (link, _) = server("杭州");
            let device = Device {
                language,
                ..Device::default()
            };
            let mut app = boot(os, &dir.join(language), device);
            welcome_by(&mut app, &without_udp(&link), join, paste);
            app.tap("role:button[大厅]");
            until(&mut app, "the title", |a| room_title(a).ends_with(word));
            app.tap("id:room-title");
            until(&mut app, "the sheet's line", |a| {
                a.count("id:net-problem") == 1 && a.screen().shows(line)
            });
            let now = app.screen().accessibility(Some("id:net-now")).unwrap();
            let now = now.expect("the latency").name;
            assert!(now.starts_with(word), "{os:?}: {now}");
            let sheet = place(&app, "id:page-network");
            let (x, y, w, h) = place(&app, "id:net-problem");
            assert!(
                x >= sheet.0 && x + w <= sheet.0 + sheet.2 && y + h <= sheet.1 + sheet.3,
                "{os:?} {language}: {:?} in {sheet:?}",
                (x, y, w, h)
            );
        }
    });
}

/// The color each canvas fills with, by its view, from the drawings the
/// app mounts after this call.
type Fills = Arc<Mutex<std::collections::HashMap<nsh_core::NodeId, u32>>>;

fn watch_fills(app: &mut Headless) -> Fills {
    use nsh_core::canvas::{CanvasOp, Paint};
    let fills = Fills::default();
    let seen = fills.clone();
    app.observe(move |_, batch| {
        for item in &batch.items {
            let nsh_core::MountItem::Canvas { id, drawing } = item else {
                continue;
            };
            let fill = drawing.ops.iter().find_map(|op| match op {
                CanvasOp::FillStyle(Paint::Color(c)) => Some(c.0),
                _ => None,
            });
            if let Some(fill) = fill {
                seen.lock().unwrap().insert(*id, fill);
            }
        }
    });
    fills
}

/// The color of the one canvas in the view `selector` names.
fn fill_in(app: &Headless, fills: &Fills, selector: &str) -> u32 {
    let within = app.screen().id(selector).unwrap();
    let nodes = app.screen().layout_nodes();
    let inside = |mut id| loop {
        if id == within {
            return true;
        }
        match nodes.iter().find(|n| n.id == id) {
            Some(n) if n.parent != id => id = n.parent,
            _ => return false,
        }
    };
    let drawn: Vec<_> = (nodes.iter())
        .filter(|n| n.kind == nsh_core::ViewKind::Canvas && inside(n.id))
        .collect();
    let [canvas] = drawn[..] else {
        panic!("{} canvases in {selector}", drawn.len());
    };
    fills.lock().unwrap()[&canvas.id]
}

/// The signal's color says how the link is, in the room page's title as on
/// the dock: the accent while it is good, the warning where no voice gets
/// through.
#[test]
fn the_signal_s_color_says_how_the_link_is() {
    both_os(|os, dir| {
        let p = howl_ui::theme::Theme::Light.palette();
        let (link, _) = server("杭州");
        for (name, link, says, ink) in [
            ("good", link.clone(), " ms", p.accent_text),
            ("blocked", without_udp(&link), "语音不通", p.warning),
        ] {
            let mut app = start(os, &dir.join(name));
            let fills = watch_fills(&mut app);
            welcome(&mut app, &link);
            app.tap("role:button[大厅]");
            until(&mut app, "the title", |a| room_title(a).ends_with(says));
            let title = fill_in(&app, &fills, "id:room-title");
            assert_eq!(title, ink.to_packed().0, "{os:?}: the title, {name}");
            app.back().unwrap();
            until(&mut app, "the dock", |a| a.count("id:dock-place") == 1);
            let dock = fill_in(&app, &fills, "id:dock-line");
            assert_eq!(dock, ink.to_packed().0, "{os:?}: the dock, {name}");
        }
    });
}

/// Whether this user, 林舟, is in `channel`: its row on the channel list
/// is theirs, or its page shows with their card.
fn in_channel(app: &Headless, channel: &str) -> bool {
    let all = nodes(app);
    let row = all
        .iter()
        .any(|n| n.role == Some(AccessibilityRole::Button) && n.name == channel && n.selected);
    let page = room_title(app).starts_with(&format!("{channel}，"))
        && all.iter().any(|n| n.name.starts_with("林舟（你）"));
    row || page
}

/// A new message from someone else shows a system notification while its
/// chat is not on screen in front, once the system lets it: the first one
/// asks. A note goes once its chat is seen, and its press opens its own
/// channel's chat from any sheet. Settings say when the system refuses.
#[test]
fn a_message_in_the_back_shows_a_note_that_opens_its_chat() {
    both_os(|os, dir| {
        let (link, key) = server("杭州");
        let peer = Peer::join(&dir.join("lan"), &link, "阿岚", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        app.set_environment("a platform that shows notifications", |e| {
            e.notifications = true;
        })
        .unwrap();
        until(&mut app, "阿岚", |a| named(a, "阿岚").is_some());

        // In front, with its chat open: nothing asks, nothing shows.
        open_chat(&mut app);
        app.wait_id("id:message");
        peer.say("早");
        until(&mut app, "the message", |a| a.screen().shows("早"));
        app.back().unwrap();
        app.wait_gone("id:message");
        assert_eq!(asked(&app), [], "{os:?}");

        app.set_environment("the app in the back", |e| {
            e.lifecycle = Lifecycle::Background;
        })
        .unwrap();
        peer.say("在吗");
        until(&mut app, "the first note asks", |a| asked(a).len() == 1);
        permit(&mut app, 0, "granted");
        until(&mut app, "the note", |a| asked(a).len() == 2);
        let NotificationCommand::Show { notification, .. } = asked(&app)[1].clone() else {
            panic!("{os:?}: {:?}", asked(&app));
        };
        assert_eq!(
            (notification.title.as_str(), notification.body.as_str()),
            ("大厅 / 杭州", "阿岚：在吗"),
            "{os:?}"
        );
        assert_eq!(notification.id, note_id(key, support::id_of(0)), "{os:?}");

        // In front, with settings over home, a message notifies; settings
        // check without asking.
        app.set_environment("the app in front", |e| {
            e.lifecycle = Lifecycle::Active;
        })
        .unwrap();
        open_setting(&mut app, "settings-notifications");
        until(&mut app, "the check", |a| asked(a).len() == 3);
        assert!(
            matches!(
                asked(&app)[2],
                NotificationCommand::Permission { ask: false, .. }
            ),
            "{os:?}"
        );
        permit(&mut app, 2, "granted");
        peer.say("还在");
        until(&mut app, "the note asks", |a| asked(a).len() == 4);
        permit(&mut app, 3, "granted");
        until(&mut app, "the note over settings", |a| {
            matches!(
                asked(a).get(4),
                Some(NotificationCommand::Show { notification, .. })
                    if notification.body == "阿岚：还在"
            )
        });

        // A refusal shows while the switch is on.
        let refusal = |a: &Headless| a.screen().shows("请在系统设置中允许通知");
        app.tap("role:switch[消息通知]");
        app.tap("role:switch[消息通知]");
        until(&mut app, "turning on asks", |a| {
            matches!(
                asked(a).get(5),
                Some(NotificationCommand::Permission { ask: true, .. })
            )
        });
        permit(&mut app, 5, "denied");
        until(&mut app, "the refusal", refusal);
        app.tap("role:switch[消息通知]");
        until(&mut app, "no refusal while off", |a| !refusal(a));
        app.tap("role:switch[消息通知]");
        until(&mut app, "on again", refusal);

        // Pressed in another channel, the note closes the settings and
        // opens its own channel's chat, which takes the note away.
        pick_server(&mut app, "杭州");
        app.tap("role:button[游戏开黑]");
        until(&mut app, "in 游戏开黑", |a| in_channel(a, "游戏开黑"));
        open_profile(&mut app);
        app.wait_id("id:name");
        let note = [notification.id.clone()];
        assert_eq!(notes_shown(&app), note, "{os:?}: not seen yet");
        press_note(&mut app, &notification.id);
        until(&mut app, "the chat of 大厅", |a| {
            a.screen().layout("id:message").unwrap().is_some()
                && a.screen().shows("在吗")
                && a.count("id:name") == 0
        });
        until(&mut app, "the note gone", |a| notes_shown(a).is_empty());
        app.back().unwrap();
        until(&mut app, "in 大厅", |a| in_channel(a, "大厅"));
    });
}

/// A note of the chat read with 查看消息, pressed from the back, opens
/// that chat again, and not the one of this user's own channel: what they
/// write next goes there. Their voice stays where it is.
#[test]
fn a_note_of_the_chat_read_opens_that_chat_again() {
    both_os(|os, dir| {
        let (link, key) = server("杭州");
        let peer = Peer::join(&dir.join("lan"), &link, "阿岚", 1, false);
        let mut app = enter(os, &dir.join("me"), &link);
        app.set_environment("a platform that shows notifications", |e| {
            e.notifications = true;
        })
        .unwrap();
        to_channels(&mut app);
        let games = channel_key(&app, "游戏开黑");
        choose_held(&mut app, &games, "view-messages");
        let reads = |a: &Headless| named(a, "聊天，游戏开黑").is_some();
        until(&mut app, "游戏开黑's chat", reads);

        app.set_environment("the app in the back", |e| {
            e.lifecycle = Lifecycle::Background;
        })
        .unwrap();
        peer.say("在吗");
        until(&mut app, "the first note asks", |a| asked(a).len() == 1);
        permit(&mut app, 0, "granted");
        until(&mut app, "the note", |a| asked(a).len() == 2);
        press_note(&mut app, &note_id(key, support::id_of(1)));
        app.set_environment("the app in front", |e| {
            e.lifecycle = Lifecycle::Active;
        })
        .unwrap();
        app.wait_id("id:page-chat");
        app.type_text("id:message", "来了").unwrap();
        app.submit("id:message").unwrap();
        until(&mut app, "the answer in 游戏开黑", |a| {
            let said = |text: &str| nodes(a).iter().any(|n| n.name.ends_with(text));
            reads(a) && said("：在吗") && said("：来了")
        });
        app.back().unwrap();
        until(&mut app, "in 大厅 still", |a| in_channel(a, "大厅"));
    });
}

/// A message in another channel marks it unread and shows no note, also
/// when this user goes there later; one said once they are there does.
#[test]
fn an_old_message_shows_no_note_as_its_channel_is_entered() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let peer = Peer::join(&dir.join("lan"), &link, "阿岚", 1, false);
        let mut app = enter(os, &dir.join("me"), &link);
        app.set_environment("a platform that shows notifications", |e| {
            e.notifications = true;
        })
        .unwrap();
        peer.say("之前");
        until(&mut app, "游戏开黑 unread", |a| {
            named(a, "游戏开黑，有新消息").is_some()
        });
        app.tap("role:button[游戏开黑，有新消息]");
        until(&mut app, "in 游戏开黑", |a| in_channel(a, "游戏开黑"));
        assert_eq!(asked(&app), [], "{os:?}: 之前 is no news");
        peer.say("现在");
        until(&mut app, "the first note asks", |a| asked(a).len() == 1);
        permit(&mut app, 0, "granted");
        until(&mut app, "the note", |a| asked(a).len() == 2);
        let NotificationCommand::Show { notification, .. } = &asked(&app)[1] else {
            panic!("{os:?}: {:?}", asked(&app));
        };
        assert_eq!(notification.body, "阿岚：现在", "{os:?}");
    });
}

/// Fullscreen with chat closed permits notifications in the foreground.
/// Opening the notification must keep the watch alive in its tile.
#[test]
fn a_note_pressed_while_watching_opens_its_chat_and_the_watch_goes_on() {
    both_os(|os, dir| {
        let (link, key) = server("杭州");
        let peer = Peer::sharing(&dir.join("xu"), &link, "老许", 0);
        let video = FakeVideo::phone();
        let mut app = launch(os, &dir.join("me"), Some(video.clone()));
        welcome(&mut app, &link);
        app.set_environment("a platform that shows notifications", |e| {
            e.notifications = true;
        })
        .unwrap();
        until(&mut app, "the badge", |a| {
            named(a, "观看老许的窗口").is_some()
        });
        watch_from_list(&mut app, "观看老许的窗口");
        // In fullscreen with its chat closed, the chat is out of sight.
        app.wait_id("id:page-watch");
        watch_key(&mut app, "全屏");
        until(&mut app, "no chat", |a| a.count("id:messages") == 0);

        peer.say("看这里");
        until(&mut app, "the note asks", |a| asked(a).len() == 1);
        permit(&mut app, 0, "granted");
        until(&mut app, "the note", |a| asked(a).len() == 2);
        let NotificationCommand::Show { notification, .. } = asked(&app)[1].clone() else {
            panic!("{os:?}: {:?}", asked(&app));
        };
        assert_eq!(notification.id, note_id(key, support::id_of(0)), "{os:?}");
        until(&mut app, "the sharer counts this user", |_| {
            peer.watchers() == 1
        });
        press_note(&mut app, &notification.id);
        until(&mut app, "the chat in front", |a| {
            a.count("id:page-watch") == 0
                && a.count("id:page-chat") == 1
                && a.screen().layout("id:message").unwrap().is_some()
                && a.screen().shows("看这里")
        });
        until(&mut app, "the note gone", |a| notes_shown(a).is_empty());
        let decoded = video.decoded();
        until(&mut app, "the watch goes on", |_| video.decoded() > decoded);
        assert_eq!(peer.watchers(), 1, "{os:?}");
        app.back().unwrap();
        until(&mut app, "the share in its tile", |a| {
            a.count("id:share-view") == 1
        });

        app.tap("id:stop-watching");
        until(&mut app, "the watch ended", |a| {
            a.count("id:share-view") == 0 && peer.watchers() == 0
        });
    });
}

/// How wide a phone draws `text`: a Chinese character as wide as its font
/// is tall, another about 0.6 of that. The headless engine gives every
/// character 0.55, so Chinese a phone cuts would fit there.
fn drawn_width(text: &nsh_core::AttributedText) -> f32 {
    let font = (text.spans.iter()).fold(0.0_f32, |f, s| f.max(s.style.font_size.0));
    let wide = |c: char| matches!(c, '\u{2E80}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{FF00}'..='\u{FFEF}');
    let ems: f32 = text
        .text
        .chars()
        .map(|c| if wide(c) { 1.0 } else { 0.6 })
        .sum();
    ems * font
}

/// Whether every text in the view `id` shows whole: the view is as wide
/// as a phone draws each, so no line ends in an ellipsis.
fn shows_whole(app: &Headless, id: &str) -> bool {
    let nodes = app.screen().layout_nodes();
    let Some(top) = nodes.iter().find(|n| n.test_id.as_deref() == Some(id)) else {
        return false;
    };
    let parent: std::collections::HashMap<_, _> = nodes.iter().map(|n| (n.id, n.parent)).collect();
    let inside = |mut at| loop {
        if at == top.id {
            return true;
        }
        match parent.get(&at) {
            Some(&p) if p != at => at = p,
            _ => return false,
        }
    };
    let texts: Vec<_> = (nodes.iter())
        .filter(|n| inside(n.id))
        .filter_map(|n| n.text.as_ref())
        .collect();
    let room = top.bounds.size.width.0;
    !texts.is_empty() && texts.iter().all(|t| drawn_width(&t.text) <= room)
}

/// 我 holds what is this user's own and 设置 the app's settings; no row is
/// on both.
#[test]
fn me_and_settings_hold_each_row_once() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let mut app = enter(os, &dir.join("me"), &link);
        let mine = ["id:avatar", "id:status", "id:status-text", "id:me-identity"];
        let settings = [
            "id:settings-voice",
            "id:settings-notifications",
            "id:settings-look",
            "id:settings-language",
            "id:settings-update",
        ];
        for (page, here, elsewhere) in [
            ("id:page-me", &mine[..], &settings[..]),
            ("id:page-settings", &settings[..], &mine[..]),
        ] {
            match page {
                "id:page-me" => open_me(&mut app),
                _ => open_settings(&mut app),
            }
            let tops: Vec<_> = here.iter().map(|id| place(&app, id).1).collect();
            assert!(tops.is_sorted(), "{os:?} {page}: {tops:?}");
            for id in here {
                let height = place(&app, id).3;
                assert!(height >= 44.0, "{os:?} {id}: {height} high");
            }
            for id in elsewhere {
                assert_eq!(app.count(id), 0, "{os:?} {page}: {id}");
            }
        }
    });
}

/// On iOS too, 我 scrolls its last row clear of the home indicator: no
/// dock stands over it.
#[test]
fn ios_me_scrolls_its_last_row_clear_of_the_home_indicator() {
    let Some(_one) = own_app() else { return };
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let device = Device {
        bottom_bar: 34.0,
        ..Device::default()
    };
    let mut app = boot(Os::Ios, &dirs.path().join("me"), device);
    welcome(&mut app, &link);
    open_me(&mut app);
    // A page that fits cannot scroll; one that does not ends here.
    let _ = app.scroll("id:page-me", px(4000.0));
    app.settle();
    assert_eq!(app.count("id:dock"), 0, "no dock on 我");
    let (_, page_top, _, page_height) = place(&app, "id:page-me");
    let indicator = page_top + page_height - 34.0;
    let (_, top, _, height) = place(&app, "id:me-identity");
    assert!(
        top + height <= indicator + 0.5,
        "个人资料 ends at {}, under the home indicator from {indicator}",
        top + height
    );
}

/// The dock's voice line shows its whole text, and so does the line on
/// this user's own share that names who watches it. A long name would
/// shorten; the verb never does.
#[test]
fn the_voice_line_and_the_watchers_show_whole() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        // A peer that shares has video, so it can watch once it stops.
        let mac = Peer::sharing(&dir.join("mac"), &link, "mac", 0);
        mac.client.act(Action::StopShare(mac.server));
        let mut app = launch(os, &dir.join("me"), Some(FakeVideo::phone()));
        welcome(&mut app, &link);
        until(&mut app, "the voice line", |a| {
            a.count("id:dock-place") == 1
        });
        assert!(shows_whole(&app, "dock-place"), "{os:?}: 大厅 · 杭州");
        open_my_channel(&mut app);
        choose(&mut app, "id:share", "screen");
        until(&mut app, "the screen shared", |a| {
            sharing(a) == Some(Checked::True)
        });
        until(&mut app, "mac sees the share", |_| {
            mac.sees_sharing("林舟").is_some()
        });
        let mine = mac.sees_sharing("林舟").unwrap().id;
        mac.client.act(Action::Watch {
            server: mac.server,
            share: Some(mine),
        });
        until(&mut app, "mac watches", |a| {
            named(a, "mac 正在观看").is_some()
        });
        assert!(shows_whole(&app, "watchers"), "{os:?}: mac 正在观看");
        choose(&mut app, "id:share", "stop");
        until(&mut app, "the share stopped", |a| {
            sharing(a) == Some(Checked::False)
        });
    });
}

/// A note pressed for a server that still reconnects opens nothing once
/// the user went back to a watch on another server: when the note's
/// server is online again, the watch keeps its page and the microphone
/// stays where it is.
#[test]
fn a_note_for_a_reconnecting_server_opens_nothing_once_the_user_went_back() {
    both_os(|os, dir| {
        let (hangzhou, _) = server("杭州");
        let (weekend, weekend_key) = server("周末车队");
        let pipe = Pipe::to(&weekend);
        let xu = Peer::sharing(&dir.join("xu"), &hangzhou, "老许", 0);
        let zhou = Peer::join(&dir.join("zhou"), &weekend, "小周", 0, false);
        let video = FakeVideo::phone();
        let mut app = launch(os, &dir.join("me"), Some(video.clone()));
        welcome(&mut app, &hangzhou);
        app.set_environment("a platform that shows notifications", |e| {
            e.notifications = true;
        })
        .unwrap();
        add_server(&mut app, &pipe.link);
        until(&mut app, "in 周末车队", |_| zhou.sees_name("林舟"));
        take_call(&mut app, "杭州");
        until(&mut app, "the badge, with the microphone in 杭州", |a| {
            named(a, "观看老许的窗口").is_some() && xu.sees_muted("林舟") == Some(false)
        });
        // The watch opens its room, which takes the call.
        watch_from_list(&mut app, "观看老许的窗口");
        until(&mut app, "the share, with the microphone in 杭州", |a| {
            a.count("id:share-view") == 1 && xu.sees_muted("林舟") == Some(false)
        });

        zhou.say("开车了");
        until(&mut app, "the note asks", |a| asked(a).len() == 1);
        permit(&mut app, 0, "granted");
        until(&mut app, "the note", |a| asked(a).len() == 2);
        let NotificationCommand::Show { notification, .. } = asked(&app)[1].clone() else {
            panic!("{os:?}: {:?}", asked(&app));
        };
        assert_eq!(
            notification.id,
            note_id(weekend_key, support::id_of(0)),
            "{os:?}"
        );

        pipe.cut(true);
        until(&mut app, "周末车队 lost", |_| !zhou.sees_name("林舟"));
        press_note(&mut app, &notification.id);
        until(&mut app, "周末车队 reconnects in view", |a| {
            a.screen().shows("正在重连")
        });
        // Back to the watch through the floating window, whose call is 杭州's.
        app.tap("id:float");
        until(&mut app, "the share again", |a| {
            a.count("id:share-view") == 1
        });

        pipe.resume();
        until(&mut app, "周末车队 online again", |_| {
            zhou.sees_name("林舟")
        });
        app.tick(300);
        assert_eq!(
            app.count("id:share-view"),
            1,
            "{os:?}: the watch keeps its page"
        );
        assert_eq!(
            xu.sees_muted("林舟"),
            Some(false),
            "{os:?}: the microphone stays in 杭州"
        );
    });
}

/// A note pressed as the app starts waits for its server, still on its
/// way, and then opens its chat.
#[test]
fn a_note_that_starts_the_app_opens_its_chat_once_its_server_is_online() {
    both_os(|os, dir| {
        let (link, key) = server("杭州");
        let pipe = Pipe::to(&link);
        let invite = howl_ui::invite::Invite::parse(&pipe.link).unwrap();
        let dir = dir.join("me");
        {
            let (tx, rx) = std::sync::mpsc::channel();
            let seed = Client::start(&dir, Box::new(()), Arc::new(()), move |blocks| {
                for b in &blocks {
                    if let howl_client::Update::Servers(all) = b
                        && all.iter().any(|s| s.status == howl_client::Status::Online)
                    {
                        let _ = tx.send(());
                    }
                }
            })
            .unwrap();
            seed.act(Action::SetName("林舟".into()));
            seed.act(Action::AddServer {
                key,
                addr: invite.addr,
                invite: Some(support::invite(key)),
                channel: None,
            });
            seed.act(Action::Connect(key));
            rx.recv_timeout(WAIT).unwrap();
        }
        pipe.cut(true);
        let mut app = start(os, &dir);
        until(&mut app, "杭州 on its way", |a| {
            a.screen().shows("杭州") && named(a, "阿岚").is_none()
        });
        press_note(&mut app, &note_id(key, support::id_of(0)));
        app.tick(300);
        assert!(
            app.screen().layout("id:message").unwrap().is_none(),
            "{os:?}: a chat before its server is online"
        );
        pipe.resume();
        until(&mut app, "the chat once online", |a| {
            a.screen().layout("id:message").unwrap().is_some()
        });
    });
}

/// On Android, a note in the back may find the system unable to ask the
/// user. Nothing shows then, and the app asks as it comes to the front,
/// and then shows the note.
#[test]
fn a_request_android_could_not_ask_in_the_back_is_asked_in_front() {
    let Some(_one) = own_app() else { return };
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("lan"), &link, "阿岚", 0, false);
    let mut app = enter(Os::Android, &dirs.path().join("me"), &link);
    app.set_environment("a platform that shows notifications", |e| {
        e.notifications = true;
    })
    .unwrap();
    until(&mut app, "阿岚", |a| named(a, "阿岚").is_some());
    app.set_environment("the app in the back", |e| {
        e.lifecycle = Lifecycle::Background;
    })
    .unwrap();
    peer.say("在吗");
    until(&mut app, "the note asks", |a| asked(a).len() == 1);
    permit(&mut app, 0, "default");
    app.tick(300);
    assert_eq!(asked(&app).len(), 1, "nothing shows, nothing asks again");
    app.set_environment("the app in front", |e| {
        e.lifecycle = Lifecycle::Active;
    })
    .unwrap();
    until(&mut app, "asks in front", |a| asked(a).len() == 2);
    assert!(matches!(
        asked(&app)[1],
        NotificationCommand::Permission { ask: true, .. }
    ));
    permit(&mut app, 1, "granted");
    until(&mut app, "the note", |a| {
        matches!(
            asked(a).get(2),
            Some(NotificationCommand::Show { notification, .. })
                if notification.body == "阿岚：在吗"
        )
    });
}

/// Android shows the call's notification, with its keys, only with the
/// permission to notify, so the first call asks for it. Once the user
/// answered, the next call asks no more. iOS asks nothing for a call.
#[test]
fn the_first_call_on_android_asks_to_notify() {
    both_os(|os, dir| {
        for answer in ["denied", "granted"] {
            let (link, _) = server("杭州");
            let mut app = start(os, &dir.join(answer));
            app.set_environment("a platform that shows notifications", |e| {
                e.notifications = true;
            })
            .unwrap();
            welcome(&mut app, &link);
            open_my_channel(&mut app);
            if os == Os::Ios {
                app.tick(300);
                assert_eq!(asked(&app), [], "a call on iOS");
                break;
            }
            until(&mut app, "the call asks", |a| asked(a).len() == 1);
            assert!(
                matches!(
                    asked(&app)[0],
                    NotificationCommand::Permission { ask: true, .. }
                ),
                "{answer}: {:?}",
                asked(&app)
            );
            permit(&mut app, 0, answer);
            howl_client::press_call_control(CallControl::Leave);
            until(&mut app, "out of voice", |a| a.count("id:join-voice") == 1);
            app.tap("id:join-voice");
            until(&mut app, "back in voice", |a| a.count("id:join-voice") == 0);
            app.tick(300);
            assert_eq!(asked(&app).len(), 1, "{answer}: the next call");
        }
    });
}

/// A launch back on a server whose voice this user left asks nothing on
/// Android; the next call asks once. A launch back in a call asks once
/// its room shows.
#[test]
fn a_launch_asks_to_notify_only_back_in_a_call() {
    let Some(_one) = own_app() else { return };
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let dir = dirs.path().join("me");
    // Notes from the first frame: the server reconnects at once.
    let relaunch = || {
        let mut config = engine(Os::Android, &dir, Device::default());
        config.environment.notifications = true;
        Headless::start(config).unwrap()
    };
    let mut app = enter(Os::Android, &dir, &link);
    open_my_channel(&mut app);
    howl_client::press_call_control(CallControl::Leave);
    until(&mut app, "out of voice", |a| a.count("id:join-voice") == 1);
    drop(app);

    let mut app = relaunch();
    until(&mut app, "the room, out of voice", |a| {
        a.count("id:not-in-voice") == 1
    });
    app.tick(300);
    assert_eq!(asked(&app), [], "a launch out of voice");
    // Out of voice, no channel is this user's: opening one joins its voice.
    app.tap("role:button[大厅]");
    until(&mut app, "the call asks", |a| !asked(a).is_empty());
    app.tick(300);
    let once = |a: &Headless| {
        matches!(
            asked(a)[..],
            [NotificationCommand::Permission { ask: true, .. }]
        )
    };
    assert!(once(&app), "the call: {:?}", asked(&app));
    drop(app);

    let mut app = relaunch();
    until(&mut app, "the call back asks", |a| !asked(a).is_empty());
    assert!(
        app.count("id:not-in-voice") == 0 && named(&app, "大厅").is_some(),
        "asked before the room"
    );
    app.tick(300);
    assert!(once(&app), "the call back: {:?}", asked(&app));
}

/// A member's one mark follows each change of their state: mic off, sound
/// off, both back, then mic off again.
#[test]
fn a_mark_follows_each_change() {
    both_room(|_os, mut app, _link, _dir| {
        open_my_channel(&mut app);
        let marks = |a: &Headless| (a.count("id:mic-off"), a.count("id:headphones-off"));
        app.tap("role:button[闭麦]");
        until(&mut app, "mic off", |a| marks(a) == (1, 0));
        app.tap("role:button[关闭声音]");
        until(&mut app, "sound off", |a| marks(a) == (0, 1));
        // A tap on the mic while the sound is off brings back both, as on
        // the desktop; 打开声音 brings back the sound alone.
        app.tap("role:button[取消闭麦]");
        until(&mut app, "both back by tap", |a| {
            marks(a) == (0, 0) && named(a, "闭麦").is_some()
        });
        app.tap("role:button[闭麦]");
        until(&mut app, "mic off again", |a| marks(a) == (1, 0));
        app.tap("role:button[关闭声音]");
        until(&mut app, "sound off again", |a| marks(a) == (0, 1));
        app.tap("role:button[打开声音]");
        until(&mut app, "mic off kept", |a| marks(a) == (1, 0));
    });
}

/// A tap back to the channel this user is leaving counts, even before the
/// server confirmed the first move.
#[test]
fn the_last_channel_tap_wins() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let link = slow(&link, Duration::ZERO, Duration::from_millis(250));
        let mut app = enter(os, &dir.join("me"), &link);
        let selected = in_channel;
        until(&mut app, "in 大厅", |a| selected(a, "大厅"));
        app.tap("role:button[游戏开黑]");
        to_channels(&mut app);
        app.tap("role:button[大厅]");
        // Both echoes come late and may land in one block, so 游戏开黑 may
        // never show; within the window it shows if the second tap was lost.
        let window = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < window && !selected(&app, "游戏开黑") {
            app.tick(20);
        }
        until(&mut app, "back in 大厅", |a| selected(a, "大厅"));
    });
}

/// On a slow uplink, a tap on 游戏开黑 and then on 自习室 opens 自习室: the
/// move to 游戏开黑, which lands a second before the other, never shows
/// its chat or its field.
#[test]
fn a_move_that_lands_before_a_later_tap_never_shows_its_chat() {
    let Some(_one) = own_app() else { return };
    let (fast, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let gamer = Peer::join(&dirs.path().join("lan"), &fast, "阿岚", 1, false);
    gamer.say("只在游戏开黑");
    let link = slow(&fast, Duration::from_secs(1), Duration::ZERO);
    let mut app = enter(Os::Android, &dirs.path().join("me"), &link);
    app.tap("role:button[游戏开黑]");
    to_channels(&mut app);
    app.tap("role:button[自习室]");
    let wrong = |a: &Headless| {
        room_title(a).starts_with("游戏开黑，")
            || nodes(a).iter().any(|n| n.name.contains("只在游戏开黑"))
    };
    // Both moves land within the window, a second apart.
    let window = std::time::Instant::now() + Duration::from_secs(4);
    while std::time::Instant::now() < window {
        assert!(!wrong(&app), "游戏开黑's chat showed");
        app.tick(20);
    }
    assert!(gamer.sees_in("林舟") == Some(support::id_of(2)) && in_channel(&app, "自习室"));
    assert!(room_title(&app).starts_with("自习室，"), "自习室's page");
}

/// A link to the server of `link` whose requests reach the server `up`
/// late and whose replies reach the client `down` late, as over a slow
/// network: a TCP relay on a free local port.
fn slow(link: &str, up: Duration, down: Duration) -> String {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    let mut invite = howl_ui::invite::Invite::parse(link).unwrap();
    let target = invite.addr.clone();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    invite.addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let client = client.unwrap();
            let server = TcpStream::connect(&target).unwrap();
            // Each read goes on `delay` after it came, as over a long wire.
            let pump = |mut from: TcpStream, mut to: TcpStream, delay: Duration| {
                let (tx, rx) = std::sync::mpsc::channel::<(std::time::Instant, Vec<u8>)>();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    while let Ok(n @ 1..) = from.read(&mut buf) {
                        let due = std::time::Instant::now() + delay;
                        if tx.send((due, buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                });
                std::thread::spawn(move || {
                    for (due, bytes) in rx {
                        std::thread::sleep(
                            due.saturating_duration_since(std::time::Instant::now()),
                        );
                        if to.write_all(&bytes).is_err() {
                            break;
                        }
                    }
                });
            };
            pump(client.try_clone().unwrap(), server.try_clone().unwrap(), up);
            pump(server, client, down);
        }
    });
    invite.link()
}

/// Red is for 离开, mic off and sound off: the mic key shows mic off on the
/// solid red, and 离开 sits on the soft red; a server's mark takes a color
/// of the avatars' palette.
#[test]
fn colors_follow_their_tokens() {
    let Some(_one) = own_app() else { return };
    let light = howl_ui::theme::Theme::Light.palette();
    for os in [Os::Ios, Os::Android] {
        let (link, _) = server("杭州");
        let dirs = tempfile::tempdir().unwrap();
        let mut app = enter(os, &dirs.path().join("me"), &link);
        let bg = |a: &Headless, id: &str| {
            a.screen()
                .view_style(id)
                .unwrap()
                .and_then(|s| s.background_color)
        };
        open_my_channel(&mut app);
        app.tap("role:button[闭麦]");
        until(&mut app, "mic off", |a| named(a, "取消闭麦").is_some());
        assert_eq!(
            bg(&app, "id:mic >> id:fill"),
            Some(rgba(light.danger)),
            "{os:?}"
        );
        assert_eq!(
            bg(&app, "id:leave >> id:fill"),
            Some(rgba(light.danger_soft)),
            "{os:?}"
        );
        to_servers(&mut app);
        let mark = bg(&app, "id:server-mark");
        assert!(
            (0..10)
                .filter_map(howl_client::Color::new)
                .any(|c| mark == Some(rgba(light.avatar(c)))),
            "{os:?}: a server's mark takes a color of the avatars' palette"
        );
    }
}

/// What a screen reader hears: each person of the tree once with their
/// state and （你） on this user, the server's mark once with this user's
/// channel, and a sheet's title once.
#[test]
fn screen_readers_hear_each_thing_once() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let _talker = Peer::join(&dir.join("lan"), &link, "阿岚", 0, true);
        let _xu = Peer::join(&dir.join("xu"), &link, "老许", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        until(&mut app, "this user and the speaker", |a| {
            named(a, "林舟（你）").is_some() && named(a, "阿岚，正在说话").is_some()
        });
        // What says `of` alone, or `of` and more on it.
        let heard = |a: &Headless, of: &str| -> Vec<String> {
            let names = nodes(a).into_iter().map(|n| n.name);
            let on_it = |n: &String| n == of || n.starts_with(&format!("{of}，"));
            names.filter(on_it).collect()
        };
        for person in ["林舟（你）", "阿岚，正在说话", "老许"] {
            let of = person.split('，').next().unwrap();
            assert_eq!(heard(&app, of), [person], "{os:?}");
        }
        assert!(
            !nodes(&app)
                .iter()
                .any(|n| n.role == Some(AccessibilityRole::Image) && n.name.starts_with("延迟")),
            "{os:?}: the signal is part of its control's label"
        );
        to_servers(&mut app);
        let mark = "杭州，你在大厅";
        until(&mut app, "the server's mark with its channel", |a| {
            heard(a, mark) == [mark]
        });
        pick_server(&mut app, "杭州");
        app.tap("role:button[老许]");
        until(&mut app, "the volume's title, once", |a| {
            a.count("role:header[老许]") == 1
        });
        app.back().unwrap();
        app.wait_gone("role:header[老许]");
    });
}

/// The ring of who speaks stands off their face, and the ring of a status
/// dot has the color under it: of the dock's bar, and of 我's page.
#[test]
fn an_avatar_s_rings_follow_the_shared_table_and_the_ground() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let _lan = Peer::join(&dir.join("lan"), &link, "阿岚", 0, true);
        let mut app = enter(os, &dir.join("me"), &link);
        let row = "role:button[阿岚，正在说话]";
        until(&mut app, "阿岚 speaks", |a| a.count(row) == 1);
        let size = howl_ui::theme::PHONE.avatar_tree;
        let (gap, line) = howl_ui::theme::ring(size);
        let ring = format!("{row} >> id:speaking-ring");
        let (_, _, width, _) = place(&app, &ring);
        assert_eq!(width, size + 2.0 * (gap + line), "{os:?}");

        open_me(&mut app);
        app.tap("role:radio[请勿打扰，不显示消息通知]");
        let ring_of = |a: &Headless, dot: &str| {
            let style = a.screen().view_style(dot).unwrap().unwrap();
            style.border_colors[0]
        };
        let light = howl_ui::theme::Theme::Light.palette();
        let me = "id:page-me >> id:status-dot";
        until(&mut app, "the dot on 我", |a| a.count(me) == 1);
        assert_eq!(ring_of(&app, me), rgba(light.surface_stage), "{os:?}");
        to_channels(&mut app);
        let dock = "id:dock >> id:status-dot";
        until(&mut app, "the dot on the dock", |a| a.count(dock) == 1);
        let bar = match os {
            Os::Ios => light.surface_rail,
            _ => light.surface_tonal,
        };
        assert_eq!(ring_of(&app, dock), rgba(bar), "{os:?}");
    });
}

/// A sheet at its resting height shows its last row above the system's
/// navigation bar, not under the bar's buttons: a person's volume, and the
/// last of an admin's actions on them.
#[test]
fn a_sheet_s_last_row_stays_above_the_navigation_bar() {
    let Some(_one) = own_app() else { return };
    let (admin, members) = staffed_server(1);
    last_row_shows(
        &members[0],
        &admin,
        "老许，管理员",
        "role:switch[只对我静音]",
    );
    let (admin, members) = staffed_server(1);
    last_row_shows(&admin, &members[0], "老许", "role:button[封禁…]");
}

/// In the app of `link`, the sheet of 老许, who joined by `his` and whose
/// row reads `row`, shows its `last` row where it rests.
fn last_row_shows(link: &str, his: &str, row: &str, last: &str) {
    let bar = 48.0;
    let dirs = tempfile::tempdir().unwrap();
    let _peer = Peer::join_by_link(&dirs.path().join("xu"), his, "老许");
    let device = Device {
        bottom_bar: bar,
        ..Device::default()
    };
    let mut app = boot(Os::Android, &dirs.path().join("me"), device);
    // The sheet rests where its animated translation puts it: the model
    // follows the animations as a device draws them.
    let drawn = Arc::new(Mutex::new(nsh_core::animation::Animator::default()));
    let follow = drawn.clone();
    app.observe(move |_, batch| {
        let mut drawn = follow.lock().unwrap();
        for item in &batch.items {
            drawn.apply(item);
        }
    });
    welcome(&mut app, link);
    until(&mut app, "老许 visible", |a| named(a, row).is_some());
    app.tap(&format!("role:button[{row}]"));
    until(&mut app, "the volume sheet", |a| {
        a.screen().count(last).unwrap() == 1
    });
    app.settle();
    let mut moved = std::collections::HashMap::new();
    {
        let mut drawn = drawn.lock().unwrap();
        // Once to start what the batches began, once long after to end it.
        for now in [1e9, 2e9] {
            drawn.tick(now);
        }
        drawn.write(Some, |id, values, _| {
            moved.insert(id, values.transform.iter().flatten().sum::<f32>());
        });
    }
    let nodes = app.screen().layout_nodes();
    let row = app.screen().id(last).unwrap();
    let bounds = nodes.iter().find(|n| n.id == row).unwrap().bounds;
    let mut bottom = bounds.origin.y.0 + bounds.size.height.0;
    let mut at = row;
    while let Some(n) = nodes.iter().find(|n| n.id == at) {
        bottom += moved.get(&n.id).copied().unwrap_or(0.0);
        at = n.parent;
    }
    let screen = 915.0;
    assert!(
        bottom <= screen - bar + 0.5,
        "{last} ends at {bottom}, under the bar from {}",
        screen - bar
    );
}

/// The chat list scrolls for a new row, a message or a presence row, not
/// for the room's other changes, and its newest message stays above the
/// field while the keyboard is up.
#[test]
fn the_chat_moves_for_new_rows_not_for_the_rooms_other_changes() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let keyboard = Device {
            keyboard: 300.0,
            ..Device::default()
        };
        let mut app = boot(os, &dir.join("me"), keyboard);
        welcome(&mut app, &link);
        open_chat(&mut app);
        app.wait_id("id:message");
        app.type_text("id:message", "第一条").unwrap();
        app.submit("id:message").unwrap();
        let said = |a: &Headless| {
            nodes(a)
                .into_iter()
                .find(|n| n.name.ends_with("：第一条"))
                .map(|n| n.name)
        };
        until(&mut app, "the message", |a| said(a).is_some());
        let field = place(&app, "id:message");
        let line = place(&app, &format!("label:{}", said(&app).unwrap()));
        assert!(
            line.1 + line.3 <= field.1,
            "{os:?}: {line:?} is under the field {field:?}"
        );
        // 阿岚's coming is a presence row, which moves the chat; her
        // speech after it changes the room alone.
        let talker = Peer::join(&dir.join("lan"), &link, "阿岚", 0, true);
        until(&mut app, "阿岚 in the room", |a| {
            talker.id_of("林舟").is_some()
                && nodes(a)
                    .iter()
                    .any(|n| n.name.starts_with("阿岚 加入语音，"))
        });
        app.tick(300);
        app.clear_commands();
        app.tick(1000);
        // The core resolves a scroll to the end into a ScrollTo.
        let scrolls = app
            .screen()
            .commands()
            .iter()
            .filter(|(_, c)| matches!(c, nsh_core::Command::ScrollTo { .. }))
            .count();
        assert_eq!(scrolls, 0, "{os:?}: the room changed, not the chat");
        // Her leaving voice is her new row, the last: at the end, the chat
        // follows it.
        talker.client.act(Action::LeaveVoice(talker.server));
        until(&mut app, "her row changed", |a| {
            nodes(a)
                .iter()
                .any(|n| n.name.starts_with("阿岚 离开语音，"))
        });
        app.tick(300);
        let scrolls = (app.screen().commands().iter())
            .filter(|(_, c)| matches!(c, nsh_core::Command::ScrollTo { .. }))
            .count();
        assert!(scrolls > 0, "{os:?}: the chat follows its last row");
    });
}

/// A note over a chat page floats above its field, and above the bar of a
/// reply: above the bars, or above the keyboard while it is up. The chat
/// of another channel holds no presence row of this user's call, so who
/// comes into the call shows as a note over it.
#[test]
fn a_note_on_a_room_page_floats_above_the_field() {
    let Some(_one) = own_app() else { return };
    for (keyboard, replies) in [(0.0, false), (300.0, false), (0.0, true), (300.0, true)] {
        let (link, _) = server("杭州");
        let dirs = tempfile::tempdir().unwrap();
        let device = Device {
            keyboard,
            ..Device::default()
        };
        let lan = Peer::join(&dirs.path().join("lan"), &link, "阿岚", 1, false);
        let mut app = boot(Os::Android, &dirs.path().join("me"), device);
        welcome(&mut app, &link);
        to_channels(&mut app);
        let game = channel_key(&app, "游戏开黑");
        choose_held(&mut app, &game, "view-messages");
        app.wait_id("id:page-chat");
        app.wait_id("id:message");
        let field = if replies {
            lan.say("人齐了吗？");
            let asked = said(&mut app, "人齐了吗？");
            choose_held(&mut app, &asked, "reply");
            app.wait_id("id:reply-bar");
            "id:reply-bar"
        } else {
            "id:message"
        };
        let _deer = Peer::join(&dirs.path().join("lu"), &link, "小鹿", 0, false);
        until(&mut app, "小鹿's note", |a| a.count("id:note") == 1);
        let (note, at) = (place(&app, "id:note"), place(&app, field));
        assert!(
            note.1 + note.3 <= at.1,
            "keyboard {keyboard}: the note {note:?} covers {field} {at:?}"
        );
    }
}

/// The keyboard's send key sends and leaves the field its focus, so the
/// next message is typed at once.
#[test]
fn the_keyboard_s_send_key_keeps_the_keyboard() {
    both_room(|os, mut app, _, _| {
        open_chat(&mut app);
        app.wait_id("id:message");
        app.type_text("id:message", "第一条").unwrap();
        app.submit("id:message").unwrap();
        let field = |a: &Headless| {
            a.screen()
                .input_text("id:message")
                .unwrap()
                .map(str::to_owned)
        };
        until(&mut app, "it sent", |a| {
            sent(a, "第一条") == 1 && field(a).as_deref() == Some("")
        });
        app.press_keys(&["2"]).unwrap();
        assert_eq!(field(&app).as_deref(), Some("2"), "{os:?}");
    });
}

/// What the user does before 回复 has put the caret in the field stands:
/// the caret stays after what they typed, and the sticker picker they
/// opened then stays open.
#[test]
fn what_a_user_does_right_after_reply_stands() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let lan = Peer::join(&dir.join("lan"), &link, "阿岚", 0, false);
        lan.say("人齐了吗？");
        let mut config = engine(os, &dir.join("me"), Device::default());
        config.clock = nsh_core::time::Clock::manual(std::time::SystemTime::now());
        let mut app = Headless::start(config).unwrap();
        welcome(&mut app, &link);
        open_chat(&mut app);
        let asked = said(&mut app, "人齐了吗？");

        // The caret comes a frame after the choice, and no frame comes
        // while the clock stands.
        app.pause_clock().unwrap();
        choose_held(&mut app, &asked, "reply");
        app.type_text("id:message", "@").unwrap();
        app.resume_clock().unwrap();
        app.tick(100);
        app.wait_id("id:reply-bar");
        app.wait_id("id:mentions");
        app.type_text("id:message", "岚").unwrap();
        assert_eq!(
            app.screen().input_text("id:message").unwrap(),
            Some("@岚"),
            "{os:?}"
        );

        app.pause_clock().unwrap();
        choose_held(&mut app, &asked, "reply");
        app.type_text("id:message", "！").unwrap();
        app.tap("id:stickers");
        app.resume_clock().unwrap();
        app.tick(100);
        assert_eq!(app.count("id:sticker-picker"), 1, "{os:?}");
    });
}

/// Who comes into this user's call shows on the open chat page of its
/// channel as a quiet row of their own, and no note floats over it.
#[test]
fn the_chat_page_shows_who_came_as_a_presence_row_not_a_note() {
    let Some(_one) = own_app() else { return };
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let mut app = enter(Os::Ios, &dirs.path().join("me"), &link);
    open_chat(&mut app);
    app.wait_id("id:message");
    let _deer = Peer::join(&dirs.path().join("lu"), &link, "小鹿", 0, false);
    let row = |a: &Headless| {
        (nodes(a).into_iter())
            .find(|n| n.name.starts_with("小鹿 加入语音，"))
            .map(|n| n.role)
    };
    until(&mut app, "her row", |a| row(a).is_some());
    assert_eq!(row(&app), Some(Some(AccessibilityRole::Text)));
    assert_eq!(app.count("id:note"), 0, "no note over the chat");
}

/// A voice channel's chat of presence events alone, more than two pages of
/// them and no message: the line over them is a key while older events
/// may come, not while they are on their way, and taps on it page back
/// to the chat's start whatever the list's height does. A person has one
/// row whatever they did, and past three people a key folds all but the
/// newest two. Open, it stays the same key and stays open as older pages
/// join its run.
#[test]
fn a_chat_of_presence_events_pages_back_by_a_tap_under_an_open_fold() {
    let Some(_one) = own_app() else { return };
    let (link, key) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(Os::Ios, &dirs.path().join("me"));
    let mut join = |name: &str| {
        let peer = Peer::join(&dirs.path().join(name), &link, name, 0, false);
        until(&mut app, "the peer online", |_| {
            peer.sees_in_voice(name).is_some()
        });
        peer
    };
    // Keep 甲 on the oldest page. Each intermediate page adds only
    // voice changes for 阿岚, so it cannot change the fold's label.
    let _first = join("甲");
    let lan = join("阿岚");
    let toggle = |app: &mut Headless| {
        let on = lan.sees_in_voice("阿岚") == Some(true);
        lan.client.act(match on {
            true => Action::LeaveVoice(key),
            false => Action::JoinVoice {
                server: key,
                channel: lan.channel,
            },
        });
        until(app, "阿岚's voice changed", |_| {
            lan.sees_in_voice("阿岚") == Some(!on)
        });
    };
    // Opening the chat and opening the fold can each fetch a page.
    // Leave a page for the tap after both automatic requests.
    let toggles = 3 * 96 + 8;
    let _others = {
        for _ in 0..toggles {
            toggle(&mut app);
        }
        ["乙", "丙"].map(|name| {
            let peer = Peer::join(&dirs.path().join(name), &link, name, 0, false);
            until(&mut app, "the peer online", |_| {
                peer.sees_in_voice(name).is_some()
            });
            peer
        })
    };
    welcome(&mut app, &link);
    open_chat(&mut app);
    // Who has a row, top to bottom.
    let people = |a: &Headless| -> Vec<String> {
        let mut rows: Vec<_> = (nodes(a).into_iter())
            .filter(|n| n.role == Some(AccessibilityRole::Text))
            .filter_map(|n| {
                let (did, at) = n.name.rsplit_once('，')?;
                let time = at.len() == 5 && at.as_bytes()[2] == b':';
                let who = did.split(' ').next()?.to_owned();
                time.then(|| (place(a, &format!("label:{}", n.name)).1, who))
            })
            .collect();
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        rows.into_iter().map(|(_, who)| who).collect()
    };
    let fold = |a: &Headless| {
        let n = (a.screen().accessibility(Some("id:fold")).ok().flatten())?;
        Some((n.role, n.name.clone(), n.expanded))
    };
    let button = Some(AccessibilityRole::Button);
    until(&mut app, "the fold", |a| {
        fold(a) == Some((button, "另有 2 人".into(), Some(false)))
    });
    assert_eq!(people(&app), ["丙", "林舟"]);
    let id = app.screen().id("id:fold").unwrap();
    app.tap("id:fold");
    until(&mut app, "the fold open", |a| {
        fold(a) == Some((button, "收起".into(), Some(true)))
    });
    assert_eq!(people(&app), ["阿岚", "乙", "丙", "林舟"]);

    let role = |a: &Headless| {
        (a.screen().accessibility(Some("id:older")).ok().flatten()).map(|n| (n.name, n.role))
    };
    let deadline = std::time::Instant::now() + WAIT;
    let mut tapped = false;
    loop {
        assert!(
            std::time::Instant::now() < deadline,
            "the chat never reached its start"
        );
        match role(&app) {
            Some((name, _)) if name == "没有更早的消息" => break,
            Some((name, r)) if name == "加载更早的消息" => {
                assert_eq!(r, Some(AccessibilityRole::Button));
                if let Err(error) = app.press("id:older") {
                    // A page can land between reading the button and pressing it.
                    assert_ne!(role(&app), Some((name, r)), "{error}");
                } else {
                    tapped = true;
                }
            }
            Some((name, r)) => assert_ne!(r, Some(AccessibilityRole::Button), "{name}"),
            None => {}
        }
        // A request can start and finish with the same button showing.
        app.wait(Duration::from_millis(16)).unwrap();
    }
    assert!(tapped, "at least one page requested by tapping the line");
    assert_eq!(fold(&app), Some((button, "收起".into(), Some(true))));
    assert_eq!(people(&app)[1..], ["甲", "阿岚", "乙", "丙", "林舟"]);
    assert_eq!(app.screen().id("id:fold").unwrap(), id, "the same key");
    app.tap("id:fold");
    until(&mut app, "the fold closed", |a| {
        fold(a) == Some((button, "另有 4 人".into(), Some(false)))
    });
    assert_eq!(people(&app), ["丙", "林舟"]);
}

/// Android's sheets are Material bottom sheets: a handle screen readers
/// adjust moves the sheet between the design's height and the full one, and
/// back or the named close button closes it.
#[test]
fn an_android_sheet_has_a_working_handle() {
    let Some(_one) = own_app() else { return };
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let mut app = enter(Os::Android, &dirs.path().join("me"), &link);
    let values = std::sync::Arc::new(Mutex::new(std::collections::HashMap::<
        nsh_core::NodeId,
        Option<nsh_core::AccessibilityValue>,
    >::new()));
    let seen = values.clone();
    app.observe(move |_, batch| {
        for item in &batch.items {
            if let nsh_core::MountItem::ViewProps { id, props } = item {
                seen.lock()
                    .unwrap()
                    .insert(*id, props.accessibility.value.clone());
            }
        }
    });
    let peer = Peer::join(&dirs.path().join("xu"), &link, "老许", 0, false);
    until(&mut app, "老许", |a| named(a, "老许").is_some());
    app.tap("role:button[老许]");
    app.wait_for_within("role:adjustable[面板高度]", WAIT)
        .unwrap();
    let grabber = app.screen().id("role:adjustable[面板高度]").unwrap();
    let (_, _, width, height) = place(&app, "role:adjustable[面板高度]");
    assert!(width >= 48.0 && height >= 48.0);
    let initial = values
        .lock()
        .unwrap()
        .get(&grabber)
        .cloned()
        .flatten()
        .expect("two detents expose an adjustable AccessibilityValue");
    assert_eq!(initial.min, Some(0.0));
    assert_eq!(initial.max, Some(1.0));
    assert_eq!(initial.now, Some(0.0));

    app.tap("role:adjustable[面板高度]");
    until(&mut app, "grabber moved to large detent", |_| {
        values
            .lock()
            .unwrap()
            .get(&grabber)
            .and_then(|v| v.as_ref())
            .and_then(|v| v.now)
            == Some(1.0)
    });
    assert!(
        named(&app, "老许的音量").is_some(),
        "a press on the handle keeps the sheet"
    );
    app.back().unwrap();
    app.wait_for_gone("role:adjustable[面板高度]", WAIT)
        .unwrap();
    assert!(named(&app, "老许的音量").is_none());
    drop(peer);
}

/// A failed message shows 未发送 and opens its native menu to resend or
/// discard; while offline the send field is disabled and keeps its draft.
#[test]
fn failed_chat_message_menu_resends_or_discards_and_offline_keeps_draft() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let pipe = Pipe::to(&link);
        let mut app = enter(os, &dir.join("me"), &pipe.link);
        let menus = Menus::keep(&mut app);
        open_chat(&mut app);
        app.wait_id("id:message");

        let rows = |a: &Headless, text: &str| {
            nodes(a)
                .into_iter()
                .map(|n| n.name)
                .filter(|n| n.contains(text))
                .collect::<Vec<_>>()
        };

        // Hold the link, send a line, type a draft, then cut the link.
        pipe.hold();
        app.type_text("id:message", "第一条").unwrap();
        app.submit("id:message").unwrap();
        until(&mut app, "message sending", |a| {
            rows(a, "第一条").iter().any(|r| r.ends_with("，发送中"))
        });
        app.type_text("id:message", "保留草稿").unwrap();
        pipe.cut(true);
        until(&mut app, "message failed while offline", |a| {
            a.count("id:failed") == 1
                && a.screen().shows("未发送")
                && !a.screen().enabled("id:message").unwrap()
        });
        // The field kept the focus as the link dropped: Return sends
        // nothing.
        let _ = app.submit("id:message");
        app.tick(200);
        assert!(rows(&app, "保留草稿").is_empty(), "{os:?}: nothing sent");
        assert_eq!(
            app.screen().input_text("id:message").unwrap(),
            Some("保留草稿"),
            "{os:?}: draft stays while offline"
        );
        let items = menus.of(&app, "id:failed").into_iter();
        let items: Vec<_> = items.map(|i| (i.label, i.disabled)).collect();
        assert_eq!(
            items,
            [("复制", false), ("重新发送", true), ("删除", false)]
                .map(|(label, disabled)| (label.to_owned(), disabled)),
            "{os:?}"
        );
        // Selecting resend while offline does nothing.
        choose_failed_menu(&mut app, "resend");
        app.tick(200);
        assert_eq!(
            app.count("id:failed"),
            1,
            "{os:?}: offline resend cannot send"
        );

        // Come back online: the field re-enables with its draft, and
        // resend sends the failed message once.
        pipe.resume();
        until(&mut app, "back online", |a| {
            a.screen().enabled("id:message").unwrap()
        });
        assert_eq!(
            app.screen().input_text("id:message").unwrap(),
            Some("保留草稿"),
            "{os:?}: draft stays after reconnect"
        );
        choose_failed_menu(&mut app, "resend");
        until(&mut app, "message resent", |a| {
            a.count("id:failed") == 0 && rows(a, "第一条").iter().any(|r| !r.contains("，"))
        });
        assert_eq!(rows(&app, "第一条").len(), 1, "{os:?}: sent once");

        // Fail a second line and discard it from the menu.
        app.clear("id:message").unwrap();
        pipe.hold();
        app.type_text("id:message", "第二条").unwrap();
        app.submit("id:message").unwrap();
        until(&mut app, "second message sending", |a| {
            rows(a, "第二条").iter().any(|r| r.ends_with("，发送中"))
        });
        pipe.cut(false);
        until(&mut app, "second message failed", |a| {
            a.count("id:failed") == 1 && a.screen().shows("未发送")
        });
        choose_failed_menu(&mut app, "discard");
        until(&mut app, "second message discarded", |a| {
            a.count("id:failed") == 0 && !a.screen().shows("第二条")
        });
    });
}

/// Two people with the same name show and speak their core suffix on home,
/// on the volume sheet and in chat.
#[test]
fn same_name_members_show_and_speak_their_suffix() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let twin = Peer::join(&dir.join("twin"), &link, "林舟", 0, true);
        let mut app = enter(os, &dir.join("me"), &link);
        until(&mut app, "both suffixes on home", |a| {
            let list = nodes(a);
            let me_row = list.iter().any(|n| {
                n.role == Some(AccessibilityRole::Button)
                    && n.name.starts_with("林舟 #")
                    && n.name.ends_with("（你）")
            });
            let other_row = list.iter().any(|n| {
                n.role == Some(AccessibilityRole::Button)
                    && n.name.starts_with("林舟 #")
                    && n.name.ends_with("，正在说话")
            });
            me_row && other_row
        });

        let other_label = nodes(&app)
            .into_iter()
            .find(|n| {
                n.role == Some(AccessibilityRole::Button)
                    && n.name.starts_with("林舟 #")
                    && n.name.ends_with("，正在说话")
            })
            .expect("twin row")
            .name;
        let full = other_label
            .strip_suffix("，正在说话")
            .expect("spoken suffix")
            .to_owned();
        app.press(&format!("role:button[{other_label}]")).unwrap();
        until(&mut app, "volume sheet carries suffix", |a| {
            let list = nodes(a);
            list.iter()
                .any(|n| n.role == Some(AccessibilityRole::Header) && n.name == full)
                && list.iter().any(|n| {
                    n.role == Some(AccessibilityRole::Adjustable)
                        && n.name == format!("{full}的音量")
                })
        });
        app.back().unwrap();
        until(&mut app, "volume closed", |a| {
            named(a, &format!("{full}的音量")).is_none()
        });

        twin.say("同名消息");
        open_chat(&mut app);
        until(&mut app, "chat message carries suffix", |a| {
            nodes(a)
                .iter()
                .any(|n| n.name.starts_with(&format!("{full} ")) && n.name.ends_with("：同名消息"))
        });
    });
}

/// The chat follows a new message only while the user reads at its end,
/// or when this user wrote it: scrolled back to read, someone else's
/// message leaves the list where it is.
#[test]
fn the_chat_follows_a_new_message_only_at_its_end_or_for_ones_own() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let peer = Peer::join(&dir.join("lan"), &link, "阿岚", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        until(&mut app, "阿岚", |a| named(a, "阿岚").is_some());
        open_chat(&mut app);
        app.wait_id("id:message");
        // Enough to fill the chat page twice over.
        for i in 1..=60 {
            peer.say(&format!("第{i}条"));
        }
        until(&mut app, "the messages", |a| a.screen().shows("第60条"));
        // At the end, the list cannot go further down; a probe that can
        // goes back where it was.
        let at_end = |a: &mut Headless| {
            let moved = a.scroll("id:messages", px(10.0)).is_ok();
            if moved {
                a.scroll("id:messages", px(-10.0)).unwrap();
            }
            !moved
        };
        let reach_end = |a: &mut Headless, what: &str| {
            let deadline = std::time::Instant::now() + WAIT;
            while !at_end(a) {
                assert!(std::time::Instant::now() < deadline, "{os:?}: {what}");
                a.tick(50);
            }
        };
        reach_end(&mut app, "the newest never showed");
        app.scroll("id:messages", px(-600.0)).unwrap();
        peer.say("有人吗");
        until(&mut app, "their message", |a| a.screen().shows("有人吗"));
        app.tick(300);
        assert!(!at_end(&mut app), "{os:?}: scrolled back, it stays");
        app.type_text("id:message", "我在").unwrap();
        app.submit("id:message").unwrap();
        until(&mut app, "my message", |a| a.screen().shows("我在"));
        reach_end(&mut app, "my message never followed");
    });
}

/// The message after one recalled says again who wrote it, which makes the
/// chat taller: a user who reads at its end still sees the newest message.
#[test]
fn a_recall_near_the_end_keeps_the_newest_message_in_view() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let lan = Peer::join(&dir.join("lan"), &link, "阿岚", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        open_chat(&mut app);
        app.wait_id("id:message");
        for i in 1..=45 {
            lan.say(&format!("第{i}条"));
        }
        let newest = said(&mut app, "第45条");
        let below = |a: &Headless| {
            let (_, y, _, h) = place(a, &newest);
            let (_, top, _, high) = place(a, "id:messages");
            y + h - (top + high)
        };
        until(&mut app, "the end", |a| below(a) <= 0.0);
        app.settle();
        for (gone, lines) in [("第43条", 1), ("第20条", 2), ("第44条", 3)] {
            lan.recall(gone);
            until(&mut app, gone, |a| {
                let gray = |n: &&Node| n.name.starts_with("阿岚 撤回了一条消息，");
                nodes(a).iter().filter(gray).count() == lines
            });
            app.settle();
            let below = below(&app);
            assert!(below <= 0.0, "{os:?}: {gone} left the newest {below} under");
            assert!(
                app.scroll("id:messages", px(10.0)).is_err(),
                "{os:?}: {gone} left the list short of its end"
            );
        }
    });
}

/// With larger text a line and the gray line in its place can be as tall,
/// and nothing around them moves. The list then still goes as the user
/// scrolls.
#[test]
fn a_recall_that_moves_nothing_leaves_the_next_scroll_alone() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let lan = Peer::join(&dir.join("lan"), &link, "阿岚", 0, false);
        let xu = Peer::join(&dir.join("xu"), &link, "老许", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        open_chat(&mut app);
        app.wait_id("id:message");
        app.set_environment("larger text", |e| e.font_scale = 1.1)
            .unwrap();
        for i in 1..=20 {
            lan.say(&format!("第{i}条"));
        }
        said(&mut app, "第20条");
        for i in 21..=60 {
            xu.say(&format!("第{i}条"));
        }
        said(&mut app, "第60条");
        app.settle();
        let (_, top, ..) = place(&app, "id:messages");
        let gone = said(&mut app, "第20条");
        let y = |a: &Headless| place(a, "text:第21条").1;
        let by = place(&app, &gone).1 - top + 10.0;
        app.scroll("id:messages", px(by)).unwrap();
        app.settle();
        let before = y(&app);
        lan.recall("第20条");
        until(&mut app, "the gray line", |a| {
            nodes(a)
                .iter()
                .any(|n| n.name.starts_with("阿岚 撤回了一条消息，"))
        });
        app.settle();
        assert_eq!(y(&app), before, "{os:?}: as tall");
        app.scroll("id:messages", px(20.0)).unwrap();
        app.settle();
        assert_eq!(y(&app), before - 20.0, "{os:?}");
    });
}

/// On the narrowest phone, a long name and long words of a message replied
/// to end short: in the message's column over the reply, and before the ×
/// over the field. A long name leaves the words half the line.
#[test]
fn a_long_quote_ends_in_its_column() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let mut app = enter(os, &dir.join("me"), &link);
        open_chat(&mut app);
        app.wait_id("id:message");
        Phone::upright(320.0, 568.0, 20.0, 0.0).apply(&mut app);
        let long_name = "岚".repeat(32);
        let long_words = "很长的一段话".repeat(20);
        let cases = [
            ("阿岚", &*long_words),
            ("小林小林小林小林", "短"),
            (&*long_name, "短"),
            (&*long_name, &*long_words),
        ];
        // How wide a quote draws one character of a name.
        let mut one = 0.0;
        for (i, (name, words)) in cases.into_iter().enumerate() {
            let peer = Peer::join(&dir.join(format!("peer{i}")), &link, name, 0, false);
            let words = format!("{words}{i}");
            // As much of them as a quote holds.
            let shown: String = words.chars().take(64).collect();
            let answer = format!("收到{i}");
            peer.say(&words);
            let at = said(&mut app, &words);
            peer.reply(&words, &answer);
            let reply = said(&mut app, &answer);
            choose_held(&mut app, &at, "reply");
            app.wait_id("id:reply-bar");
            app.settle();
            let at = format!("{os:?}, case {i}");
            let end = |a: &Headless, at: &str| {
                let (x, _, w, _) = place(a, at);
                x + w
            };
            let quote = format!("{reply} >> id:quote");
            let column = 320.0 - howl_ui::theme::PHONE.page;
            assert!(end(&app, &quote) <= column, "{at}: {}", end(&app, &quote));
            for (line, most) in [
                (&*quote, column),
                ("id:reply-bar", place(&app, "id:cancel-reply").0),
            ] {
                let who = place(&app, &format!("{line} >> text:{name}"));
                let what = place(&app, &format!("{line} >> text:{shown}"));
                assert!(who.0 + who.2 <= what.0, "{at}: {who:?} over {what:?}");
                assert!(what.0 + what.2 <= most, "{at}: {what:?} past {most}");
                match i {
                    0 => one = who.2 / 2.0,
                    1 if line == quote => {
                        assert!(
                            who.2 > 7.0 * one,
                            "{at}: {who:?}, a name cut with room left"
                        );
                    }
                    _ => {}
                }
                if shown.chars().count() > 20 {
                    let gap = what.0 - who.0 - who.2;
                    assert!(what.2 + gap + 1.0 >= who.2, "{at}: {who:?} over {what:?}");
                }
            }
        }
    });
}

/// A fold opened at the chat's end opens in place: its key stays under the
/// finger and pushes the rows below out of view. The user then reads there,
/// so someone else's message leaves the list where it is, and once the fold
/// is closed the next one comes into view again.
#[test]
fn a_fold_opens_in_place_and_the_chat_stays_there() {
    let Some(_one) = own_app() else { return };
    let (link, _) = crowded_server("杭州", 9);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = enter(Os::Ios, &dirs.path().join("me"), &link);
    open_chat(&mut app);
    app.wait_id("id:message");
    let lan = Peer::join(&dirs.path().join("lan"), &link, "阿岚", 0, false);
    for i in 1..=60 {
        lan.say(&format!("第{i}条"));
    }
    until(&mut app, "the messages", |a| a.screen().shows("第60条"));
    let _others: Vec<_> = (0..8)
        .map(|i| {
            let name = format!("客人{i}");
            Peer::join(&dirs.path().join(&name), &link, &name, 0, false)
        })
        .collect();
    let folds = |a: &Headless, words: &str| {
        let n = a.screen().accessibility(Some("id:fold")).ok().flatten();
        n.is_some_and(|n| n.name == words)
    };
    until(&mut app, "the fold", |a| folds(a, "另有 6 人"));
    lan.say("人齐了");
    until(&mut app, "their message", |a| a.screen().shows("人齐了"));
    let field = place(&app, "id:message").1;
    // Where the fold and the row of the message `text` are.
    let fold = |a: &Headless| place(a, "id:fold").1;
    let row = |a: &Headless, text: &str| {
        let n = nodes(a).into_iter().find(|n| n.name.ends_with(text));
        n.map(|n| place(a, &format!("label:{}", n.name)).1)
    };
    let seen = |a: &Headless, text: &str| row(a, text).is_some_and(|y| y < field);
    until(&mut app, "the end", |a| seen(a, "：人齐了"));
    app.settle();

    let at = fold(&app);
    app.tap("id:fold");
    until(&mut app, "the fold open", |a| folds(a, "收起"));
    assert_eq!(fold(&app), at, "in place");
    assert!(!seen(&app, "：人齐了"), "under the rows of six people");
    lan.say("开吧");
    until(&mut app, "the next message", |a| row(a, "：开吧").is_some());
    app.settle();
    assert_eq!(fold(&app), at, "the list stays");

    app.tap("id:fold");
    until(&mut app, "the fold closed", |a| folds(a, "另有 6 人"));
    lan.say("来了");
    until(&mut app, "the last message", |a| seen(a, "：来了"));
}

/// On the narrowest phone, a move to or from a channel with the longest
/// name still says who moved.
#[test]
fn a_long_channel_name_leaves_room_for_the_person() {
    both_os(|os, dir| {
        let far = "远".repeat(32);
        let (link, _) = support::server_of("杭州", &["大厅", &far]);
        let mut app = enter(os, &dir.join("me"), &link);
        open_chat(&mut app);
        app.wait_id("id:message");
        Phone::upright(320.0, 568.0, 20.0, 0.0).apply(&mut app);
        let peer = Peer::join(&dir.join("peer"), &link, "阿岚", 0, false);
        let mut name_width = |words: &str| {
            until(&mut app, words, |a| {
                nodes(a).iter().any(|n| n.name.starts_with(words))
            });
            app.settle();
            let label = (nodes(&app).into_iter())
                .map(|n| n.name)
                .find(|n| n.starts_with(words))
                .unwrap();
            place(&app, &format!("label:{label} >> text:阿岚")).2
        };
        let whole = name_width("阿岚 加入语音");
        for (to, words) in [(1, "阿岚 移至 远"), (0, "阿岚 从 远")] {
            peer.client.act(Action::Join {
                server: peer.server,
                channel: support::id_of(to),
            });
            assert_eq!(name_width(words), whole, "{os:?}: {words}");
        }
    });
}

/// A name too long for a presence row gives way: what the person did and
/// the time stay whole beside it, on one line.
#[test]
fn a_long_name_gives_way_to_what_the_person_did() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let mut app = enter(os, &dir.join("me"), &link);
        open_chat(&mut app);
        app.wait_id("id:message");
        let name = "很长的名字".repeat(6);
        let _peer = Peer::join(&dir.join("peer"), &link, &name, 0, false);
        let words = format!("{name} 加入语音");
        until(&mut app, "the row", |a| {
            nodes(a).iter().any(|n| n.name.starts_with(&words))
        });
        Phone::upright(320.0, 568.0, 20.0, 0.0).apply(&mut app);
        app.settle();
        let label = (nodes(&app).into_iter())
            .map(|n| n.name)
            .find(|n| n.starts_with(&words))
            .unwrap();
        let row = format!("label:{label}");
        let (_, clock) = label.rsplit_once('，').unwrap();
        let name = place(&app, &format!("{row} >> text:{name}"));
        let did = place(&app, &format!("{row} >> text:加入语音"));
        let time = place(&app, &format!("{row} >> text:{clock}"));
        assert!(
            name.0 + name.2 <= did.0,
            "{os:?}: {name:?} runs into {did:?}"
        );
        assert!(
            did.0 + did.2 <= time.0,
            "{os:?}: {did:?} runs into {time:?}"
        );
        assert!(name.3 < 24.0, "{os:?}: one line: {name:?}");
    });
}

/// A chat counts as read only while the user can see it: a message that
/// comes while the app is in the back stays unread, though its chat page
/// is open, as no note would call it seen.
#[test]
fn a_message_in_the_back_stays_unread_with_its_chat_open() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let peer = Peer::join(&dir.join("lan"), &link, "阿岚", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        until(&mut app, "阿岚", |a| named(a, "阿岚").is_some());
        open_chat(&mut app);
        app.wait_id("id:message");
        app.set_environment("the app in the back", |e| {
            e.lifecycle = Lifecycle::Background;
        })
        .unwrap();
        peer.say("在吗");
        until(&mut app, "the message", |a| a.screen().shows("在吗"));
        to_channels(&mut app);
        app.wait_gone("id:message");
        app.set_environment("the app in front", |e| {
            e.lifecycle = Lifecycle::Active;
        })
        .unwrap();
        let unread = |a: &Headless| named(a, "大厅，有新消息").is_some();
        until(&mut app, "the message still unread", unread);
        open_chat(&mut app);
        app.wait_id("id:message");
        to_channels(&mut app);
        until(&mut app, "read once seen", |a| {
            named(a, "大厅").is_some() && !unread(a)
        });
    });
}

/// Each channel keeps its own unread dot: pre-existing history never makes
/// the dot on first visit, and reading one channel never marks another
/// unread again when returning to it.
#[test]
fn unread_dot_tracks_each_channel_separately() {
    let Some(_one) = own_app() else { return };
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let p0 = Peer::join(&dirs.path().join("p0"), &link, "阿岚", 0, false);
    let p1 = Peer::join(&dirs.path().join("p1"), &link, "老许", 1, false);
    // Write channel history before this user joins so Welcome and Moved both
    // deliver History after an initial empty Chat block.
    p0.say("大厅旧消息");
    p1.say("开黑旧消息");
    std::thread::sleep(Duration::from_millis(150));

    let mut app = enter(Os::Android, &dirs.path().join("me"), &link);
    let read = |a: &Headless, channel: &str| named(a, channel).is_some();
    let unread = |a: &Headless, channel: &str| named(a, &format!("{channel}，有新消息")).is_some();
    app.tick(200);
    assert!(
        read(&app, "大厅"),
        "history on first visit to 大厅 never makes the dot"
    );

    p0.say("大厅第一条");
    until(&mut app, "unread dot on 大厅", |a| unread(a, "大厅"));
    open_chat(&mut app);
    until(&mut app, "大厅 history and live message read", |a| {
        a.screen().shows("大厅旧消息") && a.screen().shows("大厅第一条")
    });
    to_channels(&mut app);
    until(&mut app, "unread dot cleared", |a| read(a, "大厅"));

    app.tap("role:button[游戏开黑]");
    until(&mut app, "joined 游戏开黑", |a| {
        in_channel(a, "游戏开黑")
    });
    open_chat(&mut app);
    until(&mut app, "游戏开黑 history", |a| {
        a.screen().shows("开黑旧消息")
    });
    to_channels(&mut app);
    app.tick(200);
    assert!(
        read(&app, "游戏开黑"),
        "history on first visit to 游戏开黑 never makes the dot"
    );
    p1.say("开黑第一条");
    until(&mut app, "unread dot on 游戏开黑", |a| {
        unread(a, "游戏开黑")
    });
    open_chat(&mut app);
    until(&mut app, "游戏开黑 live message read", |a| {
        a.screen().shows("开黑第一条")
    });
    to_channels(&mut app);
    until(&mut app, "游戏开黑 dot cleared", |a| {
        read(a, "游戏开黑")
    });

    app.tap("role:button[大厅]");
    until(&mut app, "back in 大厅", |a| in_channel(a, "大厅"));
    to_channels(&mut app);
    app.tick(200);
    assert!(read(&app, "大厅"), "already-read 大厅 stays read");
}

/// `c` as `Screen::view_style` gives a color.
fn rgba(c: Rgba) -> u32 {
    [c.r, c.g, c.b, c.a]
        .map(|v| (v * 255.0).round() as u32)
        .into_iter()
        .fold(0, |n, v| n << 8 | v)
}

/// How many of this user's messages with `text` the chat shows as sent.
fn sent(app: &Headless, text: &str) -> usize {
    let end = format!("：{text}");
    nodes(app)
        .iter()
        .filter(|n| n.name.starts_with("林舟 ") && n.name.ends_with(&end))
        .count()
}

/// Return in the message field, queued to the app with no wait for it, as
/// a tap on Send while the core is busy: what the tap starts has not run
/// when the next one comes.
fn submit_now(app: &mut Headless) {
    let id = app.screen().id("id:message").unwrap();
    let text = app.screen().input_text("id:message").unwrap().unwrap();
    let payload = nsh_core::EventPayload::Text {
        text: text.to_owned(),
        count: 0,
    };
    app.engine()
        .control()
        .dispatch_event(id, nsh_core::EventKind::SubmitEditing, payload);
}

/// A version of a draft goes once, the same words typed again go again,
/// and the core's answer clears the draft even after its page closed.
#[test]
fn a_draft_goes_once_and_its_answer_outlives_the_page() {
    both_room(|os, mut app, _link, _dir| {
        open_chat(&mut app);
        app.wait_id("id:message");
        let empty = |a: &Headless| a.screen().input_text("id:message").unwrap() == Some("");

        app.type_text("id:message", "一次").unwrap();
        submit_now(&mut app);
        submit_now(&mut app);
        until(&mut app, "the message sent", |a| {
            sent(a, "一次") == 1 && empty(a)
        });
        app.tick(200);
        assert_eq!(sent(&app, "一次"), 1, "{os:?}: two submits, one message");

        app.type_text("id:message", "一次").unwrap();
        app.submit("id:message").unwrap();
        until(&mut app, "the same words again", |a| {
            sent(a, "一次") == 2 && empty(a)
        });

        app.type_text("id:message", "走了").unwrap();
        submit_now(&mut app);
        app.back().unwrap();
        app.wait_gone("id:message");
        open_chat(&mut app);
        until(&mut app, "the draft gone with its answer", |a| {
            sent(a, "走了") == 1 && empty(a)
        });
    });
}

/// A phone's field holds the value the app sets while the input method
/// composes a word, so a sent draft would stay and lead the next message.
#[test]
fn a_sent_draft_leaves_a_field_whose_word_is_not_finished() {
    both_room(|os, mut app, _link, _dir| {
        open_chat(&mut app);
        app.wait_id("id:message");
        for by_key in [true, false] {
            app.type_text("id:message", "一次").unwrap();
            app.compose("id:message", "hai").unwrap();
            if by_key {
                app.tap("id:send");
            } else {
                submit_now(&mut app);
            }
            let times = if by_key { 1 } else { 2 };
            until(&mut app, "the message sent", |a| {
                sent(a, "一次") == times && a.screen().input_text("id:message").unwrap() == Some("")
            });
            // A key goes to the input method while it composes.
            app.press_char("新").unwrap();
            assert_eq!(
                app.screen().input_text("id:message").unwrap(),
                Some("新"),
                "{os:?}, by the key {by_key}: the field still composes"
            );
            app.clear("id:message").unwrap();
        }
    });
}

/// The sheet that adds a server joins the address its field shows, also
/// when 粘贴 comes in the middle of a word.
#[test]
fn a_pasted_address_replaces_a_word_that_is_not_finished() {
    both_room(|os, mut app, _link, _dir| {
        app.set_clipboard(None);
        app.tap("id:rail-add");
        app.wait_id("id:invite");
        app.type_text("id:invite", "192.168.1.10").unwrap();
        app.tap("role:button[粘贴]");
        app.settle();
        assert_eq!(
            app.screen().input_text("id:invite").unwrap(),
            Some("192.168.1.10"),
            "{os:?}: nothing to paste leaves the address"
        );
        app.compose("id:invite", "ni").unwrap();
        app.set_clipboard(Some("howl://127.0.0.1:1/x".to_owned()));
        app.tap("role:button[粘贴]");
        until(&mut app, "the link pasted", |a| {
            a.screen().input_text("id:invite").unwrap() == Some("howl://127.0.0.1:1/x")
        });
        app.press_char("z").unwrap();
        assert_eq!(
            app.screen().input_text("id:invite").unwrap(),
            Some("howl://127.0.0.1:1/xz"),
            "{os:?}: the field still composes"
        );
    });
}

/// Lobby 加入 with an invalid saved name shows howl-ui's refusal reason
/// instead of silently doing nothing, and clears once the name is fixed.
#[test]
fn lobby_join_shows_reason_when_saved_name_is_invalid() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let invite = howl_ui::invite::Invite::parse(&link).unwrap();
        let host = host_of(&invite.addr).unwrap().to_owned();
        let me_dir = dir.join("me");
        {
            let (tx, rx) = std::sync::mpsc::channel();
            let seed = Client::start(&me_dir, Box::new(()), Arc::new(()), move |blocks| {
                for b in &blocks {
                    if let howl_client::Update::Servers(all) = b
                        && !all.is_empty()
                    {
                        let _ = tx.send(());
                    }
                }
            })
            .unwrap();
            seed.act(Action::SetName("甲".repeat(33)));
            seed.act(Action::AddServer {
                key: invite.key,
                addr: invite.addr,
                invite: Some(support::invite(invite.key)),
                channel: None,
            });
            seed.act(Action::Disconnect(invite.key));
            rx.recv_timeout(WAIT).unwrap();
            std::thread::sleep(Duration::from_millis(100));
        }

        let mut app = start(os, &me_dir);
        pick_server(&mut app, &host);
        app.wait_id("role:button[加入]");
        app.tap("role:button[加入]");
        until(&mut app, "lobby shows 名字不可用", |a| {
            a.screen().shows("名字不可用") && named(a, "加入").is_none()
        });

        // Fixing the name in 个人资料 clears the reason and lets 加入 connect.
        open_profile(&mut app);
        app.wait_id("id:name");
        app.clear("id:name").unwrap();
        app.type_text("id:name", "林舟").unwrap();
        app.submit("id:name").unwrap();
        pick_server(&mut app, &host);
        until(&mut app, "加入 restored after valid name", |a| {
            named(a, "加入").is_some() && !a.screen().shows("名字不可用")
        });
        app.tap("role:button[加入]");
        until(&mut app, "joined room", |a| named(a, "大厅").is_some());
    });
}

/// Extracts the countdown seconds from a `"正在重连，<why>，N s"`
/// accessibility node.
fn retry_seconds(app: &Headless) -> Option<u64> {
    nodes(app).into_iter().find_map(|n| {
        let mut parts = n.name.strip_prefix("正在重连，")?.split('，');
        let left = parts.next_back()?.strip_suffix(" s")?.parse::<u64>().ok();
        parts.next_back().filter(|why| !why.is_empty())?;
        left
    })
}

/// A phone back in front, or on a new network, dials a link that waits to
/// retry at once, not at the end of its wait: phones sleep into the
/// background, and a new network may reach the server again. One such dial
/// waits for a wait that runs its course before the next.
#[test]
fn the_front_or_a_new_network_dials_at_once() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let pipe = Pipe::to(&link);
        let mut app = enter(os, &dir.join("me"), &pipe.link);
        let back_at_once = |app: &mut Headless, what: &str| {
            let at = std::time::Instant::now();
            until(app, what, |a| named(a, "立即重试").is_none());
            assert!(
                at.elapsed() < Duration::from_secs(2),
                "{os:?} {what}: back with the core's own try"
            );
        };
        let long_wait = |app: &mut Headless, own_try: bool| {
            pipe.cut(true);
            if own_try {
                until(app, "the wait runs low", |a| {
                    retry_seconds(a).is_some_and(|s| s <= 2)
                });
            }
            until(app, "a long wait", |a| {
                retry_seconds(a).is_some_and(|s| s >= 3)
            });
            pipe.resume();
        };

        long_wait(&mut app, false);
        app.set_environment("asleep", |e| e.lifecycle = Lifecycle::Background)
            .unwrap();
        app.set_environment("awake", |e| e.lifecycle = Lifecycle::Active)
            .unwrap();
        back_at_once(&mut app, "the room in front");

        // The front's dial cut this run of waits short; the core's own
        // try runs out before a new network may cut one again.
        long_wait(&mut app, true);
        app.set_environment("a new network", |e| {
            e.network.kind = nsh_core::platform::NetworkKind::Cellular;
        })
        .unwrap();
        back_at_once(&mut app, "the room on the new network");
    });
}

/// While retrying: the countdown decreases, dimmed channel rows are disabled
/// and ignore taps, the dock's line says 正在重连 under the channel, and
/// 立即重试 starts a new dial before the backoff ends.
#[test]
fn retrying_counts_down_disables_channels_and_retry_now_dials_before_backoff() {
    let Some(_one) = own_app() else { return };
    let (link, _) = server("杭州");
    let pipe = Pipe::to(&link);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = enter(Os::Android, &dirs.path().join("me"), &pipe.link);
    assert!(
        nodes(&app)
            .iter()
            .any(|n| n.name == "大厅" && n.selected && !n.disabled)
    );

    pipe.cut(true);
    until(&mut app, "retrying with dimmed disabled channels", |a| {
        named(a, "立即重试").is_some()
            && nodes(a).iter().any(|n| {
                n.role == Some(AccessibilityRole::Button) && n.name == "游戏开黑" && n.disabled
            })
    });
    let line = call_line(&app);
    assert!(
        line.contains("，正在重连"),
        "the call bar's line names the retry under the channel: {line}"
    );

    // Even if a press is dispatched directly to the dimmed channel, it must
    // not queue a move.
    let game_id = app.screen().id("role:button[游戏开黑]").unwrap();
    app.engine().control().dispatch_event(
        game_id,
        nsh_core::EventKind::Press,
        nsh_core::EventPayload::None,
    );

    // Wait for a backoff of at least 4 s so we can observe the countdown
    // decrease and then beat the remaining backoff with 立即重试.
    until(&mut app, "backoff >= 4 s", |a| {
        retry_seconds(a).is_some_and(|s| s >= 4)
    });
    let before = retry_seconds(&app).unwrap();
    until(&mut app, "countdown seconds decrease", |a| {
        retry_seconds(a).is_some_and(|s| s < before)
    });

    // Wait for another >= 4 s window so at least ~3 s remain when we tap 立即重试.
    until(&mut app, "fresh backoff >= 4 s", |a| {
        retry_seconds(a).is_some_and(|s| s >= 4)
    });
    pipe.resume();
    let t0 = std::time::Instant::now();
    app.tap("role:button[立即重试]");
    until(&mut app, "reconnected promptly via 立即重试", |a| {
        named(a, "立即重试").is_none()
            && nodes(a).iter().any(|n| {
                n.role == Some(AccessibilityRole::Button) && n.name == "大厅" && !n.disabled
            })
    });
    assert!(
        t0.elapsed() < Duration::from_millis(2000),
        "立即重试 took {:?}, should beat the >= 4 s backoff",
        t0.elapsed()
    );
    app.tick(200);
    assert!(
        nodes(&app).iter().any(|n| n.name == "大厅" && n.selected),
        "dimmed channel tap during retry must not move the user after reconnect"
    );
}

/// While retrying, this user's own channel still opens: its page shows
/// the room as last seen.
#[test]
fn a_reconnecting_user_still_opens_their_channel() {
    let Some(_one) = own_app() else { return };
    let (link, _) = server("杭州");
    let pipe = Pipe::to(&link);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = enter(Os::Android, &dirs.path().join("me"), &pipe.link);
    pipe.cut(true);
    until(&mut app, "retrying", |a| named(a, "立即重试").is_some());
    open_my_channel(&mut app);
}

/// When the engine next runs something by itself, as a timer: `None`
/// while nothing is scheduled.
fn next_due(app: &Headless) -> Option<std::time::Instant> {
    let (tx, rx) = std::sync::mpsc::channel();
    (app.engine().control()).flush_until_due(move |_, due, _| {
        let _ = tx.send(due);
    });
    rx.recv_timeout(WAIT).unwrap()
}

/// The clock ticks only while a line on screen shows time: with none,
/// nothing wakes the app.
#[test]
fn nothing_wakes_an_app_that_shows_no_time() {
    let Some(_one) = own_app() else { return };
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(Os::Android, &dirs.path().join("me"));
    app.wait_id("role:button[加入]");
    app.settle();
    let due = next_due(&app).map(|at| at.saturating_duration_since(std::time::Instant::now()));
    assert_eq!(due, None, "a timer is due in {due:?}");
}

/// Logging in elsewhere with the same identity closes the channel page,
/// its audio settings and the call bar, and shows the refusal reason in
/// the lobby.
#[test]
fn logged_in_elsewhere_shows_refusal_and_closes_the_channel() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let invite = howl_ui::invite::Invite::parse(&link).unwrap();
        let me_dir = dir.join("me");
        let mut app = enter(os, &me_dir, &link);
        open_my_channel(&mut app);
        app.tap("id:call-handle");
        until(&mut app, "the audio settings open", |a| {
            named(a, "降噪").is_some()
        });

        let other_dir = dir.join("other");
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::copy(me_dir.join("identity.key"), other_dir.join("identity.key")).unwrap();
        let other = Client::start(&other_dir, Box::new(()), Arc::new(()), |_| {}).unwrap();
        other.act(Action::SetName("林舟".into()));
        other.act(Action::AddServer {
            key: invite.key,
            addr: invite.addr,
            invite: Some(support::invite(invite.key)),
            channel: None,
        });
        other.act(Action::Connect(invite.key));

        until(&mut app, "refused and the channel closed", |a| {
            named(a, "降噪").is_none()
                && a.count("id:page-channel") == 0
                && a.count("id:leave") == 0
                && a.screen().shows("已在别处登录")
                && named(a, "加入").is_some()
        });
        drop(other);
    });
}

/// Settings shows howl-ui's refused-name reason on an invalid name and saves
/// a valid name immediately on blur without closing the sheet.
#[test]
fn settings_shows_refused_name_and_saves_on_blur() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let peer = Peer::join(&dir.join("xu"), &link, "老许", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        open_profile(&mut app);
        app.wait_id("id:name");

        app.clear("id:name").unwrap();
        app.type_text("id:name", &"甲".repeat(33)).unwrap();
        let name_id = app.screen().id("id:name").unwrap();
        app.engine().control().dispatch_event(
            name_id,
            nsh_core::EventKind::Blur,
            nsh_core::EventPayload::None,
        );
        until(&mut app, "refused name reason in settings", |a| {
            a.screen().shows("名字不可用")
        });

        app.clear("id:name").unwrap();
        app.type_text("id:name", "阿舟").unwrap();
        let name_id = app.screen().id("id:name").unwrap();
        app.engine().control().dispatch_event(
            name_id,
            nsh_core::EventKind::Blur,
            nsh_core::EventPayload::None,
        );
        until(
            &mut app,
            "name saved on blur while settings stays open",
            |a| {
                a.count("id:page-me-identity") == 1
                    && !a.screen().shows("名字不可用")
                    && peer.sees_name("阿舟")
            },
        );
    });
}

/// A server's own name, as on the desktop: 个人资料 lists each server under
/// 在各服务器显示为, its field empty while it uses the global name; a name
/// there shows on that server, and an empty field brings back the global.
#[test]
fn a_server_takes_its_own_name_in_settings() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let peer = Peer::join(&dir.join("xu"), &link, "老许", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        open_profile(&mut app);
        app.wait_for_within("role:textbox[杭州的名字]", WAIT)
            .unwrap();
        assert!(app.screen().shows("在各服务器显示为"), "{os:?}");
        assert_eq!(
            app.screen().input_text("id:server-name").unwrap(),
            Some(""),
            "{os:?}"
        );
        let blur = |a: &mut Headless| {
            let field = a.screen().id("id:server-name").unwrap();
            a.engine().control().dispatch_event(
                field,
                nsh_core::EventKind::Blur,
                nsh_core::EventPayload::None,
            );
        };
        app.type_text("id:server-name", "杭州舟").unwrap();
        blur(&mut app);
        until(&mut app, "the server's own name", |_| {
            peer.sees_name("杭州舟")
        });
        assert_eq!(
            app.screen().input_text("id:name").unwrap(),
            Some("林舟"),
            "{os:?}: the global name stays"
        );
        app.clear("id:server-name").unwrap();
        blur(&mut app);
        until(&mut app, "the global name again", |_| {
            peer.sees_name("林舟")
        });
    });
}

/// The paste button, volume mute switch, and volume slider each meet the
/// 48 pt touch target at their edges, while the slider keeps its 6 pt rail;
/// a 44 pt button keeps its look and takes touches 48 across.
#[test]
fn touch_targets_cover_volume_slider_switch_and_paste() {
    both_os(|os, dir| {
        let min_hit = 48.0;
        let (link, _) = server("杭州");
        let _peer = Peer::join(&dir.join("xu"), &link, "老许", 0, false);
        let mut app = start(os, &dir.join("me"));
        let slops = std::sync::Arc::new(Mutex::new(std::collections::HashMap::<
            nsh_core::NodeId,
            EdgeInsets,
        >::new()));
        let seen = slops.clone();
        app.observe(move |_, batch| {
            for item in &batch.items {
                if let nsh_core::MountItem::ViewProps { id, props } = item {
                    seen.lock().unwrap().insert(*id, props.hit_slop);
                }
            }
        });
        app.wait_id("role:button[粘贴]");

        let assert_edge_hit = |a: &Headless, selector: &str, what: &str| {
            let id = a.screen().id(selector).unwrap();
            let bounds = a.screen().layout(selector).unwrap().unwrap().bounds;
            let slop = slops.lock().unwrap().get(&id).copied().unwrap_or_default();
            let total = bounds.size.height.0 + slop.top.0 + slop.bottom.0;
            assert!(
                total >= min_hit - 0.1,
                "{os:?} {what}: hit height {total} < {min_hit} (bounds {:?}, slop {slop:?})",
                bounds.size
            );
            let cx = bounds.size.width.0 / 2.0;
            assert!(
                nsh_core::input::hit_area(
                    point(px(cx), px(-1.0)),
                    bounds.size,
                    slop,
                    None,
                    false,
                    true,
                )
                .in_slop,
                "{os:?} {what}: top edge inside touch target must hit"
            );
            assert!(
                nsh_core::input::hit_area(
                    point(px(cx), px(bounds.size.height.0 + 1.0)),
                    bounds.size,
                    slop,
                    None,
                    false,
                    true,
                )
                .in_slop,
                "{os:?} {what}: bottom edge inside touch target must hit"
            );
        };

        assert_edge_hit(&app, "role:button[粘贴]", "paste button");

        // Join room and open 老许's volume sheet.
        app.type_text("id:name", "林舟").unwrap();
        app.set_clipboard(Some(link.clone()));
        app.tap("role:button[粘贴]");
        until(&mut app, "link pasted", |a| shows_destination(a, &link));
        app.tap("role:button[加入]");
        until(&mut app, "老许 visible", |a| named(a, "老许").is_some());
        app.tap("role:button[老许]");
        until(&mut app, "volume sheet open", |a| {
            named(a, "只对我静音").is_some()
        });

        assert_edge_hit(&app, "role:switch[只对我静音]", "mute switch");
        app.tap("role:button[关闭]");
        until(&mut app, "the volume closed", |a| {
            named(a, "只对我静音").is_none()
        });

        // The picture and file keys take touches 48 across both ways; on
        // iPhone they look 44.
        open_chat(&mut app);
        for key in ["id:attach-image", "id:attach-file"] {
            let id = app.screen().id(key).unwrap();
            let bounds = app.screen().layout(key).unwrap().unwrap().bounds;
            let slop = slops.lock().unwrap().get(&id).copied().unwrap_or_default();
            if os == Os::Ios {
                assert_eq!(
                    (bounds.size.width.0, bounds.size.height.0),
                    (44.0, 44.0),
                    "{key} looks 44"
                );
            }
            assert!(
                bounds.size.width.0 + slop.left.0 + slop.right.0 >= min_hit - 0.1
                    && bounds.size.height.0 + slop.top.0 + slop.bottom.0 >= min_hit - 0.1,
                "{os:?}: {key}'s touch area ({slop:?})"
            );
        }
        app.back().unwrap();
        app.wait_gone("id:page-chat");
        app.tap("role:button[老许]");
        until(&mut app, "the volume again", |a| {
            named(a, "只对我静音").is_some()
        });

        // Volume slider: track (first child of id:volume) takes touches across
        // the full touch-target height, while indicator (its child) stays 6 pt.
        let slider_id = app.screen().id("id:volume").unwrap();
        let layout = app.screen().layout_nodes();
        let track = layout
            .iter()
            .find(|n| n.parent == slider_id)
            .expect("slider track child");
        let indicator = layout
            .iter()
            .find(|n| n.parent == track.id)
            .expect("slider indicator child");
        assert!(
            track.bounds.size.height.0 >= min_hit - 0.1,
            "{os:?}: slider track touch height {} < {min_hit}",
            track.bounds.size.height.0
        );
        assert!(
            (indicator.bounds.size.height.0 - 6.0).abs() < 0.5,
            "{os:?}: slider indicator rail height {} != 6",
            indicator.bounds.size.height.0
        );
        let thumb = "id:volume >> role:adjustable";
        let parts = [
            app.screen().id(thumb).unwrap(),
            app.screen().id("id:volume >> id:slider-thumb").unwrap(),
        ];
        let scales = Arc::new(Mutex::new([1.0; 2]));
        let observed = scales.clone();
        app.observe(move |_, batch| {
            for item in &batch.items {
                if let nsh_core::MountItem::ViewStyle { id, style } = item
                    && let Some(index) = parts.iter().position(|part| part == id)
                {
                    observed.lock().unwrap()[index] = style
                        .transform
                        .ops()
                        .iter()
                        .filter(|op| op.kind == nsh_core::TransformKind::Scale)
                        .map(|op| op.value)
                        .product();
                }
            }
        });
        app.drag_and_hold(
            thumb,
            point(px(0.), px(0.)),
            DragOptions::default().hold(Duration::from_millis(150)),
        )
        .unwrap();
        assert_eq!(*scales.lock().unwrap(), [1.0, 1.15]);
        app.set_environment("reduced motion", |e| e.reduce_motion = true)
            .unwrap();
        assert_eq!(*scales.lock().unwrap(), [1.0, 1.0]);
        app.set_environment("motion", |e| e.reduce_motion = false)
            .unwrap();
        assert_eq!(*scales.lock().unwrap(), [1.0, 1.15]);
        app.drop_held().unwrap();
        assert_eq!(*scales.lock().unwrap(), [1.0, 1.0]);
    });
}

/// The volume sheet title and dialog label update live on member rename, and
/// the sheet exposes a named 关闭 button for screen readers.
#[test]
fn volume_sheet_tracks_renames_and_overlays_have_close_action() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let peer = Peer::join(&dir.join("xu"), &link, "老许", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        until(&mut app, "老许 visible", |a| named(a, "老许").is_some());
        app.tap("role:button[老许]");
        until(&mut app, "老许 volume sheet", |a| {
            nodes(a)
                .iter()
                .any(|n| n.role == Some(AccessibilityRole::Header) && n.name == "老许")
                && nodes(a)
                    .iter()
                    .any(|n| n.role == Some(AccessibilityRole::Dialog) && n.name == "老许")
        });

        peer.client.act(Action::SetName("许哥".into()));
        until(&mut app, "volume title and dialog follow rename", |a| {
            nodes(a)
                .iter()
                .any(|n| n.role == Some(AccessibilityRole::Header) && n.name == "许哥")
                && nodes(a)
                    .iter()
                    .any(|n| n.role == Some(AccessibilityRole::Dialog) && n.name == "许哥")
                && named(a, "许哥的音量").is_some()
        });

        // Named close button closes the volume sheet on both iOS and Android.
        app.tap("role:button[关闭]");
        until(&mut app, "volume sheet closed by button", |a| {
            named(a, "许哥的音量").is_none()
        });
    });
}

/// Losing server A, and then leaving it, while B is online closes nothing
/// of B's: its chat stays open and goes on. A's chat goes with A.
#[test]
fn losing_or_leaving_one_server_keeps_another_online_servers_chat() {
    let Some(_one) = own_app() else { return };
    let (hangzhou, _) = server("杭州");
    let (weekend, _) = server("周末车队");
    let pipe = Pipe::to(&hangzhou);
    let dirs = tempfile::tempdir().unwrap();
    let peer_a = Peer::join(&dirs.path().join("a"), &hangzhou, "阿岚", 0, false);
    let peer_b = Peer::join(&dirs.path().join("b"), &weekend, "小周", 0, false);
    let mut app = enter(Os::Android, &dirs.path().join("me"), &pipe.link);
    peer_a.say("杭州在聊");
    open_chat(&mut app);
    said(&mut app, "杭州在聊");
    to_channels(&mut app);
    add_server(&mut app, &weekend);
    until(&mut app, "online on 周末车队", |a| {
        online_on(a, "周末车队")
    });
    peer_b.say("车队在聊");
    open_chat(&mut app);
    said(&mut app, "车队在聊");

    // 杭州 is lost while the chat of 周末车队 is open.
    pipe.cut(true);
    until(&mut app, "杭州 lost", |_| !peer_a.sees_name("林舟"));
    // Past the grace, for which the app hides a drop.
    let lost = std::time::Instant::now();
    while lost.elapsed() < Duration::from_millis(1500) {
        app.tick(10);
        assert!(
            app.count("id:page-chat") == 1 && app.screen().shows("车队在聊"),
            "周末车队's chat closed {:?} after the loss",
            lost.elapsed()
        );
    }
    peer_b.say("还在吗");
    said(&mut app, "还在吗");
    assert!(!app.screen().shows("杭州在聊"));
    to_channels(&mut app);
    until(&mut app, "杭州 marked", |a| {
        server_row(a, "杭州").as_deref() == Some("杭州，正在重连")
    });

    pipe.resume();
    pick_server(&mut app, "杭州");
    until(&mut app, "杭州 back", |a| online_on(a, "杭州"));
    disconnect(&mut app, "杭州");
    // Its card offers 加入, and no channel to open its chat from.
    until(&mut app, "杭州, left", |a| named(a, "加入").is_some());
    assert!(!has(&app, AccessibilityRole::Button, "大厅"));

    pick_server(&mut app, "周末车队");
    until(&mut app, "back on 周末车队", |a| {
        online_on(a, "周末车队")
    });
    open_chat(&mut app);
    said(&mut app, "还在吗");
    said(&mut app, "车队在聊");
}

/// The root shows `server` online: its mark on the rail is selected, and
/// its card shows the channels with no 加入.
fn online_on(app: &Headless, server: &str) -> bool {
    let prefix = format!("{server}，");
    nodes(app)
        .iter()
        .any(|n| n.selected && (n.name == server || n.name.starts_with(&prefix)))
        && nodes(app)
            .iter()
            .any(|n| n.name == "大厅" || n.name.starts_with("大厅，"))
        && named(app, "加入").is_none()
}

fn has(app: &Headless, role: AccessibilityRole, name: &str) -> bool {
    nodes(app)
        .iter()
        .any(|n| n.role == Some(role) && n.name == name)
}

/// The device opens once a server is online, and the system asks for the
/// microphone when it first opens. So a new user meets the prompt on the
/// first join, never at the first launch; a saved server opens the device
/// at launch, as on the desktop.
#[test]
fn a_new_user_s_microphone_opens_on_the_first_join() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let system = System::default();
        let mut app = start_on(os, &dir.join("me"), system.media(os));
        // The first page shows after the core's first step, which hands
        // the media any device it opens before it reports the servers.
        app.wait_id("role:button[加入]");
        assert_eq!(system.opens(), 0, "{os:?}: opened at launch");
        welcome(&mut app, &link);
        until(&mut app, "the device open", |_| system.opens() == 1);
    });
}

/// A denied microphone shows why in the call bar and the settings, which
/// lead to the system's; the user still hears the room.
#[test]
fn a_denied_microphone_shows_why_and_the_room_plays_on() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let _peer = Peer::join(&dir.join("a"), &link, "阿岚", 0, true);
        let system = System::default();
        let mut app = start_on(os, &dir.join("me"), system.media(os));
        welcome(&mut app, &link);
        system.say(AudioEvent::Microphone { allowed: false });
        until(&mut app, "the reason in the dock", |a| {
            call_line(a).starts_with("大厅，未允许使用麦克风")
                && named(a, "阿岚，正在说话").is_some()
        });
        open_my_channel(&mut app);
        until(&mut app, "the reason in the call bar", |a| {
            has(a, AccessibilityRole::Button, "未允许使用麦克风") && named(a, "离开语音").is_some()
        });
        assert_eq!(pressed(&app, "未允许使用麦克风"), None, "{os:?}: no toggle");

        app.tap("id:mic");
        until(&mut app, "the settings with the way out", |a| {
            has(a, AccessibilityRole::Switch, "降噪")
                && has(a, AccessibilityRole::Button, "打开系统设置")
        });
        app.wait_id("id:guide-cursor");
        points_to(&app, "role:button[打开系统设置]");
        app.clear_commands();
        app.tap("role:button[打开系统设置]");
        until(&mut app, "the system's settings", |a| {
            a.screen()
                .commands()
                .iter()
                .any(|(_, c)| matches!(c, nsh_core::Command::OpenAppSettings { .. }))
        });

        system.say(AudioEvent::Microphone { allowed: true });
        until(&mut app, "the reason gone", |a| {
            named(a, "未允许使用麦克风").is_none() && named(a, "打开系统设置").is_none()
        });
        app.wait_id("id:guide-cursor");
        assert_eq!(app.count("id:guide-cursor"), 1);
    });
}

/// A system that does not open Howl's page in its settings gets a line
/// that says so.
#[test]
fn a_system_that_does_not_open_its_settings_says_so() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let system = System::default();
        let device = Device {
            media: system.media(os),
            app_settings: false,
            ..Device::default()
        };
        let mut app = boot(os, &dir.join("me"), device);
        welcome(&mut app, &link);
        open_my_channel(&mut app);
        system.say(AudioEvent::Microphone { allowed: false });
        until(&mut app, "the reason in the call bar", |a| {
            has(a, AccessibilityRole::Button, "未允许使用麦克风")
        });
        app.tap("id:mic");
        until(&mut app, "the way to the system's settings", |a| {
            has(a, AccessibilityRole::Button, "打开系统设置")
        });
        assert!(!has(&app, AccessibilityRole::Alert, "无法打开系统设置"));
        app.tap("role:button[打开系统设置]");
        until(&mut app, "why the settings stayed shut", |a| {
            has(a, AccessibilityRole::Alert, "无法打开系统设置")
        });
    });
}

/// The voice settings offer noise suppression, echo cancellation and no
/// device, though the system lists several: the phone follows the system's
/// route.
#[test]
fn voice_settings_offer_noise_suppression_echo_cancellation_and_no_device() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let system = System::default();
        let mut app = start_on(os, &dir.join("me"), system.media(os));
        welcome(&mut app, &link);
        open_setting(&mut app, "settings-voice");
        until(&mut app, "noise suppression on", |a| {
            named(a, "降噪").map(|n| (n.role, n.checked))
                == Some((Some(AccessibilityRole::Switch), Some(Checked::True)))
        });
        for picker in ["输入设备", "输出设备", "音频设备"] {
            assert!(named(&app, picker).is_none(), "{os:?}: {picker}");
        }
        app.tap("role:switch[降噪]");
        until(&mut app, "noise suppression off", |a| {
            named(a, "降噪").and_then(|n| n.checked) == Some(Checked::False)
        });
        assert_eq!(
            named(&app, "回声消除").map(|n| (n.role, n.checked)),
            Some((Some(AccessibilityRole::Switch), Some(Checked::True))),
            "{os:?}"
        );
        app.tap("role:switch[回声消除]");
        until(&mut app, "echo cancellation off", |a| {
            named(a, "回声消除").and_then(|n| n.checked) == Some(Checked::False)
        });
    });
}

/// While a phone call or Siri holds the audio, the call stays and says
/// so; voice comes back with the system's audio.
#[test]
fn an_interruption_keeps_the_call_and_says_why() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let system = System::default();
        let mut app = start_on(os, &dir.join("me"), system.media(os));
        welcome(&mut app, &link);
        until(&mut app, "the call", |a| {
            call_line(a).starts_with("大厅，杭州")
        });
        system.say(AudioEvent::Failed(AudioError::Interrupted));
        until(&mut app, "the reason in the dock", |a| {
            call_line(a).starts_with("大厅，系统正在使用音频")
        });
        open_my_channel(&mut app);
        until(&mut app, "the reason", |a| {
            has(a, AccessibilityRole::Button, "系统正在使用音频") && named(a, "离开语音").is_some()
        });
        system.say(System::running());
        until(&mut app, "voice back", |a| {
            named(a, "系统正在使用音频").is_none()
                && has(a, AccessibilityRole::Button, "闭麦")
                && in_channel(a, "大厅")
        });
    });
}

/// The app asks the system for the microphone each time a call wants it:
/// a join, a join again after 离开, a saved server's reconnect at launch.
/// With no activity in front to ask from, it asks again once in front.
/// Without a call it never asks.
#[test]
fn a_call_asks_for_the_microphone_each_time_it_starts() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let Some(_one) = own_app() else { return };
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            howl_mobile::set_mic_hook(None);
        }
    }
    let _reset = Reset;
    let asks = Arc::new(AtomicUsize::new(0));
    // The answer to the next ask: the first at launch finds no activity.
    let unasked_at = Arc::new(AtomicUsize::new(usize::MAX));
    let (seen, unasked) = (Arc::clone(&asks), Arc::clone(&unasked_at));
    howl_mobile::set_mic_hook(Some(Box::new(move || -> MicAsk {
        let answer = if seen.fetch_add(1, SeqCst) + 1 == unasked.load(SeqCst) {
            howl_mobile::MicAnswer::Unasked
        } else {
            howl_mobile::MicAnswer::Granted
        };
        Box::pin(std::future::ready(answer))
    })));
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let system = System::default();
    let mut app = start_on(
        Os::Android,
        &dirs.path().join("me"),
        system.media(Os::Android),
    );
    app.wait_id("role:button[加入]");
    assert_eq!(asks.load(SeqCst), 0, "asked with no call");
    welcome(&mut app, &link);
    until(&mut app, "the ask on join", |_| asks.load(SeqCst) == 1);
    disconnect(&mut app, "杭州");
    pick_server(&mut app, "杭州");
    app.wait_id("role:button[加入]");
    app.tap("role:button[加入]");
    until(&mut app, "back in call", |a| a.count("id:dock-place") == 1);
    until(&mut app, "the ask on the join again", |_| {
        asks.load(SeqCst) == 2
    });
    drop(app);

    unasked_at.store(3, SeqCst);
    let mut app = start_on(
        Os::Android,
        &dirs.path().join("me"),
        system.media(Os::Android),
    );
    until(&mut app, "the ask on the reconnect", |_| {
        asks.load(SeqCst) == 3
    });
    to_servers(&mut app);
    until(&mut app, "in call", |a| {
        server_row(a, "杭州").as_deref() == Some("杭州，你在大厅")
    });
    app.tick(200);
    assert_eq!(
        asks.load(SeqCst),
        3,
        "asked again before the app came back to the front"
    );
    app.set_environment("back", |e| e.lifecycle = Lifecycle::Background)
        .unwrap();
    app.set_environment("front", |e| e.lifecycle = Lifecycle::Active)
        .unwrap();
    until(&mut app, "the ask in front", |_| asks.load(SeqCst) == 4);
    app.set_environment("back again", |e| e.lifecycle = Lifecycle::Background)
        .unwrap();
    app.set_environment("front again", |e| e.lifecycle = Lifecycle::Active)
        .unwrap();
    app.tick(200);
    assert_eq!(asks.load(SeqCst), 4, "asked again with an answer");
}

/// The system's microphone prompt, open until the test answers it.
#[derive(Clone, Default)]
struct Prompt(Arc<Mutex<(Option<howl_mobile::MicAnswer>, Option<std::task::Waker>)>>);

impl Prompt {
    fn shown(&self) -> impl std::future::Future<Output = howl_mobile::MicAnswer> + use<> {
        let prompt = self.0.clone();
        std::future::poll_fn(move |cx| {
            let mut p = prompt.lock().unwrap();
            match p.0.take() {
                Some(answer) => std::task::Poll::Ready(answer),
                None => {
                    p.1 = Some(cx.waker().clone());
                    std::task::Poll::Pending
                }
            }
        })
    }

    fn answer(&self, answer: howl_mobile::MicAnswer) {
        let mut p = self.0.lock().unwrap();
        p.0 = Some(answer);
        if let Some(waker) = p.1.take() {
            waker.wake();
        }
    }
}

/// A removal of the server the user confirms goes through, though the
/// channel list that asked changed while the question showed: a message
/// came and its channel's row marks it.
#[test]
fn a_removal_confirmed_after_the_bar_changed_forgets_the_server() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let xu = Peer::join(&dir.join("xu"), &link, "老许", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        until(&mut app, "老许", |a| named(a, "老许").is_some());
        app.answer_dialogs_myself();
        server_menu(&mut app, "移除服务器");
        until(&mut app, "the question", |a| a.pending_dialog().is_some());
        xu.say("在吗");
        until(&mut app, "the message marked", |a| {
            named(a, "大厅，有新消息").is_some()
        });
        app.answer_dialog(DialogAnswer::Press("移除服务器".into()))
            .unwrap();
        until(&mut app, "the server gone", |a| {
            named(a, "老许").is_none() && named(a, "大厅").is_none()
        });
    });
}

/// The prompt's answer counts however the call and the app changed while
/// it showed: one that came with no activity to ask from leads to a new
/// ask once the app is back in front.
#[test]
fn a_late_answer_to_the_microphone_still_counts() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let Some(_one) = own_app() else { return };
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            howl_mobile::set_mic_hook(None);
        }
    }
    let _reset = Reset;
    let asks = Arc::new(AtomicUsize::new(0));
    let prompt = Prompt::default();
    let (seen, shown) = (Arc::clone(&asks), prompt.clone());
    howl_mobile::set_mic_hook(Some(Box::new(move || -> MicAsk {
        if seen.fetch_add(1, SeqCst) == 0 {
            Box::pin(shown.shown())
        } else {
            Box::pin(std::future::ready(howl_mobile::MicAnswer::Granted))
        }
    })));
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let system = System::default();
    let mut app = start_on(
        Os::Android,
        &dirs.path().join("me"),
        system.media(Os::Android),
    );
    welcome(&mut app, &link);
    until(&mut app, "the ask on join", |_| asks.load(SeqCst) == 1);
    // The prompt takes the app out of front and back while it shows.
    app.set_environment("prompt over the app", |e| {
        e.lifecycle = Lifecycle::Background
    })
    .unwrap();
    app.set_environment("prompt gone", |e| e.lifecycle = Lifecycle::Active)
        .unwrap();
    prompt.answer(howl_mobile::MicAnswer::Unasked);
    app.settle();
    app.set_environment("back", |e| e.lifecycle = Lifecycle::Background)
        .unwrap();
    app.set_environment("front", |e| e.lifecycle = Lifecycle::Active)
        .unwrap();
    until(&mut app, "the ask in front", |_| asks.load(SeqCst) == 2);
}

/// 提示音 in settings, as on the desktop: off, a mute plays nothing; on,
/// it plays its cue again.
#[test]
fn the_cue_switch_silences_the_cues() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let system = System::default();
        let mut app = start_on(os, &dir.join("me"), system.media(os));
        welcome(&mut app, &link);
        until(&mut app, "the join cue", |_| system.cues() == [Cue::Join]);
        open_setting(&mut app, "settings-notifications");
        let checked = |a: &Headless| named(a, "提示音").and_then(|n| n.checked);
        until(&mut app, "提示音 on", |a| {
            checked(a) == Some(Checked::True)
        });
        app.tap("role:switch[提示音]");
        until(&mut app, "提示音 off", |a| {
            checked(a) == Some(Checked::False)
        });
        open_my_channel(&mut app);
        app.tap("role:button[闭麦]");
        until(&mut app, "muted", |a| named(a, "取消闭麦").is_some());
        app.tick(200);
        assert_eq!(system.cues(), [Cue::Join], "{os:?}: a cue with 提示音 off");
        open_setting(&mut app, "settings-notifications");
        app.tap("role:switch[提示音]");
        until(&mut app, "提示音 on again", |a| {
            checked(a) == Some(Checked::True)
        });
        open_my_channel(&mut app);
        app.tap("role:button[取消闭麦]");
        until(&mut app, "the cue of unmuting", |_| {
            system.cues() == [Cue::Join, Cue::Unmute]
        });
    });
}

/// In push-to-talk mode, an audio problem takes the slot before 按住说话,
/// and clearing the problem brings 按住说话 back.
#[test]
fn an_audio_problem_replaces_hold_to_talk_until_cleared() {
    let Some(_one) = own_app() else { return };
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let system = System::default();
    let mut app = start_on(
        Os::Android,
        &dirs.path().join("me"),
        system.media(Os::Android),
    );
    welcome(&mut app, &link);
    open_setting(&mut app, "settings-voice");
    app.tap("role:radio[按键说话]");
    until(&mut app, "ptt selected", |a| {
        named(a, "按键说话").and_then(|n| n.checked) == Some(Checked::True)
    });
    open_my_channel(&mut app);
    until(&mut app, "hold to talk shown", |a| {
        pressed(a, "按住说话") == Some(Checked::False)
    });
    system.say(AudioEvent::Microphone { allowed: false });
    until(&mut app, "reason replaces hold to talk", |a| {
        has(a, AccessibilityRole::Button, "未允许使用麦克风") && named(a, "按住说话").is_none()
    });
    system.say(AudioEvent::Microphone { allowed: true });
    until(&mut app, "hold to talk restored", |a| {
        named(a, "未允许使用麦克风").is_none() && pressed(a, "按住说话") == Some(Checked::False)
    });
}

/// Media that hears this user speak all along.
struct Speaks;

impl Media for Speaks {
    fn speaking(&mut self, report: &mut dyn FnMut(u32, bool)) {
        // Speaker 0 is the core's own microphone.
        report(0, true);
    }
}

/// With another server in view, the dock and the floating window still
/// follow the call's: the window says this user speaks there, and the
/// dock's line counts down to that server's retry.
#[test]
fn the_dock_follows_the_call_while_another_server_is_in_view() {
    let Some(_one) = own_app() else { return };
    let (hangzhou, _) = server("杭州");
    let (weekend, _) = server("周末车队");
    let pipe = Pipe::to(&hangzhou);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start_on(Os::Android, &dirs.path().join("me"), Box::new(Speaks));
    welcome(&mut app, &pipe.link);
    add_server(&mut app, &weekend);
    until(&mut app, "in 周末车队", |a| online_on(a, "周末车队"));
    disconnect(&mut app, "周末车队");
    until(&mut app, "周末车队 off", |a| {
        server_row(a, "周末车队").as_deref() == Some("周末车队，已离开")
    });
    take_call(&mut app, "杭州");
    until(&mut app, "the call back in 杭州", |a| {
        a.count("id:dock-place") == 1
    });
    pick_server(&mut app, "周末车队");
    until(&mut app, "viewing off 周末车队", |a| {
        named(a, "加入").is_some()
    });

    until(&mut app, "the window says this user speaks", |a| {
        a.screen()
            .accessibility(Some("id:float"))
            .ok()
            .flatten()
            .is_some_and(|n| n.name.starts_with("林舟 正在说话"))
    });

    let left = |a: &Headless| -> Option<u64> {
        let line = call_line(a);
        line.strip_suffix(" s")?.rsplit('，').next()?.parse().ok()
    };
    pipe.cut(true);
    until(&mut app, "a wait of 4 s or more", |a| {
        left(a).is_some_and(|s| s >= 4)
    });
    let before = left(&app).unwrap();
    until(&mut app, "the dock counts down", |a| {
        left(a).is_some_and(|s| s < before)
    });
}

/// While no one speaks, the floating window shows this user's face but
/// never says that they speak.
#[test]
fn the_window_says_speaking_only_of_one_who_speaks() {
    let Some(_one) = own_app() else { return };
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(Os::Android, &dirs.path().join("me"));
    welcome(&mut app, &link);
    open_my_channel(&mut app);
    to_servers(&mut app);
    let label = |a: &Headless| {
        a.screen()
            .accessibility(Some("id:float"))
            .ok()
            .flatten()
            .map(|n| n.name)
    };
    until(&mut app, "the window names this user", |a| {
        label(a).is_some_and(|n| n.starts_with("林舟，"))
    });
    let said = label(&app).unwrap();
    assert!(!said.contains("正在说话"), "{said}");
}

/// A finger that went down on 按住说话 just before the app left the front
/// talks neither then nor once a hold would have lasted.
#[test]
fn a_hold_cut_short_by_the_back_never_talks() {
    let Some(_one) = own_app() else { return };
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(Os::Android, &dirs.path().join("me"));
    welcome(&mut app, &link);
    open_setting(&mut app, "settings-voice");
    app.tap("role:radio[按键说话]");
    until(&mut app, "ptt selected", |a| {
        named(a, "按键说话").and_then(|n| n.checked) == Some(Checked::True)
    });
    open_my_channel(&mut app);
    until(&mut app, "hold to talk shown", |a| {
        pressed(a, "按住说话") == Some(Checked::False)
    });
    let still = point(px(0.0), px(0.0));
    app.drag_and_hold("id:mic", still, DragOptions::default().hold(Duration::ZERO))
        .unwrap();
    let away = |e: &mut Environment| e.lifecycle = Lifecycle::Background;
    app.set_environment("background", away).unwrap();
    app.tick(400);
    app.set_environment("active", |e| e.lifecycle = Lifecycle::Active)
        .unwrap();
    app.tick(100);
    assert_eq!(pressed(&app, "按住说话"), Some(Checked::False));
}

/// In 按键说话 the talk lasts as long as the finger is down, wherever it
/// drifts, and the drift does not pull the call bar's panel open. A short
/// tap still mutes, also after a talk that drifted. Another finger on the
/// screen does not hold the talk. In 语音激活 a pull that starts on the key
/// still opens the panel.
#[test]
fn a_drift_of_the_finger_keeps_the_talk() {
    both_room(|os, mut app, _, _| {
        open_setting(&mut app, "settings-voice");
        app.tap("role:radio[按键说话]");
        until(&mut app, "ptt selected", |a| {
            named(a, "按键说话").and_then(|n| n.checked) == Some(Checked::True)
        });
        open_my_channel(&mut app);
        until(&mut app, "hold to talk shown", |a| {
            pressed(a, "按住说话") == Some(Checked::False)
        });
        for drift in [point(px(0.0), px(-120.0)), point(px(90.0), px(20.0))] {
            let hold = DragOptions::default().hold(Duration::from_millis(400));
            app.drag_and_hold("id:mic", drift, hold).unwrap();
            app.tick(300);
            assert_eq!(pressed(&app, "按住说话"), Some(Checked::True), "{os:?}");
            app.drop_held().unwrap();
            until(&mut app, "the talk over", |a| {
                pressed(a, "按住说话") == Some(Checked::False)
            });
            assert!(named(&app, "降噪").is_none(), "{os:?}: the panel opened");
        }
        let down = |id, target: &str| {
            let target = target.to_owned();
            let position = None;
            TouchPointer::new(id, vec![TouchAction::Down { target, position }])
        };
        app.touch(&[down(1, "id:mic"), down(2, "id:open-chat")])
            .unwrap();
        until(&mut app, "talking", |a| {
            pressed(a, "按住说话") == Some(Checked::True)
        });
        app.touch(&[TouchPointer::new(1, vec![TouchAction::Up])])
            .unwrap();
        until(&mut app, "the key's own finger lifted", |a| {
            pressed(a, "按住说话") == Some(Checked::False)
        });
        app.touch(&[TouchPointer::new(2, vec![TouchAction::Up])])
            .unwrap();
        app.tap("id:mic");
        until(&mut app, "muted by a tap", |a| {
            pressed(a, "取消闭麦") == Some(Checked::True)
        });
        app.tap("id:mic");
        until(&mut app, "hold to talk again", |a| {
            pressed(a, "按住说话") == Some(Checked::False)
        });

        open_setting(&mut app, "settings-voice");
        app.tap("role:radio[语音激活]");
        open_my_channel(&mut app);
        until(&mut app, "the mute key", |a| pressed(a, "闭麦").is_some());
        app.drag("id:mic", point(px(0.0), px(-64.0)), DragOptions::default())
            .unwrap();
        until(&mut app, "the panel", |a| named(a, "降噪").is_some());
        assert_eq!(pressed(&app, "闭麦"), Some(Checked::False), "{os:?}");
    });
}

/// The channel tree leads to the room page, with its cards and the call
/// bar, and back; the dock and the floating window show only on the
/// root, so 通知, 设置 and its pages show neither. 断开连接 on the
/// rail ends the call with the link, and the server says 已离开.
#[test]
fn the_root_leads_to_the_room_and_back_and_leaving_shows_the_tree() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let _xu = Peer::join(&dir.join("xu"), &link, "老许", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        let count = |a: &Headless, id: &str| a.count(id);
        to_servers(&mut app);
        until(&mut app, "the server's line", |a| {
            server_row(a, "杭州").as_deref() == Some("杭州，你在大厅")
        });
        open_my_channel(&mut app);
        until(&mut app, "老许's card", |a| count(a, "id:card") == 2);
        assert_eq!(count(&app, "id:call"), 1, "{os:?}: the call bar");
        assert_eq!(count(&app, "id:float"), 0, "{os:?}: no float on the room");
        assert_eq!(count(&app, "id:dock"), 0, "{os:?}: no dock on the room");
        app.back().unwrap();
        app.wait_gone("id:page-channel");
        assert_eq!(count(&app, "id:page-home"), 1, "{os:?}");
        to_channels(&mut app);
        until(&mut app, "the float on the root", |a| {
            count(a, "id:float") == 1
        });
        app.tap("id:dock-inbox");
        app.wait_id("id:page-inbox");
        until(&mut app, "通知 with no dock and no float", |a| {
            count(a, "id:dock") == 0 && count(a, "id:float") == 0
        });
        open_settings(&mut app);
        until(&mut app, "设置 with no dock and no float", |a| {
            count(a, "id:dock") == 0 && count(a, "id:float") == 0
        });
        app.tap("id:settings-voice");
        app.wait_id("id:page-settings-voice");
        until(&mut app, "语音 with no dock and no float", |a| {
            count(a, "id:dock") == 0 && count(a, "id:float") == 0
        });
        disconnect(&mut app, "杭州");
        until(&mut app, "the tree, the server left", |a| {
            PAGES.iter().all(|p| count(a, p) == 0)
                && count(a, "id:float") == 0
                && count(a, "id:dock-place") == 0
                && named(a, "加入").is_some()
        });
        to_servers(&mut app);
        until(&mut app, "the server's line", |a| {
            server_row(a, "杭州").as_deref() == Some("杭州，已离开")
        });
    });
}

/// Two shares in one channel: a watch of one ends the watch of the other.
#[test]
fn one_share_is_watched_at_a_time() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let _xu = Peer::sharing(&dir.join("xu"), &link, "老许", 0);
        let _lan = Peer::sharing(&dir.join("lan"), &link, "阿岚", 0);
        let mut app = launch(os, &dir.join("me"), Some(FakeVideo::phone()));
        welcome(&mut app, &link);
        open_my_channel(&mut app);
        let count = |a: &Headless, id: &str| a.count(id);
        until(&mut app, "two tiles", |a| count(a, "id:share-tile") == 2);
        app.tap("id:watch >> nth=0");
        app.wait_id("id:page-watch");
        to_tile(&mut app);
        until(&mut app, "one watched", |a| {
            count(a, "id:share-view") == 1 && count(a, "id:watch") == 1
        });
        let first = app.screen().id("id:share-view").unwrap();
        app.tap("id:watch");
        app.wait_id("id:page-watch");
        to_tile(&mut app);
        until(&mut app, "the other watched", |a| {
            count(a, "id:share-view") == 1
                && count(a, "id:watch") == 1
                && a.screen().id("id:share-view").ok() != Some(first)
        });
    });
}

/// A person's row in the tree grows by a line for the game they play, as
/// wide as the row: under LIVE and the mark, which keep their place along
/// it, and LIVE takes the same taps. The game's icon leads the line.
#[test]
fn a_game_has_a_line_of_its_own_in_the_tree() {
    both_os(|os, dir| {
        let l = &howl_ui::theme::PHONE;
        let (link, _) = server("杭州");
        let xu = Peer::sharing_on(&dir.join("xu"), &link, "老许", 0, FakeVideo::phone());
        xu.client.act(Action::SetMuted(true));
        let mut app = launch(os, &dir.join("me"), Some(FakeVideo::phone()));
        welcome(&mut app, &link);
        let alone = "role:button[老许，已闭麦]".to_owned();
        let still =
            |row: &str| ["text:老许", "id:live", "id:mic-off"].map(|s| format!("{row} >> {s}"));
        until(&mut app, "老许 in the tree", |a| {
            still(&alone).iter().all(|s| a.count(s) == 1)
        });
        let across = |a: &Headless, row: &str| {
            still(row).map(|s| {
                let (x, _, width, _) = place(a, &s);
                (x, width)
            })
        };
        let before = across(&app, &alone);
        let one = if os == Os::Ios { l.row } else { l.material_row };
        assert_eq!(place(&app, &alone).3, one, "{os:?}: one line");

        let long = "Warhammer 40,000: Space Marine 2 Anniversary Edition";
        xu.client.act(Action::SetShareGame(true));
        let pictured = with_art(Game::new(2183900, long, None).unwrap(), 1);
        xu.client.act(Action::SetPlaying(Some(pictured)));
        let person = format!("role:button[老许，已闭麦，正在玩 {long}]");
        let game = format!("{person} >> id:game");
        let icon = format!("{game} >> id:game-art");
        until(&mut app, "the game with its icon", |a| a.count(&icon) == 1);
        app.settle();
        assert_eq!(across(&app, &person), before, "{os:?}: along the row");
        let (left, top, wide, high) = place(&app, &person);
        assert_eq!(high, 56.0, "{os:?}: two lines");
        let (x, y, width, line) = place(&app, &game);
        assert_eq!(x, before[0].0, "{os:?}: under the name's start");
        assert_eq!(x + width, left + wide - l.channel_row_x, "{os:?}");
        for s in ["text:老许", "id:mic-off", "id:live >> text:直播"] {
            let (_, over, _, h) = place(&app, &format!("{person} >> {s}"));
            assert!(over >= top && over + h <= y, "{os:?}: {s} over the game");
        }
        assert!(y + line <= top + high, "{os:?}: in the row");
        let side = l.game_icon;
        let middle = y + (line - side) / 2.0;
        assert_eq!(place(&app, &icon), (x, middle, side, side), "{os:?}");
        let (named, _, room, _) = place(&app, &format!("{game} >> text:{long}"));
        assert_eq!(named, x + side + 6.0, "{os:?}: the name after the icon");
        assert!(named + room <= x + width, "{os:?}: cut at the row's end");

        // The first launch's guide lies over the tree.
        app.tap("id:guide-skip");
        app.wait_gone("id:guide");
        watch_from_list(&mut app, "观看老许的窗口");
        until(&mut app, "the watch", |a| a.count("id:share-view") == 1);
        xu.client.act(Action::SetPlaying(None));
        to_channels(&mut app);
        until(&mut app, "one line again", |a| {
            a.count(&alone) == 1 && place(a, &alone).3 == one
        });
    });
}

/// The tile of a share this user does not watch: its picture fills it,
/// however the share is shaped, with the sharer where the watched tile
/// names them, the game under the name, and 观看 beside both. A device
/// that gives no picture leaves the sharer and what they share on the
/// tile's color, with the game and 观看 where a picture has them. One read
/// says the share and the game.
#[test]
fn a_share_shows_its_picture_and_the_game_before_it_is_watched() {
    both_os(|os, dir| {
        let long = "战锤40K：星际战士2，一个比这张卡片还要长得多得多得多的名字";
        let mut keys = Vec::new();
        for (n, video) in [
            FakeVideo::phone().with_still(270, 480),
            FakeVideo::phone().without_still(),
        ]
        .into_iter()
        .enumerate()
        {
            let pictured = n == 0;
            let dir = dir.join(n.to_string());
            let (link, _) = server("杭州");
            let xu = Peer::sharing_on(&dir.join("xu"), &link, "老许", 0, video);
            let mut app = launch(os, &dir.join("me"), Some(FakeVideo::phone()));
            welcome(&mut app, &link);
            open_my_channel(&mut app);
            until(&mut app, "the tile", |a| {
                a.count("id:share-tile") == 1
                    && a.count("id:share-still") == usize::from(pictured)
                    && named(a, "老许 正在共享窗口").is_some()
            });
            assert_eq!(app.count("id:share-game"), 0, "{os:?}: no game");
            let tile = place(&app, "id:share-tile");
            if pictured {
                assert_eq!(place(&app, "id:share-still"), tile, "{os:?}");
            }

            xu.client.act(Action::SetShareGame(true));
            xu.client.act(Action::SetPlaying(Game::new(
                2183900,
                "Warhammer 40,000: Space Marine 2",
                Some(long),
            )));
            let label = format!("老许 正在共享窗口，正在玩 {long}");
            until(&mut app, "the game", |a| {
                a.count("id:share-game") == 1 && named(a, &label).is_some()
            });
            assert_eq!(place(&app, "id:share-tile"), tile, "{os:?}: no higher");
            let within = |s: &str| {
                let (x, y, w, h) = place(&app, &format!("id:share-tile >> {s}"));
                assert!(
                    x >= tile.0 && y >= tile.1 && x + w <= tile.0 + tile.2,
                    "{os:?}: {s} in the tile"
                );
                assert!(y + h <= tile.1 + tile.3, "{os:?}: {s} in the tile");
                (x, y, w, h)
            };
            let name = if pictured {
                within("text:老许")
            } else {
                within("text:老许 正在共享窗口")
            };
            let (game, watch) = (within("id:share-game"), within("id:watch"));
            assert!(name.1 + name.3 <= game.1, "{os:?}: the game under it");
            assert!(game.0 + game.2 <= watch.0, "{os:?}: 观看 beside it");
            keys.push(watch);

            app.tap("id:watch");
            until(&mut app, "the share", |a| {
                a.count("id:share-view") == 1 && a.count("id:share-still") == 0
            });
        }
        assert_eq!(keys[0], keys[1], "{os:?}: a picture moves no 观看");
    });
}

/// 音频设置 on the room page opens 降噪, 回声消除 and the devices. A device
/// row opens the system's menu, 跟随系统 first with the system's pick,
/// the chosen device checked, and a choice sets the device. Turning
/// 回声消除 off, then on, opens the audio again each time on the same
/// devices. On Android the output chosen carries the microphone, so one
/// 音频设备 row offers the outputs and no row offers a microphone apart.
#[test]
fn the_audio_panel_opens_a_device_menu() {
    let Some(_one) = own_app() else { return };
    let device = |uid: &str| Some(uid.to_owned());
    for (os, row, menu, default, other, devices) in [
        (
            Os::Ios,
            "输入设备",
            "id:input-device",
            "mic",
            "headset-mic",
            (device("headset-mic"), None),
        ),
        (
            Os::Android,
            "音频设备",
            "id:output-device",
            "speaker",
            "headset",
            (None, device("headset")),
        ),
    ] {
        let (link, _) = server("杭州");
        let dirs = tempfile::tempdir().unwrap();
        let system = System::default();
        let mut app = start_on(os, &dirs.path().join("me"), system.media(os));
        let menus = Menus::keep(&mut app);
        welcome(&mut app, &link);
        open_my_channel(&mut app);
        assert!(named(&app, "降噪").is_none(), "{os:?}: closed at first");
        app.tap("id:call-handle");
        let following = format!("{row}，跟随系统（{default}）");
        until(&mut app, "the panel", |a| {
            named(a, "降噪").map(|n| n.role) == Some(Some(AccessibilityRole::Switch))
                && menus.label(a, menu) == Some(following.clone())
        });
        assert_eq!(
            named(&app, "回声消除").map(|n| (n.role, n.checked)),
            Some((Some(AccessibilityRole::Switch), Some(Checked::True))),
            "{os:?}"
        );
        let apart = [
            ("id:input-device", "输入设备，跟随系统（mic）"),
            ("id:output-device", "输出设备，跟随系统（speaker）"),
        ];
        for (key, name) in apart {
            let shown = menus.label(&app, key).as_deref() == Some(name);
            assert_eq!(shown, os == Os::Ios, "{os:?}: {name}");
        }
        let items = menus.of(&app, menu);
        let system_pick = format!("跟随系统（{default}）");
        assert_eq!(
            labels(&items).first(),
            Some(&system_pick.as_str()),
            "{os:?}"
        );
        assert_eq!(checked(&items), [system_pick.as_str()], "{os:?}");
        assert!(labels(&items).contains(&other), "{os:?}: {items:?}");
        let chosen = items.iter().find(|i| i.label == other).unwrap();
        choose(&mut app, menu, &chosen.id.clone());
        until(&mut app, "the choice", |a| {
            menus.label(a, menu) == Some(format!("{row}，{other}"))
                && checked(&menus.of(a, menu)) == [other]
        });
        let chosen = |cancel_echo| Choice {
            input: devices.0.clone(),
            output: devices.1.clone(),
            cancel_echo,
        };
        until(&mut app, "the audio open on the device", |_| {
            system.choice() == Some(chosen(true))
        });
        for (on, shown) in [(false, Checked::False), (true, Checked::True)] {
            app.tap("role:switch[回声消除]");
            until(&mut app, "the audio open again", |a| {
                named(a, "回声消除").and_then(|n| n.checked) == Some(shown)
                    && system.choice() == Some(chosen(on))
            });
        }
        app.back().unwrap();
        until(&mut app, "the sheet closed", |a| named(a, "降噪").is_none());
    }
}

/// The open audio panel ends inside the call bar's glass, with each
/// count of device rows the system's lists give it.
#[test]
fn the_open_audio_panel_fits_inside_the_call_bar() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let system = System::default();
        // Inputs apart from outputs, so either look shows two device rows.
        let mut app = start_on(os, &dir.join("me"), system.media_where(false));
        welcome(&mut app, &link);
        open_my_channel(&mut app);
        app.tap("id:call-handle");
        until(&mut app, "the panel", |a| named(a, "回声消除").is_some());
        let port = |uid: &str| AudioDevice {
            uid: uid.into(),
            name: DeviceName::Given(uid.into()),
            default: true,
            playback: howl_ui::core::AudioPlayback::Unknown,
        };
        for (inputs, outputs, rows) in [
            (vec![port("mic")], vec![port("speaker")], 2),
            (Vec::new(), vec![port("speaker")], 1),
            (Vec::new(), Vec::new(), 0),
        ] {
            system.say(AudioEvent::Devices { inputs, outputs });
            until(&mut app, "the device rows", |a| {
                a.count("id:input-device") + a.count("id:output-device") == rows
            });
            app.settle();
            let (_, top, _, height) = place(&app, "id:panel");
            let (_, glass_top, _, glass) = place(&app, "id:call-surface");
            let (end, glass_end) = (top + height, glass_top + glass);
            assert!(
                end <= glass_end,
                "{os:?}, {rows} device rows: the panel ends at {end}, the glass at {glass_end}"
            );
        }
    });
}

#[test]
fn hiding_the_bar_during_a_pull_discards_the_drag() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let mut app = start_on(os, &dir.join("me"), System::default().media(os));
        welcome(&mut app, &link);
        open_my_channel(&mut app);
        let closed = place(&app, "id:call");
        app.drag_and_hold(
            "id:call-handle",
            point(px(0.), px(-65.)),
            DragOptions::default(),
        )
        .unwrap();
        assert!(place(&app, "id:call-surface").3 > closed.3);
        app.set_environment("keyboard", |e| e.keyboard_height = px(300.))
            .unwrap();
        app.wait_gone("id:call");
        app.drop_held().unwrap();
        app.set_environment("dismiss keyboard", |e| e.keyboard_height = px(0.))
            .unwrap();
        app.wait_id("id:call");
        app.settle();
        assert_eq!(place(&app, "id:call-surface"), closed, "{os:?}");
        assert_eq!(app.count("id:call-handle"), 1);
        app.tap("id:call-handle");
        until(&mut app, "the panel reopens", |a| {
            named(a, "降噪").is_some()
        });
    });
}

#[test]
fn reversing_a_tap_keeps_the_glass_clipped_until_the_new_slide_ends() {
    use howl_ui::theme::PHONE;
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let mut config = engine(os, &dir.join("me"), Device::default());
        config.clock = nsh_core::time::Clock::manual(std::time::SystemTime::now());
        let mut app = Headless::start(config).unwrap();
        welcome(&mut app, &link);
        open_my_channel(&mut app);
        let closed = place(&app, "id:call").3;
        let handle = app.screen().id("id:call-handle").unwrap();
        let press = |app: &Headless| {
            app.engine().control().dispatch_event(
                handle,
                nsh_core::EventKind::Press,
                nsh_core::EventPayload::None,
            );
        };
        let ms = if os == Os::Ios {
            PHONE.panel_slide
        } else {
            PHONE.material_panel_slide
        } as u64;
        press(&app);
        app.tick(ms / 2);
        let full = place(&app, "id:call").3;
        assert!(full > closed, "{os:?}");
        press(&app);
        // The first transition has ended, but the reverse is still in flight.
        app.tick(ms * 3 / 4);
        assert_eq!(place(&app, "id:call").3, closed, "{os:?}");
        assert_eq!(place(&app, "id:call-surface").3, full, "{os:?}");
        assert!(bar_clipped(&app), "{os:?}");
        app.tick(ms / 2);
        assert_eq!(place(&app, "id:call-surface").3, closed, "{os:?}");
        assert!(!bar_clipped(&app), "{os:?}");
    });
}

fn bar_clipped(app: &Headless) -> bool {
    let clip = app.screen().id("id:call-clip").unwrap();
    app.screen()
        .layout_nodes()
        .iter()
        .any(|n| n.id == clip && n.clips)
}

#[test]
fn a_pull_on_the_call_bar_opens_and_closes_its_panel() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let system = System::default();
        let mut app = start_on(os, &dir.join("me"), system.media(os));
        welcome(&mut app, &link);
        open_my_channel(&mut app);
        assert!(named(&app, "降噪").is_none(), "{os:?}: closed at first");
        release_bar(&mut app, -64.);
        until(&mut app, "the panel", |a| named(a, "降噪").is_some());
        release_bar(&mut app, 64.);
        until(&mut app, "the panel gone", |a| named(a, "降噪").is_none());
        app.tap("id:call-handle");
        release_bar(&mut app, 1600.);
        assert!(named(&app, "降噪").is_none());
    });
}

fn release_bar(app: &mut Headless, dy: f32) {
    let clip = app.screen().id("id:call-clip").unwrap();
    let (_, top, _, height) = place(app, "id:call-clip");
    let (_, y, _, h) = place(app, "id:call");
    assert_eq!(top + height, y + h);
    app.drag_and_hold(
        "id:call-handle",
        point(px(0.), px(dy)),
        DragOptions::default(),
    )
    .unwrap();
    assert!(bar_clipped(app));
    let bar = app.screen().id("id:call").unwrap();
    let glass = app.screen().id("id:call-surface").unwrap();
    let full = place(app, "id:call-surface").3;
    let mut geometry = (h, full, true);
    let frames = Arc::new(Mutex::new(Vec::new()));
    let sampled = frames.clone();
    app.observe(move |_, batch| {
        let before = geometry;
        for item in &batch.items {
            match item {
                nsh_core::MountItem::Frame { id, frame } if *id == bar => {
                    geometry.0 = frame.size.height.0;
                }
                nsh_core::MountItem::Frame { id, frame } if *id == glass => {
                    geometry.1 = frame.size.height.0;
                }
                nsh_core::MountItem::ViewStyle { id, style } if *id == clip => {
                    geometry.2 = style.overflow_hidden;
                }
                _ => {}
            }
        }
        if geometry != before {
            sampled.lock().unwrap().push(geometry);
        }
    });
    app.drop_held().unwrap();
    until(app, "the resting shadow returns", |a| !bar_clipped(a));
    let frames = frames.lock().unwrap();
    // UIKit sizes the backdrop before the outgoing controls finish moving.
    // The release and spring both need the full surface behind a fixed clip.
    let (&(h, glass, clip), clipped) = frames.split_last().unwrap();
    assert_eq!((glass, clip), (h, false), "{frames:?}");
    let (&restored, moving) = clipped.split_last().unwrap();
    assert_eq!(restored, (h, h, true), "{frames:?}");
    let moving = if h == full { clipped } else { moving };
    assert!(moving.len() >= 2, "{frames:?}");
    assert!(
        moving
            .iter()
            .all(|&(h, surface, clip)| clip && surface >= full && h >= 0.),
        "{frames:?}"
    );
}

/// A mention from another channel opens that channel's chat, never the
/// chat of the channel this user leaves, which would count as read.
#[test]
fn a_mention_from_another_channel_opens_its_chat_not_the_one_left() {
    let Some(_one) = own_app() else { return };
    let (link, _) = server("杭州");
    let pipe = Pipe::to(&link);
    let dirs = tempfile::tempdir().unwrap();
    let lan = Peer::join(&dirs.path().join("lan"), &link, "阿岚", 1, false);
    let xu = Peer::join(&dirs.path().join("xu"), &link, "老许", 0, false);
    let mut app = enter(Os::Android, &dirs.path().join("me"), &pipe.link);
    let move_to = |app: &mut Headless, channel: &str| {
        to_channels(app);
        app.press(&format!("role:button[{channel}]")).unwrap();
        until(app, channel, |a| in_channel(a, channel));
    };
    let mention = |app: &mut Headless| {
        open_inbox(app);
        until(app, "the mention", |a| a.count("id:note-row") == 1);
        app.tap("id:note-row");
    };
    move_to(&mut app, "游戏开黑");
    lan.say_to("林舟", "@林舟 来");
    to_channels(&mut app);
    until(&mut app, "the bell's count", |a| {
        named(a, "通知，1 条未读").is_some()
    });
    move_to(&mut app, "大厅");

    mention(&mut app);
    until(&mut app, "the mention's chat", |a| {
        a.count("id:page-chat") == 1 && a.screen().shows("@林舟 来")
    });

    move_to(&mut app, "大厅");
    to_channels(&mut app);
    xu.say("在吗");
    until(&mut app, "大厅 unread", |a| {
        named(a, "大厅，有新消息").is_some()
    });
    mention(&mut app);
    // The move never lands. The server takes a message where this user
    // reads, so the mention's chat shows at once; the chat of 大厅 never
    // stands in for it.
    pipe.hold();
    app.tick(300);
    assert_eq!(app.count("id:page-chat"), 1);
    assert!(app.screen().shows("@林舟 来"));
    assert!(!app.screen().shows("在吗"));
}

/// A mention on a server out of view opens its chat there, whatever
/// channel this user has on the server in view.
#[test]
fn a_mention_on_another_server_opens_its_chat() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let (weekend, _) = server("周末车队");
        let lan = Peer::join(&dir.join("lan"), &weekend, "阿岚", 1, false);
        let mut app = enter(os, &dir.join("me"), &link);
        add_server(&mut app, &weekend);
        pick_server(&mut app, "杭州");
        app.press("role:button[游戏开黑]").unwrap();
        until(&mut app, "in 游戏开黑", |a| in_channel(a, "游戏开黑"));
        to_channels(&mut app);
        lan.say_to("林舟", "@林舟 来");
        until(&mut app, "the bell's count", |a| {
            named(a, "通知，1 条未读").is_some()
        });
        open_inbox(&mut app);
        until(&mut app, "the mention", |a| a.count("id:note-row") == 1);
        app.tap("id:note-row");
        until(&mut app, "the mention's chat", |a| {
            a.count("id:page-chat") == 1
                && named(a, "聊天，游戏开黑").is_some()
                && a.screen().shows("@林舟 来")
        });
    });
}

/// Joining by a link opened from the profile or the notifications shows
/// the joined server's channel list on top.
#[test]
fn a_link_joined_from_a_page_shows_its_server() {
    let Some(_one) = own_app() else { return };
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let mut app = enter(Os::Android, &dirs.path().join("me"), &link);
    for (page, name) in [
        ("me", "周末车队"),
        ("inbox", "深夜电台"),
        ("settings", "自习室"),
    ] {
        let (other, _) = server(name);
        app.press(&format!("id:dock-{page}")).unwrap();
        app.wait_for_within(&format!("id:page-{page}"), WAIT)
            .unwrap();
        app.open_with_url(&other).unwrap();
        until(&mut app, "the link in the sheet", |a| {
            a.screen().input_text("id:invite").unwrap() == Some(other.as_str())
        });
        app.tap("role:button[加入] >> nth=0");
        until(&mut app, "the joined server on top", |a| {
            a.screen().count(&format!("id:page-{page}")).unwrap() == 0
                && a.count("id:page-home") == 1
        });
    }
}

/// The chat's + sends any file: it shows as a row with its name and size.
#[test]
fn the_plus_sends_a_file_that_shows_as_a_row() {
    both_room(|_os, mut app, _link, _dir| {
        open_chat(&mut app);
        app.answer_picks_myself();
        app.tap("id:attach-file");
        until(&mut app, "the file picker", |a| a.pending_pick().is_some());
        let data = nsh_core::ImageData::from(b"minutes of the meeting".to_vec());
        let notes = nsh_core::picker::PickedFile::new("notes.txt", "text/plain", data);
        app.answer_pick(vec![notes]).unwrap();
        until(&mut app, "the file's row", |a| {
            a.count("id:file") == 1 && nodes(a).iter().any(|n| n.name.contains("notes.txt"))
        });
    });
}

/// A tap on a chat file hands it under its own name to another app:
/// Android opens it in its default app, and iOS, which opens no paths,
/// shows its share sheet.
#[test]
fn a_tapped_file_goes_to_another_app() {
    use nsh_core::JsonValue;
    use nsh_core::file_dialog::FileRequest;
    let Some(_one) = own_app() else { return };
    for os in [Os::Ios, Os::Android] {
        let (link, _) = server("杭州");
        let dirs = tempfile::tempdir().unwrap();
        let mut app = enter(os, &dirs.path().join("me"), &link);
        app.on_open_dialog(Vec::new()).unwrap();
        let shared = JsonValue::from_iter([("action", JsonValue::from("shared"))]);
        app.call_fake(SHARE, "answer", &[shared]).unwrap();
        open_chat(&mut app);
        app.answer_picks_myself();
        app.tap("id:attach-file");
        until(&mut app, "the file picker", |a| a.pending_pick().is_some());
        let data = nsh_core::ImageData::from(b"minutes of the meeting".to_vec());
        let notes = nsh_core::picker::PickedFile::new("notes.txt", "text/plain", data);
        app.answer_pick(vec![notes]).unwrap();
        until(&mut app, "the file's row", |a| {
            a.screen().enabled("id:file").unwrap_or(false)
        });
        app.tap("id:file");
        let opened = |a: &Headless| {
            let requests = a.screen().file_requests().iter();
            let mut opened = requests.filter_map(|r| match r {
                FileRequest::OpenPath(path) => Some(path.clone()),
                _ => None,
            });
            opened.next().filter(|_| opened.next().is_none())
        };
        let mut shares = Vec::new();
        for _ in 0..WAIT.as_millis() / 50 {
            shares = shared_files(&mut app);
            if !shares.is_empty() || opened(&app).is_some() {
                break;
            }
            app.tick(50);
        }
        let handed = if os == Os::Ios {
            assert_eq!(opened(&app), None, "iOS opens no paths");
            assert_eq!(shares.len(), 1, "{shares:?}");
            std::path::PathBuf::from(&shares[0])
        } else {
            assert!(shares.is_empty(), "Android opens it");
            opened(&app).expect("one open")
        };
        assert_eq!(handed.file_name().unwrap(), "notes.txt", "{os:?}");
        assert_eq!(std::fs::read(&handed).unwrap(), b"minutes of the meeting");
        let refused = howl_ui::strings::FILE_NOT_OPENED.get();
        assert!(
            !nodes(&app).iter().any(|n| n.name.contains(refused)),
            "{os:?}"
        );
    }
}

/// The fake share sheet of headless runs.
const SHARE: &str = "nsh-extra/share";

/// The files of each share the app showed the share sheet for.
fn shared_files(app: &mut Headless) -> Vec<String> {
    let shares = app.call_fake(SHARE, "shares", &[]).unwrap();
    let shares = shares.as_array().cloned().unwrap_or_default();
    let files = shares.iter().filter_map(|share| share.get("files"));
    let files = files
        .filter_map(|files| files.as_array().cloned())
        .flatten();
    files
        .filter_map(|f| f.as_str().map(str::to_owned))
        .collect()
}

/// A mention of this user and a share started in their channel show on
/// the notifications page, newest first under 今天, with 观看 while the
/// share runs; 全部已读 takes the bell's count away.
#[test]
fn notifications_list_mentions_and_shares() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let lan = Peer::join(&dir.join("lan"), &link, "阿岚", 0, false);
        let mut app = launch(os, &dir.join("me"), Some(FakeVideo::phone()));
        welcome(&mut app, &link);
        until(&mut app, "阿岚", |a| named(a, "阿岚").is_some());
        lan.say_to("林舟", "@林舟 八点半见");
        let _xu = Peer::sharing(&dir.join("xu"), &link, "老许", 0);
        until(&mut app, "the bell's count", |a| {
            named(a, "通知，2 条未读").is_some()
        });
        open_inbox(&mut app);
        app.wait_id("id:page-inbox");
        until(&mut app, "both entries", |a| {
            a.count("id:note-row") == 2
                && a.count("id:note-watch") == 1
                && named(a, "今天").is_some()
        });
        // The bell says its count too; the rows say they are not read.
        let rows: Vec<_> = nodes(&app)
            .into_iter()
            .filter(|n| n.name.ends_with("，未读"))
            .map(|n| n.name)
            .collect();
        assert_eq!(rows.len(), 2, "{os:?}: {rows:?}");
        app.tap("role:button[全部已读]");
        until(&mut app, "all read", |a| {
            !nodes(a).iter().any(|n| n.name.contains("未读"))
        });
        // The bell, back on the root, has no count.
        app.back().unwrap();
        app.wait_gone("id:page-inbox");
        until(&mut app, "no count", |a| named(a, "通知").is_some());
    });
}

/// 通知 with no entries says so.
#[test]
fn notifications_say_when_there_are_none() {
    both_room(|os, mut app, _link, _dir| {
        open_inbox(&mut app);
        until(&mut app, "暂无通知", |a| named(a, "暂无通知").is_some());
        assert_eq!(app.count("id:note-row"), 0, "{os:?}");
    });
}

/// Every server this user is connected to marks a message not read, not
/// only the call's: the rail shows a dot on one in the back. A
/// chat counts as read once the app takes input with it open, so one
/// read under a system prompt clears as the prompt goes.
#[test]
fn a_connected_server_in_the_back_marks_a_message_not_read() {
    both_os(|os, dir| {
        let (hangzhou, _) = server("杭州");
        let (weekend, _) = server("周末车队");
        let _xu = Peer::join(&dir.join("xu"), &hangzhou, "老许", 0, false);
        let cat = Peer::join(&dir.join("cat"), &weekend, "大猫", 0, false);
        let mut app = enter(os, &dir.join("me"), &hangzhou);
        add_server(&mut app, &weekend);
        until(&mut app, "in 周末车队", |a| named(a, "大猫").is_some());
        pick_server(&mut app, "杭州");
        until(&mut app, "杭州 in view, in a call", |a| {
            named(a, "老许").is_some() && a.count("id:dock-place") == 1
        });
        to_servers(&mut app);
        let marked =
            |a: &Headless| server_row(a, "周末车队").is_some_and(|r| r.ends_with("有新消息"));
        cat.say("在吗");
        until(&mut app, "the dot on 周末车队", marked);

        // Read under a system prompt: the dot stays until the app takes
        // input again with the chat still open.
        pick_server(&mut app, "周末车队");
        app.set_environment("a system prompt", |e| {
            e.lifecycle = Lifecycle::Inactive;
        })
        .unwrap();
        open_chat(&mut app);
        until(&mut app, "the message", |a| a.screen().shows("在吗"));
        app.set_environment("the prompt answered", |e| {
            e.lifecycle = Lifecycle::Active;
        })
        .unwrap();
        app.wait_id("id:page-chat");
        to_servers(&mut app);
        until(&mut app, "read once seen", |a| {
            server_row(a, "周末车队").is_some() && !marked(a)
        });
    });
}

/// A page's last row scrolls clear of what covers the screen's bottom:
/// the channel tree's last channel clears the dock, the room page's last
/// card the call bar, and the chat page's field and the 我 page's last row
/// the system's bar. The headless engine's text is short, so a tall
/// system bar makes each page scroll.
#[test]
fn every_page_s_last_row_scrolls_clear_of_the_bars() {
    let Some(_one) = own_app() else { return };
    let nav = 160.0;
    let (link, _) = crowded_server("杭州", 6);
    let dirs = tempfile::tempdir().unwrap();
    let _peers: Vec<_> = ["阿岚", "Bob", "小周", "老许", "Kai", "大熊"]
        .iter()
        .map(|name| Peer::join(&dirs.path().join(name), &link, name, 0, false))
        .collect();
    let device = Device {
        bottom_bar: nav,
        ..Device::default()
    };
    let mut app = boot(Os::Android, &dirs.path().join("me"), device);
    welcome(&mut app, &link);
    until(&mut app, "everyone in the tree", |a| {
        named(a, "大熊").is_some()
    });
    let clear = |app: &mut Headless, page: &str, what: &str, bar: &str| {
        // A page that fits cannot scroll; one that does not ends here.
        let _ = app.scroll(page, px(2000.0));
        app.settle();
        let (_, bar, _, _) = place(app, bar);
        let (_, top, _, height) = place(app, what);
        assert!(
            top + height <= bar + 0.5,
            "{what} ends at {}, under the bar from {bar}",
            top + height
        );
    };
    clear(&mut app, "id:page-home", "role:button[闲聊]", "id:dock");
    open_my_channel(&mut app);
    until(&mut app, "every card", |a| a.count("id:card") == 7);
    clear(&mut app, "id:page-channel", "id:card >> nth=6", "id:call");
    app.tap("id:open-chat");
    app.wait_id("id:page-chat");
    let screen = 915.0;
    let (_, top, _, height) = place(&app, "id:message");
    assert!(
        top + height <= screen - nav + 0.5,
        "the field ends at {}, under the bar from {}",
        top + height,
        screen - nav
    );

    open_me(&mut app);
    let _ = app.scroll("id:page-me", px(2000.0));
    app.settle();
    let (_, top, _, height) = place(&app, "id:me-identity");
    assert!(
        top + height <= screen - nav + 0.5,
        "the last row ends at {}, under the bar from {}",
        top + height,
        screen - nav
    );
}

/// A device row's menu follows the system: a device the system renames
/// shows its new name there.
#[test]
fn a_device_menu_follows_the_system() {
    let Some(_one) = own_app() else { return };
    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let system = System::default();
    let mut app = start_on(
        Os::Android,
        &dirs.path().join("me"),
        system.media(Os::Android),
    );
    let menus = Menus::keep(&mut app);
    welcome(&mut app, &link);
    open_my_channel(&mut app);
    app.tap("id:call-handle");
    until(&mut app, "the device menu", |a| {
        labels(&menus.of(a, "id:output-device")).contains(&"headset")
    });
    let device = |uid: &str, name: &str, default| howl_client::AudioDevice {
        uid: uid.into(),
        name: howl_client::DeviceName::Given(name.into()),
        default,
        playback: howl_ui::core::AudioPlayback::Unknown,
    };
    system.say(AudioEvent::Devices {
        inputs: Vec::new(),
        outputs: vec![
            device("speaker", "speaker", true),
            device("headset", "耳机", false),
        ],
    });
    until(&mut app, "the new name", |a| {
        let items = menus.of(a, "id:output-device");
        labels(&items).contains(&"耳机") && !labels(&items).contains(&"headset")
    });
}

/// A mention in the chat reads bold on its own fill; the rest of the
/// message stays plain. A message that mentions this user has its row
/// marked, as another's has not.
#[test]
fn a_mention_in_the_chat_is_marked() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let lan = Peer::join(&dir.join("lan"), &link, "阿岚", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        until(&mut app, "阿岚", |a| named(a, "阿岚").is_some());
        open_chat(&mut app);
        lan.say_to("林舟", "@林舟 八点半见 @nobody");
        until(&mut app, "the message", |a| {
            nodes(a)
                .iter()
                .any(|n| n.name.ends_with("：@林舟 八点半见 @nobody"))
        });
        let mention = app.screen().span_style("id:mention").unwrap();
        let plain = app.screen().span_style("text:八点半见").unwrap();
        assert!(mention.font_weight > plain.font_weight, "{os:?}: bold");
        assert!(mention.background.is_some(), "{os:?}: on a fill");
        assert!(plain.background.is_none(), "{os:?}: the rest is plain");
        let stranger = app.screen().span_style("text:@nobody").unwrap();
        assert!(stranger.background.is_none(), "{os:?}: no one by that name");

        let light = howl_ui::theme::Theme::Light.palette();
        lan.say("你们先开");
        let fill = |app: &mut Headless, text: &str| {
            let row = said(app, text);
            let style = app.screen().view_style(&row).unwrap();
            style.and_then(|s| s.background_color)
        };
        assert_eq!(
            [
                fill(&mut app, "@林舟 八点半见 @nobody"),
                fill(&mut app, "你们先开"),
            ],
            [Some(rgba(light.fill_mention_row)), None],
            "{os:?}"
        );
    });
}

/// A web address in the chat reads as a link and a tap opens it in the
/// browser; the words around it stay plain.
#[test]
fn a_web_address_in_the_chat_is_a_link_that_opens() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let lan = Peer::join(&dir.join("lan"), &link, "阿岚", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        until(&mut app, "阿岚", |a| named(a, "阿岚").is_some());
        open_chat(&mut app);
        lan.say_to("林舟", "房间 https://b23.tv/AbC9，快来");
        until(&mut app, "the message", |a| {
            nodes(a)
                .iter()
                .any(|n| n.name.ends_with("：房间 https://b23.tv/AbC9，快来"))
        });
        let address = app.screen().span_style("text:https://b23.tv/AbC9").unwrap();
        let plain = app.screen().span_style("text:，快来").unwrap();
        assert!(address.decoration.underline, "{os:?}: underlined");
        assert!(!plain.decoration.underline, "{os:?}: the rest is plain");
        assert_ne!(address.color, plain.color, "{os:?}: in its own color");
        app.press("text:https://b23.tv/AbC9").unwrap();
        until(&mut app, "the browser", |a| {
            a.screen().opened_urls() == ["https://b23.tv/AbC9"]
        });
    });
}

/// The root: the rail with a mark per saved server, the one in view
/// selected and the call's marked; the dock, whose face, call and bell open
/// 我, the call's room and 通知, which come back.
#[test]
fn the_root_holds_the_rail_and_the_dock() {
    both_os(|os, dir| {
        let (hangzhou, _) = server("杭州");
        let (weekend, _) = server("周末车队");
        let mut app = enter(os, &dir.join("me"), &hangzhou);
        to_channels(&mut app);
        until(&mut app, "the dock", |a| {
            call_line(a).starts_with("大厅，杭州")
        });
        assert_eq!(app.count("id:rail-server"), 1, "{os:?}");
        assert_eq!(server_row(&app, "杭州").as_deref(), Some("杭州，你在大厅"));

        // A server added takes the call.
        add_server(&mut app, &weekend);
        until(&mut app, "the new server in view, in the call", |a| {
            rail_names(a) == ["杭州", "周末车队，你在大厅"]
                && nodes(a)
                    .iter()
                    .any(|n| n.selected && n.name == "周末车队，你在大厅")
        });
        assert_eq!(
            app.count("id:rail-voice"),
            1,
            "{os:?}: the call's server carries the voice mark"
        );
        // Showing 杭州 leaves the call where it is: the dock and the
        // floating window still tell it, and each opens the call's room.
        pick_server(&mut app, "杭州");
        app.tick(300);
        assert!(call_line(&app).starts_with("大厅，周末车队"), "{os:?}");
        assert!(
            server_row(&app, "周末车队").is_some_and(|r| r.ends_with("你在大厅")),
            "{os:?}: the call stays on 周末车队"
        );
        assert_eq!(app.count("id:float"), 1, "{os:?}");
        for way in ["id:dock-line", "id:float"] {
            pick_server(&mut app, "杭州");
            app.tap(way);
            until(&mut app, "the call's room", |a| {
                a.count("id:page-channel") == 1 && a.count("id:leave") == 1
            });
            to_channels(&mut app);
        }
        to_channels(&mut app);
        until(&mut app, "the call's server in view", |a| {
            nodes(a)
                .iter()
                .any(|n| n.selected && n.name.starts_with("周末车队，"))
        });

        // 通知 and 我 cover the root: no dock and no floating window there.
        app.tap("id:dock-inbox");
        app.wait_id("id:page-inbox");
        assert_eq!(app.count("id:dock"), 0, "{os:?}: 通知");
        assert_eq!(app.count("id:float"), 0, "{os:?}: 通知");
        app.back().unwrap();
        app.wait_gone("id:page-inbox");
        assert_eq!(app.count("id:dock"), 1, "{os:?}: the root");
        app.tap("id:dock-me");
        app.wait_id("id:page-me");
        assert_eq!(app.count("id:float"), 0, "{os:?}: 我");
        app.back().unwrap();
        app.wait_gone("id:page-me");
        assert_eq!(app.count("id:page-home"), 1, "{os:?}");
        assert_eq!(app.count("id:float"), 1, "{os:?}");
    });
}

/// Each part of the dock has one action and a finger's room of its own.
/// In a call the text goes to the call's room; out of one it says who this
/// user is and opens 我 as the face does, which a screen reader hears from
/// the face alone. No part and no line moves as the call ends.
#[test]
fn the_dock_s_parts_have_one_action_each_and_keep_their_places() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let mut app = enter(os, &dir.join("me"), &link);
        to_channels(&mut app);
        let parts = ["me", "line", "inbox", "settings"].map(|p| format!("id:dock-{p}"));
        let check = |app: &mut Headless, text: &str, opens: [&str; 4]| {
            app.settle();
            let at = parts.each_ref().map(|p| place(app, p));
            for (part, (_, _, width, height)) in parts.iter().zip(at) {
                assert!(
                    width >= 44.0 && height >= 44.0,
                    "{os:?} {part}: {width} x {height}"
                );
            }
            for two in at.windows(2) {
                assert!(two[0].0 + two[0].2 <= two[1].0, "{os:?}: {two:?} overlap");
            }
            for (part, page) in parts.iter().zip(opens) {
                app.tap(part);
                app.wait_id(page);
                to_channels(app);
                app.wait_id("id:dock");
                app.settle();
            }
            let (_, top, _, height) = place(app, &format!("id:dock-line >> text:{text}"));
            (at, top, height)
        };
        until(&mut app, "the call", |a| call_line(a).starts_with("大厅，"));
        assert!(named(&app, "林舟，在线").is_some(), "{os:?}: the face");
        let [me, inbox, settings] = ["id:page-me", "id:page-inbox", "id:page-settings"];
        let in_call = check(&mut app, "大厅", [me, "id:page-channel", inbox, settings]);

        open_my_channel(&mut app);
        app.tap("role:button[离开语音]");
        app.wait_gone("id:call");
        to_channels(&mut app);
        until(&mut app, "no call", |a| a.count("id:dock-place") == 0);
        assert_eq!(call_line(&app), "", "{os:?}: the face alone says it");
        let out = check(&mut app, "林舟", [me, me, inbox, settings]);
        assert_eq!(out, in_call, "{os:?}: something moved");
    });
}

/// The floating window shows over the root while this user is in a call
/// and goes on the room page; a drag moves it to the nearest corner, and
/// it starts there on the next launch. A tap opens the room page.
#[test]
fn the_float_snaps_to_a_corner_and_keeps_it() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let me = dir.join("me");
        let mut app = enter(os, &me, &link);
        to_channels(&mut app);
        app.wait_id("id:float");
        let (_, _, width, height) = place(&app, "id:page-home");
        let (x, y, w, h) = place(&app, "id:float");
        assert!(
            x + w / 2.0 > width / 2.0 && y + h / 2.0 < height / 2.0,
            "{os:?}: top right"
        );

        app.drag(
            "id:float",
            Point::new(px(-width / 2.0), px(height / 2.0)),
            DragOptions::default(),
        )
        .unwrap();
        let bottom_left = move |a: &Headless| {
            let (x, y, w, h) = place(a, "id:float");
            x + w / 2.0 < width / 2.0 && y + h / 2.0 > height / 2.0
        };
        until(&mut app, "the bottom left corner", bottom_left);
        // Back to the corner it started in: kept too.
        app.drag(
            "id:float",
            Point::new(px(width / 2.0), px(-height / 2.0)),
            DragOptions::default(),
        )
        .unwrap();
        let top_right = move |a: &Headless| {
            let (x, y, w, h) = place(a, "id:float");
            x + w / 2.0 > width / 2.0 && y + h / 2.0 < height / 2.0
        };
        until(&mut app, "the top right corner again", top_right);

        app.tap("id:float");
        app.wait_id("id:page-channel");
        app.wait_gone("id:float");
        app.back().unwrap();
        app.wait_id("id:float");
        drop(app);

        let mut app = start(os, &me);
        until(&mut app, "the float again", |a| a.count("id:float") == 1);
        until(&mut app, "the kept corner", top_right);
    });
}

/// While another server shows, the floating window keeps the share this
/// user watches in the call: its picture, not the sharer's face.
#[test]
fn the_float_keeps_the_calls_watch_while_another_server_shows() {
    both_os(|os, dir| {
        let (hangzhou, _) = server("杭州");
        let (weekend, _) = server("周末车队");
        let _xu = Peer::sharing(&dir.join("xu"), &hangzhou, "老许", 0);
        let mut app = launch(os, &dir.join("me"), Some(FakeVideo::phone()));
        welcome(&mut app, &weekend);
        add_server(&mut app, &hangzhou);
        until(&mut app, "the badge", |a| {
            named(a, "观看老许的窗口").is_some()
        });
        watch_from_list(&mut app, "观看老许的窗口");
        until(&mut app, "the watch", |a| a.count("id:share-view") == 1);
        let picture = |a: &Headless| {
            let float = a.screen().accessibility(Some("id:float")).ok().flatten();
            a.count("id:float >> id:screen-face") == 1
                && float.is_some_and(|f| f.name.starts_with("老许的直播"))
        };
        to_channels(&mut app);
        until(&mut app, "the picture in the float", picture);
        pick_server(&mut app, "周末车队");
        app.tick(300);
        assert!(picture(&app), "{os:?}: the watch stays in the float");
    });
}

/// The watched picture has one view, which its newest mount takes, as on
/// an iPhone. So only the page in view may mount it: the watch page opened
/// from the list, also once the keyboard closed, then the room's tile, and
/// the floating window anew on each return to the root.
#[test]
fn only_the_page_in_view_takes_the_watched_picture() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let _xu = Peer::sharing(&dir.join("xu"), &link, "老许", 0);
        let video = FakeVideo::phone();
        let mut app = launch(os, &dir.join("me"), Some(video.clone()));
        // The mounted views of the picture, oldest first.
        let mounted: Arc<Mutex<Vec<nsh_core::NodeId>>> = Arc::default();
        let seen = Arc::clone(&mounted);
        app.observe(move |_, batch| {
            let mut seen = seen.lock().unwrap();
            for item in &batch.items {
                match item {
                    nsh_core::MountItem::Component { id, name }
                        if **name == *screen_view(Shows::Watch) =>
                    {
                        seen.push(*id)
                    }
                    nsh_core::MountItem::Delete { id } => seen.retain(|s| s != id),
                    _ => {}
                }
            }
        });
        let views = || mounted.lock().unwrap().clone();
        welcome(&mut app, &link);
        until(&mut app, "the badge", |a| {
            named(a, "观看老许的窗口").is_some()
        });
        watch_from_list(&mut app, "观看老许的窗口");
        app.wait_id("id:page-watch");
        until(&mut app, "the share", |_| video.decoded() > 0);
        app.settle();
        let page = views();
        assert_eq!(page.len(), 1, "{os:?}: the watch page alone");

        for high in [336.0, 0.0] {
            app.set_environment("the keyboard", |e| e.keyboard_height = px(high))
                .unwrap();
            app.settle();
        }
        assert_eq!(views(), page, "{os:?}: the watch page after the keyboard");

        let mut last = page;
        for _ in 0..2 {
            to_channels(&mut app);
            until(&mut app, "the picture in the float", |a| {
                a.count("id:float >> id:screen-face") == 1
            });
            app.settle();
            let float = views();
            assert_eq!(float.len(), 1, "{os:?}: the float alone");
            assert_ne!(float, last, "{os:?}: the float takes the picture anew");

            app.tap("id:float");
            until(&mut app, "the tile", |a| a.count("id:share-view") == 1);
            app.settle();
            last = views();
            assert_eq!(last.len(), 1, "{os:?}: the tile alone");
            assert_ne!(last, float, "{os:?}: the tile takes the picture");
        }
    });
}

/// Android's Back on the root moves the app to the background while this
/// user is in a call, which goes on. On another page it goes back, and out
/// of a call it leaves the app as the system does. An iPhone has no Back.
#[test]
fn back_on_the_root_keeps_the_call() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            howl_mobile::set_to_back_hook(None);
        }
    }
    both_os(|os, dir| {
        let _reset = Reset;
        let moves = Arc::new(AtomicUsize::new(0));
        let moved = Arc::clone(&moves);
        howl_mobile::set_to_back_hook(Some(Box::new(move || {
            moved.fetch_add(1, SeqCst);
        })));
        let (link, _) = server("杭州");
        let mut app = enter(os, &dir.join("me"), &link);
        open_my_channel(&mut app);
        app.back().unwrap();
        app.wait_id("id:float");
        assert_eq!(moves.load(SeqCst), 0, "{os:?}: back from the room page");
        if os == Os::Ios {
            assert!(app.back().is_err(), "no Back to take");
            return;
        }
        for n in 1..=2 {
            app.back().unwrap();
            assert_eq!(moves.load(SeqCst), n, "the app goes to the background");
            assert_eq!(app.count("id:dock-place"), 1, "the call goes on");
        }

        disconnect(&mut app, "杭州");
        to_channels(&mut app);
        until(&mut app, "no call", |a| a.count("id:dock-place") == 0);
        assert!(app.back().is_err(), "the system's Back out of a call");
        assert_eq!(moves.load(SeqCst), 2);
    });
}

/// The room page holds the people as cards and the call bar; its chat is
/// a page of its own from the header's key, and back leaves it for the
/// room. The call bar's handle pulls up the audio settings.
#[test]
fn the_room_page_opens_its_chat_and_its_audio_settings() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let _lan = Peer::join(&dir.join("lan"), &link, "阿岚", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        open_my_channel(&mut app);
        until(&mut app, "two cards", |a| a.count("id:card") == 2);
        assert_eq!(app.count("id:message"), 0, "{os:?}: no chat here");
        for key in ["mic", "sound", "share", "leave", "call-handle"] {
            let n = app.screen().count(&format!("id:{key}")).unwrap();
            assert_eq!(n, 1, "{os:?}: {key}");
        }
        app.tap("id:call-handle");
        until(&mut app, "the audio settings", |a| {
            named(a, "降噪").is_some()
        });
        app.tap("id:call-handle");
        until(&mut app, "the panel down", |a| named(a, "降噪").is_none());
        // The system's back takes the open panel along with the page.
        app.tap("id:call-handle");
        until(&mut app, "the audio settings again", |a| {
            named(a, "降噪").is_some()
        });
        app.back().unwrap();
        app.wait_gone("id:page-channel");
        open_my_channel(&mut app);
        app.tick(300);
        assert!(
            named(&app, "降噪").is_none(),
            "{os:?}: the panel opens down"
        );

        app.tap("id:open-chat");
        app.wait_id("id:page-chat");
        let send = |a: &Headless| a.screen().accessibility(Some("id:send")).unwrap().unwrap();
        assert!(send(&app).disabled, "{os:?}: nothing to send yet");
        app.type_text("id:message", "晚上好").unwrap();
        until(&mut app, "the send key ready", |a| !send(a).disabled);
        app.tap("id:send");
        until(&mut app, "the message", |a| {
            nodes(a).iter().any(|n| n.name.ends_with("：晚上好"))
        });
        until(&mut app, "the field empty", |a| {
            a.screen().input_text("id:message").unwrap() == Some("") && send(a).disabled
        });
        // The keyboard's send key sends too.
        app.type_text("id:message", "再见").unwrap();
        app.submit("id:message").unwrap();
        until(&mut app, "the second message", |a| {
            nodes(a).iter().any(|n| n.name.ends_with("：再见"))
        });
        app.back().unwrap();
        app.wait_gone("id:page-chat");
        assert_eq!(app.count("id:page-channel"), 1, "{os:?}");
    });
}

/// The bottom of iOS's status bar and bar on a phone with a notch, as
/// the system reports a page's top inset when its bar is clear.
const IOS_BAR: f32 = 103.0;

/// The page around `inside`: its screen, the top of the view that holds
/// its content, and the views of that content that start above `bar`,
/// both from the screen's top. The header's items stand in the bar and
/// are not the page's.
fn page_top(
    app: &Headless,
    inside: &str,
    bar: f32,
) -> (nsh_core::NodeId, f32, Vec<nsh_core::NodeId>) {
    let nodes = app.screen().layout_nodes();
    let of = |id: nsh_core::NodeId| nodes.iter().find(|n| n.id == id);
    let mut screen = app.screen().id(inside).unwrap();
    while of(screen).expect(inside).kind != nsh_core::ViewKind::Screen {
        screen = of(screen).unwrap().parent;
    }
    let fill = nodes
        .iter()
        .find(|n| n.parent == screen && n.kind == nsh_core::ViewKind::View)
        .expect("the page's content");
    let in_fill = |n: &nsh_testing::LayoutNode| {
        let mut at = n.parent;
        while let Some(p) = of(at) {
            if p.id == fill.id {
                return true;
            }
            at = p.parent;
        }
        false
    };
    let top = of(screen).unwrap().bounds.origin.y.0;
    let under = nodes
        .iter()
        .filter(|n| in_fill(n) && n.bounds.origin.y.0 - top < bar - 0.5)
        .map(|n| n.id)
        .collect();
    (screen, fill.bounds.origin.y.0 - top, under)
}

/// What iOS's host reports for the page around `inside` under a clear
/// bar: its top inset is the bar's bottom. The headless engine reports
/// none, so without it the page's first rows start under the bar's items.
fn under_ios_bar(app: &mut Headless, inside: &str) {
    let (screen, ..) = page_top(app, inside, IOS_BAR);
    let insets = nsh_core::EventPayload::Map(vec![
        ("top", PayloadValue::Number(f64::from(IOS_BAR))),
        ("right", PayloadValue::Number(0.0)),
        ("bottom", PayloadValue::Number(34.0)),
        ("left", PayloadValue::Number(0.0)),
    ]);
    app.engine()
        .control()
        .dispatch_event(screen, nsh_core::EventKind::Insets, insets);
    app.settle();
}

/// A pushed page's fill runs under iOS's clear bar, so the strip behind
/// the bar slides with the page in a back swipe; its content starts at
/// the bar's bottom all the same. Android's content starts under its
/// toolbar, which moves with its screen. The pages of parts::page with
/// each kind of content: 我, a setting, 通知 empty and with entries,
/// and the join sheet's root.
#[test]
fn a_pushed_page_runs_its_fill_under_the_ios_bar() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let lan = Peer::join(&dir.join("lan"), &link, "阿岚", 0, false);
        let device = Device {
            bottom_bar: 34.0,
            ..Device::default()
        };
        let mut app = boot(os, &dir.join("me"), device);
        welcome(&mut app, &link);
        // The core's toolbar on Android, as the engine's `header_heights`.
        let (bar, fill_top) = if os == Os::Ios {
            (IOS_BAR, 0.0)
        } else {
            (44.0, 44.0)
        };
        let check = |app: &mut Headless, inside: &str| {
            if os == Os::Ios {
                under_ios_bar(app, inside);
            }
            let (_, top, under) = page_top(app, inside, bar);
            assert_eq!(top, fill_top, "{os:?} {inside}: the fill's top");
            assert!(under.is_empty(), "{os:?} {inside}: {under:?} under the bar");
        };

        open_inbox(&mut app);
        until(&mut app, "暂无通知", |a| named(a, "暂无通知").is_some());
        check(&mut app, "id:page-inbox");
        app.back().unwrap();
        app.wait_gone("id:page-inbox");
        until(&mut app, "阿岚", |a| named(a, "阿岚").is_some());
        lan.say_to("林舟", "@林舟 八点半见");
        until(&mut app, "the bell's count", |a| {
            named(a, "通知，1 条未读").is_some()
        });
        open_inbox(&mut app);
        until(&mut app, "the entry", |a| a.count("id:note-row") == 1);
        check(&mut app, "id:page-inbox");
        app.back().unwrap();
        app.wait_gone("id:page-inbox");

        open_setting(&mut app, "settings-language");
        check(&mut app, "id:page-settings-language");
        app.back().unwrap();
        app.wait_gone("id:page-settings-language");
        check(&mut app, "id:page-settings");
        // The last row still scrolls clear of the home indicator.
        let _ = app.scroll("id:page-settings", px(4000.0));
        app.settle();
        let (_, page_top, _, page_height) = place(&app, "id:page-settings");
        let (_, top, _, height) = place(&app, "id:settings-language");
        assert!(
            top + height <= page_top + page_height - 34.0 + 0.5,
            "{os:?}: 语言 ends at {}",
            top + height
        );
        app.back().unwrap();
        app.wait_gone("id:page-settings");

        press_add(&mut app);
        app.wait_id("id:invite");
        check(&mut app, "id:invite");
    });
}

fn check_update(os: Os) {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            howl_ui::update::set_test_source(None);
            howl_ui::update::clear_platform_updater();
        }
    }

    let _guard = Guard;
    let seed = [0x29u8; 32];
    let target = if os == Os::Android {
        howl_ui::update::UpdateTarget::AndroidArm64
    } else {
        howl_ui::update::UpdateTarget::IosArm64
    };
    let payload = b"Howl-9.9.9-verified-mobile-payload".to_vec();
    let asset_name = target.asset_name("9.9.9");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let (manifest_json, pubkey) =
        howl_client::signed_manifest_bytes(&seed, "9.9.9", target, &base, &payload, true);

    let asset_path = format!("/{asset_name}");
    let manifest_arc = Arc::new(manifest_json);
    let payload_arc = Arc::new(payload.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let manifest = Arc::clone(&manifest_arc);
            let asset = Arc::clone(&payload_arc);
            let asset_path = asset_path.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("");
                let (status, body): (&str, &[u8]) = if path == "/latest.json" {
                    ("200 OK", &manifest)
                } else if path == asset_path {
                    ("200 OK", &asset)
                } else {
                    ("404 Not Found", b"not found")
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            });
        }
    });

    let installed: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let installed_hook = Arc::clone(&installed);
    howl_ui::update::set_test_source(Some(howl_ui::update::TestSource {
        url: format!("{base}/latest.json"),
        pubkey,
        allow_local_http: true,
    }));
    howl_ui::update::set_platform_updater(howl_ui::update::PlatformUpdater {
        target: Some(target),
        can_install: true,
        proxy: || None,
        install: Arc::new(move |path| {
            *installed_hook.lock().unwrap() = Some(path);
            Ok(howl_ui::update::InstallOutcome::HandedOff)
        }),
    });

    let (link, _) = server("杭州");
    let dirs = tempfile::tempdir().unwrap();
    let mut app = boot(os, &dirs.path().join("me"), Device::default());
    welcome(&mut app, &link);

    open_setting(&mut app, "settings-update");
    app.wait_id("id:page-settings-update");
    app.wait_id("id:check-update");
    app.tap("id:check-update");

    until(&mut app, "install-update button shown", |a| {
        a.count("id:install-update") == 1 && named(a, "立即更新").is_some()
    });

    app.tap("id:install-update");
    until(&mut app, "verified package handed to installer", |a| {
        installed.lock().unwrap().is_some() && a.count("id:check-update") == 1
    });

    let path = installed.lock().unwrap().clone().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), payload);
}

#[test]
fn check_update_downloads_verifies_and_hands_to_installer() {
    let Some(_one) = own_app() else { return };
    check_update(Os::Android);
}

#[path = "../../../tests/moving_stickers.rs"]
mod moving_stickers;

#[test]
fn a_chat_s_sticker_plays_only_in_view() {
    both_os(|os, dir| {
        let (admin, mut links) = staffed_server(1);
        let lan = Peer::join_by_link(&dir.join("lan"), &admin, "阿岚");
        let mut app = enter(os, &dir.join("me"), &links.pop().unwrap());
        moving_stickers::fill(&lan);
        open_chat(&mut app);
        let keyboard = |high: f32| {
            move |app: &mut Headless| {
                app.set_environment("the keyboard", |e| e.keyboard_height = px(high))
                    .unwrap();
            }
        };
        moving_stickers::check(
            &mut app,
            &lan,
            "id:messages",
            keyboard(300.0),
            keyboard(0.0),
        );
    });
}

#[path = "../../../tests/recall.rs"]
mod recall;

fn run_recall(position: recall::Position, lines: usize) {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let peer = Peer::join(&dir.join("peer"), &link, "阿岚", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        open_chat(&mut app);
        app.wait_id("id:message");
        recall::check(&mut app, &peer, "id:messages", position, lines);
    });
}

#[test]
fn the_chat_follows_its_end_when_the_keyboard_opens_or_the_phone_turns() {
    both_os(|os, dir| {
        let (link, _) = server("杭州");
        let peer = Peer::join(&dir.join("lan"), &link, "阿岚", 0, false);
        let mut app = enter(os, &dir.join("me"), &link);
        until(&mut app, "阿岚", |a| named(a, "阿岚").is_some());
        open_chat(&mut app);
        app.wait_id("id:message");
        for i in 1..=60 {
            peer.say(&format!("第{i}条"));
        }
        until(&mut app, "the messages", |a| a.screen().shows("第60条"));
        app.settle();
        let list = "id:messages";
        let gap = |a: &Headless| {
            let (_, y, _, h) = place(a, list);
            let (_, last, _, height) = place(a, "text:第60条");
            y + h - last - height
        };
        let at_end = gap(&app);
        let whole = app
            .screen()
            .layout("id:page-chat")
            .unwrap()
            .unwrap()
            .bounds
            .size;
        app.scroll(list, px(-20.0)).unwrap();
        app.settle();
        assert_eq!(gap(&app), at_end - 20.0);
        app.set_environment("the keyboard", |e| e.keyboard_height = px(336.0))
            .unwrap();
        app.settle();
        assert_eq!(gap(&app), at_end);
        app.set_environment("the keyboard", |e| e.keyboard_height = px(0.0))
            .unwrap();
        app.settle();
        assert_eq!(gap(&app), at_end);
        app.scroll(list, px(-20.0)).unwrap();
        app.settle();
        app.set_viewport(size(whole.height, whole.width)).unwrap();
        app.settle();
        assert_eq!(gap(&app), at_end);
    });
}
