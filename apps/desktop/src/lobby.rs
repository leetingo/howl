//! The stage outside a call. A saved server can ask for another invitation or renewed trust.
//! Adding another server keeps the current call in the dock.

use howl_ui::core::{Joined, ServerKey, typed_name};
use howl_ui::language::Word;
use howl_ui::live::{confirmed, core};
use howl_ui::scene::{self, Phase};
use howl_ui::strings;
use howl_ui::theme::{self, colors};
use nsh_core::prelude::*;

use crate::controls::Field;
use crate::parts::{Typeset, card_selected, card_tertiary, fluent, icon};
use crate::state::State;
use crate::volume::ask;
use howl_ui::motion::Feedback;

/// Whether the card offers 重新信任 instead of 加入: the saved server
/// shown answers with another key.
fn trusts_again(state: State) -> bool {
    scene::needs_trust(&state.live.phase())
}

/// 重新信任 under the card's name, once confirmed: the card stays until the
/// address answers, then shows the server saved under the new key, or why
/// it was not reached.
fn trust_again(state: State) {
    let Some(server) = state.server_untracked() else {
        return;
    };
    let typed = untracked(|| state.lobby.name.get());
    let global = untracked(|| state.live.global_name());
    let name = match typed_name(Some(&server), typed.as_deref(), &global) {
        Ok(name) => name,
        Err(problem) => return state.lobby.problem.set(Some(problem.line())),
    };
    confirmed(scene::trust_again_confirm(&server), ask, move || {
        let mut join = None;
        core(|c| join = Some(c.trust_again(&server, name)));
        state.live.address.set(join);
    });
}

/// Joins with what the card holds, as the core's card rule says, and
/// shows the server it joined; 重新信任 where the server's key changed.
/// Nothing while the last press still waits for its address.
pub fn join(state: State) {
    if untracked(|| waits(state)) {
        return;
    }
    if untracked(|| trusts_again(state)) {
        return trust_again(state);
    }
    let d = state.lobby;
    let shown = state.server_untracked();
    let global = untracked(|| state.live.global_name());
    let joined = untracked(|| {
        d.with_card(|card| {
            state
                .live
                .servers
                .with_untracked(|all| core(|c| c.join_card(all, shown.as_ref(), &global, card)))
        })
    });
    match joined {
        Some(Ok(Joined::Saved(key))) => state.show(Some(key)),
        Some(Ok(Joined::New(key))) => {
            // The window takes the server into view when the core first
            // lists it.
            state.show(None);
            state.live.adding.set(true);
            state.joining.set(Some(key));
        }
        Some(Ok(Joined::Address(join))) => {
            // As for an invite: the window takes the server into view
            // once the core saved it, also at the first launch.
            state.live.adding.set(true);
            state.live.address.set(Some(join));
        }
        Some(Err(problem)) => d.problem.set(Some(problem.line())),
        None => {}
    }
}

/// The form that adds a server, else the stage of the saved one, in the
/// middle of the stage.
pub fn own_card(state: State) -> impl IntoElement {
    view()
        .flex_1()
        .items_center()
        .justify_center()
        .p(px(theme::SPACE_12))
        .child(
            when(move || state.adds_server(), move || add_form(state))
                .otherwise(move || saved_stage(state)),
        )
}

/// 加入服务器: an icon block and the title, the fields under their
/// labels, why the last 加入 did nothing, and 加入.
fn add_form(state: State) -> impl IntoElement {
    let d = state.lobby;
    view()
        .w(px(theme::EMPTY_WIDTH))
        .gap(px(theme::SPACE_10))
        .child(
            view()
                .items_center()
                .gap(px(theme::SPACE_8))
                .child(
                    view()
                        .w(px(theme::EMPTY_BLOCK))
                        .h(px(theme::EMPTY_BLOCK))
                        .items_center()
                        .justify_center()
                        .rounded(px(theme::RADIUS_CARD))
                        .bg(card_selected)
                        .border(px(theme::SPACE_HAIRLINE))
                        .border_color(move || colors().line)
                        .child(icon("server", theme::ICON_EMPTY, move || {
                            colors().text_primary
                        })),
                )
                .child(
                    text(strings::JOIN_SERVER)
                        .font(theme::FONT_TITLE1)
                        .text_color(move || colors().text_primary)
                        .role(AccessibilityRole::Header),
                ),
        )
        .child(
            view()
                .gap(px(theme::SPACE_7))
                .child(labeled(
                    strings::INVITE_LINK,
                    field(state, d.addr, strings::SERVER_ADDRESS, "address"),
                ))
                .child(labeled(strings::NAME, name_field(state)))
                .child(labeled(
                    strings::SERVER_KEY,
                    field(state, d.key, strings::SERVER_KEY, "key"),
                ))
                .child(reason(state)),
        )
        .child(join_button(state).mt(px(theme::SPACE_4)))
}

/// A saved server this user is not in: a mark in a circle, the server's
/// name, then the card's fields and 加入.
fn saved_stage(state: State) -> impl IntoElement {
    let refused = move || matches!(state.live.phase(), Phase::Lobby(Some(_)));
    view()
        .w(px(theme::CARD_WIDTH))
        .items_center()
        .gap(px(theme::SPACE_7))
        .child(
            view()
                .w(px(theme::STAGE_MARK))
                .h(px(theme::STAGE_MARK))
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(move || {
                    if refused() {
                        colors().danger_soft
                    } else {
                        colors().fill_key
                    }
                })
                .accessibility_elements_hidden(true)
                .child(dynamic(move || {
                    if refused() {
                        icon("alert-triangle", theme::ICON_EMPTY, move || colors().danger)
                    } else {
                        icon("plug", theme::ICON_EMPTY, card_tertiary)
                    }
                })),
        )
        .child(
            text(move || state.live.server().map(|s| s.label).unwrap_or_default())
                .font(theme::FONT_TITLE2)
                .text_color(move || colors().text_primary)
                .text_center()
                .role(AccessibilityRole::Header),
        )
        .child(reason(state))
        .child(name_field(state))
        .child(when(
            move || scene::needs_invite(&state.live.phase()),
            move || field(state, state.lobby.addr, strings::PASTE_INVITE, "invite"),
        ))
        .child(join_button(state).mt(px(theme::SPACE_4)))
}

/// A field under its label.
fn labeled(label: Word, field: impl IntoElement) -> impl IntoElement {
    view()
        .gap(px(theme::SPACE_3))
        .child(
            text(label)
                .font(theme::FONT_CONTROL)
                .font_weight(theme::weight(theme::WEIGHT_STRONG))
                .text_color(move || colors().text_secondary)
                .accessibility_elements_hidden(true),
        )
        .child(field)
}

/// Why the user is not in: what the last 加入 lacked, why the address
/// added was not reached, else the server's refusal.
fn reason(state: State) -> impl IntoElement {
    when(
        move || line(state).is_some(),
        move || {
            text(move || line(state).unwrap_or_default())
                .font(theme::FONT_BODY)
                .text_color(move || colors().danger)
                .text_center()
                .role(AccessibilityRole::Text)
                .accessibility_live_region(|| nsh_core::LiveRegion::Polite)
                .test_id("reason")
        },
    )
}

/// The saved server whose card shows; `None` for the add form.
fn card(state: State) -> Option<ServerKey> {
    (!state.adds_server())
        .then(|| state.live.server().map(|s| s.key))
        .flatten()
}

/// The address this card asked for is still being dialed.
fn waits(state: State) -> bool {
    (state.live.address.get()).is_some_and(|a| a.waits_on(card(state)))
}

fn line(state: State) -> Option<String> {
    let unreached = (state.live.address.get()).and_then(|a| a.line_on(card(state)));
    let refused = match state.live.phase() {
        Phase::Lobby(Some(r)) => Some(scene::refusal_line(r)),
        _ => None,
    };
    (state.lobby.problem.get().or(unreached))
        .map(|w| w.get().to_owned())
        .or(refused)
}

/// 加入, the one primary button; 重新信任 where the key changed; 正在连接
/// while the address is dialed.
fn join_button(state: State) -> View {
    let label = move || {
        if waits(state) {
            strings::CONNECTING
        } else if trusts_again(state) {
            strings::TRUST_AGAIN
        } else {
            strings::JOIN
        }
    };
    view()
        .w_full()
        .h(px(theme::CONTROL_SIZE))
        .justify_center()
        .items_center()
        .rounded(px(if fluent() {
            theme::RADIUS_FLUENT_ROW
        } else {
            theme::CONTROL_SIZE / 2.0
        }))
        .key_feedback()
        .bg(move || colors().action)
        .role(AccessibilityRole::Button)
        .label(move || label().get())
        .disabled(move || waits(state))
        .test_id("join")
        .on_press(move || join(state))
        .child(
            text(move || label().get())
                .font(theme::FONT_BODY_STRONG)
                .text_color(move || colors().action_on),
        )
}

fn field(state: State, value: Signal<String>, label: Word, id: &'static str) -> impl IntoElement {
    theme::field()
        .auto_correct(false)
        .value(move || value.get())
        .on_change(move |v: &str| {
            value.set(v.to_owned());
            state.card_edited();
        })
        .readonly(move || waits(state))
        .on_submit(move |_: &str| join(state))
        .placeholder(label)
        .label(label)
        .test_id(id)
        .w_full()
        .field()
}

fn name_field(state: State) -> impl IntoElement {
    let d = state.lobby;
    theme::field()
        .auto_correct(false)
        .value(move || state.card_name())
        .on_change(move |v: &str| {
            d.name.set(Some(v.to_owned()));
            state.card_edited();
        })
        .readonly(move || waits(state))
        .on_submit(move |_: &str| join(state))
        .placeholder(strings::NAME)
        .label(strings::NAME)
        .test_id("name")
        .w_full()
        .field()
}
