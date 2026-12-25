//! The root page's dock: one capsule with this user's large face over its
//! left end, the text beside it, then the bell and the gear. One region has
//! one action, as on the desktop's dock. The face opens 我. In a call the
//! text says where it is and goes to its room; out of one it says who and
//! how this user is, and does what the face does. The bell opens 通知, the
//! gear 设置. Nothing moves as a call starts or ends. The root page owns
//! the dock, so navigation moves them together.

use howl_ui::language::Word;
use howl_ui::motion::{self, Feedback};
use howl_ui::scene::{self, CallCapsule, CallLine};
use howl_ui::theme::{PHONE, SPACE_2, colors, half, ringed, weight};
use howl_ui::{icons, images, strings};
use nsh_core::prelude::*;

use crate::look::{
    avatar_on, bare_icon, capsule_shape, floating, floating_color, ios, label, styled,
};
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
        .is_some_and(|s| scene::can_join_voice(&s))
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

pub fn dock(state: State) -> impl IntoElement {
    let l = &PHONE;
    // The face overhangs the iOS capsule and sits inside the Android bar.
    let high = height();
    let outer = ringed(face_size(), l.dock_avatar_ring);
    let face_at = half(high) - half(outer);
    let bar_at = half(high) - half(l.dock_bar);
    let bar_left = styled(bar_at, 0.0);
    let face = move || {
        view()
            .absolute()
            .left(px(face_at))
            .bottom(px(face_at))
            .child(me(state))
    };
    // It gives way to the keyboard. It stays under the pages over the
    // root, so the root brings it back as it slides in.
    when(
        move || keyboard_height().0 == 0.0,
        move || {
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
                .child(
                    floating(capsule_shape(view()))
                        .absolute()
                        .left(px(bar_left))
                        .right(px(0.0))
                        .bottom(px(bar_at))
                        .h(px(l.dock_bar))
                        .pl(px(face_at + outer - bar_left))
                        .pr(px(l.dock_keys_end))
                        .flex_row()
                        .test_id("dock-bar")
                        // The bar's first child, so TalkBack reads it first.
                        .when(!ios(), |v| v.child(face()))
                        .child(words(state))
                        .child(bell(state))
                        .child(gear(state)),
                )
                .when(ios(), |v| v.child(face()))
        },
    )
}

/// This user's face, in a ring of the color under it.
fn me(state: State) -> impl IntoElement {
    let l = &PHONE;
    view()
        .p(px(l.dock_avatar_ring))
        .rounded_full()
        .bg(|| styled(colors().surface_rail, colors().clear))
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(move || {
            let name = state.live.global_name();
            match status(state) {
                Some(status) => strings::spoken(&[&name, status.get()]),
                None => name,
            }
        })
        .test_id("dock-me")
        .on_press(move || open_me(state))
        .child(avatar_on(
            || styled(colors().surface_rail, colors().surface_tonal),
            move || {
                let name = state.live.global_name();
                images::my_face(state.live.settings.get().as_ref(), None, &name)
            },
            face_size(),
            || false,
            move || state.live.me().as_ref().and_then(scene::status_dot),
        ))
}

fn open_me(state: State) {
    state.show_side(Side::Me { profile: false });
}

/// This user's status, where a server knows one.
fn status(state: State) -> Option<Word> {
    let me = state.live.me();
    let word = (state.live.settings).with(|s| scene::status_word(me.as_ref(), s.as_ref()));
    state.live.shows_status().then_some(word)
}

/// The text beside the face, one target as high as the bar.
fn words(state: State) -> impl IntoElement {
    let l = &PHONE;
    let call = computed(move || {
        let error = state.live.voice_status().error;
        CallCapsule::of(&state.live.call()?, error, state.live.now.get())
    });
    let in_call = move || call.with(Option::is_some);
    let here = computed(move || state.call_here());
    let link = move || {
        let call = state.live.call();
        call.map_or(scene::Signal::Off, |s| scene::Signal::of(&s))
    };
    let said = move || {
        let Some(CallCapsule { title, line }) = call.get() else {
            return state.live.global_name();
        };
        let signal = link().spoken();
        let mut parts = vec![title.as_str(), line.text()];
        // While the link is on its way, the line says so already.
        if !matches!(line, CallLine::Waiting(_)) {
            parts.push(&signal);
        }
        strings::spoken(&parts)
    };
    view()
        .flex_1()
        .min_w(px(0.0))
        .pl(px(l.dock_name_x))
        .tile_feedback()
        .role(AccessibilityRole::Button)
        .label(said)
        // The current item takes no touch, so it does not look pressed.
        .pointer_events(move || {
            if here.get() {
                PointerEvents::None
            } else {
                PointerEvents::Auto
            }
        })
        .hint(move || {
            if here.get() {
                ""
            } else {
                strings::BACK_TO_CALL.get()
            }
        })
        .accessibility_state(move || AccessibilityState {
            selected: here.get(),
            ..AccessibilityState::default()
        })
        // Out of a call the face says and does the same.
        .accessibility_elements_hidden(move || !in_call())
        .focusable(in_call)
        .test_id("dock-line")
        .on_press(move || {
            if untracked(in_call) {
                state.open_call();
            } else {
                open_me(state);
            }
        })
        .child(
            motion::crossfade(
                in_call,
                move || {
                    // It fades out with what it last said.
                    let shown = signal(call.get_untracked());
                    effect(move || {
                        if let Some(now) = call.get() {
                            shown.set(Some(now));
                        }
                    });
                    let title = move || {
                        shown.with(|c| c.as_ref().map(|c| c.title.clone()).unwrap_or_default())
                    };
                    let line = move || shown.with(|c| c.as_ref().map(|c| c.line.clone()));
                    let says = move || line().map(|l| l.text().to_owned()).unwrap_or_default();
                    let ink = move || match line() {
                        Some(CallLine::Place(_)) => colors().accent_text,
                        Some(CallLine::Problem(_)) => colors().danger,
                        _ => colors().text_secondary,
                    };
                    let glyph = icons::signal_glyph(link, l.icon_small_key);
                    lines(
                        title,
                        second_line()
                            .test_id("dock-place")
                            .child(glyph)
                            .child(second(says, ink).flex_1()),
                    )
                },
                move || {
                    let says = move || status(state).unwrap_or_default().get();
                    lines(
                        move || state.live.global_name(),
                        when(
                            move || status(state).is_some(),
                            move || second_line().child(second(says, || colors().text_secondary)),
                        ),
                    )
                },
            )
            .items_stretch(),
        )
}

/// The text's two lines, or the first alone, in the bar's middle.
fn lines(first: impl Fn() -> String + 'static, second_line: impl IntoElement) -> impl IntoElement {
    let l = &PHONE;
    view()
        .h(px(l.dock_bar))
        .justify_center()
        .pointer_events(PointerEvents::None)
        .child(
            label(first, l.row_title)
                .line_height(px(l.dock_first_line))
                .font_weight(weight(styled(l.bold, l.medium)))
                .text_color(|| colors().text_primary)
                .truncate(),
        )
        .child(second_line)
}

/// As high with the signal as without it, so the lines keep their place.
fn second_line() -> View {
    view()
        .h(px(PHONE.dock_second_line))
        .flex_row()
        .items_center()
        .gap(px(SPACE_2))
}

fn second(says: impl IntoReactive<SharedString>, ink: impl Fn() -> Rgba + 'static) -> Text {
    label(says, PHONE.caption)
        .tabular_nums()
        .text_color(ink)
        .truncate()
}

/// 通知, with how many are unread.
fn bell(state: State) -> impl IntoElement {
    let unread = move || {
        state
            .live
            .inbox
            .with(|i| i.entries().iter().filter(|e| !e.read).count())
    };
    key("bell")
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
        ))
}

fn gear(state: State) -> impl IntoElement {
    key("settings")
        .label(strings::SETTINGS)
        .test_id("dock-settings")
        .map(state.guide.anchor(howl_ui::onboarding::Target::Dock))
        .on_press(move || state.show_side(Side::Settings(None)))
}

/// A bare icon of the bar, as high as the bar. The caller names it and
/// adds what a press does.
fn key(glyph: &'static str) -> View {
    let l = &PHONE;
    capsule_shape(view())
        .flex_none()
        .w(px(l.dock_key))
        .h(px(l.dock_bar))
        .items_center()
        .justify_center()
        .text_color(|| colors().text_primary)
        .role(AccessibilityRole::Button)
        .key_feedback()
        .child(bare_icon(glyph))
}

/// The unread count at the bell's top right, on a ring of the bar's color
/// so it stands off the bell. A border would let the count's own color
/// show at its outer edge.
fn badge(text: impl Fn() -> String + Copy + 'static) -> impl IntoElement {
    let l = &PHONE;
    view()
        .absolute()
        .right(px(l.dock_badge_x))
        .top(px(l.dock_badge_y))
        .p(px(l.ring_gap))
        .rounded_full()
        .bg(floating_color)
        .map(|v| motion::enter(v, 0.0, 0.66))
        // The badge must let taps reach the bell.
        .pointer_events(PointerEvents::None)
        .accessibility_elements_hidden(true)
        .child(
            view()
                .h(px(l.dock_badge))
                .min_w(px(l.dock_badge))
                .px(px(l.dock_badge_pad))
                .rounded_full()
                .items_center()
                .justify_center()
                .bg(|| colors().badge_bg)
                .child(
                    label(text, l.tag)
                        .font_weight(weight(l.bold))
                        .tabular_nums()
                        .text_color(|| colors().badge_text),
                ),
        )
}
