//! The dock at the window's bottom left, over the rail and the column's
//! foot: this user's avatar over the left end of a capsule that holds the
//! name, the voice line while in a call's voice, and the bell. The name
//! opens settings; the avatar, with the status dot, opens the status
//! menu, or 个人资料 where no server knows a status; the voice line's signal
//! opens 网络 above it and its place shows the call's server; the bell
//! opens the notifications above it.

use howl_ui::icons;
use howl_ui::live::core;
use howl_ui::motion::{self, Feedback, Presence};
use howl_ui::scene::{self, Phase, Signal};
use howl_ui::strings;
use howl_ui::theme::{self, colors};
use nsh_core::AccessibilityValue;
use nsh_core::element::desktop::{MenuItem, popup_menu};
use nsh_core::overlay::{Align, Placement};
use nsh_core::prelude::*;

use crate::look::{self, floating};
use crate::parts::{Face, Typeset, avatar, base_ring, fluent, icon, sized_avatar, tip};
use crate::state::{DockPopover, Page, State};
use crate::{inbox, network};

/// Whether the tour's step that points at settings shows: once online,
/// before settings open, with nothing over the window.
pub fn guided(state: State) -> bool {
    state.guide.settings()
        && state.live.phase().connected()
        && !state.settings_open.get()
        && state.dock_popover.get().is_none()
        && state.live.viewed().is_none()
}

pub fn dock(state: State) -> View {
    let at = element_ref();
    let trigger = element_ref();
    let signal = element_ref();
    let bottom = if fluent() {
        theme::DOCK_BOTTOM_FLUENT
    } else {
        theme::DOCK_BOTTOM
    };
    state.mover.part(crate::drag::Part::Cover, at);
    view()
        .absolute()
        .left(px(theme::CARD_INSET))
        .bottom(px(bottom))
        .w(px(theme::DOCK_WIDTH))
        .h(px(theme::DOCK_BAR))
        .element_ref(&at)
        .test_id("own")
        .child(capsule(state, trigger, signal))
        .child(face(state))
        .child(notes(state, at, trigger, Placement::Top, Align::Start))
        .child(net(state, at, signal))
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
    let open = move || state.dock_popover.get() == Some(DockPopover::Inbox);
    over_dock(state, at, trigger, open, place, align, move || {
        inbox::popover(state)
    })
}

/// 网络, while there is a call to show it of.
fn net(state: State, at: ElementRef, trigger: ElementRef) -> impl IntoElement {
    // A call can end with no press outside, as when the server moves the
    // user out; the panel closes with it, or the next call opens it.
    effect(move || {
        let net = state.dock_popover.get_untracked() == Some(DockPopover::Network);
        if state.live.call().is_none() && net {
            state.dock_popover.set(None);
        }
    });
    let open = move || {
        state.dock_popover.get() == Some(DockPopover::Network) && state.live.call().is_some()
    };
    over_dock(
        state,
        at,
        trigger,
        open,
        Placement::Top,
        Align::Start,
        move || network::popover(state),
    )
}

/// A popover of the dock's, against `at`, opened by `trigger`; a press
/// outside or Escape closes it.
fn over_dock(
    state: State,
    at: ElementRef,
    trigger: ElementRef,
    open: impl Fn() -> bool + 'static,
    place: Placement,
    align: Align,
    content: impl Fn() -> View + 'static,
) -> impl IntoElement {
    let visible = Presence::while_open(open);
    when(
        move || visible.mounted(),
        move || {
            let layer = overlay()
                .anchor_content(&at)
                .offset(px(theme::SPACE_6))
                .on_press_outside(move |_: &Point<Points>| state.dock_popover.set(None))
                .on_cancel(move || state.dock_popover.set(None));
            look::popup(
                layer,
                visible,
                place,
                align,
                look::Trigger::Button(trigger),
                content(),
            )
        },
    )
}

/// Opens `which` over the dock, or closes it when it is open.
fn toggle(state: State, which: DockPopover) {
    state
        .dock_popover
        .update(|o| *o = (*o != Some(which)).then_some(which));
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
/// with the status dot others see, and the speaking ring while this
/// user's voice goes out.
fn face(state: State) -> impl IntoElement {
    let face = move || {
        let server = state.live.call().or_else(|| state.live.server());
        let server = server.map(|s| state.live.shown(s));
        let room = server.as_ref().and_then(|s| s.room.as_ref());
        let me = room.and_then(scene::me);
        Face {
            dot: me.and_then(scene::status_dot),
            ..state.my_face(server.as_ref(), &state.own_name())
        }
    };
    let speaking = move || state.live.call_phase().connected() && state.live.sending();
    let status = move || state.live.shows_status();
    view()
        .absolute()
        .left(px(-theme::DOCK_RING))
        .top(px(-theme::DOCK_RING))
        .p(px(theme::DOCK_RING))
        .rounded_full()
        .bg(base_ring)
        // Where no server knows a status, the adjacent name is the
        // keyboard and accessibility target.
        .focusable(status)
        .key_feedback()
        .accessible(status)
        .role(AccessibilityRole::Button)
        .label(strings::STATUS)
        .accessibility_value(move || {
            let word = state
                .live
                .settings
                .with(|s| scene::status_value(s.as_ref()));
            Some(AccessibilityValue {
                text: Some(word.get().into()),
                ..AccessibilityValue::default()
            })
        })
        .test_id("dock-avatar")
        .on_press(move || {
            if untracked(status) {
                status_menu(state);
            } else {
                state.open_profile(Page::Profile);
            }
        })
        .child(sized_avatar(
            face,
            || theme::DOCK_AVATAR,
            speaking,
            base_ring,
        ))
}

/// 在线, 暂离 and 请勿打扰, the user's choice checked, then the status
/// text's field and 个人资料.
fn status_menu(state: State) {
    let chosen = state
        .live
        .settings
        .with_untracked(|s| scene::status_choices(s.as_ref()));
    let mut items: Vec<_> = (chosen.into_iter())
        .map(|choice| {
            let item = MenuItem::new(choice.label.get()).checked(choice.chosen);
            let item = match choice.detail {
                Some(detail) => item.subtitle(detail.get()),
                None => item,
            };
            item.on_select(move || {
                core(|c| c.set_availability(choice.availability));
            })
        })
        .collect();
    items.push(MenuItem::separator());
    items.push(
        MenuItem::new(strings::SET_STATUS_TEXT.get()).on_select(move || {
            state.note_asked.set(true);
            state.open_settings_at(Page::Profile);
        }),
    );
    items.push(
        MenuItem::new(strings::PROFILE_MENU.get())
            .on_select(move || state.open_profile(Page::Profile)),
    );
    drop(popup_menu(items));
}

/// The capsule: the name, which opens settings, and under it the voice
/// line, then the bell. A press beside them opens settings too.
fn capsule(state: State, trigger: ElementRef, signal: ElementRef) -> impl IntoElement {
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
                .child(voice_line(state, signal)),
        )
        .child(bell(state, trigger))
}

/// Where the call is, in the accent, once online: the signal, then its
/// channel and its server; nothing out of its voice. On the way, the
/// state word. A press on the signal opens 网络; a press on the place
/// shows the call's server, wherever the window was. Two elements to a
/// screen reader: 网络详情 with the signal's label, and 已连接 and where,
/// with 回到通话 as what a press does.
fn voice_line(state: State, trigger: ElementRef) -> impl IntoElement {
    let call = move || state.voice_call();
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
    let ink = move || {
        if online() {
            colors().accent_text
        } else {
            colors().text_secondary
        }
    };
    let signal = move || call().map_or(Signal::Off, |s| Signal::of(&s));
    let open = move || state.dock_popover.get() == Some(DockPopover::Network);
    // The button overlaps the line's text row on every side but the
    // right, so its hit area grows while the line keeps its height.
    let pull = theme::half(theme::DOCK_SIGNAL - theme::FONT_META.line);
    // The line's place stays without a call, so the name never moves.
    view().h(px(theme::FONT_META.line)).child(when(
        move || call().is_some(),
        move || {
            view()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_1))
                .min_w(px(0.0))
                .child(
                    view()
                        .w(px(theme::DOCK_SIGNAL))
                        .h(px(theme::DOCK_SIGNAL))
                        .my(px(-pull))
                        .ml(px(-pull))
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded(px(theme::RADIUS_ROW))
                        .bg(move || {
                            if open() {
                                colors().fill_track
                            } else {
                                colors().fill_track.opacity(0.0)
                            }
                        })
                        .key_feedback()
                        .role(AccessibilityRole::Button)
                        .label(move || {
                            strings::spoken(&[strings::NETWORK_DETAILS.get(), &signal().label()])
                        })
                        .accessibility_state(move || AccessibilityState {
                            expanded: Some(open()),
                            ..AccessibilityState::default()
                        })
                        .tooltip(tip(move || signal().label()))
                        .element_ref(&trigger)
                        .test_id("signal")
                        .on_press(move || toggle(state, DockPopover::Network))
                        .child(icons::signal_glyph(signal, ink, theme::NET_GLYPH)),
                )
                .child(
                    view()
                        .min_w(px(0.0))
                        .flex_shrink(1.0)
                        .accessible(true)
                        .role(AccessibilityRole::Button)
                        .label(spoken)
                        .hint(strings::BACK_TO_CALL)
                        .tooltip(tip(strings::BACK_TO_CALL))
                        .test_id("voice-line")
                        .row_feedback()
                        .on_press(move || state.back_to_call())
                        .child(
                            text(move || {
                                if online() {
                                    place()
                                } else {
                                    phase().call_state().unwrap_or_default().get().to_owned()
                                }
                            })
                            .font(theme::FONT_META)
                            .text_color(ink)
                            .one_line()
                            .accessibility_elements_hidden(true),
                        ),
                )
        },
    ))
}

/// The voice line as a screen reader says it: the state word, then
/// where; empty without a call.
fn call_spoken(state: State) -> String {
    let Some(s) = state.voice_call() else {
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
    let open = move || state.dock_popover.get() == Some(DockPopover::Inbox);
    look::bare_key(|| "bell", || strings::NOTIFICATIONS, open)
        .label(label)
        .accessibility_state(move || AccessibilityState {
            expanded: Some(open()),
            ..AccessibilityState::default()
        })
        .element_ref(&trigger)
        .test_id("bell")
        .on_press(move || toggle(state, DockPopover::Inbox))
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
