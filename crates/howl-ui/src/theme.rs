//! The design tokens, generated from `tokens.json` by `build.rs`, and the
//! appearance the user picks. Themes differ only in color and shadow;
//! everything else is shared.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use howl_client::Color;
use nsh_core::prelude::*;

use crate::language::Word;
use crate::strings;

include!(concat!(env!("OUT_DIR"), "/tokens.rs"));

// Material's minimum touch target is 48 dp, which also meets Apple's
// 44 pt. Every phone row is at least 44 tall and, like each smaller
// control, reaches `touch` past its edges.
const _: () = assert!(
    PHONE.touch >= 48.0
        && PHONE.hit >= 44.0
        && PHONE.row >= PHONE.hit
        && PHONE.primary_button >= PHONE.hit
);

/// One layer of a CSS-style shadow, in pt.
#[derive(Clone, Copy, Debug)]
pub struct Layer {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Rgba,
    pub inset: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Font {
    pub size: f32,
    pub line: f32,
    pub weight: u16,
    pub tracking: f32,
}

/// The family of addresses: the system's monospaced design.
pub const MONO: &str = "monospace";

/// The design's three themes: 清透, 夜间 and 暖纸.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    Light,
    Dark,
    Warm,
}

impl Theme {
    pub fn palette(self) -> Palette {
        match self {
            Theme::Light => LIGHT,
            Theme::Dark => DARK,
            Theme::Warm => WARM,
        }
    }

    pub fn shadows(self) -> Shadows {
        match self {
            Theme::Light => LIGHT_SHADOWS,
            Theme::Dark => DARK_SHADOWS,
            Theme::Warm => WARM_SHADOWS,
        }
    }
}

// The design system's identity colors are avatar-1 to avatar-10.
const _: () = assert!(Color::COUNT == 10);

impl Palette {
    pub fn avatar(&self, color: Color) -> Rgba {
        [
            self.avatar_1,
            self.avatar_2,
            self.avatar_3,
            self.avatar_4,
            self.avatar_5,
            self.avatar_6,
            self.avatar_7,
            self.avatar_8,
            self.avatar_9,
            self.avatar_10,
        ][usize::from(color.index())]
    }

    /// The ground an avatar sits on when it fills no box of its own: a
    /// tint of its color over the window. The full color would hide an
    /// initial's circle and clash with a picture.
    pub fn avatar_ground(&self, color: Color) -> Rgba {
        self.surface_window.blend(self.avatar(color).alpha(0.2))
    }
}

impl Palette {
    /// Keep the channel icon distinct from the active call indicator.
    pub fn channel_icon(&self, current: bool) -> Rgba {
        if current {
            self.text_primary
        } else {
            self.text_secondary
        }
    }

    /// What the glass shows: its fill over the window's color. The system's
    /// glass under the fill adds a shade of its own, up to 18 levels of 255
    /// on macOS 26; the fill is opaque enough that a tenth of it shows.
    pub fn glass(&self) -> Rgba {
        self.surface_panel.blend(self.surface_glass)
    }
}

/// WCAG 2's contrast ratio of two opaque colors, from 1 to 21.
pub fn contrast(a: Rgba, b: Rgba) -> f32 {
    let luminance = |c: Rgba| {
        let linear = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The look the user picks; `System` follows the system's light or dark.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
    Warm,
}

impl Appearance {
    pub const ALL: [Appearance; 4] = [
        Appearance::Light,
        Appearance::Dark,
        Appearance::Warm,
        Appearance::System,
    ];

    pub fn theme(self, system_dark: bool) -> Theme {
        match self {
            Appearance::System if system_dark => Theme::Dark,
            Appearance::System | Appearance::Light => Theme::Light,
            Appearance::Dark => Theme::Dark,
            Appearance::Warm => Theme::Warm,
        }
    }

    pub fn label(self) -> Word {
        match self {
            Appearance::System => strings::FOLLOW_SYSTEM,
            Appearance::Light => strings::THEME_LIGHT,
            Appearance::Dark => strings::THEME_DARK,
            Appearance::Warm => strings::THEME_WARM,
        }
    }

    /// The word it is saved as.
    pub fn key(self) -> &'static str {
        match self {
            Appearance::System => "system",
            Appearance::Light => "light",
            Appearance::Dark => "dark",
            Appearance::Warm => "warm",
        }
    }

    pub fn from_key(key: &str) -> Option<Appearance> {
        Appearance::ALL.into_iter().find(|a| a.key() == key.trim())
    }
}

thread_local! {
    /// The user's pick and the file that keeps it, on the app's thread.
    /// Every color reads the pick, so one place holds it rather than every
    /// view taking the app's state.
    // Clippy misreads a const initializer on Android, whose TLS is emulated.
    #[allow(clippy::missing_const_for_thread_local)]
    static PICK: RefCell<Option<(Signal<Appearance>, PathBuf)>> = const { RefCell::new(None) };
}

/// Shows the pick kept beside the client's files in `dir`, else follows
/// the system. The app calls it once, before it mounts.
pub fn start_pick(dir: &Path) {
    let file = dir.join("appearance");
    let kept = std::fs::read_to_string(&file)
        .ok()
        .and_then(|k| Appearance::from_key(&k))
        .unwrap_or_default();
    chrome(kept);
    PICK.set(Some((signal(kept), file)));
}

/// The user's pick; `System` before the app starts it.
pub fn picked() -> Appearance {
    let pick = PICK.with_borrow(|p| p.as_ref().map(|(s, _)| *s));
    pick.map_or_else(Appearance::default, |s| s.get())
}

/// Shows `to` in the views and in what the system draws, and keeps it. A
/// pick that fails to save still shows; the next start shows the old one.
pub fn pick(to: Appearance) {
    let kept = PICK.with_borrow(|p| p.clone());
    if let Some((s, file)) = kept {
        s.set(to);
        let _ = std::fs::write(file, to.key());
    }
    chrome(to);
}

/// The system draws the title bars, menus and glass in light or dark only;
/// 暖纸 is light.
fn chrome(pick: Appearance) {
    set_color_scheme(match pick {
        Appearance::System => nsh_core::platform::Appearance::System,
        Appearance::Dark => nsh_core::platform::Appearance::Dark,
        Appearance::Light | Appearance::Warm => nsh_core::platform::Appearance::Light,
    });
}

pub fn colors() -> Palette {
    picked().theme(dark()).palette()
}

/// A text field. Its placeholder takes text-secondary, which keeps 4.5:1
/// on every surface: the platforms' own placeholder grays fall below it in
/// dark mode.
pub fn field() -> nsh_core::element::Input {
    nsh_core::element::input().placeholder_color(|| Hsla::from(colors().text_secondary))
}

pub fn shadows() -> Shadows {
    picked().theme(dark()).shadows()
}

/// A weight token as the views draw it: tokens hold CSS weights as
/// numbers.
pub fn weight(token: f32) -> FontWeight {
    FontWeight(token as u16)
}

/// A token's shadow as the views draw it.
pub fn box_shadow(layers: &[Layer]) -> Vec<BoxShadow> {
    (layers.iter())
        .map(|l| BoxShadow {
            offset_x: Points(l.x),
            offset_y: Points(l.y),
            blur: Points(l.blur),
            spread: Points(l.spread),
            color: l.color.to_packed(),
            inset: l.inset,
        })
        .collect()
}

/// The opacity of what shows but takes nothing now, as a room shown as
/// last seen; else full.
pub fn dimmed(dim: bool) -> f32 {
    if dim { OPACITY_DIM } else { 1.0 }
}

/// Half a length: what centers one length inside another.
pub fn half(length: f32) -> f32 {
    length / 2.0
}

/// The width of a 16:9 picture of this height.
pub fn widescreen(height: f32) -> f32 {
    height * 16.0 / 9.0
}

/// The height of a 16:9 picture of this width.
pub fn widescreen_height(width: f32) -> f32 {
    width * 9.0 / 16.0
}

/// A length with a ring of `ring` around it: on both sides.
pub fn ringed(length: f32, ring: f32) -> f32 {
    length + 2.0 * ring
}

/// The initial's size inside an avatar of `avatar` pt: the v0.1.2 table,
/// linear between its rows.
pub fn initial_size(avatar: f32) -> f32 {
    const TABLE: [(f32, f32); 9] = [
        (20.0, 10.0),
        (24.0, 11.0),
        (28.0, 12.0),
        (32.0, 13.0),
        (36.0, 14.0),
        (38.0, 15.0),
        (44.0, 17.0),
        (56.0, 22.0),
        (60.0, 24.0),
    ];
    let (first, last) = (TABLE[0], TABLE[TABLE.len() - 1]);
    if avatar <= first.0 {
        return first.1 * avatar / first.0;
    }
    if avatar >= last.0 {
        return last.1 * avatar / last.0;
    }
    let at = TABLE
        .windows(2)
        .find(|w| avatar <= w[1].0)
        .expect("inside the table");
    let (a, b) = (at[0], at[1]);
    a.1 + (b.1 - a.1) * (avatar - a.0) / (b.0 - a.0)
}

/// The speaking ring around an avatar of `avatar` pt: the gap, which
/// shows the surface under it, then the accent line's width. The v0.1.2
/// table.
pub fn ring(avatar: f32) -> (f32, f32) {
    if avatar < 24.0 {
        (1.5, 2.0)
    } else if avatar < 36.0 {
        (2.0, 2.0)
    } else if avatar < 56.0 {
        (2.0, 2.5)
    } else {
        (2.5, 2.5)
    }
}

/// The status dot at the bottom right of an avatar of `avatar` pt: its
/// width, and the ring of the surface under the avatar that parts it from
/// the face. It grows with the avatar, so a card's reads as a tree row's
/// does, and never falls under a badge's dot.
pub fn status_dot(avatar: f32) -> (f32, f32) {
    ((avatar * 0.3).round().max(8.0), ring(avatar).0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn following_the_system_picks_light_or_dark_never_warm() {
        assert_eq!(Appearance::System.theme(true), Theme::Dark);
        assert_eq!(Appearance::System.theme(false), Theme::Light);
        assert_eq!(Appearance::Warm.theme(true), Theme::Warm);
        for a in Appearance::ALL {
            assert_eq!(Appearance::from_key(a.key()), Some(a));
        }
    }

    #[test]
    fn the_scrim_dims_and_clear_draws_nothing() {
        for theme in [Theme::Light, Theme::Dark, Theme::Warm] {
            let p = theme.palette();
            assert_eq!(p.clear.a, 0.0);
            assert!(p.scrim.a > 0.0 && p.scrim.a < 1.0);
        }
    }

    #[test]
    fn action_text_reads_on_controls_and_form_surfaces() {
        for theme in [Theme::Light, Theme::Dark, Theme::Warm] {
            let p = theme.palette();
            for surface in [
                p.action_on,
                p.surface_window,
                p.surface_stage,
                p.surface_popover,
            ] {
                let ratio = contrast(p.action, surface);
                assert!(ratio >= 4.5, "{theme:?} action: {ratio:.2}:1");
            }
        }
    }

    #[test]
    fn secondary_text_reads_on_the_glass() {
        assert!((contrast(rgba(0x000000ff), rgba(0xffffffff)) - 21.0).abs() < 0.01);
        for theme in [Theme::Light, Theme::Dark, Theme::Warm] {
            let p = theme.palette();
            assert!(
                p.surface_glass.a >= 0.9,
                "{theme:?}: the system's shade shows"
            );
            let ratio = contrast(p.text_secondary, p.glass());
            assert!(ratio >= 4.5, "{theme:?} glass: {ratio:.2}:1");
        }
    }

    /// The desktop window's base shows Windows' Mica under light and dark.
    /// Mica falls back to `surface_mica` with transparency off, on battery
    /// saver and in an inactive window; text on the base reads on it.
    #[test]
    fn text_reads_on_the_mica_fallback() {
        for theme in [Theme::Light, Theme::Dark] {
            let p = theme.palette();
            for (name, ink) in [("primary", p.text_primary), ("secondary", p.text_secondary)] {
                let ratio = contrast(ink, p.surface_mica);
                assert!(ratio >= 4.5, "{theme:?} {name} on Mica: {ratio:.2}:1");
            }
        }
    }

    /// Over Mica the desktop card sits above the material in dark, as
    /// WinUI's content layer does, and a selection a step above the card;
    /// text reads on both. Light and 暖纸 keep the card's usual colors.
    #[test]
    fn the_card_over_mica_sits_above_it() {
        let lightness = |c: Rgba| contrast(c, rgba(0x000000ff));
        let above = |top: Rgba, under: Rgba| {
            lightness(top) > lightness(under) && contrast(top, under) >= 1.1
        };
        let p = Theme::Dark.palette();
        let card = p.surface_window_mica;
        assert!(above(card, p.surface_mica), "card on the Mica fallback");
        assert!(above(p.fill_selected_mica, card), "a selection on the card");
        for (name, ink) in [
            ("primary", p.text_primary),
            ("body", p.text_body),
            ("secondary", p.text_secondary),
            ("accent", p.accent_text),
            ("action", p.action),
        ] {
            let ratio = contrast(ink, card);
            assert!(ratio >= 4.5, "{name} on the card: {ratio:.2}:1");
        }
        for (name, ink) in [("primary", p.text_primary), ("accent", p.accent_text)] {
            let ratio = contrast(ink, p.fill_selected_mica);
            assert!(ratio >= 4.5, "{name} on a selection: {ratio:.2}:1");
        }
        // The card's faintest text, wherever it stands: a row as the
        // pointer is over it, a row that mentions this user, a selection.
        let tertiary = p.text_tertiary_mica;
        for (name, ground) in [
            ("card", card),
            ("hovered row", card.blend(p.fill_pressed)),
            ("mention row", card.blend(p.fill_mention_row)),
            ("selection", p.fill_selected_mica),
        ] {
            let ratio = contrast(tertiary, ground);
            assert!(ratio >= 4.5, "tertiary on the {name}: {ratio:.2}:1");
        }
        assert!(
            above(p.text_secondary, tertiary),
            "secondary stays above tertiary on the card"
        );
        for theme in [Theme::Light, Theme::Warm] {
            let p = theme.palette();
            assert_eq!(p.surface_window_mica, p.surface_window, "{theme:?}");
            assert_eq!(p.fill_selected_mica, p.fill_selected, "{theme:?}");
            assert_eq!(p.text_tertiary_mica, p.text_tertiary, "{theme:?}");
        }
    }

    /// On its ground an avatar's circle stands apart, and a name chip
    /// over the ground stays legible.
    #[test]
    fn an_avatar_stands_apart_from_its_ground() {
        for theme in [Theme::Light, Theme::Dark, Theme::Warm] {
            let p = theme.palette();
            for i in 0..Color::COUNT {
                let color = Color::new(i).unwrap();
                let ground = p.avatar_ground(color);
                let face = contrast(p.avatar(color), ground);
                assert!(face >= 2.5, "{theme:?} avatar {i}: {face:.2}:1");
                let chip = ground.blend(p.fill_on_picture);
                let text = contrast(p.text_on_accent, chip);
                assert!(text >= 4.5, "{theme:?} avatar {i} chip: {text:.2}:1");
            }
        }
    }

    #[test]
    fn what_is_dimmed_shows_but_fainter() {
        assert_eq!(dimmed(false), 1.0);
        assert!(dimmed(true) > 0.0 && dimmed(true) < dimmed(false));
    }

    #[test]
    fn this_users_channel_shows_in_ink_never_in_the_speech_accent() {
        for theme in [Theme::Light, Theme::Dark, Theme::Warm] {
            let p = theme.palette();
            assert_eq!(p.channel_icon(true), p.text_primary);
            assert_eq!(p.channel_icon(false), p.text_secondary);
            assert_ne!(p.channel_icon(true), p.accent_text);
        }
    }
}
