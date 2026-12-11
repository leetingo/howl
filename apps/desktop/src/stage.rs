//! The stage, the card's middle: the room of this user's channel on the
//! server in view. Its header holds the channel's name, the signal while
//! the call is here, and the chat panel's toggle. Under it the live
//! pictures, then a card for each person. The call bar floats at its
//! foot while the call is here; else 加入 takes its place, and the room
//! is a preview the call has not come to. While this user is not on the
//! server, the stage holds this user's card instead.

use howl_ui::core::Member;
use howl_ui::live::core;
use howl_ui::media::Shows;
use howl_ui::scene::{self, Mark, Signal};
use howl_ui::strings;
use howl_ui::theme::{self, colors};
use nsh_core::Checked;
use nsh_core::overlay::OverlayAnchor;
use nsh_core::prelude::*;
use nsh_core::{LayoutAnimation, LayoutCurve, LayoutTransition};

use crate::look::{self, header_key};
use crate::parts::{
    Typeset, avatar, face_of, fluent, mark_slot, name_line, screen, signal_bars, you_tag,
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
        .on_press(move || {
            let panel = LayoutTransition::new(LayoutCurve::EaseInEaseOut, theme::DURATION_PANEL);
            animate_layout(LayoutAnimation {
                create: Some(panel),
                update: Some(panel),
                delete: Some(panel),
            });
            state.chat_open.update(|o| *o = !*o);
        })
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
    let foot = theme::CALL_BAR + theme::CALL_BAR_BOTTOM + theme::SPACE_8;
    view()
        .flex_1()
        .min_h(px(0.0))
        .px(px(theme::SPACE_10))
        .pt(px(theme::SPACE_2))
        .pb(px(foot))
        .gap(px(theme::SPACE_8))
        .opacity(move || theme::dimmed(state.live.phase().dims_room()))
        .child(share::tiles(state))
        .child(
            scroll()
                .flex_1()
                .min_h(px(theme::MEMBER_CARD_HEIGHT))
                .child(cards(state)),
        )
}

/// A card for each person in this user's channel, in the channel tree's
/// order.
fn cards(state: State) -> impl IntoElement {
    let people = move || {
        state
            .live
            .room()
            .map(|r| scene::stage(&r))
            .unwrap_or_default()
    };
    view()
        .flex_row()
        .flex_wrap()
        .gap(px(theme::SPACE_6))
        .test_id("people")
        .child(each(people, |m| m.id, move |m, _| card(state, m)))
}

/// One person: the avatar in the middle, the name at the bottom left with
/// 你 after this user's, and the mic or sound mark at the top right. A
/// speaker's card has the accent edge and name. A press opens their
/// popover; a right click their menu. This user's own opens nothing,
/// but while they share it holds the preview, which a press puts big on
/// the stage.
fn card(state: State, m: ReadSignal<Member>) -> impl IntoElement {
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
    view()
        .relative()
        .w(px(theme::MEMBER_CARD_WIDTH))
        .h(px(theme::MEMBER_CARD_HEIGHT))
        .items_center()
        .justify_center()
        .rounded(px(look::radius_tile()))
        .bg(move || colors().fill_selected)
        .border(px(theme::BORDER_STRONG))
        .border_color(move || {
            if speaking() {
                colors().accent
            } else {
                colors().clear
            }
        })
        .transition_colors()
        .duration(theme::DURATION_FAST)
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
        .focusable(move || !mine() || preview())
        .element_ref(&at)
        .test_id("member-card")
        .on_press(move || {
            if untracked(preview) {
                state.preview_big.set(true);
            } else if let Some(node) = at.node() {
                state.open_volume(&m.get(), OverlayAnchor::Node(node));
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
                .child(screen(state.live, Shows::Preview))
        }))
        .on_context_menu(move |e: &ContextMenuEvent| {
            volume::context_menu(state, &m.get(), e.page_position);
        })
        .child(when(
            move || !preview(),
            move || {
                view().mb(px(theme::SPACE_9)).child(avatar(
                    move || face_of(&m.get()),
                    theme::AVATAR_CARD,
                    || false,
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
                            theme::FONT_BODY,
                            ink,
                            weight,
                        ))
                        .child(when(mine, you_tag)),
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

/// 加入 where the call bar would be: the call comes to the server in
/// view, to this user's channel there.
fn join(state: State) -> impl IntoElement {
    let height = if fluent() {
        theme::JOIN_HEIGHT_FLUENT
    } else {
        theme::JOIN_HEIGHT
    };
    let key = view()
        .h(px(height))
        .px(px(theme::SPACE_14))
        .items_center()
        .justify_center()
        .bg(move || colors().accent)
        .role(AccessibilityRole::Button)
        .label(strings::JOIN)
        .test_id("join")
        .on_press(move || {
            if let Some(server) = state.server_untracked() {
                core(|c| c.take_call(&server));
            }
        })
        .child(
            text(strings::JOIN)
                .font(theme::FONT_BODY_STRONG)
                .text_color(move || colors().accent_on)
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
        .child(key)
}
