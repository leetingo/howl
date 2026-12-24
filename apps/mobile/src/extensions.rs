//! The server's extensions, which every member sees and an admin manages:
//! the 扩展 page of the server settings, the members page's group of them,
//! the page of one extension, with a switch for each permission and its
//! buttons, and 添加扩展, which shows the link that registers one. Every
//! rule and word comes from `howl_ui::extensions`.

use howl_ui::core::{ServerKey, UserId};
use howl_ui::extensions::{
    ExtensionButton, ExtensionLinkAsk, ExtensionRow, ExtensionSwitches, Made, ScopeRow,
};
use howl_ui::images;
use howl_ui::motion::Feedback;
use howl_ui::strings;
use howl_ui::theme::{PHONE, SPACE_1, SPACE_12, colors};
use nsh_core::element::set_clipboard_text;
use nsh_core::prelude::*;

use crate::admin;
use crate::look::{MONO, avatar, dot, icon, label};
use crate::parts::{Surface, Tile, card, footer, group, groups, item, page, scrolled, toggle};
use crate::state::State;

/// A page pushed over the 扩展 page, or over the members page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Over {
    /// 添加扩展: the link it made.
    Add,
    /// One extension, for an admin.
    One(UserId),
    /// A bot's card, for anyone else.
    Card(UserId),
}

impl Over {
    /// What a press on `row` opens.
    fn of(row: &ExtensionRow) -> Over {
        if row.manage {
            Over::One(row.id)
        } else {
            Over::Card(row.id)
        }
    }
}

/// The 扩展 row's tile on the server settings page.
pub const TILE: Tile = Tile {
    glyph: "plug",
    fill: |c| c.icon_tile_blue,
};

/// The page `over` shows over the 扩展 page or the members page; `up`
/// goes back.
pub fn over_page(
    state: State,
    server: ServerKey,
    over: Over,
    up: impl Fn() + Copy + 'static,
) -> NavPage {
    match over {
        Over::Add => page(
            "add-extension",
            strings::ADD_EXTENSION,
            Surface::Form,
            add(state, server),
        ),
        Over::One(id) => {
            let name = move || {
                (state.live.extension_sheet(server, id))
                    .map(|s| s.row.name)
                    .unwrap_or_default()
            };
            page("extension", name, Surface::Form, one(state, server, id, up))
        }
        Over::Card(id) => crate::bot::page(state, server, id, None::<fn()>),
    }
    .on_dismiss(up)
}

/// 扩展: 添加扩展 for an admin, then every extension, those an admin has to
/// decide on first and marked so. 没有扩展 once the server says there are
/// none.
pub fn page_content(
    state: State,
    server: ServerKey,
    open: impl Fn(Over) + Copy + 'static,
) -> impl IntoElement {
    let l = &PHONE;
    let shown = move || state.live.extension_page(server);
    let adds = move || shown().is_some_and(|p| p.add);
    let rows = move || shown().map(|p| p.rows).unwrap_or_default();
    let none = move || shown().is_some_and(|p| p.rows.is_empty());
    scrolled(
        groups(state)
            .child(when(adds, move || {
                card(
                    item(true)
                        .row_feedback()
                        .role(AccessibilityRole::Button)
                        .label(strings::ADD_EXTENSION)
                        .test_id("add-extension")
                        .text_color(|| colors().action)
                        .on_press(move || open(Over::Add))
                        .child(icon("plus", l.icon_row))
                        .child(label(strings::ADD_EXTENSION, l.row_title).flex_1()),
                )
            }))
            .child(when(none, move || {
                label(strings::NO_EXTENSIONS, l.row_title)
                    .self_center()
                    .pt(px(SPACE_12))
                    .text_color(move || colors().text_secondary)
                    .role(AccessibilityRole::Text)
            }))
            .child(when(
                move || !rows().is_empty(),
                move || {
                    card(each(
                        rows,
                        |r| r.id,
                        move |r, at| {
                            row(r, at, true).on_press(move || open(r.with_untracked(Over::of)))
                        },
                    ))
                },
            )),
    )
}

/// The members page's 扩展 group, while the server has any: each row opens
/// its bot's card.
pub fn members_group(
    state: State,
    server: ServerKey,
    open: impl Fn(Over) + Copy + 'static,
) -> impl IntoElement {
    let rows = move || {
        (state.live.extension_page(server))
            .map(|p| p.rows)
            .unwrap_or_default()
    };
    when(
        move || !rows().is_empty(),
        move || {
            group(
                strings::EXTENSIONS,
                each(
                    rows,
                    |r| r.id,
                    move |r, at| {
                        row(r, at, false).on_press(move || open(r.with_untracked(Over::of)))
                    },
                ),
            )
        },
    )
}

/// An extension's row: its face, its name, and `ExtensionRow::line` under
/// it. On the 扩展 page, where an admin acts, a dot marks one with
/// something to decide.
fn row(row: ReadSignal<ExtensionRow>, at: ReadSignal<usize>, marked: bool) -> View {
    let l = &PHONE;
    let asks = move || marked && row.with(|r| r.state.asks_admin());
    view()
        .min_h(px(l.item))
        .flex_row()
        .items_center()
        .gap(px(l.member_gap))
        .px(px(l.item_x))
        .border_t(move || px(if at.get() > 0 { l.hairline } else { 0.0 }))
        .border_color(move || colors().line_strong)
        .row_feedback()
        .role(AccessibilityRole::Button)
        .label(move || row.with(ExtensionRow::spoken))
        .child(heading(move || row.get()))
        .child(when(asks, move || dot(l.unread_dot)))
        .when(crate::look::ios(), |v| {
            v.child(
                view()
                    .text_color(|| colors().text_tertiary)
                    .child(icon("chevron-right", l.chevron)),
            )
        })
}

/// The face, the name and the line under it, which screen readers hear
/// in the row's own label.
fn heading(row: impl Fn() -> ExtensionRow + Copy + 'static) -> impl IntoElement {
    let l = &PHONE;
    let face = move || images::extension_face(&row());
    view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(l.member_gap))
        .accessibility_elements_hidden(true)
        .child(avatar(face, l.avatar, || false, || None))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(SPACE_1))
                .child(label(move || row().name, l.row_title).truncate())
                .child(
                    label(move || row().line(), l.body)
                        .text_color(move || colors().text_secondary)
                        .truncate(),
                ),
        )
}

/// One extension's page: its row; the name it asks for, and its key's
/// fingerprint, which its runner prints, with the whole key to copy; a
/// switch for each permission it asks for or holds; and an admin's
/// buttons. Anyone else reads the switches. It goes back once the
/// extension is gone.
fn one(state: State, server: ServerKey, id: UserId, up: impl Fn() + Copy + 'static) -> AnyElement {
    let l = &PHONE;
    let sheet = move || state.live.extension_sheet(server, id);
    let switches = ExtensionSwitches::new(sheet);
    effect(move || {
        if sheet().is_none() {
            up();
        }
    });
    let Some(first) = untracked(sheet).map(|s| s.row) else {
        return view().into_element();
    };
    let shown = computed(move || sheet().map_or_else(|| first.clone(), |s| s.row));
    let new_name = move || sheet().and_then(|s| s.new_name);
    let fingerprint = move || sheet().map(|s| s.fingerprint).unwrap_or_default();
    let full_key = move || sheet().map(|s| s.key).unwrap_or_default();
    let scopes = move || sheet().map(|s| s.scopes).unwrap_or_default();
    let buttons = move || sheet().map(|s| s.buttons).unwrap_or_default();
    scrolled(
        groups(state)
            .child(card(
                view()
                    .min_h(px(l.item))
                    .flex_row()
                    .items_center()
                    .px(px(l.item_x))
                    .role(AccessibilityRole::Text)
                    .label(move || shown.with(ExtensionRow::spoken))
                    .child(heading(move || shown.get())),
            ))
            .child(when(
                move || new_name().is_some(),
                move || {
                    group(
                        strings::NEW_NAME,
                        item(true).child(
                            label(move || new_name().unwrap_or_default(), l.row_title)
                                .truncate()
                                .flex_1()
                                .role(AccessibilityRole::Text)
                                .test_id("extension-new-name"),
                        ),
                    )
                },
            ))
            .child(group(
                strings::KEY_FINGERPRINT,
                view()
                    .child(
                        item(true).child(
                            text(fingerprint)
                                .text_size(px(l.body))
                                .font_family(MONO)
                                .selectable(true)
                                .flex_1()
                                .role(AccessibilityRole::Text)
                                .test_id("extension-fingerprint"),
                        ),
                    )
                    .child(
                        item(false)
                            .row_feedback()
                            .role(AccessibilityRole::Button)
                            .label(strings::COPY_KEY)
                            .text_color(|| colors().action)
                            .on_press(move || {
                                haptic(Haptic::Selection);
                                drop(set_clipboard_text(full_key()));
                            })
                            .child(icon("copy", l.icon_row))
                            .child(
                                label(strings::COPY_KEY, l.row_title)
                                    .flex_1()
                                    .accessibility_elements_hidden(true),
                            ),
                    ),
            ))
            .child(when(
                move || !scopes().is_empty(),
                move || {
                    group(
                        strings::PERMISSIONS,
                        each(
                            scopes,
                            |s| s.scope,
                            move |s, at| scope_row(state, server, id, s, at, switches),
                        ),
                    )
                },
            ))
            .child(when(
                move || !buttons().is_empty(),
                move || {
                    card(each(
                        buttons,
                        |b| *b,
                        move |b, at| button(state, server, id, b.get_untracked(), at, switches),
                    ))
                },
            )),
    )
    .into_element()
}

/// A permission's switch, with 新请求 under its name while the extension
/// asks for it since an admin last approved it.
fn scope_row(
    state: State,
    server: ServerKey,
    id: UserId,
    scope: ReadSignal<ScopeRow>,
    at: ReadSignal<usize>,
    switches: ExtensionSwitches,
) -> impl IntoElement {
    let l = &PHONE;
    let s = scope.get_untracked();
    let manage = move || (state.live.extension_sheet(server, id)).is_some_and(|sheet| sheet.manage);
    let on = move || switches.chosen().contains(s.scope);
    item(true)
        .border_t(move || px(if at.get() > 0 { l.hairline } else { 0.0 }))
        .border_color(move || colors().line)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(SPACE_1))
                .accessibility_elements_hidden(true)
                .child(label(s.label, l.row_title).truncate())
                .child(when(
                    move || scope.with(|s| s.new),
                    move || label(strings::NEW_REQUEST, l.body).text_color(move || colors().action),
                )),
        )
        .child(
            toggle(s.label, on, move |turned| {
                state
                    .live
                    .extension_switch(server, switches, s.scope, turned)
            })
            .disabled(move || !manage())
            .opacity(move || if manage() { 1.0 } else { l.disabled }),
        )
}

/// A button of the page: 批准 with the switches as they stand, 停用, 启用,
/// or 移除扩展 once confirmed.
fn button(
    state: State,
    server: ServerKey,
    id: UserId,
    button: ExtensionButton,
    at: ReadSignal<usize>,
    switches: ExtensionSwitches,
) -> impl IntoElement {
    let l = &PHONE;
    item(true)
        .border_t(move || px(if at.get() > 0 { l.hairline } else { 0.0 }))
        .border_color(move || colors().line)
        .row_feedback()
        .role(AccessibilityRole::Button)
        .label(button.label())
        .text_color(move || {
            if button.is_danger() {
                colors().danger
            } else {
                colors().action
            }
        })
        .on_press(move || {
            let Some(sheet) = untracked(|| state.live.extension_sheet(server, id)) else {
                return;
            };
            let chosen = untracked(|| switches.chosen());
            (state.live).extension_button(server, sheet, button, chosen, admin::ask);
        })
        .child(
            label(button.label(), l.row_title)
                .flex_1()
                .accessibility_elements_hidden(true),
        )
}

/// 添加扩展: asks the server for a link as it opens, and shows it with
/// 复制 and what it is for, or why the server refused it. The link goes
/// as the page closes.
fn add(state: State, server: ServerKey) -> impl IntoElement {
    let l = &PHONE;
    state.live.add_extension(server);
    cleanup(move || state.live.extension_link.set(None));
    let asked =
        move || (state.live.extension_link.get()).filter(|a: &ExtensionLinkAsk| a.server == server);
    let link = move || match asked().map(|a| a.made) {
        Some(Made::Link(link)) => Some(link),
        _ => None,
    };
    let refused = move || {
        asked()
            .filter(|a| matches!(a.made, Made::Refused(_)))
            .and_then(|a| a.line())
    };
    scrolled(
        groups(state)
            .child(when(
                move || refused().is_some(),
                move || {
                    label(move || refused().unwrap_or_default().get(), l.body)
                        .text_color(move || colors().danger)
                        .px(px(l.group_heading_x))
                        .role(AccessibilityRole::Text)
                },
            ))
            .child(when(
                move || link().is_some(),
                move || {
                    let link = move || link().unwrap_or_default();
                    view()
                        .child(group(
                            strings::EXTENSION_LINK,
                            view()
                                .child(
                                    item(true).py(px(SPACE_1)).child(
                                        text(link)
                                            .text_size(px(l.body))
                                            .font_family(MONO)
                                            .selectable(true)
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .role(AccessibilityRole::Text)
                                            .test_id("extension-link"),
                                    ),
                                )
                                .child(
                                    item(false)
                                        .row_feedback()
                                        .role(AccessibilityRole::Button)
                                        .label(strings::COPY)
                                        .text_color(|| colors().action)
                                        .on_press(move || {
                                            haptic(Haptic::Selection);
                                            drop(set_clipboard_text(link()));
                                        })
                                        .child(icon("copy", l.icon_row))
                                        .child(
                                            label(strings::COPY, l.row_title)
                                                .flex_1()
                                                .accessibility_elements_hidden(true),
                                        ),
                                ),
                        ))
                        .child(footer(strings::EXTENSION_LINK_NOTE))
                },
            )),
    )
}
