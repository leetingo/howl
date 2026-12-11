//! What differs between the platforms: one layout, drawn as Liquid Glass
//! on macOS and as Fluent on Windows.

use howl_ui::language::Word;
use howl_ui::theme::{self, box_shadow, colors, shadows};
use nsh_core::GlassEffect;
use nsh_core::prelude::*;

use crate::parts::{fluent, tip};

/// A surface that floats over the card: Liquid Glass where macOS has it
/// (26 and later), else the glass color with a blur; on Windows a solid
/// layer with its stroke and shadow.
pub fn floating(v: View) -> View {
    if fluent() {
        return v
            .bg(move || colors().surface_popover)
            .border(px(theme::SPACE_HAIRLINE))
            .border_color(move || colors().line_border)
            .style_with(move |s| s.shadow(box_shadow(shadows().shadow_e3)));
    }
    let v = v.style_with(move |s| s.shadow(box_shadow(shadows().shadow_e3)));
    if os_version().0 >= 26 {
        v.glass_effect(GlassEffect::Regular)
    } else {
        v.bg(move || colors().surface_glass)
            .backdrop_blur(px(theme::SPACE_12))
            .border(px(theme::SPACE_HAIRLINE))
            .border_color(move || colors().line_border)
    }
}

/// A popover's or the dock's corner radius.
pub fn radius_float() -> f32 {
    if fluent() {
        theme::RADIUS_FLUENT
    } else {
        theme::RADIUS_SHELL
    }
}

/// A row's or a field's corner radius.
pub fn radius_row() -> f32 {
    if fluent() {
        theme::RADIUS_FLUENT_ROW
    } else {
        theme::RADIUS_ROW
    }
}

/// A member card's and a live picture's corner radius.
pub fn radius_tile() -> f32 {
    if fluent() {
        theme::RADIUS_FLUENT
    } else {
        theme::RADIUS_MEMBER_CARD
    }
}

/// A pane title's weight: Segoe UI's semibold on Windows, bold on macOS.
pub fn title_weight() -> FontWeight {
    if fluent() {
        theme::weight(theme::WEIGHT_STRONG)
    } else {
        FontWeight(theme::FONT_PANE_TITLE.weight)
    }
}

/// A key in a card's header (邀请, the chat toggle) and by the chat's
/// field: a glass circle on macOS, a square with no fill until hovered on
/// Windows. `on` gives it the selected fill.
pub fn header_key(
    name: impl Fn() -> &'static str + Copy + 'static,
    label: impl Fn() -> Word + Copy + 'static,
    on: impl Fn() -> bool + Copy + 'static,
) -> View {
    key(name, label, on, true)
}

/// A key on a floating surface (the dock's bell, the call bar's ⌃): as
/// [`header_key`], with no glass of its own, as glass does not stack.
pub fn bare_key(
    name: impl Fn() -> &'static str + Copy + 'static,
    label: impl Fn() -> Word + Copy + 'static,
    on: impl Fn() -> bool + Copy + 'static,
) -> View {
    key(name, label, on, false)
}

fn key(
    name: impl Fn() -> &'static str + Copy + 'static,
    label: impl Fn() -> Word + Copy + 'static,
    on: impl Fn() -> bool + Copy + 'static,
    glass: bool,
) -> View {
    let key = view()
        .relative()
        .w(px(theme::HEADER_KEY))
        .h(px(theme::HEADER_KEY))
        .flex_none()
        .items_center()
        .justify_center()
        .role(AccessibilityRole::Button)
        .label(move || label().get())
        .tooltip(tip(move || label().get()));
    let key = if fluent() {
        key.rounded(px(theme::RADIUS_FLUENT_ROW))
            .hover(move |s| s.bg(colors().fill_pressed))
    } else if glass {
        floating(key.rounded_full())
    } else {
        key.rounded_full()
            .hover(move |s| s.bg(colors().fill_pressed))
    };
    key.child(when(on, || {
        view()
            .absolute()
            .top(px(0.0))
            .bottom(px(0.0))
            .left(px(0.0))
            .right(px(0.0))
            .rounded(px(if fluent() {
                theme::RADIUS_FLUENT_ROW
            } else {
                theme::HEADER_KEY
            }))
            .bg(move || colors().fill_track)
            .accessibility_elements_hidden(true)
    }))
    .child(dynamic(move || {
        crate::parts::icon(name(), theme::ICON_MD, move || colors().text_primary)
    }))
}
