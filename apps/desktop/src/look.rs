//! What differs between the platforms: one layout, drawn as Liquid Glass
//! on macOS and as Fluent on Windows.

use howl_ui::core::Color;
use howl_ui::language::Word;
use howl_ui::motion::{self, Feedback};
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

/// The ground a person's avatar stands on, large: the stage's surface
/// with a glow of `color` in its middle.
pub fn lit(v: View, color: impl Fn() -> Color + 'static) -> View {
    v.rounded(px(radius_tile()))
        .bg(move || colors().surface_stage)
        .bg_radial()
        .gradient_from(move || colors().avatar_ground(color()))
        .gradient_to(move || colors().surface_stage)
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
    key(name, label, on, true, theme::ICON_MD)
}

/// A key on a floating surface (the call bar's ⌃): as [`header_key`], with
/// no glass of its own, as glass does not stack.
pub fn bare_key(
    name: impl Fn() -> &'static str + Copy + 'static,
    label: impl Fn() -> Word + Copy + 'static,
    on: impl Fn() -> bool + Copy + 'static,
) -> View {
    key(name, label, on, false, theme::ICON_MD)
}

/// The bell and the gear: [`bare_key`] with the dock's larger icon.
pub fn dock_key(
    name: impl Fn() -> &'static str + Copy + 'static,
    label: impl Fn() -> Word + Copy + 'static,
    on: impl Fn() -> bool + Copy + 'static,
) -> View {
    key(name, label, on, false, theme::DOCK_ICON)
}

fn key(
    name: impl Fn() -> &'static str + Copy + 'static,
    label: impl Fn() -> Word + Copy + 'static,
    on: impl Fn() -> bool + Copy + 'static,
    glass: bool,
    size: f32,
) -> View {
    let key = view()
        .relative()
        .w(px(theme::HEADER_KEY))
        .h(px(theme::HEADER_KEY))
        .flex_none()
        .items_center()
        .justify_center()
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(move || label().get())
        .tooltip(tip(move || label().get()));
    let key = if fluent() {
        key.rounded(px(theme::RADIUS_FLUENT_ROW))
            .hover(|s| s.bg(|| colors().fill_pressed))
    } else if glass {
        floating(key.rounded_full())
    } else {
        key.rounded_full().hover(|s| s.bg(|| colors().fill_pressed))
    };
    key.child(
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
            .opacity(move || if on() { 1.0_f32 } else { 0.0 })
            .transition_opacity()
            .duration(|| motion::duration(theme::DURATION_FAST))
            .pointer_events(PointerEvents::None)
            .accessibility_elements_hidden(true),
    )
    .child(motion::symbol(name, move |glyph| {
        let icon = crate::parts::icon(glyph, size, || colors().text_primary);
        if glyph == "chevron-up" {
            view()
                .rotate(move || deg(if on() { 180.0 } else { 0.0 }))
                .transition_transform()
                .duration(|| motion::duration(theme::DURATION_RELEASE))
                .ease_out()
                .child(icon)
                .into_element()
        } else {
            icon.into_element()
        }
    }))
}

/// The layer over the window that a popup is drawn on.
pub fn popover_surface() -> View {
    view()
        .rounded(px(theme::RADIUS_POPOVER))
        .bg(move || colors().surface_popover)
        .border(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line_border)
        .style_with(move |s| s.shadow(box_shadow(shadows().shadow_e3)))
        .text_color(move || colors().text_primary)
}
