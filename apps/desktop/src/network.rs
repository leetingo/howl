//! 网络, over the dock: the call's link now, its latency and loss over
//! the last 10 分钟 or 1 小时, with the crosshair and its tip under the
//! pointer, the span's numbers, and the server's address.

use howl_ui::core::Server;
use howl_ui::icons;
use howl_ui::link_chart::{HALO_ROOM, LinkChart, chip_ink, link_chart, link_ink};
use howl_ui::scene;
use howl_ui::strings;
use howl_ui::theme::{self, Font, colors};
use howl_ui::trend::{LinkTrend, Span};
use nsh_core::prelude::*;

use crate::controls::{Segments, segmented};
use crate::look;
use crate::parts::Typeset;
use crate::state::State;

/// The chart's width: the card's inside, within its padding and its
/// hairline border, and the end dot's halo room.
const CHART_WIDTH: f32 = theme::NET_PANEL_WIDTH
    - (theme::NET_PAD + theme::SPACE_HAIRLINE + theme::SPACE_6)
    - (theme::NET_PAD + theme::SPACE_HAIRLINE + theme::SPACE_6)
    + HALO_ROOM;

/// The panel of the call's server; it shows while there is a call.
pub fn popover(state: State) -> View {
    let server = computed(move || state.live.call().map(|s| state.live.shown(s)));
    let span = signal(Span::TenMinutes);
    let trend = computed(move || {
        let (span, now) = (span.get(), state.live.now.get());
        server.with(|s| {
            let link = s
                .as_ref()
                .and_then(|s| s.room.as_ref())
                .map(|r| r.link.clone());
            LinkTrend::of(link.as_deref().unwrap_or_default(), span, now)
        })
    });
    let signal = move || server.with(|s| s.as_ref().map_or(scene::Signal::Off, scene::Signal::of));
    view()
        .p(px(theme::NET_PAD))
        .gap(px(theme::SPACE_6))
        .child(head(server))
        .child(hero(state, server, trend, signal))
        .child(dynamic(move || {
            let problem = signal().problem()?;
            Some(
                line(move || problem.get().to_owned(), theme::FONT_NOTE).test_id("network-problem"),
            )
        }))
        .child(card(state, trend, span))
        .child(stats(trend))
        .child(foot(server))
}

fn line(content: impl Fn() -> String + 'static, font: Font) -> Text {
    text(content)
        .font(font)
        .text_color(move || colors().text_secondary)
}

/// 网络, and the server's name.
fn head(server: Memo<Option<Server>>) -> impl IntoElement {
    view()
        .flex_row()
        .items_baseline()
        .justify_between()
        .gap(px(theme::SPACE_6))
        .child(
            text(strings::NETWORK)
                .font(theme::FONT_PANE_TITLE)
                .font_weight(look::title_weight())
                .role(AccessibilityRole::Header),
        )
        .child(
            line(
                move || server.with(|s| s.as_ref().map(|s| s.label.clone()).unwrap_or_default()),
                theme::FONT_NOTE,
            )
            .one_line(),
        )
}

/// The round trip now, large, how long the link has been up, and the
/// chip that grades it. Without a round trip the number is —, with no
/// unit, and the chip says why: 延迟测量中 or 正在重连.
fn hero(
    state: State,
    server: Memo<Option<Server>>,
    trend: Memo<LinkTrend>,
    signal: impl Fn() -> scene::Signal + Copy + 'static,
) -> impl IntoElement {
    let known = move || trend.with(|t| t.now_ms.is_some());
    let since = move || {
        let online = server.with(|s| s.as_ref()?.room.as_ref()?.online_ms);
        online.map_or_else(String::new, |at| {
            strings::connected_for(state.live.now.get().saturating_sub(at))
        })
    };
    let ink = move || chip_ink(signal(), &colors());
    view()
        .flex_row()
        .items_start()
        .justify_between()
        .gap(px(theme::SPACE_6))
        .child(
            view()
                .gap(px(theme::SPACE_3))
                .child(
                    view()
                        .flex_row()
                        .items_baseline()
                        .gap(px(theme::SPACE_2))
                        .test_id("network-now")
                        .child(
                            text(move || trend.with(LinkTrend::now))
                                .font(theme::FONT_NET_HERO)
                                .tabular_nums(),
                        )
                        .child(when(known, || {
                            line(|| strings::MS.to_owned(), theme::FONT_NET_UNIT)
                        })),
                )
                .child(line(since, theme::FONT_NOTE).h(px(theme::FONT_NOTE.line))),
        )
        .child(
            view()
                .mt(px(theme::SPACE_2))
                .h(px(theme::NET_CHIP))
                .pl(px(theme::SPACE_4))
                .pr(px(theme::SPACE_5))
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_3))
                .rounded_full()
                .bg(move || ink().opacity(theme::OPACITY_CHIP))
                .border(px(theme::SPACE_HAIRLINE))
                .border_color(move || ink().opacity(theme::OPACITY_CHIP_LINE))
                .test_id("network-grade")
                .child(
                    icons::signal_glyph(signal, move || colors().accent, theme::NET_GLYPH)
                        .accessibility_elements_hidden(true),
                )
                .child(text(move || signal().grade()).font(theme::FONT_BODY_STRONG)),
        )
}

/// 延迟 and the span's choice over the chart.
fn card(state: State, trend: Memo<LinkTrend>, span: Signal<Span>) -> impl IntoElement {
    view()
        .pt(px(theme::SPACE_5))
        .px(px(theme::SPACE_6))
        .pb(px(theme::SPACE_4))
        .gap(px(theme::SPACE_4))
        .rounded(px(theme::RADIUS_NET_CARD))
        .bg(move || colors().fill_control)
        .border(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(line(
                    || strings::LATENCY.get().to_owned(),
                    theme::FONT_NET_HEADING,
                ))
                .child(
                    segmented(
                        Segments::Card,
                        strings::TIME_RANGE,
                        [Span::TenMinutes, Span::Hour],
                        |s| match s {
                            Span::TenMinutes => strings::TEN_MINUTES,
                            Span::Hour => strings::ONE_HOUR,
                        },
                        move || span.get(),
                        move |s| span.set(s),
                    )
                    .test_id("span"),
                ),
        )
        .child(chart(state, trend))
}

/// The chart, and over it, where the pointer rests, the crosshair and
/// the tip: the value, its loss, and when.
fn chart(state: State, trend: Memo<LinkTrend>) -> impl IntoElement {
    let chart = computed(move || trend.with(|t| LinkChart::of(t, CHART_WIDTH, theme::NET_CHART)));
    // The point under the pointer: a new mark or span shows that slot's
    // new point.
    let hover = signal(None::<usize>);
    let tip = move || {
        let i = hover.get()?;
        let at = chart.with(|c| c.hover(i));
        Some((at, trend.with(|t| t.tip(i, state.live.now.get()))))
    };
    view()
        .relative()
        .flex_none()
        .on_mouse_move(move |e: &MouseEvent| {
            let i = chart.with(|c| c.index_at(e.position.x.0));
            if hover.get_untracked() != Some(i) {
                hover.set(Some(i));
            }
        })
        .on_mouse_leave(move |_: &MouseEvent| hover.set(None))
        .test_id("network-chart")
        .child(link_chart(
            move || chart.get(),
            move || hover.get(),
            move || colors().fill_control,
        ))
        .child(dynamic(move || {
            let (at, tip) = tip()?;
            let ink = link_ink(tip.poor, &colors());
            Some(
                view()
                    .absolute()
                    .left(px(at.tip_x))
                    .bottom(px(chart.with(|c| c.height) + theme::SPACE_4))
                    .w(px(theme::NET_TIP_WIDTH))
                    .px(px(theme::SPACE_5))
                    .py(px(theme::SPACE_3))
                    .gap(px(theme::SPACE_1))
                    .rounded(px(look::radius_row()))
                    .bg(move || colors().surface_popover)
                    .border(px(theme::SPACE_HAIRLINE))
                    .border_color(move || colors().line_border)
                    .style_with(move |s| s.shadow(theme::box_shadow(theme::shadows().shadow_e3)))
                    .pointer_events(PointerEvents::None)
                    .accessibility_elements_hidden(true)
                    .test_id("network-tip")
                    .child(keyed(ink, tip.value, theme::FONT_BODY_STRONG))
                    .child(keyed(colors().text_secondary, tip.loss, theme::FONT_NOTE))
                    .child(
                        line(move || tip.time.clone(), theme::FONT_META)
                            .pl(px(theme::SPACE_5 + theme::SPACE_3))
                            .tabular_nums(),
                    ),
            )
        }))
}

/// A tip's line after a short stroke in the ink of what it names.
fn keyed(ink: Rgba, value: String, font: Font) -> View {
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_3))
        .child(
            view()
                .w(px(theme::SPACE_5))
                .h(px(theme::NET_LINE))
                .rounded_full()
                .bg(move || ink),
        )
        .child(text(value).font(font).tabular_nums().one_line())
}

/// 平均延迟, 抖动, 丢包 and 重连, in four even columns.
fn stats(trend: Memo<LinkTrend>) -> impl IntoElement {
    let at = |i: usize| move || trend.with(|t| t.stats()[i].clone());
    view()
        .flex_row()
        .test_id("network-stats")
        .children((0..4).map(move |i| {
            let stat = at(i);
            let column = view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(theme::SPACE_2))
                .accessible(true)
                .label(move || {
                    let s = stat();
                    strings::spoken(&[s.label.get(), &(s.value + &s.unit)])
                })
                .child(line(
                    move || stat().label.get().to_owned(),
                    theme::FONT_META,
                ))
                .child(
                    view()
                        .flex_row()
                        .items_baseline()
                        .gap(px(theme::SPACE_1))
                        .child(
                            text(move || stat().value)
                                .font(theme::FONT_NET_STAT)
                                .tabular_nums(),
                        )
                        .child(line(move || stat().unit, theme::FONT_META)),
                );
            if i == 0 {
                column
            } else {
                column
                    .pl(px(theme::SPACE_5))
                    .border_l(px(theme::SPACE_HAIRLINE))
                    .border_color(move || colors().line)
            }
        }))
}

/// 服务器, and the address the link dials, in the monospaced face.
fn foot(server: Memo<Option<Server>>) -> impl IntoElement {
    view()
        .flex_row()
        .justify_between()
        .gap(px(theme::SPACE_6))
        .pt(px(theme::SPACE_5))
        .border_t(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line)
        .child(line(
            || strings::LINK_SERVER.get().to_owned(),
            theme::FONT_NOTE,
        ))
        .child(
            text(move || server.with(|s| s.as_ref().map(|s| s.addr.clone()).unwrap_or_default()))
                .font(theme::FONT_NOTE)
                .font_family(theme::MONO)
                .one_line()
                .test_id("network-address"),
        )
}
