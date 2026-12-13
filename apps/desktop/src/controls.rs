//! Shared desktop controls for dialogs, settings and menus.

use howl_ui::language::Word;
use howl_ui::motion::{self, Feedback};
use howl_ui::theme::{self, box_shadow, colors, shadows};
use howl_ui::widgets::{a11y_checked, a11y_selected};
use nsh_base::{SliderValue, slider as base_slider};
use nsh_core::element::desktop::{MenuItem, popup_menu};
use nsh_core::prelude::*;
use nsh_core::{AccessibilityValue, LiveRegion};

use crate::look;
use crate::parts::{Typeset, fluent, icon};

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

pub fn segmented<T: Copy + PartialEq + 'static>(
    label: Word,
    all: impl IntoIterator<Item = T>,
    name: impl Fn(T) -> Word + Copy + 'static,
    on: impl Fn() -> T + Copy + 'static,
    choose: impl Fn(T) + Copy + 'static,
) -> View {
    let items: Vec<_> = all.into_iter().map(|t| (t, element_ref())).collect();
    let radius = if fluent() {
        theme::RADIUS_FLUENT_KEY
    } else {
        theme::HIT_MIN / 2.0
    };
    view()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(theme::SPACE_1))
        .h(px(theme::HIT_MIN))
        .p(px(theme::SPACE_1))
        .rounded(px(radius))
        .bg(move || colors().fill_key)
        .role(AccessibilityRole::Radiogroup)
        .label(label)
        .accessibility_value(move || {
            Some(AccessibilityValue {
                text: Some(name(on()).get().into()),
                ..AccessibilityValue::default()
            })
        })
        .child(
            tab_highlight(&items, on)
                .test_id("segment-highlight")
                .top(px(theme::SPACE_1))
                .bottom(px(theme::SPACE_1))
                .rounded(px(radius - theme::SPACE_1))
                .bg(|| colors().fill_thumb)
                .style_with(|s| s.shadow(box_shadow(shadows().shadow_e1))),
        )
        .children(items.into_iter().map(move |(t, at)| {
            let shown = move || on() == t;
            view()
                .element_ref(&at)
                .h_full()
                .px(px(theme::SPACE_7))
                .justify_center()
                .rounded(px(radius - theme::SPACE_1))
                .key_feedback()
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
        .range_style(|s| s.rounded_full().bg(colors().action))
        .thumb_style(|s| {
            s.size(px(theme::THUMB))
                .transition_transform()
                .duration(motion::duration(theme::DURATION_FAST))
                .group_active(|s| s.scale(motion::scale(1.1)))
        })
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
