//! What every big picture has over it: its dark chip, its keys, its menu
//! and 统计信息.

use howl_ui::feeds::Feed;
use howl_ui::language::Word;
use howl_ui::live::core;
use howl_ui::motion::{self, Feedback};
use howl_ui::stats::{self, Overlay};
use howl_ui::theme::{self, colors};
use howl_ui::{share, strings};
use nsh_core::keymap::When;
use nsh_core::prelude::*;

use crate::look;
use crate::parts::{Typeset, icon, seen};
use crate::popup::MenuItem;
use crate::state::State;

/// A dark capsule over the picture, which keeps what it holds legible on
/// any picture.
pub fn chip(content: impl IntoElement) -> View {
    view()
        .h(px(theme::SMALL_KEY + theme::SPACE_2))
        .px(px(theme::SPACE_4))
        .flex_row()
        .items_center()
        .rounded_full()
        .bg(move || colors().fill_on_picture)
        .child(content)
}

/// A key `side` wide in the picture's ink, with no fill of its own.
pub fn picture_key(
    name: impl Fn() -> &'static str + 'static,
    label: impl Fn() -> Word + 'static,
    side: f32,
) -> View {
    picture_button(label, side).child(motion::symbol(name, picture_icon))
}

pub fn picture_icon(glyph: &'static str) -> impl IntoElement {
    icon(glyph, theme::ICON_TOOL, || colors().media_text)
}

pub fn picture_button(label: impl Fn() -> Word + 'static, side: f32) -> View {
    view()
        .relative()
        .w(px(side))
        .h(px(side))
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(look::radius_row()))
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(move || label().get())
}

/// The menu of a big picture: 观看画质 over a watched share of more than
/// one layer, and 统计信息.
pub fn picture_menu(state: State, watch: bool) -> Vec<MenuItem> {
    let mut items = Vec::new();
    let watched = untracked(|| state.live.servers.with(|all| share::watch_away(all, None)));
    if let Some((server, w)) = watched.filter(|_| watch) {
        let layers = share::layer_menu(&w.layers);
        if !layers.is_empty() {
            let choices = layers.into_iter().map(|c| {
                MenuItem::new(c.label)
                    .checked(c.checked)
                    .on_select(move || {
                        core(|k| k.watch_layer(server, c.layer));
                    })
            });
            items.push(MenuItem::submenu(strings::WATCH_QUALITY.get(), choices));
        }
    }
    items.push(
        MenuItem::new(strings::STATS.get())
            .checked(state.stats.get_untracked())
            .shortcut(STATS_KEY)
            .on_select(move || state.stats.update(|on| *on = !*on)),
    );
    items
}

/// 统计信息's shortcut, wherever a big picture shows.
const STATS_KEY: &str = "mod+shift+i";

/// 统计信息's key, in the window that calls it: the main window and the
/// share's own.
pub fn stats_key(state: State) {
    let keys = KeyOptions {
        when: When::Always,
        ..KeyOptions::default()
    };
    on_key_with(STATS_KEY, keys, move |_| {
        state.stats.update(|on| *on = !*on)
    });
}

/// 统计信息 at a picture's top left: a dark plate with light text in
/// every theme, a line per number, then the minute's charts. The stats
/// come while a plate shows and is seen.
pub fn plate(state: State, overlay: impl Fn() -> Overlay + Copy + 'static) -> View {
    let visible = seen();
    state
        .live
        .shows(Feed::Stats, move || state.stats.get() && visible());
    let lines = move || overlay().lines;
    let charts = move || overlay().charts.to_vec();
    view()
        .absolute()
        .top(px(theme::SPACE_6))
        .left(px(theme::SPACE_6))
        .p(px(theme::SPACE_5))
        .gap(px(theme::SPACE_3))
        .rounded(px(look::radius_row()))
        .bg(move || colors().fill_on_picture)
        .role(AccessibilityRole::Group)
        .label(strings::STATS)
        .test_id("stats")
        .child(each(
            lines,
            |l| l.name.clone(),
            move |l, _| {
                let spoken = move || l.with(|l| strings::spoken(&[&l.name, &l.value]));
                view()
                    .flex_row()
                    .justify_between()
                    .gap(px(theme::SPACE_6))
                    .accessible(true)
                    .label(spoken)
                    .child(stat_text(move || l.get().name))
                    .child(stat_text(move || l.get().value))
            },
        ))
        .child(each(
            charts,
            |c| c.name,
            move |c, _| {
                let spoken = move || c.with(|c| strings::spoken(&[c.name.get(), &c.now]));
                view()
                    .gap(px(theme::SPACE_1))
                    .accessible(true)
                    .label(spoken)
                    .child(
                        view()
                            .flex_row()
                            .justify_between()
                            .gap(px(theme::SPACE_6))
                            .child(stat_text(move || c.get().name.get().to_owned()))
                            .child(stat_text(move || c.get().now)),
                    )
                    .child(
                        canvas(move || {
                            c.with(|c| {
                                stats::sparkline(
                                    &c.points,
                                    theme::SPARKLINE_WIDTH,
                                    theme::SPARKLINE_HEIGHT,
                                    colors().media_text,
                                )
                            })
                        })
                        .w(px(theme::SPARKLINE_WIDTH))
                        .h(px(theme::SPARKLINE_HEIGHT))
                        .accessibility_elements_hidden(true),
                    )
            },
        ))
}

fn stat_text(value: impl Fn() -> String + 'static) -> impl IntoElement {
    text(value)
        .font(theme::FONT_META)
        .tabular_nums()
        .text_color(move || colors().media_text)
        .accessibility_elements_hidden(true)
}
