//! The dock at the bottom of the root: this user's face over the left
//! end of a capsule that holds their name and, in a call, the call's
//! channel and server, or why the user cannot talk, or the wait for the
//! link; the bell with the unread count on a circle of its own beside
//! it. The face and the capsule open 我, the bell 通知. The floating
//! window opens the call. The root page holds the dock, so it slides with
//! the root as a page goes over it or back; no other page shows one.
//! Also where the dock and the room page's call bar sit, so each page's
//! content ends above them.

use howl_ui::scene::{self, Phase};
use howl_ui::theme::{PHONE, colors, half, ringed, weight};
use howl_ui::{images, strings};
use nsh_core::prelude::*;

use crate::look::{avatar, glass_capsule, glass_key, ios, label, styled};
use crate::state::{Page, Side, State};

/// The dock's height: the face with its ring, or the bar if it is
/// taller.
pub fn height() -> f32 {
    let l = &PHONE;
    ringed(l.dock_avatar, l.dock_avatar_ring).max(l.dock_bar)
}

/// From the screen's bottom edge to the dock and the call bar. iPhone's
/// home indicator may sit under the glass; Android's navigation bar may
/// not.
pub fn bottom() -> f32 {
    let l = &PHONE;
    let safe = safe_area().bottom.0;
    if ios() {
        (safe - l.dock_tuck).max(l.dock_floor)
    } else {
        safe + l.dock_floor
    }
}

/// The call bar's height with its panel down.
pub fn call_bar() -> f32 {
    let l = &PHONE;
    styled(l.call_handle, l.material_call_handle) + l.call_keys + l.call_bar_end
}

/// Room the bars take at the bottom of `page`: the dock, or the room
/// page's call bar. Its content ends above it, so its last row scrolls
/// clear. It goes by the page, not by the top of the stack, so a page
/// keeps its layout while another covers it and as it comes back.
pub fn room(state: State, page: Page) -> f32 {
    let l = &PHONE;
    match page {
        Page::Root if keyboard_height().0 == 0.0 => bottom() + height() + l.bar_stack_gap,
        Page::Room if state.live.call().is_some() => bottom() + call_bar() + l.bar_stack_gap,
        _ => safe_area().bottom.0,
    }
}

/// Where a chat page's composer ends: above the keyboard while it is up,
/// else above the home indicator or the navigation bar.
pub fn page_end() -> f32 {
    let keyboard = keyboard_height().0;
    if keyboard > 0.0 {
        keyboard + PHONE.bar_stack_gap
    } else {
        safe_area().bottom.0
    }
}

/// Where floating notes stand: over the bars, and on a chat page over
/// its field too, so a note never covers what the user types.
pub fn notes_end(state: State) -> f32 {
    let l = &PHONE;
    match state.top() {
        Page::Chat => page_end() + l.hit + l.bar_stack_gap,
        top => room(state, top),
    }
}

/// The dock's voice line, in a call.
#[derive(Clone, PartialEq)]
enum Line {
    /// The channel and the server.
    Place(String),
    /// The link waits to come back, with the time left.
    Waiting(String),
    /// Why this user cannot talk.
    Problem(String),
}

impl Line {
    fn text(&self) -> &str {
        match self {
            Line::Place(t) | Line::Waiting(t) | Line::Problem(t) => t,
        }
    }
}

/// Why this user cannot talk, else the link's state, else where the call
/// is.
fn line(state: State) -> Option<Line> {
    let call = state.live.call().map(|s| state.live.shown(s))?;
    if let Some(why) = state.live.voice_status().error {
        return Some(Line::Problem(why.get().to_owned()));
    }
    let phase = Phase::of(Some(&call));
    if phase != Phase::Online {
        let word = phase.call_state().unwrap_or_default().get();
        let left = phase
            .notice(state.live.now.get())
            .and_then(|n| n.retry_left);
        let parts: Vec<&str> = std::iter::once(word).chain(left.as_deref()).collect();
        return Some(Line::Waiting(strings::spoken(&parts)));
    }
    let channel = call.room.as_ref().and_then(scene::my_channel)?.to_owned();
    Some(Line::Place(strings::bar_place(&channel, &call.label)))
}

pub fn dock(state: State) -> impl IntoElement {
    let l = &PHONE;
    let name = move || state.live.global_name();
    let face = move || images::my_face(state.live.settings.get().as_ref(), None, &name());
    let line = computed(move || line(state));
    let place = move || line.get().map(|l| l.text().to_owned());
    let unread = move || {
        state
            .live
            .inbox
            .with(|i| i.entries().iter().filter(|e| !e.read).count())
    };
    let me = move || state.show_side(Side::Me(None));
    // One center line holds the face, the bar and the bell, and the
    // face's center is the center of the bar's left cap, so the face
    // stands the same step past the bar above, below and to the left.
    let high = height();
    let outer = ringed(l.dock_avatar, l.dock_avatar_ring);
    let face_at = half(high) - half(outer);
    let bar_at = half(high) - half(l.dock_bar);
    // It gives way to the keyboard. It stays under the pages over the
    // root, so the root brings it back as it slides in.
    when(
        move || keyboard_height().0 == 0.0,
        move || {
            let bar = glass_capsule(
                view()
                    .absolute()
                    .left(px(bar_at))
                    .right(px(l.dock_bar + l.dock_gap))
                    .bottom(px(bar_at))
                    .h(px(l.dock_bar))
                    .pl(px(half(outer) + half(l.dock_bar) + l.dock_name_x))
                    .pr(px(l.dock_name_x))
                    .justify_center(),
            )
            .role(AccessibilityRole::Button)
            .label(move || {
                let mut parts = vec![name(), strings::ME.get().to_owned()];
                parts.extend(place());
                strings::spoken(&parts.iter().map(String::as_str).collect::<Vec<_>>())
            })
            .test_id("dock-line")
            .on_press(me)
            .child(
                label(name, l.row_title)
                    .font_weight(weight(styled(l.semibold, l.medium)))
                    .text_color(move || colors().text_primary)
                    .truncate()
                    .pointer_events(PointerEvents::None)
                    .accessibility_elements_hidden(true),
            )
            .child(when(
                move || place().is_some(),
                move || {
                    label(move || place().unwrap_or_default(), l.caption)
                        .tabular_nums()
                        .text_color(move || match line.get() {
                            Some(Line::Place(_)) => colors().accent_text,
                            Some(Line::Problem(_)) => colors().danger,
                            _ => colors().text_secondary,
                        })
                        .truncate()
                        .pointer_events(PointerEvents::None)
                        .test_id("dock-place")
                        .accessibility_elements_hidden(true)
                },
            ));
            let bell = glass_key("bell", l.dock_bar)
                .absolute()
                .right(px(0.0))
                .bottom(px(bar_at))
                .label(move || match unread() {
                    0 => strings::NOTIFICATIONS.get().to_owned(),
                    n => strings::spoken(&[
                        strings::NOTIFICATIONS.get(),
                        &strings::unread_n(&strings::count(n)),
                    ]),
                })
                .test_id("dock-inbox")
                .on_press(move || state.show_side(Side::Inbox))
                .child(when(
                    move || unread() > 0,
                    move || badge(move || strings::count(unread())),
                ));
            view()
                .absolute()
                .left(px(l.page))
                .right(px(l.page))
                .bottom(move || px(bottom()))
                .h(px(high))
                // Above the bar, beside the face, the list under it takes
                // the touches.
                .pointer_events(PointerEvents::BoxNone)
                .test_id("dock")
                .child(bar)
                .child(bell)
                .child(
                    view()
                        .absolute()
                        .left(px(face_at))
                        .bottom(px(face_at))
                        .p(px(l.dock_avatar_ring))
                        .rounded_full()
                        .bg(move || colors().surface_rail)
                        // The capsule says 我 for both.
                        .accessibility_elements_hidden(true)
                        .test_id("dock-me")
                        .map(state.guide.anchor(howl_ui::onboarding::Target::Dock))
                        .on_press(me)
                        .child(avatar(face, l.dock_avatar, || false)),
                )
        },
    )
}

/// The unread count at the bell's top right, ringed so it stands off the
/// bar.
fn badge(text: impl Fn() -> String + Copy + 'static) -> impl IntoElement {
    let l = &PHONE;
    view()
        .absolute()
        .right(px(l.dock_badge_x))
        .top(px(l.dock_badge_y))
        .h(px(ringed(l.dock_badge, l.ring_gap)))
        .min_w(px(ringed(l.dock_badge, l.ring_gap)))
        .px(px(l.dock_badge_pad))
        .rounded_full()
        .border(px(l.ring_gap))
        .border_color(move || colors().surface_window)
        .items_center()
        .justify_center()
        .bg(move || colors().badge_bg)
        // The bell's glass under it takes the touch.
        .pointer_events(PointerEvents::None)
        .accessibility_elements_hidden(true)
        .child(
            label(text, l.tag)
                .font_weight(weight(l.bold))
                .tabular_nums()
                .text_color(move || colors().badge_text),
        )
}
