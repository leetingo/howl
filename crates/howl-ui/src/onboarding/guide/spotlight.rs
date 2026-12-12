use std::cell::Cell;

use nsh_core::LiveRegion;
use nsh_core::canvas::{CanvasGradient, FillRule};
use nsh_core::element::{AnimatedValue, CanvasArg, ImageSrc, Painter, canvas};
use nsh_core::geometry::Percentage;
use nsh_core::prelude::*;

use super::{Guide, Layout, Step, Target};
use crate::language::Word;
use crate::strings;
use crate::task::owned;
use crate::theme::{self, PHONE, colors, weight};

#[derive(Clone, Copy, Default, PartialEq)]
struct Frame {
    screen: Size<Points>,
    focus: Bounds<Points>,
    form_top: Option<Points>,
    side_width: Option<f32>,
}

struct Caption {
    x: f32,
    width: f32,
    compact: bool,
    position: Position,
    row_skip: bool,
}

enum Position {
    Above(f32),
    Below(f32),
    Inline(f32),
}

impl Frame {
    fn caption(self) -> Caption {
        let safe = safe_area();
        let keyboard = keyboard_height().0;
        let low = self.screen.height.0 - safe.bottom.0.max(keyboard);
        let margin = theme::SPACE_12;
        let [left, top, right, bottom] = self.edges();
        // The artwork has one free row between Skip and the keyboard button.
        let start = safe.top.0 + PHONE.touch;
        let end = low - PHONE.touch - theme::SPACE_6;
        if let Some(side) = self.side_width
            && keyboard > 0.0
            && end - start >= PHONE.touch
        {
            let width = theme::WELCOME_WIDTH.min((side - safe.left.0 - margin * 2.0).max(0.0));
            return Caption {
                x: (side + safe.left.0 - width) * 0.5,
                width,
                compact: true,
                row_skip: false,
                position: Position::Inline((start + end - PHONE.touch) * 0.5),
            };
        }

        // Keep the microphone choice clear of the editable invite above it.
        let top = self.form_top.map_or(top, |y| y.0 - theme::SPACE_3);
        let before = top - safe.top.0;
        let after = low - bottom;
        let above = before >= after || (self.form_top.is_some() && before >= PHONE.touch * 2.0);
        let room = if above { before } else { after };
        let compact = room < PHONE.touch * 4.0;
        let gap = if compact {
            theme::SPACE_6
        } else {
            theme::SPACE_16
        };
        let position = if room < PHONE.touch * 2.0 {
            let y = if above {
                top - gap - PHONE.touch
            } else {
                bottom + gap
            };
            Position::Inline(y.clamp(safe.top.0, (low - PHONE.touch).max(safe.top.0)))
        } else if above {
            Position::Above(top - gap)
        } else {
            Position::Below(bottom + gap)
        };
        let row_skip =
            matches!(position, Position::Inline(_)) && keyboard > 0.0 && self.side_width.is_none();
        let (x, width) = if row_skip {
            // Leave the end of the form clear for Paste and the keyboard button.
            let x = safe.left.0 + theme::SPACE_4;
            (
                x,
                (right - PHONE.touch * 2.0 - x).clamp(0.0, theme::WELCOME_WIDTH),
            )
        } else {
            let w = self.screen.width.0 - safe.right.0;
            let width = theme::WELCOME_WIDTH.min((w - safe.left.0 - margin * 2.0).max(0.0));
            let x = ((left + right - width) * 0.5)
                .min(w - margin - width)
                .max(safe.left.0 + margin);
            (x, width)
        };
        Caption {
            x,
            width,
            compact,
            position,
            row_skip,
        }
    }

    fn edges(self) -> [f32; 4] {
        let b = self.focus;
        let pad = theme::SPACE_3;
        [
            (b.origin.x.0 - pad).max(pad),
            b.origin.y.0 - pad,
            (b.origin.x.0 + b.size.width.0 + pad).min(self.screen.width.0 - pad),
            b.origin.y.0 + b.size.height.0 + pad,
        ]
    }

    fn tip(self, target: Target, layout: Layout) -> (f32, f32) {
        let b = self.focus;
        let w = b.size.width.0;
        let x = match target {
            Target::Invite | Target::Mute | Target::Notifications => w - theme::SPACE_16,
            Target::Join => w * 0.5 + theme::SPACE_10,
            Target::Dock if layout == Layout::Desktop => w.min(theme::SPACE_16) * 0.8,
            Target::Voice | Target::General if layout == Layout::Desktop => {
                w - theme::SPACE_16 * 3.0
            }
            Target::MeVoice | Target::Permission | Target::Look => w * 0.4,
            _ => w * 0.66,
        };
        let y = match target {
            Target::Voice if layout == Layout::Phone => 0.26,
            Target::Update => 0.75,
            Target::Look | Target::Language => 0.42,
            _ => 0.56,
        };
        (
            (b.origin.x.0 + x).min(self.screen.width.0 - theme::GUIDE_CURSOR),
            b.origin.y.0 + b.size.height.0 * y,
        )
    }
}

/// The overlay and its target share the window, even inside a navigation stack.
/// Only the guide buttons handle events. Native inputs and switches stay interactive.
pub(super) fn layer(
    guide: Guide,
    layout: Layout,
    step: impl Fn() -> Option<Step> + Copy + 'static,
    next: impl Fn(Target) + Copy + 'static,
) -> impl IntoElement {
    let step = computed(step);
    when(
        move || step.get().is_some(),
        move || {
            let frame = signal(None::<(Step, Frame)>);
            let screen = signal(Size::<Points>::default());
            effect(move || {
                let screen = screen.get();
                let Some(s) = step.get() else { return };
                let Some(at) = guide.at(s.target) else { return };
                let name = (s.target == Target::Mute)
                    .then(|| guide.at(Target::Name))
                    .flatten();
                let side_width = if guide.welcome() {
                    layout.side_width(screen)
                } else {
                    None
                };
                keyboard_height();
                safe_area();
                owned(async move {
                    let row = at.measure();
                    let form_top = if let Some(name) = name {
                        name.measure().await.map(|m| m.page.y)
                    } else {
                        None
                    };
                    if let Some(m) = row.await
                        && m.frame.size.width.0 > 0.0
                        && screen.width.0 > 0.0
                    {
                        frame.set(Some((
                            s,
                            Frame {
                                screen,
                                focus: Bounds::new(m.page, m.frame.size),
                                form_top,
                                side_width,
                            },
                        )));
                    }
                });
            });
            view()
                .absolute()
                .inset_0()
                .overflow_hidden()
                .pointer_events(PointerEvents::BoxNone)
                .test_id("guide")
                .on_layout(move |b: &Bounds<Points>| screen.set(b.size))
                .child(when(
                    move || frame.get().is_some(),
                    move || {
                        let current = move || frame.get().map(|(_, f)| f).unwrap_or_default();
                        let target =
                            move || frame.get().map(|(s, _)| s.target).unwrap_or(Target::Name);
                        let shown = animated_value(0.0);
                        let words = animated_value(1.0);
                        let last = Cell::new(target());
                        effect(move || {
                            let changed = last.replace(target()) != target();
                            if reduce_motion() {
                                words.set(1.0);
                            } else if changed {
                                // The new caption can overlap the old cutout during a long move.
                                words.set(0.0);
                                words.timing_with(
                                    1.0,
                                    Timing {
                                        delay_ms: theme::DURATION_PANEL,
                                        ..Timing::new(theme::DURATION_FAST, Easing::EaseOut)
                                    },
                                );
                            }
                        });
                        effect(move || {
                            if reduce_motion() {
                                shown.set(1.0);
                            } else {
                                shown.timing_with(
                                    1.0,
                                    Timing {
                                        delay_ms: if guide.settings() {
                                            theme::DURATION_FAST
                                        } else {
                                            theme::DURATION_LAUNCH
                                        },
                                        ..Timing::new(theme::DURATION_PANEL, Easing::EaseOut)
                                    },
                                );
                            }
                        });
                        view()
                            .absolute()
                            .inset_0()
                            .pointer_events(PointerEvents::BoxNone)
                            .bind_opacity(&shown)
                            .child(veil(current, target))
                            .child(dynamic(move || {
                                let (step, frame) = frame.get()?;
                                Some(instruction(guide, layout, frame, step, words, next))
                            }))
                            .child(cursor(guide, current, target, layout))
                    },
                ))
        },
    )
}

fn veil(
    frame: impl Fn() -> Frame + Copy + 'static,
    target: impl Fn() -> Target + Copy + 'static,
) -> impl IntoElement {
    let edges = frame().edges().map(animated_value);
    let previous = Cell::new(target());
    effect(move || {
        let target = target();
        let travel = previous.replace(target) != target && !reduce_motion();
        for (edge, value) in edges.into_iter().zip(frame().edges()) {
            if travel {
                edge.timing(value, 365.0, Easing::EaseInOut);
            } else {
                edge.set(value);
            }
        }
    });
    canvas(move || {
        let [x, y, r, b] = edges;
        let radius = theme::RADIUS_CARD;
        let corner = |x: &nsh_core::element::AnimatedNode, y: &nsh_core::element::AnimatedNode| {
            Point::<CanvasArg>::new(x.into(), y.into())
        };
        let hole = |path: Painter| {
            path.move_to(&x.add(radius), &y)
                .line_to(&r.sub(radius), &y)
                .quadratic_curve_to(corner(r.node(), y.node()), corner(r.node(), &y.add(radius)))
                .line_to(&r, &b.sub(radius))
                .quadratic_curve_to(corner(r.node(), b.node()), corner(&r.sub(radius), b.node()))
                .line_to(&x.add(radius), &b)
                .quadratic_curve_to(corner(x.node(), b.node()), corner(x.node(), &b.sub(radius)))
                .line_to(&x, &y.add(radius))
                .quadratic_curve_to(corner(x.node(), y.node()), corner(&x.add(radius), y.node()))
                .close_path()
        };
        let path = Painter::new()
            .begin_path()
            .rect(Bounds::new(Point::default(), frame().screen));
        let c = frame().caption();
        let d = if c.compact {
            PHONE.touch
        } else {
            PHONE.touch * 2.0
        };
        let center = Point::new(
            px(c.x + c.width * 0.5),
            px(match c.position {
                Position::Above(y) => y - d,
                Position::Below(y) => y + d,
                Position::Inline(y) => y + PHONE.touch * 0.5,
            }),
        );
        let shade = colors().guide_veil;
        let gradient =
            CanvasGradient::radial(center, px(c.width * 0.2), center, px(c.width * 0.82))
                .add_color_stop(Percentage(0.0), shade.alpha(0.995))
                .add_color_stop(Percentage(0.4), shade.alpha(0.95))
                .add_color_stop(Percentage(1.0), shade.alpha(0.73));
        let mask = hole(path).fill_style(gradient).fill_with(FillRule::EvenOdd);
        hole(mask.begin_path())
            .stroke_style(colors().welcome_orange.alpha(0.26))
            .line_width(theme::SPACE_4)
            .stroke()
            .stroke_style(colors().welcome_cream)
            .line_width(theme::SPACE_1)
            .stroke()
    })
    .absolute()
    .inset_0()
    .pointer_events(PointerEvents::None)
    .accessibility_elements_hidden(true)
    .test_id("guide-veil")
}

fn instruction(
    guide: Guide,
    layout: Layout,
    frame: Frame,
    step: Step,
    words: AnimatedValue,
    next: impl Fn(Target) + Copy + 'static,
) -> View {
    let phone = layout == Layout::Phone;
    let safe = safe_area();
    let h = frame.screen.height.0;
    let low = h - safe.bottom.0.max(keyboard_height().0);
    let Caption {
        x,
        width,
        compact,
        position,
        row_skip,
    } = frame.caption();
    let (index, count) = step.progress;
    let welcome = !guide.settings();
    let show_skip_top =
        frame.side_width.is_some() || frame.edges()[1] >= safe.top.0 + PHONE.touch - theme::SPACE_2;
    let skip_left = frame.side_width.is_some() || (!show_skip_top && keyboard_height().0 > 0.0);
    let inline = matches!(position, Position::Inline(_));
    let skip = move || {
        action(strings::SKIP_GUIDE, row_skip)
            .test_id("guide-skip")
            .on_press(move || guide.finish())
    };
    let caption = view()
        .absolute()
        .left(px(x))
        .w(px(width))
        .map(|v| match position {
            Position::Above(y) => v.bottom(px(h - y)),
            Position::Below(y) => v.top(px(y)),
            Position::Inline(y) => v.flex_row().justify_center().top(px(y)).h(px(PHONE.touch)),
        })
        .gap(px(theme::SPACE_4))
        .items_center()
        .text_center()
        .pointer_events(PointerEvents::BoxNone)
        .test_id("guide-caption")
        .bind_opacity(&words)
        .when(!inline, |v| {
            v.bind_translate_y(&words.interpolate(&[0.0, 1.0], &[theme::SPACE_4, 0.0]))
        })
        .when(row_skip, |v| v.child(skip()))
        .when(!compact && index > 0, |v| {
            v.child(
                view()
                    .flex_row()
                    .gap(px(theme::SPACE_2))
                    .mb(px(theme::SPACE_2))
                    .pointer_events(PointerEvents::None)
                    .accessibility_elements_hidden(true)
                    .children((1..=count).map(move |i| {
                        view()
                            .h(px(theme::SPACE_2))
                            .w(px(if index == i {
                                theme::SPACE_12
                            } else {
                                theme::SPACE_3
                            }))
                            .rounded_full()
                            .bg(move || {
                                if i <= index {
                                    colors().welcome_orange
                                } else {
                                    colors().welcome_cream.alpha(0.38)
                                }
                            })
                    })),
            )
        })
        .child(
            text(step.title)
                .when(inline, |t| t.truncate().flex_shrink(1.0))
                .text_size(px(if compact {
                    PHONE.row_title
                } else {
                    theme::FONT_TITLE1.size
                }))
                .font_weight(FontWeight(theme::FONT_TITLE1.weight))
                .text_color(move || colors().welcome_cream)
                .pointer_events(PointerEvents::None)
                .role(AccessibilityRole::Text)
                .accessibility_live_region(|| LiveRegion::Polite),
        )
        .when(!compact, |v| {
            v.child(
                text(step.detail)
                    .text_size(px(if phone {
                        PHONE.body
                    } else {
                        theme::FONT_PANE_TITLE.size
                    }))
                    .text_color(move || colors().welcome_cream.alpha(0.9))
                    .pointer_events(PointerEvents::None)
                    .role(AccessibilityRole::Text)
                    .accessibility_live_region(|| LiveRegion::Polite),
            )
        })
        .when_some(step.action, |v, word| {
            v.child(
                action(word, row_skip)
                    .mt(px(if compact { 0.0 } else { theme::SPACE_5 }))
                    .test_id("guide-next")
                    .when(
                        word == strings::GUIDE_CONTINUE,
                        guide.anchor(Target::Continue),
                    )
                    .on_press(move || next(step.target)),
            )
        });
    view()
        .absolute()
        .inset_0()
        .pointer_events(PointerEvents::BoxNone)
        .child(caption)
        .when(!row_skip, |v| {
            v.child(
                skip()
                    .absolute()
                    .when(skip_left, |v| v.left(px(safe.left.0 + theme::SPACE_8)))
                    .when(!skip_left, |v| v.right(px(safe.right.0 + theme::SPACE_8)))
                    .when(show_skip_top, |v| {
                        v.top(px(safe.top.0
                            + if welcome && !phone {
                                theme::TOOLBAR_HEIGHT + theme::SPACE_4
                            } else if !phone {
                                theme::SPACE_6
                            } else {
                                0.0
                            }))
                    })
                    .when(!show_skip_top, |v| v.bottom(px(h - low + theme::SPACE_4))),
            )
        })
}

fn action(word: Word, row_skip: bool) -> View {
    let primary = word != strings::SKIP_GUIDE;
    let padding = match (primary, row_skip) {
        (true, false) => theme::SPACE_12,
        (false, false) => theme::SPACE_8,
        (true, true) => theme::SPACE_5,
        (false, true) => theme::SPACE_4,
    };
    view()
        .flex_none()
        .min_w(px(PHONE.touch))
        .min_h(px(PHONE.touch))
        .px(px(padding))
        .rounded_full()
        .items_center()
        .justify_center()
        .bg(move || {
            if primary {
                colors().welcome_cream
            } else {
                colors().guide_veil.alpha(0.68)
            }
        })
        .active(|s| s.opacity(PHONE.pressed_opacity))
        .role(AccessibilityRole::Button)
        .label(word)
        .child(
            text(if row_skip && !primary {
                strings::SKIP
            } else {
                word
            })
            .text_size(px(PHONE.body))
            .font_weight(weight(PHONE.semibold))
            .text_color(move || {
                if primary {
                    colors().guide_veil
                } else {
                    colors().welcome_cream
                }
            })
            .accessibility_elements_hidden(true),
        )
}

fn cursor(
    guide: Guide,
    frame: impl Fn() -> Frame + Copy + 'static,
    target: impl Fn() -> Target + Copy + 'static,
    layout: Layout,
) -> View {
    let at = move || {
        if let Some((x, y)) = guide.next_tip.get() {
            let low = frame().screen.height.0 - safe_area().bottom.0.max(keyboard_height().0);
            (x, y.min(low - theme::GUIDE_CURSOR))
        } else {
            frame().tip(target(), layout)
        }
    };
    let dx = animated_value(0.0);
    let dy = animated_value(0.0);
    let visible = animated_value(0.0);
    let tap = animated_value(0.0);
    let radius = theme::SPACE_12;
    let pointer = view()
        .absolute()
        .w(px(theme::GUIDE_CURSOR))
        .h(px(theme::GUIDE_CURSOR))
        .pointer_events(PointerEvents::None)
        .accessibility_elements_hidden(true)
        .test_id("guide-cursor")
        .left(move || px(at().0))
        .top(move || px(at().1))
        .bind_opacity(&visible)
        .bind_translate_x(&dx)
        .bind_translate_y(&dy)
        .child(
            view()
                .absolute()
                .left(px(theme::SPACE_2 - radius))
                .top(px(theme::SPACE_2 - radius))
                .w(px(radius + radius))
                .h(px(radius + radius))
                .rounded_full()
                .bg(move || colors().welcome_orange.alpha(0.18))
                .border(px(theme::SPACE_1))
                .border_color(move || colors().welcome_orange)
                .bind_scale(&tap.interpolate(&[0.0, 0.51, 1.0], &[0.2, 0.2, 1.25]))
                .bind_opacity(&tap.interpolate(&[0.0, 0.46, 0.54, 1.0], &[0.0, 0.0, 0.95, 0.0])),
        )
        .child(
            svg(ImageSrc::svg_markup(include_str!(
                "../../../assets/cursor.svg"
            )))
            .w_full()
            .h_full()
            .bind_rotate(&tap.interpolate(&[0.0, 0.38, 0.56, 1.0], &[-10.0, 2.0, 0.0, 0.0]))
            .bind_scale(&tap.interpolate(
                &[0.0, 0.46, 0.55, 0.65, 0.77, 1.0],
                &[1.0, 1.0, 0.77, 1.06, 1.0, 1.0],
            )),
        );
    let last = Cell::new(None);
    effect(move || {
        let (x, y) = at();
        let spot = if guide.next_tip.get().is_some() {
            Target::Continue
        } else {
            target()
        };
        let previous = last.replace(Some(spot));
        let screen = frame().screen;
        let start = guide
            .tip
            .replace(Some((x / screen.width.0, y / screen.height.0)));
        if reduce_motion() {
            dx.set(0.0);
            dy.set(0.0);
            tap.set(1.0);
            visible.set(1.0);
        } else if previous != Some(spot) {
            let delay_ms = if start.is_none() && !guide.settings() {
                theme::DURATION_LAUNCH + theme::DURATION_FAST
            } else if previous.is_none() {
                theme::DURATION_PANEL
            } else {
                0.0
            };
            let timing = |ms, curve| Timing {
                delay_ms,
                ..Timing::new(ms, curve)
            };
            let (start_x, start_y) = start.unwrap_or((0.28, 0.32));
            dx.set(start_x * screen.width.0 - x);
            dy.set(start_y * screen.height.0 - y);
            dx.timing_with(0.0, timing(450.0, Easing::EaseOut));
            dy.timing_with(0.0, timing(530.0, Easing::EaseInOut));
            visible.timing_with(1.0, timing(theme::DURATION_FAST, Easing::EaseOut));
            tap.set(0.0);
            tap.timing_with(1.0, timing(theme::DURATION_POINT, Easing::Linear));
        }
    });
    pointer
}
