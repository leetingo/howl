//! Stickers: one in a message, the picker its key in the field opens, and
//! the server settings page of the server's set.

use std::rc::Rc;

use howl_ui::core::{Hash, ImgState, MAX_STICKERS, Message, ServerKey, Set, ShownSticker};
use howl_ui::drafts::Place;
use howl_ui::live::{Shell, core};
use howl_ui::motion::{self, Feedback, Presence};
use howl_ui::scene::Phase;
use howl_ui::stickers::{self, Cell, Tab};
use howl_ui::strings;
use howl_ui::task::outlive;
use howl_ui::theme::{self, colors};
use howl_ui::widgets::{InView, a11y_expanded};
use nsh_core::LiveRegion;
use nsh_core::element::ListViewport;
use nsh_core::prelude::*;

use crate::controls::{Segments, segmented};
use crate::parts::{Typeset, card_tertiary, fluent, icon, spinner, tip};
use crate::popup::{self, At, MenuItem, Popover, Trigger};
use crate::state::State;

/// The columns of the picker, and of the settings page.
const PICKER_COLUMNS: u32 = 4;
const PAGE_COLUMNS: u32 = 5;

/// A message's sticker, on the row itself, with no fill once its file is
/// here. It plays while its row is `in_view`. The row's label says it.
pub fn message(get: impl Fn() -> Message + Copy + 'static, in_view: InView) -> impl IntoElement {
    let shown = move || get().sticker;
    let shows = in_view.watch();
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
        .child(stickers::art(shown, move || shows.get()))
        .child(when(gone, || {
            text(strings::STICKER_EXPIRED)
                .font(theme::FONT_META)
                .text_color(card_tertiary)
        }))
}

/// The key at the end of the field that opens the picker over it, while
/// the server in view takes stickers. It stays, disabled, when the link
/// drops, so that the field keeps its width; an open picker stays while the
/// apps show the server online.
pub fn key(state: State) -> impl IntoElement {
    let place = computed(move || {
        let shown = Shell::chat_shown(state).filter(|_| state.live.sends_stickers());
        shown.and_then(|_| state.conversation())
    });
    // Made again for another conversation, so that the picker closes with
    // the one it opened for: an admin may move this user meanwhile.
    dynamic(move || place.get().map(|place| place_key(state, place)))
}

fn place_key(state: State, place: Place) -> impl IntoElement {
    let open = signal(false);
    let at = element_ref();
    let visible = Presence::while_open(move || open.get());
    let choosing = signal(false);
    effect(move || {
        if state.live.phase() != Phase::Online {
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
        .hover(|s| s.bg(|| colors().fill_pressed))
        .role(AccessibilityRole::Button)
        .label(strings::STICKERS)
        .tooltip(tip(strings::STICKERS))
        .accessibility_state(move || a11y_expanded(open.get()))
        .test_id("stickers")
        .disabled(move || !state.live.online())
        .element_ref(&at)
        .on_press(move || {
            // This press shows that no dialog is over the window. Where the
            // system could not start one, no answer comes to end the wait.
            choosing.set(false);
            open.update(|o| *o = !*o);
        })
        .child(icon("smile", theme::ICON_MD, move || colors().text_primary))
        .child(when(
            move || visible.mounted(),
            move || {
                popup::popover_under_dialog(
                    Popover::Stickers,
                    visible,
                    Trigger::Key(at),
                    move || open.set(false),
                    move || choosing.get(),
                    strings::STICKERS,
                    picker(state, place, open, choosing),
                )
            },
        ))
}

/// The server's stickers and this user's own, one tab each. A press on one
/// sends it to `place`, whose chat it is, and closes the picker; on one whose
/// picture is not here yet, or while the link is down, it does nothing.
/// `choosing` as `add_key` has it.
fn picker(state: State, place: Place, open: Signal<bool>, choosing: Signal<bool>) -> View {
    let tab = state.sticker_tab;
    let server = place.server;
    let set = move || tab.get().set(server);
    core(|c| c.open_stickers(server));
    let cells =
        computed(move || stickers::cells(tab.get() == Tab::Mine, state.live.stickers_in(set())));
    let pointed = Pointed::new();
    let send: Rc<dyn Fn(ShownSticker)> = Rc::new(move |shown| {
        let here = untracked(|| state.conversation()).as_ref() == Some(&place);
        let online = untracked(|| state.live.online());
        if !here || (online && state.live.send_sticker(&place, &shown)) {
            open.set(false);
        }
    });
    view()
        .p(px(theme::SPACE_5))
        .gap(px(theme::SPACE_4))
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
                .flex_shrink(1.0)
                .min_h(px(0.0))
                .child(
                    view()
                        .flex_1()
                        .min_h(px(0.0))
                        // Another set starts at its top.
                        .child(dynamic(move || {
                            tab.get();
                            pointed.clear();
                            let send = send.clone();
                            stickers::grid(
                                cells,
                                PICKER_COLUMNS,
                                (theme::STICKER_CELL, theme::SPACE_2),
                                ListViewport::Own,
                                move |cell| {
                                    picker_cell(state, cell, choosing, pointed, send.clone())
                                },
                            )
                            .on_scroll(move |_: &ScrollEvent| pointed.clear())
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

/// The sticker of a grid that the pointer is on, which alone plays. A cell
/// used again for another sticker is not the one pointed at, and a scroll
/// ends it: the cell may have left the pointer without a word.
#[derive(Clone, Copy)]
pub struct Pointed(Signal<Option<Hash>>);

impl Pointed {
    pub fn new() -> Pointed {
        Pointed(signal(None))
    }

    pub fn clear(self) {
        if self.0.with_untracked(Option::is_some) {
            self.0.set(None);
        }
    }

    fn at(self, shown: Option<ShownSticker>) -> bool {
        shown.is_some_and(|s| self.0.get() == Some(s.sticker.hash))
    }

    /// `cell`, which shows `shown`, tells of the pointer on it.
    fn follows(
        self,
        cell: View,
        shown: impl Fn() -> Option<ShownSticker> + Copy + 'static,
    ) -> View {
        let on = move |_: &MouseEvent| {
            let sticker = untracked(shown).map(|s| s.sticker.hash);
            if self.0.with_untracked(|p| *p != sticker) {
                self.0.set(sticker);
            }
        };
        cell.on_mouse_enter(on)
            .on_mouse_move(on)
            .on_mouse_leave(move |_: &MouseEvent| self.clear())
    }
}

fn picker_cell(
    state: State,
    cell: Memo<Option<Cell>>,
    choosing: Signal<bool>,
    pointed: Pointed,
    send: Rc<dyn Fn(ShownSticker)>,
) -> impl IntoElement {
    let shown = move || cell.with(|c| c.as_ref().and_then(|c| c.sticker().cloned()));
    when(
        move || cell.with(|c| *c == Some(Cell::Add)),
        move || add_key(state, || None, choosing, false),
    )
    .otherwise(move || {
        let send = send.clone();
        pointed
            .follows(view(), shown)
            .flex_1()
            .items_center()
            .justify_center()
            .rounded(px(theme::RADIUS_WINDOW))
            .tile_feedback()
            .hover(|s| s.bg(|| colors().fill_pressed))
            .role(AccessibilityRole::Button)
            .label(move || cell.with(|c| Cell::label(c, strings::sticker_at)))
            .test_id("sticker-cell")
            .on_press(move || {
                if let Some(shown) = untracked(shown) {
                    send(shown);
                }
            })
            .on_context_menu(move |e: &ContextMenuEvent| {
                let mine = untracked(|| state.sticker_tab.get()) == Tab::Mine;
                if let Some(shown) = untracked(shown).filter(|_| mine) {
                    remove_menu(None, shown, At::Pointer(e.page_position));
                }
            })
            .child(framed(shown, theme::STICKER_ART, move || {
                pointed.at(shown())
            }))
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

fn remove_menu(set: Set, shown: ShownSticker, at: At) {
    let remove = MenuItem::new(strings::REMOVE_STICKER.get())
        .destructive(true)
        .on_select(move || remove(set, &shown));
    popup::context_menu(vec![remove], at);
}

fn remove(set: Set, shown: &ShownSticker) {
    core(|c| c.remove_sticker(set, shown.sticker.hash));
}

/// The dashed first place of a set, whose press asks for files to add to it.
/// `choosing` holds while the system's dialog shows, one at a time.
fn add_key(
    state: State,
    set: impl Fn() -> Set + 'static,
    choosing: Signal<bool>,
    named: bool,
) -> View {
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
        .hover(|s| s.bg(|| colors().fill_pressed))
        .role(AccessibilityRole::Button)
        .label(strings::ADD_STICKERS)
        .test_id("add-stickers")
        .on_press(move || {
            // A popup still takes presses under the dialog, and Windows shows
            // the dialog a moment after the press that asks for it.
            if choosing.get_untracked() {
                return;
            }
            choosing.set(true);
            let chosen = state.live.choose_sticker_files(untracked(&set));
            outlive(async move {
                chosen.await;
                choosing.try_set(false);
            });
        })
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

/// Why not all the images chosen for the set join it, over how many have not
/// joined yet; nothing otherwise.
fn under_way(state: State, set: impl Fn() -> Set + Copy + 'static) -> impl IntoElement {
    let refused = move || state.live.sticker_line(set());
    let left = move || state.live.adding_to(set());
    let why = move || {
        let sign = icon("alert", theme::ICON_SM, move || colors().danger);
        line(sign, move || refused().unwrap_or_default()).test_id("sticker-line")
    };
    let adding = move || {
        let words = move || strings::adding_stickers(left());
        line(spinner(theme::ICON_SM), words).test_id("stickers-left")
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

fn line(sign: impl IntoElement, words: impl Fn() -> String + Copy + 'static) -> View {
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_3))
        .min_h(px(theme::HIT_MIN))
        .px(px(theme::SPACE_1))
        .accessible(true)
        .label(words)
        .accessibility_live_region(|| LiveRegion::Polite)
        .child(sign)
        .child(
            text(words)
                .font(theme::FONT_NOTE)
                .text_color(move || colors().text_secondary)
                .flex_1(),
        )
}

/// How many stickers the server's set holds, of the most it may.
pub fn held(state: State, server: ServerKey) -> String {
    let held = (state.live.stickers).with(|all| all.get(&Some(server)).map_or(0, Vec::len));
    strings::stickers_of(held, MAX_STICKERS)
}

/// The server's set, for its admins: the key that adds, then each sticker
/// with the key that takes it out while the pointer is on it. What scrolls
/// the page clears `pointed`.
pub fn page(state: State, server: ServerKey, pointed: Pointed) -> impl IntoElement {
    core(|c| c.open_stickers(server));
    let choosing = signal(false);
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
                    move |cell| page_cell(state, server, cell, choosing, pointed),
                )
                .test_id("sticker-set"),
            ),
        )
}

fn page_cell(
    state: State,
    server: ServerKey,
    cell: Memo<Option<Cell>>,
    choosing: Signal<bool>,
    pointed: Pointed,
) -> impl IntoElement {
    let shown = move || cell.with(|c| c.as_ref().and_then(|c| c.sticker().cloned()));
    let label = move || cell.with(|c| Cell::label(c, strings::remove_sticker_at));
    let take_out = move || {
        if let Some(shown) = untracked(shown) {
            remove(Some(server), &shown);
        }
    };
    when(
        move || cell.with(|c| *c == Some(Cell::Add)),
        move || add_key(state, move || Some(server), choosing, true),
    )
    .otherwise(move || {
        pointed
            .follows(view(), shown)
            .flex_1()
            .items_center()
            .justify_center()
            .rounded(px(theme::RADIUS_WINDOW))
            .bg(move || colors().fill_pressed)
            .on_context_menu(move |e: &ContextMenuEvent| {
                if let Some(shown) = untracked(shown) {
                    remove_menu(Some(server), shown, At::Pointer(e.page_position));
                }
            })
            .test_id("sticker-tile")
            .child(framed(shown, theme::STICKER_TILE_ART, move || {
                pointed.at(shown())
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
                    .opacity(move || if pointed.at(shown()) { 1.0_f32 } else { 0.0 })
                    .focus(|s| s.opacity(1.0))
                    .transition_opacity()
                    .duration(|| motion::duration(theme::DURATION_FAST))
                    .key_feedback()
                    .role(AccessibilityRole::Button)
                    .label(label)
                    .tooltip(tip(strings::REMOVE_STICKER))
                    .test_id("remove-sticker")
                    .on_press(take_out)
                    .child(icon("trash", theme::ICON_SM, move || {
                        colors().text_secondary
                    })),
            )
    })
}
