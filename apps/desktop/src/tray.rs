//! Howl's icon in the macOS menu bar and the Windows tray, with the menu
//! howl-ui lists. Out of a call, macOS shows the design's wave as a
//! template and Windows the app's own icon, as the tray's others are. In
//! a call both show this user's voice: a plain microphone is a template,
//! drawn in the bar's text color; a colored one is a bitmap, which keeps
//! its color. macOS opens the menu at a click, as a status item does;
//! Windows shows the window, and the menu takes the secondary click.

use howl_ui::live::core;
use howl_ui::tray::{Icon, Item};
use nsh_core::element::ImageSrc;
use nsh_core::element::desktop::{MenuItem, displays, quit, set_tray, tray as icon};
use nsh_core::prelude::*;

use crate::parts::fluent;
use crate::state::{Page, State};

pub fn tray(state: State) {
    let items = computed(move || state.live.tray());
    // Speech turns the icon green and back many times a minute: it is
    // drawn again only as it changes, not as the audio or the menu does.
    let look = computed(move || state.live.tray_icon(dark()));
    let image = computed(move || image(look.get()));
    effect(move || {
        let menu = items.get().into_iter().map(move |i| item(state, i));
        let mut tray = icon().menu(menu);
        if fluent() {
            tray = tray.on_click(move |_| state.show_window());
        }
        if let Some(image) = image.get() {
            tray = tray.icon(image);
        }
        set_tray(tray);
    });
}

/// The icon's image; `None`: the app's own.
fn image(look: Option<Icon>) -> Option<ImageSrc> {
    let Some(look) = look else {
        return (!fluent()).then(|| svg("wave"));
    };
    let Some(color) = look.color else {
        return Some(svg(look.name));
    };
    // The bar's icon side in points: NSStatusBar's, and SM_CXSMICON's at
    // 96 dpi. Drawn for the densest display, the bitmap shows pixel for
    // pixel on macOS, and Windows only ever shrinks it to its DPI's size,
    // averaging the pixels it covers.
    let side = if fluent() { 16.0 } else { 18.0 };
    let scale = displays()
        .iter()
        .map(|d| d.scale_factor)
        .fold(1.0_f32, f32::max);
    let markup = howl_ui::icons::svg(look.name).unwrap_or_default();
    let raster = nsh_core::svg::rasterize(markup.as_bytes(), (side * scale).ceil() as u32).ok()?;
    let channel = |c: f32| (c * 255.0).round() as u8;
    let (r, g, b) = (channel(color.r), channel(color.g), channel(color.b));
    // The design's icons draw in one color, so the alpha holds the whole
    // shape.
    let pixels: Vec<u8> = (raster.pixels.as_chunks::<4>().0)
        .iter()
        .flat_map(|px| [r, g, b, px[3]])
        .collect();
    Some(ImageSrc::rgba(raster.width, raster.height, pixels))
}

/// A template: the bar's text color paints it.
fn svg(name: &str) -> ImageSrc {
    ImageSrc::svg_markup(howl_ui::icons::svg(name).unwrap_or_default())
}

fn item(state: State, item: Item) -> MenuItem {
    let label = item.label().to_owned();
    match item {
        Item::Separator => MenuItem::separator(),
        Item::Status(_) => MenuItem::new(label).disabled(true),
        Item::Mic(_) => MenuItem::new(label).on_select(move || {
            let mic = untracked(|| state.live.mic());
            if core(|c| c.press_mic(mic)) == Some(true) {
                state.show_window();
                state.open_settings_at(Page::Voice);
            }
        }),
        Item::Sound { off } => MenuItem::new(label).on_select(move || {
            core(|c| c.set_sound_off(!off));
        }),
        Item::Leave(server) => MenuItem::new(label).on_select(move || {
            core(|c| c.leave(server));
        }),
        Item::Open => MenuItem::new(label).on_select(move || state.show_window()),
        Item::Settings => MenuItem::new(label).on_select(move || {
            state.show_window();
            state.open_settings();
        }),
        Item::Quit => MenuItem::new(label).on_select(quit),
    }
}
