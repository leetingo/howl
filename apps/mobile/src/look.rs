//! How the app looks on both phones: the palette of the chosen theme, the
//! phone tokens, and the parts every screen shares (text, icons, avatars,
//! the tags, the small key, glass, the signal), so a shared element keeps
//! its size and font across screens.

use std::path::PathBuf;

use howl_ui::icons;
use howl_ui::images::{Face, Shown};
use howl_ui::language::Word;
use howl_ui::motion::{self, Feedback};
use howl_ui::scene::{Dot, Mark};
use howl_ui::theme::{self, PHONE, Palette, box_shadow, colors, shadows};
use nsh_core::element::StyleRefinement;
use nsh_core::element::{Image, ImageSrc};
use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_core::{GlassEffect, JsonValue};

/// Whether the app runs on iOS. The layout is the same on both phones;
/// the components follow each platform's style.
pub fn ios() -> bool {
    os() == Os::Ios
}

/// A value of the platform's component style: iOS's Liquid Glass style,
/// else Material 3's.
pub fn styled<T>(ios_style: T, material: T) -> T {
    if ios() { ios_style } else { material }
}

/// Times, addresses and counts that line up.
pub const MONO: &str = "SF Mono, Menlo, monospace";

pub fn label(content: impl IntoReactive<SharedString>, size: f32) -> Text {
    text(content).text_size(px(size)).whitespace_nowrap()
}

/// A stroke icon inherits its enclosing control’s current text color.
pub fn icon(name: &'static str, size: f32) -> impl IntoElement {
    let markup = howl_ui::icons::svg(name).unwrap_or_else(|| unreachable!("no icon {name}"));
    svg(ImageSrc::svg_markup(markup))
        .w(px(size))
        .h(px(size))
        .flex_none()
        .accessibility_elements_hidden(true)
}

/// Whether the system draws Liquid Glass: iOS 26 and later.
fn liquid_glass() -> bool {
    ios() && os_version().0 >= 26
}

/// A floating surface: Liquid Glass on iOS 26, the glass color with a
/// blur before it; Material 3's solid tonal surface with its elevation on
/// Android.
pub fn floating(v: View) -> View {
    if !ios() {
        v.bg(move || colors().surface_tonal)
            .style_with(move |s| s.shadow(box_shadow(shadows().shadow_e2)))
    } else if liquid_glass() {
        v.glass_effect(GlassEffect::Regular)
    } else {
        v.bg(move || colors().surface_glass)
            .backdrop_blur(px(PHONE.blur))
            .style_with(move |s| s.shadow(box_shadow(shadows().shadow_glass)))
    }
}

/// What a floating surface over the window's color looks like, for what is
/// drawn on it as if cut into it.
pub fn floating_color() -> Rgba {
    let c = colors();
    if !ios() {
        c.surface_tonal
    } else if liquid_glass() {
        c.surface_dock
    } else {
        c.surface_window.blend(c.surface_glass)
    }
}

/// A color of the theme as a native view's prop: RGBA, each part 0 to 1.
pub fn color(pick: fn(&Palette) -> Rgba) -> impl Fn() -> JsonValue + Copy + 'static {
    move || {
        let c = pick(&colors());
        JsonValue::Array(
            [c.r, c.g, c.b, c.a]
                .map(|v| JsonValue::from(f64::from(v)))
                .into(),
        )
    }
}

/// UIKit needs the touch to reach the glass. Keep labels transparent to
/// touches and leave room for the glass to expand beyond its bounds.
fn live_glass() -> NativeView {
    native(crate::GLASS_VIEW)
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
}

/// `live_glass` with `glyph`'s SF Symbol on it, `size` points, in `tint`.
fn with_symbol(
    glass: NativeView,
    glyph: &'static str,
    size: f32,
    tint: fn(&Palette) -> Rgba,
) -> NativeView {
    let symbol = icons::sf_symbol(glyph).unwrap_or_else(|| unreachable!("no SF Symbol {glyph}"));
    glass
        .prop("symbol", JsonValue::from(symbol))
        .prop("size", JsonValue::from(f64::from(size)))
        .prop("tint", color(tint))
}

/// The corners of a floating bar: a capsule on iOS, Material 3's on
/// Android.
pub fn capsule_shape(v: View) -> View {
    if ios() {
        v.rounded_full()
    } else {
        v.rounded(px(PHONE.material_dock_radius))
    }
}

/// The glyph of a bar's key on the bar itself, in the primary ink: on
/// iOS 26 the SF Symbol the glass keys show, a little smaller, as no
/// circle holds it.
pub fn bare_icon(glyph: &'static str) -> View {
    let l = &PHONE;
    let v = view().pointer_events(PointerEvents::None);
    if liquid_glass() {
        let bare = live_glass().prop("bare", JsonValue::from(true));
        v.absolute()
            .inset_0()
            .child(with_symbol(bare, glyph, l.icon, |c| c.text_primary))
    } else {
        v.child(icon(glyph, l.icon_bar))
    }
}

/// Keep the hit area independent of the platform's corner radius.
pub fn glass_key(glyph: &'static str, size: f32) -> View {
    let l = &PHONE;
    let key = view()
        .w(px(size))
        .h(px(size))
        .flex_none()
        .rounded_full()
        .items_center()
        .justify_center()
        .hit_slop(around(size))
        .text_color(move || colors().text_primary)
        .role(AccessibilityRole::Button);
    if liquid_glass() {
        key.child(with_symbol(live_glass(), glyph, l.icon_bar, |c| {
            c.text_primary
        }))
    } else {
        floating(key.key_feedback())
            .when(!ios(), |v| {
                v.rounded(px(l.material_dock_radius))
                    .bg(|| colors().action_soft)
                    .text_color(|| colors().action)
            })
            .child(icon(glyph, l.icon_bar))
    }
}

/// A round key over a picture, `size` across, its glyph `glyph_size`
/// across in the light ink pictures take: glass that reacts to the
/// finger on iOS 26; before it and on Android, the picture's dark fill
/// with a blur. The caller names it and adds what a press does.
pub fn picture_key(glyph: &'static str, size: f32, glyph_size: f32) -> View {
    let key = view()
        .w(px(size))
        .h(px(size))
        .flex_none()
        .rounded_full()
        .items_center()
        .justify_center()
        .text_color(move || colors().text_on_accent)
        .role(AccessibilityRole::Button);
    if liquid_glass() {
        key.child(with_symbol(live_glass(), glyph, glyph_size, |c| {
            c.text_on_accent
        }))
    } else {
        key.key_feedback()
            .bg(move || colors().fill_on_picture)
            .backdrop_blur(px(PHONE.blur))
            .child(icon(glyph, glyph_size))
    }
}

/// An icon key of a bar: a glass circle on iOS, Material 3's 48 icon
/// button without a fill on Android. The caller names it and adds what a
/// press does.
pub fn bar_key(glyph: &'static str) -> View {
    let l = &PHONE;
    if ios() {
        return glass_key(glyph, l.hit);
    }
    view()
        .w(px(l.material_key))
        .h(px(l.material_key))
        .flex_none()
        .rounded_full()
        .items_center()
        .justify_center()
        .hit_slop(around(l.material_key))
        .text_color(move || colors().text_primary)
        .role(AccessibilityRole::Button)
        .key_feedback()
        .child(icon(glyph, l.icon_bar))
}

/// A picture file filling its box, cropped to its shape.
pub fn picture(path: impl Fn() -> Option<PathBuf> + 'static) -> Image {
    image(move || {
        path()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    })
    .w_full()
    .h_full()
}

/// A game's icon before its name: a quiet box of its size until the file is
/// here, so that the name stays. The row says the game to a screen reader.
pub fn game_icon(shown: impl Fn() -> Option<Shown> + Copy + 'static) -> impl IntoElement {
    let l = &PHONE;
    let file = move || match shown() {
        Some(Shown::Picture(path)) => Some(path),
        _ => None,
    };
    when(
        move || shown().is_some(),
        move || {
            view()
                .w(px(l.game_icon))
                .h(px(l.game_icon))
                .flex_none()
                .overflow_hidden()
                .rounded(px(l.radius_tag))
                .bg(move || colors().fill_pressed)
                .accessibility_elements_hidden(true)
                .test_id("game-picture")
                .child(when(
                    move || file().is_some(),
                    move || {
                        view()
                            .size_full()
                            .child(picture(file).test_id("game-art"))
                            // Over the icon, so that a dark one has an edge
                            // on a dark surface, and a light one on a light
                            // one.
                            .child(
                                view()
                                    .absolute()
                                    .inset_0()
                                    .rounded(px(l.radius_tag))
                                    .border(px(l.hairline))
                                    .border_color(move || colors().line),
                            )
                    },
                ))
        },
    )
}

/// An avatar on a page of a list: the picture once it is here, else the
/// initial on the person's color, with the speaking ring around it, apart
/// from it by a gap the background shows through, and the status dot at
/// its bottom right while `dot` gives one.
pub fn avatar(
    face: impl Fn() -> Face + 'static,
    size: f32,
    speaking: impl Fn() -> bool + 'static,
    dot: impl Fn() -> Option<Dot> + 'static,
) -> impl IntoElement {
    avatar_on(|| colors().surface_window, face, size, speaking, dot)
}

/// As `avatar`, on `ground`, the color under it, which rings the status
/// dot so it stands off the face.
pub fn avatar_on(
    ground: impl Fn() -> Rgba + Copy + 'static,
    face: impl Fn() -> Face + 'static,
    size: f32,
    speaking: impl Fn() -> bool + 'static,
    dot: impl Fn() -> Option<Dot> + 'static,
) -> impl IntoElement {
    let face = computed(face);
    let speaking = computed(speaking);
    let dot = computed(dot);
    let pictured = move || face.with(|f| f.picture.is_some());
    let (width, ring) = theme::status_dot(size);
    let (gap, line) = theme::ring(size);
    let out = px(-(gap + line));
    view()
        .relative()
        .flex_none()
        .accessibility_elements_hidden(true)
        .child(
            view()
                .w(px(size))
                .h(px(size))
                .rounded_full()
                .overflow_hidden()
                .items_center()
                .justify_center()
                .bg(move || colors().avatar(face.with(|f| f.color)))
                .child(
                    when(pictured, move || {
                        picture(move || face.with(|f| f.picture.clone())).test_id("face-picture")
                    })
                    .otherwise(move || {
                        text(move || face.with(|f| f.initial.clone()))
                            .text_size(px(theme::initial_size(size)))
                            .font_weight(theme::weight(PHONE.bold))
                            .text_color(move || colors().text_on_accent)
                    }),
                ),
        )
        .child(
            view()
                .absolute()
                .top(out)
                .left(out)
                .right(out)
                .bottom(out)
                .rounded_full()
                .border(px(line))
                .border_color(move || colors().accent)
                .test_id("speaking-ring")
                .opacity(move || if speaking.get() { 1.0_f32 } else { 0.0 })
                .scale(move || {
                    if speaking.get() {
                        1.0
                    } else {
                        motion::scale(0.93)
                    }
                })
                .transition()
                .duration(|| motion::duration(theme::DURATION_FAST))
                .ease_out(),
        )
        .child(when(
            move || dot.get().is_some(),
            move || {
                view()
                    .absolute()
                    .right(px(-ring))
                    .bottom(px(-ring))
                    .w(px(theme::ringed(width, ring)))
                    .h(px(theme::ringed(width, ring)))
                    .rounded_full()
                    .border(px(ring))
                    .border_color(ground)
                    .bg(move || dot.get().map_or(colors().clear, |d| d.color(&colors())))
                    .test_id("status-dot")
            },
        ))
}

/// A server's or a channel's mark: its picture, else its initial on its
/// palette color, in a square `size` across with corners `radius`.
pub fn mark(face: impl Fn() -> Face + 'static, size: f32, radius: f32, text_size: f32) -> View {
    let face = computed(face);
    view()
        .w(px(size))
        .h(px(size))
        .flex_none()
        .rounded(px(radius))
        .overflow_hidden()
        .items_center()
        .justify_center()
        .bg(move || colors().avatar(face.with(|f| f.color)))
        .accessibility_elements_hidden(true)
        .child(
            when(
                move || face.with(|f| f.picture.is_some()),
                move || picture(move || face.with(|f| f.picture.clone())),
            )
            .otherwise(move || {
                text(move || face.with(|f| f.initial.clone()))
                    .text_size(px(text_size))
                    .font_weight(theme::weight(PHONE.bold))
                    .text_color(move || colors().text_on_accent)
            }),
        )
}

/// A channel's own picture or its initial, on a rounded square.
pub fn channel_avatar(face: impl Fn() -> Face + 'static) -> impl IntoElement {
    let l = &PHONE;
    mark(
        face,
        l.channel_mark,
        l.channel_mark_radius,
        l.channel_mark_text,
    )
}

/// The dot that says something is unread.
pub fn dot(size: f32) -> View {
    view()
        .w(px(size))
        .h(px(size))
        .flex_none()
        .rounded_full()
        .bg(move || colors().badge_bg)
}

/// An outlined tag after a name: 你, 管理员, 机器人. Screen readers hear it in
/// the row's own label.
fn outlined(text: Word) -> View {
    let l = &PHONE;
    view()
        .px(px(l.tag_x))
        .rounded(px(l.radius_tag))
        .border(px(l.hairline_strong))
        .border_color(move || colors().line_strong)
        .flex_none()
        .accessibility_elements_hidden(true)
        .child(label(text, l.chip_text).text_color(move || colors().text_secondary))
}

pub fn you_tag() -> impl IntoElement {
    outlined(howl_ui::strings::YOU_TAG)
}

pub fn admin_tag() -> impl IntoElement {
    outlined(howl_ui::strings::ADMIN)
}

/// The server's mark on a bot, which no person can show.
pub fn bot_tag() -> View {
    outlined(howl_ui::strings::BOT)
}

/// `word`, as LIVE, on the live color. The control around it says what
/// it does.
pub fn live_tag(word: Word) -> View {
    let l = &PHONE;
    view()
        .px(px(l.live_tag_x))
        .py(px(l.live_tag_y))
        .rounded(px(l.radius_tag))
        .bg(move || colors().live)
        .flex_none()
        .accessibility_elements_hidden(true)
        .child(
            label(word, l.tag)
                .font_weight(theme::weight(l.bold))
                .font_family(MONO)
                .text_color(move || colors().live_on),
        )
}

/// The red mark at a row's end for mic off or sound off, and mic off on a
/// red disc for an admin's mute; nothing else.
pub fn voice_mark(mark: impl Fn() -> Mark + Copy + 'static) -> impl IntoElement {
    let size = PHONE.icon_mark;
    view()
        .flex_none()
        .children(
            [
                (Mark::MicOff, "mic-off"),
                (Mark::SoundOff, "headphones-off"),
            ]
            .map(|(on, name)| {
                when(
                    move || mark() == on,
                    move || {
                        view()
                            .text_color(move || colors().danger)
                            .test_id(name)
                            .child(icon(name, size))
                    },
                )
            }),
        )
        .child(when(
            move || mark() == Mark::Silenced,
            move || {
                view()
                    .w(px(size))
                    .h(px(size))
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(move || colors().danger)
                    .text_color(move || colors().danger_on)
                    .test_id("silenced")
                    .child(icon("mic-off", PHONE.icon_tiny))
            },
        ))
}

/// Extends a control `height` tall to the touch target, above and below,
/// without changing how it looks.
pub fn reach(height: f32) -> EdgeInsets {
    let extra = Points(((PHONE.touch - height) / 2.0).max(0.0));
    EdgeInsets {
        top: extra,
        right: Points(0.0),
        bottom: extra,
        left: Points(0.0),
    }
}

/// A button `size` square, its content centered: it looks `size` and
/// takes touches across the touch target on every side.
pub fn square(size: f32) -> View {
    view()
        .w(px(size))
        .h(px(size))
        .flex_none()
        .items_center()
        .justify_center()
        .hit_slop(around(size))
}

/// What a control `size` square adds on every side to reach the touch
/// target.
pub fn around(size: f32) -> EdgeInsets {
    let extra = reach(size).top;
    EdgeInsets {
        top: extra,
        right: extra,
        bottom: extra,
        left: extra,
    }
}

/// The system header in the chosen theme: UIKit's own background follows
/// only light and dark, so warm paper and the dark surface would differ.
pub fn header(s: StyleRefinement) -> StyleRefinement {
    s.bg(colors().surface_window)
        .text_color(colors().text_primary)
        .tint_color(colors().text_primary)
}
