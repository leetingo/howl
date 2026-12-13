//! The card's first column: the shown server's name with its menu and
//! the invite key, then every channel with the people in it. A press on a
//! channel joins it; a right-click opens an admin's menu: 重命名 and 新建频道,
//! which edit the name in place, and 删除频道.

use howl_ui::core::{Channel, ChannelId, Member, Server, ServerKey};
use howl_ui::invite::FieldProblem;
use howl_ui::language::Word;
use howl_ui::live::{confirmed, core};
use howl_ui::motion::{self, Feedback, Highlight};
use howl_ui::scene::{self, ChannelAction, Mark};
use howl_ui::theme::{self, colors};
use howl_ui::update::AvailableUpdate;
use howl_ui::{images, share, strings};
use nsh_core::AccessibilityValue;
use nsh_core::element::desktop::{MenuItem, popup_menu};
use nsh_core::overlay::OverlayAnchor;
use nsh_core::prelude::*;

use crate::controls::{Button, button};
use crate::look::{self, header_key};
use crate::parts::{
    Typeset, admin_badge, avatar, face_of, icon, icon_picture, live_badge, mark_slot, name_line,
    unread_dot, you_tag,
};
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
    let highlight = Highlight::track();
    // Another server's channels are not this one's to edit.
    let shown = computed(move || state.live.server().map(|s| s.key));
    effect(move || {
        let _ = shown.get();
        editing.set(None);
    });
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
            scroll().flex_1().min_h(px(0.0)).test_id("tree").child(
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
                            .bg(|| colors().fill_selected)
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
                    )),
            ),
        )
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

/// A channel's menu, for an admin: 重命名 and 新建频道, which edit in the
/// column, and 删除频道, which asks first.
fn channel_menu(state: State, channel: ChannelId, name: String, editing: Signal<Option<Editing>>) {
    let Some(server) = state.server_untracked() else {
        return;
    };
    let key = server.key;
    let mut items = Vec::new();
    for action in scene::channel_menu(&server) {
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
    if !items.is_empty() {
        drop(popup_menu(items));
    }
}

/// The channel's icon and its name in a field, which Return or a click
/// away saves; why the name was refused under it. Saved, or left with
/// the name as it was, the column shows the channel again.
fn name_editor(
    state: State,
    editing: Signal<Option<Editing>>,
    what: Editing,
    name: String,
) -> View {
    let draft = signal(name.clone());
    let problem = signal(None::<Word>);
    let close = move || {
        if editing.get_untracked() == Some(what) {
            editing.set(None);
        }
    };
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
        .gap(px(theme::SPACE_1))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_4))
                .child(icon("channel", theme::ICON_ROW, move || {
                    colors().text_tertiary
                }))
                .child(
                    theme::field()
                        .value(move || draft.get())
                        .on_change(move |v: &str| {
                            draft.set(v.to_owned());
                            problem.set(None);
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
                        .font(theme::FONT_BODY)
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

/// The shown server's name and chevron, which open its menu, then the
/// invite key while the server gives invites.
fn server_title(state: State, s: ReadSignal<Server>) -> impl IntoElement {
    let title = move || scene::column_title(Some(&s.get()));
    let invites = move || scene::server_menu(Some(&s.get())).copy_invite;
    view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_2))
        .child(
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
                .on_press(move || rail::server_menu(state, &s.get_untracked()))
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
        )
        .child(view().flex_1())
        .child(when(invites, move || {
            header_key(|| "user-plus", || strings::COPY_INVITE, || false)
                .test_id("invite")
                .on_press(move || rail::copy_invite(state, s.with_untracked(|s| s.key), false))
        }))
}

/// One channel row (30 high): the speaker, else the channel's icon, and
/// the name, which say whether anyone is in it and whether it is this
/// user's, on the selected fill; in the accent while the call is there. A
/// neutral dot while this user's channel has a message not read. The
/// people in it hang under it. A press joins it; on a server out of the
/// call, the call moves there too.
fn channel(
    state: State,
    c: ReadSignal<(ChannelId, Channel)>,
    editing: Signal<Option<Editing>>,
    highlight: Highlight,
) -> impl IntoElement {
    let id = move || c.with(|c| c.0);
    let renaming = move || editing.get() == Some(Editing::Name(id()));
    let name = move || c.with(|c| c.1.name.clone());
    let picture = move || {
        let face = c.with(|c| images::channel_face(&c.1));
        face.picture.map(|p| p.to_string_lossy().into_owned())
    };
    let current = move || state.live.room().and_then(|r| scene::destination(&r)) == Some(id());
    let in_call = move || current() && state.call_here();
    let can_join = move || state.live.can_join_channel();
    let unread = move || {
        let server = state.live.server();
        server.is_some_and(|s| state.live.channel_unread(&s, id()))
    };
    let members = move || {
        (state.live.room())
            .map(|r| scene::people_in(&r, id()))
            .unwrap_or_default()
    };
    let people = move || !members().is_empty();
    let ink = move || {
        if in_call() {
            colors().accent_text
        } else if current() || people() {
            colors().text_primary
        } else {
            colors().text_tertiary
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
            .map(move |v| highlight.row(v, current))
            .row_feedback()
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
                let Some(server) = state.live.server() else {
                    return;
                };
                core(|c| c.join(&server, id()));
            })
            .on_context_menu(move |_: &ContextMenuEvent| {
                channel_menu(state, untracked(id), untracked(name), editing);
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
                                    colors().text_tertiary
                                }
                            })
                        },
                    ))
                    .child(icon_picture(picture)),
            )
            .child(
                text(name)
                    .font(theme::FONT_BODY)
                    .style_with(move |s| s.font_weight(weight()))
                    .text_color(ink)
                    .flex_1()
                    .one_line(),
            )
            .child(when(unread, unread_dot))
    };
    view()
        .child(
            when(renaming, move || {
                name_editor(
                    state,
                    editing,
                    Editing::Name(untracked(id)),
                    untracked(name),
                )
                .min_h(px(theme::ROW_CHANNEL))
                .justify_center()
                .px(px(theme::SPACE_4))
            })
            .otherwise(row),
        )
        .child(each(members, |m| m.id, move |m, _| person(state, m)))
}

/// One person under their channel (28 high, one tree step in, on the
/// guide line under the channel's icon): the avatar with the speaking
/// ring, the name, which a speaker shows strong in the accent, 你 after
/// this user's, then the 直播 tag and the mic or sound mark. A press or a right click
/// opens their popover beside the row; this user's own row opens nothing.
fn person(state: State, m: ReadSignal<Member>) -> impl IntoElement {
    let at = element_ref();
    let mark = move || state.mark(&m.get());
    let speaking = move || mark() == Mark::Speaking;
    let mine = move || state.live.room().is_some_and(|r| r.me == m.get().id);
    let open = move || {
        state
            .volume
            .get()
            .is_some_and(|(u, _)| u == m.with(|m| m.id))
    };
    let label = move || {
        let m = m.get();
        let name = scene::full_name(&m.name, m.suffix.as_deref(), mine());
        scene::spoken_member(&name, m.admin, mark())
    };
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
            FontWeight(theme::FONT_BODY.weight)
        }
    };
    view()
        .relative()
        .h(px(theme::ROW_MEMBER))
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
                        colors().fill_selected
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
                .focusable(move || !mine())
                .element_ref(&at)
                .on_press(move || {
                    if let Some(node) = at.node() {
                        state.open_volume(&m.get(), OverlayAnchor::Node(node));
                    }
                })
                .on_context_menu(move |e: &ContextMenuEvent| {
                    crate::volume::context_menu(state, &m.get(), e.page_position);
                })
                .child(avatar(
                    move || face_of(&m.get()),
                    theme::AVATAR_MEMBER,
                    speaking,
                ))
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
                            theme::FONT_BODY,
                            ink,
                            weight,
                        ))
                        .child(when(mine, you_tag))
                        .child(when(move || m.get().admin, admin_badge)),
                )
                .child(when(
                    move || m.get().sharing.is_some(),
                    move || {
                        let watchable = move || state.live.can_watch(&m.get());
                        let label = move || share::badge_label(watchable(), &m.get());
                        live_badge(watchable, label, move || {
                            state.watch_share(&m.get_untracked())
                        })
                    },
                ))
                .child(mark_slot(mark)),
        )
}
