//! Stickers: one in a message, the picker its key in the field opens, and
//! the server settings page of the server's set.

use howl_ui::core::{ImgState, MAX_STICKERS, Message, ServerKey, Set, ShownSticker};
use howl_ui::live::{Shell, core};
use howl_ui::motion::{self, Feedback, Presence};
use howl_ui::stickers::{self, Cell, Tab};
use howl_ui::strings;
use howl_ui::theme::{self, colors};
use howl_ui::widgets::a11y_expanded;
use nsh_core::LiveRegion;
use nsh_core::element::ListViewport;
use nsh_core::element::desktop::{MenuItem, popup_menu_at};
use nsh_core::overlay::{Align, Placement};
use nsh_core::prelude::*;

use crate::controls::{Segments, popover, segmented};
use crate::look;
use crate::parts::{Typeset, card_tertiary, fluent, icon, spinner, tip};
use crate::state::State;

/// The columns of the picker, and of the settings page.
const PICKER_COLUMNS: u32 = 4;
const PAGE_COLUMNS: u32 = 5;

/// A message's sticker, on the row itself, with no fill once its file is
/// here. Its row's label says it.
pub fn message(get: impl Fn() -> Message + Copy + 'static) -> impl IntoElement {
    let shown = move || get().sticker;
    let size = move || shown().map_or((0.0, 0.0), |s| stickers::message_box(&s));
    let gone = move || shown().is_some_and(|s| s.state == ImgState::Gone);
    let here = move || shown().is_some_and(|s| matches!(s.state, ImgState::Ready(_)));
    view()
        .w(move || px(size().0))
        .h(move || px(size().1))
        .mt(px(theme::SPACE_1))
        .items_center()
        .justify_center()
        .overflow_hidden()
        .rounded(px(theme::RADIUS_CONTROL))
        .bg(move || {
            if here() {
                colors().clear
            } else {
                colors().surface_input
            }
        })
        .accessibility_elements_hidden(true)
        .test_id("sticker")
        .child(stickers::art(shown, || true))
        .child(when(gone, || {
            text(strings::STICKER_EXPIRED)
                .font(theme::FONT_META)
                .text_color(card_tertiary)
        }))
}

/// The key at the end of the field that opens the picker over it, while
/// the server in view takes stickers. It stays, disabled, when the link
/// drops, so that the field keeps its width.
pub fn key(state: State) -> impl IntoElement {
    let server = computed(move || Shell::chat_shown(state).filter(|_| state.live.sends_stickers()));
    // Made again for another server, so that the picker closes with the one
    // it opened for.
    dynamic(move || server.get().map(|server| server_key(state, server)))
}

fn server_key(state: State, server: ServerKey) -> impl IntoElement {
    let open = signal(false);
    let at = element_ref();
    let visible = Presence::while_open(move || open.get());
    effect(move || {
        if !state.live.online() {
            open.set(false);
        }
    });
    view()
        .w(px(theme::HIT_MIN))
        .h(px(theme::HIT_MIN))
        .mr(px(-theme::SPACE_3))
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(if fluent() {
            theme::RADIUS_CONTROL
        } else {
            theme::half(theme::HIT_MIN)
        }))
        .bg(move || {
            if open.get() {
                colors().fill_key
            } else {
                colors().clear
            }
        })
        .key_feedback()
        .hover(move |s| s.bg(colors().fill_pressed))
        .role(AccessibilityRole::Button)
        .label(strings::STICKERS)
        .tooltip(tip(strings::STICKERS))
        .accessibility_state(move || a11y_expanded(open.get()))
        .test_id("stickers")
        .disabled(move || !state.live.online())
        .element_ref(&at)
        .on_press(move || open.update(|o| *o = !*o))
        .child(icon("smile", theme::ICON_MD, move || colors().text_primary))
        .child(when(
            move || visible.mounted(),
            move || {
                let layer = overlay()
                    .anchor_content(&at)
                    .offset(px(theme::SPACE_6))
                    .on_press_outside(move |_: &Point<Points>| open.set(false))
                    .on_cancel(move || open.set(false));
                look::popup(
                    layer,
                    visible,
                    Placement::Top,
                    Align::End,
                    look::Trigger::Button(at),
                    picker(state, server, open),
                )
            },
        ))
}

/// The server's stickers and this user's own, one tab each. A press on one
/// sends it and closes the picker.
fn picker(state: State, server: ServerKey, open: Signal<bool>) -> View {
    let tab = state.sticker_tab;
    let set = move || tab.get().set(server);
    core(|c| c.open_stickers(server));
    let cells =
        computed(move || stickers::cells(tab.get() == Tab::Mine, state.live.stickers_in(set())));
    let send = move |shown: ShownSticker| {
        if let Some(at) = untracked(|| state.conversation().filter(|_| state.live.online())) {
            state.live.send_sticker(&at, shown.sticker);
        }
        open.set(false);
    };
    popover(theme::STICKER_PICKER)
        .p(px(theme::SPACE_5))
        .gap(px(theme::SPACE_4))
        .role(AccessibilityRole::Dialog)
        .label(strings::STICKERS)
        .child(segmented(
            Segments::Wide,
            strings::STICKERS,
            Tab::ALL,
            Tab::label,
            move || tab.get(),
            move |t| tab.set(t),
        ))
        .child(
            view()
                .h(px(theme::STICKER_GRID))
                .child(
                    view()
                        .flex_1()
                        .min_h(px(0.0))
                        // Another set starts at its top.
                        .child(dynamic(move || {
                            tab.get();
                            stickers::grid(
                                cells,
                                PICKER_COLUMNS,
                                (theme::STICKER_CELL, theme::SPACE_2),
                                ListViewport::Own,
                                move |cell| picker_cell(state, cell, send),
                            )
                            .flex_1()
                            .test_id("sticker-grid")
                        }))
                        .child(nothing(move || {
                            cells.with(|c| c.iter().all(|c| *c == Cell::Add))
                        })),
                )
                .child(under_way(state, set)),
        )
}

fn picker_cell(
    state: State,
    cell: Memo<Option<Cell>>,
    send: impl Fn(ShownSticker) + Copy + 'static,
) -> impl IntoElement {
    let shown = move || cell.with(|c| c.as_ref().and_then(|c| c.sticker().cloned()));
    let pointed = signal(false);
    when(
        move || cell.with(|c| *c == Some(Cell::Add)),
        move || add_key(state, || None, false),
    )
    .otherwise(move || {
        view()
            .flex_1()
            .items_center()
            .justify_center()
            .rounded(px(theme::RADIUS_WINDOW))
            .tile_feedback()
            .hover(move |s| s.bg(colors().fill_pressed))
            .on_mouse_enter(move |_: &MouseEvent| pointed.set(true))
            .on_mouse_leave(move |_: &MouseEvent| pointed.set(false))
            .role(AccessibilityRole::Button)
            .label(strings::STICKER)
            .test_id("sticker-cell")
            .on_press(move || {
                if let Some(shown) = untracked(shown) {
                    send(shown);
                }
            })
            .on_context_menu(move |e: &ContextMenuEvent| {
                let mine = untracked(|| state.sticker_tab.get()) == Tab::Mine;
                if let Some(shown) = untracked(shown).filter(|_| mine) {
                    remove_menu(None, shown, e.page_position);
                }
            })
            .child(framed(shown, theme::STICKER_ART, move || pointed.get()))
    })
}

/// The picture of a sticker of a set, within a square of `side`.
fn framed(
    shown: impl Fn() -> Option<ShownSticker> + Copy + 'static,
    side: f32,
    plays: impl Fn() -> bool + 'static,
) -> View {
    let here = move || shown().is_some_and(|s| matches!(s.state, ImgState::Ready(_)));
    let size = move || shown().map_or((0.0, 0.0), |s| stickers::fit(s.sticker, side));
    view()
        .w(move || px(size().0))
        .h(move || px(size().1))
        .rounded(px(theme::RADIUS_CONTROL))
        .bg(move || {
            if here() {
                colors().clear
            } else {
                colors().fill_pressed
            }
        })
        .child(stickers::art(shown, plays))
}

fn remove_menu(set: Set, shown: ShownSticker, at: Point<Points>) {
    let remove = MenuItem::new(strings::REMOVE_STICKER.get())
        .destructive(true)
        .on_select(move || remove(set, &shown));
    drop(popup_menu_at(vec![remove], at));
}

fn remove(set: Set, shown: &ShownSticker) {
    core(|c| c.remove_sticker(set, shown.sticker.hash));
}

/// The dashed first place of a set, whose press picks files to add to it.
fn add_key(state: State, set: impl Fn() -> Set + 'static, named: bool) -> View {
    let ink = move || colors().text_secondary;
    view()
        .flex_1()
        .items_center()
        .justify_center()
        .gap(px(theme::SPACE_3))
        .rounded(px(theme::RADIUS_WINDOW))
        .border(px(theme::SPACE_HAIRLINE))
        .border_dashed()
        .border_color(move || colors().line_strong)
        .tile_feedback()
        .hover(move |s| s.bg(colors().fill_pressed))
        .role(AccessibilityRole::Button)
        .label(strings::ADD_STICKERS)
        .test_id("add-stickers")
        .on_press(move || state.live.pick_sticker_files(untracked(&set)))
        .child(icon("plus", theme::ICON_LG, ink))
        .children(named.then(|| {
            text(strings::ADD_STICKERS)
                .font(theme::FONT_NOTE)
                .text_color(ink)
                .accessibility_elements_hidden(true)
        }))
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
                text(strings::NO_STICKERS)
                    .font(theme::FONT_BODY)
                    .text_color(move || colors().text_secondary),
            )
    })
}

/// How many images are still to join the set, then why the last one did
/// not; nothing otherwise.
fn under_way(state: State, set: impl Fn() -> Set + Copy + 'static) -> impl IntoElement {
    let left = move || state.live.adding_to(set());
    let refused = move || state.live.sticker_line(set());
    let words = move || match (refused(), left()) {
        (Some(why), _) => why.get().to_owned(),
        (None, 0) => String::new(),
        (None, left) => strings::adding_stickers(left),
    };
    when(
        move || refused().is_some() || left() > 0,
        move || {
            view()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(theme::SPACE_3))
                .min_h(px(theme::HIT_MIN))
                .px(px(theme::SPACE_1))
                .accessible(true)
                .label(words)
                .accessibility_live_region(|| LiveRegion::Polite)
                .test_id("sticker-line")
                .child(
                    when(
                        move || refused().is_some(),
                        || icon("alert", theme::ICON_SM, move || colors().danger),
                    )
                    .otherwise(|| spinner(theme::ICON_SM)),
                )
                .child(
                    text(words)
                        .font(theme::FONT_NOTE)
                        .text_color(move || colors().text_secondary)
                        .flex_1(),
                )
        },
    )
}

/// How many stickers the server's set holds, of the most it may.
pub fn held(state: State, server: ServerKey) -> String {
    let held = (state.live.stickers).with(|all| all.get(&Some(server)).map_or(0, Vec::len));
    strings::stickers_of(held, MAX_STICKERS)
}

/// The server's set, for its admins: the key that adds, then each sticker
/// with the key that takes it out while the pointer is on it.
pub fn page(state: State, server: ServerKey) -> impl IntoElement {
    core(|c| c.open_stickers(server));
    let set = move || Some(server);
    let cells = computed(move || stickers::cells(true, state.live.stickers_in(set())));
    view()
        .gap(px(theme::SPACE_4))
        .child(under_way(state, set))
        .child(
            // The places have half a gap around them.
            view().m(px(-theme::half(theme::SPACE_5))).child(
                stickers::grid(
                    cells,
                    PAGE_COLUMNS,
                    (theme::STICKER_TILE, theme::SPACE_5),
                    ListViewport::Parent,
                    move |cell| page_cell(state, server, cell),
                )
                .test_id("sticker-set"),
            ),
        )
}

fn page_cell(state: State, server: ServerKey, cell: Memo<Option<Cell>>) -> impl IntoElement {
    let shown = move || cell.with(|c| c.as_ref().and_then(|c| c.sticker().cloned()));
    let pointed = signal(false);
    let take_out = move || {
        if let Some(shown) = untracked(shown) {
            remove(Some(server), &shown);
        }
    };
    when(
        move || cell.with(|c| *c == Some(Cell::Add)),
        move || add_key(state, move || Some(server), true),
    )
    .otherwise(move || {
        view()
            .flex_1()
            .items_center()
            .justify_center()
            .rounded(px(theme::RADIUS_WINDOW))
            .bg(move || colors().fill_pressed)
            .on_mouse_enter(move |_: &MouseEvent| pointed.set(true))
            .on_mouse_leave(move |_: &MouseEvent| pointed.set(false))
            .on_context_menu(move |e: &ContextMenuEvent| {
                if let Some(shown) = untracked(shown) {
                    remove_menu(Some(server), shown, e.page_position);
                }
            })
            .test_id("sticker-tile")
            .child(framed(shown, theme::STICKER_TILE_ART, move || {
                pointed.get()
            }))
            .child(
                view()
                    .absolute()
                    .top(px(theme::SPACE_3))
                    .right(px(theme::SPACE_3))
                    .w(px(theme::HIT_MIN))
                    .h(px(theme::HIT_MIN))
                    .items_center()
                    .justify_center()
                    .rounded(px(theme::RADIUS_CONTROL))
                    .bg(move || colors().surface_popover)
                    // The keyboard reaches it without a pointer.
                    .opacity(move || if pointed.get() { 1.0_f32 } else { 0.0 })
                    .focus(|s| s.opacity(1.0))
                    .transition_opacity()
                    .duration(|| motion::duration(theme::DURATION_FAST))
                    .key_feedback()
                    .role(AccessibilityRole::Button)
                    .label(strings::REMOVE_STICKER)
                    .tooltip(tip(strings::REMOVE_STICKER))
                    .test_id("remove-sticker")
                    .on_press(take_out)
                    .child(icon("trash", theme::ICON_SM, move || {
                        colors().text_secondary
                    })),
            )
    })
}
