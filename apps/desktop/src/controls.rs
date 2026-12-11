//! The v0.1.2 controls the desktop windows draw with (docs/ui-mac.md 4.11
//! to 4.23): the popover's chrome, a dialog's footer, the rows of a
//! settings page and of a popover's action list, the segmented control,
//! the switch, the slider, the text field, the buttons, the section
//! header and the banner.

use howl_ui::language::Word;
use howl_ui::theme::{self, box_shadow, colors, shadows};
use howl_ui::widgets::{a11y_checked, a11y_selected};
use nsh_base::{SliderValue, slider as base_slider};
use nsh_core::element::desktop::{MenuItem, popup_menu};
use nsh_core::prelude::*;
use nsh_core::{AccessibilityValue, LiveRegion};

use crate::parts::{Typeset, icon};

/// A popover's card (4.11): the popover surface, its border and the e3
/// shadow. The caller sets its padding.
pub fn popover(width: f32) -> View {
    view()
        .w(px(width))
        .test_id("popover")
        .rounded(px(theme::RADIUS_POPOVER))
        .bg(move || colors().surface_popover)
        .border(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line_border)
        .style_with(move |s| s.shadow(box_shadow(shadows().shadow_e3)))
        .text_color(move || colors().text_primary)
}

/// A dialog's footer (4.11): its buttons at the right, the primary one
/// last, under a separator.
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

/// The buttons of 4.20; a window has one primary button at most.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Primary,
    Secondary,
    Destructive,
    /// No fill: 恢复 0 dB.
    Text,
}

pub fn button(kind: Button, label: Word) -> View {
    // The fill, then the ink.
    let look = move || {
        let c = colors();
        match kind {
            Button::Primary => (c.button_primary_bg, c.button_primary_text),
            Button::Secondary => (c.fill_key, c.text_primary),
            Button::Destructive => (c.danger_soft, c.danger),
            Button::Text => (c.clear, c.text_secondary),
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
        .rounded(px(theme::RADIUS_CONTROL))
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

/// A row of a settings page (4.15, 4.19): what it sets on the left, its
/// control at the right.
pub fn setting_row(label: impl IntoReactive<SharedString>, control: impl IntoElement) -> View {
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_6))
        .min_h(px(theme::ROW_SETTING))
        .px(px(theme::SPACE_8))
        .child(
            text(label)
                .font(theme::FONT_BODY)
                .flex_1()
                .text_color(move || colors().text_primary),
        )
        .child(control)
}

/// The line between two rows of a group, in line with their text.
pub fn separator() -> View {
    view()
        .h(px(theme::SPACE_HAIRLINE))
        .ml(px(theme::SPACE_8))
        .flex_none()
        .bg(move || colors().line)
        .accessibility_elements_hidden(true)
}

/// The title of a group of rows (4.23); the first under a page's title
/// sits closer to it.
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

/// A message about the page (4.23); `error` draws it in the destructive
/// tint, which only errors take. A screen reader hears it as it shows.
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

/// The segmented control (4.13): one choice of a few, `on` the one set; a
/// press on another calls `choose` with it.
pub fn segmented<T: Copy + PartialEq + 'static>(
    label: Word,
    all: impl IntoIterator<Item = T>,
    name: impl Fn(T) -> Word + Copy + 'static,
    on: impl Fn() -> T + Copy + 'static,
    choose: impl Fn(T) + Copy + 'static,
) -> View {
    view()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(theme::SPACE_1))
        .h(px(theme::HIT_MIN))
        .p(px(theme::SPACE_1))
        .rounded(px(theme::RADIUS_LARGE_CONTROL))
        .bg(move || colors().fill_key)
        .role(AccessibilityRole::Radiogroup)
        .label(label)
        .accessibility_value(move || {
            Some(AccessibilityValue {
                text: Some(name(on()).get().into()),
                ..AccessibilityValue::default()
            })
        })
        .children(all.into_iter().map(move |t| {
            let shown = move || on() == t;
            view()
                .h_full()
                .px(px(theme::SPACE_7))
                .justify_center()
                .rounded(px(theme::RADIUS_ROW))
                .bg(move || {
                    if shown() {
                        colors().fill_thumb
                    } else {
                        colors().clear
                    }
                })
                .style_with(move |s| {
                    if shown() {
                        s.shadow(box_shadow(shadows().shadow_e1))
                    } else {
                        s
                    }
                })
                .role(AccessibilityRole::Radio)
                .label(name(t))
                .accessibility_state(move || a11y_checked(shown()))
                .on_press(move || choose(t))
                .child(
                    text(name(t))
                        .font(theme::FONT_CONTROL)
                        .style_with(move |s| {
                            if shown() {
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

/// The switch (4.15), its track in the neutral ink while on: the accent
/// means speaking only.
pub fn switch(
    label: impl IntoReactive<SharedString>,
    on: impl Fn() -> bool + Copy + 'static,
    set: impl Fn(bool) + 'static,
) -> View {
    view()
        .w(px(theme::SWITCH_WIDTH))
        .h(px(theme::SWITCH_HEIGHT))
        .p(px(theme::SPACE_1))
        .flex_none()
        .flex_row()
        .justify_start()
        .rounded_full()
        .bg(move || {
            if on() {
                colors().text_secondary
            } else {
                colors().fill_track
            }
        })
        .style_with(move |s| if on() { s.justify_end() } else { s })
        .transition_colors()
        .duration(theme::DURATION_FAST)
        .role(AccessibilityRole::Switch)
        .label(label)
        .accessibility_state(move || a11y_checked(on()))
        .on_press(move || set(!on()))
        .child(
            view()
                .w(px(theme::KNOB))
                .h(px(theme::KNOB))
                .rounded_full()
                .bg(move || colors().knob)
                .style_with(move |s| s.shadow(box_shadow(shadows().shadow_e1))),
        )
}

/// The slider (4.16) from `low` to `high` in `step`s: its fill in the
/// neutral ink, as a level is not a voice.
pub fn slider(
    label: impl Fn() -> String + 'static,
    (low, high, step): (f64, f64, f64),
    value: impl Fn() -> f64 + 'static,
    set: impl Fn(f64) + 'static,
) -> impl IntoElement {
    base_slider()
        .min(low)
        .max(high)
        .step(step)
        .value(move || SliderValue::Single(value()))
        .accessibility_label(move || Some(SharedString::from(label())))
        .w_full()
        // No class sheet is loaded, so every part is styled here.
        .track_style(|s| s.h(px(theme::SLIDER)).justify_center())
        .indicator_style(|s| s.h(px(theme::TRACK)).rounded_full().bg(colors().fill_track))
        .range_style(|s| s.rounded_full().bg(colors().text_primary))
        .thumb_style(|s| {
            s.size(px(theme::THUMB))
                .rounded_full()
                .bg(colors().knob)
                .shadow(box_shadow(shadows().shadow_e1))
        })
        .on_change(move |v: &SliderValue| {
            if let SliderValue::Single(v) = *v {
                set(v);
            }
        })
}

/// The text field's box (4.19).
pub trait Field: Styled + Sized {
    fn field(self) -> Self {
        self.h(px(theme::HIT_MIN))
            .px(px(theme::SPACE_5))
            .rounded(px(theme::RADIUS_CONTROL))
            .bg(move || colors().surface_input)
            .border(px(theme::SPACE_HAIRLINE))
            .border_color(move || colors().line_border)
            .text_color(move || colors().text_primary)
            .font(theme::FONT_BODY)
    }
}

impl<T: Styled> Field for T {}

/// A row of a popover's action list (4.12): its icon and what it does;
/// a destructive one in the destructive ink, and last.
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
        .rounded(px(theme::RADIUS_ROW))
        .hover(move |s| s.bg(colors().fill_key))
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

pub fn choice_popup<T: Copy + PartialEq + 'static, S: Into<String>>(
    items: impl IntoIterator<Item = T>,
    current: T,
    label: impl Fn(T) -> S,
    select: impl Fn(T) + Copy + 'static,
) {
    let items = items
        .into_iter()
        .map(|item| {
            MenuItem::new(label(item))
                .checked(item == current)
                .on_select(move || select(item))
        })
        .collect();
    drop(popup_menu(items));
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
        .rounded(px(theme::RADIUS_ROW))
        .bg(move || {
            if on() {
                colors().fill_selected
            } else {
                colors().clear
            }
        })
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
