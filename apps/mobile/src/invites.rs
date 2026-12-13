//! The invite links sheet: the shown server's invite links still open
//! that this user sees, the soonest to expire first, as the server answers
//! the ask the server menu makes; 撤销 ends one. A member sees their own,
//! an admin every one. 没有有效的邀请链接 once the server says there are
//! none.

use howl_ui::core::ServerKey;
use howl_ui::invite::InviteRow;
use howl_ui::live::core;
use howl_ui::motion::Feedback;
use howl_ui::strings;
use howl_ui::theme::{PHONE, SPACE_1, SPACE_2, SPACE_10, SPACE_12, colors};
use nsh_core::prelude::*;

use crate::look::label;
use crate::parts::{card, item};
use crate::state::State;

pub fn page(state: State, server: ServerKey) -> impl IntoElement {
    let l = &PHONE;
    let rows = move || -> Option<Vec<InviteRow>> {
        let shown = state.live.server().filter(|s| s.key == server)?;
        state.live.invite_rows(shown.key)
    };
    let none = move || rows().is_some_and(|r| r.is_empty());
    scroll().flex_1().child(
        view()
            .gap(px(SPACE_10))
            .pt(px(SPACE_2))
            .pb(px(SPACE_12))
            .child(when(none, move || {
                label(strings::NO_INVITES, l.row_title)
                    .self_center()
                    .pt(px(SPACE_12))
                    .text_color(move || colors().text_secondary)
                    .role(AccessibilityRole::Text)
            }))
            .child(when(
                move || rows().is_some_and(|r| !r.is_empty()),
                move || {
                    card(each(
                        move || rows().unwrap_or_default(),
                        |r| r.token,
                        move |r, at| row(server, r, at),
                    ))
                },
            )),
    )
}

/// An invite: its kind, who made it and when it expires, and 撤销.
fn row(server: ServerKey, row: ReadSignal<InviteRow>, at: ReadSignal<usize>) -> impl IntoElement {
    let l = &PHONE;
    let words = move || row.with(InviteRow::spoken);
    item(true)
        .border_t(move || px(if at.get() > 0 { l.hairline } else { 0.0 }))
        .border_color(move || colors().line)
        .test_id("invite-row")
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(SPACE_1))
                .role(AccessibilityRole::Text)
                .label(words)
                .child(label(move || row.with(|r| r.kind.get()), l.row_title).truncate())
                .child(
                    label(move || row.with(|r| r.detail.clone()), l.body)
                        .text_color(move || colors().text_secondary)
                        .accessibility_elements_hidden(true),
                ),
        )
        .child(
            view()
                .min_w(px(l.touch))
                .h(px(l.touch))
                .rounded_full()
                .items_center()
                .justify_center()
                .key_feedback()
                .role(AccessibilityRole::Button)
                .label(move || strings::spoken(&[strings::REVOKE.get(), &words()]))
                .on_press(move || {
                    let token = row.with_untracked(|r| r.token);
                    core(|c| c.revoke_invite(server, token));
                })
                .child(
                    label(strings::REVOKE, l.row_title)
                        .text_color(|| colors().action)
                        .accessibility_elements_hidden(true),
                ),
        )
}
