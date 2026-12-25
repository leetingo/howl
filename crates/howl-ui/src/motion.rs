//! Press feedback and transitions shared by the app views.

use std::collections::HashMap;
use std::hash::Hash;

use nsh_core::element::StyleRefinement;
use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_core::{LayoutAnimation, LayoutCurve, LayoutTransition, Ripple};

use crate::task::owned;
use crate::theme::{self, colors};

pub fn duration(ms: f32) -> f32 {
    if reduce_motion() { 0.0 } else { ms }
}

pub fn scale(factor: f32) -> f32 {
    if reduce_motion() { 1.0 } else { factor }
}

fn ring(s: StyleRefinement) -> StyleRefinement {
    s.outline(px(theme::BORDER_STRONG))
        .outline_offset(px(theme::SPACE_HAIRLINE))
        .outline_color(|| colors().action)
}

/// Visual feedback leaves press handling and gesture cancellation to the host.
pub trait Feedback: Interactive + Styled {
    fn focus_ring(self) -> Self {
        self.focus_visible(ring)
    }

    /// The ring around the part of a control that stands for it, while the
    /// nearest [`Styled::group`] around it has the focus.
    fn group_focus_ring(self) -> Self {
        self.group_focus_visible(ring)
    }

    fn key_feedback(self) -> Self {
        self.press_feedback(false)
    }

    fn tile_feedback(self) -> Self {
        self.press_feedback(true)
    }

    fn press_feedback(self, large: bool) -> Self {
        let platform = os();
        let down = match (platform, large) {
            (_, true) => 0.985,
            (Os::Ios, _) => 0.92,
            (Os::MacOs, _) => 0.94,
            _ => 0.965,
        };
        let control = self
            .focus_ring()
            .cursor_pointer()
            .transition()
            .duration(|| duration(theme::DURATION_RELEASE))
            .ease_bezier(0.18, 0.85, 0.24, 1.0)
            .active(move |s| {
                s.scale(move || scale(down))
                    .duration(|| duration(theme::DURATION_PRESS))
                    .ease_out()
            });
        match platform {
            Os::Android => control.ripple(ink()),
            Os::Ios => control.active(|s| s.opacity(theme::PHONE.pressed_opacity)),
            _ => control
                .hover(move |s| {
                    if platform == Os::MacOs && !large {
                        s.scale(|| scale(1.035))
                    } else {
                        s.opacity(0.92)
                    }
                })
                .active(|s| s.opacity(0.78)),
        }
    }

    /// List labels stay aligned during a press, even in a long scroll.
    fn row_feedback(self) -> Self {
        let row = self
            .focus_ring()
            .cursor_pointer()
            .transition_colors()
            .duration(|| duration(theme::DURATION_FAST))
            .ease_out();
        match os() {
            Os::Android => row.ripple(ink()),
            Os::Ios => row.active(|s| s.bg(|| colors().fill_key)),
            _ => row
                .hover(|s| s.bg(|| colors().fill_pressed))
                .active(|s| s.bg(|| colors().fill_track)),
        }
    }
}

impl<T: Interactive + Styled> Feedback for T {}

/// The slider exposes the thumb as a group. Keep the hit box fixed
/// while its drawing responds to a drag or keyboard focus.
pub fn slider_thumb() -> View {
    view()
        .test_id("slider-thumb")
        .flex_1()
        .rounded_full()
        .transition_transform()
        .duration(|| duration(theme::DURATION_FAST))
        .ease_out()
        .group_hover(|s| s.scale(|| scale(1.07)))
        .group_active(|s| s.scale(|| scale(1.15)))
        .group_focus_visible(|s| {
            s.outline(px(theme::BORDER_STRONG))
                .outline_offset(px(theme::SPACE_HAIRLINE))
                .outline_color(|| colors().action)
        })
}

fn ink() -> Ripple {
    Ripple {
        foreground: true,
        ..Ripple::default()
    }
}

pub fn selection() -> Option<LayoutTransition> {
    (!reduce_motion()).then(|| {
        LayoutTransition::new(
            LayoutCurve::bezier(0.2, 0.8, 0.2, 1.0),
            theme::DURATION_RELEASE,
        )
    })
}

/// This decoration follows its target without changing the target's hit box.
pub fn indicator(target: impl Fn() -> Option<ElementRef> + 'static) -> View {
    view()
        .absolute()
        .pointer_events(PointerEvents::None)
        .accessibility_elements_hidden(true)
        .follow(target)
        .follow_transition(selection)
}

/// Derive one target from the selection. The old row must not clear
/// the marker while the new row takes over.
#[derive(Clone, Copy)]
pub struct Highlight<K> {
    selected: Memo<Option<K>>,
    rows: Signal<HashMap<K, ElementRef>>,
}

impl<K: Copy + Eq + Hash + 'static> Highlight<K> {
    pub fn track(selected: impl Fn() -> Option<K> + 'static) -> Self {
        Self {
            selected: computed(selected),
            rows: signal(HashMap::new()),
        }
    }

    pub fn is_selected(self, key: K) -> bool {
        self.selected.get() == Some(key)
    }

    pub fn row(self, v: View, key: K) -> View {
        let at = element_ref();
        self.rows.update(|rows| {
            rows.insert(key, at);
        });
        cleanup(move || {
            if let Some(mut rows) = untracked(|| self.rows.try_get())
                && rows.get(&key) == Some(&at)
            {
                rows.remove(&key);
                self.rows.try_set(rows);
            }
        });
        v.element_ref(&at)
    }

    pub fn marker(self) -> View {
        indicator(move || {
            let key = self.selected.get()?;
            self.rows.with(|rows| rows.get(&key).copied())
        })
    }
}

pub fn reflow() -> LayoutTransition {
    LayoutTransition::new(
        LayoutCurve::bezier(0.2, 0.78, 0.22, 1.0),
        theme::DURATION_OPEN,
    )
}

/// Limit layout animation to structural changes. New views have their own
/// entrances, and the host retires removed views without keeping them interactive.
pub fn arrange_on<T: PartialEq + 'static>(structure: impl Fn() -> T + 'static) {
    let structure = computed(structure);
    let ready = std::cell::Cell::new(false);
    effect(move || {
        structure.with(|_| ());
        if ready.replace(true) && !untracked(reduce_motion) {
            animate_layout(LayoutAnimation {
                create: None,
                update: Some(reflow()),
                delete: Some(LayoutTransition::new(
                    LayoutCurve::EaseOut,
                    theme::DURATION_CLOSE,
                )),
            });
        }
    });
}

/// The model closes immediately. Only the outgoing layer retains its value
/// until the animation ends. Reopening reverses the same animated value.
pub struct Presence<T> {
    value: Signal<Option<T>>,
    open: Memo<bool>,
    pub progress: AnimatedValue,
}

impl<T> Copy for Presence<T> {}

impl<T> Clone for Presence<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl Presence<()> {
    pub fn while_open(open: impl Fn() -> bool + 'static) -> Self {
        Self::new(move || open().then_some(()))
    }
}

impl<T: Clone + PartialEq + 'static> Presence<T> {
    pub fn new(target: impl Fn() -> Option<T> + 'static) -> Self {
        let target = computed(target);
        let open = computed(move || target.with(Option::is_some));
        let value = signal(None);
        let progress = animated_value(0.0);
        effect(move || {
            if let Some(next) = target.get() {
                value.set(Some(next));
            }
        });
        // Updating the content (e.g. a thumbnail becoming full resolution)
        // must not restart the entrance or shorten a dismissal.
        effect(move || {
            let visible = open.get();
            if reduce_motion() {
                progress.set(if visible { 1.0 } else { 0.0 });
                if !visible {
                    value.set(None);
                }
            } else if visible {
                let _ = progress.timing(
                    1.0,
                    theme::DURATION_OPEN,
                    Easing::Bezier(0.18, 0.82, 0.22, 1.0),
                );
            } else if value.get_untracked().is_some() {
                let end = progress.timing(
                    0.0,
                    theme::DURATION_CLOSE,
                    Easing::Bezier(0.4, 0.0, 0.72, 0.5),
                );
                // The effect owns this wait. A new target cancels a pending removal.
                owned(async move {
                    if end.await {
                        value.set(None);
                    }
                });
            }
        });
        Self {
            value,
            open,
            progress,
        }
    }

    pub fn get(self) -> Option<T> {
        self.value.get()
    }

    pub fn mounted(self) -> bool {
        self.value.with(Option::is_some)
    }

    pub fn is_open(self) -> bool {
        self.open.get()
    }

    pub fn layer(self, v: View) -> View {
        self.interactive(self.fade(v))
    }

    fn interactive(self, v: View) -> View {
        v.pointer_events(move || {
            if self.open.get() {
                PointerEvents::Auto
            } else {
                PointerEvents::None
            }
        })
        .accessibility_elements_hidden(move || !self.open.get())
    }

    pub fn fade(self, v: View) -> View {
        v.bind_opacity(
            &self
                .progress
                .interpolate(&[0.0, 0.55, 1.0], &[0.0, 0.94, 1.0]),
        )
    }
}

/// The outgoing face must not push its replacement aside or intercept a second press.
pub fn crossfade<A: IntoElement, B: IntoElement>(
    first: impl Fn() -> bool + 'static,
    a: impl Fn() -> A + 'static,
    b: impl Fn() -> B + 'static,
) -> View {
    fn face<E: IntoElement>(
        shown: Presence<()>,
        draw: impl Fn() -> E + 'static,
    ) -> impl IntoElement {
        when(
            move || shown.mounted(),
            move || {
                shown
                    .interactive(view())
                    .style_with(move |s| if shown.is_open() { s } else { s.absolute() })
                    .bind_opacity(&shown.progress)
                    .child(draw())
            },
        )
    }
    let first = computed(first);
    view()
        .relative()
        .flex_none()
        .items_start()
        .pointer_events(PointerEvents::BoxNone)
        .child(face(Presence::while_open(move || first.get()), a))
        .child(face(Presence::while_open(move || !first.get()), b))
}

/// Changing context need not remount a scroll view, its draft or its focus.
pub fn change<T: PartialEq + 'static>(v: View, key: impl Fn() -> T + 'static) -> View {
    let key = computed(key);
    let progress = animated_value(1.0);
    let ready = std::cell::Cell::new(false);
    effect(move || {
        key.with(|_| ());
        if ready.replace(true) && !untracked(reduce_motion) {
            progress.set(0.0);
            let _ = progress.timing(
                1.0,
                theme::DURATION_OPEN,
                Easing::Bezier(0.18, 0.82, 0.22, 1.0),
            );
        }
    });
    v.bind_opacity(&progress.interpolate(&[0.0, 0.85], &[0.35, 1.0]))
        .bind_translate_y(&progress.interpolate(&[0.0, 1.0], &[theme::SPACE_4, 0.0]))
}

/// An option may own a live feed. The host can fade its last frame
/// with `arrange_on` while the component releases the feed immediately.
pub fn reveal(content: impl IntoElement) -> View {
    enter(view().child(content).origin_top(), -theme::SPACE_4, 0.985)
}

/// A readout over a picture must leave the picture's own gestures available.
pub fn readout(
    open: impl Fn() -> bool + 'static,
    draw: impl Fn() -> View + 'static,
) -> impl IntoElement {
    let shown = Presence::while_open(open);
    when(
        move || shown.mounted(),
        move || {
            shown
                .fade(draw())
                .origin_top_left()
                .pointer_events(PointerEvents::None)
                .accessibility_elements_hidden(move || !shown.is_open())
                .bind_scale(&shown.progress.interpolate(&[0.0, 1.0], &[0.9, 1.0]))
        },
    )
}

/// A newly mounted item. One driver keeps position, scale and opacity in sync.
pub fn enter<T: Element>(v: T, from_y: f32, from_scale: f32) -> T {
    enter_from(v, 0.0, from_y, from_scale)
}

pub fn enter_from<T: Element>(v: T, x: f32, y: f32, from_scale: f32) -> T {
    if untracked(reduce_motion) {
        return v;
    }
    let progress = animated_value(0.0);
    let _ = progress.timing(
        1.0,
        theme::DURATION_OPEN,
        Easing::Bezier(0.18, 0.82, 0.22, 1.0),
    );
    let mut v = v.bind_opacity(&progress.interpolate(&[0.0, 0.65], &[0.0, 1.0]));
    if x != 0.0 {
        v = v.bind_translate_x(&progress.interpolate(&[0.0, 1.0], &[x, 0.0]));
    }
    if y != 0.0 {
        v = v.bind_translate_y(&progress.interpolate(&[0.0, 1.0], &[y, 0.0]));
    }
    if from_scale != 1.0 {
        v = v.bind_scale(&progress.interpolate(&[0.0, 1.0], &[from_scale, 1.0]));
    }
    v
}

/// A change of microphone level or ink must not replay the glyph change.
pub fn symbol<E: IntoElement>(
    name: impl Fn() -> &'static str + 'static,
    draw: impl Fn(&'static str) -> E + 'static,
) -> impl IntoElement {
    let name = computed(name);
    let first = std::cell::Cell::new(true);
    dynamic(move || {
        let glyph = name.get();
        let symbol = view().child(untracked(|| draw(glyph)));
        if first.replace(false) || reduce_motion() {
            return symbol;
        }
        let p = animated_value(0.0);
        let _ = p.timing(1.0, theme::DURATION_RELEASE, Easing::EaseOut);
        symbol
            .bind_opacity(&p.interpolate(&[0.0, 0.45], &[0.4, 1.0]))
            .bind_scale(&p.interpolate(&[0.0, 0.68, 1.0], &[0.72, 1.07, 1.0]))
    })
}

pub(crate) fn recall(alpha: AnimatedValue) -> nsh_core::element::AnimationEnd {
    // Measuring another cell can issue a ScrollBy even away from either
    // edge. NSH compensates it only for a commit-wide layout animation.
    animate_layout(LayoutAnimation {
        update: Some(LayoutTransition::new(
            LayoutCurve::EaseOut,
            theme::DURATION_RELEASE,
        )),
        ..Default::default()
    });
    alpha.timing(0.0, theme::DURATION_RELEASE, Easing::Linear)
}

/// The author over the message under a recalled one shows in the second
/// half of [`recall`], as the gray line does: before, the room for it is
/// still closed and it would lie over the message.
pub(crate) fn named(alpha: AnimatedValue) -> nsh_core::element::AnimationEnd {
    let half = theme::half(theme::DURATION_RELEASE);
    alpha.set(0.0);
    alpha.timing_with(
        1.0,
        Timing {
            delay_ms: half,
            ..Timing::new(half, Easing::Linear)
        },
    )
}
