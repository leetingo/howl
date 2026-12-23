//! 通知, over the dock: who mentioned this user and who started to share,
//! newest first, under 今天, 昨天 or the date; 全部已读, while there is a
//! note, clears the dots. A share that runs offers 观看; a press on a
//! mention opens its chat, and one on a bot's avatar its card.

use howl_ui::core::{ServerKey, ShareId};
use howl_ui::drafts::Place;
use howl_ui::inbox::{Entry, NoteTarget, What};
use howl_ui::language::Word;
use howl_ui::motion::Feedback;
use howl_ui::scene;
use howl_ui::theme::{self, colors};
use howl_ui::widgets::a11y_disabled;
use howl_ui::{images, strings};
use nsh_core::overlay::OverlayAnchor;
use nsh_core::prelude::*;

use crate::look::{self, floating};
use crate::parts::{Typeset, avatar, bot_badge, face, fluent, icon};
use crate::state::{BotCardAt, State};

pub fn popover(state: State) -> View {
    // Inside the notes, so a press on the card leaves them open.
    let card = signal(None);
    let rows = move || {
        let now = state.live.now.get();
        (state.live.inbox.with(|i| i.grouped(now)).into_iter())
            .map(|(head, e)| (head, e.id))
            .collect::<Vec<_>>()
    };
    floating(
        view()
            .w(px(theme::INBOX_WIDTH))
            .max_h(px(theme::WINDOW_MIN_HEIGHT))
            .pt(px(theme::SPACE_3))
            .pb(px(theme::SPACE_4))
            .rounded(px(look::radius_float())),
    )
    .text_color(move || colors().text_primary)
    .role(AccessibilityRole::Dialog)
    .label(strings::NOTIFICATIONS)
    .test_id("inbox")
    .child(
        view()
            .h(px(theme::ROW_SETTING))
            .pl(px(theme::SPACE_8))
            .pr(px(theme::SPACE_4))
            .flex_row()
            .items_center()
            .justify_between()
            .child(
                text(strings::NOTIFICATIONS)
                    .font(theme::FONT_PANE_TITLE)
                    .font_weight(look::title_weight())
                    .role(AccessibilityRole::Header),
            )
            // Nothing to read with no note.
            .child(when(
                move || state.live.inbox.with(|i| !i.entries().is_empty()),
                move || read_all(state),
            )),
    )
    .child(scroll().flex_shrink(1.0).min_h(px(0.0)).child(each(
        rows,
        |(head, id)| (head.clone(), *id),
        move |row, _| {
            let (head, id) = row.get_untracked();
            view()
                .children(head.map(|h| {
                    text(h)
                        .font(theme::FONT_SECTION)
                        .text_color(move || colors().text_tertiary)
                        .px(px(theme::SPACE_8))
                        .pt(px(theme::SPACE_3))
                        .pb(px(theme::SPACE_1))
                        .role(AccessibilityRole::Header)
                }))
                .child(entry(state, id, card))
        },
    )))
    .child(crate::bot_card::popover(state, card, move || {
        state.dock_popover.set(None)
    }))
}

fn small_key(label: Word) -> View {
    let key = view()
        .h(px(theme::HIT_MIN))
        .px(px(theme::SPACE_5))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_3))
        .bg(move || colors().fill_key)
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(label);
    if fluent() {
        key.rounded(px(theme::RADIUS_FLUENT_ROW))
    } else {
        key.rounded_full()
    }
}

fn read_all(state: State) -> impl IntoElement {
    let unread = move || state.live.inbox.with(|i| i.unread());
    small_key(strings::READ_ALL)
        .disabled(move || !unread())
        .accessibility_state(move || a11y_disabled(!unread()))
        .test_id("read-all")
        .on_press(move || state.live.read_inbox(None))
        .child(
            text(strings::READ_ALL)
                .font(theme::FONT_CONTROL)
                .text_color(move || {
                    if unread() {
                        colors().text_primary
                    } else {
                        colors().text_tertiary
                    }
                })
                .accessibility_elements_hidden(true),
        )
}

/// Opens the place of `e` on its server, as a press on its system note
/// does: the server shows, and once it is online the call goes there and
/// this user to the channel.
fn open(state: State, e: &Entry) {
    state.live.read_inbox(Some(e.id));
    state.dock_popover.set(None);
    let place = Place {
        server: e.server,
        channel: e.channel_id,
    };
    state.show(Some(e.server));
    let target = e.target();
    if state.live.open_note(place, target) && target == NoteTarget::Chat {
        state.chat_open.set(true);
    }
}

fn watch(state: State, server: ServerKey, share: ShareId, e: &Entry) {
    state.watch_asked.set(Some((server, share)));
    open(state, e);
}

/// The avatar of the note's author: a bot's opens its card, with a
/// click or a right click; the rest of the row opens the note.
fn who_is(
    state: State,
    e: impl Fn() -> Option<Entry> + Copy + 'static,
    card: Signal<Option<BotCardAt>>,
    face: impl IntoElement,
) -> View {
    let v = view().child(face);
    let Some(entry) = untracked(e).filter(|e| e.bot) else {
        return v;
    };
    let at = element_ref();
    let open = move |anchor: Option<OverlayAnchor>| {
        let anchor = anchor.or_else(|| at.node().map(OverlayAnchor::Node));
        if let Some(anchor) = anchor {
            state.open_bot_card(card, entry.server, entry.who, anchor);
        }
    };
    v.element_ref(&at)
        .cursor_pointer()
        .role(AccessibilityRole::Button)
        .label(strings::spoken(&[&entry.name, strings::BOT.get()]))
        .focusable(true)
        .focus_ring()
        .test_id("note-bot")
        .on_press(move || open(None))
        .on_context_menu(move |ev: &ContextMenuEvent| {
            open(Some(OverlayAnchor::Point(ev.page_position)))
        })
}

fn entry(state: State, id: u64, card: Signal<Option<BotCardAt>>) -> impl IntoElement {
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
    let mention = move || e()?.what.text().map(str::to_owned);
    let who = move || {
        let Some(e) = e() else {
            return face(images::Face::default());
        };
        face(state.live.servers.with(|all| e.face(all)))
    };
    let name = move || e().map(|e| e.name).unwrap_or_default();
    let bot = move || e().is_some_and(|e| e.bot);
    let does = move || e().map(|e| e.does()).unwrap_or_default();
    let time = move || e().map(|e| scene::clock(e.at_ms)).unwrap_or_default();
    view()
        .py(px(theme::SPACE_4))
        .px(px(theme::SPACE_8))
        .flex_row()
        .items_start()
        .gap(px(theme::SPACE_5))
        .row_feedback()
        .role(AccessibilityRole::Button)
        .label(move || {
            e().map(|e| state.live.servers.with(|all| e.spoken(all)))
                .unwrap_or_default()
        })
        .test_id("note-row")
        .on_press(move || {
            if let Some(e) = untracked(e) {
                open(state, &e);
            }
        })
        .child(who_is(
            state,
            e,
            card,
            avatar(who, theme::AVATAR_INSPECTOR, || false),
        ))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(theme::SPACE_1))
                .child(
                    view()
                        .flex_row()
                        .items_baseline()
                        .accessibility_elements_hidden(true)
                        .gap(px(theme::SPACE_3))
                        .child(text(name).font(theme::FONT_BODY_STRONG).one_line())
                        .child(when(bot, bot_badge))
                        .child(text(move || does().get()).font(theme::FONT_BODY).flex_1())
                        .child(
                            text(time)
                                .font(theme::FONT_META)
                                .tabular_nums()
                                .text_color(move || colors().text_tertiary),
                        ),
                )
                .child(
                    text(place)
                        .font(theme::FONT_META)
                        .text_color(move || colors().text_secondary)
                        .one_line()
                        .accessibility_elements_hidden(true),
                )
                .child(when(
                    move || mention().is_some(),
                    move || {
                        text(move || mention().unwrap_or_default())
                            .font(theme::FONT_BODY)
                            .text_color(move || colors().text_body)
                            .accessibility_elements_hidden(true)
                    },
                ))
                .child(when(running, move || {
                    small_key(strings::WATCH)
                        .self_start()
                        .mt(px(theme::SPACE_3))
                        .label(move || {
                            strings::spoken(&[strings::WATCH.get(), &strings::live_of(&name())])
                        })
                        .test_id("note-watch")
                        .on_press(move || {
                            if let Some(e) = untracked(e)
                                && let What::Share(share, _) = e.what
                            {
                                watch(state, e.server, share, &e);
                            }
                        })
                        .child(icon("screen", theme::ICON_SM, move || {
                            colors().text_primary
                        }))
                        .child(
                            text(strings::WATCH)
                                .font(theme::FONT_CONTROL)
                                .text_color(move || colors().text_primary)
                                .accessibility_elements_hidden(true),
                        )
                })),
        )
        .child(
            view()
                .w(px(theme::SPACE_4))
                .pt(px(theme::SPACE_3))
                .child(when(unread, crate::parts::unread_dot)),
        )
}
