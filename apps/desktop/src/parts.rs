//! The design system's small parts: text styles, icons, avatars, names,
//! voice marks and the signal icon.

use howl_ui::core::Member;
use howl_ui::feeds::Feed;
use howl_ui::language::Word;
use howl_ui::live::Live;
use howl_ui::media::{Shows, screen_view};
use howl_ui::motion::{self, Feedback};
use howl_ui::scene::{self, Mark, Signal};
use howl_ui::strings;
use howl_ui::theme::{self, Font, box_shadow, colors, shadows};
use howl_ui::{icons, images};
use nsh_core::element::desktop::{MenuItem, current_window, popup_menu};
use nsh_core::element::{ImageSrc, IntoReactive};
use nsh_core::platform::{Lifecycle, Os};
use nsh_core::prelude::*;
use nsh_core::{JsonValue, LiveRegion};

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

/// A tooltip: NSH shows the element given as it is, with no bubble, so
/// every hint takes this one. A solid popover layer with its stroke and
/// shadow on every platform, as AppKit's and WinUI's tooltips are; glass
/// would leave the hint unreadable over a busy stage.
pub fn tip(hint: impl IntoReactive<SharedString>) -> AnyElement {
    let radius = if fluent() {
        theme::RADIUS_FLUENT_ROW
    } else {
        theme::RADIUS_ROW
    };
    view()
        .px(px(theme::SPACE_4))
        .py(px(theme::SPACE_2))
        .rounded(px(radius))
        .bg(move || colors().surface_popover)
        .border(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line_border)
        .style_with(move |s| s.shadow(box_shadow(shadows().shadow_e2)))
        .child(
            text(hint)
                .font(theme::FONT_META)
                .text_color(move || colors().text_primary),
        )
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

/// Draws the native symbol a name gives, at a point size, in a color;
/// the platform entry sets it where the system has symbols.
pub struct Symbols {
    /// The native component that draws one, by its registered name.
    pub view: &'static str,
    pub exists: fn(&str) -> bool,
}

static SYMBOLS: std::sync::OnceLock<Symbols> = std::sync::OnceLock::new();

/// The platform entry calls it before the app runs; without it every
/// icon is the design's SVG.
pub fn use_symbols(symbols: Symbols) {
    let _ = SYMBOLS.set(symbols);
}

static LOGIN_MARK: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// The platform entry calls it before the app runs where its login item
/// needs a mark that tells a launch at login: `mark` runs each time the
/// user turned 开机时启动 on and the system wrote the item, also one that
/// waits for the user's approval.
pub fn use_login_mark(mark: fn()) {
    let _ = LOGIN_MARK.set(mark);
}

pub fn mark_login_item() {
    if let Some(mark) = LOGIN_MARK.get() {
        mark();
    }
}

static SCREENS: std::sync::OnceLock<()> = std::sync::OnceLock::new();

/// The platform entry calls it before the app runs where the device
/// shows a watched share and the preview each in a native view,
/// registered as `howl_ui::media::screen_view` names it; without it,
/// their places stay empty.
pub fn use_screens() {
    let _ = SCREENS.set(());
}

/// Where the picture of `shows` shows: the watched share's, or the
/// preview of this user's own share, which runs while one shows and is
/// seen, and turns until the core decodes it.
pub fn screen(live: Live, shows: Shows) -> AnyElement {
    let picture = match SCREENS.get() {
        Some(()) => native(screen_view(shows)).size_full().into_element(),
        None => view().size_full().into_element(),
    };
    if shows != Shows::Preview {
        return picture;
    }
    live.shows(Feed::Preview, seen());
    view()
        .size_full()
        .relative()
        .child(picture)
        .child(when(
            move || !live.previewing(),
            move || {
                view()
                    .absolute()
                    .top(px(0.0))
                    .bottom(px(0.0))
                    .left(px(0.0))
                    .right(px(0.0))
                    .items_center()
                    .justify_center()
                    .text_color(move || colors().media_text)
                    .test_id("preview-waits")
                    .child(spinner(theme::ICON_MD))
            },
        ))
        .into_element()
}

/// One of the design's icons in `color`: the system's symbol where the
/// platform has one, else the design's stroke icon.
pub fn icon(
    name: &'static str,
    size: f32,
    color: impl Fn() -> Rgba + Copy + 'static,
) -> AnyElement {
    let symbolic = SYMBOLS
        .get()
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

/// A person's avatar: their picture, else their initial on their color.
pub fn face_of(m: &Member) -> Face {
    face(images::member_face(m))
}

/// A face as howl-ui gives it, in this app's colors.
pub fn face(face: images::Face) -> Face {
    Face {
        image: face
            .picture
            .map(|p| p.to_string_lossy().into_owned().into()),
        initial: face.initial,
        color: colors().avatar(face.color),
    }
}

/// What an avatar shows: an image once the core has one, else the
/// initial on the person's color.
#[derive(Clone, PartialEq)]
pub struct Face {
    pub image: Option<ImageSrc>,
    pub initial: String,
    pub color: Rgba,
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
/// anything. While `speaking`, the speaking ring shows around it.
pub fn avatar(
    face: impl Fn() -> Face + Clone + 'static,
    size: f32,
    speaking: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    sized_avatar(face, move || size, speaking)
}

pub fn sized_avatar(
    face: impl Fn() -> Face + Clone + 'static,
    size: impl Fn() -> f32 + Copy + 'static,
    speaking: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let (shown, color) = (face.clone(), face.clone());
    let image = move || shown().image;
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
    face: impl Fn() -> Face + Clone + 'static,
    label: impl Fn() -> String + 'static,
    words: ImageWords,
    set: impl Fn() -> bool + Copy + 'static,
    choose: impl Fn() + Copy + 'static,
    remove: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    view()
        .rounded_full()
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(label)
        .tooltip(tip(words.choose))
        .on_press(move || {
            let mut items = vec![MenuItem::new(words.choose.get()).on_select(choose)];
            if untracked(set) {
                let item = MenuItem::new(words.remove.get()).destructive(true);
                items.push(item.on_select(remove));
            }
            drop(popup_menu(items));
        })
        .child(avatar(face, theme::AVATAR_SELF, || false))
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

/// The signal's bars `size` across.
pub fn signal_bars(
    signal: impl Fn() -> Signal + Copy + 'static,
    size: f32,
    spoken: bool,
) -> impl IntoElement {
    let icon = canvas(move || icons::signal(signal(), size, false))
        .w(px(size))
        .h(px(size))
        .flex_none()
        .tooltip(tip(move || signal().label()));
    if !spoken {
        return icon;
    }
    icon.role(AccessibilityRole::Image)
        .label(move || signal().label())
}

/// An open ring that turns while something waits (v0.1.2 ProgressView,
/// small).
pub fn spinner(size: f32) -> impl IntoElement {
    canvas(move || icons::signal(Signal::Connecting, size, true))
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
