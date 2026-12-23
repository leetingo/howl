//! The server's extensions in the server settings window: their group on
//! 成员, which every member sees; the 扩展 page, an admin's, with 添加扩展;
//! and, for an admin, one extension's page in place of either, with a
//! switch for each permission to turn and approve. Anyone else's press on
//! an extension opens the bot's card.

use howl_ui::core::{ServerKey, UserId};
use howl_ui::extensions::{
    ExtensionButton, ExtensionRow, ExtensionSheet, ExtensionState, Made, ScopeRow, Scopes,
};
use howl_ui::live::core;
use howl_ui::motion::Feedback;
use howl_ui::theme::{self, colors};
use howl_ui::{images, strings};
use nsh_core::element::set_clipboard_text;
use nsh_core::overlay::OverlayAnchor;
use nsh_core::prelude::*;

use crate::controls::{
    Button, boxes, button, empty_note, form_row, group, section_header, separator, switch,
};
use crate::parts::{Typeset, avatar, bot_badge, face, icon, new_request_badge, spinner, tip};
use crate::state::{BotCardAt, State};
use crate::volume::ask;

fn shown_key(state: State) -> Option<ServerKey> {
    state.live.server().map(|s| s.key)
}

/// Asks the server for its extensions as a page that shows them opens;
/// the core asks again on each new session.
fn ask_list(state: State) {
    if let Some(key) = untracked(move || shown_key(state)) {
        core(|c| c.list_extensions(key));
    }
}

/// The rows, once the server listed them; `None` until then and on a
/// server that has no extensions.
fn rows(state: State) -> Option<Vec<ExtensionRow>> {
    let key = shown_key(state)?;
    state.live.extension_page(key).map(|p| p.rows)
}

/// The extensions under the members on 成员, apart from them; no group
/// while there are none.
pub fn members_group(state: State, open: Signal<Option<UserId>>) -> impl IntoElement {
    ask_list(state);
    let any = move || rows(state).is_some_and(|r| !r.is_empty());
    when(any, move || {
        view()
            .child(section_header(strings::EXTENSIONS, false))
            .child(list(state, open))
    })
}

/// 扩展: 添加扩展 and the extensions, 没有扩展 once the server says there
/// are none.
pub fn page(state: State, open: Signal<Option<UserId>>) -> impl IntoElement {
    ask_list(state);
    let add = move || {
        let key = shown_key(state);
        key.and_then(|k| state.live.extension_page(k))
            .is_some_and(|p| p.add)
    };
    boxes().child(when(add, move || add_link(state))).child(
        when(
            move || rows(state).is_some_and(|r| r.is_empty()),
            move || group().child(empty_note(strings::NO_EXTENSIONS)),
        )
        .otherwise(move || list(state, open)),
    )
}

fn list(state: State, open: Signal<Option<UserId>>) -> impl IntoElement {
    // The bot card a member's row opens, in this window. A command goes
    // on in the main window's chat.
    let card = signal(None);
    group()
        .child(each(
            move || rows(state).unwrap_or_default(),
            |r| r.id,
            move |r, at| {
                let first = move || at.get() == 0;
                view()
                    .child(when(move || !first(), separator))
                    .child(row(state, r, open, card))
            },
        ))
        .child(crate::bot_card::popover(state, card, move || {
            state.server_settings_open.set(false)
        }))
}

/// An extension: its face, dimmed while its program is offline, its name
/// and 机器人, an icon while an admin has something to decide or it is
/// disabled, and its version and state in the tooltip. For an admin a
/// press opens its page; for anyone else the line under the name says
/// what it does, and a press or a right click opens the bot's card.
fn row(
    state: State,
    row: ReadSignal<ExtensionRow>,
    open: Signal<Option<UserId>>,
    card: Signal<Option<BotCardAt>>,
) -> impl IntoElement {
    let at = element_ref();
    let manage = move || row.with(|r| r.manage);
    let press = move |anchor: Option<OverlayAnchor>| {
        let id = row.with_untracked(|r| r.id);
        if untracked(manage) {
            open.set(Some(id));
            return;
        }
        let anchor = anchor.or_else(|| at.node().map(OverlayAnchor::Node));
        if let (Some(key), Some(anchor)) = (untracked(move || shown_key(state)), anchor) {
            state.open_bot_card(card, key, id, anchor);
        }
    };
    let online = move || row.with(|r| r.online);
    let state_icon = move || {
        let s = row.with(|r| r.state);
        if s.asks_admin() {
            Some(("alert", colors().warning))
        } else if s == ExtensionState::Disabled {
            Some(("pause", colors().text_tertiary))
        } else {
            None
        }
    };
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_5))
        .min_h(px(theme::ROW_TWO_LINE))
        .px(px(theme::SPACE_8))
        .row_feedback()
        .role(AccessibilityRole::Button)
        .label(move || row.with(ExtensionRow::spoken))
        .tooltip(tip(move || row.with(ExtensionRow::detail)))
        .test_id("extension-row")
        .element_ref(&at)
        .on_press(move || press(None))
        .on_context_menu(move |e: &ContextMenuEvent| {
            if !untracked(manage) {
                press(Some(OverlayAnchor::Point(e.page_position)));
            }
        })
        .child(
            view()
                .opacity(move || theme::dimmed(!online()))
                .child(avatar(
                    move || face(row.with(images::extension_face)),
                    theme::AVATAR_INSPECTOR,
                    || false,
                )),
        )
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
                        .child(
                            text(move || row.with(|r| r.name.clone()))
                                .font(theme::FONT_BODY)
                                .text_color(move || {
                                    if online() {
                                        colors().text_primary
                                    } else {
                                        colors().text_secondary
                                    }
                                })
                                .one_line(),
                        )
                        .child(bot_badge()),
                )
                .child(when(
                    move || !manage(),
                    move || {
                        text(move || row.with(ExtensionRow::line))
                            .font(theme::FONT_META)
                            .text_color(move || colors().text_secondary)
                            .one_line()
                    },
                )),
        )
        .child(dynamic(move || {
            state_icon().map(|(name, color)| icon(name, theme::ICON_SM, move || color))
        }))
        // The page goes on in place; the card opens over the row.
        .child(when(manage, || {
            icon("chevron-right", theme::ICON_SM, move || {
                colors().text_tertiary
            })
        }))
}

/// 添加扩展, which makes a link for one extension; then the link with 复制
/// and what it is for, or why the server refused it. The link goes as the
/// page does: it works once.
fn add_link(state: State) -> impl IntoElement {
    cleanup(move || state.live.extension_link.set(None));
    let asked = move || {
        let asked = state.live.extension_link.get()?;
        (Some(asked.server) == shown_key(state)).then_some(asked)
    };
    let made = move || asked().map(|a| a.made);
    let link = move || match made() {
        Some(Made::Link(link)) => Some(link),
        _ => None,
    };
    let refused = move || matches!(made(), Some(Made::Refused(_)));
    let line = move || asked().and_then(|a| a.line());
    group()
        .child(form_row(
            text(strings::EXTENSION_LINK).font(theme::FONT_BODY),
            view()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_4))
                .child(when(
                    move || made() == Some(Made::Waiting),
                    || spinner(theme::ICON_SM),
                ))
                .child(
                    button(Button::Secondary, strings::ADD_EXTENSION).on_press(move || {
                        if let Some(key) = untracked(move || shown_key(state)) {
                            state.live.add_extension(key);
                        }
                    }),
                ),
        ))
        .child(when(
            move || link().is_some(),
            move || {
                view().child(separator()).child(form_row(
                    text(move || link().unwrap_or_default())
                        .font(theme::FONT_NOTE)
                        .text_color(move || colors().text_secondary)
                        .one_line()
                        .test_id("extension-link"),
                    button(Button::Secondary, strings::COPY).on_press(move || {
                        if let Some(link) = untracked(link) {
                            drop(set_clipboard_text(link));
                        }
                    }),
                ))
            },
        ))
        .child(when(
            move || line().is_some(),
            move || {
                text(move || line().unwrap_or_default().get())
                    .font(theme::FONT_NOTE)
                    .text_color(move || {
                        if refused() {
                            colors().danger
                        } else {
                            colors().text_secondary
                        }
                    })
                    .px(px(theme::SPACE_8))
                    .pb(px(theme::SPACE_5))
                    .test_id("extension-link-note")
            },
        ))
}

/// The page of the extension `id`: its face, name, version and state;
/// the name it asks for, and its key's fingerprint, which its runner
/// prints, with the whole key to copy; a switch for each permission it
/// asks for or holds, 新请求 on those asked for since an admin last
/// approved it; then an admin's buttons. An admin approved who turns a
/// switch changes the grant at once; else the switches wait for 批准.
/// Anyone else reads the switches.
pub fn sheet(state: State, id: UserId) -> impl IntoElement {
    let key = move || shown_key(state);
    let sheet = move || key().and_then(|k| state.live.extension_sheet(k, id));
    // What the user switched, and the sheet they switched it on.
    let draft = signal(None::<(ExtensionSheet, Scopes)>);
    let chosen = move || {
        let Some(now) = sheet() else {
            return Scopes::NONE;
        };
        match draft.get() {
            Some((was, mine)) => now.kept(&was, mine),
            None => now.chosen,
        }
    };
    let manage = move || sheet().is_some_and(|s| s.manage);
    let turn = move |scope: Scopes, on: bool| {
        let (Some(key), Some(sheet)) = (untracked(key), untracked(sheet)) else {
            return;
        };
        let next = ExtensionSheet::toggled(untracked(chosen), scope, on);
        core(|c| c.extension_switched(key, &sheet, next));
        draft.set(Some((sheet, next)));
    };
    let press = move |button: ExtensionButton| {
        let (Some(key), Some(sheet)) = (untracked(key), untracked(sheet)) else {
            return;
        };
        let chosen = untracked(chosen);
        state.live.extension_button(key, sheet, button, chosen, ask);
    };
    let row = move || sheet().map(|s| s.row);
    let scopes = move || sheet().map(|s| s.scopes).unwrap_or_default();
    let buttons = move || sheet().map(|s| s.buttons).unwrap_or_default();
    let online = move || row().is_some_and(|r| r.online);
    let new_name = move || sheet().and_then(|s| s.new_name);
    let fingerprint = move || sheet().map(|s| s.fingerprint).unwrap_or_default();
    boxes()
        .child(
            group().child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_5))
                    .min_h(px(theme::ROW_TWO_LINE))
                    .px(px(theme::SPACE_8))
                    .accessible(true)
                    .label(move || row().map(|r| r.spoken()).unwrap_or_default())
                    .test_id("extension-head")
                    .child(
                        view()
                            .opacity(move || theme::dimmed(!online()))
                            .child(avatar(
                                move || {
                                    face(
                                        row()
                                            .as_ref()
                                            .map(images::extension_face)
                                            .unwrap_or_default(),
                                    )
                                },
                                theme::AVATAR_INSPECTOR,
                                || false,
                            )),
                    )
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(theme::SPACE_3))
                                    .child(
                                        text(move || row().map(|r| r.name).unwrap_or_default())
                                            .font(theme::FONT_BODY)
                                            .one_line(),
                                    )
                                    .child(bot_badge()),
                            )
                            .child(
                                text(move || row().map(|r| r.detail()).unwrap_or_default())
                                    .font(theme::FONT_META)
                                    .text_color(move || colors().text_tertiary)
                                    .one_line(),
                            ),
                    ),
            ),
        )
        .child(
            group()
                .child(when(
                    move || new_name().is_some(),
                    move || {
                        view()
                            .child(form_row(
                                text(strings::NEW_NAME).font(theme::FONT_BODY),
                                text(move || new_name().unwrap_or_default())
                                    .font(theme::FONT_BODY)
                                    .one_line()
                                    .test_id("extension-new-name"),
                            ))
                            .child(separator())
                    },
                ))
                .child(form_row(
                    view()
                        .gap(px(theme::SPACE_1))
                        .child(text(strings::KEY_FINGERPRINT).font(theme::FONT_BODY))
                        .child(
                            text(fingerprint)
                                .font(theme::FONT_NOTE)
                                .tabular_nums()
                                .text_color(move || colors().text_secondary)
                                .test_id("extension-fingerprint"),
                        ),
                    button(Button::Secondary, strings::COPY_KEY).on_press(move || {
                        if let Some(sheet) = untracked(sheet) {
                            drop(set_clipboard_text(sheet.key));
                        }
                    }),
                )),
        )
        .child(when(
            move || !scopes().is_empty(),
            move || {
                view()
                    .child(section_header(strings::PERMISSIONS, true))
                    .child(group().child(each(
                        scopes,
                        |s| s.scope.0,
                        move |s, at| {
                            let first = move || at.get() == 0;
                            view()
                                .child(when(move || !first(), separator))
                                .child(scope_row(s, chosen, manage, turn))
                        },
                    )))
            },
        ))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(px(theme::SPACE_4))
                .child(each(
                    buttons,
                    |b| *b,
                    move |b, _| {
                        let b = b.get_untracked();
                        let kind = match b {
                            ExtensionButton::Approve => Button::Primary,
                            _ if b.is_danger() => Button::Destructive,
                            _ => Button::Secondary,
                        };
                        button(kind, b.label()).on_press(move || press(b))
                    },
                )),
        )
}

/// A permission and its switch; 新请求 after a new one.
fn scope_row(
    s: ReadSignal<ScopeRow>,
    chosen: impl Fn() -> Scopes + Copy + 'static,
    manage: impl Fn() -> bool + Copy + 'static,
    turn: impl Fn(Scopes, bool) + Copy + 'static,
) -> impl IntoElement {
    let scope = s.get_untracked().scope;
    let label = move || s.with(|s| s.label.get());
    form_row(
        view()
            .flex_row()
            .items_center()
            .gap(px(theme::SPACE_3))
            .child(text(label).font(theme::FONT_BODY).one_line())
            .child(when(move || s.with(|s| s.new), new_request_badge)),
        switch(
            label,
            move || chosen().contains(scope),
            move |on| turn(scope, on),
        )
        .disabled(move || !manage())
        .opacity(move || theme::dimmed(!manage())),
    )
}
