//! The stage, the card's middle: the room of this user's channel on the
//! server in view. Its header holds the channel's name, the signal while
//! the call is here, and the chat panel's toggle. Under it the live
//! pictures, then a card for each person. The call bar floats at its
//! foot while the call is here; else 加入 takes its place, and the room
//! is a preview the call has not come to. While this user is not on the
//! server, the stage holds this user's card instead.

mod grid;

use std::cell::Cell;

use howl_ui::core::Member;
use howl_ui::live::{Shell, core};
use howl_ui::media::Shows;
use howl_ui::motion::{self, Feedback};
use howl_ui::scene::{self, Mark, Signal};
use howl_ui::strings;
use howl_ui::task::owned;
use howl_ui::theme::{self, colors};
use nsh_core::Checked;
use nsh_core::overlay::OverlayAnchor;
use nsh_core::prelude::*;

use crate::look::{self, header_key};
use crate::parts::{
    Typeset, face_of, fluent, mark_slot, name_line, screen, signal_bars, sized_avatar,
    stage_you_tag,
};
use crate::state::State;
use crate::{call, chat, lobby, share, volume};

pub fn stage(state: State) -> impl IntoElement {
    let joins = move || state.live.phase().asks_to_join();
    let room = move || state.live.room().is_some();
    view()
        .flex_1()
        // The call bar keeps inside it: the chat panel gives way first.
        .min_w(px(theme::STAGE_MIN))
        .relative()
        .test_id("stage")
        .child(when(move || !joins(), move || header(state)))
        .child(
            when(joins, move || lobby::own_card(state).into_element())
                .otherwise(move || body(state).into_element()),
        )
        .child(when(move || state.call_here(), move || call::bar(state)))
        .child(when(
            move || room() && !state.call_here(),
            move || join(state),
        ))
        .child(chat::toast(state))
}

/// The header: the channel's name, the signal while the call is here,
/// and the chat toggle over a room; the window drags by it.
fn header(state: State) -> impl IntoElement {
    let room = move || state.live.room().is_some();
    let title = move || {
        let channel = state.channel_name();
        if channel.is_empty() {
            state.live.server().map(|s| s.label).unwrap_or_default()
        } else {
            channel
        }
    };
    let signal = move || {
        state
            .live
            .server()
            .map_or(Signal::Off, |s| Signal::of(&state.live.shown(s)))
    };
    view()
        .h(px(theme::CARD_HEADER))
        .flex_none()
        .pl(px(theme::SPACE_10))
        .pr(px(theme::SPACE_6))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_4))
        .window_drag(true)
        .child(
            text(title)
                .font(theme::FONT_TITLE2)
                .font_weight(look::title_weight())
                .text_color(move || colors().text_primary)
                .one_line()
                .role(AccessibilityRole::Header)
                .test_id("stage-title"),
        )
        .child(when(
            move || state.call_here() && room(),
            move || {
                view()
                    .test_id("signal")
                    .child(signal_bars(signal, theme::ICON_MD, true))
            },
        ))
        .child(view().flex_1())
        // No chat before a room comes, nor a toggle for one.
        .child(when(room, move || chat_toggle(state)))
}

/// Shows or hides the chat panel, with the system's layout animation; a
/// dot while it is closed and the chat has a message not read.
fn chat_toggle(state: State) -> impl IntoElement {
    let open = move || state.chat_open.get();
    let unread = move || {
        !open()
            && state
                .live
                .server()
                .is_some_and(|s| state.live.chat_unread(&s))
    };
    let label = move || {
        if open() {
            strings::HIDE_CHAT
        } else {
            strings::SHOW_CHAT
        }
    };
    header_key(|| "message", label, open)
        .accessibility_state(move || AccessibilityState {
            pressed: Some(if open() {
                Checked::True
            } else {
                Checked::False
            }),
            ..AccessibilityState::default()
        })
        .accessibility_value(move || {
            unread().then(|| nsh_core::AccessibilityValue {
                text: Some(strings::NEW_MESSAGES.get().into()),
                ..nsh_core::AccessibilityValue::default()
            })
        })
        .test_id("chat-toggle")
        .on_press(move || state.chat_open.update(|o| *o = !*o))
        .child(when(unread, move || {
            view()
                .absolute()
                .top(px(theme::SPACE_2))
                .right(px(theme::SPACE_2))
                .w(px(theme::SPACE_4))
                .h(px(theme::SPACE_4))
                .rounded_full()
                .bg(move || colors().badge_bg)
                .test_id("chat-unread")
                .accessibility_elements_hidden(true)
        }))
}

/// The live pictures, then the people, dimmed while the link retries.
/// The pictures give way to the people as the window gets short.
fn body(state: State) -> impl IntoElement {
    let foot = move || {
        let controls = if state.call_here() {
            call::bar_height()
        } else {
            join_height() + theme::SPACE_4
        };
        px(controls + theme::CALL_BAR_BOTTOM + theme::SPACE_6)
    };
    let notes = computed(move || {
        state
            .live
            .room()
            .map(|r| howl_ui::share::live_notes(&r))
            .unwrap_or_default()
    });
    view()
        .flex_1()
        .min_h(px(0.0))
        .px(px(theme::SPACE_6))
        .pt(px(theme::SPACE_2))
        .pb(foot)
        .gap(px(theme::SPACE_4))
        .opacity(move || theme::dimmed(state.live.phase().dims_room()))
        .child(share::tiles(state, notes))
        .child(cards(state, notes))
}

/// A card for each person in this user's channel, in the channel tree's
/// order.
fn cards(state: State, notes: Memo<Vec<Member>>) -> impl IntoElement {
    let shape = computed(move || {
        (
            Shell::chat_shown(state).is_some(),
            state.call_here(),
            state.live.watch().is_some(),
            share::preview_big(state),
            notes.with(Vec::len),
        )
    });
    let people = computed(move || {
        state
            .live
            .room()
            .map(|r| scene::stage(&r))
            .unwrap_or_default()
    });
    let viewport = signal(size(px(0.0), px(0.0)));
    let count = computed(move || people.with(Vec::len));
    let grid = computed(move || grid::Grid::fit(viewport.get(), count.get()));
    let at = element_ref();
    let scroller = element_ref();
    let offset = stored(px(0.0));
    let extent = Cell::new(px(0.0));
    // The host can clamp the offset when the viewport grows, before the
    // grid catches up. Use an absolute end to avoid subtracting twice.
    effect(move || {
        let end = (px(grid.get().height) - viewport.get().height).max(px(0.0));
        if extent.replace(end) > end {
            let y = offset.get().clamp(px(0.0), end);
            scroller.scroll_to(point(px(0.0), y), false);
        }
    });
    motion::arrange_on(move || {
        let order = people.with(|list| list.iter().map(|m| m.id).collect::<Vec<_>>());
        (order, shape.get())
    });
    let measured = stored(shape.get_untracked());
    effect(move || {
        let next = shape.get();
        if measured.get() != next {
            // Two invitations can fit in one row without a layout callback.
            // Expire that change before a later resize reaches the viewport.
            owned(async move {
                next_frame().await;
                measured.replace(next);
            });
        }
    });
    // Measure the viewport independently of the scrolling content. A large
    // room must be able to shrink back to a single screen.
    scroll()
        .flex_1()
        .min_h(px(theme::MEMBER_CARD_MIN_HEIGHT))
        .element_ref(&scroller)
        .on_scroll(move |e: &ScrollEvent| {
            offset.replace(e.offset.y);
        })
        .on_layout(move |b: &Bounds<Points>| {
            let next = shape.get_untracked();
            if measured.replace(next) != next && !reduce_motion() {
                at.animate_layout(motion::reflow());
            }
            viewport.set(b.size);
        })
        .test_id("people-viewport")
        .child(
            view()
                .relative()
                .h(move || px(grid.get().height))
                .element_ref(&at)
                .test_id("people")
                .child(each(
                    move || people.get(),
                    |m| m.id,
                    move |m, index| {
                        let cell = move || grid.get().cell(index.get());
                        view()
                            .absolute()
                            .style_with(move |s| {
                                let c = cell();
                                s.left(px(c.x)).top(px(c.y)).w(px(c.width)).h(px(c.height))
                            })
                            .map(|v| motion::enter(v, theme::SPACE_4, 0.94))
                            .child(card(state, m, cell))
                    },
                )),
        )
}

/// One person: the avatar in the middle, the name at the bottom left with
/// 你 after this user's, and the mic or sound mark at the top right. A
/// speaker's card has the accent edge and name. A press opens their
/// popover; a right click their menu. This user's own opens nothing,
/// but while they share it holds the preview, which a press puts big on
/// the stage.
fn card(
    state: State,
    m: ReadSignal<Member>,
    cell: impl Fn() -> grid::Cell + Copy + 'static,
) -> impl IntoElement {
    let at = element_ref();
    let mark = move || state.mark(&m.get());
    let speaking = move || mark() == Mark::Speaking;
    let mine = move || state.live.room().is_some_and(|r| r.me == m.with(|m| m.id));
    let preview = move || mine() && share::previews(state) && !state.preview_big.get();
    let label = move || {
        let m = m.get();
        let name = scene::full_name(&m.name, m.suffix.as_deref(), mine());
        let label = scene::spoken_member(&name, m.admin, mark());
        if preview() {
            strings::spoken(&[&label, strings::PREVIEW.get()])
        } else {
            label
        }
    };
    let ink = move || {
        if preview() {
            colors().media_text
        } else if speaking() {
            colors().accent_text
        } else {
            colors().text_primary
        }
    };
    let weight = move || {
        if speaking() {
            FontWeight(theme::FONT_BODY_STRONG.weight)
        } else {
            FontWeight(theme::FONT_BODY.weight)
        }
    };
    let actionable = move || !mine() || preview();
    view()
        .flex_1()
        .focus_ring()
        .style_with(move |s| if actionable() { s.cursor_pointer() } else { s })
        .hover(move |s| s.opacity(move || if actionable() { 0.94_f32 } else { 1.0 }))
        .active(move |s| {
            s.scale(move || {
                if actionable() {
                    motion::scale(0.982)
                } else {
                    1.0
                }
            })
            .duration(|| motion::duration(theme::DURATION_PRESS))
        })
        .items_center()
        .justify_center()
        .rounded(px(look::radius_tile()))
        .bg(move || colors().surface_stage)
        .bg_radial()
        .gradient_from(move || colors().avatar_ground(m.with(|m| m.color)))
        .gradient_to(move || colors().surface_stage)
        .border(px(theme::BORDER_STRONG))
        .border_color(move || {
            if speaking() {
                colors().accent
            } else {
                colors().clear
            }
        })
        .transition()
        .duration(|| motion::duration(theme::DURATION_RELEASE))
        .ease_out()
        .accessible(true)
        .overflow_hidden()
        .role(move || {
            if mine() && !preview() {
                AccessibilityRole::Group
            } else {
                AccessibilityRole::Button
            }
        })
        .label(label)
        .focusable(actionable)
        .test_id("member-card")
        .on_press(move |event: &PressEvent| {
            if untracked(preview) {
                state.preview_big.set(true);
            } else if !untracked(mine) {
                // The whole card can be taller than the space for a menu.
                // Point to the click, or to the avatar for a keyboard press.
                let anchor = if event.clicks > 0 {
                    OverlayAnchor::Point(event.page_position)
                } else if let Some(node) = at.node() {
                    OverlayAnchor::Node(node)
                } else {
                    return;
                };
                state.open_volume(&m.get(), anchor);
            }
        })
        .child(when(preview, move || {
            view()
                .absolute()
                .top(px(0.0))
                .bottom(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .bg(move || colors().surface_media)
                .test_id("preview")
                .map(|v| motion::enter(v, 0.0, 0.96))
                .child(screen(state.live, Shows::Preview))
        }))
        .on_context_menu(move |e: &ContextMenuEvent| {
            volume::context_menu(state, &m.get(), e.page_position);
        })
        .child(when(
            move || !preview(),
            move || {
                view()
                    .mb(px(theme::SPACE_6))
                    .element_ref(&at)
                    .test_id("stage-avatar")
                    .child(sized_avatar(
                        move || face_of(&m.get()),
                        move || cell().avatar(),
                        speaking,
                    ))
            },
        ))
        .child(
            // The name keeps its place over the preview, on a plate.
            view()
                .absolute()
                .left(px(theme::SPACE_4))
                .right(px(theme::SPACE_4))
                .bottom(px(theme::SPACE_5))
                .flex_row()
                .accessibility_elements_hidden(true)
                .child(
                    view()
                        .min_w(px(0.0))
                        .flex_shrink(1.0)
                        .px(px(theme::SPACE_2))
                        .flex_row()
                        .items_center()
                        .gap(px(theme::SPACE_3))
                        .rounded(px(theme::RADIUS_TAG))
                        .bg(move || {
                            if preview() {
                                colors().fill_on_picture
                            } else {
                                colors().clear
                            }
                        })
                        .child(name_line(
                            move || m.get().name,
                            move || m.get().suffix,
                            false,
                            theme::FONT_MESSAGE_BODY,
                            ink,
                            weight,
                        ))
                        .child(when(mine, move || stage_you_tag(preview))),
                ),
        )
        .child(
            view()
                .absolute()
                .top(px(theme::SPACE_5))
                .right(px(theme::SPACE_5))
                .child(mark_slot(mark)),
        )
}

fn join_height() -> f32 {
    if fluent() {
        theme::JOIN_HEIGHT_FLUENT
    } else {
        theme::JOIN_HEIGHT
    }
}

/// Joining moves the call to the server in view.
fn join(state: State) -> impl IntoElement {
    let key = view()
        .h(px(join_height()))
        .px(px(theme::SPACE_14))
        .items_center()
        .justify_center()
        .bg(move || colors().action)
        .role(AccessibilityRole::Button)
        .label(strings::JOIN)
        .test_id("join")
        .key_feedback()
        .on_press(move || {
            if let Some(server) = state.server_untracked() {
                core(|c| c.take_call(&server));
            }
        })
        .child(
            text(strings::JOIN)
                .font(theme::FONT_BODY_STRONG)
                .text_color(move || colors().action_on)
                .accessibility_elements_hidden(true),
        );
    let key = if fluent() {
        key.rounded(px(theme::RADIUS_FLUENT_ROW))
    } else {
        key.rounded_full()
    };
    view()
        .absolute()
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(theme::CALL_BAR_BOTTOM + theme::SPACE_4))
        .items_center()
        .pointer_events(PointerEvents::BoxNone)
        .map(|v| motion::enter(v, theme::SPACE_6, 0.95))
        .child(key)
}
