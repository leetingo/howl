//! 统计信息 over a large picture: a dark plate at its top left with a row
//! per number and the minute's frame rate and bitrate as sparklines. The
//! plate keeps light text on any picture, in every theme.

use howl_ui::feeds::Feed;
use howl_ui::motion;
use howl_ui::stats::{self, Overlay};
use howl_ui::strings;
use howl_ui::theme::{PHONE, SPARKLINE_HEIGHT, SPARKLINE_WIDTH, colors, weight};
use nsh_core::prelude::*;

use crate::look::label;
use crate::state::{State, seen};

/// The plate of `overlay`, placed at the top left of the picture it is
/// in, clear of what `insets` takes from the picture. The stats come while
/// a plate shows and is seen.
pub fn plate(
    state: State,
    insets: impl Fn() -> EdgeInsets + Copy + 'static,
    overlay: impl Fn() -> Overlay + Copy + 'static,
) -> impl IntoElement {
    motion::readout(
        move || state.stats.get(),
        move || numbers(state, insets, overlay),
    )
}

fn numbers(
    state: State,
    insets: impl Fn() -> EdgeInsets + Copy + 'static,
    overlay: impl Fn() -> Overlay + Copy + 'static,
) -> View {
    state
        .live
        .shows(Feed::Stats, move || state.stats.get() && seen());
    let l = &PHONE;
    let spoken = move || {
        let o = overlay();
        let lines = (o.lines.iter()).map(|n| strings::spoken(&[&n.name, &n.value]));
        let charts = (o.charts.iter()).map(|c| strings::spoken(&[c.name.get(), &c.now]));
        let all: Vec<String> = lines.chain(charts).collect();
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        strings::spoken(&all)
    };
    view()
        .absolute()
        .top(move || px(insets().top.0 + l.tile_inset))
        .left(move || px(insets().left.0 + l.tile_inset))
        .p(px(l.stats_pad))
        .gap(px(l.stats_gap))
        .rounded(px(l.stats_radius))
        .bg(move || colors().fill_on_picture)
        .text_color(move || colors().media_text)
        .role(AccessibilityRole::Text)
        .label(spoken)
        .test_id("stats")
        .child(
            view()
                .accessibility_elements_hidden(true)
                .child(dynamic(move || {
                    let lines = overlay().lines;
                    view().children(lines.into_iter().map(|n| {
                        view()
                            .flex_row()
                            .gap(px(l.stats_gap))
                            .child(label(n.name, l.caption).opacity(l.stats_name))
                            .child(label(n.value, l.caption).tabular_nums())
                    }))
                })),
        )
        .child(
            view()
                .flex_row()
                .gap(px(l.stats_pad))
                .accessibility_elements_hidden(true)
                .children([0, 1].map(|n| chart(move || overlay().charts[n].clone()))),
        )
}

/// One chart: its name and newest value over the minute's line.
fn chart(of: impl Fn() -> stats::Chart + Copy + 'static) -> impl IntoElement {
    let l = &PHONE;
    view()
        .gap(px(l.stats_gap))
        .child(
            view()
                .flex_row()
                .gap(px(l.stats_gap))
                .child(label(move || of().name.get(), l.caption).opacity(l.stats_name))
                .child(
                    label(move || of().now, l.caption)
                        .tabular_nums()
                        .font_weight(weight(l.semibold)),
                ),
        )
        .child(
            canvas(move || {
                stats::sparkline(
                    &of().points,
                    SPARKLINE_WIDTH,
                    SPARKLINE_HEIGHT,
                    colors().media_text,
                )
            })
            .w(px(SPARKLINE_WIDTH))
            .h(px(SPARKLINE_HEIGHT)),
        )
}
