//! The chat panel at the card's right, open from the stage's toggle: 聊天,
//! then the chat of this user's channel on the server in view. It reads
//! as flat rows by day, a person's messages close together under one
//! name, and between them quiet lines of who came and went and of messages
//! recalled. Scrolled near its top, it asks for older messages. Over the
//! field, the room's notice strip, then the message a draft answers.

use howl_ui::core::{Delivery, Message, Older};
use howl_ui::files::{self, Chosen};
use howl_ui::images::{self, Shown};
use howl_ui::jump::Jump;
use howl_ui::language::Word;
use howl_ui::live::{Shell, core};
use howl_ui::mention::{Picker, Row};
use howl_ui::motion::{self, Feedback};
use howl_ui::picker::{self, Field};
use howl_ui::scene::{
    ChatPowers, ChatRow, FoldRow, Folds, Follow, Head, MessageAction, MessageItem, NoticeLine,
    Original, PresenceRow, Quoted,
};
use howl_ui::theme::{self, box_shadow, colors, shadows};
use howl_ui::widgets::{a11y_expanded, a11y_selected, presence_did};
use howl_ui::{scene, slash, strings};
use nsh_core::element::FileDropEvent;
use nsh_core::element::desktop::{MenuItem, popup_menu, popup_menu_at};
use nsh_core::keymap::When;
use nsh_core::overlay::OverlayAnchor;
use nsh_core::prelude::*;
use nsh_core::{Checked, LiveRegion, PasteEvent};

use crate::parts::{
    Typeset, avatar, bot_badge, card_avatar, card_fill, card_tertiary, face, icon, name_line, tip,
};
use crate::state::State;

/// The panel while it is open and there is a room; the stage takes its
/// width while it is closed. In a window narrower than the one the app
/// asks for (maximized on a small display), it narrows so the stage
/// keeps its least width.
pub fn panel(state: State) -> impl IntoElement {
    let panel = motion::Presence::while_open(move || Shell::chat_shown(state).is_some());
    let width = stored(px(theme::CHAT_WIDTH));
    // Clip the outgoing messages to the space the stage has not reclaimed.
    // Their old line breaks must survive until the last frame.
    view()
        .w(move || {
            px(if panel.is_open() {
                theme::CHAT_WIDTH
            } else {
                0.0
            })
        })
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .overflow_hidden()
        .child(when(
            move || panel.mounted(),
            move || {
                panel
                    .layer(view())
                    .flex_1()
                    .style_with(move |s| {
                        if panel.is_open() {
                            s.w_full()
                        } else {
                            s.w(width.get())
                        }
                    })
                    .on_layout(move |bounds: &Bounds<Points>| {
                        if bounds.size.width.0 > 0.0 {
                            width.replace(bounds.size.width);
                        }
                    })
                    .border_l(px(theme::SPACE_HAIRLINE))
                    .border_color(move || colors().line)
                    .bg(card_fill)
                    .role(AccessibilityRole::Group)
                    .label(strings::CHAT)
                    .test_id("chat-panel")
                    .child(header())
                    .child(body(state))
            },
        ))
}

/// 聊天, by which the window drags.
fn header() -> impl IntoElement {
    view()
        .h(px(theme::CARD_HEADER))
        .flex_none()
        .px(px(theme::SPACE_8))
        .flex_row()
        .items_center()
        .window_drag(true)
        .child(
            text(strings::CHAT)
                .font(theme::FONT_PANE_TITLE)
                .font_weight(crate::look::title_weight())
                .text_color(move || colors().text_primary)
                .role(AccessibilityRole::Header),
        )
}

/// What comes before the oldest message of the chat in view.
fn older(state: State) -> Option<Older> {
    let key = state.live.server()?.key;
    state
        .live
        .chats
        .with(|all| all.get(&key).and_then(scene::older))
}

/// Asks for the page before the oldest message; the core asks once.
fn ask_older(state: State) {
    state
        .live
        .ask_older(untracked(|| state.live.server()).map(|s| s.key));
}

/// The chat's rows, the notice strip and the field. A file dropped on it
/// goes to the chat.
fn body(state: State) -> impl IntoElement {
    // Worked out once per change: each row reads its own entry. The
    // room's other changes (a mute, speech) leave the channels as they
    // were, so they work out no rows.
    let channels = computed(move || state.live.room().map(|r| r.channels).unwrap_or_default());
    let folds = signal(Folds::default());
    let rows = computed(move || {
        let key = state.live.server().map(|s| s.key);
        let rows = |chat: &howl_ui::core::Chat| {
            channels.with(|c| folds.with(|f| scene::chat_rows(chat, c, f)))
        };
        (state.live.chats)
            .with(|all| key.and_then(|k| all.get(&k)).map(rows))
            .unwrap_or_default()
    });
    // A page of older messages lands before the rows in view: by their
    // keys the list sees it as such and keeps the rows in view in place.
    let ids = move || rows.with(|r| r.iter().map(ChatRow::key).collect::<Vec<_>>());
    // Near the end, the list keeps to it as it grows; a new message of
    // this user's own goes there from anywhere, by `Follow`'s rule.
    let chat_list = element_ref();
    let follow = signal(Follow::default());
    let chat = move || {
        let key = state.live.server()?.key;
        let channel = (state.live.chats).with(|all| all.get(&key).map(|c| c.channel))?;
        Some((key, channel))
    };
    effect(move || {
        let Some((me, chat)) = untracked(|| state.live.room().map(|r| r.me).zip(chat())) else {
            return;
        };
        let mut f = follow.get_untracked();
        let mut kept = folds.get_untracked();
        let go = rows.with(|all| {
            let go = f.changed(chat, all, me);
            kept.keep(all, go);
            go
        });
        follow.set(f);
        folds.set(kept);
        if go.is_some() {
            chat_list.scroll_to_end(true);
        }
    });
    // The list at its end would follow the rows a fold opens and take the
    // key from under the pointer, so it goes back to where it was.
    let offset = signal(0.0_f32);
    let toggle = move |fold: &FoldRow| {
        folds.update(|f| f.toggle(fold));
        chat_list.scroll_to(point(px(0.0), px(offset.get_untracked())), false);
    };
    let chat = Around {
        state,
        powers: computed(move || ChatPowers::of(state.live.server().as_ref())),
        jump: Jump::new(state.live, move || state.live.server().map(|s| s.key)),
    };
    effect(move || {
        let Some((seq, near)) = chat.jump.landing() else {
            return;
        };
        let at = rows.with_untracked(|all| {
            (all.iter()).position(|r| matches!(r, ChatRow::Message(_, m) if m.seq == Some(seq)))
        });
        if let Some(at) = at {
            chat_list.scroll_to_index(at as u32, percentage(0.5), px(0.0), near);
        }
    });
    view()
        .flex_1()
        .min_h(px(0.0))
        .on_file_drop(move |e: &FileDropEvent| send_chosen(state, || files::dropped(e)))
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .opacity(move || theme::dimmed(state.live.phase().dims_room()))
                .test_id("chat")
                .child(
                    list(
                        move || rows.with(Vec::len),
                        // A row is reused for other messages, so it reads
                        // its index each time, never once.
                        move |at: Position| {
                            row(
                                chat,
                                move || rows.with(|r| r.get(at.index()).cloned()),
                                toggle,
                            )
                        },
                    )
                    .keys(ids)
                    .header(older_line(state))
                    .alignment(ListAlignment::Bottom)
                    .follow_end(px(theme::FOLLOW_END))
                    .element_ref(&chat_list)
                    .on_wheel(move |_: &WheelEvent| chat.jump.stop())
                    .on_scroll(move |e: &ScrollEvent| {
                        let mut f = follow.get_untracked();
                        f.scrolled(e.offset.y.0, e.content_size.height.0, e.size.height.0);
                        follow.set(f);
                        offset.set(e.offset.y.0);
                        if Follow::near_top(e.offset.y.0) {
                            ask_older(state);
                        }
                    })
                    .flex_1()
                    .label(strings::MESSAGE),
                ),
        )
        .child(notice_strip(state))
        .child(composer(state))
}

/// Over the first message: 加载更早的消息, which a press asks for too,
/// then 正在加载, or 没有更早的消息 at the chat's start.
fn older_line(state: State) -> impl IntoElement {
    let shown = move || older(state);
    let more = move || shown() == Some(Older::More);
    when(
        move || shown().is_some(),
        move || {
            view()
                .h(px(theme::ROW_DATE))
                .items_center()
                .justify_center()
                .role(move || {
                    if more() {
                        AccessibilityRole::Button
                    } else {
                        AccessibilityRole::Text
                    }
                })
                .label(move || shown().map(scene::older_line).unwrap_or_default().get())
                .focusable(more)
                .focus_ring()
                .active(move |s| s.opacity(move || if more() { 0.65_f32 } else { 1.0 }))
                .transition_opacity()
                .duration(|| motion::duration(theme::DURATION_FAST))
                .test_id("older")
                .on_press(move || {
                    if untracked(more) {
                        ask_older(state);
                    }
                })
                .child(
                    text(move || shown().map(scene::older_line).unwrap_or_default().get())
                        .font(theme::FONT_META)
                        .text_color(move || {
                            if more() {
                                colors().text_secondary
                            } else {
                                card_tertiary()
                            }
                        })
                        .accessibility_elements_hidden(true),
                )
        },
    )
}

/// What each message of the list reads of the chat around it.
#[derive(Clone, Copy)]
struct Around {
    state: State,
    powers: Memo<ChatPowers>,
    jump: Jump,
}

/// One message, person's row or fold: nothing while the list reads past
/// the end, as it does a step after the messages shrink, when the user
/// changes channel.
fn row(
    chat: Around,
    at: impl Fn() -> Option<ChatRow> + Copy + 'static,
    toggle: impl Fn(&FoldRow) + Copy + 'static,
) -> impl IntoElement {
    // One slot of each kind, not keyed by row: the row is reused for
    // others, and a row of another kind empties this one's slot first.
    let message = move || match at() {
        Some(ChatRow::Message(head, m)) => vec![(head, m)],
        _ => Vec::new(),
    };
    let person = move || match at() {
        Some(ChatRow::Presence(p)) => vec![p],
        _ => Vec::new(),
    };
    let fold = move || match at() {
        Some(ChatRow::Fold(f)) => vec![f],
        _ => Vec::new(),
    };
    view()
        .child(each(
            message,
            |_| (),
            move |row, _| said(chat, move || row.get()),
        ))
        .child(each(person, |_| (), move |row, _| presence(row)))
        .child(each(fold, |_| (), move |row, _| self::fold(row, toggle)))
}

/// Who came or went, or whose message was recalled, as one quiet line,
/// with the day over it where a new day starts: its icon in the avatars'
/// column, gray whatever it says, the person, what they did, then its
/// time. A long name gives way to the words and the time, and a long
/// channel name leaves room for the person.
fn presence(row: ReadSignal<PresenceRow>) -> impl IntoElement {
    let day = move || row.with(|p| p.day.clone());
    view()
        .child(when(move || day().is_some(), move || day_line(day)))
        .child(
            quiet_row(move || row.with(|p| p.mark.icon()))
                .accessible(true)
                .role(AccessibilityRole::Text)
                .label(move || row.with(PresenceRow::label))
                .test_id("presence")
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_baseline()
                        .gap(px(theme::SPACE_2))
                        .accessibility_elements_hidden(true)
                        .child(
                            text(move || row.with(|p| p.name.clone()))
                                .font(theme::FONT_NOTE)
                                .font_weight(theme::weight(theme::WEIGHT_STRONG))
                                .text_color(|| colors().text_secondary)
                                .truncate()
                                .flex_shrink(1.0)
                                .min_w(px(0.0)),
                        )
                        .child(
                            presence_did(move || row.with(|p| p.did.clone()), card_tertiary)
                                .font(theme::FONT_NOTE)
                                .truncate()
                                .flex_none()
                                .max_w(relative(scene::PRESENCE_DID_MOST)),
                        ),
                )
                .child(
                    text(move || scene::clock(row.with(|p| p.at_ms)))
                        .font(theme::FONT_META)
                        .tabular_nums()
                        .text_color(card_tertiary)
                        .flex_none()
                        .accessibility_elements_hidden(true),
                ),
        )
}

/// The key over a run's newest people, with the day over it where a new
/// day starts: how many more came or went, or 收起 while their rows show.
fn fold(row: ReadSignal<FoldRow>, toggle: impl Fn(&FoldRow) + Copy + 'static) -> impl IntoElement {
    let day = move || row.with(|f| f.day.clone());
    view()
        .child(when(move || day().is_some(), move || day_line(day)))
        .child(
            quiet_row(move || row.with(FoldRow::icon))
                .role(AccessibilityRole::Button)
                .label(move || row.with(FoldRow::words))
                .accessibility_state(move || a11y_expanded(row.with(|f| f.open)))
                .focusable(true)
                .row_feedback()
                .test_id("fold")
                .on_press(move || row.with_untracked(toggle))
                .child(
                    text(move || row.with(FoldRow::words))
                        .font(theme::FONT_NOTE)
                        .text_color(card_tertiary)
                        .accessibility_elements_hidden(true),
                ),
        )
}

/// A row quieter than a message, on its grid: `glyph` in the avatars'
/// column.
fn quiet_row(glyph: impl Fn() -> &'static str + Copy + 'static) -> View {
    view()
        .min_h(px(theme::ROW_DATE))
        .flex_row()
        .items_center()
        .gap(px(theme::MESSAGE_GUTTER))
        .px(px(theme::SPACE_8))
        .py(px(theme::SPACE_1))
        .child(
            view()
                .w(px(theme::AVATAR_CHAT))
                .flex_none()
                .items_center()
                .child(dynamic(move || {
                    icon(glyph(), theme::ICON_SM, card_tertiary)
                })),
        )
}

/// A message with the day over it where a new day starts. The first of
/// a group shows the avatar, the name, a bot's 机器人 tag and the time;
/// a message that continues it shows its content only, and its time on
/// hover. A reply shows what it answers over its text. A row that mentions
/// this user sits on the mention fill with a bar at its left; one a press
/// on a quote led to stands on the fill for a while.
fn said(chat: Around, row: impl Fn() -> (Head, Message) + Copy + 'static) -> impl IntoElement {
    let state = chat.state;
    let get = move || row().1;
    let day = move || row().0.day;
    let author = move || row().0.author;
    let author_face = move || {
        let (settings, server) = (state.live.settings.get(), state.live.server());
        face(images::author_face(
            &get(),
            settings.as_ref(),
            server.as_ref(),
        ))
    };
    let mention = move || get().mentions_me;
    let sending = move || get().delivery == Delivery::Sending;
    let failed = move || get().delivery == Delivery::Failed;
    let hovered = signal(false);
    let menu = move |at: Option<Point<Points>>| message_menu(chat, &untracked(get), at);
    let flashes = move || chat.jump.flashes(get().seq);
    view()
        .child(when(move || day().is_some(), move || day_line(day)))
        .child(
            view()
                .relative()
                .flex_row()
                .items_start()
                .gap(px(theme::MESSAGE_GUTTER))
                .px(px(theme::SPACE_8))
                .py(px(theme::SPACE_1))
                .group()
                .transition_colors()
                .duration(|| motion::duration(theme::DURATION_FAST))
                .bg(move || {
                    if flashes() {
                        colors().fill_mention
                    } else if mention() {
                        colors().fill_mention_row
                    } else if hovered.get() {
                        colors().fill_pressed
                    } else {
                        colors().clear
                    }
                })
                .on_mouse_enter(move |_: &MouseEvent| hovered.set(true))
                .on_mouse_leave(move |_: &MouseEvent| hovered.set(false))
                .accessible(true)
                .role(move || {
                    if failed() {
                        AccessibilityRole::Button
                    } else {
                        AccessibilityRole::Group
                    }
                })
                .label(move || scene::spoken_message(&get()))
                // Only a failed message does something when pressed.
                .focusable(failed)
                .focus_ring()
                .active(move |s| {
                    s.bg(move || {
                        if failed() {
                            colors().danger_soft
                        } else {
                            colors().clear
                        }
                    })
                })
                .on_press(move || {
                    if untracked(failed) {
                        menu(None);
                    }
                })
                .on_context_menu(move |e: &ContextMenuEvent| menu(Some(e.page_position)))
                .child(when(mention, move || {
                    view()
                        .absolute()
                        .left(px(0.0))
                        .top(px(0.0))
                        .bottom(px(0.0))
                        .w(px(theme::SPACE_1))
                        .bg(move || colors().text_primary)
                        .test_id("mention-bar")
                }))
                .child(
                    when(author, move || {
                        let face = move || {
                            view().child(card_avatar(author_face, theme::AVATAR_CHAT, || false))
                        };
                        opens_card(state, get, face, true)
                    })
                    .otherwise(move || {
                        view()
                            .w(px(theme::AVATAR_CHAT))
                            .flex_none()
                            .items_center()
                            .opacity(0.0_f32)
                            .transition_opacity()
                            .duration(|| motion::duration(theme::DURATION_FAST))
                            .group_hover(|s| s.opacity(1.0))
                            .test_id("time")
                            .child(clock(get))
                    }),
                )
                // Every block, text, picture, sticker or file, ends inside this
                // column. NSH keeps a set width even past a narrower
                // parent, so no block sets a width wider than the column.
                // The file card sets a max width. A picture's box, at
                // most PICTURE_MAX, and a sticker's are narrower than the column.
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(theme::SPACE_1))
                        .child(when(author, move || {
                            let who = move || {
                                view()
                                    .flex_row()
                                    .items_center()
                                    .min_w(px(0.0))
                                    .flex_shrink(1.0)
                                    .gap(px(theme::SPACE_4))
                                    .child(name_line(
                                        move || get().name,
                                        move || get().suffix,
                                        false,
                                        theme::FONT_MESSAGE_AUTHOR,
                                        move || colors().text_primary,
                                        || FontWeight(theme::FONT_MESSAGE_AUTHOR.weight),
                                    ))
                                    .child(when(move || get().bot, bot_badge))
                            };
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(theme::SPACE_4))
                                .test_id("author")
                                .child(opens_card(state, get, who, false))
                                .child(when(sending, spinner).otherwise(move || clock(get)))
                        }))
                        .child(when(
                            move || get().reply.is_some(),
                            move || quote(chat, get),
                        ))
                        .child(when(
                            move || !get().text.is_empty() || failed(),
                            move || {
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(theme::SPACE_3))
                                    .test_id("body")
                                    .opacity(move || {
                                        if sending() {
                                            theme::OPACITY_SENDING
                                        } else {
                                            1.0
                                        }
                                    })
                                    .child(
                                        said_text(move || {
                                            state.live.text_runs(Shell::chat_shown(state), &get())
                                        })
                                        .font(theme::FONT_MESSAGE_BODY)
                                        .text_color(move || {
                                            if mention() {
                                                colors().text_primary
                                            } else {
                                                colors().text_body
                                            }
                                        })
                                        .flex_shrink(1.0),
                                    )
                                    .child(when(move || sending() && !author(), spinner))
                                    .child(when(failed, move || {
                                        icon("alert", theme::ICON_SM, move || colors().danger)
                                    }))
                            },
                        ))
                        .child(when(
                            move || get().image.is_some(),
                            move || picture(state, get, menu),
                        ))
                        .child(when(
                            move || get().sticker.is_some(),
                            move || crate::stickers::message(get),
                        ))
                        .child(when(
                            move || get().file.is_some(),
                            move || file(state, get, menu),
                        ))
                        .child(when(failed, move || failed_line(state, get))),
                )
                .child(when(move || hovered.get(), move || tools(chat, get))),
        )
}

/// The line over a reply: a press goes to the message it answers, unless
/// that is recalled.
fn quote(chat: Around, get: impl Fn() -> Message + Copy + 'static) -> impl IntoElement {
    let quoted = move || Quoted::of(&get());
    let original = move || match quoted() {
        Some(Quoted::Said(original)) => Some(original),
        _ => None,
    };
    let line = move || {
        view()
            .flex_row()
            .items_center()
            .gap(px(theme::SPACE_3))
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .test_id("quote")
            .child(icon("reply", theme::ICON_XS, card_tertiary))
    };
    view()
        .flex_row()
        .child(when(
            move || original().is_some(),
            move || {
                let spoken = move || original().map(|o| o.spoken()).unwrap_or_default();
                original_line(line(), original)
                    .flex_1()
                    .focusable(true)
                    .key_feedback()
                    .role(AccessibilityRole::Button)
                    .label(move || strings::spoken(&[&spoken(), strings::GO_TO_ORIGINAL.get()]))
                    .on_press(move || {
                        let server = chat.state.server_untracked();
                        if let (Some(server), Some(original)) = (server, untracked(original)) {
                            chat.jump.to(server.key, original.seq);
                        }
                    })
            },
        ))
        .child(when(
            move || original().is_none(),
            move || {
                line().child(
                    text(move || quoted().and_then(|q| q.spoken()).unwrap_or_default())
                        .font(theme::FONT_NOTE)
                        .text_color(card_tertiary)
                        .one_line(),
                )
            },
        ))
}

/// `line` with the author and the words of a message replied to, in the
/// width the rest of it leaves: `QUOTED_NAME_MOST` is of that width.
fn original_line(line: View, original: impl Fn() -> Option<Original> + Copy + 'static) -> View {
    let said = (view().flex_1().min_w(px(0.0)))
        .flex_row()
        .gap(px(theme::SPACE_3));
    let said = said
        .child(
            text(move || original().map(|o| o.name().to_owned()).unwrap_or_default())
                .font(theme::FONT_NOTE)
                .font_weight(theme::weight(theme::WEIGHT_STRONG))
                .text_color(move || colors().text_secondary)
                .one_line()
                .flex_none()
                .max_w(relative(scene::QUOTED_NAME_MOST))
                .accessibility_elements_hidden(true),
        )
        .child(
            text(move || original().map(|o| o.words()).unwrap_or_default())
                .font(theme::FONT_NOTE)
                .text_color(card_tertiary)
                .one_line()
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .accessibility_elements_hidden(true),
        );
    line.child(said)
}

/// A bot's avatar or name, as `make` builds it, opens its card at it,
/// with a click or a right click; a person's stays as it is. The row is
/// reused for other messages, so which it is follows the message shown.
/// `spoken` makes it the one of the two that assistive technology and
/// the keyboard reach.
fn opens_card(
    state: State,
    get: impl Fn() -> Message + Copy + 'static,
    make: impl Fn() -> View + Copy + 'static,
    spoken: bool,
) -> impl IntoElement {
    when(
        move || get().bot,
        move || bot_opens_card(state, get, make(), spoken),
    )
    .otherwise(make)
}

fn bot_opens_card(
    state: State,
    get: impl Fn() -> Message + Copy + 'static,
    v: View,
    spoken: bool,
) -> View {
    let at = element_ref();
    let open = move |anchor: Option<OverlayAnchor>| {
        let server = state.server_untracked();
        let anchor = anchor.or_else(|| at.node().map(OverlayAnchor::Node));
        if let (Some(server), Some(anchor)) = (server, anchor) {
            let id = untracked(get).author;
            state.open_bot_card(state.bot, server.key, id, anchor);
        }
    };
    let v = v
        .element_ref(&at)
        .cursor_pointer()
        .on_press(move || open(None))
        .on_context_menu(move |e: &ContextMenuEvent| {
            open(Some(OverlayAnchor::Point(e.page_position)))
        });
    if !spoken {
        return v.accessibility_elements_hidden(true);
    }
    v.role(AccessibilityRole::Button)
        .label(move || strings::spoken(&[&get().name, strings::BOT.get()]))
        .focusable(true)
        .focus_ring()
        .test_id("bot-author")
}

/// The day between two days' messages, between hairlines.
fn day_line(day: impl Fn() -> Option<String> + Copy + 'static) -> impl IntoElement {
    let line = || {
        view()
            .flex_1()
            .h(px(theme::SPACE_HAIRLINE))
            .bg(move || colors().line)
    };
    view()
        .h(px(theme::ROW_DATE))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_6))
        .px(px(theme::SPACE_8))
        .test_id("day")
        .child(line())
        .child(
            text(move || day().unwrap_or_default())
                .font(theme::FONT_META)
                .font_weight(theme::weight(theme::WEIGHT_STRONG))
                .text_color(card_tertiary)
                .role(AccessibilityRole::Header),
        )
        .child(line())
}

fn clock(get: impl Fn() -> Message + Copy + 'static) -> Text {
    text(move || scene::clock(get().at_ms))
        .font(theme::FONT_META)
        .tabular_nums()
        .text_color(card_tertiary)
        .flex_none()
}

/// The time's place while a message is on its way.
fn spinner() -> impl IntoElement {
    view()
        .flex_none()
        .animate_spin()
        .accessibility_elements_hidden(true)
        .test_id("sending")
        .child(icon("spinner", theme::ICON_XS, card_tertiary))
}

/// Under a message the server did not take: a press sends it again
/// while the server is online.
fn failed_line(state: State, get: impl Fn() -> Message + Copy + 'static) -> impl IntoElement {
    text(strings::SEND_FAILED)
        .font(theme::FONT_META)
        .text_color(move || colors().danger)
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(strings::RESEND)
        .test_id("resend")
        // The row is the keyboard's stop; its menu holds 重新发送.
        .focusable(false)
        .on_press(move || act(state, &untracked(get), MessageAction::Resend))
}

/// Runs `action` on `m`, a message of the chat in view.
fn act(state: State, m: &Message, action: MessageAction) {
    if let Some(at) = untracked(|| state.conversation()) {
        state.live.message_action(&at, m.id, action);
    }
}

/// The items of a message's menu that have a key over it too.
fn has_key(item: &MessageItem) -> bool {
    match item.action {
        MessageAction::Reply | MessageAction::Copy | MessageAction::Resend => true,
        MessageAction::KeepSticker | MessageAction::Recall(_) | MessageAction::Discard => false,
    }
}

/// The keys over a message's top right while the pointer is on it: those
/// of its menu that change nothing for others, and 重新发送.
fn tools(chat: Around, get: impl Fn() -> Message + Copy + 'static) -> impl IntoElement {
    let items = computed(move || {
        let mut items = (chat.state.live).message_menu(chat.powers.get(), &get());
        items.retain(has_key);
        items
    });
    let key = move |item: MessageItem| {
        let action = item.action;
        view()
            .w(px(theme::HIT_MIN))
            .h(px(theme::HIT_MIN))
            .items_center()
            .justify_center()
            .rounded(px(theme::RADIUS_CONTROL))
            .opacity(theme::dimmed(!item.enabled))
            .disabled(!item.enabled)
            .key_feedback()
            .hover(move |s| s.bg(colors().fill_pressed))
            .role(AccessibilityRole::Button)
            .label(action.label())
            .tooltip(tip(action.label()))
            .test_id(&format!("{}-key", action.id()))
            .child(icon(action.icon(), theme::ICON_SM, move || {
                colors().text_secondary
            }))
            .on_press(move || act(chat.state, &untracked(get), action))
    };
    when(
        move || items.with(|i| !i.is_empty()),
        move || {
            view()
                .absolute()
                .top(px(-theme::SPACE_6))
                .right(px(theme::SPACE_8))
                .flex_row()
                .rounded(px(theme::RADIUS_CONTROL))
                .bg(move || colors().surface_popover)
                .style_with(move |s| s.shadow(box_shadow(shadows().shadow_e3)))
                .test_id("message-keys")
                .child(each(
                    move || items.get(),
                    |i| (i.action.id(), i.enabled),
                    move |item, _| key(item.get_untracked()),
                ))
        },
    )
}

/// Shows the menu of `m`, `Live::message_menu`, at the pointer or by the
/// message.
fn message_menu(chat: Around, m: &Message, at: Option<Point<Points>>) {
    let items = untracked(|| (chat.state.live).message_menu(chat.powers.get(), m));
    let Some(place) = untracked(|| chat.state.conversation()).filter(|_| !items.is_empty()) else {
        return;
    };
    let id = m.id;
    let items = items.into_iter().map(|MessageItem { action, enabled }| {
        let place = place.clone();
        MenuItem::new(action.label().get())
            .disabled(!enabled)
            .destructive(action.is_danger())
            .on_select(move || chat.state.live.message_action(&place, id, action))
    });
    let items: Vec<_> = items.collect();
    drop(match at {
        Some(at) => popup_menu_at(items, at),
        None => popup_menu(items),
    });
}

/// A notice as a chat row: an icon in the avatars' column, then who in
/// bold and what they did.
fn notice_row(
    mark: impl Fn() -> (&'static str, Rgba) + Copy + 'static,
    who: impl Fn() -> Option<String> + Copy + 'static,
    what: impl Fn() -> String + Copy + 'static,
) -> View {
    view()
        .min_h(px(theme::NOTICE_HEIGHT))
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(theme::MESSAGE_GUTTER))
        .px(px(theme::SPACE_8))
        .accessible(true)
        .label(move || match who() {
            Some(who) => strings::did(&who, &what()),
            None => what(),
        })
        .child(
            view()
                .w(px(theme::AVATAR_CHAT))
                .flex_none()
                .items_center()
                .child(dynamic(move || {
                    let (name, ink) = mark();
                    icon(name, theme::ICON_ROW, move || ink)
                })),
        )
        .child(
            text("")
                .font(theme::FONT_BODY)
                .flex_1()
                .min_w(px(0.0))
                .one_line()
                .child(
                    text(move || who().unwrap_or_default())
                        .font_weight(theme::weight(theme::WEIGHT_STRONG))
                        .text_color(move || colors().text_primary),
                )
                .child(
                    text(move || match who() {
                        Some(_) => format!(" {}", what()),
                        None => what(),
                    })
                    .text_color(move || colors().text_secondary),
                ),
        )
}

/// A message's picture in a box of its shape, which a press opens whole.
/// A failed message's press opens its `menu` instead.
fn picture(
    state: State,
    get: impl Fn() -> Message + Copy + 'static,
    menu: impl Fn(Option<Point<Points>>) + Copy + 'static,
) -> impl IntoElement {
    let image = move || get().image.expect("shown only with a picture");
    let shown = move || images::thumbnail(&image());
    let failed = move || get().delivery == Delivery::Failed;
    let opens = move || images::opens(&image()) && !failed();
    view()
        .w(move || px(images::picture_box(&image()).0))
        .h(move || px(images::picture_box(&image()).1))
        .mt(px(theme::SPACE_1))
        .items_center()
        .justify_center()
        .overflow_hidden()
        .rounded(px(theme::RADIUS_PICTURE))
        .border(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line)
        .bg(move || colors().surface_input)
        .role(AccessibilityRole::Button)
        .label(move || {
            if failed() {
                strings::NOT_SENT
            } else if shown() == Shown::Expired {
                strings::IMAGE_EXPIRED
            } else {
                strings::OPEN_IMAGE
            }
            .get()
        })
        .focusable(opens)
        .test_id("picture")
        .tile_feedback()
        .on_press(move |event: &PressEvent| {
            if untracked(failed) {
                return menu(None);
            }
            let server = untracked(|| opens().then(|| state.live.server()).flatten());
            if let Some(server) = server {
                state.picture_source.set((event.clicks > 0).then(|| {
                    let (w, h) = images::picture_box(&untracked(image));
                    bounds(event.page_position - event.position, size(px(w), px(h)))
                }));
                state.live.open_picture(server.key, &untracked(get));
            }
        })
        .child(dynamic(move || match shown() {
            Shown::Picture(path) => nsh_core::prelude::image(path.to_string_lossy().into_owned())
                .size_full()
                .test_id("thumbnail")
                .into_element(),
            Shown::Waiting => icon("image", theme::ICON_EMPTY, card_tertiary),
            Shown::Expired => text(strings::IMAGE_EXPIRED)
                .font(theme::FONT_META)
                .text_color(card_tertiary)
                .into_element(),
        }))
}

/// A message's file as a card: its icon block, name and size, which a
/// press saves where the user chooses. A failed message's press opens its
/// `menu` instead.
fn file(
    state: State,
    get: impl Fn() -> Message + Copy + 'static,
    menu: impl Fn(Option<Point<Points>>) + Copy + 'static,
) -> impl IntoElement {
    let file = move || get().file.expect("shown only with a file");
    let failed = move || get().delivery == Delivery::Failed;
    let saves = move || files::reachable(&file()) && !failed();
    let detail = move || files::detail(&file());
    view()
        .max_w(px(theme::FILE_WIDTH))
        .min_h(px(theme::FILE_CARD))
        .mt(px(theme::SPACE_1))
        .px(px(theme::SPACE_5))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_5))
        .rounded(px(theme::RADIUS_PICTURE))
        .border(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line)
        .bg(move || colors().surface_input)
        .tile_feedback()
        .role(AccessibilityRole::Button)
        .label(move || {
            let action = if failed() {
                strings::NOT_SENT
            } else {
                strings::SAVE_FILE
            };
            strings::spoken(&[action.get(), &strings::file_of(&file().name, &detail())])
        })
        .focusable(saves)
        .test_id("file")
        .on_press(move || {
            if untracked(failed) {
                return menu(None);
            }
            let server = untracked(|| saves().then(|| state.live.server()).flatten());
            if let Some(server) = server {
                state.live.save_file(server.key, &untracked(get));
            }
        })
        .child(
            view()
                .w(px(theme::FILE_ICON))
                .h(px(theme::FILE_ICON))
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(theme::RADIUS_PICTURE))
                .bg(move || colors().fill_key)
                .child(icon("file", theme::ICON_MD, move || colors().text_primary)),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(theme::SPACE_1))
                .child(
                    text(move || file().name)
                        .font(theme::FONT_BODY)
                        .font_weight(theme::weight(theme::WEIGHT_MEDIUM))
                        .text_color(move || colors().text_primary)
                        .one_line(),
                )
                .child(
                    text(detail)
                        .font(theme::FONT_META)
                        .tabular_nums()
                        .text_color(card_tertiary),
                ),
        )
}

/// Sends the files the user dropped or pasted to the chat in view, while
/// its server is online; else nothing goes, as with a draft.
fn send_chosen(state: State, chosen: impl FnOnce() -> Vec<Chosen>) {
    let at = untracked(|| state.conversation().filter(|_| state.live.online()));
    if let Some(at) = at {
        state.live.send_chosen(&at, chosen());
    }
}

/// The field to write in one frame, which Return sends, with the key of
/// the stickers at its end; the key that picks photos; and the + that picks
/// files of any type. The core sends each file as a picture if it can make
/// one, else as a file. Over it,
/// while the user writes a mention, the list of whom it may name, and
/// while they write a command, the list of the bots' commands. A reply
/// shows what it answers right over the field.
fn composer(state: State) -> impl IntoElement {
    let drafts = state.live.drafts;
    let input = Field::new();
    let picker = Picker::new(state.live, input, move || state.conversation());
    let commands = slash::Picker::new(state.live, input, move || state.conversation());
    howl_ui::bot_card::follow_fill(state.live, input, move || state.conversation());
    let draft = move || {
        state
            .conversation()
            .map(|at| drafts.with(|d| d.get(&at).to_owned()))
            .unwrap_or_default()
    };
    let write = move |text: &str| {
        if let Some(at) = untracked(|| state.conversation()) {
            drafts.update(|d| d.write(at, text));
        }
    };
    // The draft goes to the conversation it was written in, or stays. A
    // field focused as the link dropped still takes Return, and the draft
    // stays then too.
    let send = move || {
        // A name two bots declare goes nowhere until the user picks one:
        // the / list shows again, after Escape too.
        if commands.holds() {
            return;
        }
        if let Some(at) = untracked(|| state.conversation().filter(|_| state.live.online())) {
            drafts.update(|d| {
                core(|c| c.send(d, &at));
            });
        }
    };
    let attach = move || {
        if let Some(at) = untracked(|| state.conversation().filter(|_| state.live.online())) {
            state.live.pick_file(at);
        }
    };
    let picture = move || {
        if let Some(at) = untracked(|| state.conversation().filter(|_| state.live.online())) {
            state.live.pick_photos(at);
        }
    };
    let online = move || state.live.online() && Shell::chat_shown(state).is_some();
    let original = move || replies_to(state);
    let drop_reply = move || {
        if let Some(at) = untracked(|| state.conversation()) {
            state.live.reply_to(&at, None);
        }
    };
    let key = |label: Word, glyph: &'static str| {
        crate::look::header_key(move || glyph, move || label, || false).disabled(move || !online())
    };
    let field = view()
        .flex_1()
        .min_w(px(0.0))
        .h(px(theme::INPUT_HEIGHT))
        .focus_within(|s| s.border_color(|| colors().action))
        .transition_colors()
        .duration(|| motion::duration(theme::DURATION_FAST))
        .px(px(theme::SPACE_6))
        .flex_row()
        .items_center()
        .bg(move || colors().surface_input)
        .border(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line);
    let field = if crate::parts::fluent() {
        field
            .rounded(px(theme::RADIUS_FLUENT_ROW))
            .border_b(px(theme::BORDER_STRONG))
            .border_color(move || colors().line_strong)
    } else {
        field.rounded_full()
    };
    let row = view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_3))
        .child(
            field
                .child(
                    theme::field()
                        .value(draft)
                        .element_ref(&input.at)
                        .on_change(move |v: &str| write(v))
                        .on_selection_change(move |s: &Selection| input.selected(s))
                        .on_focus(move || input.focus(true))
                        .on_blur(move || input.focus(false))
                        .on_submit(move |_: &str| send())
                        .paste_max_size(files::READ_MAX)
                        .on_paste(move |e: &PasteEvent| send_chosen(state, || files::pasted(e)))
                        .disabled(move || !online())
                        .placeholder(move || strings::write_to(&state.chat_channel_name()))
                        .label(strings::WRITE)
                        .test_id("message")
                        .flex_1()
                        .min_w(px(0.0))
                        .h_full()
                        .bg(move || colors().clear)
                        .font(theme::FONT_MESSAGE_BODY)
                        .text_color(move || colors().text_primary),
                )
                .child(crate::stickers::key(state)),
        )
        .child(
            key(strings::SEND_IMAGE, "image")
                .test_id("attach-image")
                .on_press(picture),
        )
        .child(
            key(strings::SEND_FILE, "plus")
                .test_id("attach")
                .on_press(attach),
        );
    view()
        .relative()
        .flex_none()
        .px(px(theme::SPACE_6))
        .pt(move || {
            px(match original() {
                Some(_) => theme::SPACE_2,
                None => theme::SPACE_6,
            })
        })
        .pb(px(theme::SPACE_8))
        .gap(px(theme::SPACE_2))
        .opacity(move || theme::dimmed(!online()))
        .test_id("composer")
        .child(when(
            move || original().is_some(),
            move || reply_bar(original, drop_reply),
        ))
        .child(row)
        // A list open over the field takes Escape first.
        .child(when(
            move || original().is_some() && input.focused() && !picker.shows() && !commands.shows(),
            move || {
                on_key_with(
                    "escape",
                    KeyOptions {
                        when: When::Always,
                        ..KeyOptions::default()
                    },
                    move |_| drop_reply(),
                );
                view().absolute()
            },
        ))
        .child(mention_list(state, picker))
        .child(command_list(state, commands))
}

/// The message the draft of the chat in view answers.
fn replies_to(state: State) -> Option<Original> {
    let at = state.conversation()?;
    (state.live.drafts).with(|d| d.reply(&at).cloned())
}

/// Over the field while the user writes a reply: whose message it answers,
/// what that says, and the key that drops it.
fn reply_bar(
    original: impl Fn() -> Option<Original> + Copy + 'static,
    drop_reply: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let line = view()
        .h(px(theme::HIT_MIN))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_3))
        .pl(px(theme::SPACE_7))
        .pr(px(theme::SPACE_1))
        .role(AccessibilityRole::Group)
        .label(move || {
            original()
                .map(|o| strings::said(&strings::replying_to(o.name()), &o.words()))
                .unwrap_or_default()
        })
        .test_id("reply-bar")
        .child(icon("reply", theme::ICON_SM, card_tertiary))
        .child(
            text(strings::REPLY)
                .font(theme::FONT_NOTE)
                .text_color(card_tertiary)
                .flex_none()
                .accessibility_elements_hidden(true),
        );
    original_line(line, original).child(
        view()
            .w(px(theme::HIT_MIN))
            .h(px(theme::HIT_MIN))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(theme::RADIUS_CONTROL))
            .key_feedback()
            .hover(move |s| s.bg(colors().fill_pressed))
            // The field keeps the focus; Escape does the same there.
            .focusable(false)
            .role(AccessibilityRole::Button)
            .label(strings::CANCEL_REPLY)
            .tooltip(tip(strings::CANCEL_REPLY))
            .test_id("cancel-reply")
            .on_press(drop_reply)
            .child(icon("x", theme::ICON_SM, move || colors().text_secondary)),
    )
}

/// Whom the `@` before the caret may name, over the composer, while the
/// field has the focus: by group, `picker::SHOWN` rows, then it scrolls. A
/// click picks; Up and Down move the highlight, Return and Tab pick it,
/// and Escape closes the list until the query changes. While it shows,
/// Return picks and sends nothing.
fn mention_list(state: State, picker: Picker) -> impl IntoElement {
    when(
        move || picker.shows(),
        move || {
            list_keys(
                move |by| picker.step(by),
                move || picker.choose(),
                move || picker.close(),
            );
            list_surface(state)
                .label(strings::MENTION)
                .test_id("mentions")
                .child(
                    scroll()
                        .max_h(move || px(list_height(&picker.rows())))
                        .child(each(
                            move || picker.rows(),
                            |r: &Row| r.id,
                            move |row, _| mention_row(picker, row),
                        )),
                )
        },
    )
}

/// The keys a list over the composer takes from the field while it shows:
/// Up and Down, held too, move the highlight; Return and Tab pick it;
/// Escape closes the list.
fn list_keys(
    step: impl Fn(isize) + Copy + 'static,
    choose: impl Fn() + Copy + 'static,
    close: impl Fn() + Copy + 'static,
) {
    // The field has the focus and would take these keys itself.
    let keys = || KeyOptions {
        when: When::Always,
        ..KeyOptions::default()
    };
    let held = || KeyOptions {
        repeat: true,
        ..keys()
    };
    on_key_with("up", held(), move |_| step(-1));
    on_key_with("down", held(), move |_| step(1));
    on_key_with("enter", keys(), move |_| choose());
    on_key_with("tab", keys(), move |_| choose());
    on_key_with("escape", keys(), move |_| close());
}

/// A list's surface over the composer.
fn list_surface(state: State) -> View {
    crate::controls::popover_surface()
        .absolute()
        .left(px(theme::SPACE_6))
        .right(px(theme::SPACE_6))
        // Over the composer: its field, the bar of a reply and its padding,
        // then a gap.
        .bottom(move || {
            let top = match replies_to(state) {
                Some(_) => theme::SPACE_2 + theme::HIT_MIN + theme::SPACE_2,
                None => theme::SPACE_6,
            };
            px(top + theme::INPUT_HEIGHT + theme::SPACE_8 + theme::SPACE_4)
        })
        .p(px(theme::SPACE_3))
        // A press on a row would end the field's editing first, its blur
        // would hide the list, and the click would pick nothing.
        .focusable(false)
        .role(AccessibilityRole::List)
}

/// The commands of the bots that hear them, over the composer, while the
/// draft starts with `/` and a name the caret is in, or names a command
/// two bots declare and no pick was made: `picker::SHOWN` rows, then it
/// scrolls. Keys and clicks as in the mention list.
fn command_list(state: State, picker: slash::Picker) -> impl IntoElement {
    when(
        move || picker.shows(),
        move || {
            list_keys(
                move |by| picker.step(by),
                move || picker.choose(),
                move || picker.close(),
            );
            list_surface(state)
                .label(strings::COMMANDS)
                .test_id("commands")
                .child(
                    scroll()
                        .max_h(move || {
                            let shown = picker.rows().len().min(picker::SHOWN);
                            px(shown as f32 * theme::ROW_TWO_LINE)
                        })
                        .child(each(
                            move || picker.rows(),
                            |r: &slash::Row| r.invoke.clone(),
                            move |row, _| command_row(picker, row),
                        )),
                )
        },
    )
}

/// One command: `/` and its name, its arguments, what it does under them,
/// and its bot at the end.
fn command_row(picker: slash::Picker, row: ReadSignal<slash::Row>) -> View {
    let get = move || row.get();
    let invoke = row.get_untracked().invoke;
    let on = {
        let invoke = invoke.clone();
        move || picker.on(&invoke)
    };
    let at = element_ref();
    effect({
        let on = on.clone();
        move || {
            if on() {
                at.reveal(RevealOptions::default().vertical(ScrollAlignment::Nearest));
            }
        }
    });
    let selected = on.clone();
    view()
        .h(px(theme::ROW_TWO_LINE))
        .px(px(theme::SPACE_5))
        .gap(px(theme::SPACE_5))
        .flex_row()
        .items_center()
        .rounded(px(theme::RADIUS_ROW))
        // `fill_selected` is the popover's own color.
        .bg(move || {
            if on() {
                colors().fill_key
            } else {
                colors().clear
            }
        })
        .hover(move |s| s.bg(move || colors().fill_pressed))
        .cursor_pointer()
        .role(AccessibilityRole::Button)
        .label(move || get().spoken())
        .accessibility_state(move || a11y_selected(selected()))
        .element_ref(&at)
        .test_id("command-row")
        .on_press(move || picker.pick(invoke.clone()))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .child(
                    text(move || get().title())
                        .font(theme::FONT_BODY_STRONG)
                        .text_color(move || colors().text_primary)
                        .one_line()
                        .child(
                            text(move || match get().args.is_empty() {
                                true => String::new(),
                                false => format!(" {}", get().args),
                            })
                            .font(theme::FONT_BODY)
                            .text_color(move || colors().text_tertiary),
                        ),
                )
                .child(
                    text(move || get().about)
                        .font(theme::FONT_META)
                        .text_color(move || colors().text_secondary)
                        .one_line(),
                ),
        )
        .child(
            view()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_2))
                .child(avatar(
                    move || face(get().face),
                    theme::AVATAR_COMMAND,
                    || false,
                ))
                .child(
                    text(move || get().bot_name())
                        .font(theme::FONT_META)
                        .text_color(move || colors().text_tertiary)
                        .one_line(),
                ),
        )
}

/// The height of the rows the list shows before it scrolls, with the
/// heads among them.
fn list_height(rows: &[Row]) -> f32 {
    let head = theme::SPACE_3 + theme::FONT_SECTION.line + theme::SPACE_2;
    (rows.iter().take(picker::SHOWN))
        .map(|r| theme::ROW_INSPECTOR + if r.opens { head } else { 0.0 })
        .sum()
}

/// One person or bot, under its group's head when it opens the group.
fn mention_row(picker: Picker, row: ReadSignal<Row>) -> View {
    let get = move || row.get();
    let id = row.get_untracked().id;
    let on = move || picker.on(id);
    let at = element_ref();
    effect(move || {
        if on() {
            at.reveal(RevealOptions::default().vertical(ScrollAlignment::Nearest));
        }
    });
    let spoken = move || {
        let r = get();
        let name = scene::full_name(&r.name, r.suffix.as_deref(), false);
        match r.bot {
            true => strings::spoken(&[&name, strings::BOT.get()]),
            false => name,
        }
    };
    view()
        .child(when(
            move || get().opens,
            move || {
                text(move || get().group.head().get())
                    .font(theme::FONT_SECTION)
                    .text_color(move || colors().text_tertiary)
                    .pt(px(theme::SPACE_3))
                    .px(px(theme::SPACE_5))
                    .pb(px(theme::SPACE_2))
                    .role(AccessibilityRole::Header)
            },
        ))
        .child(
            view()
                .h(px(theme::ROW_INSPECTOR))
                .px(px(theme::SPACE_5))
                .gap(px(theme::SPACE_5))
                .flex_row()
                .items_center()
                .rounded(px(theme::RADIUS_ROW))
                // `fill_selected` is the popover's own color.
                .bg(move || {
                    if on() {
                        colors().fill_key
                    } else {
                        colors().clear
                    }
                })
                .hover(move |s| s.bg(move || colors().fill_pressed))
                .cursor_pointer()
                .role(AccessibilityRole::Button)
                .label(spoken)
                .accessibility_state(move || a11y_selected(on()))
                .element_ref(&at)
                .test_id("mention-row")
                .on_press(move || picker.pick(id))
                .child(avatar(
                    move || face(get().face),
                    theme::AVATAR_INSPECTOR,
                    || false,
                ))
                .child(
                    view()
                        .flex_row()
                        .min_w(px(0.0))
                        .flex_shrink(1.0)
                        .child(
                            text(move || get().name)
                                .font(theme::FONT_BODY_STRONG)
                                .text_color(move || colors().text_primary)
                                .one_line()
                                .min_w(px(0.0)),
                        )
                        .child(
                            text(move || get().suffix.unwrap_or_default())
                                .font(theme::FONT_BODY_STRONG)
                                .text_color(move || colors().text_tertiary)
                                .flex_none(),
                        ),
                )
                .child(when(move || get().bot, bot_badge)),
        )
}

/// The room's notice strip over the field, as tall with a notice as
/// without, so nothing moves and nothing covers a message: the newest
/// notice by `scene::notice_lines`, which the core drops after a few
/// seconds, then 已复制邀请链接 for its own while, and why a message, a
/// picture or a file did not go. Who comes or goes shows here only when
/// the chat beside it holds no presence lines.
fn notice_strip(state: State) -> impl IntoElement {
    let why = move || state.live.composer_line(state.conversation().as_ref());
    let lines = move || {
        let copied = invite_copied(state);
        let server = state.live.server();
        let chat = server
            .as_ref()
            .and_then(|s| (state.live.chats).with(|all| all.get(&s.key).map(|c| c.channel)));
        server
            .map(|s| scene::notice_lines(&state.live.shown(s), copied, chat))
            .unwrap_or_default()
    };
    view()
        .h(px(theme::NOTICE_HEIGHT))
        .flex_none()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .child(each(lines, NoticeLine::key, move |line, _| {
            motion::enter(notice(line, card_tertiary), theme::SPACE_2, 1.0)
        }))
        .child(dynamic(move || {
            why().map(|_| motion::enter(problem(why), theme::SPACE_2, 1.0))
        }))
}

/// The room's notices while the chat is closed, which would hold them:
/// a floating line under the stage's header, gone with the notice.
pub fn toast(state: State) -> impl IntoElement {
    let lines = computed(move || {
        if Shell::chat_shown(state).is_some() {
            return Vec::new();
        }
        let copied = invite_copied(state);
        (state.live.server())
            .map(|s| scene::notice_lines(&state.live.shown(s), copied, None))
            .unwrap_or_default()
    });
    motion::arrange_on(move || {
        lines.with(|notes| notes.iter().map(NoticeLine::key).collect::<Vec<_>>())
    });
    view()
        .absolute()
        .top(px(theme::CARD_HEADER))
        .left(px(0.0))
        .right(px(0.0))
        .items_center()
        .pointer_events(PointerEvents::BoxNone)
        .child(each(
            move || lines.get(),
            NoticeLine::key,
            move |line, _| {
                crate::look::floating(
                    view()
                        .max_w(px(theme::INBOX_WIDTH))
                        .rounded(px(crate::look::radius_float())),
                )
                .map(|v| motion::enter(v.origin_top(), -theme::SPACE_4, 0.93))
                .child(notice(line, || colors().text_tertiary))
            },
        ))
}

/// A notice of the room: who and what they did; why the server refused
/// this user, which names no one; or 已复制邀请链接. `faint` inks its
/// mark: the strip stands on the card, the toast floats off it.
fn notice(line: ReadSignal<NoticeLine>, faint: fn() -> Rgba) -> View {
    let mark = move || {
        let line = line.get();
        if line.problem() {
            ("alert", colors().danger)
        } else if line == NoticeLine::Copied {
            ("check", faint())
        } else {
            ("info", faint())
        }
    };
    let who = move || match line.get() {
        NoticeLine::Room(n) => scene::notice_who(&n),
        NoticeLine::Copied => None,
    };
    let what = move || match line.get() {
        NoticeLine::Room(n) => scene::notice_action(n.kind),
        NoticeLine::Copied => strings::INVITE_COPIED,
    };
    let what = move || what().get().to_owned();
    let id = if line.get_untracked() == NoticeLine::Copied {
        "invite-copied"
    } else {
        "notice"
    };
    notice_row(mark, who, what)
        .accessibility_live_region(|| LiveRegion::Polite)
        .test_id(id)
}

/// Why a picture or a file did not go, while `line` gives it.
fn problem(line: impl Fn() -> Option<String> + Copy + 'static) -> View {
    let what = move || line().unwrap_or_default();
    notice_row(move || ("alert", colors().danger), || None, what)
        .accessibility_live_region(|| LiveRegion::Polite)
        .test_id("bad-image")
}

/// Whether an invite link for the shown server landed on the clipboard a
/// moment ago.
fn invite_copied(state: State) -> bool {
    let Some(shown) = state.live.server().map(|s| s.key) else {
        return false;
    };
    (state.invite_copied.get())
        .is_some_and(|(key, until)| key == shown && state.live.now.get() < until)
}

/// A message's text, each mention and the bot command bold on its own
/// fill, the command's bot in its tooltip, and each link underlined, as
/// `scene::text_runs` cuts it for the phone too.
fn said_text(runs: impl Fn() -> Vec<scene::TextRun> + Copy + 'static) -> Text {
    howl_ui::widgets::text_spans(
        runs,
        theme::weight(theme::WEIGHT_STRONG),
        theme::RADIUS_MENTION,
        theme::SPACE_2,
        |span, whose| span.tooltip(tip(whose)),
    )
}

/// What the chat's key does now.
pub fn toggle_word(state: State) -> impl Fn() -> Word + Copy + 'static {
    move || {
        if state.chat_open.get() {
            strings::HIDE_CHAT
        } else {
            strings::SHOW_CHAT
        }
    }
}

/// `key` shows or hides the chat panel, with the system's layout
/// animation; a dot while it is closed and the chat has a message not
/// read.
pub fn toggles(state: State, key: View) -> View {
    let open = move || state.chat_open.get();
    let unread = move || {
        !open()
            && state
                .live
                .server()
                .is_some_and(|s| state.live.chat_unread(&s))
    };
    key.accessibility_state(move || AccessibilityState {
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
    .child(motion::readout(unread, move || {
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
