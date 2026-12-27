//! 网络: the panel's chart of a `LinkTrend`, the latency curve over its
//! span with the loss bars under it: its geometry, which the tests read,
//! and the canvas that draws it, the same on every platform.

use nsh_core::canvas::{
    CanvasGradient, CanvasTextAlign, CanvasTextBaseline, FillRule, LineCap, LineJoin, svg_path,
};
use nsh_core::prelude::*;

use crate::scene::{GOOD_LATENCY_MS, GOOD_LOSS_PERMILLE, poor_latency};
use crate::strings;
use crate::theme::{
    DURATION_HALO, FONT_NET_AXIS, FONT_NET_HEADING, Font, HALO_FROM, HALO_TO, NET_DASH,
    NET_DASH_GAP, NET_DOT, NET_HALO, NET_LINE, NET_LOSS, NET_REFERENCE, NET_TIP_WIDTH,
    OPACITY_AREA, OPACITY_CROSSHAIR, OPACITY_GAP, OPACITY_HALO, OPACITY_LOSS, OPACITY_REFERENCE,
    Palette, colors,
};
use crate::trend::{LinkTrend, Span};

/// The y-axis labels' column, left of the plot: 1000 and its gap fit.
pub const AXIS: f32 = 32.0;
/// Right of the plot, the room the end dot's halo takes at its widest:
/// a chart is this much wider than the card's inside, as the halo runs
/// into the card's padding.
pub const HALO_ROOM: f32 = NET_HALO * HALO_TO;
/// Above the latency curve's top.
const TOP: f32 = 8.0;
/// From the latency curve's bottom to the loss bars' top, where 丢包 sits.
const LOSS_GAP: f32 = 30.0;
/// Under the loss bars, the x labels' row.
const AXIS_ROW: f32 = 18.0;
/// Between an axis label and what it names.
const LABEL_GAP: f32 = 6.0;
/// The middle line of the row under the curve's bottom: 丢包 and each
/// 重连.
const HEADING: f32 = 16.0;
/// Between two loss bars, and the least a bar is wide or tall.
const BAR_GAP: f32 = 2.0;
const BAR_MIN: f32 = 1.5;

/// The chart of one `LinkTrend`, `width` wide, its latency curve `plot`
/// tall. Lengths are points from the chart's top left.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkChart {
    pub width: f32,
    pub height: f32,
    /// The plot's sides. Right of it stays room for the end dot's halo,
    /// so the canvas draws nothing outside itself.
    pub left: f32,
    pub right: f32,
    top: f32,
    bottom: f32,
    loss_bottom: f32,
    /// Each point's place on the curve while the link was up.
    places: Vec<Option<(f32, f32)>>,
    /// The latency grid, every `LinkTrend::grid_ms`, and the loss bars'
    /// baseline.
    pub grid: Vec<f32>,
    /// The dashed lines where latency and loss turn poor.
    pub poor_y: f32,
    pub loss_poor_y: f32,
    /// The curve, one piece per run of points the link was up.
    pub curves: Vec<Curve>,
    /// Where the link was down, from x to x: at least a point wide, so a
    /// drop of a second shows.
    pub gaps: Vec<(f32, f32)>,
    pub bars: Vec<Bar>,
    /// The newest point, while the link is up.
    pub end: Option<Dot>,
    pub labels: Vec<Label>,
    /// What a screen reader says for the chart.
    pub summary: String,
}

/// A monotone cubic through its points: no bump past a point's value.
#[derive(Clone, Debug, PartialEq)]
pub struct Curve {
    pub start: (f32, f32),
    /// Each segment's two control points and its end.
    pub segments: Vec<[(f32, f32); 3]>,
}

/// A loss bar, rounded at its top, from `top` down to the baseline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    pub x: f32,
    pub width: f32,
    pub top: f32,
    pub poor: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dot {
    pub x: f32,
    pub y: f32,
    pub poor: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub text: String,
    /// Where the text's `align` side is, and its middle line.
    pub x: f32,
    pub y: f32,
    pub align: Align,
    pub kind: LabelKind,
}

impl Label {
    fn font(&self) -> Font {
        match self.kind {
            LabelKind::Axis | LabelKind::Threshold => FONT_NET_AXIS,
            LabelKind::Heading => FONT_NET_HEADING,
        }
    }

    /// The box its text takes, a line tall.
    fn bounds(&self) -> Bounds {
        let font = self.font();
        let w = text_width(&self.text, font);
        let left = match self.align {
            Align::Start => self.x,
            Align::Middle => self.x - w / 2.0,
            Align::End => self.x - w,
        };
        let half = font.line / 2.0;
        Bounds([left, self.y - half, left + w, self.y + half])
    }
}

/// A box: its left, top, right and bottom.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Bounds([f32; 4]);

impl Bounds {
    fn meets(&self, other: &Bounds) -> bool {
        let ([l, t, r, b], [ol, ot, or, ob]) = (self.0, other.0);
        l < or && ol < r && t < ob && ot < b
    }
}

/// About how wide `text` draws in `font`: a CJK character takes the
/// font's size, any other 0.62 of it. The tests build the chart without
/// the runtime that nsh's `measure_text` needs. It is an estimate, not a
/// bound: %, m, w and most capitals draw wider.
fn text_width(text: &str, font: Font) -> f32 {
    (text.chars())
        .map(|c| if c > '\u{2E80}' { 1.0 } else { 0.62 })
        .sum::<f32>()
        * font.size
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    Middle,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelKind {
    /// Scales, times and gaps: small, in tertiary text.
    Axis,
    /// The poor lines' values: small, in secondary text.
    Threshold,
    /// 丢包, as the card's 延迟 above it.
    Heading,
}

/// The crosshair at a point: its x, the dot where the link was up, and
/// the left edge of a tip `NET_TIP_WIDTH` wide that stays in the chart.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hover {
    pub index: usize,
    pub x: f32,
    pub dot: Option<Dot>,
    pub tip_x: f32,
}

impl LinkChart {
    pub fn of(trend: &LinkTrend, width: f32, plot: f32) -> LinkChart {
        let (left, right, top, bottom) = (AXIS, width - HALO_ROOM, TOP, plot);
        let loss_top = plot + LOSS_GAP;
        let loss_bottom = loss_top + NET_LOSS;
        let n = trend.points.len().max(1);
        // Each point owns an even slot: its dot, its bar and the pointer
        // over it share the slot's middle.
        let slot = (right - left) / n as f32;
        let x = |i: usize| left + (i as f32 + 0.5) * slot;
        let ceiling = trend.ceiling_ms;
        let y = |ms: u32| top + (1.0 - ms.min(ceiling) as f32 / ceiling as f32) * (bottom - top);
        let loss_ceiling = trend.loss_ceiling_permille as f32;
        let loss_y = |p: u32| loss_bottom - p as f32 / loss_ceiling * NET_LOSS;

        let places: Vec<_> = (trend.points.iter().enumerate())
            .map(|(i, p)| p.rtt_ms().map(|ms| (x(i), y(ms))))
            .collect();
        let curves = places
            .split(Option::is_none)
            .filter(|run| !run.is_empty())
            .map(|run| monotone(&run.iter().flatten().copied().collect::<Vec<_>>()))
            .collect();
        let step = trend.span.step_ms();
        let at = |ms: u64| ms.saturating_sub(trend.start_ms) as f32 / step as f32;
        let gaps: Vec<(f32, f32)> = (trend.downs.iter())
            .map(|d| {
                let (from, to) = (at(d.start), at(d.end));
                let middle = ((from + to) / 2.0).clamp(0.5, n as f32 - 0.5);
                let (from, to) = (from.min(middle - 0.5), to.max(middle + 0.5));
                (left + from * slot, left + to * slot)
            })
            .collect();
        let bar = (slot - BAR_GAP).max(BAR_MIN);
        let bars = (trend.points.iter().enumerate())
            .filter_map(|(i, p)| {
                let loss = p.loss()?;
                let top = loss_y(loss.permille());
                (loss_bottom - top >= BAR_MIN).then_some(Bar {
                    x: x(i) - bar / 2.0,
                    width: bar,
                    top,
                    poor: loss.poor(),
                })
            })
            .collect();
        let up = trend.now_ms.is_some();
        let end = (trend.points.last().and_then(|p| p.rtt_ms()).filter(|_| up)).map(|ms| Dot {
            x: x(n - 1),
            y: y(ms),
            poor: poor_latency(ms),
        });

        // Labels sit only where data never goes: the axis column left of
        // the plot, the row between the curve and the bars, and the time
        // row under the bars. In order of rank, a label that would meet one
        // before it is left out.
        let label = |text: String, x, y, align, kind| Label {
            text,
            x,
            y,
            align,
            kind,
        };
        let axis = left - LABEL_GAP;
        let row = plot + HEADING;
        let below = loss_bottom + LABEL_GAP + FONT_NET_AXIS.line / 2.0;
        let lines = || (0..=trend.ceiling_ms).step_by(trend.grid_ms as usize);
        let [oldest, middle] = match trend.span {
            Span::TenMinutes => [10, 5].map(strings::minutes_ago),
            Span::Hour => [strings::hours_ago(1), strings::minutes_ago(30)],
        };
        let reconnect = strings::RECONNECT_GAP.get();
        let half = text_width(reconnect, FONT_NET_AXIS) / 2.0;
        // A plot too narrow for the word has no room for it at all.
        let fits = right - left >= 2.0 * half;
        let ranked = [
            label(
                GOOD_LATENCY_MS.to_string(),
                axis,
                y(GOOD_LATENCY_MS),
                Align::End,
                LabelKind::Threshold,
            ),
            label(
                strings::permille(GOOD_LOSS_PERMILLE),
                axis,
                loss_y(GOOD_LOSS_PERMILLE),
                Align::End,
                LabelKind::Threshold,
            ),
            label(
                strings::PACKET_LOSS.get().to_owned(),
                0.0,
                row,
                Align::Start,
                LabelKind::Heading,
            ),
            label(oldest, left, below, Align::Start, LabelKind::Axis),
            label(
                middle,
                (left + right) / 2.0,
                below,
                Align::Middle,
                LabelKind::Axis,
            ),
            label(
                strings::NOW.get().to_owned(),
                right,
                below,
                Align::End,
                LabelKind::Axis,
            ),
        ]
        .into_iter()
        // The latency scale names only its ends: with 150 between them,
        // a name on every grid line crowds the column.
        .chain(
            [0, ceiling].map(|ms| label(ms.to_string(), axis, y(ms), Align::End, LabelKind::Axis)),
        )
        .chain([label(
            "0".into(),
            axis,
            loss_bottom,
            Align::End,
            LabelKind::Axis,
        )])
        .chain(gaps.iter().filter(|_| fits).map(|(a, b)| {
            label(
                reconnect.to_owned(),
                ((a + b) / 2.0).clamp(left + half, right - half),
                row,
                Align::Middle,
                LabelKind::Axis,
            )
        }));
        let mut labels: Vec<Label> = Vec::new();
        for l in ranked {
            if !labels
                .iter()
                .any(|placed| placed.bounds().meets(&l.bounds()))
            {
                labels.push(l);
            }
        }

        LinkChart {
            width,
            height: loss_bottom + AXIS_ROW,
            left,
            right,
            top,
            bottom,
            loss_bottom,
            grid: lines().map(y).chain([loss_bottom]).collect(),
            poor_y: y(GOOD_LATENCY_MS),
            loss_poor_y: loss_y(GOOD_LOSS_PERMILLE),
            places,
            curves,
            gaps,
            bars,
            end,
            labels,
            summary: trend.summary(),
        }
    }

    fn slot(&self) -> f32 {
        (self.right - self.left) / self.places.len().max(1) as f32
    }

    /// The point whose slot holds `x`.
    pub fn index_at(&self, x: f32) -> usize {
        let last = self.places.len().saturating_sub(1);
        (((x - self.left) / self.slot()).max(0.0) as usize).min(last)
    }

    pub fn hover(&self, index: usize) -> Hover {
        let index = index.min(self.places.len().saturating_sub(1));
        let x = self.left + (index as f32 + 0.5) * self.slot();
        let dot = self.places.get(index).copied().flatten().map(|(x, y)| Dot {
            x,
            y,
            poor: y < self.poor_y,
        });
        let tip_x = (x - NET_TIP_WIDTH / 2.0).clamp(0.0, (self.width - NET_TIP_WIDTH).max(0.0));
        Hover {
            index,
            x,
            dot,
            tip_x,
        }
    }

    /// The crosshair's runs, top to bottom: over the curve, then over the
    /// bars. It skips the row between, which holds 丢包 and each 重连.
    fn crosshair(&self) -> [(f32, f32); 2] {
        [
            (self.top, self.bottom),
            (self.loss_bottom - NET_LOSS, self.loss_bottom),
        ]
    }

    /// The top of the area under the curve; the bottom when there is
    /// none.
    fn area_top(&self) -> f32 {
        let ys = self.places.iter().flatten().map(|(_, y)| *y);
        ys.fold(self.bottom, f32::min)
    }

    /// The chart on `surface`, the crosshair at `hover`, and the end dot's
    /// halo when it moves.
    fn painter(
        &self,
        p: &Palette,
        hover: Option<usize>,
        surface: Rgba,
        halo: Option<&Halo>,
    ) -> Painter {
        let w = self.right;
        let mut painter = Painter::new().line_width(1.0).stroke_color(p.line);
        for y in &self.grid {
            painter = painter
                .begin_path()
                .move_to(self.left, *y)
                .line_to(w, *y)
                .stroke();
        }
        painter = painter.fill_color(p.text_primary.opacity(OPACITY_GAP));
        for (a, b) in &self.gaps {
            painter = painter.fill_svg(&format!("M{a} {}H{b}V{}H{a}Z", self.top, self.loss_bottom));
        }
        // The area fades from its highest point down to the axis.
        let area_top = self.area_top();
        if area_top < self.bottom {
            let fade = CanvasGradient::linear(
                point(px(0.0), px(area_top)),
                point(px(0.0), px(self.bottom)),
            )
            .add_color_stop(Percentage(0.0), p.accent.alpha(OPACITY_AREA))
            .add_color_stop(Percentage(1.0), p.accent.alpha(0.0));
            painter = painter.fill_style(fade).begin_path();
            for c in &self.curves {
                let last = c.segments.last().map_or(c.start, |s| s[2]);
                painter = trace(painter.move_to(c.start.0, c.start.1), c)
                    .line_to(last.0, self.bottom)
                    .line_to(c.start.0, self.bottom)
                    .close_path();
            }
            painter = painter.fill();
        }
        painter = painter
            .stroke_color(p.text_secondary.opacity(OPACITY_REFERENCE))
            .line_width(NET_REFERENCE)
            .line_dash(&[px(NET_DASH), px(NET_DASH_GAP)])
            .begin_path();
        for y in [self.poor_y, self.loss_poor_y] {
            painter = painter.move_to(self.left, y).line_to(w, y);
        }
        painter = painter
            .stroke()
            .line_dash(&[])
            .line_width(NET_LINE)
            .line_cap(LineCap::Round)
            .line_join(LineJoin::Round);
        let line = |painter: Painter, ink: Rgba| {
            let mut painter = painter.stroke_color(ink).begin_path();
            for c in &self.curves {
                painter = trace(painter.move_to(c.start.0, c.start.1), c);
            }
            painter.stroke()
        };
        // Above the poor line the curve turns warning.
        let above = svg_path(&format!("M0 0H{}V{}H0Z", self.width, self.poor_y));
        painter = line(painter, p.accent)
            .save()
            .clip_path(&above, FillRule::NonZero);
        painter = line(painter, p.warning).restore();
        for bar in &self.bars {
            let ink = if bar.poor {
                p.warning
            } else {
                p.text_secondary.opacity(OPACITY_LOSS)
            };
            painter = painter
                .fill_color(ink)
                .fill_svg(&rounded_top(bar, self.loss_bottom));
        }
        if let Some(end) = self.end {
            let ink = link_ink(end.poor, p);
            if let Some(halo) = halo {
                painter = painter
                    .global_alpha(&halo.alpha)
                    .fill_color(ink)
                    .begin_path()
                    .arc(end.x, end.y, &halo.radius, Radians(0.0), Radians(TAU))
                    .fill()
                    .global_alpha(1.0);
            }
            painter = dot(painter, end, ink, surface);
        }
        if let Some(i) = hover {
            let h = self.hover(i);
            painter = painter
                .stroke_color(p.text_primary.opacity(OPACITY_CROSSHAIR))
                .line_width(1.0)
                .begin_path();
            for (from, to) in self.crosshair() {
                painter = painter.move_to(h.x, from).line_to(h.x, to);
            }
            painter = painter.stroke();
            if let Some(d) = h.dot {
                painter = dot(painter, d, link_ink(d.poor, p), surface);
            }
        }
        painter = painter.text_baseline(CanvasTextBaseline::Middle);
        for l in &self.labels {
            let ink = match l.kind {
                LabelKind::Axis => p.text_tertiary,
                LabelKind::Threshold | LabelKind::Heading => p.text_secondary,
            };
            let align = match l.align {
                Align::Start => CanvasTextAlign::Left,
                Align::Middle => CanvasTextAlign::Center,
                Align::End => CanvasTextAlign::Right,
            };
            painter = painter
                .font(&css_font(l.font()))
                .fill_color(ink)
                .text_align(align)
                .fill_text(&l.text, l.x, l.y);
        }
        painter
    }
}

const TAU: f32 = std::f32::consts::TAU;

/// The ink of the link's state: accent, or warning when poor.
pub fn link_ink(poor: bool, p: &Palette) -> Rgba {
    if poor { p.warning } else { p.accent }
}

/// The chart `chart` gives, with the crosshair at `hover`, on `surface`,
/// which rings the dots. The end dot's halo pulses unless the user asks
/// for less motion. Spoken as one image: the span's numbers.
pub fn link_chart(
    chart: impl Fn() -> LinkChart + 'static,
    hover: impl Fn() -> Option<usize> + 'static,
    surface: impl Fn() -> Rgba + 'static,
) -> CanvasView {
    let chart = computed(chart);
    let progress = animated_value(1.0);
    let halo = Halo {
        radius: progress.interpolate(&[0.0, 1.0], &[NET_HALO * HALO_FROM, HALO_ROOM]),
        alpha: progress.interpolate(&[0.0, 1.0], &[OPACITY_HALO, 0.0]),
    };
    effect(move || {
        // At its end the halo is gone.
        progress.set(1.0);
        if !reduce_motion() {
            let _ = progress.keyframes(
                [Keyframe::at(0.0, 0.0), Keyframe::at(1.0, 1.0)],
                KeyframeTiming::new(DURATION_HALO)
                    .easing(Easing::EaseOut)
                    .infinite(),
            );
        }
    });
    canvas(move || chart.with(|c| c.painter(&colors(), hover(), surface(), Some(&halo))))
        .w(move || px(chart.with(|c| c.width)))
        .h(move || px(chart.with(|c| c.height)))
        .flex_none()
        .role(AccessibilityRole::Image)
        .label(move || chart.with(|c| c.summary.clone()))
}

/// The end dot's halo: its radius and its opacity as it spreads.
struct Halo {
    radius: AnimatedNode,
    alpha: AnimatedNode,
}

fn dot(painter: Painter, d: Dot, ink: Rgba, ring: Rgba) -> Painter {
    painter
        .fill_color(ink)
        .stroke_color(ring)
        .line_width(NET_LINE)
        .begin_path()
        .arc(d.x, d.y, NET_DOT, Radians(0.0), Radians(TAU))
        .fill()
        .stroke()
}

fn trace(mut painter: Painter, c: &Curve) -> Painter {
    for [a, b, to] in &c.segments {
        let at = |(x, y): (f32, f32)| point(px(x), px(y));
        painter = painter.bezier_curve_to(at(*a), at(*b), at(*to));
    }
    painter
}

/// A bar from the baseline up, its top corners round.
fn rounded_top(bar: &Bar, base: f32) -> String {
    let r = BAR_MIN.min(bar.width / 2.0);
    let (x, y, w) = (bar.x, bar.top, bar.width);
    format!(
        "M{x} {base}V{}A{r} {r} 0 0 1 {} {y}H{}A{r} {r} 0 0 1 {} {}V{base}Z",
        y + r,
        x + r,
        x + w - r,
        x + w,
        y + r
    )
}

/// A text token as a canvas font, with figures of one width.
fn css_font(f: Font) -> String {
    format!("tabular-nums {} {}px system-ui", f.weight, f.size)
}

/// A monotone cubic through `points` (Fritsch–Carlson): the tangent at a
/// peak or a valley is flat, and tangents are scaled down where they
/// would overshoot.
fn monotone(points: &[(f32, f32)]) -> Curve {
    let n = points.len();
    let start = points[0];
    if n < 2 {
        return Curve {
            start,
            segments: Vec::new(),
        };
    }
    let slope: Vec<f32> = (points.windows(2))
        .map(|w| (w[1].1 - w[0].1) / (w[1].0 - w[0].0))
        .collect();
    let mut t = Vec::with_capacity(n);
    t.push(slope[0]);
    for i in 1..n - 1 {
        let (a, b) = (slope[i - 1], slope[i]);
        t.push(if a * b <= 0.0 { 0.0 } else { (a + b) / 2.0 });
    }
    t.push(slope[n - 2]);
    for i in 0..n - 1 {
        let m = slope[i];
        if m == 0.0 {
            t[i] = 0.0;
            t[i + 1] = 0.0;
            continue;
        }
        let (a, b) = (t[i] / m, t[i + 1] / m);
        let s = a * a + b * b;
        if s > 9.0 {
            let k = 3.0 / s.sqrt();
            t[i] = k * a * m;
            t[i + 1] = k * b * m;
        }
    }
    let segments = (0..n - 1)
        .map(|i| {
            let (p, q) = (points[i], points[i + 1]);
            let dx = (q.0 - p.0) / 3.0;
            [
                (p.0 + dx, p.1 + t[i] * dx),
                (q.0 - dx, q.1 - t[i + 1] * dx),
                q,
            ]
        })
        .collect();
    Curve { start, segments }
}

#[cfg(test)]
mod tests {
    use howl_client::LinkMark;
    use nsh_core::canvas::CanvasOp;

    use super::*;

    /// Some time by this device's clock.
    const T0: u64 = 1_765_000_000_000;

    /// A round trip `s` seconds after `T0`, with the voice due and lost.
    fn pong(s: u64, rtt_ms: u16, due: u32, lost: u32) -> LinkMark {
        LinkMark::Pong {
            at_ms: T0 + s * 1000,
            rtt_ms,
            due,
            lost,
        }
    }

    fn dropped(s: u64) -> LinkMark {
        LinkMark::Dropped {
            at_ms: T0 + s * 1000,
        }
    }

    /// A ping every 10 s from `T0`, each with the round trip and the
    /// voice lost of 1000 due, per thousand.
    fn pings(each: impl IntoIterator<Item = (u16, u32)>) -> Vec<LinkMark> {
        (each.into_iter().enumerate())
            .map(|(i, (rtt_ms, lost))| pong(i as u64 * 10, rtt_ms, 1000, lost))
            .collect()
    }

    fn rtts(each: &[u16]) -> Vec<LinkMark> {
        pings(each.iter().map(|ms| (*ms, 0)))
    }

    /// The chart of `marks` in `span`, as the newest of them came.
    fn chart_of(marks: &[LinkMark], span: Span) -> LinkChart {
        let now = marks.last().map_or(T0, |m| m.at_ms());
        LinkChart::of(&LinkTrend::of(marks, span, now), 328.0, 120.0)
    }

    fn chart(marks: &[LinkMark]) -> LinkChart {
        chart_of(marks, Span::TenMinutes)
    }

    fn texts(c: &LinkChart) -> Vec<&str> {
        c.labels.iter().map(|l| l.text.as_str()).collect()
    }

    #[test]
    fn a_gap_splits_the_line_and_makes_one_labelled_band() {
        let mut marks = rtts(&[30; 60]);
        marks.drain(40..44);
        marks.insert(40, dropped(395));
        let c = chart(&marks);
        assert_eq!(c.curves.len(), 2);
        assert_eq!(c.curves[0].segments.len(), 39, "40 points");
        assert_eq!(c.curves[1].segments.len(), 15, "16 points");
        let [(from, to)] = c.gaps[..] else {
            panic!("one band: {:?}", c.gaps)
        };
        let slot = (c.right - c.left) / 60.0;
        let near = |a: f32, b: f32| (a - b).abs() < 0.01;
        assert!(near(from, c.left + 40.0 * slot), "from the drop at 395 s");
        assert!(near(to, c.curves[1].start.0), "to the next round trip");
        assert!(c.curves[0].segments[38][2].0 < from);
        let band = (c.labels.iter())
            .filter(|l| l.text == "重连")
            .map(|l| l.x)
            .collect::<Vec<_>>();
        assert_eq!(band, [(from + to) / 2.0]);
    }

    /// A drop of 2 s still shows as a band a point wide.
    #[test]
    fn a_short_drop_is_a_band_a_point_wide() {
        let mut marks = rtts(&[30; 20]);
        marks.extend([dropped(191), pong(193, 30, 0, 0), pong(203, 30, 0, 0)]);
        let c = chart(&marks);
        let [(from, to)] = c.gaps[..] else {
            panic!("one band: {:?}", c.gaps)
        };
        let slot = (c.right - c.left) / 60.0;
        assert!((to - from - slot).abs() < 0.01, "{from}..{to}");
    }

    /// While the link is down there is no end dot, and the band reaches the
    /// right, now, in the hour as in the 10 minutes.
    #[test]
    fn a_link_down_now_has_a_band_to_the_end_and_no_end_dot() {
        let mut marks = rtts(&[28; 60]);
        marks.push(dropped(595));
        for span in [Span::TenMinutes, Span::Hour] {
            let trend = LinkTrend::of(&marks, span, T0 + 600_000);
            let c = LinkChart::of(&trend, 328.0, 120.0);
            assert_eq!(c.end, None, "{span:?}");
            assert_eq!(c.gaps.len(), 1, "{span:?}");
            assert_eq!(c.gaps[0].1, c.right, "{span:?}");
        }
        let up = chart(&marks[..60]);
        assert_eq!(up.end.map(|d| d.poor), Some(false));
        assert!(up.gaps.is_empty());
    }

    #[test]
    fn the_time_before_history_draws_nothing() {
        let c = chart(&pings([(30, 10), (40, 10)]));
        assert_eq!(c.curves.len(), 1);
        assert!(c.gaps.is_empty());
        assert_eq!(c.bars.len(), 2);
        let slot = (c.right - c.left) / 60.0;
        assert_eq!(
            c.end.map(|d| d.x),
            Some(c.right - slot / 2.0),
            "the newest in the last slot"
        );
    }

    #[test]
    fn loss_over_5_percent_is_a_poor_bar_and_none_is_no_bar() {
        let mut marks = pings([(30, 50), (30, 51), (30, 0)]);
        marks.push(pong(30, 30, 0, 0));
        // 25 of 496 is over 5 %, though it rounds to 5.0 %.
        marks.push(pong(40, 30, 496, 25));
        let c = chart(&marks);
        assert_eq!(
            c.bars.iter().map(|b| b.poor).collect::<Vec<_>>(),
            [false, true, true]
        );
        assert!(c.bars[1].top < c.bars[0].top, "taller");
        let at_threshold = c.bars[0].top;
        assert!(
            (at_threshold - c.loss_poor_y).abs() < 0.01,
            "5% reaches the dashed line"
        );
    }

    #[test]
    fn the_150_ms_line_sits_where_150_falls_on_the_scale() {
        let low = chart(&rtts(&[30]));
        let high = chart(&rtts(&[300]));
        let at = |ms: f32, ceiling: f32| TOP + (1.0 - ms / ceiling) * (120.0 - TOP);
        assert_eq!(low.poor_y, at(150.0, 200.0));
        assert_eq!(high.poor_y, at(150.0, 300.0));
        assert!(high.poor_y > low.poor_y, "a higher scale lowers the line");
        assert_eq!(high.end.map(|d| d.poor), Some(true));
        let poor = (high.labels.iter()).find(|l| l.kind == LabelKind::Threshold && l.text == "150");
        assert_eq!(poor.map(|l| l.y), Some(high.poor_y));
        let ticks = |c: &LinkChart| {
            (c.labels.iter())
                .filter(|l| l.y <= c.bottom)
                .map(|l| l.text.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ticks(&high), ["150", "0", "300"]);
        assert_eq!(ticks(&low), ["150", "0", "200"]);
    }

    /// One ping of 3 s or 10 s leaves the grid readable: at most 6 lines,
    /// each further apart than a label is tall, and the slow point at the
    /// top.
    #[test]
    fn a_slow_ping_keeps_the_grid_readable() {
        for slow in [3000, 10_000] {
            for (width, plot) in [(257.2, 96.0), (328.0, 120.0), (300.0, 130.0)] {
                let marks = rtts(&[30, slow, 30]);
                let trend = LinkTrend::of(&marks, Span::TenMinutes, T0 + 20_000);
                let c = LinkChart::of(&trend, width, plot);
                let lines = &c.grid[..c.grid.len() - 1];
                assert!(lines.len() <= 6, "{slow}: {} lines", lines.len());
                let apart = (lines.windows(2))
                    .map(|w| w[0] - w[1])
                    .fold(f32::MAX, f32::min);
                assert!(apart > FONT_NET_AXIS.line, "{slow}: {apart} apart");
                let ticks: Vec<_> = (c.labels.iter())
                    .filter(|l| l.kind == LabelKind::Axis && l.y <= c.bottom)
                    .map(|l| l.text.as_str())
                    .collect();
                assert_eq!(ticks, ["0", "1000"]);
                let top = c.places[58].map(|(_, y)| y);
                assert_eq!(top, Some(c.top), "{slow} at the top");
                assert_eq!(trend.tip(58, T0 + 20_000).value, format!("{slow} ms"));
            }
        }
    }

    /// No label meets another, the curve, a dot or a bar, whatever the
    /// data: loss far over 5 %, a curve along the 150 ms line, a slow
    /// ping, drops close together or at the edges, at every width from a
    /// narrow phone's to a wide one's, and the desktop's plot heights and
    /// the phones'.
    #[test]
    fn no_label_meets_another_or_the_data() {
        // As in the network flow: good, then slow with heavy loss, a
        // drop, and good again.
        let mut flow = pings((0..50).map(|i| (28 + i % 9, [0, 25, 80][i as usize % 3])));
        flow.extend([
            pong(500, 190, 1000, 120),
            pong(510, 240, 1000, 453),
            dropped(515),
        ]);
        flow.extend([
            pong(535, 30, 1000, 0),
            pong(545, 38, 1000, 20),
            pong(555, 31, 1000, 0),
        ]);
        let along_150 = pings((0..60u16).map(|i| (140 + (i % 3) * 10, 500 * u32::from(i % 2))));
        let slow = rtts(&[30, 3000, 30]);
        let mut drops = rtts(&[30; 60]);
        for at in [0, 25, 32, 40, 588] {
            drops.insert(
                drops.partition_point(|m| m.at_ms() < T0 + at * 1000),
                dropped(at),
            );
        }
        let cases = [
            ("flow", flow),
            ("along 150", along_150),
            ("slow", slow),
            ("drops", drops),
        ];
        for (name, marks) in cases.iter().chain([&("none", Vec::new())]) {
            for span in [Span::TenMinutes, Span::Hour] {
                let sizes = [96.0, 120.0, 130.0]
                    .into_iter()
                    .flat_map(|plot| (240..=360).map(move |w| (w as f32, plot)));
                for (width, plot) in sizes {
                    let now = marks.last().map_or(T0, |m| m.at_ms());
                    let c = LinkChart::of(&LinkTrend::of(marks, span, now), width, plot);
                    let at = format!("{name}, {span:?}, {width}");
                    for (i, l) in c.labels.iter().enumerate() {
                        let b = l.bounds();
                        for other in &c.labels[i + 1..] {
                            assert!(!b.meets(&other.bounds()), "{at}: {l:?} meets {other:?}");
                        }
                        let [left, top, right, bottom] = b.0;
                        assert!(left >= 0.0 && right <= c.width, "{at}: {l:?} out");
                        assert!(top >= 0.0 && bottom <= c.height, "{at}: {l:?} out");
                        for mark in marks_of(&c) {
                            assert!(!b.meets(&mark), "{at}: {l:?} meets {mark:?}");
                        }
                    }
                }
            }
        }
    }

    /// A chart too narrow for the 重连 label leaves it out, in either
    /// language: an English phone chart under 99 pt with a gap.
    #[test]
    fn a_chart_too_narrow_for_its_reconnect_label_leaves_it_out() {
        use crate::language::{Lang, speak_alone};
        let mut marks = rtts(&[30; 60]);
        marks.drain(40..44);
        marks.insert(40, dropped(395));
        let trend = LinkTrend::of(&marks, Span::TenMinutes, T0 + 590_000);
        for lang in [Lang::Zh, Lang::En] {
            speak_alone(lang);
            let reconnect = strings::RECONNECT_GAP.get();
            for width in (40..=140).map(|w| w as f32) {
                let c = LinkChart::of(&trend, width, 130.0);
                let band = c.labels.iter().filter(|l| l.text == reconnect);
                for l in band {
                    let [left, _, right, _] = l.bounds().0;
                    let inside = left >= c.left - 0.01 && right <= c.right + 0.01;
                    assert!(inside, "{width}: {l:?}");
                }
            }
            let wide = LinkChart::of(&trend, 328.0, 130.0);
            assert!(texts(&wide).contains(&reconnect), "{lang:?}");
        }
        speak_alone(Lang::Zh);
    }

    /// The boxes the data takes: the curve's line, the end dot with its
    /// ring, the bars, and the crosshair over any point.
    fn marks_of(c: &LinkChart) -> Vec<Bounds> {
        let around = |(x, y): (f32, f32), r: f32| Bounds([x - r, y - r, x + r, y + r]);
        let mut marks = Vec::new();
        for curve in &c.curves {
            let mut from = curve.start;
            marks.push(around(from, NET_LINE / 2.0));
            for [a, b, to] in &curve.segments {
                for k in 1..=20 {
                    let t = k as f32 / 20.0;
                    let u = 1.0 - t;
                    let at = |p: f32, q: f32, r: f32, s: f32| {
                        u * u * u * p + 3.0 * u * u * t * q + 3.0 * u * t * t * r + t * t * t * s
                    };
                    let point = (at(from.0, a.0, b.0, to.0), at(from.1, a.1, b.1, to.1));
                    marks.push(around(point, NET_LINE / 2.0));
                }
                from = *to;
            }
        }
        marks.extend(c.end.map(|d| around((d.x, d.y), NET_DOT + NET_LINE / 2.0)));
        marks.extend((c.bars.iter()).map(|b| Bounds([b.x, b.top, b.x + b.width, c.loss_bottom])));
        for x in (0..c.places.len()).map(|i| c.hover(i).x) {
            let runs = c.crosshair().into_iter();
            marks.extend(runs.map(|(from, to)| Bounds([x - 0.5, from, x + 0.5, to])));
        }
        marks
    }

    #[test]
    fn the_x_labels_follow_the_span() {
        let ten = chart(&rtts(&[30]));
        fn x(c: &LinkChart) -> Vec<&str> {
            (c.labels.iter())
                .filter(|l| l.y > c.loss_bottom)
                .map(|l| l.text.as_str())
                .collect()
        }
        assert_eq!(x(&ten), ["10 分钟前", "5 分钟前", "现在"]);
        let hour = chart_of(&rtts(&[30]), Span::Hour);
        assert_eq!(x(&hour), ["1 小时前", "30 分钟前", "现在"]);
    }

    /// The pointer over a loss bar reads that bar's point, at every x it
    /// covers, at the desktop's width and a phone's.
    #[test]
    fn hover_reads_the_point_under_the_pointer() {
        let marks = pings((0..60).map(|i| (30, 10 + i)));
        for width in [331.2, 328.0, 300.0] {
            let trend = LinkTrend::of(&marks, Span::TenMinutes, T0 + 590_000);
            let c = LinkChart::of(&trend, width, 120.0);
            assert_eq!(c.bars.len(), 60);
            for (i, bar) in c.bars.iter().enumerate() {
                for k in 0..=10 {
                    let x = bar.x + bar.width * k as f32 / 10.0;
                    assert_eq!(c.index_at(x), i, "{width}: x {x} over bar {i}");
                }
                let h = c.hover(i);
                assert!((h.x - (bar.x + bar.width / 2.0)).abs() < 0.01);
                assert_eq!(h.dot.map(|d| d.x), Some(h.x));
            }
            assert_eq!(c.index_at(0.0), 0);
            assert_eq!(c.index_at(c.width + 50.0), 59);
            assert_eq!(c.hover(0).tip_x, 0.0);
            assert_eq!(c.hover(59).tip_x, c.width - NET_TIP_WIDTH);
        }
        let mut gap = rtts(&[30; 60]);
        gap.remove(30);
        assert_eq!(
            chart(&gap).hover(30).dot,
            None,
            "no dot where no round trip"
        );
    }

    #[test]
    fn the_curve_never_bumps_past_its_points() {
        let c = chart(&rtts(&[20, 80, 90, 30]));
        let curve = &c.curves[0];
        let mut from = curve.start;
        for [a, b, to] in &curve.segments {
            let (lo, hi) = (from.1.min(to.1), from.1.max(to.1));
            for y in [a.1, b.1] {
                assert!(y >= lo - 0.01 && y <= hi + 0.01, "{y} outside {lo}..{hi}");
            }
            from = *to;
        }
        assert_eq!(from, c.end.map(|d| (d.x, d.y)).unwrap());
    }

    #[test]
    fn the_chart_is_spoken_as_its_numbers() {
        let mut marks = pings([(20, 10), (40, 6)]);
        marks.insert(1, dropped(5));
        let c = chart(&marks);
        assert_eq!(
            c.summary,
            "近期：平均延迟 30 ms，最高 40 ms，平均丢包 0.8%，重连 1 次"
        );
    }

    /// Every label is drawn as text, the area fades, and a crosshair
    /// over a gap or before the history draws without a dot.
    #[test]
    fn the_canvas_draws_every_label() {
        let p = crate::theme::Theme::Light.palette();
        let mut marks = pings([(30, 10); 30]);
        marks.drain(10..13);
        marks.insert(10, dropped(95));
        marks.push(pong(300, 260, 1000, 80));
        let down = [dropped(0)];
        for c in [chart(&marks), chart(&[]), chart(&down)] {
            for hover in [None, Some(0), Some(11), Some(59)] {
                let drawing = c.painter(&p, hover, p.surface_popover, None).finish();
                let drawn: Vec<&str> = (drawing.ops.iter())
                    .filter_map(|op| match op {
                        CanvasOp::FillText { text, .. } => Some(text.as_ref()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(drawn, texts(&c));
                let fades = (drawing.ops.iter()).any(|op| {
                    matches!(
                        op,
                        CanvasOp::FillStyle(nsh_core::canvas::Paint::Gradient(_))
                    )
                });
                assert_eq!(fades, !c.curves.is_empty());
            }
        }
    }
}
