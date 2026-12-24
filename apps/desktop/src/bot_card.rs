//! A bot's card, which every place that shows a bot opens at the bot
//! pressed: who it is and whether its program is connected, what it
//! does, its commands, what it may read and do, who added it, and for an
//! online admin 管理扩展. A command fills the chat's field and sends
//! nothing.

use howl_ui::bot_card::{BotCard, CommandRow};
use howl_ui::core::{ServerKey, UserId};
use howl_ui::language::Word;
use howl_ui::motion::{Feedback, Presence};
use howl_ui::strings;
use howl_ui::theme::{self, colors};
use nsh_core::prelude::*;

use crate::controls::action_row;
use crate::look;
use crate::parts::{Typeset, blank, bot_badge, face, icon, name_line, sized_avatar};
use crate::popup::{self, Popover, Trigger};
use crate::state::{BotCardAt, State};

/// The card `at` holds, while the server shows the bot. `leave` closes
/// what holds the card, as a command or 管理扩展 goes on elsewhere.
pub fn popover(
    state: State,
    at: Signal<Option<BotCardAt>>,
    leave: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let shown = move || {
        at.get()
            .filter(|(server, id, _)| state.live.bot_card(*server, *id).is_some())
    };
    let visible = Presence::new(shown);
    each(
        move || visible.get().into_iter().collect::<Vec<_>>(),
        |(server, id, _)| (*server, *id),
        move |target, _| {
            let close = move || at.set(None);
            let card = move || {
                let (server, id, _) = target.get();
                state.live.bot_card(server, id)
            };
            let server = move || target.get_untracked().0;
            popup::popover(
                Popover::Bot,
                visible,
                Trigger::At(|(_, _, anchor)| anchor),
                close,
                move || card().map(|c| c.name).unwrap_or_default(),
                view()
                    .child(head(card))
                    .child(when(
                        move || card().is_some_and(|c| !c.commands.is_empty()),
                        move || {
                            commands(card, move |row: &CommandRow, id| {
                                let server = server();
                                close();
                                leave();
                                fill(state, server, id, &row.name);
                            })
                        },
                    ))
                    .child(when(
                        move || {
                            card().is_some_and(|c| !c.scopes.is_empty() || c.added_by.is_some())
                        },
                        move || scopes(card),
                    ))
                    .child(when(
                        move || card().is_some_and(|c| c.manage),
                        move || {
                            manage().on_press(move || {
                                let (server, id, _) = target.get_untracked();
                                close();
                                leave();
                                manage_extension(state, server, id);
                            })
                        },
                    )),
            )
        },
    )
}

/// The avatar with its dot, the name and 机器人, and what it does.
fn head(card: impl Fn() -> Option<BotCard> + Copy + 'static) -> View {
    let about = move || card().map(|c| c.about).unwrap_or_default();
    let online = move || card().is_some_and(|c| c.online);
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_6))
        .px(px(theme::SPACE_8))
        .pt(px(theme::SPACE_8))
        .pb(px(theme::SPACE_6))
        .accessible(true)
        .role(AccessibilityRole::Header)
        .label(move || {
            let name = card().map(|c| c.name).unwrap_or_default();
            let status = if online() {
                strings::ONLINE
            } else {
                strings::OFFLINE
            };
            strings::spoken(&[&name, strings::BOT.get(), status.get(), &about()])
        })
        .child(sized_avatar(
            move || {
                card().map_or_else(blank, |c| crate::parts::Face {
                    dot: c.dot(),
                    ..face(c.face)
                })
            },
            || theme::AVATAR_POPOVER,
            || false,
            move || colors().surface_popover,
        ))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(theme::SPACE_1))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(theme::SPACE_3))
                        .child(name_line(
                            move || card().map(|c| c.name).unwrap_or_default(),
                            || None,
                            false,
                            theme::FONT_PANE_TITLE,
                            move || colors().text_primary,
                            || FontWeight(theme::FONT_PANE_TITLE.weight),
                        ))
                        .child(bot_badge()),
                )
                .child(when(
                    move || !about().is_empty(),
                    move || {
                        text(about)
                            .font(theme::FONT_NOTE)
                            .text_color(move || colors().text_secondary)
                    },
                )),
        )
}

/// A part of the card under a separator that lists rows, as the volume
/// card's 管理 does.
fn rows_part() -> View {
    view()
        .px(px(theme::SPACE_3))
        .py(px(theme::SPACE_4))
        .border_t(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line)
}

fn part_title(title: Word) -> Text {
    text(title)
        .role(AccessibilityRole::Header)
        .font(theme::FONT_SECTION)
        .text_color(move || colors().text_tertiary)
}

/// 命令: each as `/name args`, the arguments fainter, with what it does
/// under it; a press fills it in.
fn commands(
    card: impl Fn() -> Option<BotCard> + Copy + 'static,
    pick: impl Fn(&CommandRow, UserId) + Copy + 'static,
) -> View {
    rows_part()
        .child(
            part_title(strings::COMMANDS)
                .px(px(theme::SPACE_5))
                .pt(px(theme::SPACE_1))
                .pb(px(theme::SPACE_3)),
        )
        .child(each(
            move || {
                card().map_or_else(Vec::new, |c| {
                    c.commands.into_iter().map(|r| (c.id, r)).collect()
                })
            },
            |(_, r)| r.name.clone(),
            move |row, _| {
                let get = move || row.get().1;
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_5))
                    .h(px(theme::ROW_COMMAND))
                    .px(px(theme::SPACE_5))
                    .rounded(px(look::radius_row()))
                    .row_feedback()
                    .role(AccessibilityRole::Button)
                    .label(move || get().spoken())
                    .focusable(true)
                    .test_id("bot-command")
                    .on_press(move || {
                        let (id, r) = row.get_untracked();
                        pick(&r, id);
                    })
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .accessibility_elements_hidden(true)
                            .child(
                                view()
                                    .flex_row()
                                    .items_baseline()
                                    .gap(px(theme::SPACE_2))
                                    .child(
                                        text(move || get().command())
                                            .font(theme::FONT_BODY_STRONG)
                                            .one_line(),
                                    )
                                    .child(
                                        text(move || get().args)
                                            .font(theme::FONT_BODY)
                                            .text_color(move || colors().text_tertiary)
                                            .one_line()
                                            .flex_shrink(1.0),
                                    ),
                            )
                            .child(when(
                                move || !get().about.is_empty(),
                                move || {
                                    text(move || get().about)
                                        .font(theme::FONT_META)
                                        .text_color(move || colors().text_secondary)
                                        .one_line()
                                },
                            )),
                    )
                    .child(icon("arrow-down-left", theme::ICON_MD, move || {
                        colors().text_secondary
                    }))
            },
        ))
}

/// 权限: what an admin lets it read and do, read only, then who added it.
fn scopes(card: impl Fn() -> Option<BotCard> + Copy + 'static) -> View {
    let words = move || card().map(|c| c.scopes).unwrap_or_default();
    let added_by = move || card().and_then(|c| c.added_by);
    view()
        .px(px(theme::SPACE_8))
        .pt(px(theme::SPACE_5))
        .pb(px(theme::SPACE_6))
        .border_t(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line)
        .child(when(
            move || !words().is_empty(),
            move || {
                view()
                    .child(part_title(strings::PERMISSIONS).pb(px(theme::SPACE_2)))
                    .child(each(
                        words,
                        |w| *w,
                        move |w, _| {
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(theme::SPACE_4))
                                .h(px(theme::ROW_SCOPE))
                                .child(icon("check", theme::ICON_SM, move || {
                                    colors().text_secondary
                                }))
                                .child(
                                    text(move || w.get().get())
                                        .font(theme::FONT_NOTE)
                                        .text_color(move || colors().text_secondary)
                                        .one_line(),
                                )
                        },
                    ))
            },
        ))
        .child(when(
            move || added_by().is_some(),
            move || {
                text(move || added_by().unwrap_or_default())
                    .font(theme::FONT_META)
                    .text_color(move || colors().text_tertiary)
                    .pt(px(theme::SPACE_4))
            },
        ))
}

/// 管理扩展, an online admin's way on to the extension's page.
fn manage() -> View {
    rows_part().child(action_row("sliders", strings::MANAGE_EXTENSION, false).test_id("bot-manage"))
}

/// A command row: the chat of the channel `server` shows takes
/// `/name ` in its field, with the caret after it, and shows. Nothing is
/// sent.
fn fill(state: State, server: ServerKey, bot: UserId, name: &str) {
    state.view(server);
    let Some(place) = untracked(|| state.conversation()) else {
        return;
    };
    state.live.fill_command(place, bot, name);
    state.chat_open.set(true);
    state.show_window();
}

/// 管理扩展: the server settings on 扩展, with the extension's page open.
fn manage_extension(state: State, server: ServerKey, id: UserId) {
    state.view(server);
    state.extension_asked.set(Some(id));
    state.server_settings_open.set(Some(server));
}
