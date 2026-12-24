//! 网络: the sheet the room page's title opens. The voice link of the
//! server in view: the latency now with its grade, the trend over 10 分钟
//! or 1 小时 with the loss, the span's numbers, and where the server is.

use howl_ui::core::{Server, ServerKey};
use howl_ui::icons;
use howl_ui::link_chart::{HALO_ROOM, LinkChart, chip_ink, link_chart};
use howl_ui::scene::Signal as Link;
use howl_ui::strings;
use howl_ui::theme::{
    FONT_NET_HEADING, FONT_NET_HERO, FONT_NET_STAT, FONT_NET_UNIT, Font, ICON_ROW, NET_CHIP,
    NET_SEGMENT, NET_SEGMENT_ITEM, OPACITY_CHIP, OPACITY_CHIP_LINE, PHONE, RADIUS_NET_CARD,
    SPACE_1, SPACE_2, SPACE_3, SPACE_4, SPACE_5, SPACE_6, SPACE_7, SPACE_8, colors, weight,
};
use howl_ui::trend::{LinkTrend, Span};
use howl_ui::widgets::a11y_checked;
use nsh_core::prelude::*;

use crate::look::{MONO, label, reach};
use crate::parts::{SheetHost, Surface, page, present};
use crate::state::State;

pub fn sheet(state: State, key: ServerKey, host: SheetHost) -> impl IntoElement {
    present(
        host,
        || strings::NETWORK.get().to_owned(),
        PHONE.sheet_network,
        page(
            "network",
            strings::NETWORK,
            Surface::Form,
            panel(state, key),
        )
        .test_id("page-network"),
        None,
    )
}

/// A text in a token's size, weight and tracking.
fn styled_text(content: impl IntoReactive<SharedString>, f: Font) -> Text {
    label(content, f.size)
        .font_weight(weight(f32::from(f.weight)))
        .letter_spacing(px(f.tracking))
}

fn panel(state: State, key: ServerKey) -> impl IntoElement {
    let l = &PHONE;
    let server = computed(move || {
        let s = state.live.server().filter(|s| s.key == key)?;
        Some(state.live.shown(s))
    });
    let link = move || server.with(|s| s.as_ref().map_or(Link::Off, Link::of));
    let span = signal(Span::TenMinutes);
    let trend = computed(move || {
        let (span, now) = (span.get(), state.live.now.get());
        server.with(|s| {
            let room = s.as_ref().and_then(|s| s.room.as_ref());
            LinkTrend::of(room.map_or(&[][..], |r| &r.link), span, now)
        })
    });
    let width = signal(0.0_f32);
    scroll().flex_1().child(
        view()
            .p(px(l.net_pad))
            .gap(px(SPACE_8))
            .on_layout(move |b: &Bounds<Points>| width.set(b.size.width.0))
            .child(hero(state, server, link, trend))
            .child(dynamic(move || {
                let problem = link().problem()?;
                Some(
                    label(problem, l.caption)
                        .text_color(move || colors().text_secondary)
                        .test_id("net-problem"),
                )
            }))
            .child(card(span, trend, width))
            .child(stats(trend))
            .child(footer(server)),
    )
}

/// The latency now and its grade, and how long the link has been up:
/// one thing to a screen reader.
fn hero(
    state: State,
    server: Memo<Option<Server>>,
    link: impl Fn() -> Link + Copy + 'static,
    trend: Memo<LinkTrend>,
) -> impl IntoElement {
    let l = &PHONE;
    let measured = move || trend.with(|t| t.now_ms.is_some());
    let up_for = move || {
        let since = server.with(|s| s.as_ref()?.room.as_ref()?.online_ms)?;
        Some(strings::connected_for(
            state.live.now.get().saturating_sub(since),
        ))
    };
    let spoken = move || {
        let (said, grade) = (link().label(), link().grade());
        let mut parts = vec![said.clone()];
        parts.extend((grade != said).then_some(grade));
        parts.extend(up_for());
        strings::spoken(&parts.iter().map(String::as_str).collect::<Vec<_>>())
    };
    // The number's lines sit as tight as the design's, at the phone's size.
    let hero_line = FONT_NET_HERO.line / FONT_NET_HERO.size * l.net_hero;
    view()
        .flex_row()
        .items_start()
        .justify_between()
        .gap(px(SPACE_6))
        .role(AccessibilityRole::Text)
        .label(spoken)
        .test_id("net-now")
        .child(
            view()
                .flex_shrink(1.0)
                .gap(px(SPACE_3))
                .accessibility_elements_hidden(true)
                .child(
                    view()
                        .flex_row()
                        .items_baseline()
                        .gap(px(SPACE_2))
                        .child(
                            label(move || trend.with(LinkTrend::now), l.net_hero)
                                .font_weight(weight(f32::from(FONT_NET_HERO.weight)))
                                .letter_spacing(px(FONT_NET_HERO.tracking))
                                .line_height(px(hero_line))
                                .tabular_nums()
                                .text_color(move || colors().text_primary),
                        )
                        .child(when(measured, || {
                            styled_text(strings::MS, FONT_NET_UNIT)
                                .text_color(move || colors().text_secondary)
                        })),
                )
                .child(when(
                    move || up_for().is_some(),
                    move || {
                        label(move || up_for().unwrap_or_default(), l.caption)
                            .tabular_nums()
                            .text_color(move || colors().text_secondary)
                    },
                )),
        )
        .child(chip(link))
}

/// The link's grade with the glyph, in the link's ink.
fn chip(link: impl Fn() -> Link + Copy + 'static) -> impl IntoElement {
    let l = &PHONE;
    let ink = move || chip_ink(link(), &colors());
    view()
        .flex_row()
        .flex_none()
        .items_center()
        .mt(px(SPACE_2))
        .h(px(NET_CHIP))
        .pl(px(SPACE_4))
        .pr(px(SPACE_5))
        .gap(px(SPACE_3))
        .rounded_full()
        .bg(move || ink().opacity(OPACITY_CHIP))
        .border(px(l.hairline_strong))
        .border_color(move || ink().opacity(OPACITY_CHIP_LINE))
        .accessibility_elements_hidden(true)
        .child(icons::signal_glyph(link, || colors().accent, ICON_ROW))
        .child(
            label(move || link().grade(), l.footnote)
                .font_weight(weight(l.semibold))
                .text_color(move || colors().text_primary),
        )
}

/// 延迟 with the span's choice, over the chart.
fn card(span: Signal<Span>, trend: Memo<LinkTrend>, width: Signal<f32>) -> impl IntoElement {
    let l = &PHONE;
    // The plot ends where the card's padding starts; the halo of its end
    // dot spreads into the padding.
    let halo = HALO_ROOM;
    let chart_width = move || width.get() - 2.0 * (l.net_pad + SPACE_6) + halo;
    view()
        .pt(px(SPACE_6))
        .px(px(SPACE_6))
        .pb(px(SPACE_5))
        .gap(px(SPACE_5))
        .rounded(px(RADIUS_NET_CARD))
        .bg(move || colors().fill_control)
        .border(px(l.hairline_strong))
        .border_color(move || colors().line)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    styled_text(strings::LATENCY, FONT_NET_HEADING)
                        .text_color(move || colors().text_secondary),
                )
                .child(spans(span)),
        )
        .child(when(
            move || chart_width() > halo,
            move || {
                link_chart(
                    move || trend.with(|t| LinkChart::of(t, chart_width(), l.net_chart)),
                    || None,
                    move || colors().surface_stage,
                )
                .mr(px(-halo))
                .test_id("net-chart")
            },
        ))
}

/// 10 分钟 or 1 小时: a radio group to a screen reader.
fn spans(span: Signal<Span>) -> impl IntoElement {
    view()
        .flex_row()
        .h(px(NET_SEGMENT))
        .p(px(SPACE_1))
        .rounded_full()
        .bg(move || colors().line)
        .role(AccessibilityRole::Radiogroup)
        .label(strings::TIME_RANGE)
        .child(segment(span, Span::TenMinutes))
        .child(segment(span, Span::Hour))
}

fn segment(span: Signal<Span>, this: Span) -> impl IntoElement {
    let word = match this {
        Span::TenMinutes => strings::TEN_MINUTES,
        Span::Hour => strings::ONE_HOUR,
    };
    let on = move || span.get() == this;
    view()
        .h(px(NET_SEGMENT_ITEM))
        .px(px(SPACE_5))
        .justify_center()
        .rounded_full()
        .hit_slop(reach(NET_SEGMENT_ITEM))
        .bg(move || {
            if on() {
                colors().fill_track
            } else {
                colors().clear
            }
        })
        .role(AccessibilityRole::Radio)
        .label(word)
        .accessibility_state(move || a11y_checked(on()))
        .on_press(move || {
            if !untracked(on) {
                haptic(Haptic::Selection);
            }
            span.set(this);
        })
        .child(
            styled_text(word, FONT_NET_HEADING)
                .text_color(move || {
                    if on() {
                        colors().text_primary
                    } else {
                        colors().text_secondary
                    }
                })
                .accessibility_elements_hidden(true),
        )
}

/// 平均延迟, 抖动, 丢包 and 重连, in four columns with a rule between.
fn stats(trend: Memo<LinkTrend>) -> impl IntoElement {
    let l = &PHONE;
    view()
        .flex_row()
        .test_id("net-stats")
        .children((0..4).map(move |i| {
            let stat = move || trend.with(|t| t.stats()[i].clone());
            view()
                .flex_1()
                .gap(px(SPACE_2))
                .when(i > 0, |v| {
                    v.relative().pl(px(SPACE_7)).child(rule().h_full())
                })
                .role(AccessibilityRole::Text)
                .label(move || {
                    let s = stat();
                    strings::spoken(&[s.label.get(), &format!("{} {}", s.value, s.unit)])
                })
                .child(
                    label(move || stat().label.get(), l.meta)
                        .truncate()
                        .text_color(move || colors().text_secondary)
                        .accessibility_elements_hidden(true),
                )
                .child(
                    view()
                        .flex_row()
                        .items_baseline()
                        .gap(px(SPACE_1))
                        .accessibility_elements_hidden(true)
                        .child(
                            styled_text(move || stat().value, FONT_NET_STAT)
                                .line_height(px(FONT_NET_STAT.line))
                                .tabular_nums()
                                .text_color(move || colors().text_primary),
                        )
                        .child(
                            label(move || stat().unit, l.meta)
                                .text_color(move || colors().text_secondary),
                        ),
                )
        }))
}

/// A line one hairline thick at the top left of its parent; the caller
/// sets its length. On iOS a one-sided border (`border_t`, `border_l`)
/// also draws along the view's bottom edge, so the rules are views.
fn rule() -> View {
    view()
        .absolute()
        .left(px(0.0))
        .top(px(0.0))
        .min_w(px(PHONE.hairline_strong))
        .min_h(px(PHONE.hairline_strong))
        .bg(move || colors().line)
        .accessibility_elements_hidden(true)
}

/// 服务器 and the address this device reaches it at.
fn footer(server: Memo<Option<Server>>) -> impl IntoElement {
    let l = &PHONE;
    let address = move || server.with(|s| s.as_ref().map(|s| s.addr.clone()).unwrap_or_default());
    view()
        .relative()
        .flex_row()
        .justify_between()
        .gap(px(SPACE_6))
        .pt(px(SPACE_6))
        .child(rule().w_full())
        .role(AccessibilityRole::Text)
        .label(move || strings::spoken(&[strings::LINK_SERVER.get(), &address()]))
        .child(
            label(strings::LINK_SERVER, l.caption)
                .text_color(move || colors().text_secondary)
                .accessibility_elements_hidden(true),
        )
        .child(
            label(address, l.caption)
                .font_family(MONO)
                .truncate()
                .flex_shrink(1.0)
                .text_color(move || colors().text_primary)
                .accessibility_elements_hidden(true),
        )
}
