//! 通知, pushed from the dock's bell: who mentioned this user and who
//! started to share, newest first, under 今天, 昨天 or the date, or 暂无通知
//! with none; 全部已读 clears the dots. A share that runs offers 观看; a
//! tap on a mention opens its chat.

use howl_ui::core::ShareId;
use howl_ui::inbox::{Entry, What};
use howl_ui::motion::Feedback;
use howl_ui::theme::{PHONE, SPACE_2, SPACE_3, SPACE_12, colors, weight};
use howl_ui::{images, strings};
use nsh_core::prelude::*;

use crate::look::{avatar, bot_tag, dot, icon, label, reach};
use crate::state::State;

/// The accessibility action of a bot's entry that opens its card.
const CARD: &str = "card";

pub fn page(state: State) -> impl IntoElement {
    let l = &PHONE;
    // Each day's heading, before its first entry.
    let rows = move || {
        let now = state.live.now.get();
        state.live.inbox.with(|i| i.grouped(now))
    };
    let unread = move || state.live.inbox.with(|i| i.unread());
    let page = crate::parts::side_page(
        state,
        crate::state::Side::Inbox,
        strings::NOTIFICATIONS,
        scroll().flex_1().child(
            view()
                .pb(move || px(crate::dock::room(state, crate::state::Page::Inbox)))
                .child(when(
                    move || state.live.inbox.with(|i| i.entries().is_empty()),
                    move || {
                        label(strings::NO_NOTIFICATIONS, l.row_title)
                            .self_center()
                            .pt(px(SPACE_12))
                            .text_color(move || colors().text_secondary)
                            .role(AccessibilityRole::Text)
                    },
                ))
                .child(each(
                    rows,
                    |(head, e)| (head.clone(), e.id),
                    move |row, _| {
                        let (head, e) = row.get_untracked();
                        view()
                            .children(head.map(|h| {
                                label(h.clone(), l.section_header)
                                    .font_weight(weight(PHONE.semibold))
                                    .text_color(move || colors().text_tertiary)
                                    .px(px(l.page))
                                    .pt(px(l.section_top))
                                    .pb(px(l.section_bottom))
                                    .role(AccessibilityRole::Header)
                            }))
                            .child(entry(state, e.id))
                    },
                )),
        ),
    );
    let read_all = move || state.live.read_inbox(None);
    crate::parts::word_key(page, || strings::READ_ALL, "read-all", unread, read_all)
}

/// Opens the place of `e` on its server by `Live::open_note`: its
/// channel, joined, and for a mention its chat page once this user is
/// there; the share to `watch` starts once it can, on its page over the
/// channel's. While its server is not online, it opens once it is, as a
/// pressed note does.
fn open(state: State, e: &Entry, watch: Option<ShareId>) {
    state.live.read_inbox(Some(e.id));
    let place = howl_ui::drafts::Place {
        server: e.server,
        channel: e.channel_id,
    };
    state.ask_watch(watch.map(|share| (e.server, share)));
    state.show_server(e.server);
    let target = e.target();
    if state.live.open_note(place, target) {
        state.open_note_page(&place, target);
    }
}

fn entry(state: State, id: u64) -> impl IntoElement {
    let l = &PHONE;
    let e = move || state.live.inbox.with(|i| i.entry(id));
    // 观看 only where this device may watch the share, as every app asks.
    let running = move || {
        let decodes = state.live.decodes.get();
        e().is_some_and(|e| state.live.servers.with(|all| e.watchable(all, decodes)))
    };
    let place = move || {
        e().map(|e| state.live.servers.with(|all| e.place(all)))
            .unwrap_or_default()
    };
    let unread = move || e().is_some_and(|e| !e.read);
    let mention = move || e()?.what.words();
    let face = move || {
        let Some(e) = e() else {
            return images::Face::default();
        };
        state.live.servers.with(|all| e.face(all))
    };
    let name = move || e().map(|e| e.name).unwrap_or_default();
    let bot = move || e().is_some_and(|e| e.bot);
    // A bot's face opens its card over its server, which comes into view
    // as a pressed entry's does; the row opens the message.
    let open_card = move || {
        let Some(e) = untracked(e).filter(|e| e.bot) else {
            return;
        };
        state.live.picked.set(Some(e.server));
        state.open_bot(e.server, e.who);
    };
    let does = move || e().map(|e| e.does()).unwrap_or_default();
    let time = move || {
        e().map(|e| howl_ui::scene::clock(e.at_ms))
            .unwrap_or_default()
    };
    view()
        .py(px(l.note_pad))
        .px(px(l.item_x))
        .flex_row()
        .items_start()
        .gap(px(l.row_gap))
        .row_feedback()
        .role(AccessibilityRole::Button)
        .label(move || {
            e().map(|e| state.live.servers.with(|all| e.spoken(all)))
                .unwrap_or_default()
        })
        // One element to a screen reader: the bot's face is its action.
        .accessibility_actions(move || {
            (bot().then(|| nsh_core::AccessibilityActionDef {
                name: CARD.into(),
                label: Some(strings::OPEN_BOT_CARD.get().into()),
            }))
            .into_iter()
            .collect::<Vec<_>>()
        })
        .on_accessibility_action(move |name: &str| {
            if name == CARD {
                open_card();
            }
        })
        .test_id("note-row")
        .on_press(move || {
            if let Some(e) = untracked(e) {
                open(state, &e, None);
            }
        })
        .child(
            view()
                .relative()
                .accessibility_elements_hidden(true)
                .child(
                    when(bot, move || {
                        view().test_id("note-bot").on_press(open_card).child(avatar(
                            face,
                            l.note_avatar,
                            || false,
                            || None,
                        ))
                    })
                    .otherwise(move || avatar(face, l.note_avatar, || false, || None)),
                )
                .child(
                    view()
                        .absolute()
                        .right(px(-SPACE_2))
                        .bottom(px(-SPACE_2))
                        .w(px(l.note_badge))
                        .h(px(l.note_badge))
                        .rounded_full()
                        .items_center()
                        .justify_center()
                        .bg(move || colors().surface_window)
                        .text_color(move || colors().text_control)
                        .child(when(
                            move || mention().is_some(),
                            move || icon("at", l.icon_tiny),
                        ))
                        .child(when(
                            move || mention().is_none(),
                            move || icon("screen", l.icon_tiny),
                        )),
                ),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(SPACE_2))
                .child(
                    view()
                        .flex_row()
                        .items_baseline()
                        .accessibility_elements_hidden(true)
                        .gap(px(SPACE_3))
                        .child(
                            label(name, l.name)
                                .font_weight(weight(PHONE.semibold))
                                .truncate()
                                .flex_shrink(1.0),
                        )
                        .child(when(bot, bot_tag))
                        .child(label(move || does().get(), l.name).flex_1())
                        .child(
                            label(time, l.caption)
                                .tabular_nums()
                                .text_color(move || colors().text_tertiary),
                        ),
                )
                .child(
                    label(place, l.caption)
                        .text_color(move || colors().text_secondary)
                        .truncate()
                        .accessibility_elements_hidden(true),
                )
                .child(when(
                    move || mention().is_some(),
                    move || {
                        text(move || mention().unwrap_or_default())
                            .text_size(px(l.body))
                            .text_color(move || colors().text_body)
                            .accessibility_elements_hidden(true)
                    },
                ))
                .child(when(running, move || {
                    view()
                        .self_start()
                        .mt(px(SPACE_3))
                        .h(px(l.note_button))
                        .px(px(l.note_button_pad))
                        .rounded_full()
                        .flex_row()
                        .items_center()
                        .gap(px(SPACE_3))
                        .bg(move || colors().fill_control)
                        .text_color(move || colors().text_control)
                        .hit_slop(reach(l.note_button))
                        .role(AccessibilityRole::Button)
                        .label(move || {
                            strings::spoken(&[strings::WATCH.get(), &strings::live_of(&name())])
                        })
                        .key_feedback()
                        .test_id("note-watch")
                        .on_press(move || {
                            if let Some(e) = untracked(e)
                                && let What::Share(share, _) = e.what
                            {
                                open(state, &e, Some(share));
                            }
                        })
                        .child(icon("screen", l.icon_tiny))
                        .child(label(strings::WATCH, l.body).font_weight(weight(PHONE.semibold)))
                })),
        )
        .child(
            view()
                .w(px(l.unread_dot))
                .pt(px(SPACE_3))
                .child(when(unread, move || dot(l.unread_dot))),
        )
}
