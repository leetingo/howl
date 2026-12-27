//! The parts the sheets share: how a sheet is presented, its header, and
//! the rows, groups and switch of its forms; and the menu key every page
//! opens the system's menus with.

use std::rc::Rc;

use nsh_base::MenuButtonItem;
use nsh_core::element::StyleRefinement;
use nsh_core::element::header::HeaderItem;
use nsh_core::element::{NativeEvent, NavPage};
use nsh_core::platform::MENU_BUTTON_COMPONENT;
use nsh_core::prelude::*;
use nsh_core::{
    AccessibilityValue, HeaderSystemItem, JsonValue, LiveRegion, ModalPresentation, SheetDetent,
};

use howl_ui::language::Word;
use howl_ui::motion::{self, Feedback};
use howl_ui::scene;
use howl_ui::strings;
use howl_ui::theme::{self, PHONE, Palette, SPACE_2, SPACE_10, SPACE_12, colors, weight};

use crate::look::{color, icon, ios, label, reach, square, styled};
use crate::state::{Sheet, Side, State};

#[derive(Clone, Copy)]
pub struct SheetHost {
    pub active: Signal<Option<Sheet>>,
    pub current: Signal<Option<Sheet>>,
    pub sheet: Sheet,
}

impl SheetHost {
    fn open(self) -> bool {
        self.active.get() == Some(self.sheet)
    }

    pub fn close(self) {
        if self.active.get_untracked() == Some(self.sheet) {
            self.active.set(None);
        }
    }

    fn closed(self) {
        if self.active.get_untracked().is_none() && self.current.get_untracked() == Some(self.sheet)
        {
            self.current.set(None);
        }
    }
}

/// The pages a sheet pushes over its `root`, while `shown`; `up` drops the
/// top one.
pub struct Deeper {
    pub shown: Rc<dyn Fn() -> bool>,
    pub up: Rc<dyn Fn()>,
    pub pages: Vec<AnyElement>,
}

/// A sheet: a stack of pages under the system's header, `root` with the
/// close key at its end and `deeper` pushed over it. `height` is where it
/// rests, from the design; it also opens to the full height.
pub fn present(
    host: SheetHost,
    name: impl Fn() -> String + Copy + 'static,
    height: f32,
    root: NavPage,
    deeper: Option<Deeper>,
) -> impl IntoElement {
    let close = move || host.close();
    let root = root
        .header_right(close_key(close))
        .header_right_system_item(HeaderSystemItem::Close);
    sheet(host, name, height, root, deeper)
}

/// The key that ends a sheet's task, dimmed until `ready`.
pub struct Confirm<R, P> {
    pub word: Word,
    pub id: &'static str,
    pub ready: R,
    pub press: P,
}

/// A sheet of one page that ends in a task, as iOS 26 lays it out: the
/// close key at the header's start and `confirm` at its end, which iOS
/// draws as the system's prominent Done.
pub fn present_confirm(
    host: SheetHost,
    name: impl Fn() -> String + Copy + 'static,
    height: f32,
    root: NavPage,
    confirm: Confirm<impl Fn() -> bool + Copy + 'static, impl Fn() + Copy + 'static>,
) -> impl IntoElement {
    let l = &PHONE;
    let Confirm {
        word,
        id,
        ready,
        press,
    } = confirm;
    let close = move || host.close();
    let key = text_key(move || word)
        .test_id(id)
        .opacity(move || if ready() { 1.0_f32 } else { l.disabled })
        .disabled(move || !ready())
        .on_press(press);
    let root = root
        .header_left(close_key(close))
        .header_left_system_item(HeaderSystemItem::Close)
        .header_right(key)
        .header_right_items(move || {
            vec![
                HeaderItem::system(HeaderSystemItem::Done)
                    .key(id)
                    .label(word.get())
                    .disabled(!ready())
                    .on_press(press),
            ]
        });
    sheet(host, name, height, root, None)
}

fn sheet(
    host: SheetHost,
    name: impl Fn() -> String + Copy + 'static,
    height: f32,
    root: NavPage,
    deeper: Option<Deeper>,
) -> impl IntoElement {
    let l = &PHONE;
    let close = move || host.close();
    let (back, pages) = match deeper {
        Some(d) => (Some((d.shown, d.up)), d.pages),
        None => (None, Vec::new()),
    };
    let stack = nsh_base::nav_stack().flex_1().child(root).children(pages);
    if ios() {
        nsh_base::dialog()
            .label(name)
            .on_cancel(close)
            .presentation(ModalPresentation::PageSheet)
            .detents(vec![SheetDetent::Height(px(height)), SheetDetent::Large])
            .grabber(true)
            .child(stack)
            .into_element()
    } else {
        let expanded = signal(false);
        // Keep the system's adjustable control larger than the visible grip.
        let grabber = move |s: StyleRefinement| {
            s.absolute()
                .top(px(0.0))
                .size(px(l.touch))
                .self_center()
                .z_index(1)
        };
        nsh_base::sheet()
            .open(move || Some(host.open()))
            // A quick dismissal can interrupt the entrance before on_open.
            // In that case the host unmounts the body without firing on_close.
            .child(dynamic(move || cleanup(move || host.closed())))
            // On Android the sheet receives Back before its nested stack.
            .on_open_change(move |e: &nsh_base::SheetEvent| match (e, &back) {
                (
                    nsh_base::SheetEvent::OpenChange(false, nsh_base::OpenChangeReason::Cancel),
                    Some((shown, up)),
                ) if shown() => up(),
                (nsh_base::SheetEvent::OpenChange(false, _), _) => close(),
                _ => {}
            })
            .close_on_swipe(true)
            // The design's height is what the sheet shows: the system's
            // navigation bar comes on top, or the last row draws under
            // the bar's buttons.
            .detents(move || {
                vec![
                    SheetDetent::Height(px(height + safe_area().bottom.0)),
                    SheetDetent::Large,
                ]
            })
            .grabber(true)
            .grabber_style(grabber)
            .grabber_accessibility_label(strings::SHEET_HEIGHT)
            .on_detent_change(move |detent: &SheetDetent| {
                expanded.set(*detent == SheetDetent::Large);
            })
            .accessibility_label(move || Some(SharedString::from(name())))
            .backdrop_style(|s| s.bg(|| colors().scrim))
            .popup_style(move |s| s.rounded_t(px(l.radius_sheet)).overflow_hidden())
            .child(
                view()
                    .flex_1()
                    .pointer_events(move || {
                        if host.open() {
                            PointerEvents::Auto
                        } else {
                            PointerEvents::None
                        }
                    })
                    .accessibility_elements_hidden(move || !host.open())
                    .pb_safe_area()
                    .rounded_t(px(l.radius_sheet))
                    .overflow_hidden()
                    .bg(move || colors().surface_stage)
                    .child(
                        view()
                            .w(px(l.grabber_width))
                            .h(px(l.grabber_height))
                            .my(px(l.grabber_margin))
                            .self_center()
                            .rounded_full()
                            .bg(|| colors().fill_handle)
                            .pointer_events(PointerEvents::None)
                            .scale_x(move || {
                                if expanded.get() {
                                    motion::scale(0.8)
                                } else {
                                    1.0
                                }
                            })
                            .transition_transform()
                            .duration(|| motion::duration(theme::DURATION_RELEASE))
                            .ease_out(),
                    )
                    .child(stack),
            )
            .into_element()
    }
}

/// What a page holds, which sets its fill and its header's: a form's
/// groups on the grouped fill, as iOS Settings, or a list on the window's.
#[derive(Clone, Copy)]
pub enum Surface {
    Form,
    List,
}

/// A page: the system's header with its back and `title`, over `content`;
/// header and content share one fill, so they read as one surface.
///
/// On iOS the bar is clear and the page's fill runs under it, so the
/// strip behind the bar slides with the page in a back swipe: an opaque
/// bar stays put while only its items cross-fade. The content starts at
/// the screen's top inset, which is the bottom of the bar. Android's
/// toolbar already moves with its screen.
pub fn page(
    key: &'static str,
    title: impl IntoReactive<SharedString>,
    surface: Surface,
    content: impl IntoElement,
) -> NavPage {
    let fill = move || match surface {
        Surface::Form => colors().surface_stage,
        Surface::List => colors().surface_window,
    };
    let under_bar = ios();
    nsh_base::nav_page()
        .key(key)
        .title(title)
        .header_style_with(move |s| crate::look::header(s).bg(fill()))
        .header_shadow_visible(false)
        .header_transparent(under_bar)
        .child(
            view()
                .flex_1()
                .bg(fill)
                .when(under_bar, Styled::pt_safe_area)
                .child(content),
        )
}

/// A page of the dock's, pushed over the root or a room page.
pub fn side_page(state: State, side: Side, title: Word, content: impl IntoElement) -> NavPage {
    let (key, id, surface) = match side {
        Side::Inbox => ("inbox", "page-inbox", Surface::List),
        Side::Me { .. } => ("me", "page-me", Surface::Form),
        Side::Settings(_) => ("settings", "page-settings", Surface::Form),
    };
    page(key, title, surface, content)
        .test_id(id)
        .on_dismiss(move || state.back_from(side.into()))
}

/// `word` at the end of `page`'s header, pressed only while `ready`. iOS
/// draws UIKit's own bar button, so the bar sets its margin and its
/// word's place as for every system bar button. It carries the app's word,
/// not a system item: UIKit's Edit and Done follow the system's language,
/// not the app's. Android's toolbar holds the `text_key`.
pub fn word_key(
    page: NavPage,
    word: impl Fn() -> Word + Copy + 'static,
    id: &'static str,
    ready: impl Fn() -> bool + Copy + 'static,
    press: impl Fn() + Copy + 'static,
) -> NavPage {
    let l = &PHONE;
    let key = text_key(word)
        .test_id(id)
        .opacity(move || if ready() { 1.0_f32 } else { l.disabled })
        .disabled(move || !ready())
        .on_press(press);
    page.header_right(key).header_right_items(move || {
        vec![
            HeaderItem::new(word().get())
                .key(id)
                .disabled(!ready())
                .on_press(press),
        ]
    })
}

fn close_key(close: impl Fn() + 'static) -> impl IntoElement {
    let l = &PHONE;
    square(styled(l.hit, l.touch))
        .rounded_full()
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(strings::CLOSE)
        .on_press(close)
        .text_color(|| colors().text_primary)
        .child(icon("x", l.icon_bar))
}

pub fn text_key(word: impl Fn() -> Word + Copy + 'static) -> View {
    let l = &PHONE;
    view()
        .h(px(l.hit))
        .hit_slop(reach(l.hit))
        .px(px(styled(SPACE_2, l.row_gap)))
        .justify_center()
        .rounded_full()
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(move || word().get())
        .child(
            label(move || word().get(), l.row_title)
                .font_weight(weight(l.semibold))
                .text_color(move || colors().action)
                .accessibility_elements_hidden(true),
        )
}

pub fn primary(word: impl Fn() -> Word + Copy + 'static) -> View {
    let l = &PHONE;
    view()
        .h(px(l.primary_button))
        .px(px(l.page))
        .rounded_full()
        .items_center()
        .justify_center()
        .bg(|| colors().action)
        .tile_feedback()
        .role(AccessibilityRole::Button)
        .label(move || word().get())
        .child(
            label(move || word().get(), l.button_large)
                .font_weight(weight(l.semibold))
                .text_color(move || colors().action_on)
                .accessibility_elements_hidden(true),
        )
}

/// Why the image the user chose was of no use, while it shows: a line
/// beside the groups of the sheet that chose it.
pub fn bad_image(state: State) -> impl IntoElement {
    let l = &PHONE;
    let line = move || state.live.bad_image_line();
    when(
        move || line().is_some(),
        move || {
            label(move || line().unwrap_or_default().get(), l.footnote)
                .text_color(move || colors().danger)
                .px(px(l.page))
                .role(AccessibilityRole::Text)
                .accessibility_live_region(|| LiveRegion::Polite)
                .test_id("bad-image")
        },
    )
}

/// A page of the sheet: why the server refused this user's last request,
/// while it shows, over the groups.
pub fn groups(state: State) -> View {
    let l = &PHONE;
    let denied = move || crate::admin::denied(state).map(scene::denied_line);
    view()
        .gap(px(SPACE_10))
        .pt(px(SPACE_2))
        .pb(px(SPACE_12))
        .child(when(
            move || denied().is_some(),
            move || {
                label(move || denied().unwrap_or_default().get(), l.body)
                    .text_color(move || colors().danger)
                    .px(px(l.group_heading_x))
                    .role(AccessibilityRole::Text)
                    .accessibility_live_region(|| LiveRegion::Polite)
                    .test_id("denied")
            },
        ))
}

pub fn scrolled(content: impl IntoElement) -> impl IntoElement {
    scroll().flex_1().child(content)
}

pub fn group(heading: Word, rows: impl IntoElement) -> impl IntoElement {
    let l = &PHONE;
    view()
        .child(
            label(heading, l.section_header)
                .font_weight(weight(l.semibold))
                .px(px(styled(l.group_heading_x, l.page)))
                .pt(px(l.section_top))
                .pb(px(l.section_bottom))
                .text_color(move || styled(colors().text_tertiary, colors().action))
                .role(AccessibilityRole::Header),
        )
        .child(card(rows))
}

/// A group's rows without a header.
pub fn card(rows: impl IntoElement) -> View {
    let l = &PHONE;
    let rows = view().child(rows);
    if ios() {
        rows.mx(px(l.group_x))
            .rounded(px(l.group_radius))
            .overflow_hidden()
            .bg(move || colors().surface_card)
    } else {
        rows
    }
}

/// The line under a group that says what its rows do.
pub fn footer(words: impl IntoReactive<SharedString>) -> Text {
    let l = &PHONE;
    text(words)
        .text_size(px(l.footnote))
        .px(px(styled(l.group_heading_x, l.page)))
        .pt(px(l.section_bottom))
        .text_color(move || colors().text_secondary)
}

/// The props of [`MenuKey`].
#[derive(Debug, Clone, PartialEq, Props)]
pub struct MenuKeyProps {
    /// The menu's items, in order; one open keeps the items it opened
    /// with.
    #[prop(default)]
    pub items: Prop<Vec<MenuButtonItem>>,
    /// The menu's title, above its items.
    pub title: Prop<Option<SharedString>>,
    /// It opens nothing, and screen readers say it is dimmed.
    #[prop(default)]
    pub disabled: Prop<bool>,
    /// What screen readers say for the key: the system's button over the
    /// content is what they reach.
    pub accessibility_label: Prop<Option<SharedString>>,
    pub children: Prop<Children>,
}

/// The events of a [`MenuKey`].
#[derive(Debug, Clone, PartialEq, Event)]
pub enum MenuKeyEvent {
    /// The user chose the item of this id; the menu has closed.
    #[args(id)]
    Select(SharedString),
}

/// A key that opens the system's menu of its `items` when the finger
/// lifts, as every key of the app acts on release: on iOS a `UIMenu`
/// (`crate::MENU_VIEW`), on Android the system's popup menu that
/// `nsh_base::MenuButton` shows. The system's button covers the content
/// and is what touches and screen readers reach.
#[component]
pub fn MenuKey(props: MenuKeyProps, cx: Scope<MenuKeyEvent>) -> impl IntoElement {
    let items = props.items;
    let text = |t: Prop<Option<SharedString>>| {
        move || {
            t.get()
                .map_or(JsonValue::Null, |t| JsonValue::from(t.as_ref()))
        }
    };
    let menu = if ios() {
        crate::MENU_VIEW
    } else {
        MENU_BUTTON_COMPONENT
    };
    view()
        .disabled(props.disabled)
        .key_feedback()
        .child(props.children)
        .child(
            native(menu)
                .absolute()
                .inset_0()
                .prop("items", move || items.with(|items| menu_json(items)))
                .prop("title", text(props.title))
                .prop("disabled", move || JsonValue::Bool(props.disabled.get()))
                .prop("accessibilityLabel", text(props.accessibility_label))
                .on_native_event(move |event: &NativeEvent| {
                    if &*event.name == "select"
                        && let Some(id) = event.data.as_str()
                    {
                        cx.emit(MenuKeyEvent::Select(SharedString::from(id.to_owned())));
                    }
                }),
        )
}

/// The items as both platforms' menus read them: `[{ id, label, icon?,
/// svg?, checked?, disabled?, destructive?, items?, inline?,
/// singleSelection? }]`, as `nsh_base::MenuButton` sends them.
fn menu_json(items: &[MenuButtonItem]) -> JsonValue {
    (items.iter())
        .map(|item| {
            let nested = !item.items.is_empty();
            let mut entry: Vec<(&str, JsonValue)> = vec![
                ("id", item.id.as_ref().into()),
                ("label", item.label.as_ref().into()),
            ];
            let texts = [("icon", &item.icon), ("svg", &item.svg)];
            entry.extend(
                texts
                    .into_iter()
                    .filter_map(|(k, v)| Some((k, v.as_ref()?.as_ref().into()))),
            );
            entry.extend(item.checked.map(|c| ("checked", c.into())));
            let flags = [
                ("disabled", item.disabled),
                ("destructive", item.destructive),
                ("inline", nested && item.inline),
                ("singleSelection", nested && item.single_selection),
            ];
            entry.extend(
                flags
                    .into_iter()
                    .filter(|(_, on)| *on)
                    .map(|(k, _)| (k, true.into())),
            );
            if nested {
                entry.push(("items", menu_json(&item.items)));
            }
            entry.into_iter().collect::<JsonValue>()
        })
        .collect()
}

/// The menu of an avatar or an icon: `choose` a picture, and `remove`
/// only while one is `set`.
pub fn picture_menu(choose: Word, remove: Word, set: bool) -> Vec<MenuButtonItem> {
    let choose = MenuButtonItem::new("choose", choose.get());
    let remove = MenuButtonItem::new("remove", remove.get()).destructive(true);
    std::iter::once(choose)
        .chain(set.then_some(remove))
        .collect()
}

/// A row of a group: at least 48 pt, on iOS a hairline above all but the
/// first.
pub fn item(first: bool) -> View {
    row(first, PHONE.page)
}

/// A row whose hairline starts `inset` in, where its title does, as iOS
/// insets a list's separators.
fn row(first: bool, inset: f32) -> View {
    let l = &PHONE;
    view()
        .relative()
        .min_h(px(styled(l.item, l.material_item)))
        .focus_within(|s| s.bg(|| colors().fill_pressed))
        .transition_colors()
        .duration(|| motion::duration(theme::DURATION_FAST))
        .flex_row()
        .items_center()
        .gap(px(l.row_gap))
        .px(px(l.page))
        .when(!first && ios(), |v| {
            v.child(
                view()
                    .absolute()
                    .top(px(0.0))
                    .left(px(inset))
                    .right(px(0.0))
                    .h(px(l.hairline))
                    .bg(move || colors().line),
            )
        })
}

/// Only the iOS settings rows need a colored background for the glyph.
#[derive(Clone, Copy)]
pub struct Tile {
    pub glyph: &'static str,
    pub fill: fn(&Palette) -> Rgba,
}

pub fn link(
    first: bool,
    tile: Tile,
    title: Word,
    value: impl Fn() -> Option<SharedString> + Copy + 'static,
) -> View {
    let l = &PHONE;
    row(first, l.page + l.icon_tile + l.icon_tile_gap)
        .row_feedback()
        .role(AccessibilityRole::Button)
        .label(title)
        .accessibility_value(move || {
            value().map(|v| AccessibilityValue {
                text: Some(v.as_ref().into()),
                ..AccessibilityValue::default()
            })
        })
        .child(if ios() {
            square(l.icon_tile)
                .mr(px(l.icon_tile_gap - l.row_gap))
                .rounded(px(l.icon_tile_radius))
                .border_curve(BorderCurve::Continuous)
                .bg(move || (tile.fill)(&colors()))
                .text_color(|| colors().text_on_accent)
                .child(icon(tile.glyph, l.icon_tile_glyph))
        } else {
            square(l.icon_back)
                .mr(px(l.page - l.row_gap))
                .text_color(|| colors().text_secondary)
                .child(icon(tile.glyph, l.icon_back))
        })
        .child(
            label(title, l.row_title)
                .flex_1()
                .accessibility_elements_hidden(true),
        )
        .child(dynamic(move || {
            value().map(|v| {
                label(v, l.row_title)
                    .text_color(move || colors().text_secondary)
                    .accessibility_elements_hidden(true)
            })
        }))
        .when(ios(), |v| {
            v.child(
                view()
                    .text_color(|| colors().text_tertiary)
                    .child(icon("chevron-right", l.chevron)),
            )
        })
}

pub fn slider_thumb(s: StyleRefinement) -> StyleRefinement {
    s.h(px(styled(PHONE.slider, PHONE.material_slider)))
}

fn check(on: impl Fn() -> bool + Copy + 'static) -> View {
    let l = &PHONE;
    let mark = view()
        .opacity(move || if on() { 1.0_f32 } else { 0.0 })
        .scale(move || if on() { 1.0 } else { motion::scale(0.4) })
        .transition()
        .duration(|| motion::duration(theme::DURATION_RELEASE))
        .ease_bezier(0.18, 0.85, 0.25, 1.0)
        .accessibility_elements_hidden(true);
    if ios() {
        mark.text_color(|| colors().action)
            .child(icon("check", l.icon))
    } else {
        view()
            .size(px(l.radio))
            .items_center()
            .justify_center()
            .rounded_full()
            .border(px(theme::BORDER_STRONG))
            .border_color(move || {
                if on() {
                    colors().action
                } else {
                    colors().text_secondary
                }
            })
            .transition_colors()
            .duration(|| motion::duration(theme::DURATION_FAST))
            .child(
                mark.size(px(theme::half(l.radio)))
                    .rounded_full()
                    .bg(|| colors().action),
            )
    }
}

pub fn choices<T: Copy + PartialEq + 'static>(
    first: bool,
    all: impl IntoIterator<Item = T>,
    name: impl Fn(T) -> Word + Copy + 'static,
    on: impl Fn() -> Option<T> + Copy + 'static,
    choose: impl Fn(T) + Copy + 'static,
) -> Vec<View> {
    all.into_iter()
        .enumerate()
        .map(|(i, c)| {
            choice(
                first && i == 0,
                name(c),
                None,
                move || on() == Some(c),
                move || choose(c),
            )
        })
        .collect()
}

/// One row of a choice: its `name`, with what it does under it if
/// `detail`, checked while `shown`.
pub fn choice(
    first: bool,
    name: Word,
    detail: Option<Word>,
    shown: impl Fn() -> bool + Copy + 'static,
    choose: impl Fn() + 'static,
) -> View {
    let l = &PHONE;
    let words = view()
        .flex_1()
        .accessibility_elements_hidden(true)
        .child(label(name, l.row_title));
    let words = match detail {
        Some(detail) => words.py(px(l.row_gap)).child(
            text(detail)
                .text_size(px(l.footnote))
                .text_color(|| colors().text_secondary),
        ),
        None => words,
    };
    item(first)
        .row_feedback()
        .role(AccessibilityRole::Radio)
        .label(move || match detail {
            Some(detail) => strings::spoken(&[name.get(), detail.get()]),
            None => name.get().to_owned(),
        })
        .accessibility_state(move || howl_ui::widgets::a11y_checked(shown()))
        .on_press(move || {
            if !untracked(shown) {
                haptic(Haptic::Selection);
            }
            choose();
        })
        .when(!ios(), move |v| v.child(check(shown)))
        .child(words)
        .when(ios(), move |v| v.child(check(shown)))
}

/// An on / off switch: the platform's own control draws it (iOS's
/// `UISwitch`, Android's `Switch`), at the size it reports, and this view
/// takes its presses, so a tap and a screen reader toggle it alike. The
/// design's size holds until the control reports its own.
pub fn toggle(
    what: Word,
    on: impl Fn() -> bool + Copy + 'static,
    set: impl Fn(bool) + 'static,
) -> View {
    let l = &PHONE;
    view()
        .min_w(px(l.switch_width))
        .min_h(px(l.switch_height))
        .flex_none()
        .items_center()
        .justify_center()
        .hit_slop(reach(l.switch_height))
        .rounded_full()
        .focus_ring()
        .active(|s| s.scale(|| motion::scale(0.95)))
        .transition_transform()
        .duration(|| motion::duration(theme::DURATION_FAST))
        .role(AccessibilityRole::Switch)
        .label(what)
        .accessibility_state(move || howl_ui::widgets::a11y_checked(on()))
        .on_press(move || {
            haptic(Haptic::Selection);
            set(!on());
        })
        .child(
            native(crate::SWITCH_VIEW)
                .prop("on", move || JsonValue::Bool(on()))
                .prop("tint", color(|c| styled(c.icon_tile_green, c.action)))
                // Android tints the whole switch, so the off state needs
                // its colors too: the knob, and the text color the system
                // gives its translucent track.
                .prop("knob", color(|c| c.knob))
                .prop("track", color(|c| c.text_primary))
                .pointer_events(nsh_core::PointerEvents::None),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_menu_offers_removal_only_with_a_picture_set() {
        let ids = |set| {
            let menu = picture_menu(strings::CHOOSE_AVATAR, strings::REMOVE_AVATAR, set);
            let ids = menu
                .iter()
                .map(|i| (i.id.to_string(), i.label.to_string(), i.destructive));
            ids.collect::<Vec<_>>()
        };
        let choose = (
            "choose".to_owned(),
            strings::CHOOSE_AVATAR.get().to_owned(),
            false,
        );
        let remove = (
            "remove".to_owned(),
            strings::REMOVE_AVATAR.get().to_owned(),
            true,
        );
        assert_eq!(ids(false), vec![choose.clone()]);
        assert_eq!(ids(true), vec![choose, remove]);
    }
}
