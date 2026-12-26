//! The design system's small parts: text styles, icons, avatars, names,
//! and voice marks.

use howl_ui::core::Member;
use howl_ui::images::Shown;
use howl_ui::language::Word;
use howl_ui::media::{Shows, screen_view};
use howl_ui::motion::{self, Feedback};
use howl_ui::scene::{self, Dot, Mark};
use howl_ui::strings;
use howl_ui::theme::{self, Font, box_shadow, colors, shadows};
use howl_ui::{icons, images};
use nsh_core::desktop::WindowAttributes;
use nsh_core::element::desktop::current_window;
use nsh_core::element::{ImageSrc, IntoReactive};
use nsh_core::platform::{Lifecycle, Os};
use nsh_core::prelude::*;
use nsh_core::{JsonValue, LiveRegion, TouchEvent, TouchPhase};

use crate::host::host;

pub trait Typeset: Styled + Sized {
    fn font(self, f: Font) -> Self {
        self.text_size(px(f.size))
            .line_height(px(f.line))
            .font_weight(FontWeight(f.weight))
            .letter_spacing(px(f.tracking))
    }

    /// One line, cut with an ellipsis where its row is too short. NSH's
    /// items keep their size along a row (flex-shrink 0, as in React
    /// Native), so a text that only truncates runs past its row instead.
    fn one_line(self) -> Self {
        self.truncate().flex_shrink(1.0)
    }
}

impl<T: Styled> Typeset for T {}

/// How wide `words` are on one line in `f`, its digits as `tabular_nums`
/// has them.
pub fn width_of(f: Font, words: &str) -> f32 {
    let font = format!("tabular-nums {} {}px system-ui", f.weight, f.size);
    measure_text(&font, words).0 + f.tracking * words.chars().count() as f32
}

/// A window of its own no smaller than `width` × `height`, where its
/// widest page fits in either language. NSH gives only the main window
/// a least size by itself.
pub fn least_size(width: f32, height: f32) -> WindowAttributes {
    let mut attributes = WindowAttributes::default();
    attributes.min_size = Some(Some(size(px(width), px(height))));
    attributes
}

/// The window this renders in is on the screen, and the app is not in
/// the background: not minimized, not hidden with the app (⌘H), not
/// closed to the menu bar or the tray. A feed of `Live::shows` runs only
/// for a seen view. Call it while rendering.
pub fn seen() -> impl Fn() -> bool + 'static {
    let window = current_window();
    move || lifecycle() != Lifecycle::Background && window.state().is_some_and(|s| s.visible)
}

/// Windows draws Fluent: solid layers with a hairline stroke, square-ish
/// corners and flyouts with icons. Every other platform draws as macOS.
pub fn fluent() -> bool {
    os() == Os::Windows
}

/// The main window's base shows the system's Mica, as WinUI's base layer
/// does, under every pick but 暖纸: the wallpaper's tint would replace its
/// paper color.
pub fn mica() -> bool {
    host().backdrop && theme::picked() != theme::Appearance::Warm
}

/// The main window's base layer: clear over Mica, else the rail's color.
pub fn base() -> Rgba {
    if mica() {
        colors().clear
    } else {
        colors().surface_rail
    }
}

/// A ring that parts a mark from what it overlaps, as if cut out of the
/// base. Mica has no one color: its solid fallback stays close to it.
pub fn base_ring() -> Rgba {
    if mica() {
        colors().surface_mica
    } else {
        colors().surface_rail
    }
}

/// The main window card's fill, and of what inside it matches the card.
/// Over Mica it sits above the material, as WinUI's content layer does:
/// dark Mica is lighter than the card's usual fill.
pub fn card_fill() -> Rgba {
    if mica() {
        colors().surface_window_mica
    } else {
        colors().surface_window
    }
}

/// A selected row's or key's fill on the card: a step above `card_fill`.
pub fn card_selected() -> Rgba {
    if mica() {
        colors().fill_selected_mica
    } else {
        colors().fill_selected
    }
}

/// Tertiary ink on the card: over Mica the card is a step lighter, so its
/// faintest text is too, to keep 4.5:1 on its hovered and mentioned rows.
pub fn card_tertiary() -> Rgba {
    if mica() {
        colors().text_tertiary_mica
    } else {
        colors().text_tertiary
    }
}

/// A tooltip: NSH shows the element given as it is, with no bubble, so
/// every hint takes this one. A solid popover layer with its stroke and
/// shadow on every platform, as AppKit's and WinUI's tooltips are; glass
/// would leave the hint unreadable over a busy stage.
pub fn tip(hint: impl IntoReactive<SharedString>) -> AnyElement {
    tip_of(
        text(hint)
            .font(theme::FONT_META)
            .text_color(move || colors().text_primary),
    )
}

/// A tooltip of `content` on the popover layer, as `tip` draws one.
pub fn tip_of(content: impl IntoElement) -> AnyElement {
    let radius = if fluent() {
        theme::RADIUS_FLUENT_ROW
    } else {
        theme::RADIUS_ROW
    };
    view()
        .max_w(px(theme::TIP_WIDTH))
        .px(px(theme::SPACE_4))
        .py(px(theme::SPACE_2))
        .rounded(px(radius))
        .bg(move || colors().surface_popover)
        .border(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line_border)
        .style_with(move |s| s.shadow(box_shadow(shadows().shadow_e2)))
        .child(content)
        .into_element()
}

/// A status dot on the bottom right corner of an avatar or a server's
/// mark, ringed in `ring`, the color of the surface under the shape, so
/// it stands off the shape.
pub fn dot(
    color: impl Fn() -> Rgba + Copy + 'static,
    ring: impl Fn() -> Rgba + Copy + 'static,
) -> View {
    view()
        .absolute()
        .right(px(-theme::SPACE_1))
        .bottom(px(-theme::SPACE_1))
        .w(px(theme::DOT))
        .h(px(theme::DOT))
        .rounded_full()
        .border(px(theme::BORDER_STRONG))
        .border_color(ring)
        .bg(color)
        .accessibility_elements_hidden(true)
}

/// Where the picture of `shows` shows: the watched share's, or the
/// preview of this user's own share.
pub fn screen(shows: Shows) -> AnyElement {
    if host().screens {
        native(screen_view(shows)).size_full().into_element()
    } else {
        view().size_full().into_element()
    }
}

/// One of the design's icons in `color`: the system's symbol where the
/// platform has one, else the design's stroke icon.
pub fn icon(
    name: &'static str,
    size: f32,
    color: impl Fn() -> Rgba + Copy + 'static,
) -> AnyElement {
    let symbolic = host()
        .symbols
        .zip(howl_ui::icons::sf_symbol(name))
        .filter(|(s, sym)| (s.exists)(sym));
    if let Some((symbols, sym)) = symbolic {
        let argb = move || {
            let c = color();
            let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
            byte(c.a) << 24 | byte(c.r) << 16 | byte(c.g) << 8 | byte(c.b)
        };
        return native(symbols.view)
            .prop("name", JsonValue::from(sym))
            .prop(
                "size",
                JsonValue::from(f64::from(size * theme::SYMBOL_SCALE)),
            )
            .prop("color", move || JsonValue::from(argb()))
            .w(px(size))
            .h(px(size))
            .flex_none()
            // A press on a hosted AppKit view goes to that view, and an
            // image view drops it: the control around the symbol takes it.
            .pointer_events(PointerEvents::None)
            .accessibility_elements_hidden(true)
            .into_element();
    }
    let markup = howl_ui::icons::svg(name).unwrap_or_else(|| unreachable!("no icon {name}"));
    let markup = if size <= theme::ICON_SM {
        let small = format!("stroke-width=\"{}\"", theme::STROKE_SMALL);
        markup.replace("stroke-width=\"2\"", &small)
    } else {
        markup.to_owned()
    };
    svg(ImageSrc::svg_markup(&markup))
        .w(px(size))
        .h(px(size))
        .flex_none()
        .text_color(color)
        .accessibility_elements_hidden(true)
        .into_element()
}

/// No one's face: an empty disc, while the person is not known yet.
pub fn blank() -> Face {
    Face {
        image: None,
        initial: String::new(),
        color: colors().fill_key,
        dot: None,
    }
}

/// A person's avatar: their picture, else their initial on their color;
/// the dot of 暂离 or 请勿打扰.
pub fn face_of(m: &Member) -> Face {
    Face {
        dot: scene::status_dot(m),
        ..face(images::member_face(m))
    }
}

/// A face as howl-ui gives it, in this app's colors.
pub fn face(face: images::Face) -> Face {
    Face {
        image: face
            .picture
            .map(|p| p.to_string_lossy().into_owned().into()),
        initial: face.initial,
        color: colors().avatar(face.color),
        dot: None,
    }
}

/// What an avatar shows: an image once the core has one, else the
/// initial on the person's color; a person's status dot.
#[derive(Clone, PartialEq)]
pub struct Face {
    pub image: Option<ImageSrc>,
    pub initial: String,
    pub color: Rgba,
    pub dot: Option<Dot>,
}

/// The speaking ring (v0.1.2 4.22): an accent line around an avatar
/// `size` across, apart from it by a gap the surface shows through, both
/// as the size's row of the table says. It overlays the avatar, so it
/// takes no layout space; it fades in and out.
fn ring(
    size: impl Fn() -> f32 + Copy + 'static,
    on: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    view()
        .absolute()
        .style_with(move |s| {
            let (gap, width) = theme::ring(size());
            let outer = gap + width;
            s.top(px(-outer))
                .left(px(-outer))
                .right(px(-outer))
                .bottom(px(-outer))
                .border(px(width))
        })
        .rounded_full()
        .border_color(move || colors().accent)
        .opacity(move || if on() { 1.0_f32 } else { 0.0 })
        .transition_opacity()
        .duration(|| motion::duration(theme::DURATION_FAST))
        .accessibility_elements_hidden(true)
}

/// One view for every avatar, so an image drops in without moving
/// anything. While `speaking`, the speaking ring shows around it. On the
/// window's surface, which rings the status dot.
pub fn avatar(
    face: impl Fn() -> Face + Clone + 'static,
    size: f32,
    speaking: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    sized_avatar(face, move || size, speaking, || colors().surface_window)
}

/// As `avatar`, on the main window's card.
pub fn card_avatar(
    face: impl Fn() -> Face + Clone + 'static,
    size: f32,
    speaking: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    sized_avatar(face, move || size, speaking, card_fill)
}

/// As `avatar`, `size` across, on `ground`, the color under it, which
/// rings the status dot so it stands off the avatar.
pub fn sized_avatar(
    face: impl Fn() -> Face + Clone + 'static,
    size: impl Fn() -> f32 + Copy + 'static,
    speaking: impl Fn() -> bool + Copy + 'static,
    ground: impl Fn() -> Rgba + Copy + 'static,
) -> impl IntoElement {
    let (shown, color, marked) = (face.clone(), face.clone(), face.clone());
    let image = move || shown().image;
    let status = move || marked().dot;
    let disc = view()
        .w(move || px(size()))
        .h(move || px(size()))
        .flex_none()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .rounded_full()
        .bg(move || color().color)
        .accessibility_elements_hidden(true)
        .child(
            when(
                {
                    let image = image.clone();
                    move || image().is_some()
                },
                move || {
                    let image = image.clone();
                    nsh_core::prelude::image(move || image().expect("shown only with an image"))
                        .size_full()
                        .test_id("face-picture")
                },
            )
            .otherwise(move || {
                let face = face.clone();
                text(move || face().initial)
                    .text_size(move || px(theme::initial_size(size())))
                    .font_weight(theme::weight(theme::WEIGHT_STRONG))
                    .text_color(move || colors().text_on_accent)
            }),
        );
    view()
        .relative()
        .flex_none()
        .child(disc)
        .child(ring(size, speaking))
        .child(dynamic(move || {
            status().map(|d| status_dot(size, move || d.color(&colors()), ground))
        }))
}

/// The status dot on the avatar's edge at its bottom right, `dot`'s size
/// on the dock's avatar and as large against a larger one.
fn status_dot(
    size: impl Fn() -> f32 + Copy + 'static,
    color: impl Fn() -> Rgba + Copy + 'static,
    ground: impl Fn() -> Rgba + Copy + 'static,
) -> View {
    let side = move || theme::DOT.max(size() * theme::DOT / theme::DOCK_AVATAR);
    // The dot's middle sits on the circle, at 45° toward the bottom right.
    let inset =
        move || theme::half(size()) * (1.0 - std::f32::consts::FRAC_1_SQRT_2) - theme::half(side());
    dot(color, ground)
        .style_with(move |s| {
            s.right(px(inset()))
                .bottom(px(inset()))
                .w(px(side()))
                .h(px(side()))
        })
        .test_id("status-dot")
}

/// Says in `pressed` while the pointer is down on `v`, wherever it drags
/// to: a slider says nothing of a press that has not moved it.
pub fn track_press(v: View, pressed: Signal<bool>) -> View {
    v.on_touch(move |e: &TouchEvent| match e.phase {
        TouchPhase::Start => pressed.set(true),
        TouchPhase::Move => {}
        TouchPhase::End | TouchPhase::Cancel => pressed.set(false),
    })
}

/// A game's picture, `size` wide and high: a quiet box of its shape until
/// the file is here, so that what stands beside it stays. The game's name
/// beside it is what a screen reader says.
pub fn game_picture(
    shown: impl Fn() -> Option<Shown> + Copy + 'static,
    size: (f32, f32),
    radius: f32,
) -> impl IntoElement {
    let file = move || match shown() {
        Some(Shown::Picture(path)) => Some(path.to_string_lossy().into_owned()),
        _ => None,
    };
    when(
        move || shown().is_some(),
        move || {
            view()
                .w(px(size.0))
                .h(px(size.1))
                .flex_none()
                .overflow_hidden()
                .rounded(px(radius))
                .bg(move || colors().fill_pressed)
                .accessibility_elements_hidden(true)
                .test_id("game-picture")
                .child(when(
                    move || file().is_some(),
                    move || {
                        view()
                            .size_full()
                            .child(
                                image(move || file().unwrap_or_default())
                                    .size_full()
                                    .test_id("game-art"),
                            )
                            // Over the picture, so that a dark one has an
                            // edge on a dark surface, and a light one on a
                            // light one.
                            .child(
                                view()
                                    .absolute()
                                    .inset_0()
                                    .rounded(px(radius))
                                    .border(px(theme::SPACE_HAIRLINE))
                                    .border_color(move || colors().line),
                            )
                    },
                ))
        },
    )
}

/// Why an image the user chose was of no use.
pub fn bad_image(line: Word) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_3))
        .accessible(true)
        .label(line)
        .accessibility_live_region(|| LiveRegion::Polite)
        .test_id("bad-image")
        .child(icon("alert", theme::ICON_SM, move || colors().danger))
        .child(text(line).font(theme::FONT_BODY))
}

/// A name that truncates while its suffix, which tells it from another
/// person of the same name, and `（你）` always show.
pub fn name_line(
    name: impl Fn() -> String + 'static,
    suffix: impl Fn() -> Option<String> + 'static,
    you: bool,
    font: Font,
    color: impl Fn() -> Rgba + Copy + 'static,
    weight: impl Fn() -> FontWeight + Copy + 'static,
) -> impl IntoElement {
    let tail = move || scene::name_tail(suffix().as_deref(), you);
    view()
        .flex_row()
        .min_w(px(0.0))
        .flex_shrink(1.0)
        .child(
            text(name)
                .font(font)
                .style_with(move |s| s.font_weight(weight()))
                .text_color(color)
                .one_line()
                .min_w(px(0.0)),
        )
        .child(
            text(tail)
                .font(font)
                .style_with(move |s| s.font_weight(weight()))
                .text_color(color)
                .whitespace_nowrap()
                .flex_none(),
        )
}

fn chip(word: Word, on_video: impl Fn() -> bool + Copy + 'static) -> View {
    view()
        .px(px(theme::SPACE_2))
        .rounded(px(theme::RADIUS_TAG))
        .border(px(theme::SPACE_HAIRLINE))
        .border_color(move || {
            if on_video() {
                colors().media_text
            } else {
                colors().line_strong
            }
        })
        .flex_none()
        .accessibility_elements_hidden(true)
        .child(text(word).font(theme::FONT_CHIP).text_color(move || {
            if on_video() {
                colors().media_text
            } else {
                colors().text_secondary
            }
        }))
}

/// The tag after an admin's name, as the "你" tag looks.
pub fn admin_badge() -> impl IntoElement {
    chip(strings::ADMIN, || false)
}

/// The tag after a bot's name, which the server marks: the bot's name
/// alone could be anyone's.
pub fn bot_badge() -> impl IntoElement {
    chip(strings::BOT, || false)
}

/// The 新请求 tag after a permission an extension asked for since an
/// admin last approved it.
pub fn new_request_badge() -> impl IntoElement {
    chip(strings::NEW_REQUEST, || false)
}

/// The "你" tag after this user's own name in the tree.
pub fn you_tag() -> impl IntoElement {
    stage_you_tag(|| false)
}

pub fn stage_you_tag(on_video: impl Fn() -> bool + Copy + 'static) -> impl IntoElement {
    chip(strings::YOU_TAG, on_video)
}

/// The 直播 tag (v0.1.2 LiveTag): the live color, the only red that is
/// no danger.
pub fn live_tag() -> View {
    view()
        .px(px(theme::SPACE_2))
        .py(px(theme::SPACE_HAIRLINE))
        .rounded(px(theme::RADIUS_TAG))
        .bg(move || colors().live)
        .flex_none()
        .child(
            text(strings::LIVE)
                .font(theme::FONT_TAG)
                .text_color(move || colors().live_on)
                .accessibility_elements_hidden(true),
        )
}

/// The 直播 tag on a sharer's row: a button while `watchable`, else it
/// only shows; `label` tells a screen reader which.
pub fn live_badge(
    watchable: impl Fn() -> bool + Copy + 'static,
    label: impl Fn() -> String + 'static,
    watch: impl Fn() + 'static,
) -> impl IntoElement {
    live_tag()
        .role(move || {
            if watchable() {
                AccessibilityRole::Button
            } else {
                AccessibilityRole::Text
            }
        })
        .label(label)
        .focusable(watchable)
        .focus_ring()
        .style_with(move |s| if watchable() { s.cursor_pointer() } else { s })
        .active(move |s| {
            s.scale(move || {
                if watchable() {
                    motion::scale(0.93)
                } else {
                    1.0
                }
            })
        })
        .transition_transform()
        .duration(|| motion::duration(theme::DURATION_FAST))
        .test_id("live")
        .on_press(move || {
            if watchable() {
                watch();
            }
        })
}

/// The neutral unread mark at a row's end (v0.1.2 4.21 badge, without a
/// count: the core says only whether there is one).
pub fn unread_dot() -> View {
    view()
        .map(|v| motion::enter(v, 0.0, 0.65))
        .test_id("unread")
        .w(px(theme::SPACE_4))
        .h(px(theme::SPACE_4))
        .flex_none()
        .rounded_full()
        .bg(move || colors().badge_bg)
        .accessibility_elements_hidden(true)
}

/// The fixed slot at a person's row end (v0.1.2 VoiceMark): mic off or
/// sound off in red, an admin's mute as mic off on a red disc, else empty;
/// it keeps its size, so a mark never moves the name. Speech shows as the
/// avatar's ring.
pub fn mark_slot(mark: impl Fn() -> Mark + Copy + 'static) -> impl IntoElement {
    view()
        .w(px(theme::ICON_SM))
        .h(px(theme::ICON_SM))
        .flex_none()
        .items_center()
        .justify_center()
        // Made again on each mark, so mic off to sound off swaps the icon.
        .child(dynamic(move || {
            let (name, test_id) = match mark() {
                Mark::MicOff => ("mic-off", "mic-off"),
                Mark::SoundOff => ("headphones-off", "headphones-off"),
                Mark::Silenced => {
                    return Some(
                        view()
                            .test_id("silenced")
                            .size_full()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(move || colors().danger)
                            .child(icon("mic-off", theme::ICON_XS, move || colors().danger_on)),
                    );
                }
                _ => return None,
            };
            Some(
                view()
                    .test_id(test_id)
                    .child(icon(name, theme::ICON_SM, move || colors().danger)),
            )
        }))
}

/// An open ring that turns while something waits (v0.1.2 ProgressView,
/// small).
pub fn spinner(size: f32) -> impl IntoElement {
    canvas(move || icons::ring(size))
        .w(px(size))
        .h(px(size))
        .flex_none()
        .animate_spin()
        .accessibility_elements_hidden(true)
}

/// A server's or a channel's icon, filling its mark, once its file is
/// here.
pub fn icon_picture(picture: impl Fn() -> Option<String> + Copy + 'static) -> impl IntoElement {
    dynamic(move || picture().map(|path| image(path).inset_0().accessibility_elements_hidden(true)))
}
