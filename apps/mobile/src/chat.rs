//! The chat of the room page's channel, on a page of its own pushed over
//! it and on the watch page: the messages, older ones as the user scrolls
//! up, and a composer with the field, its sticker key and its send key,
//! then a picture key and a file key; the keyboard's send key sends too.
//! In voice or out of it, a message goes to the channel the page shows.

use std::cell::Cell;
use std::rc::Rc;

use howl_ui::core::{Delivery, Message, Older};
use howl_ui::drafts;
use howl_ui::images::{self, Shown};
use howl_ui::jump::Jump;
use howl_ui::language::Word;
use howl_ui::live::core;
use howl_ui::mention::{self, Picker};
use howl_ui::motion::{self, Feedback};
use howl_ui::picker::{self, Field};
use howl_ui::scene::{
    self, ChatPowers, ChatRow, FoldRow, Folds, Follow, Head, MessageItem, Original, PresenceRow,
    Quoted, RowKey, RunKind, Scroll, clock, name_tail, spoken_message,
};
use howl_ui::slash;
use howl_ui::strings;
use howl_ui::theme::{PHONE, SPACE_2, colors, dimmed, field, weight};
use howl_ui::widgets::{a11y_expanded, presence_did};
use nsh_core::prelude::*;
use nsh_core::{LiveRegion, TouchEvent, TouchPhase};

use crate::look::{avatar, bar_key, bot_tag, floating, icon, label, picture, reach, styled};
use crate::parts::menu_key;
use crate::state::{Page, State};

/// The name of the room page's channel, whose chat this is.
fn channel(state: State) -> String {
    let (room, id) = (state.live.room(), state.channel_open());
    (room.zip(id))
        .and_then(|(r, id)| r.channel(id).map(|c| c.name.clone()))
        .unwrap_or_default()
}

/// A message with what shows above it, by `scene::chat_rows`.
type Row = (Head, Message);

/// What each message of the list reads of the chat around it.
#[derive(Clone, Copy)]
struct Around {
    state: State,
    powers: Memo<ChatPowers>,
    jump: Jump,
}

pub fn page(state: State) -> impl IntoElement {
    nsh_base::nav_page()
        .key("chat")
        .test_id("page-chat")
        .title(strings::CHAT)
        .header_title(title(state))
        .header_title_align(nsh_core::element::HeaderTitleAlign::Left)
        .header_style_with(crate::look::header)
        .header_shadow_visible(false)
        .on_dismiss(move || state.back_from(Page::Chat))
        .child(body(
            state,
            Fit {
                above: |_| safe_area().top.0 + PHONE.hit,
                attaches: true,
            },
        ))
}

/// Where a chat stands.
#[derive(Clone, Copy)]
pub struct Fit {
    /// From the top of the screen to the chat's: a list over the composer
    /// ends below it.
    pub above: fn(State) -> f32,
    /// The composer has the picture key and the file key.
    pub attaches: bool,
}

/// The messages over the composer, which ends above the keyboard, the
/// sticker picker in its place, or the screen's end. It fills the column
/// it is in: the messages give way.
pub fn body(state: State, fit: Fit) -> View {
    let l = &PHONE;
    view()
        .flex_1()
        .min_h(px(0.0))
        .bg(move || colors().surface_window)
        .child(
            when(
                move || state.chat_open(),
                move || view().flex_1().min_h(px(0.0)).child(timeline(state)),
            )
            .otherwise(|| view().flex_1()),
        )
        .child(when(
            move || state.chat_open(),
            move || composer(state, fit),
        ))
        .child(
            view()
                .flex_none()
                .h(move || px(crate::dock::page_end(state)))
                .mt(px(l.bar_stack_gap))
                .child(crate::stickers::panel(state)),
        )
}

/// 聊天 over the channel's name.
fn title(state: State) -> impl IntoElement {
    let l = &PHONE;
    view()
        .role(AccessibilityRole::Header)
        .label(move || strings::spoken(&[strings::CHAT.get(), &channel(state)]))
        .items_center()
        .child(
            label(strings::CHAT, l.nav_title)
                .font_weight(weight(styled(l.semibold, l.regular)))
                .accessibility_elements_hidden(true),
        )
        .child(
            label(move || channel(state), l.meta)
                .text_color(move || colors().text_secondary)
                .truncate()
                .accessibility_elements_hidden(true),
        )
}

fn timeline(state: State) -> impl IntoElement {
    // Rows change only with the chat and the channels' names, so the
    // room's other changes (a mute, speech) neither redraw nor scroll the
    // list.
    let channels = computed(move || state.live.room().map(|r| r.channels).unwrap_or_default());
    let folds = signal(Folds::default());
    let rows = computed(move || {
        let chat = state.chat();
        channels
            .with(|c| folds.with(|f| chat.map(|chat| scene::chat_rows(&chat, c, f))))
            .unwrap_or_default()
    });
    let ids = computed(move || rows.with(|r| r.iter().map(ChatRow::key).collect::<Vec<_>>()));
    let oldest = computed(move || state.chat().and_then(|c| scene::oldest(&c)));
    let older = computed(move || state.chat().and_then(|c| scene::older(&c)));
    // Opening the page shows the newest message, and a new one follows by
    // `Follow`'s rule.
    let list = element_ref();
    let follow = signal(Follow::default());
    // Where the list is scrolled to, and how tall its content and the
    // list are, as they last reported. A page of older messages lands
    // above the one in view, which stays where it is: the content's
    // growth then moves the offset by as much.
    let at = Rc::new(Cell::new(Seen::default()));
    let ends = Rc::new(Cell::new(None::<(u64, RowKey)>));
    effect({
        let at = at.clone();
        move || {
            // By the oldest line's seq, not the first row's key: a page may
            // land whole under an open fold, which stays the first row.
            let now = oldest.get().zip(ids.with(|ids| ids.last().copied()));
            let before = ends.replace(now);
            let earlier = matches!(
                (before, now),
                (Some((first, last)), Some((top, end))) if end == last && top < first
            );
            let mut seen = at.get();
            // A page that only folds away leaves the content as it was, and
            // what grows it next is no page.
            seen.landing = earlier.then_some(seen.content);
            let ours = untracked(|| {
                let me = state.live.room()?.me;
                Some((me, (state.chat_server_key()?, state.chat()?.channel)))
            });
            let go = rows.with_untracked(|all| {
                let (me, chat) = ours?;
                let mut f = follow.get_untracked();
                let go = f.changed(chat, all, me);
                follow.set(f);
                let mut kept = folds.get_untracked();
                kept.keep(all, go);
                folds.set(kept);
                go
            });
            // A chat that opens, or another channel's, goes to its end at
            // once: a scroll through it would pass near its top and ask
            // for older messages.
            if go == Some(Scroll::Open) {
                seen.opened = false;
            }
            seen.following = go == Some(Scroll::Follow);
            at.set(seen);
            if let Some(go) = go {
                list.scroll_to_end(go == Scroll::Follow);
            }
        }
    });
    // The page before the oldest message, for a list near its top:
    // `Core::older` asks only while there may be one, one at a time.
    let ask = move || {
        if let (Some(server), Some(chat)) = (state.chat_server_key(), state.chat()) {
            core(|c| c.older(server, &chat));
        }
    };
    let chat = Around {
        state,
        powers: computed(move || ChatPowers::of(state.chat_server().as_ref())),
        jump: Jump::new(state.live, move || state.chat_server_key()),
    };
    // Where the messages stand scrolled to, and how high the list is.
    let screen = signal((0.0, 0.0));
    let scrolled = at.clone();
    let viewed = at.clone();
    let toggle = {
        let at = at.clone();
        move |f: &FoldRow| {
            folds.update(|all| all.toggle(f));
            let mut seen = at.get();
            seen.folding = true;
            at.set(seen);
        }
    };
    scroll()
        .flex_1()
        .test_id("messages")
        .element_ref(&list)
        .on_layout(move |b: &Bounds<Points>| {
            let mut seen = viewed.get();
            let shorter = b.size.height.0 < seen.view;
            seen.view = b.size.height.0;
            viewed.set(seen);
            screen.set((seen.offset, seen.view));
            // The keyboard took from the list, whose offset stays: a user
            // who reads at the end still sees the end.
            if shorter && follow.with_untracked(|f| f.at_end()) {
                list.scroll_to_end(false);
            }
        })
        // The system takes a drag that scrolls from the touch: a cancel.
        .on_touch(move |e: &TouchEvent| {
            if matches!(e.phase, TouchPhase::Move | TouchPhase::Cancel) {
                chat.jump.stop();
            }
        })
        .on_scroll(move |e: &ScrollEvent| {
            let mut f = follow.get_untracked();
            f.scrolled(e.offset.y.0, e.content_size.height.0, e.size.height.0);
            follow.set(f);
            let mut seen = scrolled.get();
            seen.offset = e.offset.y.0;
            scrolled.set(seen);
            screen.set((seen.offset, seen.view));
            if Follow::near_top(seen.offset) {
                untracked(ask);
            }
        })
        .child(
            view()
                .flex_grow(1.0)
                .justify_end()
                .py(px(PHONE.message_list_y))
                .opacity(move || dimmed(state.live.phase().dims_room()))
                .on_layout(move |b: &Bounds<Points>| {
                    let mut seen = at.get();
                    let content = b.size.height.0;
                    // A new row comes into view by the scroll under way, and
                    // a fold opens in place. Whatever else changes the
                    // height, as the phone turned or a message was
                    // recalled, leaves a user at the end there.
                    let following = std::mem::take(&mut seen.following);
                    let grows = b.size.width.0 == seen.width && content > seen.content;
                    let stays = !(grows && (following || seen.folding));
                    seen.width = b.size.width.0;
                    if let Some(before) = seen.landing.take()
                        && content > before
                    {
                        seen.offset += content - before;
                        seen.opened = true;
                        list.scroll_to(point(px(0.0), px(seen.offset)), false);
                    } else if !seen.opened && content > seen.view {
                        // Its end is known only now.
                        seen.opened = true;
                        list.scroll_to_end(false);
                    } else if stays && follow.with_untracked(|f| f.at_end()) {
                        list.scroll_to_end(false);
                    }
                    seen.content = content;
                    if std::mem::take(&mut seen.folding) {
                        let mut f = follow.get_untracked();
                        f.scrolled(seen.offset, content, seen.view);
                        follow.set(f);
                    }
                    at.set(seen);
                    // So short a list that even its end is near the top
                    // never scrolls there.
                    if seen.view > 0.0 && Follow::near_top(content - seen.view) {
                        untracked(ask);
                    }
                })
                .child(when(
                    move || older.get().is_some(),
                    move || older_line(move || older.get().unwrap_or_default(), ask),
                ))
                .child(each(
                    move || rows.get(),
                    ChatRow::key,
                    move |row, _| {
                        let day = move || row.with(|r| r.day().map(str::to_owned));
                        // Only a sticker asks whether it is on the screen.
                        let place = signal(None::<(f32, f32)>);
                        let on_screen = computed(move || {
                            let (top, high) = screen.get();
                            (place.get()).is_some_and(|(y, h)| y < top + high && y + h > top)
                        });
                        let sticker = row.with_untracked(|r| match r {
                            ChatRow::Message(_, m) => m.sticker.is_some(),
                            _ => false,
                        });
                        // A key names one kind of row, so the slot stays
                        // of the kind it was made for.
                        let content = match row.get_untracked() {
                            ChatRow::Message(head, m) => {
                                let said = signal((head, m));
                                effect(move || {
                                    if let ChatRow::Message(head, m) = row.get() {
                                        said.set((head, m));
                                    }
                                });
                                message(chat, said.read_only(), move || on_screen.get())
                                    .into_element()
                            }
                            ChatRow::Presence(p) => {
                                let person = signal(p);
                                effect(move || {
                                    if let ChatRow::Presence(p) = row.get() {
                                        person.set(p);
                                    }
                                });
                                presence(person.read_only()).into_element()
                            }
                            ChatRow::Fold(f) => {
                                let run = signal(f);
                                effect(move || {
                                    if let ChatRow::Fold(f) = row.get() {
                                        run.set(f);
                                    }
                                });
                                fold(run.read_only(), toggle.clone()).into_element()
                            }
                        };
                        view()
                            .when(sticker, |v| {
                                v.on_layout(move |b: &Bounds<Points>| {
                                    place.set(Some((b.origin.y.0, b.size.height.0)));
                                })
                            })
                            .child(dynamic(move || day().map(self::day)))
                            .child(content)
                    },
                )),
        )
}

/// What the chat's list last reported of itself.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    offset: f32,
    content: f32,
    width: f32,
    view: f32,
    /// The content's height before a page of older messages, until the
    /// page is laid out.
    landing: Option<f32>,
    /// The conversation went to its end once laid out.
    opened: bool,
    /// The list is on its way to a new row at its end, until that row is
    /// laid out.
    following: bool,
    /// A fold was pressed: its rows move the content's end with no scroll,
    /// so the next layout says whether the user still reads at it.
    folding: bool,
}

/// The line over the oldest message: whether older ones come as the user
/// scrolls up, are on their way, or that the chat starts there. While
/// older ones may come, a tap asks for them too: a chat whose presence rows
/// fold may be too short to scroll.
fn older_line(
    older: impl Fn() -> Older + Copy + 'static,
    ask: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let l = &PHONE;
    let words = move || scene::older_line(older());
    let more = move || older() == Older::More;
    view()
        .h(px(l.date_header))
        .items_center()
        .justify_center()
        .role(move || {
            if more() {
                AccessibilityRole::Button
            } else {
                AccessibilityRole::Text
            }
        })
        .label(move || words().get())
        .accessibility_live_region(|| LiveRegion::Polite)
        .disabled(move || !more())
        .key_feedback()
        .on_press(move || {
            if untracked(more) {
                ask();
            }
        })
        .test_id("older")
        .child(
            label(move || words().get(), l.meta)
                .text_color(move || {
                    if more() {
                        colors().text_secondary
                    } else {
                        colors().text_tertiary
                    }
                })
                .accessibility_elements_hidden(true),
        )
}

/// The line that starts a day: the date between two hairlines.
fn day(name: String) -> impl IntoElement {
    let l = &PHONE;
    let line = || view().flex_1().h(px(l.hairline)).bg(move || colors().line);
    view()
        .h(px(l.date_header))
        .px(px(l.page))
        .flex_row()
        .items_center()
        .gap(px(l.icon_text))
        .test_id("day")
        .child(line())
        .child(
            label(name.clone(), l.meta)
                .font_weight(weight(l.semibold))
                .text_color(move || colors().text_tertiary)
                .role(AccessibilityRole::Header)
                .label(name),
        )
        .child(line())
}

/// Who came or went, or whose message was recalled, as one quiet line: its
/// icon in the avatars' column, gray whatever it says, the person, what
/// they did, then its time. A long name gives way to the words and the
/// time, and a long channel name leaves room for the person.
fn presence(row: ReadSignal<PresenceRow>) -> impl IntoElement {
    let l = &PHONE;
    let faint = || colors().text_tertiary;
    quiet_row(move || row.with(|p| p.mark.icon()))
        .role(AccessibilityRole::Text)
        .label(move || row.with(PresenceRow::label))
        .test_id("presence")
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .items_baseline()
                .gap(px(SPACE_2))
                .accessibility_elements_hidden(true)
                .child(
                    label(move || row.with(|p| p.name.clone()), l.footnote)
                        .font_weight(weight(l.semibold))
                        .text_color(|| colors().text_secondary)
                        .truncate()
                        .flex_shrink(1.0)
                        .min_w(px(0.0)),
                )
                .child(
                    presence_did(move || row.with(|p| p.did.clone()), faint)
                        .text_size(px(l.footnote))
                        .truncate()
                        .flex_none()
                        .max_w(relative(scene::PRESENCE_DID_MOST)),
                ),
        )
        .child(
            label(move || clock(row.with(|p| p.at_ms)), l.meta)
                .font_family(crate::look::MONO)
                .tabular_nums()
                .text_color(faint)
                .flex_none()
                .accessibility_elements_hidden(true),
        )
}

/// The key over a run's newest people: how many more came or went, or 收起
/// while their rows show. It looks as low as their rows and takes touches
/// as tall as any.
fn fold(row: ReadSignal<FoldRow>, toggle: impl Fn(&FoldRow) + 'static) -> impl IntoElement {
    let l = &PHONE;
    quiet_row(move || row.with(FoldRow::icon))
        .hit_slop(reach(l.date_header))
        .role(AccessibilityRole::Button)
        .label(move || row.with(FoldRow::words))
        .accessibility_state(move || a11y_expanded(row.with(|f| f.open)))
        .row_feedback()
        .test_id("fold")
        .on_press(move || row.with_untracked(&toggle))
        .child(
            label(move || row.with(FoldRow::words), l.footnote)
                .text_color(|| colors().text_tertiary)
                .accessibility_elements_hidden(true),
        )
}

/// A row quieter than a message, on its grid: `glyph` in the avatars'
/// column.
fn quiet_row(glyph: impl Fn() -> &'static str + Copy + 'static) -> View {
    let l = &PHONE;
    view()
        .min_h(px(l.date_header))
        .flex_row()
        .items_center()
        .gap(px(l.message_gutter))
        .px(px(l.page))
        .py(px(l.message_y))
        .child(
            view()
                .w(px(l.avatar_message))
                .flex_none()
                .items_center()
                .text_color(|| colors().text_tertiary)
                .child(dynamic(move || icon(glyph(), l.icon_presence))),
        )
}

/// `Live::message_menu` as the system's menus take it.
fn menu_items(items: Vec<MessageItem>) -> Vec<nsh_base::MenuButtonItem> {
    let item = |MessageItem { action, enabled }: MessageItem| {
        let glyph = action.icon();
        let item = nsh_base::MenuButtonItem::new(action.id(), action.label().get())
            .disabled(!enabled)
            .destructive(action.is_danger());
        match howl_ui::icons::sf_symbol(glyph).filter(|_| crate::look::ios()) {
            Some(symbol) => item.icon(symbol),
            None => item.svg(howl_ui::icons::svg(glyph).unwrap_or_default()),
        }
    };
    items.into_iter().map(item).collect()
}

/// A message. Held, it opens the system's menu, `Live::message_menu`,
/// which says whose bot a command in it goes to; a failed one opens it
/// with a tap.
fn message(
    chat: Around,
    row: ReadSignal<Row>,
    on_screen: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let l = &PHONE;
    let state = chat.state;
    let failed = move || row.with(|(_, m)| m.delivery == Delivery::Failed);
    let spoken = move || row.with(|(_, m)| spoken_message(m));
    let menu = move || {
        let powers = chat.powers.get();
        row.with(|(_, m)| state.live.message_menu(powers, m))
    };
    let items = move || menu_items(menu());
    let choose = move |choice: &SharedString| {
        let picked = untracked(menu).into_iter();
        let picked = picked.map(|i| i.action).find(|a| a.id() == &**choice);
        if let (Some(at), Some(action)) = (untracked(|| state.chat_place()), picked) {
            let id = row.with_untracked(|(_, m)| m.id);
            state.live.message_action(&at, id, action);
        }
    };
    let whose = move || {
        let server = state.chat_server_key();
        let runs = row.with(|(_, m)| state.live.text_runs(server, m));
        runs.into_iter().find_map(|run| match run.kind {
            RunKind::Command(whose) => Some(SharedString::from(whose)),
            _ => None,
        })
    };
    let here = element_ref();
    effect(move || {
        let seq = row.with(|(_, m)| m.seq);
        let landing = chat.jump.landing().filter(|(at, _)| Some(*at) == seq);
        if let Some((_, near)) = landing {
            // A row that came with its page is laid out with this change.
            howl_ui::task::owned(async move {
                next_frame().await;
                let to = RevealOptions::default().vertical(ScrollAlignment::Center);
                here.reveal(to.animated(near));
            });
        }
    });
    let body = move || {
        message_body(chat, row, on_screen)
            .rounded(px(l.message_radius))
            .transition_colors()
            .duration(|| motion::duration(howl_ui::theme::DURATION_RELEASE))
            .bg(move || {
                if chat.jump.flashes(row.with(|(_, m)| m.seq)) {
                    colors().fill_mention
                } else {
                    colors().clear
                }
            })
    };
    view().element_ref(&here).child(
        when(failed, move || {
            menu_key()
                .relative()
                .items(items)
                .title(strings::NOT_SENT)
                .accessibility_label(move || Some(spoken().into()))
                .test_id("failed")
                .on_select(choose)
                .child(body())
        })
        .otherwise(move || {
            nsh_base::context_menu()
                .items(items)
                .disabled(move || menu().is_empty())
                .title(whose)
                .on_select(choose)
                .trigger(
                    body()
                        // One element to a screen reader, which reaches no
                        // key inside: the quote's press is its action.
                        .role(AccessibilityRole::Text)
                        .label(spoken)
                        .accessibility_actions(move || {
                            let goes = row.with(|(_, m)| original(m).is_some());
                            (goes.then(|| nsh_core::AccessibilityActionDef {
                                name: GO.into(),
                                label: Some(strings::GO_TO_ORIGINAL.get().into()),
                            }))
                            .into_iter()
                            .collect::<Vec<_>>()
                        })
                        .on_accessibility_action(move |name: &str| {
                            if name == GO {
                                go_to_original(chat, row);
                            }
                        })
                        .test_id("said"),
                )
        }),
    )
}

fn message_body(
    chat: Around,
    row: ReadSignal<Row>,
    on_screen: impl Fn() -> bool + Copy + 'static,
) -> View {
    let state = chat.state;
    let l = &PHONE;
    let m = move || row.with(|(_, m)| m.clone());
    let joined = move || row.with(|(h, _)| !h.author);
    let name = move || row.with(|(_, m)| m.name.clone());
    let delivery = move || row.with(|(_, m)| m.delivery);
    let text = move || row.with(|(_, m)| m.text.clone());
    let face = move || {
        let settings = state.live.settings.get();
        let server = state.chat_server();
        row.with(|(_, m)| images::author_face(m, settings.as_ref(), server.as_ref()))
    };
    // A bot's face and name open its card; a person's stay as they are.
    let bot = move || row.with(|(_, m)| m.bot);
    let open_card = move || {
        let author = row.with_untracked(|(_, m)| m.bot.then_some(m.author));
        if let (Some(server), Some(id)) = (untracked(|| state.chat_server_key()), author) {
            state.open_bot(server, id);
        }
    };
    view()
        .flex_row()
        .gap(px(l.message_gutter))
        .px(px(l.page))
        .py(px(l.message_y))
        .mt(move || px(if joined() { 0.0 } else { l.message_gap }))
        .child(view().w(px(l.avatar_message)).flex_none().child(when(
            move || !joined(),
            move || {
                when(bot, move || {
                    view()
                        .role(AccessibilityRole::Button)
                        .label(move || strings::spoken(&[&name(), strings::BOT.get()]))
                        .tile_feedback()
                        .test_id("author-bot")
                        .on_press(open_card)
                        .child(avatar(face, l.avatar_message, || false, || None))
                })
                .otherwise(move || avatar(face, l.avatar_message, || false, || None))
            },
        )))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(l.message_line_gap))
                .child(when(
                    move || !joined(),
                    move || {
                        view()
                            .flex_row()
                            .items_baseline()
                            .gap(px(l.message_time_gap))
                            .child(
                                view()
                                    .flex_row()
                                    .items_baseline()
                                    .min_w(px(0.0))
                                    .flex_shrink(1.0)
                                    .on_press(open_card)
                                    .child(
                                        label(name, l.emphasis)
                                            .font_weight(weight(l.bold))
                                            .text_color(move || colors().text_primary)
                                            .truncate()
                                            .flex_shrink(1.0),
                                    )
                                    .child(
                                        label(
                                            move || {
                                                row.with(|(_, m)| {
                                                    name_tail(m.suffix.as_deref(), false)
                                                })
                                            },
                                            l.emphasis,
                                        )
                                        .text_color(move || colors().text_tertiary)
                                        .flex_none(),
                                    )
                                    .child(when(
                                        move || row.with(|(_, m)| m.bot),
                                        move || bot_tag().ml(px(l.tag_gap)),
                                    )),
                            )
                            .child(
                                label(move || clock(m().at_ms), l.meta)
                                    .font_family(crate::look::MONO)
                                    .tabular_nums()
                                    .text_color(move || colors().text_tertiary),
                            )
                    },
                ))
                .child(when(
                    move || row.with(|(_, m)| m.reply.is_some()),
                    move || quote(chat, row),
                ))
                .child(when(
                    move || row.with(|(_, m)| m.image.is_some()),
                    move || picture_box(state, row),
                ))
                .child(when(
                    move || row.with(|(_, m)| m.sticker.is_some()),
                    move || crate::stickers::message(m, on_screen),
                ))
                .child(dynamic(move || {
                    let file = row.with(|(_, m)| m.file.is_some());
                    let server = untracked(|| state.chat_server()).map(|s| s.key);
                    server
                        .filter(|_| file)
                        .map(|server| crate::file::row(state, server, row))
                }))
                // A picture, a sticker or a file alone has no text line, unless to say
                // how its sending goes.
                .child(when(
                    move || !text().is_empty() || delivery() != Delivery::Sent,
                    move || {
                        view()
                            .flex_row()
                            .items_end()
                            .gap(px(l.tag_gap))
                            .child(when(
                                move || !text().is_empty(),
                                move || {
                                    said_text(move || {
                                        let server = state.chat_server().map(|s| s.key);
                                        row.with(|(_, m)| state.live.text_runs(server, m))
                                    })
                                    .text_size(px(l.body))
                                    .line_height(px(l.body_line))
                                    .text_color(move || colors().text_body)
                                    .opacity(move || {
                                        if delivery() == Delivery::Sending {
                                            l.sending_opacity
                                        } else {
                                            1.0
                                        }
                                    })
                                    .flex_shrink(1.0)
                                },
                            ))
                            .child(when(
                                move || delivery() != Delivery::Sent,
                                move || {
                                    view()
                                        .mb(px(l.message_line_gap))
                                        // Red means leave, mic off and sound
                                        // off only.
                                        .text_color(move || colors().text_secondary)
                                        .flex_row()
                                        .items_center()
                                        .gap(px(l.message_line_gap))
                                        .child(when(
                                            move || delivery() == Delivery::Failed,
                                            move || {
                                                view()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(l.message_line_gap))
                                                    .child(icon("alert", l.icon_small_key))
                                                    .child(label(strings::NOT_SENT, l.caption))
                                            },
                                        ))
                                        .child(when(
                                            move || delivery() == Delivery::Sending,
                                            || icon("clock", l.icon_small_key),
                                        ))
                                },
                            ))
                    },
                )),
        )
}

/// The accessibility action of a message that goes to what it answers.
const GO: &str = "original";

/// What the message `m` answers, while the chat can go there.
fn original(m: &Message) -> Option<Original> {
    match Quoted::of(m) {
        Some(Quoted::Said(original)) => Some(original),
        _ => None,
    }
}

fn go_to_original(chat: Around, row: ReadSignal<Row>) {
    let server = untracked(|| chat.state.chat_server_key());
    let original = row.with_untracked(|(_, m)| original(m));
    if let (Some(server), Some(original)) = (server, original) {
        chat.jump.to(server, original.seq);
    }
}

/// The line over a reply: a tap goes to the message it answers, unless
/// that is recalled.
fn quote(chat: Around, row: ReadSignal<Row>) -> impl IntoElement {
    let l = &PHONE;
    let quoted = move || row.with(|(_, m)| Quoted::of(m));
    let original = move || row.with(|(_, m)| original(m));
    let line = move || {
        view()
            .flex_row()
            .items_center()
            .gap(px(l.tag_gap))
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .text_color(|| colors().text_tertiary)
            .test_id("quote")
            .child(icon("reply", l.icon_tiny))
    };
    view()
        .flex_row()
        .child(when(
            move || original().is_some(),
            move || {
                let spoken = move || original().map(|o| o.spoken()).unwrap_or_default();
                original_line(line(), original)
                    .flex_1()
                    .hit_slop(reach(l.footnote))
                    .key_feedback()
                    .role(AccessibilityRole::Button)
                    .label(move || strings::spoken(&[&spoken(), strings::GO_TO_ORIGINAL.get()]))
                    .on_press(move || go_to_original(chat, row))
            },
        ))
        .child(when(
            move || original().is_none(),
            move || {
                line().child(
                    label(
                        move || quoted().and_then(|q| q.spoken()).unwrap_or_default(),
                        l.footnote,
                    )
                    .text_color(|| colors().text_tertiary),
                )
            },
        ))
}

/// `line` with the author and the words of a message replied to, in the
/// width the rest of it leaves: `QUOTED_NAME_MOST` is of that width.
fn original_line(line: View, original: impl Fn() -> Option<Original> + Copy + 'static) -> View {
    let l = &PHONE;
    let said = view().flex_1().min_w(px(0.0)).flex_row().gap(px(l.tag_gap));
    let said = said
        .child(
            label(
                move || original().map(|o| o.name().to_owned()).unwrap_or_default(),
                l.footnote,
            )
            .font_weight(weight(l.semibold))
            .text_color(|| colors().text_secondary)
            .truncate()
            .flex_none()
            .max_w(relative(scene::QUOTED_NAME_MOST))
            .accessibility_elements_hidden(true),
        )
        .child(
            label(
                move || original().map(|o| o.words()).unwrap_or_default(),
                l.footnote,
            )
            .text_color(|| colors().text_tertiary)
            .truncate()
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .accessibility_elements_hidden(true),
        );
    line.child(said)
}

/// A message's text, each mention and bot command bold on its own fill
/// and each link underlined, as `scene::text_runs` cuts it.
fn said_text(runs: impl Fn() -> Vec<scene::TextRun> + Copy + 'static) -> Text {
    howl_ui::widgets::text_spans(
        runs,
        weight(PHONE.semibold),
        PHONE.radius_tag,
        PHONE.mention_x,
        |span, _| span,
    )
}

/// A message's picture: a box of its shape with the thumbnail cropped to
/// fill it, empty while the thumbnail comes, or saying the server let go
/// of it. A tap opens it whole while the server may still have the full
/// one.
fn picture_box(state: State, row: ReadSignal<Row>) -> impl IntoElement {
    let l = &PHONE;
    let image = move || row.with(|(_, m)| m.image.clone());
    let shown = move || image().map(|i| images::thumbnail(&i));
    let size = move || image().map_or((0.0, 0.0), |i| images::picture_box(&i));
    let expired = move || shown() == Some(Shown::Expired);
    let opens = move || image().is_some_and(|i| images::opens(&i));
    let file = move || match shown() {
        Some(Shown::Picture(path)) => Some(path),
        _ => None,
    };
    view()
        .w(move || px(size().0))
        .max_w(relative(1.0))
        .h(move || px(size().1))
        .rounded(px(l.radius_media))
        .border(px(l.hairline))
        .border_color(move || colors().line)
        .overflow_hidden()
        .items_center()
        .justify_center()
        .bg(move || colors().surface_input)
        .role(move || {
            if opens() {
                AccessibilityRole::Button
            } else {
                AccessibilityRole::Text
            }
        })
        .label(move || {
            if expired() {
                strings::IMAGE_EXPIRED
            } else {
                strings::OPEN_IMAGE
            }
            .get()
        })
        .tile_feedback()
        .disabled(move || !opens())
        .test_id("picture")
        .on_press(move || {
            let server = untracked(|| state.chat_server().filter(|_| opens()));
            if let Some(server) = server {
                row.with_untracked(|(_, m)| state.live.open_picture(server.key, m));
            }
        })
        .child(when(
            move || file().is_some(),
            move || picture(file).test_id("thumbnail"),
        ))
        .child(when(expired, move || {
            label(strings::IMAGE_EXPIRED, l.caption)
                .text_color(move || colors().text_secondary)
                .accessibility_elements_hidden(true)
        }))
}

/// The message field with the sticker key and its send key at its end,
/// then the picture key and the file key where `fit` has them, in the
/// page's flow above the keyboard; the keyboard's send key sends too. Why
/// what the user sent went nowhere floats above them, so nothing moves, as
/// do the list of whom a mention may name while the user writes one, and
/// the list of the bots' commands while the draft starts with one. A reply
/// shows what it answers in the field's surface, over the field.
fn composer(state: State, fit: Fit) -> impl IntoElement {
    let l = &PHONE;
    let drafts = state.live.drafts;
    let input = Field::new();
    let picker = Picker::new(state.live, input, move || state.chat_place());
    let commands = slash::Picker::new(state.live, input, move || state.chat_place());
    howl_ui::bot_card::follow_fill(state.live, input, move || state.chat_place());
    let online = move || state.live.online();
    let draft = move || {
        state
            .chat_place()
            .map(|at| drafts.with(|d| d.get(&at).to_owned()))
            .unwrap_or_default()
    };
    let send = move || {
        // A name two bots declare goes nowhere until the user picks one
        // in the / list, which shows it: Return picks there on a desktop.
        // The phone's return key takes the focus first, so this asks the
        // draft, not the list.
        if commands.holds() {
            return;
        }
        if let Some(at) = untracked(|| state.chat_place().filter(|_| online())) {
            drafts.update(|d| {
                core(|c| c.send(d, &at));
            });
        }
    };
    let attach = move |glyph: &'static str, word: Word, id: &'static str| {
        bar_key(glyph)
            .label(word)
            .disabled(move || !online())
            .opacity(move || if online() { 1.0 } else { l.disabled })
            .test_id(id)
    };
    let image = attach("image", strings::ATTACH_PHOTOS, "attach-image").on_press(move || {
        if let Some(at) = untracked(|| state.chat_place().filter(|_| online())) {
            state.live.pick_photos(at);
        }
    });
    let file = attach("plus", strings::ATTACH_FILE, "attach-file")
        .on_press(move || crate::file::pick(state));
    let ready = move || online() && drafts::sendable(&draft()).is_ok();
    let send_key = view()
        .w(px(l.hit))
        .h(px(l.hit))
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_full()
        .key_feedback()
        .disabled(move || !ready())
        .role(AccessibilityRole::Button)
        .label(strings::SEND)
        .accessibility_state(move || AccessibilityState {
            disabled: !ready(),
            ..AccessibilityState::default()
        })
        .test_id("send")
        .on_press(send)
        .child(
            view()
                .size(px(l.hit - l.row_gap))
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(move || {
                    if ready() {
                        colors().action
                    } else {
                        colors().clear
                    }
                })
                .text_color(move || {
                    if ready() {
                        colors().action_on
                    } else {
                        colors().text_tertiary
                    }
                })
                .scale(move || if ready() { 1.0 } else { motion::scale(0.9) })
                .transition()
                .duration(|| motion::duration(howl_ui::theme::DURATION_RELEASE))
                .ease_out()
                .child(icon("send", l.icon)),
        );
    let original = move || replies_to(state);
    let surface = floating(
        view()
            .flex_1()
            .rounded(px(l.composer_radius))
            .focus_within(|s| s.ring(px(l.hairline)).ring_color(|| colors().action))
            .transition_colors()
            .duration(|| motion::duration(howl_ui::theme::DURATION_FAST)),
    );
    let field = view()
        .h(px(l.hit))
        .pl(px(l.field_x))
        .flex_row()
        .items_center()
        .child(
            field()
                .flex_1()
                // Offline, nothing is sent: the draft stays until the link is
                // back.
                .disabled(move || !online())
                .opacity(move || dimmed(!online()))
                .h(px(l.composer_field))
                .text_size(px(l.body))
                .placeholder(move || strings::write_to(&channel(state)))
                .value(draft)
                .element_ref(&input.at)
                .on_selection_change(move |s: &Selection| input.selected(s))
                .on_focus(move || {
                    input.focus(true);
                    state.stickers.set(false);
                })
                .on_blur(move || input.focus(false))
                .role(AccessibilityRole::Textbox)
                .label(strings::WRITE)
                .test_id("message")
                .return_key_type(ReturnKeyType::Send)
                .on_change(move |t: &str| {
                    if let Some(at) = untracked(|| state.chat_place()) {
                        drafts.update(|d| d.write(at, t));
                    }
                })
                // A field focused as the link dropped still takes Return.
                .on_submit(move |_: &str| send()),
        )
        .child(crate::stickers::key(state, input.at))
        .child(send_key);
    let surface = surface
        .child(when(
            move || original().is_some(),
            move || reply_bar(state, original),
        ))
        .child(field);
    // The keys stay by the field as the bar over it comes.
    let beside = |key: View| view().h(px(l.touch)).justify_center().child(key);
    view()
        .relative()
        .flex_none()
        .px(px(l.room_x))
        .child(unsent(state))
        .child(mention_list(state, picker, fit))
        .child(command_list(state, commands, fit))
        .child(
            view()
                .min_h(px(l.touch))
                .flex_row()
                .items_end()
                .gap(px(l.room_gap))
                .child(surface.mb(px(l.composer_inset)))
                .children(
                    (fit.attaches.then_some([image, file]).into_iter().flatten()).map(beside),
                ),
        )
}

/// The message the draft of the chat answers.
fn replies_to(state: State) -> Option<Original> {
    let at = state.chat_place()?;
    (state.live.drafts).with(|d| d.reply(&at).cloned())
}

/// How much higher the composer is while its draft is a reply: what
/// floats over it stands on the bar.
fn reply_height(state: State) -> f32 {
    match replies_to(state) {
        Some(_) => PHONE.reply_bar,
        None => 0.0,
    }
}

/// Over the field while the user writes a reply: whose message it answers,
/// what that says, and the key that drops it.
fn reply_bar(
    state: State,
    original: impl Fn() -> Option<Original> + Copy + 'static,
) -> impl IntoElement {
    let l = &PHONE;
    let line = view()
        .h(px(l.reply_bar))
        .flex_row()
        .items_center()
        .gap(px(l.tag_gap))
        .pl(px(l.field_x))
        .text_color(|| colors().text_tertiary)
        .role(AccessibilityRole::Group)
        .label(move || {
            original()
                .map(|o| strings::said(&strings::replying_to(o.name()), &o.words()))
                .unwrap_or_default()
        })
        .test_id("reply-bar")
        .child(icon("reply", l.icon_tiny))
        .child(
            label(strings::REPLY, l.footnote)
                .text_color(|| colors().text_tertiary)
                .flex_none()
                .accessibility_elements_hidden(true),
        );
    original_line(line, original).child(
        view()
            .w(px(l.hit))
            .h(px(l.reply_bar))
            .flex_none()
            .items_center()
            .justify_center()
            .hit_slop(reach(l.reply_bar))
            .text_color(|| colors().text_secondary)
            .key_feedback()
            .role(AccessibilityRole::Button)
            .label(strings::CANCEL_REPLY)
            .test_id("cancel-reply")
            .on_press(move || {
                if let Some(at) = untracked(|| state.chat_place()) {
                    state.live.reply_to(&at, None);
                }
            })
            .child(icon("x", l.icon_tiny)),
    )
}

/// Whom the `@` before the caret may name, over the composer's row while
/// the field has the focus: by group, `picker::SHOWN` rows, then it
/// scrolls.
/// A tap picks, and the keyboard stays up.
fn mention_list(state: State, picker: Picker, fit: Fit) -> impl IntoElement {
    let l = &PHONE;
    when(
        move || picker.shows(),
        move || {
            floating(
                view()
                    .absolute()
                    .left(px(l.room_x))
                    .right(px(l.room_x))
                    .bottom(move || px(l.touch + reply_height(state) + l.bar_stack_gap))
                    .pt(px(l.mention_top))
                    .pb(px(l.bar_stack_gap))
                    .rounded(px(l.mention_radius))
                    .overflow_hidden(),
            )
            .role(AccessibilityRole::List)
            .label(strings::MENTION)
            .test_id("mentions")
            .child(
                scroll()
                    // A tap would only put the keyboard down.
                    .keyboard_taps(KeyboardTaps::Always)
                    .max_h(move || px(list_height(state, &picker.rows(), fit)))
                    .child(each(
                        move || picker.rows(),
                        |r: &mention::Row| r.id,
                        move |row, _| mention_row(picker, row),
                    )),
            )
        },
    )
}

/// The height of the rows the list shows before it scrolls, with the
/// heads among them, within the room between the chat's top and the
/// composer: above the keyboard of a small phone, six rows would run past
/// the top of the screen, where no scroll reaches them.
fn list_height(state: State, rows: &[mention::Row], fit: Fit) -> f32 {
    let l = &PHONE;
    let head = l.mention_head_top + l.mention_head_line + l.mention_head_bottom;
    let rows: f32 = (rows.iter().take(picker::SHOWN))
        .map(|r| l.mention_row + if r.opens { head } else { 0.0 })
        .sum();
    rows.min(list_room(state, fit))
}

/// The most a list over the composer may take: the room between the
/// chat's top and the composer, at least one row.
fn list_room(state: State, fit: Fit) -> f32 {
    let l = &PHONE;
    // The composer's row and its gaps, the list's padding.
    let taken = (fit.above)(state)
        + crate::dock::page_end(state)
        + l.touch
        + reply_height(state)
        + 3.0 * l.bar_stack_gap
        + l.mention_top
        + l.bar_stack_gap;
    (window().height.0 - taken).max(l.mention_row)
}

/// One person or bot, under its group's head when it opens the group.
fn mention_row(picker: Picker, row: ReadSignal<mention::Row>) -> View {
    let l = &PHONE;
    let get = move || row.get();
    let id = row.get_untracked().id;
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
                label(move || get().group.head().get(), l.section_header)
                    .font_weight(weight(l.semibold))
                    .line_height(px(l.mention_head_line))
                    .text_color(move || colors().text_tertiary)
                    .pt(px(l.mention_head_top))
                    .px(px(l.group_x))
                    .pb(px(l.mention_head_bottom))
                    .role(AccessibilityRole::Header)
            },
        ))
        .child(
            view()
                .h(px(l.mention_row))
                .px(px(l.group_x))
                .gap(px(l.mention_gap))
                .flex_row()
                .items_center()
                .row_feedback()
                .role(AccessibilityRole::Button)
                .label(spoken)
                .test_id("mention-row")
                .on_press(move || picker.pick(id))
                .child(avatar(
                    move || get().face,
                    l.mention_avatar,
                    || false,
                    || None,
                ))
                .child(
                    label(move || get().name, l.name)
                        .font_weight(weight(l.semibold))
                        .text_color(move || colors().text_primary)
                        .flex_shrink(1.0)
                        .min_w(px(0.0)),
                )
                .child(
                    label(move || get().suffix.unwrap_or_default(), l.name)
                        .font_weight(weight(l.semibold))
                        .text_color(move || colors().text_tertiary)
                        .flex_none(),
                )
                .child(when(move || get().bot, bot_tag)),
        )
}

/// The commands of the bots that hear them, while the draft starts with
/// `/` and the name typed so far, over the composer's row as the mention
/// list floats: `picker::SHOWN` rows, then it scrolls. A tap writes the
/// command and records its bot, and the keyboard stays up.
fn command_list(state: State, picker: slash::Picker, fit: Fit) -> impl IntoElement {
    let l = &PHONE;
    when(
        move || picker.shows(),
        move || {
            floating(
                view()
                    .absolute()
                    .left(px(l.room_x))
                    .right(px(l.room_x))
                    .bottom(move || px(l.touch + reply_height(state) + l.bar_stack_gap))
                    .pt(px(l.mention_top))
                    .pb(px(l.bar_stack_gap))
                    .rounded(px(l.mention_radius))
                    .overflow_hidden(),
            )
            .role(AccessibilityRole::List)
            .label(strings::COMMANDS)
            .test_id("commands")
            .child(
                scroll()
                    // A tap would only put the keyboard down.
                    .keyboard_taps(KeyboardTaps::Always)
                    .max_h(move || {
                        let shown = picker.rows().len().min(picker::SHOWN);
                        px((shown as f32 * l.mention_row).min(list_room(state, fit)))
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

/// One command: `/name` and its arguments over what it does, and at the
/// end its bot.
fn command_row(picker: slash::Picker, row: ReadSignal<slash::Row>) -> View {
    let l = &PHONE;
    let get = move || row.get();
    let args = move || {
        let args = get().args;
        match args.is_empty() {
            true => args,
            false => format!(" {args}"),
        }
    };
    view()
        .h(px(l.mention_row))
        .px(px(l.group_x))
        .gap(px(l.mention_gap))
        .flex_row()
        .items_center()
        .row_feedback()
        .role(AccessibilityRole::Button)
        .label(move || get().spoken())
        .test_id("command-row")
        .on_press(move || picker.pick(row.get_untracked().invoke))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .child(
                    label("", l.name)
                        .truncate()
                        .child(
                            text(move || get().title())
                                .font_weight(weight(l.semibold))
                                .text_color(move || colors().text_primary),
                        )
                        .child(
                            text(args)
                                .font_weight(weight(l.regular))
                                .text_color(move || colors().text_tertiary),
                        ),
                )
                .child(when(
                    move || !get().about.is_empty(),
                    move || {
                        label(move || get().about, l.caption)
                            .text_color(move || colors().text_secondary)
                            .truncate()
                    },
                )),
        )
        .child(
            view()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(l.command_bot_gap))
                .child(avatar(
                    move || get().face,
                    l.command_avatar,
                    || false,
                    || None,
                ))
                .child(
                    label(move || get().bot_name(), l.caption)
                        .text_color(move || colors().text_tertiary),
                ),
        )
}

/// Why a message or file the user sent went nowhere, or why the draft
/// cannot go, while it shows: above the composer, out of the flow, so the
/// field stays where it is.
fn unsent(state: State) -> impl IntoElement {
    let l = &PHONE;
    let line = move || state.live.composer_line(state.chat_place().as_ref());
    when(
        move || line().is_some(),
        move || {
            view()
                .absolute()
                .left(px(0.0))
                .right(px(0.0))
                .bottom(move || px(l.hit + reply_height(state) + l.bar_stack_gap))
                .items_center()
                .child(
                    floating(
                        view()
                            .min_h(px(l.hit))
                            .flex_row()
                            .items_center()
                            .gap(px(l.icon_text))
                            .px(px(l.banner_x))
                            .py(px(l.banner_y))
                            .rounded(px(l.banner_radius)),
                    )
                    .role(AccessibilityRole::Text)
                    .label(move || line().unwrap_or_default())
                    .accessibility_live_region(|| LiveRegion::Polite)
                    .test_id("bad-image")
                    .child(
                        view()
                            .text_color(move || colors().danger)
                            .child(icon("alert", l.icon_row)),
                    )
                    .child(label(move || line().unwrap_or_default(), l.emphasis)),
                )
        },
    )
}
