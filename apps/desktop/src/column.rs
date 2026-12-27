//! The card's first column: the shown server's name with its menu, 加入语音
//! out of voice, and the invite key, then every channel with the people
//! in its voice, then 不在语音 with the people online in no voice, and
//! last 机器人 with the server's bots. A press on a channel joins its
//! voice, out of voice too; a right-click opens its menu: 查看消息, and
//! for an admin 重命名 and 新建频道, which edit the name in place, and
//! 删除频道.
//! A person in voice dragged onto another channel moves there (`drag`);
//! the channel that would take them shows an accent outline.

use howl_ui::core::{Channel, ChannelId, Member, Room, Server, ServerKey};
use howl_ui::images::Shown;
use howl_ui::invite::FieldProblem;
use howl_ui::language::Word;
use howl_ui::live::{confirmed, core};
use howl_ui::motion::{self, Feedback, Highlight};
use howl_ui::scene::{self, ChannelAction, Mark, StatusLine};
use howl_ui::task::owned;
use howl_ui::theme::{self, colors};
use howl_ui::update::AvailableUpdate;
use howl_ui::{images, share, strings};
use nsh_core::AccessibilityValue;
use nsh_core::prelude::*;

use crate::controls::{Button, button};
use crate::drag;
use crate::look::{self, header_key};
use crate::parts::{
    Typeset, admin_badge, bot_badge, card_avatar, card_selected, card_tertiary, face_of,
    game_picture, icon, icon_picture, live_badge, mark_slot, name_line, tip_of, unread_dot,
    you_tag,
};
use crate::popup::{self, ActionMenu, At, MenuItem, action_menu};
use crate::rail;
use crate::state::State;
use crate::volume::ask;

/// The channel name the column edits in place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Editing {
    Name(ChannelId),
    New,
}

/// Names a channel on `server`: `Some` renames it, `None` creates one.
pub fn name_channel(
    server: ServerKey,
    channel: Option<ChannelId>,
    name: &str,
) -> Result<(), FieldProblem> {
    let mut res = Ok(());
    core(|c| {
        res = match channel {
            Some(id) => c.rename_channel(server, id, name),
            None => c.create_channel(server, name),
        }
    });
    res
}

/// Deletes `channel`, named `name`, once the admin confirmed it.
pub fn delete_channel(server: ServerKey, channel: ChannelId, name: &str) {
    confirmed(scene::delete_channel_confirm(name), ask, move || {
        core(|c| c.delete_channel(server, channel));
    });
}

pub fn column(state: State) -> impl IntoElement {
    let dim = move || state.live.phase().dims_room();
    let editing = signal(None::<Editing>);
    // The channel whose chat shows; the accent marks where the voice is.
    let highlight = Highlight::track(move || state.live.room().and_then(|r| scene::viewed(&r)));
    // Another server's channels are not this one's to edit.
    let shown = computed(move || state.live.server().map(|s| s.key));
    effect(move || {
        let _ = shown.get();
        editing.set(None);
    });
    let list = element_ref();
    state.mover.part(drag::Part::List, list);
    view()
        .w(px(theme::COLUMN_WIDTH))
        .flex_none()
        .border_r(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line)
        .child(header(state))
        .child(dynamic(move || {
            state
                .updater
                .banner_update()
                .map(|u| update_banner(state, u))
        }))
        .child(
            scroll()
                .flex_1()
                .min_h(px(0.0))
                .test_id("tree")
                .element_ref(&list)
                .on_scroll(move |_: &ScrollEvent| state.mover.shifted())
                .child(
                    view()
                        .px(px(theme::SPACE_4))
                        .pt(px(theme::SPACE_2))
                        .pb(px(theme::COLUMN_FOOT))
                        .gap(px(theme::SPACE_HAIRLINE))
                        .opacity(move || theme::dimmed(dim()))
                        .child(
                            highlight
                                .marker()
                                .left(px(theme::SPACE_4))
                                .right(px(theme::SPACE_4))
                                .rounded(px(look::radius_row()))
                                .bg(card_selected)
                                .test_id("channel-highlight"),
                        )
                        .child(each(
                            channels(state),
                            |c| c.0,
                            move |c, _| channel(state, c, editing, highlight),
                        ))
                        .child(when(
                            move || editing.get() == Some(Editing::New),
                            move || {
                                name_editor(state, editing, Editing::New, String::new())
                                    .h(px(theme::ROW_CHANNEL))
                                    .px(px(theme::SPACE_4))
                            },
                        ))
                        .child(out_of_voice(state))
                        .child(bots(state)),
                ),
        )
        // The dock covers the column's foot; the guide's room sits on it.
        .child(when(
            move || crate::dock::guided(state),
            move || state.guide.room().mb(px(theme::COLUMN_FOOT)),
        ))
}

fn update_banner(state: State, update: AvailableUpdate) -> View {
    view()
        .mx(px(theme::SPACE_4))
        .mt(px(theme::SPACE_3))
        .p(px(theme::SPACE_4))
        .gap(px(theme::SPACE_3))
        .rounded(px(theme::RADIUS_CONTROL))
        .bg(move || colors().fill_key)
        .border(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line)
        .test_id("update-banner")
        .child(
            text(strings::update_available(update.version))
                .font(theme::FONT_NOTE)
                .text_color(move || colors().text_primary)
                .one_line(),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_3))
                .child(
                    button(Button::Primary, strings::UPDATE_NOW)
                        .test_id("banner-update-now")
                        .on_press(move || state.open_settings_at(crate::state::Page::General)),
                )
                .child(
                    button(Button::Text, strings::UPDATE_LATER)
                        .test_id("banner-update-later")
                        .on_press(move || state.updater.dismiss_banner()),
                ),
        )
}

/// A channel's menu: 查看消息, which shows its chat and moves nothing
/// (`scene::can_view_chat`); for an admin 重命名 and 新建频道, which edit in the column,
/// and 删除频道, which asks first.
fn channel_menu(
    state: State,
    channel: ChannelId,
    name: String,
    editing: Signal<Option<Editing>>,
    at: At,
) {
    let Some(server) = state.server_untracked() else {
        return;
    };
    let key = server.key;
    let mut items = Vec::new();
    if scene::can_view_chat(&server, channel) {
        items.push(MenuItem::new(strings::VIEW_CHAT.get()).on_select(move || {
            core(|c| c.view_chat(key, Some(channel)));
            state.chat_open.set(true);
        }));
    }
    let admin = scene::channel_menu(&server);
    if !items.is_empty() && !admin.is_empty() {
        items.push(MenuItem::separator());
    }
    for action in admin {
        if action.is_danger() {
            items.push(MenuItem::separator());
        }
        let name = name.clone();
        let item = MenuItem::new(action.label().get()).destructive(action.is_danger());
        items.push(item.on_select(move || match action {
            ChannelAction::Rename => editing.set(Some(Editing::Name(channel))),
            ChannelAction::Create => editing.set(Some(Editing::New)),
            ChannelAction::Delete => delete_channel(key, channel, &name),
        }));
    }
    popup::context_menu(items, at);
}

/// The channel's icon and its name in a field, which Return or a click
/// away saves, and Escape leaves as it was; why the name was refused under
/// it. Saved, or left with the name as it was, the column shows the
/// channel again.
fn name_editor(
    state: State,
    editing: Signal<Option<Editing>>,
    what: Editing,
    name: String,
) -> View {
    let draft = signal(name.clone());
    let problem = signal(None::<Word>);
    // The dock covers the column's foot, which the scroll that a field
    // gets with the focus does not count. This box counts it.
    let above_dock = element_ref();
    owned(async move {
        next_frame().await;
        above_dock.reveal(RevealOptions::default().vertical(ScrollAlignment::Nearest));
    });
    let close = move || {
        if editing.get_untracked() == Some(what) {
            editing.set(None);
        }
    };
    let was = name.clone();
    // A click away leaves an empty name as it was; Return says why.
    let commit = move |away: bool| {
        let next = draft.get_untracked();
        let channel = match what {
            Editing::Name(id) => Some(id),
            Editing::New => None,
        };
        let empty = next.trim().is_empty() && (away || channel.is_none());
        let server = state.server_untracked().map(|s| s.key);
        let Some(server) = server.filter(|_| next != name && !empty) else {
            return close();
        };
        match name_channel(server, channel, &next) {
            Ok(()) => close(),
            Err(why) => problem.set(Some(why.line())),
        }
    };
    let id = match what {
        Editing::Name(id) => format!("rename-channel-{}", id.0),
        Editing::New => "new-channel".to_owned(),
    };
    view()
        .relative()
        .gap(px(theme::SPACE_1))
        .child(
            view()
                .absolute()
                .inset_0()
                .bottom(px(-theme::COLUMN_FOOT))
                .pointer_events(PointerEvents::None)
                .element_ref(&above_dock),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_4))
                .child(icon("channel", theme::ICON_ROW, card_tertiary))
                .child(
                    theme::field()
                        .value(move || draft.get())
                        .on_change(move |v: &str| {
                            draft.set(v.to_owned());
                            problem.set(None);
                        })
                        // The field loses the focus next, which would save
                        // what stands in it.
                        .on_key_press(move |key: &str| {
                            if key == "Escape" {
                                draft.set(was.clone());
                            }
                        })
                        .on_blur({
                            let commit = commit.clone();
                            move || commit(true)
                        })
                        .on_submit(move |_: &str| commit(false))
                        // Return with a name refused keeps the field and
                        // says why under it.
                        .submit_behavior(SubmitBehavior::Submit)
                        .auto_focus(true)
                        .select_text_on_focus(true)
                        .placeholder(strings::CHANNEL_NAME)
                        .label(strings::CHANNEL_NAME)
                        .test_id(id.as_str())
                        .flex_1()
                        .min_w(px(0.0))
                        .font(theme::FONT_TREE)
                        .text_color(move || colors().text_primary),
                ),
        )
        .child(when(
            move || problem.get().is_some(),
            move || {
                text(move || problem.get().unwrap_or_default().get())
                    .font(theme::FONT_NOTE)
                    .text_color(move || colors().danger)
                    .pl(px(theme::ICON_ROW + theme::SPACE_4))
                    .test_id("channel-name-error")
            },
        ))
}

fn channels(state: State) -> impl Fn() -> Vec<(ChannelId, Channel)> {
    move || {
        state
            .live
            .room()
            .map(|r| r.channels.into_iter().map(|c| (c.id, c)).collect())
            .unwrap_or_default()
    }
}

/// The column's header: the shown server's name, which opens its menu,
/// and the key whose menu copies an invite link, valid for as long as the
/// user picks; with no server shown,
/// 添加服务器 as a heading.
fn header(state: State) -> impl IntoElement {
    view()
        .h(px(theme::CARD_HEADER))
        .flex_none()
        .pl(px(theme::SPACE_6))
        .pr(px(theme::SPACE_5))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_2))
        .window_drag(true)
        .child(each(
            move || state.live.server().into_iter().collect::<Vec<_>>(),
            |s| s.key,
            move |s, _| server_title(state, s),
        ))
        .child(when(
            move || state.adds_server(),
            move || {
                text(|| scene::column_title(None))
                    .font(theme::FONT_PANE_TITLE)
                    .font_weight(look::title_weight())
                    .text_color(move || colors().text_primary)
                    .flex_1()
                    .one_line()
                    .role(AccessibilityRole::Header)
                    .label(|| scene::column_title(None))
                    .test_id("server")
            },
        ))
}

/// The shown server's name and chevron, which open its menu, then
/// 加入语音 out of voice, which joins the voice of the channel whose chat
/// shows, then the invite key while the server gives invites.
fn server_title(state: State, s: ReadSignal<Server>) -> impl IntoElement {
    let title = move || scene::column_title(Some(&s.get()));
    let invites = move || scene::server_menu(Some(&s.get())).copy_invite;
    let joins = move || scene::can_join_voice(&s.get());
    view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_2))
        .child(action_menu(
            ActionMenu::Server,
            signal(false),
            view()
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .h(px(theme::HEADER_KEY))
                .px(px(theme::SPACE_3))
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_2))
                .rounded(px(look::radius_row()))
                .row_feedback()
                .accessible(true)
                .role(AccessibilityRole::Button)
                .label(move || strings::spoken(&[&title(), strings::SERVER_MENU.get()]))
                .test_id("server")
                .child(
                    text(title)
                        .font(theme::FONT_PANE_TITLE)
                        .font_weight(look::title_weight())
                        .text_color(move || colors().text_primary)
                        .one_line(),
                )
                .child(icon("chevron-down", theme::ICON_XS, move || {
                    colors().text_secondary
                })),
            move || rail::server_menu(state, &s.get()),
        ))
        .child(view().flex_1())
        .child(when(joins, move || {
            button(Button::Secondary, strings::JOIN_VOICE)
                .test_id("join-voice")
                .on_press(move || {
                    let linked = untracked(|| state.live.linked(s.get()));
                    linked.and_then(|s| core(|c| c.join_voice(&s)));
                })
        }))
        .child(when(invites, move || {
            header_key(|| "user-plus", || strings::COPY_INVITE, || false)
                .disabled(move || !state.live.online())
                .test_id("invite")
                .on_press(move || rail::copy_invite(state, s.with_untracked(|s| s.key), false))
        }))
}

/// One channel row (`ROW_CHANNEL` high): the channel's icon, else the
/// speaker, and the name, which say whether anyone is in its voice and
/// whether its chat shows, on the selected fill; in the accent while this
/// user's voice is there. A neutral dot while the channel has a message not
/// read. The people in its voice hang under it. A press joins its voice,
/// out of voice too; on a server out of the call, the call moves there
/// too.
fn channel(
    state: State,
    c: ReadSignal<(ChannelId, Channel)>,
    editing: Signal<Option<Editing>>,
    highlight: Highlight<ChannelId>,
) -> impl IntoElement {
    let id = c.with_untracked(|c| c.0);
    let renaming = move || editing.get() == Some(Editing::Name(id));
    let name = move || c.with(|c| c.1.name.clone());
    let picture = move || {
        let face = c.with(|c| images::channel_face(&c.1));
        face.picture.map(|p| p.to_string_lossy().into_owned())
    };
    let current = move || highlight.is_selected(id);
    // Each read of the room or the server copies it, and the row has many
    // properties, so what they ask is asked once for each change.
    let in_call = computed(move || {
        let mine = state.live.room().and_then(|r| scene::destination(&r));
        mine == Some(id) && state.call_here()
    });
    let in_call = move || in_call.get();
    let can_join = computed(move || state.live.online());
    let can_join = move || can_join.get();
    let unread = computed(move || {
        let server = state.live.server();
        server.is_some_and(|s| state.live.channel_unread(&s, id))
    });
    let unread = move || unread.get();
    let members = move || {
        (state.live.room())
            .map(|r| scene::people_in(&r, id))
            .unwrap_or_default()
    };
    let people = computed(move || !members().is_empty());
    let people = move || people.get();
    let ink = move || {
        if in_call() {
            colors().accent_text
        } else if current() || people() {
            colors().text_primary
        } else {
            card_tertiary()
        }
    };
    let weight = move || {
        if current() {
            FontWeight(theme::FONT_BODY_BOLD.weight)
        } else if people() {
            FontWeight(theme::FONT_BODY_STRONG.weight)
        } else {
            theme::weight(theme::WEIGHT_MEDIUM)
        }
    };
    let row = move || {
        view()
            .relative()
            .h(px(theme::ROW_CHANNEL))
            .px(px(theme::SPACE_4))
            .gap(px(theme::SPACE_4))
            .flex_row()
            .items_center()
            .rounded(px(look::radius_row()))
            .map(move |v| highlight.row(v, id))
            .row_feedback()
            .style_with(move |s| {
                if state.mover.target() == Some(id) {
                    s.outline(px(theme::BORDER_STRONG))
                        .outline_offset(px(-theme::BORDER_STRONG))
                        .outline_color(|| colors().accent)
                } else {
                    s
                }
            })
            .disabled(move || !can_join())
            .role(AccessibilityRole::Button)
            .label(name)
            .accessibility_value(move || {
                unread().then(|| AccessibilityValue {
                    text: Some(strings::NEW_MESSAGES.get().into()),
                    ..AccessibilityValue::default()
                })
            })
            .accessibility_state(move || AccessibilityState {
                selected: current(),
                disabled: !can_join(),
                ..AccessibilityState::default()
            })
            .on_press(move || {
                let linked = state.live.server().and_then(|s| state.live.linked(s));
                linked.and_then(|s| core(|c| c.join(&s, id)));
            })
            .on_context_menu(move |e: &ContextMenuEvent| {
                let at = At::Pointer(e.page_position);
                channel_menu(state, id, untracked(name), editing, at);
            })
            // The channel's icon, else the speaker.
            .child(
                view()
                    .relative()
                    .w(px(theme::ICON_ROW))
                    .h(px(theme::ICON_ROW))
                    .flex_none()
                    .overflow_hidden()
                    .rounded(px(theme::RADIUS_TAG))
                    .child(when(
                        move || picture().is_none(),
                        move || {
                            icon("channel", theme::ICON_ROW, move || {
                                if in_call() {
                                    colors().accent
                                } else if current() {
                                    colors().text_primary
                                } else if people() {
                                    colors().text_secondary
                                } else {
                                    card_tertiary()
                                }
                            })
                        },
                    ))
                    .child(icon_picture(picture)),
            )
            .child(
                text(name)
                    .font(theme::FONT_TREE)
                    .style_with(move |s| s.font_weight(weight()))
                    .text_color(ink)
                    .flex_1()
                    .one_line(),
            )
            .child(when(unread, unread_dot))
    };
    let block = element_ref();
    state.mover.part(drag::Part::Channel(id), block);
    view()
        .element_ref(&block)
        .child(
            when(renaming, move || {
                name_editor(state, editing, Editing::Name(id), untracked(name))
                    .min_h(px(theme::ROW_CHANNEL))
                    .justify_center()
                    .px(px(theme::SPACE_4))
            })
            .otherwise(row),
        )
        .child(each(members, |m| m.id, move |m, _| person(state, m)))
}

/// 不在语音, after the channels while anyone online is in no voice.
fn out_of_voice(state: State) -> impl IntoElement {
    group(
        state,
        "not-in-voice",
        "headphones-off",
        strings::NOT_IN_VOICE,
        scene::out_of_voice,
    )
}

/// 机器人, last in the tree while a bot is online.
fn bots(state: State) -> impl IntoElement {
    group(state, "bots", "plug", strings::BOTS, scene::bots)
}

/// A group of the tree that is no channel, while `of` lists anyone: its
/// heading, then each of them, as under a channel.
fn group(
    state: State,
    id: &'static str,
    mark: &'static str,
    title: Word,
    of: fn(&Room) -> Vec<Member>,
) -> impl IntoElement {
    let people = move || state.live.room().map(|r| of(&r)).unwrap_or_default();
    when(
        move || !people().is_empty(),
        move || {
            view()
                .test_id(id)
                .child(
                    view()
                        .h(px(theme::ROW_CHANNEL))
                        .px(px(theme::SPACE_4))
                        .gap(px(theme::SPACE_4))
                        .flex_row()
                        .items_center()
                        .child(icon(mark, theme::ICON_ROW, card_tertiary))
                        .child(
                            text(title)
                                .font(theme::FONT_TREE)
                                .text_color(card_tertiary)
                                .role(AccessibilityRole::Header)
                                .flex_1()
                                .one_line(),
                        ),
                )
                .child(each(people, |m| m.id, move |m, _| person(state, m)))
        },
    )
}

/// One person or bot under their channel or group (one tree step in, on
/// the guide line under its icon): the avatar with the speaking ring, the
/// name, which a speaker shows strong in the accent, 你 after this user's,
/// 机器人 after a bot's, then the 直播 tag and the mic or sound mark. While
/// they play, the game has a line of its own under all of these, its icon
/// first, and the row the height of two. A press or a right click opens
/// their popover, or a bot's card; an admin's right click on a person, the
/// menu. A press on this user's own row opens nothing. On a server that
/// knows a status, the avatar shows its dot, and the hover the status, its
/// text and the game whole. A drag takes them to another channel, as `drag`
/// allows.
fn person(state: State, m: ReadSignal<Member>) -> impl IntoElement {
    let at = element_ref();
    // As in `channel`: each read of the room copies it.
    let status = computed(move || {
        let room = state.live.room();
        room.filter(|r| r.presence)
            .and_then(|_| scene::status_line(&m.get()))
    });
    let status = move || status.get();
    let mark = computed(move || state.mark(&m.get()));
    let mark = move || mark.get();
    let speaking = move || mark() == Mark::Speaking;
    let mine = computed(move || state.live.room().is_some_and(|r| r.me == m.with(|m| m.id)));
    let mine = move || mine.get();
    let plays = computed(move || m.with(|m| m.playing.is_some()));
    let plays = move || plays.get();
    let icon =
        computed(move || m.with(|m| images::game_picture(m.playing.as_ref()?.icon.as_ref())));
    motion::arrange_on(move || (plays(), icon.with(Option::is_some)));
    let open = move || {
        let id = m.with(|m| m.id);
        state.volume.get().is_some_and(|(_, u, _)| u == id)
            || state.bot.get().is_some_and(|(_, u, _)| u == id)
    };
    let label = move || scene::spoken_person(&m.get(), mine(), mark());
    let ink = move || {
        if speaking() {
            colors().accent_text
        } else if mine() {
            colors().text_primary
        } else {
            colors().text_secondary
        }
    };
    let weight = move || {
        if speaking() {
            FontWeight(theme::FONT_BODY_STRONG.weight)
        } else if mine() {
            theme::weight(theme::WEIGHT_MEDIUM)
        } else {
            FontWeight(theme::FONT_TREE.weight)
        }
    };
    view()
        .relative()
        .h(move || {
            px(if plays() {
                theme::ROW_TWO_LINE
            } else {
                theme::ROW_MEMBER
            })
        })
        .map(|v| motion::enter(v, -theme::SPACE_2, 1.0))
        .child(
            // The guide line under the channel's icon.
            view()
                .absolute()
                .top(px(0.0))
                .bottom(px(0.0))
                .left(px(
                    theme::SPACE_4 + theme::half(theme::ICON_ROW - theme::SPACE_HAIRLINE)
                ))
                .w(px(theme::SPACE_HAIRLINE))
                .bg(move || colors().line)
                .accessibility_elements_hidden(true),
        )
        .child(
            view()
                .h_full()
                .ml(px(theme::TREE_STEP - theme::SPACE_4))
                .pl(px(theme::SPACE_8))
                .pr(px(theme::SPACE_4))
                .gap(px(theme::SPACE_4))
                .flex_row()
                .items_center()
                .rounded(px(look::radius_row()))
                .bg(move || {
                    if open() {
                        card_selected()
                    } else {
                        colors().clear
                    }
                })
                .focus_ring()
                .style_with(move |s| if mine() { s } else { s.cursor_pointer() })
                .hover(move |s| {
                    s.bg(move || {
                        if mine() {
                            colors().clear
                        } else {
                            colors().fill_pressed
                        }
                    })
                })
                .active(move |s| {
                    s.bg(move || {
                        if mine() {
                            colors().clear
                        } else {
                            colors().fill_track
                        }
                    })
                })
                .transition_colors()
                .duration(|| motion::duration(theme::DURATION_FAST))
                .accessible(true)
                .role(move || {
                    if mine() {
                        AccessibilityRole::Group
                    } else {
                        AccessibilityRole::Button
                    }
                })
                .label(label)
                .accessibility_value(move || {
                    status().map(|line| AccessibilityValue {
                        text: Some(line.to_string().into()),
                        ..AccessibilityValue::default()
                    })
                })
                .tooltip(dynamic(move || status().map(status_tip)).into_element())
                .focusable(move || !mine())
                .element_ref(&at)
                .map(|v| drag::draggable(v, state.mover, at, move || m.with(|m| m.id)))
                .on_press(move || {
                    state.open_member(&m.get(), At::View(at));
                })
                // A bot has no admin menu: its card is all there is.
                .on_context_menu(move |e: &ContextMenuEvent| match m.get() {
                    m if m.bot => state.open_member(&m, At::Pointer(e.page_position)),
                    m => crate::volume::context_menu(state, &m, e.page_position),
                })
                .child(card_avatar(
                    move || face_of(&m.get()),
                    theme::AVATAR_MEMBER,
                    speaking,
                ))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(theme::SPACE_HAIRLINE))
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(theme::SPACE_4))
                                .child(
                                    view()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex_row()
                                        .items_center()
                                        .gap(px(theme::SPACE_3))
                                        .child(name_line(
                                            move || m.get().name,
                                            move || m.get().suffix,
                                            false,
                                            theme::FONT_TREE,
                                            ink,
                                            weight,
                                        ))
                                        .child(when(mine, you_tag))
                                        .child(when(move || m.get().admin, admin_badge))
                                        .child(when(move || m.get().bot, bot_badge)),
                                )
                                .child(when(
                                    move || m.get().sharing.is_some(),
                                    move || {
                                        let watchable = move || state.live.can_watch(&m.get());
                                        let label =
                                            move || share::badge_label(watchable(), &m.get());
                                        live_badge(watchable, label, move || {
                                            state.watch_share(&m.get_untracked())
                                        })
                                    },
                                ))
                                .child(mark_slot(mark)),
                        )
                        .child(when(plays, move || game(m, move || icon.get()))),
                ),
        )
}

/// The game a person plays, the second line of their row, as wide as the
/// row lets it: the `icon`, then the name. The row's value says it to a
/// screen reader.
fn game(
    m: ReadSignal<Member>,
    icon: impl Fn() -> Option<Shown> + Copy + 'static,
) -> impl IntoElement {
    let name = move || {
        m.with(|m| m.playing.as_ref().map(|g| scene::game_name(g).to_owned()))
            .unwrap_or_default()
    };
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_3))
        .map(|v| motion::enter(v, -theme::SPACE_2, 1.0))
        .accessibility_elements_hidden(true)
        .test_id("game")
        .child(game_picture(
            icon,
            (theme::GAME_ICON, theme::GAME_ICON),
            theme::RADIUS_TAG,
        ))
        .child(
            text(name)
                .font(theme::FONT_META)
                .text_color(card_tertiary)
                .one_line(),
        )
}

/// The hover of a person's row: the status, and under it the game.
fn status_tip(line: StatusLine) -> AnyElement {
    let row = |words: String| {
        text(words)
            .font(theme::FONT_META)
            .text_color(move || colors().text_primary)
    };
    tip_of(
        view()
            .child(row(line.status))
            .children(line.playing.map(row)),
    )
}
