//! Drives the app on NSH's headless driver and reads its accessibility
//! tree, as assistive technology does.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use howl_client::{ServerKey, harness::FakeVideo};
use howl_desktop::{Config, Invite, configure, root};
use howl_ui::core::Media;
pub use howl_ui::media::Silent;
use howl_ui::theme::{Palette, Theme};
use nsh_core::canvas::{CanvasOp, Paint};
use nsh_core::desktop::DesktopCommand;
use nsh_core::platform::{Languages, Lifecycle, Locale, Os};
use nsh_core::prelude::*;
use nsh_core::{Checked, Command, LiveRegion, MountItem};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;
use nsh_testing::menu::Entry;

pub const WAIT: Duration = Duration::from_secs(10);

/// Fluent wrapper around `Headless` for concise desktop test assertions.
pub struct Driver(Headless);

impl Deref for Driver {
    type Target = Headless;
    fn deref(&self) -> &Headless {
        &self.0
    }
}

impl DerefMut for Driver {
    fn deref_mut(&mut self) -> &mut Headless {
        &mut self.0
    }
}

impl Driver {
    pub fn launch(engine: EngineConfig) -> Self {
        Self(Headless::start(engine).unwrap())
    }

    pub fn launch_with_link(engine: EngineConfig, link: &str) -> Self {
        Self(Headless::start_with_link(engine, link).unwrap())
    }

    pub fn until(&mut self, what: &str, done: impl Fn(&Headless) -> bool) {
        until(&mut self.0, what, done);
    }

    pub fn wait_id(&mut self, selector: &str) {
        self.0.wait_for_within(selector, WAIT).unwrap();
    }

    pub fn count(&self, selector: &str) -> usize {
        self.0.screen().count(selector).unwrap()
    }

    pub fn has_text(&self, needle: &str) -> bool {
        self.0.screen().texts().contains(&needle)
    }

    pub fn named(&self, name: &str) -> Option<Node> {
        named(&self.0, name)
    }

    pub fn open_chat(&mut self) {
        open_chat(&mut self.0);
    }

    pub fn press_menu(&mut self, trigger: &str, item: &str) {
        self.press(trigger).unwrap();
        self.choose_menu_item(item).unwrap();
    }

    /// The open menu's items: the system's menu, else the app's own.
    pub fn menu(&self) -> Option<Vec<Entry>> {
        self.0.menu().or_else(|| {
            let rows: Vec<_> = (drawn(self).into_iter())
                .map(|n| Entry {
                    label: n.name,
                    disabled: n.disabled,
                    checked: n.checked.map(|c| c == Checked::True),
                })
                .collect();
            (!rows.is_empty()).then_some(rows)
        })
    }

    pub fn close_menu(&mut self) -> Result<(), String> {
        if self.0.menu().is_some() {
            return self.0.close_menu();
        }
        self.press_key("escape")
    }

    /// Chooses `label` in the open menu; in the app's own an item with a
    /// line under it goes by its first.
    pub fn choose_menu_item(&mut self, label: &str) -> Result<(), String> {
        if self.0.menu().is_some() {
            return self.0.choose_menu_item(label);
        }
        let row = drawn(self)
            .into_iter()
            .find(|n| {
                let rest = n.name.strip_prefix(label);
                rest.is_some_and(|r| r.is_empty() || r.starts_with(['，', ',']))
            })
            .ok_or_else(|| format!("no item {label}"))?;
        if row.disabled {
            return Err(format!("{label} is disabled"));
        }
        let role = match row.role {
            Some(AccessibilityRole::MenuItemRadio) => "menuitemradio",
            Some(AccessibilityRole::MenuItemCheckbox) => "menuitemcheckbox",
            _ => "menuitem",
        };
        self.press(&format!("role:{role}[{}]", row.name))
    }
}

/// The rows of the app's own open menu, from the top.
fn drawn(app: &Headless) -> Vec<Node> {
    let mut rows: Vec<_> = (nodes(app).into_iter())
        .filter(|n| {
            matches!(
                n.role,
                Some(
                    AccessibilityRole::Menuitem
                        | AccessibilityRole::MenuItemRadio
                        | AccessibilityRole::MenuItemCheckbox
                )
            )
        })
        .collect();
    // `nodes` lists each parent's children from the last.
    rows.reverse();
    rows
}

/// Starts the app as `林舟` on `addr`/`key` using a pre-minted invite.
pub fn join_dir(dir: &Path, addr: SocketAddr, key: ServerKey) -> Driver {
    start(super::config(
        dir.join("me"),
        addr,
        key,
        Some(super::invite(addr)),
    ))
}

/// Starts a server named 杭州 and launches `林舟` against it.
pub fn join_server(dir: &Path) -> (SocketAddr, ServerKey, Driver) {
    let (addr, key) = super::server();
    let app = join_dir(dir, addr, key);
    (addr, key, app)
}

/// Starts a server and launches `林舟` with `FakeVideo`.
pub fn join_video(dir: &Path, video: &FakeVideo) -> (SocketAddr, ServerKey, Driver) {
    let (addr, key) = super::server();
    let app = start(super::video::config(dir, addr, key, video));
    (addr, key, app)
}

/// A node of the window's accessibility tree: `nsh_testing` returns its
/// own type but does not export its name.
#[derive(Clone, Debug)]
pub struct Node {
    pub role: Option<AccessibilityRole>,
    pub name: String,
    pub selected: bool,
    pub checked: Option<Checked>,
    pub pressed: Option<Checked>,
    pub expanded: Option<bool>,
    pub value: Option<String>,
    pub disabled: bool,
}

/// Every node of the window's accessibility tree, flattened.
pub fn nodes(app: &Headless) -> Vec<Node> {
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
            checked: n.checked,
            pressed: n.pressed,
            expanded: n.expanded,
            value: n.value.clone(),
            disabled: n.disabled,
        });
        stack.extend(n.children);
    }
    out
}

/// The names of the nodes inside an alert named `alert`, which a screen
/// reader hears once the alert appears.
pub fn in_alert(app: &Headless, alert: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack: Vec<_> = (app.screen().accessibility(None).unwrap().into_iter())
        .map(|n| (n, false))
        .collect();
    while let Some((n, inside)) = stack.pop() {
        if inside {
            out.push(n.name.clone());
        }
        let alert_here = n.role == Some(AccessibilityRole::Alert) && n.name == alert;
        stack.extend(n.children.into_iter().map(|c| (c, inside || alert_here)));
    }
    out
}

pub fn named(app: &Headless, name: &str) -> Option<Node> {
    nodes(app).into_iter().find(|n| n.name == name)
}

/// The seconds 立即重试 says the core waits, which its value names last,
/// after 正在重连 and why the last try failed.
pub fn seconds_left(app: &Headless) -> Option<u32> {
    let value = named(app, "立即重试")?.value?;
    let mut parts = value.strip_prefix("正在重连，")?.split('，');
    let left = parts.next_back()?.strip_suffix(" s")?.parse().ok();
    parts.next_back().filter(|why| !why.is_empty())?;
    left
}

/// The value of the view named `name` that has one, as a picker beside a
/// menu button of the same name.
pub fn picked(app: &Headless, name: &str) -> Option<String> {
    nodes(app)
        .into_iter()
        .filter(|n| n.name == name)
        .find_map(|n| n.value)
}

pub fn until(app: &mut Headless, what: &str, done: impl Fn(&Headless) -> bool) {
    let deadline = std::time::Instant::now() + WAIT;
    while !done(app) {
        if std::time::Instant::now() > deadline {
            let tree: Vec<_> = nodes(app)
                .into_iter()
                .filter(|n| n.role.is_some())
                .collect();
            panic!("{what} never happened; the tree: {tree:#?}");
        }
        app.wait(Duration::from_millis(50)).unwrap();
    }
}

/// `until`, for what only a step reads: the windows, whether the app quit.
pub fn until_step(app: &mut Headless, what: &str, mut done: impl FnMut(&mut Headless) -> bool) {
    let deadline = std::time::Instant::now() + WAIT;
    while !done(app) {
        assert!(
            std::time::Instant::now() < deadline,
            "{what} never happened"
        );
        app.wait(Duration::from_millis(50)).unwrap();
    }
}

/// The message field takes a message: the link is up, as the core has
/// it.
pub fn sends(app: &Headless) -> bool {
    app.screen().enabled("id:message").unwrap_or(false)
}

/// Opens the chat panel, which starts closed, once the stage shows its
/// toggle.
pub fn open_chat(app: &mut Headless) {
    app.wait_for_within("id:chat-toggle", WAIT).unwrap();
    if app.screen().count("id:chat-panel").unwrap() == 0 {
        app.press("id:chat-toggle").unwrap();
    }
    app.wait_for_within("id:message", WAIT).unwrap();
}

pub fn to_front(app: &mut Headless, front: bool) {
    app.set_environment("the app in front", |e| {
        e.lifecycle = match front {
            true => Lifecycle::Active,
            false => Lifecycle::Inactive,
        };
    })
    .unwrap();
}

/// The row of this user's message `text`, with its state after it while
/// it has one: none once the server confirmed it.
pub fn message_row(app: &Headless, text: &str) -> Option<String> {
    let said = format!("：{text}");
    let with_state = format!("{said}，");
    (nodes(app).into_iter())
        .map(|n| n.name)
        .find(|n| n.ends_with(&said) || n.contains(&with_state))
}

/// Copies a new member invite to the shown server with the column's
/// invite key, and returns what it carries.
pub fn copy_invite(app: &mut Headless) -> Option<howl_client::Token> {
    let before = app.screen().clipboard().map(str::to_owned);
    app.press("id:invite").unwrap();
    until(app, "a new invite copied", |a| {
        let now = a.screen().clipboard();
        now.is_some_and(|c| Invite::parse(c).is_some()) && now.map(str::to_owned) != before
    });
    Invite::parse(app.screen().clipboard().unwrap())
        .unwrap()
        .token
}

pub fn pressed(app: &Headless, name: &str) -> Option<Checked> {
    named(app, name).and_then(|n| n.pressed)
}

/// The window's width in these tests.
pub const WIDTH: f32 = 1280.0;
/// The window's height in these tests.
pub const HEIGHT: f32 = 800.0;

/// The middle of the stage, across.
pub fn stage_middle(app: &Headless) -> f32 {
    let (x, _, w, _) = place(app, "id:stage");
    x + w / 2.0
}

pub fn start(config: Config) -> Driver {
    start_on(Os::MacOs, config)
}

pub fn start_on(os: Os, config: Config) -> Driver {
    Driver::launch(engine(os, config))
}

pub fn start_with_link(config: Config, link: &str) -> Driver {
    Driver::launch_with_link(engine(Os::MacOs, config), link)
}

pub fn start_speaking(language: &str, config: Config) -> Driver {
    let mut engine = engine(Os::MacOs, config);
    speak(&mut engine, language);
    Driver::launch(engine)
}

/// The system language of the tests that read the Chinese words.
pub const CHINESE: &str = "zh-Hans-CN";

/// Sets the system's language: its locale and its first preferred one.
pub fn speak(engine: &mut EngineConfig, language: &str) {
    let locale = Locale::parse(language).expect(language);
    engine.environment.locale = locale;
    engine.environment.locale_settings.languages = Languages::one(locale);
}

pub fn engine(os: Os, mut config: Config) -> EngineConfig {
    if config.media.is_none() {
        config.media = Some(Box::new(Silent::default()));
    }
    configure(config);
    let mut engine = EngineConfig {
        viewport: size(px(WIDTH), px(HEIGHT)),
        ..EngineConfig::new(root())
    };
    engine.environment.os = os;
    speak(&mut engine, CHINESE);
    engine
}

/// Starts the app in a 1280 × 800 macOS window with `config` and custom `media`.
pub fn start_with(mut config: Config, media: impl Media) -> Driver {
    config.media = Some(Box::new(media));
    start(config)
}

/// Where the view `selector` names is: x, y, width, height.
pub fn place(app: &Headless, selector: &str) -> (f32, f32, f32, f32) {
    let l = app.screen().layout(selector).unwrap().expect(selector);
    let b = l.bounds;
    (b.origin.x.0, b.origin.y.0, b.size.width.0, b.size.height.0)
}

/// Whether a layout animation has moved the view `selector` names since
/// this call.
pub fn track_layout_motion(app: &mut Headless, selector: &str) -> Arc<AtomicBool> {
    let target = app.screen().id(selector).unwrap();
    let moved = Arc::new(AtomicBool::new(false));
    let seen = moved.clone();
    app.observe(move |_, batch| {
        // A batch can switch transitions before the target's frame.
        let mut animated = false;
        for item in &batch.items {
            match item {
                MountItem::LayoutAnimation(a) => {
                    animated = a.update.is_some_and(|t| t.run_ms() > 0.0);
                }
                MountItem::Frame { id, .. } if *id == target && animated => {
                    seen.store(true, Ordering::Relaxed);
                }
                _ => {}
            }
        }
    });
    moved
}

/// The least size the window `id` was opened with, if it has one.
pub fn least_window(app: &Headless, id: &str) -> Option<Size<Points>> {
    let opened = (app.screen().commands().iter()).rev().find_map(|(_, c)| {
        let Command::Desktop(d) = c else { return None };
        match &**d {
            DesktopCommand::OpenWindow(o) if o.options.id == id => Some(&o.options),
            _ => None,
        }
    });
    opened.expect(id).attributes.min_size.flatten()
}

/// The palette of these tests' window: the light look the system has
/// here.
pub fn palette() -> Palette {
    Theme::Light.palette()
}

/// `0xRRGGBBAA`, as the screen reports a color.
pub fn packed(c: Rgba) -> u32 {
    c.to_packed().0
}

/// The color of the text `selector` names.
pub fn ink_of_text(app: &Headless, selector: &str) -> u32 {
    app.screen().span_style(selector).unwrap().color.0
}

/// The opacity the view `selector` names shows with, its parents' included.
pub fn opacity(app: &Headless, selector: &str) -> f32 {
    let style = app.screen().view_style(selector).unwrap();
    style.expect(selector).effective_opacity
}

/// Observed mount-item state keyed by view node id.
#[derive(Clone)]
pub struct Observed<T>(Arc<Mutex<HashMap<u32, T>>>);

impl<T> Default for Observed<T> {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(HashMap::new())))
    }
}

impl<T: Clone + Send + 'static> Observed<T> {
    fn watch_items(
        app: &mut Headless,
        mut extract: impl FnMut(&MountItem) -> Option<(u32, T)> + Send + 'static,
    ) -> Self {
        let obs = Self::default();
        let seen = obs.0.clone();
        app.observe(move |_, batch| {
            for item in &batch.items {
                if let Some((id, val)) = extract(item) {
                    seen.lock().unwrap().insert(id, val);
                }
            }
        });
        obs
    }

    fn by_id(&self, app: &Headless, selector: &str) -> Option<T> {
        let id = app.screen().id(selector).ok()?;
        self.0.lock().unwrap().get(&id).cloned()
    }

    fn inside_first(&self, app: &Headless, selector: &str) -> Option<T> {
        let seen = self.0.lock().unwrap();
        inside(app, selector)
            .into_iter()
            .find_map(|id| seen.get(&id).cloned())
    }
}

/// The icons' colors by view, from the drawings the window applies after this call.
pub type Inks = Observed<Vec<u32>>;
/// Whether each icon fills a shape or only strokes its lines.
pub type Fills = Observed<bool>;
/// The ring colors of views, `0xRRGGBBAA`.
pub type Rings = Observed<u32>;
/// How a screen reader hears each view change.
pub type Live = Observed<LiveRegion>;

impl Inks {
    pub fn watch(app: &mut Headless) -> Inks {
        Observed::watch_items(app, |item| match item {
            MountItem::Canvas { id, drawing } => {
                let mut colors: Vec<u32> = drawing
                    .ops
                    .iter()
                    .filter_map(|op| match op {
                        CanvasOp::FillStyle(Paint::Color(c))
                        | CanvasOp::StrokeStyle(Paint::Color(c)) => Some(c.0),
                        _ => None,
                    })
                    .collect();
                colors.sort_unstable();
                colors.dedup();
                Some((*id, colors))
            }
            _ => None,
        })
    }

    pub fn of(&self, app: &Headless, selector: &str) -> Vec<u32> {
        self.inside_first(app, selector).unwrap_or_default()
    }
}

/// The view `selector` names and the views inside it, in layout order.
fn inside(app: &Headless, selector: &str) -> Vec<u32> {
    let Ok(within) = app.screen().id(selector) else {
        return Vec::new();
    };
    let nodes = app.screen().layout_nodes();
    let parent: HashMap<_, _> = nodes.iter().map(|n| (n.id, n.parent)).collect();
    let inside = |mut id| loop {
        if id == within {
            return true;
        }
        match parent.get(&id) {
            Some(&p) if p != id => id = p,
            _ => return false,
        }
    };
    nodes
        .iter()
        .map(|n| n.id)
        .filter(|&id| inside(id))
        .collect()
}

impl Fills {
    pub fn watch(app: &mut Headless) -> Fills {
        Observed::watch_items(app, |item| match item {
            MountItem::Canvas { id, drawing } => Some((
                *id,
                drawing
                    .ops
                    .iter()
                    .any(|op| matches!(op, CanvasOp::Fill(..) | CanvasOp::FillRect(_))),
            )),
            _ => None,
        })
    }

    pub fn of(&self, app: &Headless, selector: &str) -> Option<bool> {
        self.inside_first(app, selector)
    }
}

impl Rings {
    pub fn watch(app: &mut Headless) -> Rings {
        Observed::watch_items(app, |item| match item {
            MountItem::ViewStyle { id, style } => Some((*id, style.borders.colors[0].0)),
            _ => None,
        })
    }

    pub fn of(&self, app: &Headless, selector: &str) -> Option<u32> {
        self.by_id(app, selector)
    }
}

impl Live {
    pub fn watch(app: &mut Headless) -> Live {
        Observed::watch_items(app, |item| match item {
            MountItem::ViewProps { id, props } => Some((*id, props.accessibility.live_region)),
            _ => None,
        })
    }

    pub fn of(&self, app: &Headless, selector: &str) -> Option<LiveRegion> {
        self.by_id(app, selector)
    }
}

/// The pointer moves over the watched picture, which shows its controls.
pub fn point_at_picture(app: &mut Headless) {
    app.hover("id:player").unwrap();
    app.settle();
}
