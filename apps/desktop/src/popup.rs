//! Every menu, card and popover of the desktop app opens here, one function
//! per kind; a hint is `parts::tip`. A caller says which popup it is and
//! what is in it; the tables below say where it goes and how wide it is.
//! `howl-checks` refuses the raw calls elsewhere, and `tests/popups.rs`
//! measures every entry of the tables.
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
//! 8. A menu closes as its key moves, and a card follows. Neither outlives
//!    its key.

use std::rc::Rc;
use std::time::Duration;

use howl_ui::motion::{Feedback, Presence};
use howl_ui::theme::{self, colors};
use howl_ui::{icons, strings};
use nsh_core::color::Rgba;
use nsh_core::element::desktop::{self, current_window};
use nsh_core::element::{ImageSrc, key_label, watch_measure};
use nsh_core::keymap::{OverFocused, When, shifted};
use nsh_core::overlay::{Align, OverlayAnchor, OverlayConfig, Placement, place_fitted};
use nsh_core::prelude::*;
use nsh_core::{
    AccessibilityValue, Checked, EllipsizeMode, ScrollAlignment, TouchEvent, TouchPhase,
    TransformOrigin,
};

use crate::look;
use crate::parts::{Typeset, fluent, icon, tip, track_press, width_of};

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
        /// This user on the dock.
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
        Inbox,
        /// The inbox before there is a dock.
        WelcomeInbox,
        Network,
        Live,
        Audio,
        Stickers,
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
            Self::Person | Self::Bot => theme::POPOVER_WIDTH,
            Self::Inbox | Self::WelcomeInbox => theme::INBOX_WIDTH,
            Self::Network => theme::NET_PANEL_WIDTH,
            Self::Live | Self::Audio => theme::POPOVER_VALUE_WIDTH,
            Self::Stickers => theme::STICKER_PICKER,
        }
    }

    fn spot(self) -> Spot {
        match self {
            Self::Person | Self::Bot => Spot::new(Placement::Bottom, Align::Center, 0.0),
            Self::Inbox => Spot::new(Placement::Top, Align::Start, theme::SPACE_6),
            Self::Network => Spot::new(Placement::Bottom, Align::Start, theme::SPACE_3),
            Self::WelcomeInbox => Spot::new(Placement::Bottom, Align::End, theme::SPACE_6),
            Self::Live => Spot::new(Placement::Top, Align::Center, theme::SPACE_6),
            Self::Stickers => Spot::new(Placement::Top, Align::End, theme::SPACE_6),
            // Over the call bar, not only over its key.
            Self::Audio => Spot::new(Placement::Top, Align::End, theme::SPACE_8 + theme::SPACE_4),
        }
    }

    /// Drawn as the floating piece it opens from is.
    fn glass(self) -> bool {
        !matches!(
            self,
            Self::Person | Self::Bot | Self::Network | Self::Stickers
        )
    }

    /// Its content has a list of its own that scrolls under a fixed head.
    fn scrolls(self) -> bool {
        matches!(self, Self::Inbox | Self::WelcomeInbox | Self::Stickers)
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Person => "popover",
            Self::Bot => "bot-card",
            Self::Inbox | Self::WelcomeInbox => "inbox",
            Self::Network => "network",
            Self::Live => "my-live",
            Self::Audio => "audio-settings",
            Self::Stickers => "sticker-picker",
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
    /// It follows its key as that moves; a menu closes instead.
    follows: bool,
}

impl Spot {
    fn new(place: Placement, align: Align, gap: f32) -> Self {
        Self {
            place,
            align: Some(align),
            gap,
            follows: true,
        }
    }

    fn menu(place: Placement, align: Option<Align>) -> Self {
        Self {
            place,
            align,
            gap: theme::SPACE_2,
            follows: false,
        }
    }

    fn align(self, anchor: Bounds<Points>, window: Size<Points>) -> Align {
        let inward = if anchor.center().x.0 < theme::half(window.width.0) {
            Align::Start
        } else {
            Align::End
        };
        self.align.unwrap_or(inward)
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
#[derive(Clone, Copy, PartialEq)]
pub enum At {
    View(ElementRef),
    Pointer(Point<Points>),
}

/// A card over the window while `presence` lasts; a press outside it and
/// Escape `close` it. To the screen reader it is a dialog of that `name`,
/// with the role, the name and the id on one view, the surface.
pub fn popover<T: Copy + PartialEq + 'static>(
    which: Popover,
    presence: Presence<T>,
    trigger: Trigger<T>,
    close: impl Fn() + Copy + 'static,
    name: impl IntoReactive<SharedString>,
    content: View,
) -> impl IntoElement {
    popover_under_dialog(which, presence, trigger, close, || false, name, content)
}

/// As `popover`, for one whose content shows a dialog of the system's: that
/// takes the window's focus and the presses, which count as presses outside,
/// so none closes the card while the `dialog` shows.
pub fn popover_under_dialog<T: Copy + PartialEq + 'static>(
    which: Popover,
    presence: Presence<T>,
    trigger: Trigger<T>,
    close: impl Fn() + Copy + 'static,
    dialog: impl Fn() -> bool + Copy + 'static,
    name: impl IntoReactive<SharedString>,
    content: View,
) -> impl IntoElement {
    let surface = if which.glass() {
        look::floating(view().rounded(px(look::radius_float())))
            .text_color(move || colors().text_primary)
    } else {
        look::popover_surface()
    };
    let surface = surface
        .role(AccessibilityRole::Dialog)
        .label(name)
        .test_id(which.id())
        .child(if which.scrolls() {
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
        dialog,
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
    dialog: impl Fn() -> bool + Copy + 'static,
    width: impl Fn() -> f32 + Copy + 'static,
    surface: View,
) -> impl IntoElement {
    let around = current_window();
    // `window()` is the size of the app's first window, wherever this is.
    let window = computed(move || {
        around
            .state()
            .map_or_else(window, |state| state.content_bounds.size)
    });
    let pressed = move || match trigger {
        Trigger::Key(key) | Trigger::Within(_, key) => Some(At::View(key)),
        // A second click can move the same popup while it is closing.
        Trigger::At(read) => presence.get().map(read),
    };
    // What it grows out of, and what it clears.
    let key = placed(pressed);
    let anchor = match trigger {
        Trigger::Within(part, _) => placed(move || Some(At::View(part))),
        _ => key,
    };
    let position = signal(None::<OverlayPosition>);
    // Its height with nothing in the way, once it was laid out so.
    let height = signal(None::<f32>);
    let wide = move || width().min(window.get().width.0 - 2.0 * theme::POPUP_MARGIN);
    // What it hangs on may move while the pointer is down on it, and its
    // keys must not slide from under a press: it follows once that ends.
    let pressed_on = signal(false);
    let last = stored(None);
    let fit = computed(move || {
        if pressed_on.get() {
            return last.get();
        }
        let extent = size(px(wide()), px(height.get().unwrap_or(0.0)));
        let fit = anchor
            .get()
            .map(|at| fitted(at, extent, window.get(), spot));
        last.replace(fit);
        fit
    });
    // Neither outlives the sight of its key. A menu does not outlive a move
    // of it either, as when the page under it scrolls: its scroll area may
    // cut the key long before the window does.
    let opened = stored(None);
    effect(move || {
        let (Some(key), window) = (key.get(), window.get()) else {
            return;
        };
        if !presence.is_open() {
            opened.replace(None);
            return;
        }
        let seen = key.bottom().0 >= 0.0 && key.origin.y <= window.height;
        let still = opened.with(|at| *at.get_or_insert((key, window)) == (key, window));
        if !seen || !(still || spot.follows) {
            close();
        }
    });
    effect(move || {
        let Some(At::View(view)) = pressed() else {
            return;
        };
        // The one thing of a view the core tells when no element is it any
        // more: `None`, as before the first.
        let there = view.layout_rtl();
        let was = stored(false);
        effect(move || {
            let is = there.get().is_some();
            if was.replace(is) && !is {
                close();
            }
        });
    });
    let place = move || fit.get().map_or(spot.place, |f| f.place);
    let align = move || fit.get().map_or(Align::Start, |f| f.align);
    let most = move || {
        let window = window.get().height.0 - 2.0 * theme::POPUP_MARGIN;
        // The side is a guess until the height is known. A layout in the
        // room there would pass for the height.
        if height.get().is_none() {
            return window;
        }
        let in_window = fit.get().map_or(window, |f| f.room);
        let on_screen = position.get().map_or(window, |p| p.available.height.0);
        in_window.min(on_screen).min(window)
    };
    let layer = overlay()
        .margin(px(theme::POPUP_MARGIN))
        .offset(px(spot.gap))
        .placement(place)
        .align(align)
        .anchor_to(move || match fit.get() {
            Some(fit) => OverlayAnchor::Bounds(fit.anchor),
            None => OverlayAnchor::None,
        })
        .closing(move || !presence.is_open())
        .on_press_outside(move |at: &Point<Points>| {
            // The press on its key is the key's to answer. One on the rest
            // of the part it clears is outside.
            let on_key = key.get_untracked().is_some_and(|key| key.contains(at));
            if !on_key && !untracked(dialog) {
                close();
            }
        })
        .on_cancel(close)
        .on_position(move |pos: &OverlayPosition| position.set(Some(*pos)));
    let grown = presence.progress;
    let surface = track_press(presence.layer(surface), pressed_on)
        .w(move || px(wide()))
        .max_h(move || px(most()))
        .on_layout(move |b: &Bounds<Points>| {
            // At its greatest it says nothing of what it would be.
            let now = b.size.height.0;
            let cut = now >= untracked(most) - 0.5;
            height.update(|h| *h = Some(h.filter(|_| cut).map_or(now, |h| h.max(now))));
        })
        .style_with(move |s| {
            let pos = position.get();
            let x = pos.zip(key.get()).map_or(0.5, |(pos, key)| {
                let across = key.center().x - pos.bounds.origin.x;
                (across.0 / pos.bounds.size.width.0.max(1.0)).clamp(0.0, 1.0)
            });
            let over = pos.map_or(spot.place, |pos| pos.placement) == Placement::Top;
            s.transform_origin(TransformOrigin {
                x: relative(x),
                y: relative(if over { 1.0 } else { 0.0 }),
                ..TransformOrigin::CENTER
            })
        })
        .bind_scale(&grown.interpolate(&[0.0, 0.84, 1.0], &[0.72, 1.009, 1.0]));
    layer.child(surface)
}

/// Where `at` is in its window, wherever it moves.
fn placed(at: impl Fn() -> Option<At> + Copy + 'static) -> Signal<Option<Bounds<Points>>> {
    let place = signal(None);
    effect(move || {
        if let Some(At::Pointer(at)) = at() {
            place.set(Some(Bounds::new(at, Size::default())));
        }
    });
    let view = move || match at()? {
        At::View(view) => view.node(),
        At::Pointer(_) => None,
    };
    watch_measure(view, move |m, _| {
        place.set(Some(Bounds::new(m.page, m.frame.size)));
    });
    place
}

/// How a popup fits its window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Fit {
    place: Placement,
    align: Align,
    /// The height it may take there.
    room: f32,
    /// What it hangs on, moved by as much as the window's edge moves it.
    anchor: Bounds<Points>,
}

/// A popup of `extent` against `anchor` in a window of `window`: on the
/// other side if only that has room for it, then moved until it is in.
fn fitted(anchor: Bounds<Points>, extent: Size<Points>, window: Size<Points>, spot: Spot) -> Fit {
    let area = Bounds::new(Point::default(), window).inset(px(theme::POPUP_MARGIN));
    let align = spot.align(anchor, window);
    let mut config = OverlayConfig::default();
    config.placement = spot.place;
    config.align = align;
    config.offset = px(spot.gap);
    let placed = place_fitted(anchor, extent, area, &config, false);
    let free = anchor.size.width - extent.width;
    let x = match align {
        Align::Start => 0.0,
        Align::Center => theme::half(free.0),
        Align::End => free.0,
    };
    let room = placed.available.height;
    let y = if placed.placement == Placement::Top {
        -px(spot.gap) - extent.height.min(room)
    } else {
        anchor.size.height + px(spot.gap)
    };
    Fit {
        place: placed.placement,
        align,
        room: room.0,
        anchor: Bounds::new(placed.origin - point(px(x), y), anchor.size),
    }
}

/// A row of a menu, drawn or the system's.
#[derive(Clone, PartialEq)]
pub struct MenuItem {
    label: String,
    /// How many rows over it in a drawn menu have its label.
    nth: usize,
    detail: Option<String>,
    icon: Option<&'static str>,
    shortcut: Option<&'static str>,
    checked: Option<bool>,
    /// Checked or not on its own, not as one of a choice.
    alone: bool,
    destructive: bool,
    disabled: bool,
    kind: Kind,
    select: Select,
}

#[derive(Clone)]
struct Select(Rc<dyn Fn()>);

/// Two rows that show the same are the same: [`Menu::choose`] asks for the
/// row anew before it runs one.
impl PartialEq for Select {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// The row that shows a label, wherever the menu lists it.
type RowId = (String, usize);

#[derive(Clone, PartialEq)]
enum Kind {
    Item,
    Separator,
    Submenu(Vec<MenuItem>),
}

impl MenuItem {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            nth: 0,
            detail: None,
            icon: None,
            shortcut: None,
            checked: None,
            alone: false,
            destructive: false,
            disabled: false,
            kind: Kind::Item,
            select: Select(Rc::new(|| {})),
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

    /// A switch of its own, not one of a choice.
    pub fn toggled(mut self, on: bool) -> Self {
        self.alone = true;
        self.checked(on)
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
        self.select = Select(Rc::new(select));
        self
    }

    fn id(&self) -> RowId {
        (self.label.clone(), self.nth)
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
        let Select(select) = self.select;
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
    // The press is on this and not on the key itself, so the focus stays in
    // the field that has it.
    let cover = view().absolute().inset_0().focusable(false);
    parted_menu(which, open, key.child(cover), items)
}

/// [`action_menu`] for a key that takes the pointer on its parts alone, each
/// of them `focusable(false)`, for the same reason as the cover there.
pub fn parted_menu(
    which: ActionMenu,
    open: Signal<bool>,
    key: View,
    items: impl Fn() -> Vec<MenuItem> + 'static,
) -> View {
    let menu = Menu::new(open, items);
    let width = move || menu.rows.with(|rows| natural(rows));
    let spot = Spot::menu(which.place(), None);
    with_menu(key, menu, spot, EllipsizeMode::Tail, width)
}

/// What a value's button takes beside the value: its sides and the chevron.
const BESIDE_VALUE: f32 = theme::SPACE_5 + theme::SPACE_3 + theme::ICON_XS + theme::SPACE_4;

/// A button that shows `value`, what `name` is set to, and whose press lists
/// `items`, the one set checked.
pub fn value_menu(
    which: ValueMenu,
    name: impl Fn() -> String + 'static,
    value: impl Fn() -> String + Clone + 'static,
    items: impl Fn() -> Vec<MenuItem> + 'static,
) -> View {
    let menu = Menu::new(signal(false), items);
    let width = signal(which.column().width());
    // A combo box's one chevron on Windows, a pop-up button's two on macOS.
    let (radius, chevron) = if fluent() {
        (theme::RADIUS_FLUENT_ROW, "chevron-down")
    } else {
        (theme::RADIUS_CONTROL, "chevrons-up-down")
    };
    let current = value.clone();
    // On Windows a click gives a combo box the focus, and Down opens it
    // again. On macOS the focus stays where it is.
    let inside = if fluent() {
        view()
    } else {
        view().focusable(false)
    };
    let key = view()
        .w(px(which.column().width()))
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .h(px(theme::HIT_MIN))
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
        .child(
            inside
                .size_full()
                .pl(px(theme::SPACE_5))
                .pr(px(theme::SPACE_4))
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_3))
                .child(view().flex_1().min_w(px(0.0)).child(line(
                    value,
                    which.cut(),
                    move || width.get() - BESIDE_VALUE,
                    move || colors().text_primary,
                )))
                .child(icon(chevron, theme::ICON_XS, move || {
                    colors().text_tertiary
                })),
        );
    let spot = Spot::menu(Placement::Bottom, Some(Align::Start));
    with_menu(key, menu, spot, which.cut(), move || width.get())
}

/// How long letters typed one after another count as one word.
const TYPING: Duration = Duration::from_secs(1);

/// The keys that type, as the US layout has them.
const TYPED: &str = "abcdefghijklmnopqrstuvwxyz0123456789-=[]\\;',./`";

/// A drawn menu: whether it is open, and the row the keys or the pointer are
/// on.
#[derive(Clone, Copy)]
struct Menu {
    open: Signal<bool>,
    items: Stored<Rc<dyn Fn() -> Vec<MenuItem>>>,
    /// What `items` lists now, while it is open; what it listed last as it
    /// goes.
    rows: Signal<Vec<MenuItem>>,
    key: ElementRef,
    list: ElementRef,
    lit: Signal<Option<RowId>>,
    /// The view of the row lit, which the key tells the screen reader.
    shown: Signal<Option<ElementRef>>,
    /// The button went down on the key and is not up yet: a release on a
    /// row chooses it.
    held: Signal<bool>,
    typed: Signal<String>,
    /// How many letters were typed, so a late end of a word ends no newer one.
    strokes: Signal<u32>,
}

impl Menu {
    fn new(open: Signal<bool>, items: impl Fn() -> Vec<MenuItem> + 'static) -> Self {
        Self {
            open,
            items: stored(Rc::new(items)),
            rows: signal(Vec::new()),
            key: element_ref(),
            list: element_ref(),
            lit: signal(None),
            shown: signal(None),
            held: signal(false),
            typed: signal(String::new()),
            strokes: signal(0),
        }
    }

    fn listed(self) -> Vec<MenuItem> {
        flat((self.items.get())())
    }

    /// Opens it, on the item set if it has one; without an item it stays
    /// closed.
    fn show(self) -> bool {
        let rows = untracked(|| self.listed());
        if rows.is_empty() {
            return false;
        }
        let set = |r: &&MenuItem| r.checked == Some(true) && !r.alone;
        self.lit.set(rows.iter().find(set).map(MenuItem::id));
        self.rows.set(rows);
        self.typed.set(String::new());
        self.open.set(true);
        true
    }

    fn show_by_key(self, back: bool) {
        if self.show() && self.lit.with_untracked(Option::is_none) {
            self.step(None, back);
        }
    }

    fn close(self) {
        self.open.set(false);
    }

    /// Some of its rows are checked or not, so all leave room for the check.
    fn marks(self) -> bool {
        self.rows
            .with(|rows| rows.iter().any(|r| r.checked.is_some()))
    }

    /// Runs the row, if the menu still lists it: what it was about may have
    /// gone since it was drawn.
    fn choose(self, id: &RowId) {
        if !self.open.get_untracked() {
            return;
        }
        let rows = untracked(|| self.listed());
        let row = rows.into_iter().find(|r| r.id() == *id && r.can_choose());
        if let Some(row) = row {
            self.close();
            (row.select.0)();
        }
    }

    /// The press that opened it goes on: over a row it lights it, and lets go
    /// there it chooses it. The platform keeps telling the key of the press,
    /// not the row under it.
    fn dragged(self, e: &TouchEvent) {
        let Some(at) = e.points.first().map(|p| p.page) else {
            return;
        };
        match e.phase {
            TouchPhase::Move if self.held.get_untracked() => {
                let mut mouse = MouseEvent::default();
                mouse.page_position = at;
                drop(self.list.hover_at(Some(mouse)));
            }
            TouchPhase::End => drop(howl_ui::task::owned(self.released(at))),
            TouchPhase::Cancel => self.held.set(false),
            _ => {}
        }
    }

    async fn released(self, at: Point<Points>) {
        // A release on the key is a press of it, which it hears first.
        next_frame().await;
        if !self.held.get_untracked() {
            return;
        }
        self.held.set(false);
        let press = PressEvent {
            page_position: at,
            ..PressEvent::default()
        };
        if !self.list.press_at(press).await {
            self.close();
        }
    }

    fn place_of_lit(self, rows: &[MenuItem]) -> Option<usize> {
        self.lit
            .with_untracked(|lit| rows.iter().position(|r| Some(r.id()) == *lit))
    }

    /// Lights the next row that can be chosen after `from`, or before it.
    fn step(self, from: Option<usize>, back: bool) {
        let next = self.rows.with_untracked(|rows| {
            let mut can = (0..rows.len()).filter(|at| rows[*at].can_choose());
            let next = match (from, back) {
                (None, false) => can.next(),
                (None, true) => can.next_back(),
                (Some(from), false) => can.find(|at| *at > from),
                (Some(from), true) => can.rfind(|at| *at < from),
            };
            next.map(|at| rows[at].id())
        });
        if next.is_some() {
            self.lit.set(next);
        }
    }

    /// Lights the first row on from the one lit that starts with what was
    /// typed.
    fn type_ahead(self, text: &str) {
        let typed = self.typed.get_untracked() + &text.to_lowercase();
        let found = self.rows.with_untracked(|rows| {
            // A first letter goes on to the next row it starts.
            let from = match self.place_of_lit(rows) {
                Some(lit) => lit + usize::from(typed.chars().count() == 1),
                None => 0,
            };
            (rows.iter().cycle().skip(from).take(rows.len()))
                .find(|r| r.can_choose() && r.label.to_lowercase().starts_with(&typed))
                .map(MenuItem::id)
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

    /// The keys while it is open, taken from what has the focus, as the menu
    /// never does: a field gets no letter and keeps its caret, and the app's
    /// own plain keys wait. Keys held with Command or Control go on.
    fn keys(self) {
        let keys = || KeyOptions {
            when: When::Always,
            for_focus: true,
            over_focused: OverFocused::Pointer,
            ..KeyOptions::default()
        };
        let held = || KeyOptions {
            repeat: true,
            ..keys()
        };
        let step = move |back| {
            let lit = self.rows.with_untracked(|rows| self.place_of_lit(rows));
            self.step(lit, back);
        };
        on_key_with("down", held(), move |_| step(false));
        on_key_with("up", held(), move |_| step(true));
        on_key_with("home", keys(), move |_| self.step(None, false));
        on_key_with("end", keys(), move |_| self.step(None, true));
        let choose = move || {
            if let Some(lit) = self.lit.get_untracked() {
                self.choose(&lit);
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
        on_key_with("escape", keys(), move |_| self.close());
        let on = KeyOptions {
            pass_through: true,
            ..keys()
        };
        on_key_with("tab", on, move |_| self.close());
        for key in TYPED.chars() {
            on_key_with(&key.to_string(), keys(), move |_| {
                self.type_ahead(key.encode_utf8(&mut [0; 4]));
            });
            on_key_with(&format!("shift+{key}"), keys(), move |_| {
                self.type_ahead(shifted(key).encode_utf8(&mut [0; 4]));
            });
        }
        for key in ["backspace", "delete", "left", "right"] {
            on_key_with(key, held(), |_| {});
        }
        // What the keys of the US layout do not type.
        on_key_char(KeyOptions::default(), move |text| self.type_ahead(text));
    }
}

/// `key` with its menu, `width` wide, whose labels are cut as `cut` says.
/// The button going down on it opens the menu, and the same press may go on
/// to a row and choose it there; Return, Space, Down and Up open it from the
/// keyboard.
fn with_menu(
    key: View,
    menu: Menu,
    spot: Spot,
    cut: EllipsizeMode,
    width: impl Fn() -> f32 + Copy + 'static,
) -> View {
    let focused = signal(false);
    let presence = Presence::while_open(move || menu.open.get());
    effect(move || {
        if !menu.open.get() {
            return;
        }
        let rows = menu.listed();
        if rows.is_empty() {
            menu.close();
        } else if menu.rows.with_untracked(|r| *r != rows) {
            menu.rows.set(rows);
        }
    });
    effect(move || {
        if menu.open.get() {
            menu.keys();
        } else if focused.get() {
            for (stroke, back) in [("down", false), ("up", true)] {
                let own = KeyOptions {
                    for_focus: true,
                    ..KeyOptions::default()
                };
                on_key_with(stroke, own, move |_| menu.show_by_key(back));
            }
        }
    });
    key.element_ref(&menu.key)
        .accessibility_state(move || AccessibilityState {
            expanded: Some(menu.open.get()),
            has_popup: true,
            ..AccessibilityState::default()
        })
        .accessibility_active_descendant(move || {
            let lit = menu.open.get() && menu.lit.with(Option::is_some);
            menu.shown.get().filter(|_| lit)
        })
        .on_focus(move || focused.set(true))
        .on_blur(move || focused.set(false))
        .on_press_down(move |_: &PressEvent| {
            menu.held.set(!menu.open.get_untracked() && menu.show());
        })
        .on_touch(move |e: &TouchEvent| menu.dragged(e))
        .on_press(move || {
            if menu.held.get_untracked() {
                menu.held.set(false);
            } else if menu.open.get_untracked() {
                menu.close();
            } else {
                menu.show_by_key(false);
            }
        })
        .child(when(
            move || presence.mounted(),
            move || {
                panel(
                    spot,
                    presence,
                    Trigger::Key(menu.key),
                    move || menu.close(),
                    || false,
                    width,
                    rows(menu, cut, move || width() - around(menu.marks())),
                )
            },
        ))
}

/// `items` in one list: a submenu's after its title. No two have one
/// [`RowId`].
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
    for at in 1..all.len() {
        let (over, rest) = all.split_at_mut(at);
        rest[0].nth = over.iter().filter(|i| i.label == rest[0].label).count();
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
            let keys = i.shortcut.map(key_label).unwrap_or_default();
            let gap = |on: bool| if on { theme::SPACE_4 } else { 0.0 };
            width_of(theme::FONT_BODY, &i.label).max(width_of(theme::FONT_NOTE, detail))
                + icon.map_or(0.0, |_| theme::ICON_MD + theme::SPACE_4)
                + width_of(theme::FONT_BODY, &keys)
                + gap(!keys.is_empty())
        })
        .fold(0.0, f32::max);
    // One more than the text: a row takes `around` off again, and rounding
    // must not cut a label that just fits.
    (widest + 1.0 + around(marks)).clamp(theme::MENU_MIN_WIDTH, theme::MENU_MAX_WIDTH)
}

/// The rows on the popover layer. A label wider than `room` is cut as `cut`
/// says.
fn rows(menu: Menu, cut: EllipsizeMode, room: impl Fn() -> f32 + Copy + 'static) -> View {
    let list = view().p(px(theme::SPACE_3)).child(each(
        move || menu.rows.get(),
        MenuItem::id,
        move |item, _| dynamic(move || row(menu, item.get(), cut, room)),
    ));
    look::popover_surface()
        .test_id("menu")
        .element_ref(&menu.list)
        .role(AccessibilityRole::Menu)
        .child(scroll().flex_shrink(1.0).min_h(px(0.0)).child(list))
}

fn row(
    menu: Menu,
    item: MenuItem,
    cut: EllipsizeMode,
    room: impl Fn() -> f32 + Copy + 'static,
) -> View {
    let marks = menu.marks();
    let id = item.id();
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
    let on = {
        let id = id.clone();
        computed(move || menu.lit.with(|lit| lit.as_ref() == Some(&id)))
    };
    let me = element_ref();
    effect(move || {
        if on.get() {
            me.reveal(RevealOptions::default().vertical(ScrollAlignment::Nearest));
            me.set_accessibility_focus();
            menu.shown.set(Some(me));
        }
    });
    let icon_name = item.icon.and_then(shown_icon);
    let keys = item.shortcut.map(key_label);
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
            if on.get() {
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
            Some(_) if item.alone => AccessibilityRole::MenuItemCheckbox,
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
        .on_mouse_move({
            let id = id.clone();
            move |_: &MouseEvent| {
                if can && !on.get_untracked() {
                    menu.lit.set(Some(id.clone()));
                }
            }
        })
        .on_mouse_leave(move |_: &MouseEvent| {
            if on.get_untracked() {
                menu.lit.set(None);
            }
        })
        .on_press(move || menu.choose(&id))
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

#[cfg(test)]
mod tests;
