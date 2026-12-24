//! The invite links window: the shown server's invite links still open
//! that this user sees, the soonest to expire first, each with 撤销. A
//! member sees their own, an admin every one.

use howl_ui::invite::InviteRow;
use howl_ui::live::core;
use howl_ui::strings;
use howl_ui::theme::{self, colors};
use nsh_core::desktop::WindowKind;
use nsh_core::element::desktop::{OpenChange, window};
use nsh_core::prelude::*;

use crate::controls::{Button, button, empty_note, group, separator};
use crate::parts::{Typeset, least_size};
use crate::state::State;

pub fn dialog(state: State) -> impl IntoElement {
    window()
        .id("invites")
        .kind(WindowKind::Dialog)
        .parent("main")
        .title(strings::INVITE_LINKS)
        .default_size(size(px(theme::INVITES_WIDTH), px(theme::INVITES_HEIGHT)))
        .attributes(least_size(
            theme::INVITES_MIN_WIDTH,
            theme::INVITES_MIN_HEIGHT,
        ))
        .open(move || state.invites_open.get().is_some())
        .on_open_change(move |e: &OpenChange| {
            if !e.open {
                state.invites_open.set(None);
            }
        })
        .content(move || content(state))
}

fn content(state: State) -> impl IntoElement {
    let rows = move || -> Option<Vec<InviteRow>> {
        let server = state.live.server()?;
        state.live.invite_rows(server.key)
    };
    scroll()
        .flex_1()
        .bg(move || colors().surface_window)
        .text_color(move || colors().text_primary)
        .child(
            view().p(px(theme::SPACE_12)).child(
                group().child(
                    when(
                        move || rows().is_some_and(|r| r.is_empty()),
                        || empty_note(strings::NO_INVITES),
                    )
                    .otherwise(move || {
                        each(
                            move || rows().unwrap_or_default(),
                            |r| r.token,
                            move |r, at| {
                                let first = move || at.get() == 0;
                                view()
                                    .child(when(move || !first(), separator))
                                    .child(row(state, r))
                            },
                        )
                    }),
                ),
            ),
        )
}

/// An invite: its kind, who made it and when it expires, and 撤销.
fn row(state: State, row: ReadSignal<InviteRow>) -> impl IntoElement {
    let spoken = move || row.with(InviteRow::spoken);
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_6))
        .min_h(px(theme::ROW_TWO_LINE))
        .px(px(theme::SPACE_8))
        .test_id("invite-row")
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(theme::SPACE_1))
                .accessible(true)
                .label(spoken)
                .child(
                    text(move || row.with(|r| r.kind.get()))
                        .font(theme::FONT_BODY)
                        .one_line(),
                )
                .child(
                    text(move || row.with(|r| r.detail.clone()))
                        .font(theme::FONT_NOTE)
                        .text_color(move || colors().text_secondary),
                ),
        )
        .child(
            button(Button::Secondary, strings::REVOKE).on_press(move || {
                let token = row.with_untracked(|r| r.token);
                if let Some(key) = state.server_untracked().map(|s| s.key) {
                    core(|c| c.revoke_invite(key, token));
                }
            }),
        )
}
