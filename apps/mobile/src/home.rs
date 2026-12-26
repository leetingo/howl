//! The root page: the server rail on the left, and beside it the card of
//! the server in view. The card's bar holds the server's name, whose menu
//! has the server's own items, and the invite key; under it the channel
//! tree with the people in each channel's voice, then those out of
//! voice, then the bots.
//! A tap on a channel joins its voice and opens its room page, out of
//! voice too; a long press offers 查看消息. A tap on a person
//! opens their volume, a long press an admin's menu, and a tap on the
//! LIVE tag of a person who shares watches them. Without a room it says
//! why, with the one thing to do.

use howl_ui::core::{Card, ChannelId, Member, Room, UserId};
use howl_ui::language::Word;
use howl_ui::live::{self, core};
use howl_ui::motion::{self, Feedback, Highlight};
use howl_ui::scene::{self, Mark, Phase, PhaseAction, full_name, spoken_person};
use howl_ui::theme::{PHONE, SPACE_2, SPACE_3, SPACE_4, colors, dimmed, weight};
use howl_ui::update::AvailableUpdate;
use howl_ui::{icons, images, share, strings};
use nsh_core::LiveRegion;
use nsh_core::prelude::*;

use crate::admin::{self, Choice};
use crate::look::{
    admin_tag, avatar, bar_key, bot_tag, dot, floating, game_icon, icon, ios, label, live_tag,
    picture, reach, square, styled, voice_mark, you_tag,
};
use crate::parts::menu_key;
use crate::state::{Sheet, Side, State};

/// In a call, Android's Back on this page leaves the app as Home does. By
/// default it may finish the activity, which ends the call: always before
/// Android 12, and from 14 unless the launcher started the app. It listens
/// only then, as the system shows no preview of a Back the app takes.
fn back_keeps_the_call(state: State) {
    let keeps = computed(move || {
        !ios() && state.top() == crate::state::Page::Root && state.live.call().is_some()
    });
    effect(move || {
        if keeps.get() {
            on_back_press(|| {
                crate::platform::to_back();
                true
            });
        }
    });
}

/// What the app holds of the system on every page: the screen that stays
/// on, and Android's volume keys while a call holds the audio device, on
/// any server. Each hold lasts while its view is mounted.
pub fn holds(state: State) -> impl IntoElement {
    let awake = move || state.live.servers.with(|all| share::keeps_screen_on(all));
    let in_call = move || !ios() && state.live.audio.with(|a| a.call);
    view()
        .absolute()
        .child(when(awake, || {
            native(crate::SCREEN_KEPT_ON).test_id("screen-kept-on")
        }))
        .child(when(in_call, || {
            native(crate::CALL_VOLUME_KEYS).test_id("call-volume-keys")
        }))
}

pub fn page(state: State) -> impl IntoElement {
    let l = &PHONE;
    back_keeps_the_call(state);
    let name = move || state.live.server().map(|s| s.label).unwrap_or_default();
    nsh_base::nav_page()
        .key("home")
        .test_id("page-home")
        .title(name)
        .header_visible(false)
        .child(
            view()
                .flex_1()
                .flex_row()
                .pt(move || px(safe_area().top.0 + l.card_top))
                .bg(move || colors().surface_rail)
                .child(crate::rail::rail(state))
                .child(
                    view()
                        .flex_1()
                        .rounded_tl(px(styled(l.card_radius, l.material_card_radius)))
                        .bg(move || colors().surface_window)
                        .map(move |v| motion::change(v, move || state.live.server().map(|s| s.key)))
                        .child(card_bar(state))
                        .child(dynamic(move || {
                            state
                                .updater
                                .banner_update()
                                .map(|u| update_banner(state, u))
                        }))
                        .child(list(state))
                        .child(crate::settings::guide_room(
                            state,
                            crate::state::Page::Root,
                            move || crate::dock::room(state, crate::state::Page::Root),
                        )),
                ),
        )
        .child(crate::dock::dock(state))
        .child(crate::float::float(state))
}

/// The card's bar: the server's name with its menu, then the invite key
/// while the server offers one, which copies a member's link.
fn card_bar(state: State) -> impl IntoElement {
    let l = &PHONE;
    // It stays through a drop the app hides, and does nothing meanwhile.
    let can_invite = move || state.live.kept_open().copy_invite;
    view()
        .h(px(styled(l.card_header, l.material_card_header)))
        .pt(px(styled(l.card_header_top, 0.0)))
        .pl(px(l.page))
        .pr(px(styled(l.page, l.dock_end)))
        .flex_row()
        .items_center()
        .gap(px(l.root_bar_gap))
        .child(server_menu(state))
        .child(view().flex_1())
        .child(when(can_invite, move || {
            bar_key("user-plus")
                .label(strings::COPY_INVITE)
                .test_id("home-invite")
                .on_press(move || admin::copy_member_invite(state))
        }))
}

/// The server's name with ▾: the system's menu of the shown server's own
/// items, then its version, which no one chooses. The rail shows and adds
/// servers.
fn server_menu(state: State) -> impl IntoElement {
    let l = &PHONE;
    let name = move || state.live.server().map(|s| s.label).unwrap_or_default();
    let items = move || {
        let own = admin::choices(state.live.server().as_ref());
        let (remove, rest): (Vec<_>, Vec<_>) =
            (own.into_iter()).partition(|c| matches!(c, Choice::Disconnect | Choice::Remove));
        let version = scene::server_version(state.live.server().as_ref())
            .map(|v| nsh_base::MenuButtonItem::new("version", v).disabled(true));
        let sections: [Vec<_>; 3] = [
            admin::items(rest),
            admin::items(remove),
            version.into_iter().collect(),
        ];
        // NSH sends an empty section as an action with no label: a blank row.
        (sections.into_iter())
            .filter(|s| !s.is_empty())
            .map(|s| nsh_base::MenuButtonItem::section("", s))
            .collect::<Vec<_>>()
    };
    menu_key()
        .items(items)
        .disabled(move || admin::choices(state.live.server().as_ref()).is_empty())
        .accessibility_label(move || {
            Some(SharedString::from(strings::spoken(&[
                strings::SERVER_MENU.get(),
                &name(),
            ])))
        })
        .test_id("server-menu")
        .on_select(move |id: &SharedString| admin::choose(state, id))
        .min_w(px(0.0))
        .flex_shrink(1.0)
        .h(px(l.hit))
        .flex_row()
        .items_center()
        .gap(px(l.title_gap))
        .text_color(move || colors().text_primary)
        .child(
            label(name, styled(l.card_title, l.material_card_title))
                .font_weight(weight(styled(l.heavy, l.regular)))
                .truncate()
                .flex_shrink(1.0)
                .role(AccessibilityRole::Header),
        )
        .child(when(
            move || !admin::choices(state.live.server().as_ref()).is_empty(),
            move || {
                view()
                    .text_color(move || colors().text_secondary)
                    .child(icon("chevron-down", l.icon_row))
            },
        ))
}

fn update_banner(state: State, update: AvailableUpdate) -> View {
    let l = &PHONE;
    view()
        .mx(px(l.card_x))
        .mb(px(SPACE_4))
        .px(px(l.banner_x))
        .py(px(l.banner_y))
        .flex_row()
        .items_center()
        .gap(px(l.row_gap))
        .rounded(px(l.banner_radius))
        .bg(move || colors().fill_key)
        .test_id("update-banner")
        .child(
            view()
                .flex_1()
                .row_feedback()
                .on_press(move || {
                    state.show_side(Side::Settings(Some(crate::state::Setting::Update)));
                })
                .child(label(strings::update_available(update.version), l.body).truncate()),
        )
        .child(
            square(l.hit)
                .role(AccessibilityRole::Button)
                .label(strings::UPDATE_LATER)
                .test_id("banner-update-later")
                .rounded_full()
                .key_feedback()
                .on_press(move || state.updater.dismiss_banner())
                .child(
                    view()
                        .text_color(move || colors().text_secondary)
                        .child(icon("x", l.icon_row)),
                ),
        )
}

/// One line that floats above the bars: its key, what it says, and
/// whether it says why something failed.
type Note = (u64, String, bool);

/// What floats above the bars, so no row under it moves: the room's
/// notice strip, by `scene::notice_lines`, as the desktop shows it under
/// its chat; then `share::went_wrong`, on whichever server, which the
/// desktop says beside its share button.
pub fn notes(state: State) -> impl IntoElement {
    let l = &PHONE;
    let lines = computed(move || -> Vec<Note> {
        let Some(server) = state.live.server() else {
            return Vec::new();
        };
        let copied = state
            .copied
            .with(|c| c.is_some_and(|c| c.server == server.key));
        // The chat on screen shows who came and went in its channel.
        let chat = (state.route.get().shows_chat() && state.chat_server_key() == Some(server.key))
            .then(|| state.channel_open())
            .flatten();
        let room = scene::notice_lines(&server, copied, chat);
        let room = room.iter().map(|n| (n.key(), n.label(), n.problem()));
        let picker = state.live.pick_problem.get().map(|(why, _)| why);
        let call = state.live.call();
        let share = (state.live.servers)
            .with(|all| share::went_wrong(all, call.as_ref(), picker))
            .map(|p| (u64::MAX - 1, share::problem_line(p).get().to_owned(), true));
        room.chain(share).collect()
    });
    motion::arrange_on(move || lines.with(|notes| notes.iter().map(|n| n.0).collect::<Vec<_>>()));
    // The notes only tell: a press passes through to the chat under them.
    view()
        .absolute()
        .pointer_events(nsh_core::PointerEvents::None)
        .left(px(l.bar_stack_x))
        .right(px(l.bar_stack_x))
        .bottom(move || px(crate::dock::notes_end(state)))
        .items_center()
        .gap(px(l.bar_stack_gap))
        .child(each(
            move || lines.get(),
            |n| n.0,
            move |note, _| {
                let line = move || note.with(|n| n.1.clone());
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
                .label(line)
                .accessibility_live_region(|| LiveRegion::Polite)
                .test_id("note")
                .map(|v| motion::enter(v.origin_bottom(), l.banner_y, 0.94))
                .child(when(
                    move || note.with(|n| n.2),
                    move || {
                        view()
                            .text_color(move || colors().danger)
                            .child(icon("alert", l.icon_row))
                    },
                ))
                .child(label(line, l.emphasis).flex_shrink(1.0))
            },
        ))
}

fn list(state: State) -> impl IntoElement {
    let channels = move || {
        state
            .live
            .room()
            .map(|r| r.channels.iter().map(|c| c.id).collect::<Vec<_>>())
            .unwrap_or_default()
    };
    let shows_room = move || state.live.phase().shows_room();
    let retrying = move || matches!(state.live.phase(), Phase::Retrying { .. });
    let l = &PHONE;
    view()
        .flex_1()
        .child(when(
            move || !shows_room(),
            move || view().flex_1().child(notice(state)),
        ))
        .child(when(shows_room, move || {
            // Out of voice this user is in no channel.
            let current = Highlight::track(move || {
                let room = state.live.room().filter(scene::in_voice)?;
                scene::destination(&room)
            });
            scroll().flex_1().child(
                view()
                    .pt(px(l.tree_top))
                    .px(px(l.card_x))
                    .pb(move || px(crate::dock::room(state, crate::state::Page::Root)))
                    .child(when(retrying, move || notice(state)))
                    .child(
                        view()
                            .opacity(move || dimmed(retrying()))
                            .child(
                                current
                                    .marker()
                                    .left(px(0.0))
                                    .right(px(0.0))
                                    .rounded(px(styled(
                                        l.channel_row_radius,
                                        l.material_channel_row_radius,
                                    )))
                                    .bg(|| styled(colors().fill_selected, colors().fill_mention))
                                    .test_id("channel-highlight"),
                            )
                            .when(ios(), |v| {
                                v.child(
                                    current
                                        .marker()
                                        .left(px(0.0))
                                        .my(px(l.channel_row_radius))
                                        .w(px(l.current_bar))
                                        .rounded_full()
                                        .bg(|| colors().accent),
                                )
                            })
                            .child(each(
                                channels,
                                |c| *c,
                                move |c, _| channel(state, c.get_untracked(), current),
                            ))
                            .child(out_of_voice(state))
                            .child(bots(state)),
                    ),
            )
        }))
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
/// heading with their count, then each of them, as a channel lists its
/// people.
fn group(
    state: State,
    id: &'static str,
    mark: &'static str,
    title: Word,
    of: fn(&Room) -> Vec<Member>,
) -> impl IntoElement {
    let l = &PHONE;
    let people = move || {
        (state.live.room())
            .map(|r| of(&r).into_iter().map(|m| m.id).collect::<Vec<_>>())
            .unwrap_or_default()
    };
    let count = move || people().len().to_string();
    when(
        move || !people().is_empty(),
        move || {
            view()
                .test_id(id)
                .child(
                    view()
                        .h(px(styled(l.row, l.material_row)))
                        .pl(px(l.channel_row_x))
                        .pr(px(l.channel_row_x))
                        .flex_row()
                        .items_center()
                        .gap(px(l.icon_text))
                        .role(AccessibilityRole::Header)
                        .label(move || strings::spoken(&[title.get(), &count()]))
                        .child(
                            view()
                                .w(px(l.icon_row))
                                .h(px(l.icon_row))
                                .items_center()
                                .justify_center()
                                .text_color(move || colors().text_tertiary)
                                .child(icon(mark, l.icon_row)),
                        )
                        .child(
                            label(title, l.row_title)
                                .font_weight(weight(l.medium))
                                .text_color(move || colors().text_tertiary)
                                .truncate()
                                .flex_1()
                                .accessibility_elements_hidden(true),
                        )
                        .child(
                            label(count, l.footnote)
                                .tabular_nums()
                                .text_color(move || colors().text_tertiary)
                                .accessibility_elements_hidden(true),
                        ),
                )
                .child(each(
                    people,
                    |u| *u,
                    move |u, _| person(state, u.get_untracked()),
                ))
        },
    )
}

/// What the card says while the server in view has no working room: a
/// mark, why, and the one thing to do. 加入 connects a server the user
/// left or that refused them; 立即重试 tries a failed link now, only
/// while waiting. The tree leads with it while the link is retried.
pub fn notice(state: State) -> impl IntoElement {
    let l = &PHONE;
    let problem = signal(None::<Word>);
    effect(move || {
        let _ = state.live.server().map(|s| (s.key, s.name, s.status));
        let _ = state
            .live
            .settings
            .with(|s| s.as_ref().map(|s| s.name.clone()));
        problem.set(None);
    });
    let info = move || state.live.phase().notice(state.live.now.get());
    let reconnecting = move || info().is_some_and(|n| n.reconnecting);
    let retry_left = move || info().and_then(|n| n.retry_left);
    let card = move || state.live.server().map(|s| s.key);
    // Why 重新信任 did not reach the server, until the user tries again.
    let unreached = move || state.live.address.get().and_then(|a| a.line_on(card()));
    let dials = move || (state.live.address.get()).is_some_and(|a| a.waits_on(card()));
    let line = move || {
        (problem.get().or_else(unreached).map(|w| w.get().to_owned()))
            .or_else(|| info().and_then(|n| n.line))
    };
    let action = move || {
        if problem.get().is_some() {
            return None;
        }
        info().and_then(|n| n.action)
    };
    let signal =
        move || (state.live.server()).map_or(scene::Signal::Off, |s| scene::Signal::of(&s));
    let room = move || state.live.phase().shows_room();
    view()
        .pt(move || {
            px(if room() {
                l.stage_room_top
            } else {
                l.stage_top
            })
        })
        .pb(move || px(if room() { l.stage_room_top } else { 0.0 }))
        .px(px(l.stage_x))
        .items_center()
        .child(when(
            move || !room(),
            move || {
                view()
                    .w(px(l.stage_mark))
                    .h(px(l.stage_mark))
                    .mb(px(l.stage_mark_gap))
                    .rounded_full()
                    .items_center()
                    .justify_center()
                    .bg(move || colors().surface_window)
                    .text_color(move || colors().text_secondary)
                    .child(icons::signal_glyph(signal, l.icon_back))
            },
        ))
        .child(when(reconnecting, move || {
            view()
                .flex_row()
                .items_center()
                .gap(px(l.icon_text))
                .role(AccessibilityRole::Text)
                .label(move || {
                    strings::reconnecting(info().and_then(|n| n.why), retry_left().as_deref())
                })
                // Spoken once as it appears; the countdown beside it is not.
                .child(
                    label(strings::RECONNECTING, l.nav_title)
                        .font_weight(weight(l.bold))
                        .accessibility_live_region(|| LiveRegion::Polite),
                )
                .child(when(
                    move || retry_left().is_some(),
                    move || {
                        label(move || retry_left().unwrap_or_default(), l.nav_title)
                            .tabular_nums()
                            .text_color(move || colors().text_secondary)
                    },
                ))
        }))
        .child(when(
            move || !reconnecting() && line().is_some(),
            move || {
                text(move || line().unwrap_or_default())
                    .text_size(px(l.nav_title))
                    .font_weight(weight(l.bold))
                    .text_center()
                    .role(AccessibilityRole::Text)
            },
        ))
        .child(when(
            move || action().is_some(),
            move || {
                let what = move || {
                    if dials() {
                        strings::CONNECTING
                    } else {
                        action().map(PhaseAction::label).unwrap_or_default()
                    }
                };
                crate::parts::primary(what)
                    .mt(px(l.stage_actions_top))
                    .self_stretch()
                    .disabled(dials)
                    .opacity(move || if dials() { l.disabled } else { 1.0 })
                    .on_press(move || {
                        let Some(s) = state.live.server() else { return };
                        match untracked(action) {
                            Some(PhaseAction::RetryNow) => {
                                core(|c| c.retry_now(s.key));
                            }
                            Some(PhaseAction::TrustAgain) => {
                                live::confirmed(
                                    scene::trust_again_confirm(&s),
                                    admin::ask,
                                    move || state.live.trust_again(&s, None),
                                );
                            }
                            // The same join would meet the same refusal.
                            Some(PhaseAction::Join)
                                if scene::needs_invite(&Phase::of(Some(&s))) =>
                            {
                                state.sheet.set(Some(Sheet::Join));
                            }
                            Some(PhaseAction::Join) => {
                                if let Some(Err(why)) = state.join_card(
                                    Some(&s),
                                    Card {
                                        name: None,
                                        addr: "",
                                        key: "",
                                    },
                                ) {
                                    problem.set(Some(why.line()));
                                }
                            }
                            None => {}
                        }
                    })
            },
        ))
}

/// The guide line under the channel's icon, beside the people in it.
fn guide() -> impl IntoElement {
    let l = &PHONE;
    view()
        .absolute()
        .top(px(0.0))
        .bottom(px(0.0))
        .left(px(l.tree_guide))
        .w(px(l.hairline))
        .bg(move || colors().line)
        .accessibility_elements_hidden(true)
}

/// What a long press on channel `id` offers: 查看消息
/// (`scene::can_view_chat`).
fn channel_items(state: State, id: ChannelId) -> Vec<nsh_base::MenuButtonItem> {
    let server = state.live.server();
    let peek = server.is_some_and(|s| scene::can_view_chat(&s, id));
    let view = nsh_base::MenuButtonItem::new("view-messages", strings::VIEW_CHAT.get());
    peek.then_some(view).into_iter().collect()
}

fn channel(state: State, id: ChannelId, current: Highlight<ChannelId>) -> impl IntoElement {
    let channel = move || {
        let room = state.live.server().and_then(|s| s.room)?;
        room.channel(id).cloned()
    };
    let name = move || channel().map(|c| c.name).unwrap_or_default();
    let mine = move || current.is_selected(id);
    let unread = move || {
        let server = state.live.server();
        server.is_some_and(|s| state.live.channel_unread(&s, id))
    };
    let can_join = move || mine() || state.live.online();
    let people = move || {
        (state.live.room())
            .map(|r| {
                scene::people_in(&r, id)
                    .into_iter()
                    .map(|m| m.id)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let occupied = move || !people().is_empty();
    let face = move || {
        channel()
            .map(|c| images::channel_face(&c))
            .unwrap_or_default()
    };
    let pictured = move || face().picture.is_some();
    let l = &PHONE;
    let items = move || channel_items(state, id);
    let row = view()
        .relative()
        .h(px(styled(l.row, l.material_row)))
        .pl(px(l.channel_row_x))
        .pr(px(l.channel_row_x))
        .flex_row()
        .items_center()
        .gap(px(l.icon_text))
        .rounded(px(styled(
            l.channel_row_radius,
            l.material_channel_row_radius,
        )))
        .overflow_hidden()
        .map(move |v| current.row(v, id))
        .row_feedback()
        .disabled(move || !can_join())
        .role(AccessibilityRole::Button)
        .label(move || {
            let mut parts = vec![name()];
            if unread() {
                parts.push(strings::NEW_MESSAGES.get().to_owned());
            }
            strings::spoken(&parts.iter().map(String::as_str).collect::<Vec<_>>())
        })
        .accessibility_state(move || AccessibilityState {
            selected: mine(),
            disabled: !can_join(),
            ..AccessibilityState::default()
        })
        .on_press(move || state.open_channel(id))
        .child(
            view()
                .w(px(l.icon_row))
                .h(px(l.icon_row))
                .items_center()
                .justify_center()
                .text_color(move || {
                    if mine() {
                        colors().accent
                    } else if occupied() {
                        colors().text_secondary
                    } else {
                        colors().text_tertiary
                    }
                })
                .child(
                    when(pictured, move || {
                        view()
                            .w(px(l.icon_row))
                            .h(px(l.icon_row))
                            .rounded(px(l.radius_tag))
                            .overflow_hidden()
                            .child(picture(move || face().picture))
                    })
                    .otherwise(move || icon("speaker-wave", l.icon_row)),
                ),
        )
        .child(
            label(name, l.row_title)
                .style_with(move |s| {
                    s.font_weight(weight(if mine() {
                        l.bold
                    } else if occupied() {
                        l.semibold
                    } else {
                        l.medium
                    }))
                    .text_color(if mine() || occupied() {
                        colors().text_primary
                    } else {
                        colors().text_tertiary
                    })
                })
                .truncate()
                .flex_1(),
        )
        .child(when(occupied, move || {
            label(move || people().len().to_string(), l.footnote)
                .tabular_nums()
                .text_color(move || colors().text_tertiary)
                .accessibility_elements_hidden(true)
        }))
        .child(when(unread, move || {
            dot(l.unread_dot).test_id("channel-unread")
        }));
    view()
        .child(
            nsh_base::context_menu()
                .items(items)
                .disabled(move || items().is_empty())
                .title(move || Some(SharedString::from(name())))
                .on_select(move |choice: &SharedString| {
                    if &**choice == "view-messages" && !untracked(items).is_empty() {
                        state.view_messages(id);
                    }
                })
                .trigger(row),
        )
        .child(each(
            people,
            |u| *u,
            move |u, _| person(state, u.get_untracked()),
        ))
}

/// One person or bot in the tree: the avatar, the name with its tags, then
/// LIVE and the mark. While they play, the game has a line of its own under
/// all of these, its icon first, and the row the height of two.
fn person(state: State, id: UserId) -> impl IntoElement {
    let shown = state.person(id);
    let member = move || shown.get().map(|p| p.member);
    let mark = move || shown.with(|p| p.as_ref().map_or(Mark::None, |p| p.mark));
    let me = move || shown.with(|p| p.as_ref().is_some_and(|p| p.me));
    let face = move || shown.get().map(|p| p.face).unwrap_or_default();
    let speaking = move || mark() == Mark::Speaking;
    let name = move || {
        member()
            .map(|m| full_name(&m.name, m.suffix.as_deref(), false))
            .unwrap_or_default()
    };
    let admin = move || member().is_some_and(|m| m.admin);
    let bot = move || member().is_some_and(|m| m.bot);
    let status = move || member().as_ref().and_then(scene::status_dot);
    let game = move || {
        let playing = member()?.playing?;
        Some(scene::game_name(&playing).to_owned())
    };
    let plays = computed(move || game().is_some());
    let plays = move || plays.get();
    let art = computed(move || images::game_picture(member()?.playing?.icon.as_ref()));
    motion::arrange_on(move || (plays(), art.with(Option::is_some)));
    let l = &PHONE;
    let row = view()
        .relative()
        .h(move || {
            px(if plays() {
                l.row_two_line
            } else {
                styled(l.row, l.material_row)
            })
        })
        .pl(px(l.tree_person))
        .pr(px(l.channel_row_x))
        .flex_row()
        .items_center()
        .gap(px(l.icon_text))
        .rounded(px(styled(
            l.channel_row_radius,
            l.material_channel_row_radius,
        )))
        .row_feedback()
        .role(AccessibilityRole::Button)
        .label(move || {
            let said = (member().map(|m| spoken_person(&m, me(), mark()))).unwrap_or_default();
            let status = status().map(|dot| dot.word().get());
            let playing = game().map(|name| strings::playing(&name));
            let parts = [Some(said.as_str()), status, playing.as_deref()];
            strings::spoken(&parts.into_iter().flatten().collect::<Vec<_>>())
        })
        .on_press(move || {
            if untracked(me) {
                state.show_side(Side::Me { profile: false });
            } else if let Some(server) = untracked(|| state.live.server()) {
                if untracked(bot) {
                    state.open_bot(server.key, id);
                } else {
                    state.sheet.set(Some(Sheet::Volume(server.key, id)));
                }
            }
        })
        .child(guide())
        .child(avatar(face, l.avatar_tree, speaking, status))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .child(
                    view()
                        // The LIVE tag's touch area is taller than the line.
                        .h(px(l.body_line))
                        .flex_row()
                        .items_center()
                        .gap(px(l.icon_text))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex_row()
                                .items_center()
                                .gap(px(l.tag_gap))
                                .child(
                                    label(name, l.body)
                                        .style_with(move |s| {
                                            let (w, c) = if speaking() {
                                                (l.semibold, colors().text_primary)
                                            } else if me() {
                                                (l.medium, colors().text_primary)
                                            } else {
                                                (l.regular, colors().text_secondary)
                                            };
                                            s.font_weight(weight(w)).text_color(c)
                                        })
                                        .truncate()
                                        .flex_shrink(1.0),
                                )
                                .child(when(me, you_tag))
                                .child(when(admin, admin_tag))
                                .child(when(bot, bot_tag)),
                        )
                        .child(when(
                            move || member().is_some_and(|m| m.sharing.is_some()),
                            move || live_badge(state, id),
                        ))
                        .child(voice_mark(mark)),
                )
                .child(when(plays, move || {
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(SPACE_3))
                        .map(|v| motion::enter(v, -SPACE_2, 1.0))
                        .accessibility_elements_hidden(true)
                        .test_id("game")
                        .child(game_icon(move || art.get()))
                        .child(
                            label(move || game().unwrap_or_default(), l.caption)
                                .line_height(px(l.body_line))
                                .text_color(move || colors().text_tertiary)
                                .truncate()
                                .flex_shrink(1.0),
                        )
                })),
        );
    admin::held(state, id, row)
}

/// The LIVE tag on a sharer's row: a tap watches them where
/// `share::can_watch` says so, on the watch's page over the room page;
/// else it only shows.
fn live_badge(state: State, id: UserId) -> impl IntoElement {
    let l = &PHONE;
    let watchable = move || state.member(id).is_some_and(|m| state.live.can_watch(&m));
    view()
        .h(px(l.hit))
        .justify_center()
        .hit_slop(reach(l.hit))
        .flex_none()
        .role(move || {
            if watchable() {
                AccessibilityRole::Button
            } else {
                AccessibilityRole::Text
            }
        })
        .label(move || {
            (state.member(id))
                .map(|m| share::badge_label(watchable(), &m))
                .unwrap_or_default()
        })
        .test_id("live")
        .key_feedback()
        .on_press(move || {
            if untracked(watchable)
                && let Some(m) = state.member(id)
            {
                batch(|| {
                    if let Some(server) = untracked(|| state.live.server()) {
                        state.open_room(server);
                    }
                    state.watch_share(&m);
                });
            }
        })
        .child(live_tag(strings::LIVE))
}

#[cfg(test)]
mod tests {
    use howl_ui::core::{Hash, Img, ImgState, Playing, Status, Update};
    use nsh_engine::{EngineConfig, Root};
    use nsh_testing::Headless;

    use super::*;
    use crate::state::tests::mk_server;

    const FRIEND: UserId = UserId([2; 32]);
    const GAME: &str = "Hades";

    /// What the core says of the icon, in the order the taps go through.
    fn steps() -> [Option<ImgState>; 5] {
        [
            None,
            Some(ImgState::Loading),
            Some(ImgState::Ready("/i/art.jpg".into())),
            Some(ImgState::Gone),
            None,
        ]
    }

    /// The row of a friend who plays, and a key that takes the next step.
    #[component]
    fn Row() -> impl IntoElement {
        let state = State::new();
        let show = move |step: usize| {
            let mut server = mk_server(1, 2, Status::Online);
            let members = &mut server.room.as_mut().unwrap().members;
            let friend = members.iter_mut().find(|m| m.id == FRIEND).unwrap();
            friend.playing = Some(Playing {
                name: GAME.into(),
                name_zh: None,
                icon: steps()[step].clone().map(|state| Img {
                    hash: Hash([7; 32]),
                    state,
                }),
                wide: None,
            });
            state.live.apply(state, Update::Servers(vec![server]));
        };
        show(0);
        let step = stored(0);
        nsh_core::element::desktop::window()
            .id("main")
            .content(move || {
                view().flex_1().child(person(state, FRIEND)).child(
                    view()
                        .size(px(PHONE.hit))
                        .test_id("next")
                        .on_press(move || {
                            step.replace(step.get() + 1);
                            show(step.get());
                        }),
                )
            })
    }

    /// An icon on its way has its place, so the name after it moves once
    /// at most; one that failed or was never there leaves the name alone.
    #[test]
    fn a_games_name_makes_room_for_its_icon_once() {
        let mut app = Headless::start(EngineConfig::new(Root::of::<Row>())).unwrap();
        app.settle();
        let name = format!("id:game >> text:{GAME}");
        let place = |app: &Headless, selector: &str| {
            let layout = app.screen().layout(selector).unwrap();
            layout.map(|l| l.bounds)
        };
        let left = |app: &Headless| place(app, &name).expect("the name").origin.x.0;
        let alone = left(&app);
        for (n, step) in steps().into_iter().enumerate() {
            if n > 0 {
                app.press("id:next").unwrap();
                app.settle();
            }
            let kept = matches!(step, Some(ImgState::Loading | ImgState::Ready(_)));
            let here = matches!(step, Some(ImgState::Ready(_)));
            let icon = place(&app, "id:game >> id:game-picture");
            let side = icon.map(|b| (b.origin.x.0, b.size.width.0, b.size.height.0));
            let own = PHONE.game_icon;
            assert_eq!(side, kept.then_some((alone, own, own)), "{step:?}");
            let art = app.screen().count("id:game >> id:game-art");
            assert_eq!(art, Ok(usize::from(here)), "{step:?}");
            let by = if kept { own + SPACE_3 } else { 0.0 };
            assert_eq!(left(&app), alone + by, "{step:?}");
        }
    }
}
