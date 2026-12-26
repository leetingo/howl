//! Shared desktop controls for dialogs, settings and menus.

use std::cell::Cell;

use howl_ui::edit::Edit;
use howl_ui::language::Word;
use howl_ui::live::core;
use howl_ui::motion::{self, Feedback};
use howl_ui::scene::DeviceControl;
use howl_ui::strings;
use howl_ui::theme::{self, box_shadow, colors, shadows};
use howl_ui::widgets::{a11y_checked, a11y_selected};
use nsh_base::{SliderElement, SliderValue, slider as base_slider};
use nsh_core::prelude::*;
use nsh_core::{AccessibilityValue, LiveRegion, ScrollAlignment, TouchEvent, TouchPhase};

use crate::look;
use crate::parts::{Face, Typeset, avatar, fluent, icon, tip};
use crate::popup::{ActionMenu, MenuItem, ValueMenu, action_menu, value_menu};

pub fn footer() -> View {
    view()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(theme::SPACE_4))
        .px(px(theme::SPACE_10))
        .py(px(theme::SPACE_7))
        .border_t(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Primary,
    Secondary,
    Destructive,
    Text,
}

pub fn button(kind: Button, label: Word) -> View {
    let look = move || {
        let c = colors();
        match kind {
            Button::Primary => (c.action, c.action_on),
            Button::Secondary => (c.fill_key, c.text_primary),
            Button::Destructive => (c.danger_soft, c.danger),
            Button::Text => (c.clear, c.action),
        }
    };
    let (font, pad, height) = match kind {
        Button::Primary => (theme::FONT_BODY_STRONG, theme::SPACE_8, theme::HIT_MIN),
        Button::Secondary => (theme::FONT_BODY_MEDIUM, theme::SPACE_6, theme::HIT_MIN),
        Button::Destructive => (theme::FONT_BODY_STRONG, theme::SPACE_6, theme::HIT_MIN),
        Button::Text => (theme::FONT_NOTE, theme::SPACE_2, theme::SMALL_KEY),
    };
    view()
        .h(px(height))
        .px(px(pad))
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(if fluent() {
            theme::RADIUS_FLUENT_ROW
        } else {
            height / 2.0
        }))
        .key_feedback()
        .bg(move || look().0)
        .role(AccessibilityRole::Button)
        .label(label)
        .focusable(true)
        .child(
            text(label)
                .font(font)
                .text_color(move || look().1)
                .whitespace_nowrap()
                .accessibility_elements_hidden(true),
        )
}

/// The header of a page of 设置 or 服务器设置: over its boxes, with no
/// line, so nothing moves between the two windows or their pages.
pub fn pane_header() -> View {
    view()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(theme::SPACE_5))
        .h(px(theme::PANE_HEADER))
        .px(px(theme::SPACE_12))
}

pub fn pane_title(title: impl IntoReactive<SharedString>) -> Text {
    text(title)
        .role(AccessibilityRole::Header)
        .font(theme::FONT_PANE_TITLE)
        .one_line()
}

/// What scrolls under `pane_header`: the page shown.
pub fn pane_body(page: impl IntoElement) -> Scroll {
    scroll().flex_1().child(
        view()
            .px(px(theme::SPACE_12))
            .pb(px(theme::SPACE_12))
            .child(page),
    )
}

/// `part` of a page, which scrolls into view each time `opened` changes:
/// what a press there opens may stand under the window's lower edge.
pub fn kept_in_view<T: PartialEq + 'static>(part: View, opened: impl Fn() -> T + 'static) -> View {
    let at = element_ref();
    let opened = computed(opened);
    let ready = Cell::new(false);
    effect(move || {
        opened.with(|_| ());
        if ready.replace(true) {
            at.reveal(RevealOptions::default().vertical(ScrollAlignment::Nearest));
        }
    });
    // A little more than the part, so that it ends before the window does.
    let around = view()
        .absolute()
        .inset_0()
        .top(px(-theme::SPACE_8))
        .bottom(px(-theme::SPACE_8))
        .pointer_events(PointerEvents::None)
        .element_ref(&at);
    part.relative().child(around)
}

/// A page's boxes, one under the other.
pub fn boxes() -> View {
    view().gap(px(theme::SPACE_8))
}

/// A box of rows, as the system's grouped form draws it.
pub fn group() -> View {
    view()
        .py(px(theme::SPACE_1))
        .rounded(px(theme::RADIUS_GROUP))
        .bg(move || colors().fill_pressed)
}

/// A row of a group: what it sets on the left, the control at the right.
/// `noted` gives it a line under its label.
pub fn form_row(label: impl IntoElement, control: impl IntoElement) -> View {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(theme::SPACE_6))
        .min_h(px(theme::ROW_SETTING))
        .px(px(theme::SPACE_8))
        .child(label)
        .child(control)
}

/// A `form_row`'s label with `note` under it, where it has one.
pub fn noted(label: impl IntoReactive<SharedString>, note: impl IntoElement) -> View {
    view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(theme::SPACE_1))
        .py(px(theme::SPACE_4))
        .child(text(label).font(theme::FONT_BODY))
        .child(note)
}

/// A quiet line in a box: what a setting does, or why it cannot act.
pub fn note(line: impl IntoReactive<SharedString>) -> Text {
    text(line)
        .role(AccessibilityRole::Text)
        .font(theme::FONT_NOTE)
        .text_color(move || colors().text_secondary)
}

pub fn separator() -> View {
    view()
        .h(px(theme::SPACE_HAIRLINE))
        .ml(px(theme::SPACE_8))
        .flex_none()
        .bg(move || colors().line)
        .accessibility_elements_hidden(true)
}

pub fn section_header(title: impl IntoReactive<SharedString>, first: bool) -> View {
    let top = if first {
        theme::SPACE_3
    } else {
        theme::SPACE_11
    };
    view()
        .px(px(theme::SPACE_8))
        .pt(px(top))
        .pb(px(theme::SPACE_3))
        .child(
            text(title)
                .role(AccessibilityRole::Header)
                .font(theme::FONT_SECTION)
                .text_color(move || colors().text_tertiary)
                .one_line(),
        )
}

pub fn banner(line: impl IntoReactive<SharedString> + Clone, error: bool) -> View {
    let fill = move || {
        if error {
            colors().danger_soft
        } else {
            colors().fill_key
        }
    };
    let ink = move || {
        if error {
            colors().danger
        } else {
            colors().text_secondary
        }
    };
    view()
        .flex_row()
        .flex_1()
        .items_center()
        .gap(px(theme::SPACE_5))
        .min_h(px(theme::CONTROL_SIZE))
        .px(px(theme::SPACE_5))
        .py(px(theme::SPACE_3))
        .rounded(px(theme::RADIUS_LARGE_CONTROL))
        .bg(fill)
        .role(AccessibilityRole::Alert)
        .label(line.clone())
        .accessibility_live_region(|| LiveRegion::Polite)
        .child(icon("alert", theme::ICON_ROW, ink))
        .child(
            text(line)
                .font(theme::FONT_BODY)
                .flex_1()
                .text_color(move || colors().text_primary)
                .accessibility_elements_hidden(true),
        )
}

/// `input` with the text of `edit`, which `commit` commits on Return and
/// as the field loses the focus. Escape leaves the value as it was.
pub fn edited(input: Input, edit: Edit, commit: fn(&Edit)) -> Input {
    let (shown, typed, submit) = (edit.clone(), edit.clone(), edit.clone());
    let dropped = edit.clone();
    input
        .value(move || shown.text())
        .on_change(move |v: &str| typed.write(v))
        .on_submit(move |_: &str| commit(&submit))
        // The window closes next, which sends what is not sent yet.
        .on_key_press(move |key: &str| {
            if key == "Escape" {
                dropped.clear();
            }
        })
        .on_blur(move || commit(&edit))
}

pub fn page<T: Copy + PartialEq + 'static>(
    current: impl Fn() -> T + 'static,
    order: &'static [T],
    draw: impl Fn(T) -> AnyElement + 'static,
) -> impl IntoElement {
    let selected = computed(current);
    let previous = std::cell::Cell::new(None);
    dynamic(move || {
        let tab = selected.get();
        let index = order.iter().position(|p| *p == tab).unwrap_or_default();
        let content = view().child(draw(tab));
        match previous.replace(Some(index)) {
            Some(last) if last != index => {
                let offset = if index > last {
                    theme::SPACE_7
                } else {
                    -theme::SPACE_7
                };
                motion::enter(content, offset, 1.0)
            }
            _ => content,
        }
    })
}

pub fn tab_highlight<T: Copy + PartialEq + 'static>(
    targets: &[(T, ElementRef)],
    current: impl Fn() -> T + 'static,
) -> View {
    let targets = targets.to_vec();
    motion::indicator(move || {
        let selected = current();
        targets
            .iter()
            .find(|(p, _)| *p == selected)
            .map(|(_, at)| *at)
    })
}

pub fn tabs<T: Copy + PartialEq + 'static, const N: usize>(
    all: [T; N],
    current: impl Fn() -> T + Copy + 'static,
    allowed: impl Fn(T) -> bool + Copy + 'static,
    draw: impl Fn(T) -> View + Copy + 'static,
) -> View {
    let items = all.map(|p| (p, element_ref()));
    view()
        .gap(px(theme::SPACE_1))
        .role(AccessibilityRole::Tablist)
        .child(
            tab_highlight(&items, current)
                .test_id("tab-highlight")
                .left(px(0.0))
                .right(px(0.0))
                .rounded(px(look::radius_row()))
                .bg(|| colors().fill_selected),
        )
        .children(items.map(|(p, at)| when(move || allowed(p), move || draw(p).element_ref(&at))))
}

/// How large a segmented control is: a settings row's, the same one whose
/// items share the width it has, or the compact one in a card of the
/// network panel.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Segments {
    Row,
    Wide,
    Card,
}

pub fn segmented<T: Copy + PartialEq + 'static>(
    size: Segments,
    label: Word,
    all: impl IntoIterator<Item = T>,
    name: impl Fn(T) -> Word + Copy + 'static,
    on: impl Fn() -> T + Copy + 'static,
    choose: impl Fn(T) + Copy + 'static,
) -> View {
    let items: Vec<_> = all.into_iter().map(|t| (t, element_ref())).collect();
    let card = size == Segments::Card;
    let (height, inset, pad, font) = if card {
        (
            theme::NET_SEGMENT,
            theme::half(theme::NET_SEGMENT - theme::NET_SEGMENT_ITEM),
            theme::SPACE_5,
            theme::FONT_NET_HEADING,
        )
    } else {
        (
            theme::HIT_MIN,
            theme::SPACE_1,
            theme::SPACE_7,
            theme::FONT_CONTROL,
        )
    };
    let radius = if fluent() && !card {
        theme::RADIUS_FLUENT_KEY
    } else {
        theme::half(height)
    };
    let highlight = tab_highlight(&items, on)
        .test_id("segment-highlight")
        .top(px(inset))
        .bottom(px(inset))
        .rounded(px(radius - inset));
    let highlight = if card {
        highlight.bg(|| colors().fill_track)
    } else {
        highlight
            .bg(|| colors().fill_thumb)
            .style_with(|s| s.shadow(box_shadow(shadows().shadow_e1)))
    };
    view()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(theme::SPACE_1))
        .h(px(height))
        .p(px(inset))
        .rounded(px(radius))
        .bg(move || {
            if card {
                colors().line
            } else {
                colors().fill_key
            }
        })
        .role(AccessibilityRole::Radiogroup)
        .label(label)
        .accessibility_value(move || {
            Some(AccessibilityValue {
                text: Some(name(on()).get().into()),
                ..AccessibilityValue::default()
            })
        })
        .child(highlight)
        .children(items.into_iter().map(move |(t, at)| {
            let shown = move || on() == t;
            view()
                .element_ref(&at)
                .h_full()
                .px(px(pad))
                .justify_center()
                .map(|item| match size {
                    Segments::Wide => item.flex_1().items_center(),
                    Segments::Row | Segments::Card => item,
                })
                .rounded(px(radius - inset))
                .key_feedback()
                .role(AccessibilityRole::Radio)
                .label(name(t))
                .accessibility_state(move || a11y_checked(shown()))
                .on_press(move || choose(t))
                .child(
                    text(name(t))
                        .font(font)
                        .style_with(move |s| {
                            if shown() && !card {
                                s.font_weight(theme::weight(theme::WEIGHT_STRONG))
                            } else {
                                s
                            }
                        })
                        .text_color(move || {
                            if shown() {
                                colors().text_primary
                            } else {
                                colors().text_secondary
                            }
                        })
                        .whitespace_nowrap()
                        .accessibility_elements_hidden(true),
                )
        }))
}

pub fn switch(
    label: impl IntoReactive<SharedString>,
    on: impl Fn() -> bool + Copy + 'static,
    set: impl Fn(bool) + 'static,
) -> View {
    let windows = fluent();
    let (width, height, knob) = if windows {
        (
            theme::SWITCH_WIDTH_FLUENT,
            theme::SWITCH_HEIGHT_FLUENT,
            theme::KNOB_FLUENT,
        )
    } else {
        (theme::SWITCH_WIDTH, theme::SWITCH_HEIGHT, theme::KNOB)
    };
    view()
        .w(px(width))
        .h(px(height))
        .flex_none()
        .flex_row()
        .items_center()
        .pl(px(theme::half(height - knob)))
        .rounded_full()
        .group()
        .focus_ring()
        .cursor_pointer()
        .bg(move || {
            if on() {
                colors().action
            } else if windows {
                colors().fill_pressed
            } else {
                colors().fill_track
            }
        })
        .map(move |v| {
            if windows {
                v.ring(px(theme::SPACE_HAIRLINE)).ring_color(move || {
                    if on() {
                        colors().clear
                    } else {
                        colors().text_secondary
                    }
                })
            } else {
                v
            }
        })
        .transition_colors()
        .duration(|| motion::duration(theme::DURATION_RELEASE))
        .role(AccessibilityRole::Switch)
        .label(label)
        .accessibility_state(move || a11y_checked(on()))
        .on_press(move || set(!on()))
        .child(
            view()
                .size(px(knob))
                .rounded_full()
                .pointer_events(PointerEvents::None)
                .bg(move || {
                    if !windows {
                        colors().knob
                    } else if on() {
                        colors().action_on
                    } else {
                        colors().text_secondary
                    }
                })
                .style_with(move |s| {
                    if windows {
                        s
                    } else {
                        s.shadow(box_shadow(shadows().shadow_e1))
                    }
                })
                .translate_x(move || px(if on() { width - height } else { 0.0 }))
                .transition()
                .duration(|| motion::duration(theme::DURATION_RELEASE))
                .ease_bezier(0.2, 0.85, 0.24, 1.0)
                .group_hover(|s| s.scale(|| motion::scale(1.055)))
                .group_active(|s| s.scale(|| motion::scale(1.12))),
        )
}

/// A slider's colors: the track, and the part up to the value.
#[derive(Clone, Copy)]
pub struct Rail {
    pub rest: fn() -> Rgba,
    pub run: fn() -> Rgba,
}

/// The app's own, for a slider on one of its surfaces.
pub const RAIL: Rail = Rail {
    rest: || colors().fill_track,
    run: || colors().action,
};

/// Says in `pressed` while the pointer is down on `v`, wherever it drags
/// to: a slider says nothing of a press that has not moved it.
pub fn track_press(v: View, pressed: Signal<bool>) -> View {
    v.on_touch(move |e: &TouchEvent| match e.phase {
        TouchPhase::Start => pressed.set(true),
        TouchPhase::Move => {}
        TouchPhase::End | TouchPhase::Cancel => pressed.set(false),
    })
}

pub fn slider(
    label: impl Fn() -> String + 'static,
    rail: Rail,
    (low, high, step): (f64, f64, f64),
    value: impl Fn() -> f64 + 'static,
    set: impl Fn(f64) + 'static,
) -> SliderElement {
    base_slider()
        .min(low)
        .max(high)
        .step(step)
        .value(move || SliderValue::Single(value()))
        .accessibility_label(move || Some(SharedString::from(label())))
        .w_full()
        // No class sheet is loaded, so every part is styled here.
        .track_style(|s| s.h(px(theme::SLIDER)).justify_center())
        .indicator_style(move |s| s.h(px(theme::TRACK)).rounded_full().bg(rail.rest))
        .range_style(move |s| s.rounded_full().bg(rail.run))
        .thumb_style(|s| s.size(px(theme::THUMB)))
        .render_thumb(|_: &nsh_base::SliderThumbContext| {
            motion::slider_thumb()
                .bg(|| colors().knob)
                .style_with(|s| s.shadow(box_shadow(shadows().shadow_e1)))
        })
        .on_change(move |v: &SliderValue| {
            if let SliderValue::Single(v) = *v {
                set(v);
            }
        })
}

pub trait Field: Styled + Interactive {
    fn field(self) -> Self {
        self.h(px(theme::HIT_MIN))
            .px(px(theme::SPACE_5))
            .rounded(px(look::radius_row()))
            .focus(|s| {
                s.border_color(|| colors().action)
                    .ring(px(theme::SPACE_HAIRLINE))
                    .ring_color(|| colors().action)
            })
            .transition_colors()
            .duration(|| motion::duration(theme::DURATION_FAST))
            .bg(move || colors().surface_input)
            .border(px(theme::SPACE_HAIRLINE))
            .border_color(move || colors().line_border)
            .text_color(move || colors().text_primary)
            .font(theme::FONT_BODY)
    }
}

impl<T: Styled + Interactive> Field for T {}

pub fn action_row(icon_name: &'static str, label: Word, destructive: bool) -> View {
    let ink = move || {
        if destructive {
            colors().danger
        } else {
            colors().text_primary
        }
    };
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_5))
        .h(px(theme::ROW_MENU))
        .px(px(theme::SPACE_5))
        .rounded(px(look::radius_row()))
        .row_feedback()
        .role(AccessibilityRole::Button)
        .label(label)
        .focusable(true)
        .child(icon(icon_name, theme::ICON_MD, ink))
        .child(
            text(label)
                .font(theme::FONT_BODY)
                .text_color(ink)
                .one_line()
                .accessibility_elements_hidden(true),
        )
}

/// The menu of a choice, the one set checked.
pub fn choices<T: Copy + PartialEq + 'static, S: Into<String>>(
    items: impl IntoIterator<Item = T>,
    current: T,
    label: impl Fn(T) -> S,
    select: impl Fn(T) + Copy + 'static,
) -> Vec<MenuItem> {
    items
        .into_iter()
        .map(|item| {
            MenuItem::new(label(item))
                .checked(item == current)
                .on_select(move || select(item))
        })
        .collect()
}

/// A row's ⋯: what else can be done about `of`.
pub fn more_key(
    which: ActionMenu,
    of: impl Fn() -> String + 'static,
    items: impl Fn() -> Vec<MenuItem> + 'static,
) -> View {
    let key = look::bare_key(|| "ellipsis", || strings::MORE, || false)
        .label(move || strings::spoken(&[&of(), strings::MORE.get()]));
    action_menu(which, signal(false), key, items)
}

/// What an image's menu says: choose another, and remove the one set.
pub struct ImageWords {
    pub choose: Word,
    pub remove: Word,
}

pub const AVATAR_WORDS: ImageWords = ImageWords {
    choose: strings::CHOOSE_AVATAR,
    remove: strings::REMOVE_AVATAR,
};

pub const ICON_WORDS: ImageWords = ImageWords {
    choose: strings::CHOOSE_ICON,
    remove: strings::REMOVE_ICON,
};

/// A face that, pressed, offers to choose another image and, while one is
/// set, to remove it.
pub fn image_menu(
    which: ActionMenu,
    face: impl Fn() -> Face + Clone + 'static,
    label: impl Fn() -> String + 'static,
    words: ImageWords,
    set: impl Fn() -> bool + Copy + 'static,
    choose: impl Fn() + Copy + 'static,
    remove: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let key = view()
        .rounded_full()
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(label)
        .tooltip(tip(words.choose))
        .child(avatar(face, theme::AVATAR_SELF, || false));
    action_menu(which, signal(false), key, move || {
        let mut items = vec![MenuItem::new(words.choose.get()).on_select(choose)];
        if set() {
            let item = MenuItem::new(words.remove.get()).destructive(true);
            items.push(item.on_select(remove));
        }
        items
    })
}

/// A side's device as a value menu that shows `value`: 跟随系统 first,
/// then the devices, the one chosen checked. A pick goes to the core, which
/// keeps it. The button stays as the devices change, and so does its open
/// menu, which lists them as they are.
pub fn device_button(
    which: ValueMenu,
    input: bool,
    control: impl Fn() -> DeviceControl + Copy + 'static,
    value: impl Fn() -> String + Copy + 'static,
) -> View {
    let items = move || {
        let DeviceControl::Picker { options, .. } = control() else {
            return Vec::new();
        };
        (options.into_iter())
            .map(|o| {
                MenuItem::new(o.label)
                    .checked(o.selected)
                    .on_select(move || {
                        let uid = o.uid.clone();
                        core(|c| {
                            if input {
                                c.set_input_device(uid);
                            } else {
                                c.set_output_device(uid);
                            }
                        });
                    })
            })
            .collect()
    };
    let name = move || control().name().get().to_owned();
    value_menu(which, name, value, items)
}

pub fn nav_tab(
    height: f32,
    icon_name: &'static str,
    label: Word,
    on: impl Fn() -> bool + Copy + 'static,
    press: impl Fn() + 'static,
) -> View {
    let ink = move || {
        if on() {
            colors().text_primary
        } else {
            colors().text_secondary
        }
    };
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_5))
        .h(px(height))
        .px(px(theme::SPACE_5))
        .rounded(px(look::radius_row()))
        .row_feedback()
        .role(AccessibilityRole::Tab)
        .label(label)
        .accessibility_state(move || a11y_selected(on()))
        .on_press(press)
        .child(icon(icon_name, theme::ICON_MD, ink))
        .child(
            text(label)
                .font(theme::FONT_BODY_MEDIUM)
                .style_with(move |s| {
                    if on() {
                        s.font_weight(theme::weight(theme::WEIGHT_STRONG))
                    } else {
                        s
                    }
                })
                .text_color(ink)
                .accessibility_elements_hidden(true),
        )
}

pub fn empty_note(word: Word) -> impl IntoElement {
    view()
        .min_h(px(theme::ROW_FORM))
        .items_center()
        .justify_center()
        .child(
            text(word)
                .font(theme::FONT_BODY)
                .text_color(move || colors().text_secondary),
        )
}
