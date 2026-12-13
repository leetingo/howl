//! The chat panel at the card's right, open from the stage's toggle: 聊天,
//! then the chat of this user's channel on the server in view. It reads
//! as flat rows by day, a person's messages close together under one
//! name. Scrolled near its top, it asks for older messages. Over the
//! field, the room's notice strip.

use howl_ui::core::{Delivery, Message, Older};
use howl_ui::files::{self, Chosen};
use howl_ui::images::{self, Shown};
use howl_ui::language::Word;
use howl_ui::live::{Shell, core};
use howl_ui::motion::{self, Feedback};
use howl_ui::scene::{Follow, Head, NoticeLine};
use howl_ui::theme::{self, box_shadow, colors, shadows};
use howl_ui::{scene, strings};
use nsh_core::element::desktop::{MenuItem, popup_menu, popup_menu_at};
use nsh_core::element::{FileDropEvent, set_clipboard};
use nsh_core::prelude::*;
use nsh_core::{LiveRegion, PasteEvent};

use crate::parts::{Typeset, avatar, face, icon, name_line, tip};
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
                    .bg(|| colors().surface_panel)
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

fn messages(state: State) -> Vec<Message> {
    let Some(key) = state.live.server().map(|s| s.key) else {
        return Vec::new();
    };
    state
        .live
        .chats
        .with(|all| all.get(&key).map(|c| c.messages.clone()))
        .unwrap_or_default()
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
    // Worked out once per change: each row reads its own entry.
    let rows = computed(move || {
        let all = messages(state);
        scene::heads(&all).into_iter().zip(all).collect::<Vec<_>>()
    });
    // A page of older messages lands before the rows in view: by their
    // ids the list sees it as such and keeps the rows in view in place.
    let ids = move || rows.with(|r| r.iter().map(|(_, m)| m.id).collect::<Vec<_>>());
    // Near the end, the list keeps to it as it grows; a new message of
    // this user's own goes there from anywhere, by `Follow`'s rule.
    let list = element_ref();
    let follow = signal(Follow::default());
    effect(move || {
        let all = messages(state);
        let Some(me) = untracked(|| state.live.room().map(|r| r.me)) else {
            return;
        };
        let mut f = follow.get_untracked();
        if f.changed(&all, me) {
            list.scroll_to_end(true);
        }
        follow.set(f);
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
                    virtual_list(
                        move || rows.with(Vec::len),
                        // A row is reused for other messages, so it reads
                        // its index each time, never once.
                        move |at: Position| {
                            row(state, move || rows.with(|r| r.get(at.index()).cloned()))
                        },
                    )
                    .keys(ids)
                    .header(older_line(state))
                    .alignment(ListAlignment::Bottom)
                    .follow_end(px(theme::FOLLOW_END))
                    .element_ref(&list)
                    .on_scroll(move |e: &ScrollEvent| {
                        let mut f = follow.get_untracked();
                        f.scrolled(e.offset.y.0, e.content_size.height.0, e.size.height.0);
                        follow.set(f);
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
                                colors().text_tertiary
                            }
                        })
                        .accessibility_elements_hidden(true),
                )
        },
    )
}

/// One message: nothing while the list reads past the end, as it does a
/// step after the messages shrink, when the user changes channel.
fn row(
    state: State,
    at: impl Fn() -> Option<(Head, Message)> + Copy + 'static,
) -> impl IntoElement {
    // One slot, not keyed by message: the row is reused for others.
    each(
        move || at().into_iter().collect::<Vec<_>>(),
        |_| (),
        move |row, _| said(state, move || row.get()),
    )
}

/// A message with the day over it where a new day starts. The first of
/// a group shows the avatar, the name and the time; a message that
/// continues it shows its content only, and its time on hover. A row
/// that mentions this user sits on the mention fill with a bar at its
/// left.
fn said(state: State, row: impl Fn() -> (Head, Message) + Copy + 'static) -> impl IntoElement {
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
    let menu = move |at: Option<Point<Points>>| message_menu(state, untracked(get), at);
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
                .bg(move || {
                    if mention() {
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
                        avatar(author_face, theme::AVATAR_CHAT, || false)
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
                // Every block, text, picture or file, ends inside this
                // column. NSH keeps a set width even past a narrower
                // parent, so no block sets a width wider than the column.
                // The file card sets a max width. A picture's box, at
                // most PICTURE_MAX, is narrower than the column.
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(theme::SPACE_1))
                        .child(when(author, move || {
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(theme::SPACE_4))
                                .test_id("author")
                                .child(name_line(
                                    move || get().name,
                                    move || get().suffix,
                                    false,
                                    theme::FONT_MESSAGE_AUTHOR,
                                    move || colors().text_primary,
                                    || FontWeight(theme::FONT_MESSAGE_AUTHOR.weight),
                                ))
                                .child(when(sending, spinner).otherwise(move || clock(get)))
                        }))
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
                                        said_text(move || scene::mention_runs(&get()))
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
                            move || get().file.is_some(),
                            move || file(state, get, menu),
                        ))
                        .child(when(failed, move || failed_line(state, get))),
                )
                .child(when(move || hovered.get(), move || tools(state, get))),
        )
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
                .text_color(move || colors().text_tertiary)
                .role(AccessibilityRole::Header),
        )
        .child(line())
}

fn clock(get: impl Fn() -> Message + Copy + 'static) -> Text {
    text(move || scene::clock(get().at_ms))
        .font(theme::FONT_META)
        .tabular_nums()
        .text_color(move || colors().text_tertiary)
        .flex_none()
}

/// The time's place while a message is on its way.
fn spinner() -> impl IntoElement {
    view()
        .flex_none()
        .animate_spin()
        .accessibility_elements_hidden(true)
        .test_id("sending")
        .child(icon("spinner", theme::ICON_XS, move || {
            colors().text_tertiary
        }))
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
        .on_press(move || resend(state, untracked(get).id))
}

fn resend(state: State, id: i64) {
    let server = untracked(|| state.live.server());
    if scene::can_resend(server.as_ref()) {
        core(|c| c.resend(server.as_ref(), id));
    }
}

/// The keys over a message's top right while the pointer is on it: 复制
/// for its text, and 重新发送 for a failed one.
fn tools(state: State, get: impl Fn() -> Message + Copy + 'static) -> impl IntoElement {
    let key = |name: &'static str, label: Word, id: &'static str| {
        view()
            .w(px(theme::HIT_MIN))
            .h(px(theme::HIT_MIN))
            .items_center()
            .justify_center()
            .rounded(px(theme::RADIUS_CONTROL))
            .key_feedback()
            .hover(move |s| s.bg(colors().fill_pressed))
            .role(AccessibilityRole::Button)
            .label(label)
            .tooltip(tip(label))
            .test_id(id)
            .child(icon(name, theme::ICON_SM, move || colors().text_secondary))
    };
    view()
        .absolute()
        .top(px(-theme::SPACE_6))
        .right(px(theme::SPACE_8))
        .flex_row()
        .rounded(px(theme::RADIUS_CONTROL))
        .bg(move || colors().surface_popover)
        .style_with(move |s| s.shadow(box_shadow(shadows().shadow_e3)))
        .child(when(
            move || !get().text.is_empty(),
            move || {
                key("copy", strings::COPY, "copy").on_press(move || {
                    drop(set_clipboard(untracked(get).text));
                })
            },
        ))
        .child(when(
            move || get().delivery == Delivery::Failed,
            move || {
                key("rotate", strings::RESEND, "resend-key")
                    .on_press(move || resend(state, untracked(get).id))
            },
        ))
}

/// A message's menu: 复制 for its text; for a failed one, 重新发送 and
/// 删除.
fn message_menu(state: State, m: Message, at: Option<Point<Points>>) {
    let mut items = Vec::new();
    if !m.text.is_empty() {
        let words = m.text.clone();
        items.push(MenuItem::new(strings::COPY.get()).on_select(move || {
            drop(set_clipboard(words.clone()));
        }));
    }
    if m.delivery == Delivery::Failed {
        let id = m.id;
        let server = move || untracked(|| state.live.server());
        items.push(
            MenuItem::new(strings::RESEND.get())
                .disabled(!scene::can_resend(server().as_ref()))
                .on_select(move || {
                    core(|c| c.resend(server().as_ref(), id));
                }),
        );
        items.push(
            MenuItem::new(strings::DISCARD.get())
                .destructive(true)
                .on_select(move || {
                    core(|c| c.discard(id));
                }),
        );
    }
    if items.is_empty() {
        return;
    }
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
    what: impl Fn() -> Word + Copy + 'static,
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
            Some(who) => strings::did(&who, what().get()),
            None => what().get().to_owned(),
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
                        None => what().get().to_owned(),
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
                state.picture_origin.set((event.clicks > 0).then(|| {
                    let (w, h) = images::picture_box(&untracked(image));
                    point(
                        event.page_position.x - event.position.x + px(theme::half(w)),
                        event.page_position.y - event.position.y + px(theme::half(h)),
                    )
                }));
                state.live.open_picture(server.key, &untracked(get));
            }
        })
        .child(dynamic(move || match shown() {
            Shown::Picture(path) => nsh_core::prelude::image(path.to_string_lossy().into_owned())
                .size_full()
                .test_id("thumbnail")
                .into_element(),
            Shown::Waiting => icon("image", theme::ICON_EMPTY, move || colors().text_tertiary),
            Shown::Expired => text(strings::IMAGE_EXPIRED)
                .font(theme::FONT_META)
                .text_color(move || colors().text_tertiary)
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
                        .text_color(move || colors().text_tertiary),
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

/// The field to write in one frame, which Return sends; the key that
/// picks photos; and the + that picks files of any type. The core sends
/// each file as a picture if it can make one, else as a file.
fn composer(state: State) -> impl IntoElement {
    let drafts = state.live.drafts;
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
    view()
        .flex_none()
        .px(px(theme::SPACE_6))
        .pt(px(theme::SPACE_6))
        .pb(px(theme::SPACE_8))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_3))
        .opacity(move || theme::dimmed(!online()))
        .test_id("composer")
        .child(
            field.child(
                theme::field()
                    .value(draft)
                    .on_change(move |v: &str| write(v))
                    .on_submit(move |_: &str| send())
                    .paste_max_size(files::READ_MAX)
                    .on_paste(move |e: &PasteEvent| send_chosen(state, || files::pasted(e)))
                    .disabled(move || !online())
                    .placeholder(move || strings::write_to(&state.channel_name()))
                    .label(strings::WRITE)
                    .test_id("message")
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .bg(move || colors().clear)
                    .font(theme::FONT_MESSAGE_BODY)
                    .text_color(move || colors().text_primary),
            ),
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
        )
}

/// The room's notice strip over the field, as tall with a notice as
/// without, so nothing moves and nothing covers a message: the newest
/// notice by `scene::notice_lines`, as someone comes or goes, which the
/// core drops after a few seconds, then 已复制邀请链接 for its own while,
/// and why a message, a picture or a file did not go.
fn notice_strip(state: State) -> impl IntoElement {
    let why = move || state.live.composer_line(state.conversation().as_ref());
    let lines = move || {
        let copied = invite_copied(state);
        (state.live.server())
            .map(|s| scene::notice_lines(&state.live.shown(s), copied))
            .unwrap_or_default()
    };
    view()
        .h(px(theme::NOTICE_HEIGHT))
        .flex_none()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .child(each(lines, NoticeLine::key, move |line, _| {
            motion::enter(notice(line), theme::SPACE_2, 1.0)
        }))
        .child(dynamic(move || {
            why().map(|word| motion::enter(problem(word), theme::SPACE_2, 1.0))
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
            .map(|s| scene::notice_lines(&state.live.shown(s), copied))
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
                .child(notice(line))
            },
        ))
}

/// A notice of the room: who and what they did; why the server refused
/// this user, which names no one; or 已复制邀请链接.
fn notice(line: ReadSignal<NoticeLine>) -> View {
    let mark = move || {
        let line = line.get();
        if line.problem() {
            ("alert", colors().danger)
        } else if line == NoticeLine::Copied {
            ("check", colors().text_tertiary)
        } else {
            ("info", colors().text_tertiary)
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
    let id = if line.get_untracked() == NoticeLine::Copied {
        "invite-copied"
    } else {
        "notice"
    };
    notice_row(mark, who, what)
        .accessibility_live_region(|| LiveRegion::Polite)
        .test_id(id)
}

/// Why a picture or a file did not go.
fn problem(line: Word) -> View {
    notice_row(move || ("alert", colors().danger), || None, move || line)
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

/// A message's text, each mention bold on its own fill, as
/// `scene::mention_runs` cuts it for the phone too.
fn said_text(runs: impl Fn() -> Vec<scene::TextRun> + Copy + 'static) -> Text {
    howl_ui::widgets::mention_spans(
        runs,
        theme::weight(theme::WEIGHT_STRONG),
        theme::RADIUS_MENTION,
        theme::SPACE_2,
    )
}
