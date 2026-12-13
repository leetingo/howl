//! The chat page of this user's channel, pushed over its room page: the
//! messages, older ones as the user scrolls up, and a composer with the
//! field and its send key, then a picture key and a file key; the
//! keyboard's send key sends too.

use std::cell::Cell;
use std::rc::Rc;

use howl_ui::core::{Delivery, Message, Older, Server};
use howl_ui::drafts;
use howl_ui::images::{self, Shown};
use howl_ui::language::Word;
use howl_ui::live::core;
use howl_ui::motion::{self, Feedback};
use howl_ui::scene::{self, Follow, Head, clock, name_tail, spoken_message};
use howl_ui::strings;
use howl_ui::theme::{PHONE, colors, dimmed, field, weight};
use nsh_core::LiveRegion;
use nsh_core::prelude::*;

use crate::look::{avatar, bar_key, floating, icon, label, picture, styled};
use crate::parts::menu_key;
use crate::state::{Page, State};

/// The name of the room page's channel, whose chat this is.
fn channel(state: State) -> String {
    let (room, id) = (state.live.room(), state.channel_open());
    (room.zip(id))
        .and_then(|(r, id)| r.channel(id).map(|c| c.name.clone()))
        .unwrap_or_default()
}

/// A message with what shows above it, by `scene::heads`.
type Row = (Head, Message);

fn rows(messages: &[Message]) -> Vec<Row> {
    scene::heads(messages)
        .into_iter()
        .zip(messages.iter().cloned())
        .collect()
}

pub fn page(state: State) -> impl IntoElement {
    let l = &PHONE;
    nsh_base::nav_page()
        .key("chat")
        .test_id("page-chat")
        .title(strings::CHAT)
        .header_title(title(state))
        .header_title_align(nsh_core::element::HeaderTitleAlign::Left)
        .header_style_with(crate::look::header)
        .header_shadow_visible(false)
        .on_dismiss(move || state.back_from(Page::Chat))
        .child(
            view()
                .flex_1()
                .bg(move || colors().surface_window)
                .child(
                    when(
                        move || state.in_open_channel(),
                        move || view().flex_1().child(timeline(state)),
                    )
                    .otherwise(|| view().flex_1()),
                )
                .child(when(
                    move || state.in_open_channel(),
                    move || composer(state),
                ))
                .child(
                    view()
                        .h(move || px(crate::dock::page_end()))
                        .mt(px(l.bar_stack_gap)),
                ),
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

pub fn timeline(state: State) -> impl IntoElement {
    // Rows change only with the chat, so the room's other changes (a
    // mute, speech) neither redraw nor scroll the list.
    let rows = computed(move || state.chat().map(|c| rows(&c.messages)).unwrap_or_default());
    let ids = computed(move || rows.with(|r| r.iter().map(|(_, m)| m.id).collect::<Vec<_>>()));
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
    let ends = Rc::new(Cell::new(None::<(i64, i64)>));
    effect({
        let at = at.clone();
        move || {
            let ids = ids.get();
            let now = ids.first().copied().zip(ids.last().copied());
            let before = ends.replace(now);
            let earlier = matches!(
                (before, now),
                (Some((first, last)), Some((top, end))) if end == last && top != first
            );
            // A chat that opens, or another channel's, goes to its end at
            // once: a scroll through it would pass near its top and ask
            // for older messages.
            let follows = before.is_some_and(|(_, last)| ids.contains(&last));
            let mut seen = at.get();
            if earlier {
                seen.landing = Some(seen.content);
            }
            if !follows {
                seen.opened = false;
            }
            at.set(seen);
            let me = untracked(|| state.live.room().map(|r| r.me));
            let messages = untracked(|| state.chat()).map(|c| c.messages);
            let (Some(me), Some(messages)) = (me, messages) else {
                return;
            };
            let mut f = follow.get_untracked();
            if f.changed(&messages, me) {
                list.scroll_to_end(follows);
            }
            follow.set(f);
        }
    });
    // The page before the oldest message, for a list near its top:
    // `Core::older` asks only while there may be one, one at a time.
    let ask = move || {
        if let (Some(server), Some(chat)) = (state.chat_server_key(), state.chat()) {
            core(|c| c.older(server, &chat));
        }
    };
    let scrolled = at.clone();
    let viewed = at.clone();
    scroll()
        .flex_1()
        .test_id("messages")
        .element_ref(&list)
        .on_layout(move |b: &Bounds<Points>| {
            let mut seen = viewed.get();
            seen.view = b.size.height.0;
            viewed.set(seen);
        })
        .on_scroll(move |e: &ScrollEvent| {
            let mut f = follow.get_untracked();
            f.scrolled(e.offset.y.0, e.content_size.height.0, e.size.height.0);
            follow.set(f);
            let mut seen = scrolled.get();
            seen.offset = e.offset.y.0;
            scrolled.set(seen);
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
                    }
                    seen.content = content;
                    at.set(seen);
                    // So short a list that even its end is near the top
                    // never scrolls there.
                    if seen.view > 0.0 && Follow::near_top(content - seen.view) {
                        untracked(ask);
                    }
                })
                .child(when(
                    move || older.get().is_some(),
                    move || older_line(move || older.get().unwrap_or_default()),
                ))
                .child(each(
                    move || rows.get(),
                    |(_, m)| m.id,
                    move |row, _| {
                        view()
                            .child(dynamic(move || row.with(|(h, _)| h.day.clone()).map(day)))
                            .child(message(state, row))
                    },
                )),
        )
}

/// What the chat's list last reported of itself.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    offset: f32,
    content: f32,
    view: f32,
    /// The content's height before a page of older messages, until the
    /// page is laid out.
    landing: Option<f32>,
    /// The conversation went to its end once laid out.
    opened: bool,
}

/// The line over the oldest message: whether older ones come as the user
/// scrolls up, are on their way, or that the chat starts there.
fn older_line(older: impl Fn() -> Older + Copy + 'static) -> impl IntoElement {
    let l = &PHONE;
    let words = move || scene::older_line(older());
    view()
        .h(px(l.date_header))
        .items_center()
        .justify_center()
        .role(AccessibilityRole::Text)
        .label(move || words().get())
        .accessibility_live_region(|| LiveRegion::Polite)
        .test_id("older")
        .child(
            label(move || words().get(), l.meta)
                .text_color(move || colors().text_tertiary)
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

/// What a failed message's menu offers. It can go again only while the
/// server is online.
fn failed_menu(server: Option<&Server>) -> Vec<nsh_base::MenuButtonItem> {
    vec![
        nsh_base::MenuButtonItem::new("resend", strings::RESEND.get())
            .disabled(!scene::can_resend(server)),
        nsh_base::MenuButtonItem::new("discard", strings::DISCARD.get()).destructive(true),
    ]
}

/// A message. A failed one opens the system's menu to send it again or
/// delete it.
fn message(state: State, row: ReadSignal<Row>) -> impl IntoElement {
    let failed = move || row.with(|(_, m)| m.delivery == Delivery::Failed);
    let spoken = move || row.with(|(_, m)| spoken_message(m));
    when(failed, move || {
        menu_key()
            .relative()
            .items(move || failed_menu(state.chat_server().as_ref()))
            .title(strings::NOT_SENT)
            .accessibility_label(move || Some(spoken().into()))
            .test_id("failed")
            .on_select(move |choice: &SharedString| {
                let id = row.with_untracked(|(_, m)| m.id);
                match choice.as_ref() {
                    "resend" => {
                        let server = untracked(|| state.chat_server());
                        core(|c| c.resend(server.as_ref(), id));
                    }
                    _ => {
                        core(|c| c.discard(id));
                    }
                }
            })
            .child(message_body(state, row))
    })
    .otherwise(move || {
        message_body(state, row)
            .role(AccessibilityRole::Text)
            .label(spoken)
    })
}

fn message_body(state: State, row: ReadSignal<Row>) -> View {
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
    view()
        .flex_row()
        .gap(px(l.message_gutter))
        .px(px(l.page))
        .py(px(l.message_y))
        .mt(move || px(if joined() { 0.0 } else { l.message_gap }))
        .child(view().w(px(l.avatar_message)).flex_none().child(when(
            move || !joined(),
            move || avatar(face, l.avatar_message, || false),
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
                                    ),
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
                    move || row.with(|(_, m)| m.image.is_some()),
                    move || picture_box(state, row),
                ))
                .child(dynamic(move || {
                    let file = row.with(|(_, m)| m.file.is_some());
                    let server = untracked(|| state.chat_server()).map(|s| s.key);
                    server
                        .filter(|_| file)
                        .map(|server| crate::file::row(state, server, row))
                }))
                // A picture or a file alone has no text line, unless to say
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
                                    said_text(move || row.with(|(_, m)| scene::mention_runs(m)))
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
                                        .selectable(true)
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

/// A message's text, each mention bold on its own fill, as
/// `scene::mention_runs` cuts it.
fn said_text(runs: impl Fn() -> Vec<scene::TextRun> + Copy + 'static) -> Text {
    howl_ui::widgets::mention_spans(
        runs,
        weight(PHONE.semibold),
        PHONE.radius_tag,
        PHONE.mention_x,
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

/// The message field with its send key at its end, then the picture key
/// and the file key, in the page's flow above the keyboard; the
/// keyboard's send key sends too. Why a chosen image or file was of no
/// use floats above them, so nothing moves.
pub fn composer(state: State) -> impl IntoElement {
    let l = &PHONE;
    let drafts = state.live.drafts;
    let online = move || state.live.online();
    let draft = move || {
        state
            .chat_place()
            .map(|at| drafts.with(|d| d.get(&at).to_owned()))
            .unwrap_or_default()
    };
    let send = move || {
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
    let field = floating(
        view()
            .flex_1()
            .h(px(l.hit))
            .pl(px(l.field_x))
            .rounded_full()
            .focus_within(|s| s.ring(px(l.hairline)).ring_color(|| colors().action))
            .transition_colors()
            .duration(|| motion::duration(howl_ui::theme::DURATION_FAST))
            .flex_row()
            .items_center(),
    )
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
    .child(send_key);
    view()
        .relative()
        .px(px(l.room_x))
        .child(unsent(state))
        .child(
            view()
                .min_h(px(l.touch))
                .flex_row()
                .items_center()
                .gap(px(l.room_gap))
                .child(field)
                .child(image)
                .child(file),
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
                .bottom(px(l.hit + l.bar_stack_gap))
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
                    .label(move || line().unwrap_or_default().get())
                    .accessibility_live_region(|| LiveRegion::Polite)
                    .test_id("bad-image")
                    .child(
                        view()
                            .text_color(move || colors().danger)
                            .child(icon("alert", l.icon_row)),
                    )
                    .child(label(move || line().unwrap_or_default().get(), l.emphasis)),
                )
        },
    )
}

#[cfg(test)]
mod tests {
    use howl_ui::core::{
        Channel, DEFAULT_RELAY_BITRATE, Failure, RELAY_BITRATES, Room, ServerKey, Status, UserId,
        VoiceQuality,
    };

    use super::*;

    fn server(status: Status) -> Server {
        Server {
            key: ServerKey([1; 32]),
            addr: "127.0.0.1:4433".into(),
            label: "杭州".into(),
            name: None,
            status,
            avatar: None,
            color: None,
            room: Some(Room {
                version: howl_client::VERSION,
                me: UserId([1; 32]),
                latency: None,
                icon: None,
                channels: vec![Channel {
                    id: howl_ui::core::ChannelId(1),
                    name: "大厅".into(),
                    icon: None,
                    quality: VoiceQuality::Standard,
                    unread: false,
                }],
                mentions: Vec::new(),
                started: Vec::new(),
                relay_bitrate: DEFAULT_RELAY_BITRATE,
                relay_ceiling: *RELAY_BITRATES.end(),
                open: false,
                members: Vec::new(),
                going: None,
                rights: Default::default(),
                notice: None,
                share: None,
                shares_known: true,
                watch: None,
                watching: None,
                watchers: Vec::new(),
                previewing: false,
                watch_layers: Default::default(),
                playback: Default::default(),
                share_problem: None,
            }),
        }
    }

    #[test]
    fn failed_menu_disables_resend_offline_and_marks_discard_destructive() {
        let retrying = server(Status::Retrying {
            attempt: 1,
            retry_at_ms: 1000,
            error: Failure::Dropped,
        });
        for offline in [failed_menu(None), failed_menu(Some(&retrying))] {
            assert_eq!(offline.len(), 2);
            assert_eq!(offline[0].id.as_ref(), "resend");
            assert_eq!(offline[0].label.as_ref(), strings::RESEND);
            assert!(offline[0].disabled);
            assert!(!offline[0].destructive);
            assert_eq!(offline[1].id.as_ref(), "discard");
            assert_eq!(offline[1].label.as_ref(), strings::DISCARD);
            assert!(!offline[1].disabled);
            assert!(offline[1].destructive);
        }

        let online = failed_menu(Some(&server(Status::Online)));
        assert!(!online[0].disabled);
        assert!(online[1].destructive);
    }
}
