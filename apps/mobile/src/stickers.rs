//! Stickers: one in a message, the picker that stands in place of the
//! keyboard, and the server settings page of the server's set.

use std::rc::Rc;

use howl_ui::core::{ImgState, MAX_STICKERS, Message, ServerKey, Set, ShownSticker};
use howl_ui::drafts::Place;
use howl_ui::live::core;
use howl_ui::motion::{self, Feedback};
use howl_ui::scene::Phase;
use howl_ui::stickers::{self, Cell, Tab};
use howl_ui::strings;
use howl_ui::theme::{PHONE, SPACE_1, SPACE_2, SPACE_4, SPACE_7, colors, half, weight};
use howl_ui::widgets::{InView, a11y_selected};
use nsh_base::MenuButtonItem;
use nsh_core::LiveRegion;
use nsh_core::element::ListViewport;
use nsh_core::prelude::*;

use crate::look::{icon, ios, label, styled};
use crate::parts::{Tile, groups, menu_key, scrolled};
use crate::state::State;

/// The columns of the picker and of the settings page.
const COLUMNS: u32 = 4;

/// The settings page's row in the main one.
pub const TILE: Tile = Tile {
    glyph: "smile",
    fill: |c| c.icon_tile_orange,
};

/// A message's sticker, on the row itself, with no fill once its file is
/// here. It plays while its row is `in_view`.
pub fn message(get: impl Fn() -> Message + Copy + 'static, in_view: InView) -> impl IntoElement {
    let l = &PHONE;
    let shown = move || get().sticker;
    let shows = in_view.watch();
    let size = move || shown().map_or((0.0, 0.0), |s| stickers::message_box(&s));
    let gone = move || shown().is_some_and(|s| s.state == ImgState::Gone);
    view()
        .w(move || px(size().0))
        .max_w(relative(1.0))
        .h(move || px(size().1))
        .rounded(px(l.radius_media))
        .overflow_hidden()
        .items_center()
        .justify_center()
        .bg(move || {
            if here(shown()) {
                colors().clear
            } else {
                colors().surface_input
            }
        })
        .test_id("sticker")
        .child(stickers::art(shown, move || shows.get()))
        .child(when(gone, || {
            label(strings::STICKER_EXPIRED, PHONE.caption)
                .text_color(move || colors().text_secondary)
        }))
}

fn here(shown: Option<ShownSticker>) -> bool {
    shown.is_some_and(|s| matches!(s.state, ImgState::Ready(_)))
}

/// The conversation of the chat in view, while its server takes stickers and
/// shows online: a picker open on it stays through a drop the app hides.
fn place(state: State) -> Option<Place> {
    let takes = state.live.phase() == Phase::Online && state.live.sends_stickers();
    state.chat_place().filter(|_| takes)
}

/// The key in the field that puts the picker in place of the keyboard, and
/// the keyboard back. Not shown on a server that takes no stickers. It
/// stays, disabled, when the link drops, so that the field keeps its width.
pub fn key(state: State, field: ElementRef) -> impl IntoElement {
    let l = &PHONE;
    let open = state.stickers;
    let shows = move || open.with(Option::is_some);
    // The picker goes with the composer it is under, and with the
    // conversation it opened for: an admin may move this user meanwhile.
    cleanup(move || open.set(None));
    effect(move || {
        let now = place(state);
        if open.with(|at| at.is_some() && *at != now) {
            open.set(None);
        }
    });
    when(
        move || state.live.sends_stickers(),
        move || {
            view()
                .w(px(l.hit))
                .h(px(l.hit))
                .flex_none()
                .items_center()
                .justify_center()
                .rounded_full()
                .key_feedback()
                .role(AccessibilityRole::Button)
                .label(move || {
                    if shows() {
                        strings::KEYBOARD
                    } else {
                        strings::STICKERS
                    }
                    .get()
                })
                .test_id("stickers")
                .disabled(move || !state.live.online())
                .opacity(move || match state.live.phase() {
                    Phase::Online => 1.0,
                    _ => l.disabled,
                })
                .text_color(move || {
                    if shows() {
                        colors().text_primary
                    } else {
                        colors().text_secondary
                    }
                })
                .on_press(move || {
                    if untracked(shows) {
                        // The field closes the picker as it takes the focus.
                        field.focus();
                    } else {
                        open.set(untracked(|| place(state)));
                        dismiss_keyboard();
                    }
                })
                .child(icon("smile", l.icon_bar))
        },
    )
}

/// How high the picker is, to the screen's end: no higher than half the
/// screen, for a phone on its side.
pub fn height() -> f32 {
    let l = &PHONE;
    let end = safe_area().bottom.0;
    let whole = 2.0 * l.room_x + l.sticker_tabs + l.sticker_grid + end;
    whole.min(half(window().height.0))
}

/// The picker, in place of the keyboard while it is open: the server's
/// stickers and this user's own, one tab each. A tap on one sends it and
/// closes the picker; on one whose picture is not here yet, or while the
/// link is down, it does nothing.
pub fn panel(state: State) -> impl IntoElement {
    motion::arrange_on(move || state.stickers.with(Option::is_some));
    dynamic(move || state.stickers.get().map(|at| picker(state, at)))
}

fn picker(state: State, at: Place) -> View {
    let l = &PHONE;
    let server = at.server;
    let tab = state.sticker_tab;
    let set = move || tab.get().set(server);
    core(|c| c.open_stickers(server));
    if !ios() {
        on_back_press(move || {
            state.stickers.set(None);
            true
        });
    }
    let cells = computed(move || {
        let mine = tab.get() == Tab::Mine;
        stickers::cells(mine, state.live.stickers_in(set()))
    });
    let send: Rc<dyn Fn(ShownSticker)> = Rc::new(move |shown| {
        let goes = untracked(|| state.live.online() && place(state).as_ref() == Some(&at));
        if goes && state.live.send_sticker(&at, &shown) {
            state.stickers.set(None);
        }
    });
    view()
        .absolute()
        .inset_0()
        .px(px(l.room_x))
        .pt(px(l.room_x))
        .pb(move || px(safe_area().bottom.0))
        .bg(move || colors().surface_window)
        .border_t(px(l.hairline))
        .border_color(move || colors().line)
        .role(AccessibilityRole::Group)
        .label(strings::STICKERS)
        .test_id("sticker-picker")
        .child(tabs(state))
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .pt(px(SPACE_4))
                .child(
                    view()
                        .flex_1()
                        .min_h(px(0.0))
                        // Another set starts at its top.
                        .child(dynamic(move || {
                            tab.get();
                            let send = send.clone();
                            stickers::grid(
                                cells,
                                COLUMNS,
                                (l.sticker_cell, SPACE_2),
                                ListViewport::Own,
                                move |cell| picker_cell(state, cell, send.clone()),
                            )
                            .flex_1()
                        }))
                        .child(nothing(move || {
                            cells.with(|c| c.iter().all(|c| *c == Cell::Add))
                        })),
                )
                .child(under_way(state, set)),
        )
}

/// 服务器 and 我的, which share the width.
fn tabs(state: State) -> impl IntoElement {
    let l = &PHONE;
    let on = state.sticker_tab;
    let tab = move |t: Tab| {
        view()
            .flex_1()
            .items_center()
            .justify_center()
            .rounded(px(l.radius_media))
            .bg(move || {
                if on.get() == t {
                    colors().fill_thumb
                } else {
                    colors().clear
                }
            })
            .transition_colors()
            .duration(|| motion::duration(howl_ui::theme::DURATION_FAST))
            .role(AccessibilityRole::Tab)
            .label(t.label())
            .accessibility_state(move || a11y_selected(on.get() == t))
            .on_press(move || on.set(t))
            .child(
                label(t.label(), l.emphasis)
                    .font_weight(weight(l.medium))
                    .text_color(move || {
                        if on.get() == t {
                            colors().text_primary
                        } else {
                            colors().text_secondary
                        }
                    })
                    .accessibility_elements_hidden(true),
            )
    };
    view()
        .flex_row()
        .flex_none()
        .h(px(l.sticker_tabs))
        .gap(px(SPACE_1))
        .p(px(SPACE_1))
        .rounded(px(l.radius_media + SPACE_1))
        .bg(move || colors().fill_key)
        .role(AccessibilityRole::Tablist)
        .children(Tab::ALL.map(tab))
}

fn picker_cell(
    state: State,
    cell: Memo<Option<Cell>>,
    send: Rc<dyn Fn(ShownSticker)>,
) -> impl IntoElement {
    let l = &PHONE;
    let shown = move || cell.with(|c| c.as_ref().and_then(|c| c.sticker().cloned()));
    when(
        move || cell.with(|c| *c == Some(Cell::Add)),
        move || add_key(state, None),
    )
    .otherwise(move || {
        let mine = move || state.sticker_tab.get() == Tab::Mine;
        let send = send.clone();
        nsh_base::context_menu()
            .items(remove_items)
            .disabled(move || !mine())
            .on_select(move |_: &SharedString| remove(None, untracked(shown)))
            .trigger(
                view()
                    .h(px(l.sticker_cell))
                    .items_center()
                    .justify_center()
                    .rounded(px(l.radius_media))
                    .tile_feedback()
                    .role(AccessibilityRole::Button)
                    .label(move || cell.with(|c| Cell::label(c, strings::sticker_at)))
                    .test_id("sticker-cell")
                    .on_press(move || {
                        if let Some(shown) = untracked(shown) {
                            send(shown);
                        }
                    })
                    .child(framed(shown)),
            )
    })
}

/// The still picture of a sticker of a set, within its square.
fn framed(shown: impl Fn() -> Option<ShownSticker> + Copy + 'static) -> View {
    let l = &PHONE;
    let size = move || shown().map_or((0.0, 0.0), |s| stickers::fit(s.sticker, l.sticker_art));
    view()
        .w(move || px(size().0))
        .h(move || px(size().1))
        .rounded(px(l.radius_media))
        .bg(move || {
            if here(shown()) {
                colors().clear
            } else {
                colors().fill_pressed
            }
        })
        .child(stickers::art(shown, || false))
}

fn remove_items() -> Vec<MenuButtonItem> {
    vec![MenuButtonItem::new("remove", strings::REMOVE_STICKER.get()).destructive(true)]
}

fn remove(set: Set, shown: Option<ShownSticker>) {
    if let Some(shown) = shown {
        core(|c| c.remove_sticker(set, shown.sticker.hash));
    }
}

/// The dashed first place of a set. A tap asks where the images to add
/// come from.
fn add_key(state: State, set: Set) -> impl IntoElement {
    let l = &PHONE;
    let items = || {
        vec![
            MenuButtonItem::new("photos", strings::ATTACH_PHOTOS.get()),
            MenuButtonItem::new("files", strings::ATTACH_FILE.get()),
        ]
    };
    menu_key()
        .items(items)
        .accessibility_label(|| Some(strings::ADD_STICKERS.get().into()))
        .test_id("add-stickers")
        .on_select(move |choice: &SharedString| match &**choice {
            "photos" => state.live.pick_sticker_photos(set),
            _ => state.live.pick_sticker_files(set),
        })
        .child(
            view()
                .h(px(l.sticker_cell))
                .items_center()
                .justify_center()
                .rounded(px(l.radius_media))
                .border(px(l.hairline))
                .border_dashed()
                .border_color(move || colors().line_strong)
                .text_color(move || colors().text_secondary)
                .child(icon("plus", l.icon_bar)),
        )
}

/// 没有表情, over an empty set's grid.
fn nothing(empty: impl Fn() -> bool + 'static) -> impl IntoElement {
    when(empty, || {
        view()
            .absolute()
            .inset_0()
            .items_center()
            .justify_center()
            .pointer_events(PointerEvents::None)
            .child(
                label(strings::NO_STICKERS, PHONE.emphasis)
                    .text_color(move || colors().text_secondary),
            )
    })
}

/// Why not all the images chosen for the set join it, over how many have not
/// joined yet; nothing otherwise.
fn under_way(state: State, set: impl Fn() -> Set + Copy + 'static) -> impl IntoElement {
    let l = &PHONE;
    let refused = move || state.live.sticker_line(set());
    let left = move || state.live.adding_to(set());
    let why = move || {
        let sign = view()
            .text_color(move || colors().danger)
            .child(icon("alert", l.icon_small_key));
        line(sign, move || refused().unwrap_or_default()).test_id("sticker-line")
    };
    let adding = move || {
        let sign = view()
            .text_color(move || colors().text_secondary)
            .animate_spin()
            .child(icon("spinner", l.icon_small_key));
        let words = move || strings::adding_stickers(left());
        line(sign, words).test_id("stickers-left")
    };
    when(
        move || refused().is_some() || left() > 0,
        move || {
            view()
                .flex_none()
                .child(when(move || refused().is_some(), why))
                .child(when(move || left() > 0, adding))
        },
    )
}

fn line(sign: View, words: impl Fn() -> String + Copy + 'static) -> View {
    let l = &PHONE;
    view()
        .flex_row()
        .items_center()
        .gap(px(l.icon_text))
        .py(px(SPACE_4))
        .accessible(true)
        .label(words)
        .accessibility_live_region(|| LiveRegion::Polite)
        .child(sign)
        .child(
            label(words, l.footnote)
                .text_color(move || colors().text_secondary)
                .flex_1(),
        )
}

/// How many stickers the server's set holds, of the most it may.
pub fn held(state: State, server: ServerKey) -> String {
    let held = (state.live.stickers).with(|all| all.get(&Some(server)).map_or(0, Vec::len));
    strings::stickers_of(held, MAX_STICKERS)
}

/// The server's set, for its admins: how many it holds, the key that adds,
/// and each sticker, whose tap opens the menu that takes it out.
pub fn page_content(state: State, server: ServerKey) -> impl IntoElement {
    let l = &PHONE;
    core(|c| c.open_stickers(server));
    let set = move || Some(server);
    let cells = computed(move || stickers::cells(true, state.live.stickers_in(set())));
    scrolled(
        groups(state).child(
            view()
                .mx(px(styled(l.group_x, l.page)))
                .gap(px(SPACE_7))
                .child(
                    label(move || held(state, server), l.footnote)
                        .tabular_nums()
                        .text_color(move || colors().text_secondary)
                        .test_id("sticker-count"),
                )
                .child(under_way(state, set))
                .child(
                    stickers::grid(
                        cells,
                        COLUMNS,
                        (l.sticker_cell, SPACE_4),
                        ListViewport::Parent,
                        move |cell| page_cell(state, server, cell),
                    )
                    // The places have half a gap around them.
                    .mx(px(-half(SPACE_4))),
                ),
        ),
    )
}

fn page_cell(state: State, server: ServerKey, cell: Memo<Option<Cell>>) -> impl IntoElement {
    let l = &PHONE;
    let shown = move || cell.with(|c| c.as_ref().and_then(|c| c.sticker().cloned()));
    when(
        move || cell.with(|c| *c == Some(Cell::Add)),
        move || add_key(state, Some(server)),
    )
    .otherwise(move || {
        menu_key()
            .items(remove_items)
            .accessibility_label(move || {
                Some(cell.with(|c| Cell::label(c, strings::sticker_at)).into())
            })
            .test_id("sticker-tile")
            .on_select(move |_: &SharedString| remove(Some(server), untracked(shown)))
            .child(
                view()
                    .h(px(l.sticker_cell))
                    .items_center()
                    .justify_center()
                    .rounded(px(l.radius_media))
                    .bg(move || colors().surface_card)
                    .child(framed(shown)),
            )
    })
}
