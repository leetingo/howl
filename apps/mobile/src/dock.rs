//! The root page owns the dock, so navigation moves them together.

use howl_ui::motion::{self, Feedback};
use howl_ui::scene::{self, Phase};
use howl_ui::theme::{PHONE, SPACE_2, colors, half, ringed, weight};
use howl_ui::{icons, images, strings};
use nsh_core::prelude::*;

use crate::look::{avatar_on, glass_capsule, glass_key, ios, label, styled};
use crate::state::{Page, Side, State};

fn face_size() -> f32 {
    styled(PHONE.dock_avatar, PHONE.material_dock_avatar)
}

pub fn height() -> f32 {
    let l = &PHONE;
    ringed(face_size(), l.dock_avatar_ring).max(l.dock_bar)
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
/// page's foot. Its content ends above it, so its last row scrolls clear.
/// It goes by the page, not by the top of the stack, so a page keeps its
/// layout while another covers it and as it comes back.
pub fn room(state: State, page: Page) -> f32 {
    let l = &PHONE;
    match page {
        Page::Root if keyboard_height().0 == 0.0 => bottom() + height() + l.bar_stack_gap,
        Page::Room => match room_foot(state) {
            Some(Foot::JoinVoice) => bottom() + l.primary_button + l.bar_stack_gap,
            Some(Foot::Call) => bottom() + call_bar() + l.bar_stack_gap,
            None => safe_area().bottom.0,
        },
        _ => safe_area().bottom.0,
    }
}

/// The one control at the room page's foot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Foot {
    Call,
    JoinVoice,
}

/// The room page's foot holds one control, so two never overlap: out of
/// the voice of the page's server, 加入语音, the page's own step, even
/// while a call on another server goes on; else the call bar while there
/// is a call.
pub fn room_foot(state: State) -> Option<Foot> {
    if joins_voice(state) {
        Some(Foot::JoinVoice)
    } else {
        state.live.call().map(|_| Foot::Call)
    }
}

/// The room page offers 加入语音: its server is online and this user is
/// out of its voice.
pub fn joins_voice(state: State) -> bool {
    state
        .chat_server()
        .is_some_and(|s| scene::can_join_voice(&state.live.shown(s)))
}

/// Where a chat's composer ends: above the sticker picker or the keyboard
/// while one is up, else above the home indicator or the navigation bar.
pub fn page_end(state: State) -> f32 {
    let keyboard = keyboard_height().0;
    if state.stickers.with(Option::is_some) {
        crate::stickers::height()
    } else if keyboard > 0.0 {
        keyboard + PHONE.bar_stack_gap
    } else {
        safe_area().bottom.0
    }
}

/// Where a chat's composer starts, from the screen's end: the gap under it,
/// its row and the bar of a reply.
pub fn composer_top(state: State) -> f32 {
    page_end(state) + PHONE.bar_stack_gap + PHONE.touch + state.reply_height()
}

/// Where floating notes stand: over the bars, and on a page with a chat
/// over its field and the reply's bar too, so a note never covers what the
/// user types.
pub fn notes_end(state: State) -> f32 {
    if state.route.get().shows_chat() {
        composer_top(state) + PHONE.bar_stack_gap
    } else {
        room(state, state.top())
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
    let call = move || state.live.call().map(|s| state.live.shown(s));
    let link = move || call().map_or(scene::Signal::Off, |s| scene::Signal::of(&s));
    let unread = move || {
        state
            .live
            .inbox
            .with(|i| i.entries().iter().filter(|e| !e.read).count())
    };
    let me = move || state.show_side(Side::Me(None));
    // The face overhangs the iOS capsule and sits inside the Android bar.
    let high = height();
    let outer = ringed(face_size(), l.dock_avatar_ring);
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
                    .left(px(styled(bar_at, 0.0)))
                    .right(px(l.dock_bar + l.dock_gap))
                    .bottom(px(bar_at))
                    .h(px(l.dock_bar))
                    .pl(px(face_at + outer + l.dock_name_x - styled(bar_at, 0.0)))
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
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(SPACE_2))
                        .map(|t| motion::enter(t, SPACE_2, 1.0))
                        .pointer_events(PointerEvents::None)
                        .accessibility_elements_hidden(true)
                        .child(icons::signal_glyph(
                            link,
                            move || colors().accent_text,
                            l.icon_small_key,
                        ))
                        .child(
                            label(move || place().unwrap_or_default(), l.caption)
                                .tabular_nums()
                                .text_color(move || match line.get() {
                                    Some(Line::Place(_)) => colors().accent_text,
                                    Some(Line::Problem(_)) => colors().danger,
                                    _ => colors().text_secondary,
                                })
                                .truncate()
                                .flex_1()
                                .test_id("dock-place"),
                        )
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
                .map(|v| motion::enter(v, l.dock_floor, 0.97))
                .child(bar)
                .child(bell)
                .child(
                    view()
                        .absolute()
                        .left(px(face_at))
                        .bottom(px(face_at))
                        .p(px(l.dock_avatar_ring))
                        .rounded_full()
                        .bg(|| styled(colors().surface_rail, colors().clear))
                        .key_feedback()
                        // The bar already announces the same action.
                        .accessibility_elements_hidden(true)
                        .test_id("dock-me")
                        .map(state.guide.anchor(howl_ui::onboarding::Target::Dock))
                        .on_press(me)
                        .child(avatar_on(
                            || styled(colors().surface_rail, colors().surface_tonal),
                            face,
                            face_size(),
                            || false,
                            move || state.live.me().as_ref().and_then(scene::status_dot),
                        )),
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
        .map(|v| motion::enter(v, 0.0, 0.66))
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
        // The badge must let taps reach the bell.
        .pointer_events(PointerEvents::None)
        .accessibility_elements_hidden(true)
        .child(
            label(text, l.tag)
                .font_weight(weight(l.bold))
                .tabular_nums()
                .text_color(move || colors().badge_text),
        )
}
