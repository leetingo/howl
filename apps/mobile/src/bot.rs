//! A bot's card, which every place that shows a bot opens: who it is,
//! what it does, its commands, each of which fills the chat's field, what
//! an admin lets it read and do, who added it, and 管理扩展 for an online
//! admin. Every rule and word comes from `howl_ui::bot_card`.

use howl_ui::bot_card::{BotCard, CommandRow};
use howl_ui::core::{ServerKey, UserId};
use howl_ui::language::Word;
use howl_ui::motion::Feedback;
use howl_ui::strings;
use howl_ui::theme::{PHONE, SPACE_1, SPACE_2, SPACE_7, colors, weight};
use nsh_core::element::NavPage;
use nsh_core::prelude::*;

use crate::look::{avatar_on, bot_tag, icon, ios, label};
use crate::parts::{Surface, card, footer, group, groups, item, scrolled};
use crate::state::State;

/// The bot's name, as its card shows it.
pub fn name(state: State, server: ServerKey, id: UserId) -> String {
    (state.live.bot_card(server, id))
        .map(|c| c.name)
        .unwrap_or_default()
}

/// The card's page, which a sheet presents or pushes. 管理扩展 shows
/// for an online admin while `manage` is given, and calls it.
pub fn page<M: Fn() + Copy + 'static>(
    state: State,
    server: ServerKey,
    id: UserId,
    manage: Option<M>,
) -> NavPage {
    crate::parts::page(
        "bot",
        move || name(state, server, id),
        Surface::Form,
        body(state, server, id, manage),
    )
    .header_title(title(state, server, id))
}

/// The header: the face with its dot while the bot is online, the name
/// and 机器人, which screen readers hear once, with 在线 or 离线.
fn title(state: State, server: ServerKey, id: UserId) -> AnyElement {
    let l = &PHONE;
    let card = computed(move || state.live.bot_card(server, id));
    let name = move || card.with(|c| c.as_ref().map(|c| c.name.clone()).unwrap_or_default());
    let online = move || card.with(|c| c.as_ref().is_some_and(|c| c.online));
    let presence = move || {
        if online() {
            strings::ONLINE
        } else {
            strings::OFFLINE
        }
    };
    view()
        .role(AccessibilityRole::Header)
        .label(move || strings::spoken(&[&name(), strings::BOT.get(), presence().get()]))
        .flex_row()
        .items_center()
        .gap(px(l.volume_title_gap))
        .child(avatar_on(
            || colors().surface_stage,
            move || card.with(|c| c.as_ref().map(|c| c.face.clone()).unwrap_or_default()),
            l.volume_avatar,
            || false,
            move || card.with(|c| c.as_ref().and_then(BotCard::dot)),
        ))
        .child(
            view()
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .flex_row()
                .items_center()
                .gap(px(l.tag_gap))
                .accessibility_elements_hidden(true)
                .child(
                    label(name, l.nav_title)
                        .font_weight(weight(l.bold))
                        .truncate()
                        .flex_shrink(1.0),
                )
                .child(bot_tag()),
        )
        .into_element()
}

/// What it does, its commands, what it may do, who added it, and
/// 管理扩展. Each part shows only while it has something to say.
fn body<M: Fn() + Copy + 'static>(
    state: State,
    server: ServerKey,
    id: UserId,
    manage: Option<M>,
) -> impl IntoElement {
    let l = &PHONE;
    state.live.bot_card_opens(server);
    let shown = computed(move || state.live.bot_card(server, id));
    let about = move || shown.with(|c| c.as_ref().map(|c| c.about.clone()).unwrap_or_default());
    let commands =
        move || shown.with(|c| c.as_ref().map(|c| c.commands.clone()).unwrap_or_default());
    let scopes = move || shown.with(|c| c.as_ref().map(|c| c.scopes.clone()).unwrap_or_default());
    let added_by = move || shown.with(|c| c.as_ref().and_then(|c| c.added_by.clone()));
    let manages = move || manage.is_some() && shown.with(|c| c.as_ref().is_some_and(|c| c.manage));
    scrolled(
        groups(state)
            .child(when(
                move || !about().is_empty(),
                move || {
                    card(
                        text(about)
                            .text_size(px(l.body))
                            .text_color(move || colors().text_body)
                            .px(px(l.item_x))
                            .py(px(SPACE_7))
                            .role(AccessibilityRole::Text),
                    )
                },
            ))
            .child(when(
                move || !commands().is_empty(),
                move || {
                    group(
                        strings::COMMANDS,
                        each(
                            commands,
                            |c| c.name.clone(),
                            move |c, at| command(state, server, id, c, at),
                        ),
                    )
                },
            ))
            .child(
                view()
                    .child(when(
                        move || !scopes().is_empty(),
                        move || group(strings::PERMISSIONS, each(scopes, |w| w.get(), scope)),
                    ))
                    .child(when(
                        move || added_by().is_some(),
                        move || {
                            footer(move || added_by().unwrap_or_default())
                                .text_color(move || colors().text_tertiary)
                                .role(AccessibilityRole::Text)
                        },
                    )),
            )
            .child(when(manages, move || {
                card(
                    item(true)
                        .row_feedback()
                        .role(AccessibilityRole::Button)
                        .label(strings::MANAGE_EXTENSION)
                        .test_id("manage-extension")
                        .on_press(move || {
                            if let Some(manage) = manage {
                                manage();
                            }
                        })
                        .child(
                            label(strings::MANAGE_EXTENSION, l.row_title)
                                .flex_1()
                                .accessibility_elements_hidden(true),
                        )
                        .when(ios(), |v| {
                            v.child(
                                view()
                                    .text_color(|| colors().text_tertiary)
                                    .child(icon("chevron-right", l.chevron)),
                            )
                        }),
                )
            })),
    )
}

/// A command: what to write, its arguments fainter, and what it does
/// under it. A tap fills it into the chat's field.
fn command(
    state: State,
    server: ServerKey,
    id: UserId,
    row: ReadSignal<CommandRow>,
    at: ReadSignal<usize>,
) -> impl IntoElement {
    let l = &PHONE;
    let args = move || row.with(|r| r.args.clone());
    let about = move || row.with(|r| r.about.clone());
    item(at.get_untracked() == 0)
        .min_h(px(l.bot_command))
        .row_feedback()
        .role(AccessibilityRole::Button)
        .label(move || row.with(CommandRow::spoken))
        .on_press(move || {
            let name = row.with_untracked(|r| r.name.clone());
            state.fill_command(server, id, &name);
        })
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(SPACE_1))
                .accessibility_elements_hidden(true)
                .child(
                    view()
                        .flex_row()
                        .items_baseline()
                        .gap(px(SPACE_2))
                        .child(
                            label(move || row.with(CommandRow::command), l.row_title)
                                .font_weight(weight(l.semibold)),
                        )
                        .child(when(
                            move || !args().is_empty(),
                            move || {
                                label(args, l.row_title)
                                    .text_color(move || colors().text_tertiary)
                                    .truncate()
                                    .flex_shrink(1.0)
                            },
                        )),
                )
                .child(when(
                    move || !about().is_empty(),
                    move || {
                        text(about)
                            .text_size(px(l.footnote))
                            .text_color(move || colors().text_secondary)
                    },
                )),
        )
        .child(
            view()
                .text_color(move || colors().action)
                .child(icon("arrow-down-left", l.icon_row)),
        )
}

/// A scope it holds, read-only, after a check.
fn scope(word: ReadSignal<Word>, at: ReadSignal<usize>) -> impl IntoElement {
    let l = &PHONE;
    item(at.get_untracked() == 0)
        .role(AccessibilityRole::Text)
        .label(move || word.get().get())
        .child(
            view()
                .text_color(move || colors().text_secondary)
                .child(icon("check", l.icon_row)),
        )
        .child(
            label(move || word.get().get(), l.row_title)
                .flex_1()
                .accessibility_elements_hidden(true),
        )
}
