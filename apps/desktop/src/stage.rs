//! The stage, the card's middle: the room of this user's channel on the
//! server in view; out of voice, of the channel whose chat shows. Its
//! header holds the channel's name with the link's signal, which open 网络,
//! and the chat panel's toggle. Under it
//! the live pictures, then a card for each person in the channel's voice.
//! The call bar floats at its foot while the call is here and this user
//! in its voice; on another server's call 加入 takes its place, and the
//! room is a preview the call has not come to. While this user is not on
//! the server, the stage holds this user's card instead.

mod grid;

use std::cell::Cell;

use howl_ui::core::Member;
use howl_ui::live::{Shell, core};
use howl_ui::motion::{self, Feedback, Presence};
use howl_ui::scene::{self, Mark};
use howl_ui::strings;
use howl_ui::task::owned;
use howl_ui::theme::{self, colors};
use howl_ui::{icons, images};
use nsh_core::AccessibilityValue;
use nsh_core::prelude::*;

use crate::look::{self, header_key};
use crate::parts::{
    Typeset, bot_badge, face_of, fluent, game_picture, mark_slot, name_line, sized_avatar,
    stage_you_tag, tip,
};
use crate::popup::{self, At, Popover, Trigger};
use crate::state::State;
use crate::{call, chat, drag, lobby, network, share, volume};

pub fn stage(state: State) -> impl IntoElement {
    let joins = move || state.live.phase().asks_to_join();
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
        .child(when(move || state.joins_here(), move || join(state)))
        .child(when(
            move || !state.call_here() && !state.joins_here(),
            move || call::link_strip(state),
        ))
        .child(chat::toast(state))
}

/// The header: the title, and the chat toggle over a room; the window
/// drags by it.
fn header(state: State) -> impl IntoElement {
    let room = move || state.live.room().is_some();
    view()
        .h(px(theme::CARD_HEADER))
        .flex_none()
        // The title's own side puts its text where the header's starts.
        .pl(px(theme::SPACE_10 - theme::SPACE_4))
        .pr(px(theme::SPACE_6))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_4))
        .window_drag(true)
        .child(title(state))
        .child(view().flex_1())
        // No chat before a room comes, nor a toggle for one.
        .child(when(room, move || chat_toggle(state)))
}

/// The channel's name and the link's signal, one button that opens 网络 of
/// the server in view, as the phone's room title does. The signal's word,
/// as the latency, is in its spoken name.
fn title(state: State) -> impl IntoElement {
    let name = move || {
        let channel = state.channel_name();
        if channel.is_empty() {
            state.live.server().map(|s| s.label).unwrap_or_default()
        } else {
            channel
        }
    };
    let link = move || {
        let server = state.live.server();
        server.map_or(scene::Signal::Off, |s| scene::Signal::of(&s))
    };
    let at = element_ref();
    let open = move || state.network_open.with(Option::is_some);
    let visible = Presence::new(move || state.network_open.get());
    view()
        .h(px(theme::HEADER_KEY))
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .px(px(theme::SPACE_4))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_3))
        .rounded(px(look::radius_row()))
        .bg(move || {
            if open() {
                colors().fill_track
            } else {
                colors().clear
            }
        })
        .row_feedback()
        .role(AccessibilityRole::Button)
        .label(move || strings::spoken(&[&name(), &link().spoken()]))
        .hint(strings::NETWORK_DETAILS)
        .accessibility_state(move || AccessibilityState {
            expanded: Some(open()),
            ..AccessibilityState::default()
        })
        .tooltip(tip(move || link().label()))
        .element_ref(&at)
        .test_id("stage-title")
        .on_press(move || {
            let server = untracked(|| state.live.server().map(|s| s.key));
            // A key press closes no other panel, as a click outside it does.
            state.inbox_open.set(false);
            state
                .network_open
                .update(|open| *open = if *open == server { None } else { server });
        })
        .child(
            text(name)
                .font(theme::FONT_TITLE2)
                .font_weight(look::title_weight())
                .text_color(move || colors().text_primary)
                .one_line()
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .accessibility_elements_hidden(true),
        )
        .child(icons::signal_glyph(link, theme::NET_GLYPH))
        .child(dynamic(move || {
            let server = visible.get()?;
            Some(popup::popover(
                Popover::Network,
                visible,
                Trigger::Key(at),
                move || state.network_open.set(None),
                strings::NETWORK,
                network::popover(state, server),
            ))
        }))
}

fn chat_toggle(state: State) -> impl IntoElement {
    let open = move || state.chat_open.get();
    chat::toggles(
        state,
        header_key(|| "message", chat::toggle_word(state), open),
    )
}

/// The live pictures, then the people, dimmed while the link retries.
/// The pictures give way to the people as the window gets short.
fn body(state: State) -> impl IntoElement {
    let foot = move || {
        let controls = if state.call_here() {
            call::bar_height()
        } else if state.joins_here() {
            join_height() + theme::SPACE_4
        } else {
            0.0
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
        .pb(foot)
        .gap(px(theme::SPACE_4))
        .opacity(move || theme::dimmed(state.live.phase().dims_room()))
        .child(share::tiles(state, notes))
        .child(cards(state, notes))
}

/// A card for each person in the voice of the stage's channel, in the
/// channel tree's order.
fn cards(state: State, notes: Memo<Vec<Member>>) -> impl IntoElement {
    let shape = computed(move || {
        (
            Shell::chat_shown(state).is_some(),
            state.call_here(),
            state.live.watch().is_some(),
            state.popped.get(),
            share::preview_big(state),
            notes.with(Vec::len),
        )
    });
    let people = computed(move || {
        (state.live.room())
            .map(|room| scene::stage(&room))
            .unwrap_or_default()
    });
    let viewport = signal(size(px(0.0), px(0.0)));
    let count = computed(move || people.with(Vec::len));
    let grid = computed(move || grid::Grid::fit(viewport.get(), count.get()));
    let at = element_ref();
    let scroller = element_ref();
    let offset = stored(px(0.0));
    let extent = Cell::new(px(0.0));
    // The desktop hosts pull the offset back only when the content size
    // changes. An overflowing grid keeps its height as the viewport grows,
    // so the app clamps. An absolute target, because the host may already
    // have clamped before the grid catches up.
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
            // Out of the flow, so the core's resize anchoring skips the
            // grid. That anchoring sends a relative scroll from the offset
            // it last heard, which can land after the clamp above and push
            // the grid past its start.
            view()
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .right(px(0.0))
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
/// 你 after this user's, 机器人 after a bot's, the game they play at the top
/// left with its wide picture where the card has room, and the mic or sound
/// mark at the top right. A speaker's card has the accent edge and name. A
/// press or a right click opens their popover; an admin's right click, the
/// menu. A press on this user's own opens nothing, but while they share it
/// holds the preview, which a press puts big on the stage. A drag onto a
/// channel in the column moves them there.
fn card(
    state: State,
    m: ReadSignal<Member>,
    cell: impl Fn() -> grid::Cell + Copy + 'static,
) -> impl IntoElement {
    let at = element_ref();
    let source = element_ref();
    // Each read of the room or the server copies it, and the card has many
    // properties, so what they ask is asked once for each change.
    let mark = computed(move || state.mark(&m.get()));
    let mark = move || mark.get();
    let speaking = move || mark() == Mark::Speaking;
    let mine = computed(move || state.live.room().is_some_and(|r| r.me == m.with(|m| m.id)));
    let mine = move || mine.get();
    let preview = computed(move || mine() && share::previews(state) && !state.preview_big.get());
    let preview = move || preview.get();
    // No game over the preview's picture.
    let game = computed(move || {
        let shown = !preview();
        m.with(|m| {
            let game = m.playing.as_ref().filter(|_| shown)?;
            Some(scene::game_name(game).to_owned())
        })
    });
    let art = computed(move || m.with(|m| images::game_picture(m.playing.as_ref()?.wide.as_ref())));
    motion::arrange_on(move || art.with(Option::is_some));
    let art = move || art.get().filter(|_| cell().holds_art());
    let label = move || {
        let label = scene::spoken_person(&m.get(), mine(), mark());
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
        .map(|v| look::lit(v, move || m.with(|m| m.color)))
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
        .accessibility_value(move || {
            game.get().map(|name| AccessibilityValue {
                text: Some(strings::playing(&name).into()),
                ..AccessibilityValue::default()
            })
        })
        .focusable(actionable)
        .test_id("member-card")
        .element_ref(&source)
        .map(|v| drag::draggable(v, state.mover, source, move || m.with(|m| m.id)))
        .on_press(move || {
            if untracked(preview) {
                state.preview_big.set(true);
            } else if !untracked(mine) {
                // The whole card can be taller than the room for a popup:
                // the avatar in its middle is what the popup hangs on.
                state.open_volume(&m.get(), At::View(at));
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
                .child(share::preview(state))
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
                        move || colors().avatar_ground(m.with(|m| m.color)),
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
                        .child(when(mine, move || stage_you_tag(preview)))
                        .child(when(move || m.get().bot, bot_badge)),
                ),
        )
        .child(when(
            move || game.with(Option::is_some),
            move || {
                let high = theme::GAME_WIDE;
                view()
                    .absolute()
                    .top(move || {
                        px(match art() {
                            Some(_) => theme::SPACE_5,
                            None => cell().game_top(),
                        })
                    })
                    .left(px(grid::GAME_LEFT))
                    .right(px(grid::GAME_RIGHT))
                    .flex_row()
                    .items_center()
                    .gap(px(grid::GAME_GAP))
                    .map(|v| motion::enter(v, -theme::SPACE_2, 1.0))
                    .accessibility_elements_hidden(true)
                    .test_id("card-game")
                    .child(game_picture(
                        art,
                        (theme::game_width(high), high),
                        theme::RADIUS_TAG,
                    ))
                    .child(
                        text(move || game.get().unwrap_or_default())
                            .font(theme::FONT_NOTE)
                            .text_color(move || colors().text_secondary)
                            .one_line(),
                    )
            },
        ))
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
