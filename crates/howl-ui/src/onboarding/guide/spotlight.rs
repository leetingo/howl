use std::cell::Cell;
use std::rc::Rc;

use nsh_core::element::{AnimatedValue, ImageSrc};
use nsh_core::geometry::Percentage;
use nsh_core::prelude::*;
use nsh_core::{
    ColorStop, Gradient, GradientKind, GradientSize, LayoutCurve, LayoutTransition, LiveRegion,
    PropertyValue, StyleKey,
};

use super::{Guide, Layout, Step, Target};
use crate::language::Word;
use crate::motion::Feedback;
use crate::strings;
use crate::task::owned;
use crate::theme::{self, PHONE, colors, weight};

/// The hole's corner radius. Its corners are `RADIUS_CARD` drawn as
/// quadratic curves with their control points at the corners; a circular
/// arc of 7/8 that radius stays within 0.15 pt of them.
const CORNER: f32 = theme::RADIUS_CARD * 0.875;

#[derive(Clone, Copy, Default, PartialEq)]
struct Frame {
    screen: Size<Points>,
    focus: Bounds<Points>,
    /// The surface's `Target::Room`.
    room: Bounds<Points>,
}

struct Caption {
    x: f32,
    width: f32,
    position: Position,
}

enum Position {
    /// The whole caption in a tall room, between its top and bottom;
    /// `true` centers it beside the focus, `false` sets it on the room's
    /// bottom.
    Room(f32, f32, bool),
    /// Its bottom edge, at the end of a short room: the buttons in the
    /// room, the text above it. Text takes no presses, so it may lie over
    /// controls.
    Above(f32),
    /// One row in a short room with no space above it for the text: its top.
    Inline(f32),
}

/// The guide's buttons sit only in the room its surface keeps free of
/// controls, so a press on any control still reaches it during the tour.
impl Frame {
    fn caption(self) -> Caption {
        let safe = safe_area();
        let low = self.screen.height.0 - safe.bottom.0.max(keyboard_height().0);
        let room = self.room;
        let x0 = room.origin.x.0.max(safe.left.0);
        let x1 = (room.origin.x.0 + room.size.width.0).min(self.screen.width.0 - safe.right.0);
        let y0 = room.origin.y.0.max(safe.top.0);
        let y1 = (room.origin.y.0 + room.size.height.0).min(low);
        let width = theme::WELCOME_WIDTH.min((x1 - x0 - theme::SPACE_12 * 2.0).max(0.0));
        let [left, top, right, bottom] = self.edges();
        // The text may rise from the room up to a focus that starts above
        // it, else up to the screen's top.
        let ceiling = if top < y0 { bottom } else { safe.top.0 };
        let whole = PHONE.touch * 4.0;
        let position = if y1 - y0 >= whole {
            Position::Room(y0, y1, x1 <= left || x0 >= right)
        } else if y1 - ceiling >= whole {
            Position::Above(y1 - theme::SPACE_6)
        } else {
            // A room scrolled partly away still holds the row: it keeps to
            // the room's bottom, never past it.
            Position::Inline(((y0 + y1 - PHONE.touch) * 0.5).min(y1 - PHONE.touch))
        };
        Caption {
            x: (x0 + x1 - width) * 0.5,
            width,
            position,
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
            Target::VoiceRow | Target::Permission | Target::Look => w * 0.4,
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
            let revealed = stored(None::<(Target, Bounds<Points>)>);
            effect(move || {
                let screen = screen.get();
                let Some(s) = step.get() else { return };
                let Some(at) = guide.at(s.target) else { return };
                // No room yet: the surface's room lays out after the step changes.
                let Some(room) = guide.at(Target::Room) else {
                    return;
                };
                keyboard_height();
                safe_area();
                owned(async move {
                    let row = at.measure();
                    let room = room
                        .measure()
                        .await
                        .map(|m| Bounds::new(m.page, m.frame.size))
                        .filter(|b| b.size.width.0 > 0.0 && b.size.height.0 > 0.0);
                    if let Some(m) = row.await
                        && let Some(room) = room
                        && m.frame.size.width.0 > 0.0
                        && screen.width.0 > 0.0
                    {
                        let focus = Bounds::new(m.page, m.frame.size);
                        // A page's room ends its scroll, so a focus lower on
                        // the page is hidden, under the room or past it:
                        // scroll it out once for each step and room, never
                        // against the user's scroll.
                        if focus.origin.y + focus.size.height > room.origin.y
                            && revealed.replace(Some((s.target, room))) != Some((s.target, room))
                        {
                            at.reveal(RevealOptions::default().vertical(ScrollAlignment::Nearest));
                        }
                        frame.set(Some((
                            s,
                            Frame {
                                screen,
                                focus,
                                room,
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
                            // The veil's move also animates its ancestors'
                            // other children: the caption and the cursor
                            // sit one level down, where it reaches neither.
                            .child(
                                view()
                                    .absolute()
                                    .inset_0()
                                    .pointer_events(PointerEvents::BoxNone)
                                    .child(dynamic(move || {
                                        let (step, frame) = frame.get()?;
                                        Some(instruction(guide, layout, frame, step, words, next))
                                    }))
                                    .child(cursor(guide, current, target, layout)),
                            )
                    },
                ))
        },
    )
}

fn veil(
    frame: impl Fn() -> Frame + Copy + 'static,
    target: impl Fn() -> Target + Copy + 'static,
) -> impl IntoElement {
    let holder = element_ref();
    let previous = Cell::new(target());
    effect(move || {
        let target = target();
        if previous.replace(target) != target && !reduce_motion() {
            // `Easing::EaseInOut`'s curve: Android draws
            // `LayoutCurve::EaseInEaseOut` with another one.
            let curve = LayoutCurve::bezier(0.42, 0.0, 0.58, 1.0);
            holder.animate_layout(LayoutTransition::new(curve, 365.0));
        }
    });
    // Views, not a canvas: on macOS and iOS a canvas draws into CPU
    // bitmaps of its size, and the veil covers the window.
    view()
        .absolute()
        .inset_0()
        .pointer_events(PointerEvents::None)
        .accessibility_elements_hidden(true)
        .test_id("guide-veil")
        .element_ref(&holder)
        .child(
            view()
                .absolute()
                .inset_0()
                .inline_style(move || shading(frame()))
                .child(
                    // Wider than the window: it covers all of it but the hole.
                    around(frame, |f| {
                        let reach = f.screen.width.0 + f.screen.height.0;
                        (reach, reach)
                    })
                    .border_color(move || colors().guide_veil.alpha(1.0))
                    .test_id("guide-hole"),
                ),
        )
        .child(
            around(frame, |_| (theme::SPACE_4 * 0.5, theme::SPACE_4))
                .border_color(move || colors().welcome_orange.alpha(0.26)),
        )
        .child(
            around(frame, |_| (theme::SPACE_1 * 0.5, theme::SPACE_1))
                .border_color(move || colors().welcome_cream),
        )
}

/// How opaque the veil is, most around the caption.
fn shading(frame: Frame) -> nsh_core::element::Style {
    let c = frame.caption();
    let x = c.x + c.width * 0.5;
    let y = match c.position {
        Position::Above(y) | Position::Room(_, y, false) => y - PHONE.touch * 2.0,
        Position::Inline(y) => y + PHONE.touch * 0.5,
        Position::Room(top, bottom, true) => (top + bottom) * 0.5,
    };
    let (near, far) = (c.width * 0.2, c.width * 0.82);
    let stop = |alpha, at: f32| ColorStop {
        color: colors().guide_veil.alpha(alpha).into(),
        position: Some(px(near + (far - near) * at).into()),
    };
    let gradient = Gradient {
        kind: GradientKind::Radial {
            circle: true,
            size: GradientSize::FarthestCorner,
            x: Percentage(x / frame.screen.width.0),
            y: Percentage(y / frame.screen.height.0),
        },
        stops: vec![stop(0.995, 0.0), stop(0.95, 0.4), stop(0.73, 1.0)],
        repeating: false,
    };
    nsh_core::element::Style::default().with(
        StyleKey::MaskImage,
        PropertyValue::Gradients(Rc::from([gradient])),
    )
}

/// A border along the hole's edge, `reach(frame)`: how far past the edge
/// it starts and how wide it is. Rounded by `CORNER` plus that start, its
/// inner edge follows the hole's outline.
fn around(
    frame: impl Fn() -> Frame + Copy + 'static,
    reach: impl Fn(Frame) -> (f32, f32) + Copy + 'static,
) -> View {
    let place = move || {
        let f = frame();
        let (out, width) = reach(f);
        let [left, top, right, bottom] = f.edges();
        let frame = [
            left - out,
            top - out,
            right - left + out * 2.0,
            bottom - top + out * 2.0,
        ];
        (frame, out, width)
    };
    view()
        .absolute()
        .left(move || px(place().0[0]))
        .top(move || px(place().0[1]))
        .w(move || px(place().0[2]))
        .h(move || px(place().0[3]))
        .border(move || px(place().2))
        .rounded(move || px(CORNER + place().1))
        // On macOS and iOS a view that clips draws its border with its own
        // layer, NSH's cheap path; one that does not strokes a shape layer.
        .overflow_hidden()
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
    let h = frame.screen.height.0;
    let Caption { x, width, position } = frame.caption();
    let (index, count) = step.progress;
    let inline = matches!(position, Position::Inline(_));
    let skip = move || {
        action(strings::SKIP_GUIDE, inline)
            .test_id("guide-skip")
            .on_press(move || guide.finish())
    };
    let next = step.action.map(|word| {
        action(word, inline)
            .test_id("guide-next")
            .when(
                word == strings::GUIDE_CONTINUE,
                guide.anchor(Target::Continue),
            )
            .on_press(move || next(step.target))
    });
    let caption = view()
        .absolute()
        .left(px(x))
        .w(px(width))
        .map(|v| match position {
            Position::Above(y) => v.bottom(px(h - y)),
            Position::Inline(y) => v.flex_row().justify_center().top(px(y)).h(px(PHONE.touch)),
            Position::Room(top, bottom, beside) => v
                .top(px(top))
                .h(px(bottom - top))
                .py(px(theme::SPACE_6))
                .map(|v| {
                    if beside {
                        v.justify_center()
                    } else {
                        v.justify_end()
                    }
                }),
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
        .when(!inline && index > 0, |v| {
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
        .when(inline, |v| v.child(skip()))
        .child(
            text(step.title)
                .when(inline, |t| t.truncate().flex_shrink(1.0))
                .text_size(px(if inline {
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
        .when(!inline, |v| {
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
        });
    let caption = if inline {
        caption.children(next)
    } else {
        caption.child(
            view()
                .flex_row()
                .gap(px(theme::SPACE_6))
                .mt(px(theme::SPACE_5))
                .pointer_events(PointerEvents::BoxNone)
                .child(skip())
                .children(next),
        )
    };
    view()
        .absolute()
        .inset_0()
        .pointer_events(PointerEvents::BoxNone)
        .child(caption)
}

fn action(word: Word, inline: bool) -> View {
    let primary = word != strings::SKIP_GUIDE;
    let padding = match (primary, inline) {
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
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(word)
        .child(
            text(if inline && !primary {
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
