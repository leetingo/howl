//! Every popup of the desktop app opens here, one function per kind. A
//! caller says which popup it is and what is in it; the tables below say
//! where it goes and how wide it is. `howl-checks` refuses the raw calls
//! elsewhere, and `tests/popups.rs` measures every entry of the tables.
//!
//! 1. A value menu is exactly as wide as its button and shares both its
//!    edges, under it, or over it without room below. A label too long for
//!    its row is cut, a device's name in the middle and the rest at the end;
//!    a tooltip and the screen reader give it whole.
//! 2. The controls that stand under one another share one width, `Column`.
//!    Switches and segments keep their size and share the end edge.
//! 3. An action menu is as wide as its items, between `MENU_MIN_WIDTH` and
//!    `MENU_MAX_WIDTH`. It shares the edge of its key from which it opens
//!    toward the middle of the window.
//! 4. A context menu is the system's, at the pointer, or at its row when the
//!    keyboard opens it.
//! 5. A drawn popup stays in its window, not only on the screen,
//!    `POPUP_MARGIN` from each side: it flips, then shifts, then scrolls.
//! 6. A press on a key opens its popup at the key, never at the pointer.
//! 7. A popup opened from inside a popover may cover it, and keeps the rules
//!    above.

use std::rc::Rc;
use std::time::Duration;

use howl_ui::motion::{Feedback, Presence};
use howl_ui::theme::{self, colors};
use howl_ui::{icons, strings};
use nsh_core::color::Rgba;
use nsh_core::element::ImageSrc;
use nsh_core::element::desktop::{self, current_window};
use nsh_core::keymap::When;
use nsh_core::overlay::{Align, OverlayAnchor, OverlayConfig, Placement, place_fitted};
use nsh_core::prelude::*;
use nsh_core::{
    AccessibilityValue, Checked, EllipsizeMode, Measurement, ScrollAlignment, TouchEvent,
    TouchPhase, TransformOrigin,
};

use crate::look;
use crate::parts::{Typeset, fluent, icon, tip, width_of};

macro_rules! table {
    ($(#[$doc:meta])* $name:ident { $($(#[$item:meta])* $entry:ident,)* }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($(#[$item])* $entry,)* }

        impl $name {
            pub const ALL: &[Self] = &[$(Self::$entry,)*];
        }
    };
}

table! {
    /// The buttons that show a value and list what else it can be.
    ValueMenu {
        InputDevice,
        OutputDevice,
        AudioInput,
        AudioOutput,
        RelayLimit,
        VoiceQuality,
        ShareQuality,
        FrameRate,
        Bitrate,
    }
}

table! {
    /// The keys that list what can be done.
    ActionMenu {
        /// The server's name over its channels.
        Server,
        /// The user's own avatar on the dock.
        Status,
        /// The user's picture on one server, on 个人资料.
        Avatar,
        ServerIcon,
        ChannelIcon,
        Channel,
        Member,
        /// ⋯ on the bar under a big picture.
        Player,
        /// ⋯ over the big preview.
        Preview,
    }
}

table! {
    /// The cards that open over the window.
    Popover {
        Person,
        Bot,
        /// Who came and went, from their line in the chat.
        Events,
        Inbox,
        /// The inbox before there is a dock.
        WelcomeInbox,
        Network,
        Live,
        Audio,
    }
}

/// The controls that stand under one another.
#[derive(Clone, Copy)]
enum Column {
    /// A page of a settings window, whose fields are as wide.
    Page,
    /// A popover over the call bar.
    Popover,
    /// The channels' list, where each row's name has a field of its own.
    Channels,
}

impl Column {
    fn width(self) -> f32 {
        match self {
            Column::Page => theme::VALUE_WIDTH,
            Column::Popover => theme::VALUE_WIDTH_POPOVER,
            Column::Channels => theme::VALUE_WIDTH_CHANNELS,
        }
    }
}

impl ValueMenu {
    fn column(self) -> Column {
        match self {
            Self::InputDevice | Self::OutputDevice | Self::RelayLimit => Column::Page,
            Self::VoiceQuality => Column::Channels,
            Self::AudioInput
            | Self::AudioOutput
            | Self::ShareQuality
            | Self::FrameRate
            | Self::Bitrate => Column::Popover,
        }
    }

    /// Two devices of one maker often differ only at the end of the name.
    fn cut(self) -> EllipsizeMode {
        match self {
            Self::InputDevice | Self::OutputDevice | Self::AudioInput | Self::AudioOutput => {
                EllipsizeMode::Middle
            }
            _ => EllipsizeMode::Tail,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::InputDevice => "input-device",
            Self::OutputDevice => "output-device",
            Self::AudioInput => "audio-input",
            Self::AudioOutput => "audio-output",
            Self::RelayLimit => "relay-limit",
            Self::VoiceQuality => "voice-quality",
            Self::ShareQuality => "quality",
            Self::FrameRate => "fps",
            Self::Bitrate => "bitrate",
        }
    }
}

impl ActionMenu {
    /// Over the keys at the foot of the window, under the others.
    fn place(self) -> Placement {
        match self {
            Self::Status | Self::Player => Placement::Top,
            _ => Placement::Bottom,
        }
    }
}

impl Popover {
    fn width(self) -> f32 {
        match self {
            Self::Person | Self::Bot | Self::Events => theme::POPOVER_WIDTH,
            Self::Inbox | Self::WelcomeInbox => theme::INBOX_WIDTH,
            Self::Network => theme::NET_PANEL_WIDTH,
            Self::Live | Self::Audio => theme::POPOVER_VALUE_WIDTH,
        }
    }

    fn spot(self) -> Spot {
        match self {
            Self::Person | Self::Bot => Spot::new(Placement::Bottom, Align::Center, 0.0),
            Self::Events => Spot::new(Placement::Top, Align::Center, 0.0),
            Self::Inbox | Self::Network => Spot::new(Placement::Top, Align::Start, theme::SPACE_6),
            Self::WelcomeInbox => Spot::new(Placement::Bottom, Align::End, theme::SPACE_6),
            Self::Live => Spot::new(Placement::Top, Align::Center, theme::SPACE_6),
            // Over the call bar, not only over its key.
            Self::Audio => Spot::new(Placement::Top, Align::End, theme::SPACE_8 + theme::SPACE_4),
        }
    }

    /// Drawn as the dock and the call bar under it are.
    fn glass(self) -> bool {
        !matches!(self, Self::Person | Self::Bot | Self::Events)
    }

    /// Its content has a list of its own that scrolls under a fixed head.
    fn scrolls(self) -> bool {
        matches!(self, Self::Inbox | Self::WelcomeInbox)
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Person => "popover",
            Self::Bot => "bot-card",
            Self::Events => "presence-events",
            Self::Inbox | Self::WelcomeInbox => "inbox",
            Self::Network => "network",
            Self::Live => "my-live",
            Self::Audio => "audio-settings",
        }
    }
}

#[derive(Clone, Copy)]
struct Spot {
    place: Placement,
    /// `None`: with the side of its key from which it opens toward the
    /// middle of the window.
    align: Option<Align>,
    gap: f32,
}

impl Spot {
    fn new(place: Placement, align: Align, gap: f32) -> Self {
        Self {
            place,
            align: Some(align),
            gap,
        }
    }

    fn align(self, anchor: Bounds<Points>, window: Size<Points>) -> Align {
        let middle = anchor.origin.x.0 + theme::half(anchor.size.width.0);
        self.align
            .unwrap_or(if middle < theme::half(window.width.0) {
                Align::Start
            } else {
                Align::End
            })
    }
}

/// What a popup hangs on.
#[derive(Clone, Copy)]
pub enum Trigger<T> {
    Key(ElementRef),
    /// A key inside a part of the window that the popup clears, all of it.
    Within(ElementRef, ElementRef),
    /// A card that many rows share is told which one opened it.
    At(fn(T) -> At),
}

/// What was pressed, or where a context menu's event says: the pointer, or
/// the row's corner when the keyboard or a screen reader asked.
#[derive(Clone, Copy)]
pub enum At {
    View(ElementRef),
    Pointer(Point<Points>),
}

impl PartialEq for At {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::View(a), Self::View(b)) => a.node() == b.node(),
            (Self::Pointer(a), Self::Pointer(b)) => a == b,
            _ => false,
        }
    }
}

/// A card over the window while `presence` lasts; a press outside it and
/// Escape `close` it.
pub fn popover<T: Copy + PartialEq + 'static>(
    which: Popover,
    presence: Presence<T>,
    trigger: Trigger<T>,
    close: impl Fn() + Copy + 'static,
    content: View,
) -> impl IntoElement {
    let surface = if which.glass() {
        look::floating(view().rounded(px(look::radius_float())))
            .text_color(move || colors().text_primary)
    } else {
        look::popover_surface()
    };
    let surface = surface.test_id(which.id()).child(if which.scrolls() {
        content.flex_shrink(1.0).min_h(px(0.0)).into_element()
    } else {
        scroll()
            .flex_shrink(1.0)
            .min_h(px(0.0))
            .child(content)
            .into_element()
    });
    panel(
        which.spot(),
        presence,
        trigger,
        close,
        move || which.width(),
        surface,
    )
}

/// A popup against its trigger, growing out of it. The core lets a popup go
/// past the window, as far as the screen has room: [`fitted`] keeps it in.
fn panel<T: Copy + PartialEq + 'static>(
    spot: Spot,
    presence: Presence<T>,
    trigger: Trigger<T>,
    close: impl Fn() + Copy + 'static,
    width: impl Fn() -> f32 + Copy + 'static,
    surface: View,
) -> impl IntoElement {
    let around = current_window();
    // `window()` is the main window's size, wherever the popup is.
    let window = computed(move || {
        around
            .state()
            .map_or_else(window, |state| state.content_bounds.size)
    });
    let position = signal(None::<OverlayPosition>);
    // Where it hangs, and what it grows out of.
    let anchor = signal(None::<Bounds<Points>>);
    let from = signal(None);
    // Its height with nothing in the way.
    let height = signal(0.0_f32);
    let wide = move || width().min(window.get().width.0 - 2.0 * theme::POPUP_MARGIN);
    let fit = computed(move || {
        let extent = size(px(wide()), px(height.get()));
        anchor
            .get()
            .map(|at| fitted(at, extent, window.get(), spot))
    });
    // A second click can move the same popup while it is closing.
    let hook = move || match trigger {
        Trigger::Key(key) | Trigger::Within(key, _) => Some(At::View(key)),
        Trigger::At(read) => presence.get().map(read),
    };
    let grows = match trigger {
        Trigger::Within(_, key) => Some(key),
        _ => None,
    };
    let moves = move || {
        let _ = (position.get(), window.get());
    };
    effect(move || {
        moves();
        let place = move |b: Bounds<Points>| {
            anchor.set(Some(b));
            if grows.is_none() {
                from.set(Some(center(b.origin, b.size)));
            }
        };
        match hook() {
            Some(At::View(view)) => measured(view, place),
            Some(At::Pointer(at)) => place(Bounds::new(at, size(px(0.0), px(0.0)))),
            None => {}
        }
        if let Some(key) = grows {
            measured(key, move |b| from.set(Some(center(b.origin, b.size))));
        }
    });
    let on_view = move || matches!(hook(), Some(At::View(_)));
    // A popup never outlives the sight of its key, as when the page under
    // it scrolls.
    effect(move || {
        if let Some(b) = anchor.get().filter(|_| on_view())
            && (b.bottom().0 <= 0.0 || b.origin.y >= window.get().height)
        {
            close();
        }
    });
    let place = move || fit.get().map_or(spot.place, |f| f.place);
    let align = move || fit.get().map_or(Align::Start, |f| f.align);
    let most = move || {
        let window = window.get().height.0 - 2.0 * theme::POPUP_MARGIN;
        let in_window = fit.get().map_or(window, |f| f.room);
        let on_screen = position.get().map_or(window, |p| p.available.height.0);
        in_window.min(on_screen).min(window)
    };
    let layer = overlay()
        .margin(px(theme::POPUP_MARGIN))
        .offset(px(spot.gap))
        .placement(place)
        .align(align)
        // The key is followed as it moves, until the window's edge is in
        // the way.
        .anchor_to(move || {
            let moved = fit.get().and_then(|f| f.moved);
            let view = match hook() {
                Some(At::View(view)) if moved.is_none() => view.node(),
                _ => None,
            };
            match (view, moved.or(anchor.get())) {
                (Some(view), _) => OverlayAnchor::Node(view),
                (None, Some(at)) => OverlayAnchor::Bounds(at),
                (None, None) => OverlayAnchor::None,
            }
        })
        .on_press_outside(move |at: &Point<Points>| {
            // The press on its key is the key's to answer.
            let on_key =
                untracked(on_view) && anchor.get_untracked().is_some_and(|b| b.contains(at));
            if !on_key {
                close();
            }
        })
        .on_cancel(close)
        .on_position(move |pos: &OverlayPosition| position.set(Some(*pos)));
    let grown = presence.progress;
    let surface = presence
        .layer(surface)
        .w(move || px(wide()))
        .max_h(move || px(most()))
        .on_layout(move |b: &Bounds<Points>| {
            // At its greatest it says nothing of what it would be.
            let now = b.size.height.0;
            let cut = now >= untracked(most) - 0.5;
            height.update(|h| *h = if cut { h.max(now) } else { now });
        })
        .style_with(move |s| {
            let pos = position.get();
            let fallback = match align() {
                Align::Start => 0.0,
                Align::End => 1.0,
                _ => 0.5,
            };
            let origin = pos
                .zip(from.get())
                .map_or(fallback, |(pos, at)| pivot(pos, at));
            let (x, y) = match pos.map_or(spot.place, |pos| pos.placement) {
                Placement::Top => (origin, 1.0),
                Placement::Bottom => (origin, 0.0),
                Placement::Left => (1.0, origin),
                Placement::Right => (0.0, origin),
            };
            s.transform_origin(TransformOrigin {
                x: relative(x),
                y: relative(y),
                ..TransformOrigin::CENTER
            })
        })
        .bind_scale(&grown.interpolate(&[0.0, 0.84, 1.0], &[0.72, 1.009, 1.0]));
    layer.child(surface)
}

/// How a popup fits its window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Fit {
    place: Placement,
    align: Align,
    /// The height it may take there.
    room: f32,
    /// The anchor moved along its side by as much as the window's edge
    /// moves the popup, if it does.
    moved: Option<Bounds<Points>>,
}

/// A popup of `extent` against `anchor` in a window of `window`: on the
/// other side if only that has room for it, then along the side until it is
/// in.
fn fitted(anchor: Bounds<Points>, extent: Size<Points>, window: Size<Points>, spot: Spot) -> Fit {
    let margin = px(theme::POPUP_MARGIN);
    let area = Bounds::new(
        point(margin, margin),
        size(window.width - margin * 2.0, window.height - margin * 2.0),
    );
    let align = spot.align(anchor, window);
    let mut config = OverlayConfig::default();
    config.placement = spot.place;
    config.align = align;
    config.offset = px(spot.gap);
    let placed = place_fitted(anchor, extent, area, &config, false);
    let free = anchor.size.width - extent.width;
    let asked = match align {
        Align::Start => anchor.origin.x,
        Align::Center => anchor.origin.x + px(theme::half(free.0)),
        Align::End => anchor.origin.x + free,
    };
    let by = placed.origin.x - asked;
    Fit {
        place: placed.placement,
        align,
        room: placed.available.height.0,
        moved: (by.0.abs() > 0.01).then(|| {
            let origin = point(anchor.origin.x + by, anchor.origin.y);
            Bounds::new(origin, anchor.size)
        }),
    }
}

/// Tells where `view` is, once it is known.
fn measured(view: ElementRef, tell: impl FnOnce(Bounds<Points>) + 'static) {
    let bounds = view.measure();
    howl_ui::task::owned(async move {
        if let Some(m) = bounds.await {
            tell(Bounds::new(m.page, m.frame.size));
        }
    });
}

fn pivot(pos: OverlayPosition, from: Point<Points>) -> f32 {
    let b = pos.bounds;
    let (offset, extent) = match pos.placement {
        Placement::Top | Placement::Bottom => (from.x - b.origin.x, b.size.width),
        Placement::Left | Placement::Right => (from.y - b.origin.y, b.size.height),
    };
    (offset.0 / extent.0.max(1.0)).clamp(0.0, 1.0)
}

fn center(origin: Point<Points>, size: Size<Points>) -> Point<Points> {
    point(
        origin.x + px(theme::half(size.width.0)),
        origin.y + px(theme::half(size.height.0)),
    )
}

/// A row of a menu, drawn or the system's.
#[derive(Clone)]
pub struct MenuItem {
    label: String,
    detail: Option<String>,
    icon: Option<&'static str>,
    shortcut: Option<&'static str>,
    checked: Option<bool>,
    destructive: bool,
    disabled: bool,
    kind: Kind,
    select: Rc<dyn Fn()>,
}

#[derive(Clone)]
enum Kind {
    Item,
    Separator,
    Submenu(Vec<MenuItem>),
}

impl MenuItem {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            detail: None,
            icon: None,
            shortcut: None,
            checked: None,
            destructive: false,
            disabled: false,
            kind: Kind::Item,
            select: Rc::new(|| {}),
        }
    }

    pub fn separator() -> Self {
        Self {
            kind: Kind::Separator,
            ..Self::new("")
        }
    }

    /// Beside its item in the system's menu. A drawn menu has no second
    /// panel to keep in the window: there it is a titled part of the list.
    pub fn submenu(label: impl Into<String>, items: impl IntoIterator<Item = MenuItem>) -> Self {
        Self {
            kind: Kind::Submenu(items.into_iter().collect()),
            ..Self::new(label)
        }
    }

    pub fn subtitle(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn icon(mut self, name: &'static str) -> Self {
        self.icon = Some(name);
        self
    }

    pub fn shortcut(mut self, keystroke: &'static str) -> Self {
        self.shortcut = Some(keystroke);
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }

    pub fn destructive(mut self, destructive: bool) -> Self {
        self.destructive = destructive;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_select(mut self, select: impl Fn() + 'static) -> Self {
        self.select = Rc::new(select);
        self
    }

    fn can_choose(&self) -> bool {
        matches!(self.kind, Kind::Item) && !self.disabled
    }

    fn native(self) -> desktop::MenuItem {
        let mut item = match self.kind {
            Kind::Separator => return desktop::MenuItem::separator(),
            Kind::Submenu(items) => {
                let items = items.into_iter().map(MenuItem::native);
                return desktop::MenuItem::submenu(self.label, items);
            }
            Kind::Item => desktop::MenuItem::new(self.label),
        };
        if let Some(detail) = self.detail {
            item = item.subtitle(detail);
        }
        if let Some(shortcut) = self.shortcut {
            item = item.shortcut(shortcut);
        }
        if let Some(checked) = self.checked {
            item = item.checked(checked);
        }
        if let Some(svg) = self.icon.and_then(shown_icon).and_then(icons::svg) {
            item = item.icon(ImageSrc::svg_markup(svg));
        }
        let select = self.select;
        item.disabled(self.disabled)
            .destructive(self.destructive)
            .on_select(move || select())
    }
}

/// Windows' menus show an item's icon, macOS's none.
fn shown_icon(name: &'static str) -> Option<&'static str> {
    fluent().then_some(name)
}

/// The system's menu about what was clicked.
pub fn context_menu(items: Vec<MenuItem>, at: At) {
    if items.is_empty() {
        return;
    }
    let items: Vec<_> = items.into_iter().map(MenuItem::native).collect();
    match at {
        At::Pointer(at) => drop(desktop::popup_menu_at(items, at)),
        At::View(row) => {
            let measured = row.measure();
            howl_ui::task::owned(async move {
                if let Some(m) = measured.await {
                    let under = point(m.page.x, m.page.y + m.frame.size.height);
                    drop(desktop::popup_menu_at(items, under));
                }
            });
        }
    }
}

/// `key`, whose press opens the menu of `items`; `open` says while it is.
pub fn action_menu(
    which: ActionMenu,
    open: Signal<bool>,
    key: View,
    items: impl Fn() -> Vec<MenuItem> + 'static,
) -> View {
    let menu = Menu::new(open);
    with_menu(
        key,
        menu,
        items,
        |_| None,
        move |presence, key| {
            let width = menu.rows.with(|rows| natural(rows));
            let marks = menu.marks();
            panel(
                Spot {
                    place: which.place(),
                    align: None,
                    gap: theme::SPACE_2,
                },
                presence,
                Trigger::Key(key),
                move || menu.close(),
                move || width,
                rows(menu, EllipsizeMode::Tail, move || width - around(marks)),
            )
            .into_element()
        },
    )
}

/// A button that shows `value`, what `name` is set to, and whose press lists
/// `items`, the one set checked.
pub fn value_menu(
    which: ValueMenu,
    name: impl Fn() -> String + 'static,
    value: impl Fn() -> String + Clone + 'static,
    items: impl Fn() -> Vec<MenuItem> + 'static,
) -> View {
    let menu = Menu::new(signal(false));
    let width = signal(which.column().width());
    // A combo box's one chevron on Windows, a pop-up button's two on macOS.
    let (radius, chevron) = if fluent() {
        (theme::RADIUS_FLUENT_ROW, "chevron-down")
    } else {
        (theme::RADIUS_CONTROL, "chevrons-up-down")
    };
    let current = value.clone();
    let key = view()
        .w(px(which.column().width()))
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .h(px(theme::HIT_MIN))
        .pl(px(theme::SPACE_5))
        .pr(px(theme::SPACE_4))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_3))
        .rounded(px(radius))
        .bg(move || colors().fill_key)
        // No scale on hover: its edges are its menu's.
        .focus_ring()
        .cursor_pointer()
        .hover(|s| s.opacity(0.92))
        .active(|s| s.opacity(0.78))
        .role(AccessibilityRole::Button)
        .label(name)
        .accessibility_value(move || {
            Some(AccessibilityValue {
                text: Some(current().into()),
                ..AccessibilityValue::default()
            })
        })
        .test_id(which.id())
        .on_layout(move |b: &Bounds<Points>| width.set(b.size.width.0))
        .child(view().flex_1().min_w(px(0.0)).child(line(
            value,
            which.cut(),
            move || {
                let rest = theme::SPACE_5 + theme::SPACE_3 + theme::ICON_XS + theme::SPACE_4;
                width.get() - rest
            },
            move || colors().text_primary,
        )))
        .child(icon(chevron, theme::ICON_XS, move || {
            colors().text_tertiary
        }));
    let set = |items: &[MenuItem]| items.iter().position(|i| i.checked == Some(true));
    with_menu(key, menu, items, set, move |presence, key| {
        panel(
            Spot::new(Placement::Bottom, Align::Start, theme::SPACE_2),
            presence,
            Trigger::Key(key),
            move || menu.close(),
            move || width.get(),
            rows(menu, which.cut(), move || width.get() - around(true)),
        )
        .into_element()
    })
}

/// How long letters typed one after another count as one word.
const TYPING: Duration = Duration::from_secs(1);

/// A drawn menu: whether it is open, and the row the keys or the pointer are
/// on.
#[derive(Clone, Copy)]
struct Menu {
    open: Signal<bool>,
    rows: Stored<Vec<MenuItem>>,
    /// The list and the rows that show, for a press that goes on to them.
    list: ElementRef,
    views: Stored<Vec<(usize, ElementRef)>>,
    lit: Signal<Option<usize>>,
    /// The button went down on the key and is not up yet: a release on a
    /// row chooses it.
    held: Signal<bool>,
    typed: Signal<String>,
    /// How many letters were typed, so a late end of a word ends no newer one.
    strokes: Signal<u32>,
}

impl Menu {
    fn new(open: Signal<bool>) -> Self {
        Self {
            open,
            rows: stored(Vec::new()),
            list: element_ref(),
            views: stored(Vec::new()),
            lit: signal(None),
            held: signal(false),
            typed: signal(String::new()),
            strokes: signal(0),
        }
    }

    fn show(self, items: Vec<MenuItem>, lit: Option<usize>) -> bool {
        if items.is_empty() {
            return false;
        }
        self.rows.replace(items);
        self.views.replace(Vec::new());
        self.lit.set(lit);
        self.typed.set(String::new());
        self.open.set(true);
        true
    }

    fn close(self) {
        self.open.set(false);
    }

    /// Some of its rows are checked or not, so all leave room for the check.
    fn marks(self) -> bool {
        self.rows
            .with(|rows| rows.iter().any(|r| r.checked.is_some()))
    }

    fn choose(self, at: usize) {
        if !self.open.get_untracked() {
            return;
        }
        let item = self.rows.with(|rows| rows.get(at).cloned());
        if let Some(item) = item.filter(MenuItem::can_choose) {
            self.close();
            (item.select)();
        }
    }

    /// The press that opened it goes on: over a row it lights it, and lets go
    /// there it chooses it. The core tells the press's own view alone.
    fn dragged(self, e: &TouchEvent) {
        let ends = matches!(e.phase, TouchPhase::End | TouchPhase::Cancel);
        if !self.held.get_untracked() {
            return;
        }
        if ends {
            // The key's press hears of the same release, and needs to know.
            howl_ui::task::owned(async move {
                next_frame().await;
                self.held.set(false);
            });
        }
        let Some(at) = e.points.first().map(|p| p.page) else {
            return;
        };
        if matches!(e.phase, TouchPhase::Start | TouchPhase::Cancel) {
            return;
        }
        let list = self.list.measure();
        let views: Vec<_> = self
            .views
            .with(|v| v.iter().map(|(n, view)| (*n, view.measure())).collect());
        howl_ui::task::owned(async move {
            let over = |m: Option<Measurement>| {
                m.is_some_and(|m| Bounds::new(m.page, m.frame.size).contains(&at))
            };
            let mut found = None;
            if over(list.await) {
                for (n, view) in views {
                    if over(view.await) {
                        found = Some(n);
                    }
                }
            }
            if ends {
                if let Some(n) = found {
                    self.choose(n);
                }
            } else {
                let can = |n: &usize| self.rows.with(|r| r[*n].can_choose());
                self.lit.set(found.filter(can));
            }
        });
    }

    /// Lights the next row that can be chosen after `from`, or before it.
    fn step(self, from: Option<usize>, back: bool) {
        let next = self.rows.with(|rows| {
            let mut can = (0..rows.len()).filter(|at| rows[*at].can_choose());
            match (from, back) {
                (None, false) => can.next(),
                (None, true) => can.next_back(),
                (Some(from), false) => can.find(|at| *at > from),
                (Some(from), true) => can.rfind(|at| *at < from),
            }
        });
        if next.is_some() {
            self.lit.set(next);
        }
    }

    /// Lights the first row on from the one lit that starts with what was
    /// typed.
    fn type_ahead(self, text: &str) {
        let typed = self.typed.get_untracked() + &text.to_lowercase();
        let found = self.rows.with(|rows| {
            // A first letter goes on to the next row it starts.
            let from = match self.lit.get_untracked() {
                Some(lit) => lit + usize::from(typed.chars().count() == 1),
                None => 0,
            };
            (0..rows.len())
                .map(|by| (from + by) % rows.len())
                .find(|at| {
                    rows[*at].can_choose() && rows[*at].label.to_lowercase().starts_with(&typed)
                })
        });
        if found.is_some() {
            self.lit.set(found);
        }
        self.typed.set(typed);
        self.strokes.update(|n| *n += 1);
        let stroke = self.strokes.get_untracked();
        howl_ui::task::owned(async move {
            timer(TYPING).await;
            if self.strokes.get_untracked() == stroke {
                self.typed.set(String::new());
            }
        });
    }

    /// The keys while it is open. The focus stays on its key, or in the
    /// field a click left it in, so they are taken from what has it.
    fn keys(self) {
        let keys = || KeyOptions {
            when: When::Always,
            for_focus: true,
            ..KeyOptions::default()
        };
        let held = || KeyOptions {
            repeat: true,
            ..keys()
        };
        on_key_with("down", held(), move |_| {
            self.step(self.lit.get_untracked(), false)
        });
        on_key_with("up", held(), move |_| {
            self.step(self.lit.get_untracked(), true)
        });
        on_key_with("home", keys(), move |_| self.step(None, false));
        on_key_with("end", keys(), move |_| self.step(None, true));
        let choose = move || {
            if let Some(at) = self.lit.get_untracked() {
                self.choose(at);
            }
        };
        on_key_with("enter", keys(), move |_| choose());
        on_key_with("space", keys(), move |_| {
            if self.typed.with_untracked(String::is_empty) {
                choose();
            } else {
                self.type_ahead(" ");
            }
        });
        let on = KeyOptions {
            pass_through: true,
            ..keys()
        };
        on_key_with("tab", on, move |_| self.close());
        on_key_char(KeyOptions::default(), move |text| self.type_ahead(text));
    }
}

/// `key` with its menu. The button going down on it opens the menu, and the
/// same press may go on to a row and choose it there; Return, Space, Down
/// and Up open it from the keyboard. `set` finds the row to start on.
fn with_menu(
    key: View,
    menu: Menu,
    items: impl Fn() -> Vec<MenuItem> + 'static,
    set: fn(&[MenuItem]) -> Option<usize>,
    popup: impl Fn(Presence<()>, ElementRef) -> AnyElement + 'static,
) -> View {
    let at = element_ref();
    let focused = signal(false);
    let presence = Presence::while_open(move || menu.open.get());
    let show: Rc<dyn Fn() -> bool> = Rc::new(move || {
        let items = flat(items());
        let lit = set(&items);
        menu.show(items, lit)
    });
    let by_key: Rc<dyn Fn(bool)> = {
        let show = show.clone();
        Rc::new(move |back| {
            if show() && menu.lit.with_untracked(Option::is_none) {
                menu.step(None, back);
            }
        })
    };
    effect({
        let by_key = by_key.clone();
        move || {
            if menu.open.get() {
                menu.keys();
            } else if focused.get() {
                for (stroke, back) in [("down", false), ("up", true)] {
                    let by_key = by_key.clone();
                    let own = KeyOptions {
                        for_focus: true,
                        ..KeyOptions::default()
                    };
                    on_key_with(stroke, own, move |_| by_key(back));
                }
            }
        }
    });
    let lit = signal(None::<ElementRef>);
    provide_context(Lit(lit));
    key.element_ref(&at)
        .accessibility_state(move || AccessibilityState {
            expanded: Some(menu.open.get()),
            has_popup: true,
            ..AccessibilityState::default()
        })
        .accessibility_active_descendant(move || lit.get().filter(|_| menu.open.get()))
        .on_focus(move || focused.set(true))
        .on_blur(move || focused.set(false))
        .on_press_down(move |_: &PressEvent| {
            if !menu.open.get_untracked() {
                menu.held.set(show());
            }
        })
        .on_touch(move |e: &TouchEvent| menu.dragged(e))
        .on_press(move || {
            if menu.held.get_untracked() {
                menu.held.set(false);
            } else if menu.open.get_untracked() {
                menu.close();
            } else {
                by_key(false);
            }
        })
        .child(when(
            move || presence.mounted(),
            move || popup(presence, at),
        ))
}

/// The row the keys are on, which the menu's key tells the screen reader.
#[derive(Clone, Copy)]
struct Lit(Signal<Option<ElementRef>>);

/// `items` in one list: a submenu's after its title.
fn flat(items: Vec<MenuItem>) -> Vec<MenuItem> {
    let mut all = Vec::new();
    for mut item in items {
        if !all.is_empty() && matches!(item.kind, Kind::Submenu(_)) {
            all.push(MenuItem::separator());
        }
        let inner = match &mut item.kind {
            Kind::Submenu(inner) => std::mem::take(inner),
            _ => Vec::new(),
        };
        let more = !inner.is_empty();
        all.push(item);
        all.extend(inner);
        if more {
            all.push(MenuItem::separator());
        }
    }
    if matches!(all.last(), Some(i) if matches!(i.kind, Kind::Separator)) {
        all.pop();
    }
    all
}

/// What a row has beside its label: the edges, the check's column if the
/// menu has `marks`, and on Windows an icon.
fn around(marks: bool) -> f32 {
    let mark = if marks {
        theme::ICON_XS + theme::SPACE_4
    } else {
        0.0
    };
    2.0 * (theme::SPACE_HAIRLINE + theme::SPACE_3 + theme::SPACE_5) + mark
}

/// The width that shows every one of `items` whole, within the tokens.
fn natural(items: &[MenuItem]) -> f32 {
    let marks = items.iter().any(|i| i.checked.is_some());
    let widest = items
        .iter()
        .map(|i| {
            let detail = i.detail.as_deref().unwrap_or_default();
            let icon = i.icon.and_then(shown_icon);
            let keys = i.shortcut.map(keys_of).unwrap_or_default();
            let gap = |on: bool| if on { theme::SPACE_4 } else { 0.0 };
            width_of(theme::FONT_BODY, &i.label).max(width_of(theme::FONT_NOTE, detail))
                + icon.map_or(0.0, |_| theme::ICON_MD + theme::SPACE_4)
                + width_of(theme::FONT_BODY, &keys)
                + gap(!keys.is_empty())
        })
        .fold(0.0, f32::max);
    // The engine rounds a line's width up.
    (widest.ceil() + 1.0 + around(marks)).clamp(theme::MENU_MIN_WIDTH, theme::MENU_MAX_WIDTH)
}

/// The rows on the popover layer. A label wider than `room` is cut as `cut`
/// says.
fn rows(menu: Menu, cut: EllipsizeMode, room: impl Fn() -> f32 + Copy + 'static) -> View {
    let marks = menu.marks();
    let all = menu.rows.get();
    look::popover_surface()
        .test_id("menu")
        .element_ref(&menu.list)
        .role(AccessibilityRole::Menu)
        .child(
            scroll().flex_shrink(1.0).min_h(px(0.0)).child(
                view().p(px(theme::SPACE_3)).children(
                    all.into_iter()
                        .enumerate()
                        .map(|(at, item)| row(menu, at, item, marks, cut, room)),
                ),
            ),
        )
}

fn row(
    menu: Menu,
    at: usize,
    item: MenuItem,
    marks: bool,
    cut: EllipsizeMode,
    room: impl Fn() -> f32 + Copy + 'static,
) -> View {
    let title = item.label.clone();
    match item.kind {
        Kind::Item => {}
        Kind::Separator => {
            return view()
                .h(px(theme::SPACE_HAIRLINE))
                .mx(px(theme::SPACE_5))
                .my(px(theme::SPACE_2))
                .bg(move || colors().line);
        }
        Kind::Submenu(_) => {
            return view()
                .px(px(theme::SPACE_5))
                .pt(px(theme::SPACE_2))
                .pb(px(theme::SPACE_1))
                .child(
                    text(title)
                        .font(theme::FONT_SECTION)
                        .text_color(move || colors().text_tertiary)
                        .role(AccessibilityRole::Header)
                        .one_line(),
                );
        }
    }
    let (can, danger, checked) = (item.can_choose(), item.destructive, item.checked);
    let ink = move || {
        let c = colors();
        match (can, danger) {
            (false, _) => c.text_tertiary,
            (true, true) => c.danger,
            (true, false) => c.text_primary,
        }
    };
    let on = move || menu.lit.get() == Some(at);
    let me = element_ref();
    menu.views.with(|views| views.push((at, me)));
    let lit = use_context::<Lit>();
    effect(move || {
        if on() {
            me.reveal(RevealOptions::default().vertical(ScrollAlignment::Nearest));
            me.set_accessibility_focus();
            if let Some(Lit(lit)) = lit {
                lit.set(Some(me));
            }
        }
    });
    let light = move || {
        if can {
            menu.lit.set(Some(at));
        }
    };
    let icon_name = item.icon.and_then(shown_icon);
    let keys = item.shortcut.map(keys_of);
    let beside = icon_name.map_or(0.0, |_| theme::ICON_MD + theme::SPACE_4)
        + keys
            .as_ref()
            .map_or(0.0, |k| width_of(theme::FONT_BODY, k) + theme::SPACE_4);
    let detail = item.detail.clone();
    view()
        .min_h(px(if fluent() {
            theme::ROW_FLUENT
        } else {
            theme::ROW_MENU
        }))
        .px(px(theme::SPACE_5))
        .py(px(theme::SPACE_1))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_4))
        .rounded(px(look::radius_row()))
        .bg(move || {
            if on() {
                colors().fill_key
            } else {
                colors().clear
            }
        })
        .element_ref(&me)
        .focusable(false)
        .disabled(!can)
        .accessible(true)
        .role(match checked {
            Some(_) => AccessibilityRole::MenuItemRadio,
            None => AccessibilityRole::Menuitem,
        })
        .label(match &item.detail {
            Some(detail) => strings::spoken(&[&item.label, detail]),
            None => item.label.clone(),
        })
        .accessibility_state(move || AccessibilityState {
            checked: checked.map(|on| if on { Checked::True } else { Checked::False }),
            disabled: !can,
            ..AccessibilityState::default()
        })
        .test_id("menu-item")
        .on_mouse_move(move |_: &MouseEvent| light())
        .on_mouse_leave(move |_: &MouseEvent| {
            if menu.lit.get_untracked() == Some(at) {
                menu.lit.set(None);
            }
        })
        .on_press(move || menu.choose(at))
        .children(marks.then(|| {
            view()
                .w(px(theme::ICON_XS))
                .children((checked == Some(true)).then(|| icon("check", theme::ICON_XS, ink)))
        }))
        .children(icon_name.map(|name| icon(name, theme::ICON_MD, ink)))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .child(line(
                    move || title.clone(),
                    cut,
                    move || room() - beside,
                    ink,
                ))
                .children(detail.map(|detail| {
                    text(detail)
                        .font(theme::FONT_NOTE)
                        .text_color(move || colors().text_secondary)
                        .accessibility_elements_hidden(true)
                })),
        )
        .children(keys.map(|keys| {
            text(keys)
                .font(theme::FONT_BODY)
                .text_color(move || colors().text_tertiary)
                .accessibility_elements_hidden(true)
        }))
}

/// `words` on one line, cut as `cut` says where they are wider than `room`,
/// with a tooltip that then gives them whole.
fn line(
    words: impl Fn() -> String + Clone + 'static,
    cut: EllipsizeMode,
    room: impl Fn() -> f32 + 'static,
    ink: impl Fn() -> Rgba + Copy + 'static,
) -> impl IntoElement {
    let fits = {
        let words = words.clone();
        computed(move || width_of(theme::FONT_BODY, &words()) <= room())
    };
    let whole = words.clone();
    let short = move || {
        text(words.clone())
            .font(theme::FONT_BODY)
            .text_color(ink)
            .one_line()
            .text_overflow(cut)
            .accessibility_elements_hidden(true)
    };
    let long = short.clone();
    when(move || fits.get(), short).otherwise(move || {
        let whole = whole.clone();
        long().tooltip(tip(move || SharedString::from(whole())))
    })
}

/// A keystroke of the app's as its platform writes it in a menu.
fn keys_of(stroke: &str) -> String {
    let key = stroke.rsplit('+').next().unwrap_or(stroke).to_uppercase();
    let has = |modifier| stroke.split('+').any(|k| k == modifier);
    let (shift, command) = if fluent() {
        ("Shift+", "Ctrl+")
    } else {
        ("⇧", "⌘")
    };
    let shift = if has("shift") { shift } else { "" };
    let command = if has("mod") { command } else { "" };
    // Each system has its own order.
    if fluent() {
        format!("{command}{shift}{key}")
    } else {
        format!("{shift}{command}{key}")
    }
}

#[cfg(test)]
mod tests;
