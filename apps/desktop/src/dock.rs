//! The dock at the window's bottom left, over the rail and the column's
//! foot: this user's avatar over the left end of a capsule that holds the
//! name, the voice line while in a call, and the bell. The name or the
//! avatar opens settings; the voice line shows the call's server; the
//! bell opens the notifications above it.

use howl_ui::motion::{self, Feedback, Presence};
use howl_ui::scene::{self, Phase};
use howl_ui::strings;
use howl_ui::theme::{self, colors};
use nsh_core::overlay::{Align, Placement};
use nsh_core::prelude::*;

use crate::inbox;
use crate::look::{self, floating};
use crate::parts::{Typeset, avatar, fluent, icon, tip};
use crate::state::{Page, State};

pub fn dock(state: State) -> View {
    let at = element_ref();
    let trigger = element_ref();
    let bottom = if fluent() {
        theme::DOCK_BOTTOM_FLUENT
    } else {
        theme::DOCK_BOTTOM
    };
    view()
        .absolute()
        .left(px(theme::CARD_INSET))
        .bottom(px(bottom))
        .w(px(theme::DOCK_WIDTH))
        .h(px(theme::DOCK_BAR))
        .element_ref(&at)
        .test_id("own")
        .child(capsule(state, trigger))
        .child(face(state))
        .child(notes(state, at, trigger, Placement::Top, Align::Start))
}

/// The first window has no call or server to show. Keep settings and notes within reach.
pub fn welcome_tools(state: State) -> View {
    let at = element_ref();
    let trigger = element_ref();
    view()
        .absolute()
        .top(px(theme::SPACE_8))
        .right(px(theme::SPACE_10))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_4))
        .test_id("own")
        .element_ref(&at)
        .child(bell(state, trigger))
        .child(
            view()
                .h(px(theme::HEADER_KEY))
                .min_w(px(theme::HEADER_KEY))
                .items_center()
                .justify_center()
                .flex_row()
                .gap(px(theme::SPACE_4))
                .px(px(theme::SPACE_4))
                .rounded_full()
                .key_feedback()
                .role(AccessibilityRole::Button)
                .label(move || strings::spoken(&[&shown_name(state), strings::SETTINGS.get()]))
                .tooltip(tip(strings::SETTINGS))
                .test_id("settings")
                .on_press(move || state.open_settings())
                .child(when(
                    move || !state.own_name().is_empty(),
                    move || {
                        avatar(
                            move || state.my_face(None, &state.own_name()),
                            theme::AVATAR_SELF,
                            || false,
                        )
                    },
                ))
                .child(icon("settings", theme::ICON_TOOL, move || {
                    colors().text_secondary
                })),
        )
        .child(notes(state, at, trigger, Placement::Bottom, Align::End))
}

fn notes(
    state: State,
    at: ElementRef,
    trigger: ElementRef,
    place: Placement,
    align: Align,
) -> impl IntoElement {
    let visible = Presence::while_open(move || state.inbox_open.get());
    when(
        move || visible.mounted(),
        move || {
            let layer = overlay()
                .anchor_content(&at)
                .offset(px(theme::SPACE_6))
                .on_press_outside(move |_: &Point<Points>| state.inbox_open.set(false))
                .on_cancel(move || state.inbox_open.set(false));
            look::popup(
                layer,
                visible,
                place,
                align,
                look::Trigger::Button(trigger),
                inbox::popover(state),
            )
        },
    )
}

/// The name shown: the call's server's, else the card's; 名字 before
/// there is one.
fn shown_name(state: State) -> String {
    let name = state.own_name();
    if name.is_empty() {
        strings::NAME.get().to_owned()
    } else {
        name
    }
}

/// The avatar, ringed in the base's color so it stands off the capsule,
/// and the speaking ring while this user's voice goes out.
fn face(state: State) -> impl IntoElement {
    let face = move || {
        let server = state.live.call().or_else(|| state.live.server());
        state.my_face(server.as_ref(), &state.own_name())
    };
    let speaking = move || state.live.call_phase().connected() && state.live.sending();
    view()
        .absolute()
        .left(px(-theme::DOCK_RING))
        .top(px(-theme::DOCK_RING))
        .p(px(theme::DOCK_RING))
        .rounded_full()
        .bg(move || colors().surface_rail)
        // The adjacent name is the keyboard and accessibility target.
        .focusable(false)
        .key_feedback()
        .accessibility_elements_hidden(true)
        .test_id("dock-avatar")
        .on_press(move || state.open_profile(Page::Identity))
        .child(avatar(face, theme::DOCK_AVATAR, speaking))
}

/// The capsule: the name, which opens settings, and under it the voice
/// line, then the bell. A press beside them opens settings too.
fn capsule(state: State, trigger: ElementRef) -> impl IntoElement {
    let name = move || shown_name(state);
    let shape = view()
        .absolute()
        .left(px(theme::DOCK_BAR_START))
        .right(px(0.0))
        .top(px(0.0))
        .h(px(theme::DOCK_BAR))
        .pr(px(theme::SPACE_3))
        .flex_row()
        .items_center();
    let shape = if fluent() {
        shape.rounded(px(theme::RADIUS_FLUENT))
    } else {
        shape.rounded_full()
    };
    floating(shape)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .pl(px(
                    theme::DOCK_AVATAR - theme::DOCK_BAR_START + theme::SPACE_6
                ))
                .justify_center()
                .gap(px(theme::SPACE_1))
                // The pointer's alone: the name is the stop and the
                // element that opens settings, and the voice line, a
                // button of its own, sits outside it, as AppKit exposes no
                // element inside a button.
                .focusable(false)
                .on_press(move || state.open_settings())
                .child(
                    view()
                        .flex_row()
                        .accessible(true)
                        .role(AccessibilityRole::Button)
                        .label(move || strings::spoken(&[&name(), strings::SETTINGS.get()]))
                        .tooltip(tip(strings::SETTINGS))
                        .test_id("settings")
                        .row_feedback()
                        .map(state.guide.anchor(howl_ui::onboarding::Target::Dock))
                        .on_press(move || state.open_settings())
                        .child(
                            text(name)
                                .font(theme::FONT_BODY_STRONG)
                                .text_color(move || {
                                    if state.own_name().is_empty() {
                                        colors().text_secondary
                                    } else {
                                        colors().text_primary
                                    }
                                })
                                .one_line()
                                .test_id("own-name")
                                .accessibility_elements_hidden(true),
                        ),
                )
                .child(voice_line(state)),
        )
        .child(bell(state, trigger))
}

/// Where the call is, in the accent, once online: its channel, then its
/// server. On the way, the state word. A press shows the call's server,
/// wherever the window was. One element to a screen reader: 已连接 and
/// where, with 回到通话 as what a press does.
fn voice_line(state: State) -> impl IntoElement {
    let call = move || state.live.call().map(|s| state.live.shown(s));
    let phase = move || Phase::of(call().as_ref());
    let place = move || {
        let Some(s) = call() else {
            return String::new();
        };
        let channel = s
            .room
            .as_ref()
            .and_then(scene::my_channel)
            .unwrap_or_default();
        strings::bar_place(channel, &s.label)
    };
    let spoken = move || call_spoken(state);
    let online = move || phase().connected();
    // The line's place stays without a call, so the name never moves.
    view().h(px(theme::FONT_META.line)).child(when(
        move || call().is_some(),
        move || {
            view()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_2))
                .min_w(px(0.0))
                .accessible(true)
                .role(AccessibilityRole::Button)
                .label(spoken)
                .hint(strings::BACK_TO_CALL)
                .tooltip(tip(strings::BACK_TO_CALL))
                .test_id("voice-line")
                .row_feedback()
                .on_press(move || state.back_to_call())
                .child(dynamic(move || {
                    let ink = if online() {
                        colors().accent_text
                    } else {
                        colors().text_secondary
                    };
                    icon("speaker", theme::ICON_XS, move || ink)
                }))
                .child(
                    text(move || {
                        if online() {
                            place()
                        } else {
                            phase().call_state().unwrap_or_default().get().to_owned()
                        }
                    })
                    .font(theme::FONT_META)
                    .text_color(move || {
                        if online() {
                            colors().accent_text
                        } else {
                            colors().text_secondary
                        }
                    })
                    .one_line()
                    .accessibility_elements_hidden(true),
                )
        },
    ))
}

/// The voice line as a screen reader says it: the state word, then
/// where; empty without a call.
fn call_spoken(state: State) -> String {
    let Some(s) = state.live.call().map(|s| state.live.shown(s)) else {
        return String::new();
    };
    let channel = (s.room.as_ref())
        .and_then(scene::my_channel)
        .unwrap_or_default();
    let word = Phase::of(Some(&s)).call_state().unwrap_or_default();
    strings::spoken(&[word.get(), &strings::call_place(channel, &s.label)])
}

/// The bell, with the count of notes not read on the badge.
fn bell(state: State, trigger: ElementRef) -> impl IntoElement {
    let unread = move || {
        state
            .live
            .inbox
            .with(|i| i.entries().iter().filter(|e| !e.read).count())
    };
    let label = move || {
        let n = unread();
        if n == 0 {
            strings::NOTIFICATIONS.get().to_owned()
        } else {
            strings::spoken(&[
                strings::NOTIFICATIONS.get(),
                &strings::unread_n(&strings::count(n)),
            ])
        }
    };
    look::bare_key(
        || "bell",
        || strings::NOTIFICATIONS,
        move || state.inbox_open.get(),
    )
    .label(label)
    .accessibility_state(move || AccessibilityState {
        expanded: Some(state.inbox_open.get()),
        ..AccessibilityState::default()
    })
    .element_ref(&trigger)
    .test_id("bell")
    .on_press(move || state.inbox_open.update(|o| *o = !*o))
    .child(when(
        move || unread() > 0,
        move || {
            view()
                .absolute()
                .top(px(-theme::SPACE_1))
                .right(px(-theme::SPACE_1))
                .min_w(px(theme::BADGE))
                .h(px(theme::BADGE))
                .px(px(theme::SPACE_2))
                .rounded_full()
                .items_center()
                .justify_center()
                .bg(move || colors().badge_bg)
                .test_id("bell-count")
                .map(|v| motion::enter(v, theme::SPACE_2, 0.65))
                .accessibility_elements_hidden(true)
                .child(
                    text(move || strings::count(unread()))
                        .font(theme::FONT_BADGE)
                        .tabular_nums()
                        .text_color(move || colors().badge_text),
                )
        },
    ))
}
