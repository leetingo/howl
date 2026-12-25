//! The room page, pushed over the root: the channel whose chat shows,
//! which in voice is the one this user is in. The header names it with
//! the link's signal, and opens its chat; under it the shares as tiles,
//! one watched at a time, then the people in its voice as cards in two
//! columns; at the bottom the call bar, or 加入语音 out of voice.

use howl_ui::core::{ChannelId, UserId};
use howl_ui::images::Face;
use howl_ui::media::Shows;
use howl_ui::motion::{self, Feedback};
use howl_ui::scene::{self, Mark, Phase, full_name, spoken_person};
use howl_ui::share;
use howl_ui::strings;
use howl_ui::theme::{PHONE, colors, dimmed, half, weight};
use nsh_core::prelude::*;

use nsh_core::element::{HeaderTitleAlign, ImageSrc};

use crate::look::{
    admin_tag, avatar, avatar_on, dot, icon, label, signal_icon, styled, voice_mark, you_tag,
};
use crate::state::{Page, Sheet, Side, State};

fn channel(state: State) -> Option<(ChannelId, String)> {
    let id = state.channel_open()?;
    let room = state.live.room()?;
    Some((id, room.channel(id)?.name.clone()))
}

pub fn page(state: State) -> impl IntoElement {
    let l = &PHONE;
    let name = move || channel(state).map(|(_, n)| n).unwrap_or_default();
    let retrying = move || matches!(state.live.phase(), Phase::Retrying { .. });
    nsh_base::nav_page()
        .key("channel")
        .test_id("page-channel")
        .title(name)
        .header_title(title(state))
        .header_title_align(HeaderTitleAlign::Left)
        .header_back_title(strings::BACK)
        .header_right(chat_key(state))
        // iOS draws its own bar button, with a badge while there is news.
        .header_right_symbol(move || {
            SharedString::from(if state.chat_news() {
                "message.badge"
            } else {
                "message"
            })
        })
        .header_style_with(crate::look::header)
        .header_shadow_visible(false)
        .on_dismiss(move || state.back_from(Page::Room))
        .child(
            view()
                .flex_1()
                .relative()
                .bg(move || colors().surface_window)
                .child(
                    scroll().flex_1().child(
                        view()
                            .px(px(l.room_x))
                            .pt(px(l.tree_top))
                            .pb(move || px(crate::dock::room(state, Page::Room)))
                            .gap(px(l.room_gap))
                            .child(when(retrying, move || crate::home::notice(state)))
                            .child(tiles(state))
                            .child(
                                view()
                                    .opacity(move || dimmed(retrying()))
                                    .child(members(state)),
                            ),
                    ),
                )
                .child(crate::call::bar(state))
                .child(join_voice(state)),
        )
}

/// 加入语音 where the call bar stands, out of voice: back into the voice
/// of the page's channel, with the call.
fn join_voice(state: State) -> impl IntoElement {
    let l = &PHONE;
    when(
        move || {
            keyboard_height().0 == 0.0
                && crate::dock::room_foot(state) == Some(crate::dock::Foot::JoinVoice)
        },
        move || {
            crate::parts::primary(|| strings::JOIN_VOICE)
                .absolute()
                .left(px(styled(l.dock_x, l.material_dock_x)))
                .right(px(styled(l.dock_x, l.material_dock_x)))
                .bottom(|| px(crate::dock::bottom()))
                .map(|v| motion::enter(v, l.dock_floor, 0.97))
                .test_id("join-voice")
                .on_press(move || state.join_voice())
        },
    )
}

/// The channel's name and the link's signal, which open 网络; the
/// signal's word, as the latency, is in its spoken name.
pub fn title(state: State) -> impl IntoElement {
    let l = &PHONE;
    let name = move || channel(state).map(|(_, n)| n).unwrap_or_default();
    let shown = move || state.live.server().map(|s| state.live.shown(s));
    let signal = move || shown().map_or(scene::Signal::Off, |s| scene::Signal::of(&s));
    view()
        .flex_row()
        .items_center()
        .min_h(px(l.hit))
        .gap(px(l.title_gap))
        .role(AccessibilityRole::Button)
        .label(move || strings::spoken(&[&name(), &signal().label()]))
        .hint(strings::NETWORK_DETAILS)
        .key_feedback()
        .test_id("room-title")
        .on_press(move || {
            if let Some(s) = state.live.server() {
                state.sheet.set(Some(Sheet::Network(s.key)));
            }
        })
        .child(
            label(name, l.nav_title)
                .font_weight(weight(styled(l.semibold, l.regular)))
                .truncate()
                .accessibility_elements_hidden(true),
        )
        .child(signal_icon(signal, l.icon_row))
}

/// 聊天: opens the chat page, with a dot while it holds what this user has
/// not seen. iOS shows its own bar button and presses this.
fn chat_key(state: State) -> impl IntoElement {
    let l = &PHONE;
    let unread = move || state.chat_news();
    let size = styled(l.hit, l.material_key);
    view()
        .relative()
        .w(px(size))
        .h(px(size))
        .items_center()
        .justify_center()
        .text_color(move || colors().text_primary)
        .role(AccessibilityRole::Button)
        .label(move || {
            if unread() {
                strings::spoken(&[strings::CHAT.get(), strings::NEW_MESSAGES.get()])
            } else {
                strings::CHAT.get().to_owned()
            }
        })
        .rounded_full()
        .key_feedback()
        .test_id("open-chat")
        .on_press(move || state.open_chat())
        .child(icon("message", l.icon_bar))
        .child(when(unread, move || {
            view()
                .absolute()
                .top(px(l.dock_badge_y))
                .right(px(l.dock_badge_y))
                .child(dot(l.unread_dot).test_id("chat-unread"))
        }))
}

/// The people in the voice of the channel shown, one voice card each, as
/// every list orders them.
fn people(state: State) -> Vec<UserId> {
    let Some((id, _)) = channel(state) else {
        return Vec::new();
    };
    let Some(room) = state.live.room() else {
        return Vec::new();
    };
    (scene::people_in(&room, id).into_iter())
        .map(|m| m.id)
        .collect()
}

fn sharers(state: State) -> Vec<UserId> {
    people(state)
        .into_iter()
        .filter(|u| state.member(*u).is_some_and(|m| m.sharing.is_some()))
        .collect()
}

/// The shares, one tile each; several swipe sideways a tile at a time,
/// with a dot per tile.
fn tiles(state: State) -> impl IntoElement {
    let l = &PHONE;
    let list = computed(move || sharers(state));
    let at = signal(0usize);
    let many = move || list.with(|s| s.len() > 1);
    let width = move || {
        let full = window().width.0 - 2.0 * l.room_x;
        let width = if many() { full - l.tile_peek } else { full };
        width.max(0.0)
    };
    when(
        move || list.with(|s| !s.is_empty()),
        move || {
            view()
                .mx(px(-l.room_x))
                .map(|v| motion::enter(v.origin_top(), -l.room_gap, 0.96))
                .gap(px(l.tag_gap))
                .child(
                    scroll()
                        .horizontal()
                        .scrollbar(nsh_core::ScrollbarSetting::Hidden)
                        // A release rests on a tile: the one it was
                        // flicked to, one at most, else the nearest.
                        .snap_interval(move || px(width() + l.tile_gap))
                        .disable_interval_momentum(true)
                        .deceleration(PHONE.tiles_deceleration)
                        .on_scroll(move |e: &ScrollEvent| {
                            let step = width() + l.tile_gap;
                            at.set(((e.offset.x.0 / step).round().max(0.0)) as usize);
                        })
                        .child(
                            view()
                                .flex_row()
                                .px(px(l.room_x))
                                .gap(px(l.tile_gap))
                                .child(each(
                                    move || list.get(),
                                    |u| *u,
                                    move |u, _| tile(state, u.get_untracked(), width),
                                )),
                        ),
                )
                .child(when(many, move || {
                    view()
                        .flex_row()
                        .justify_center()
                        .gap(px(l.page_dot))
                        .accessibility_elements_hidden(true)
                        .child(each(
                            move || (0..list.with(Vec::len)).collect::<Vec<_>>(),
                            |i| *i,
                            move |i, _| {
                                let i = i.get_untracked();
                                view()
                                    .w(px(l.page_dot))
                                    .h(px(l.page_dot))
                                    .rounded_full()
                                    .scale(move || {
                                        if at.get() == i {
                                            1.0
                                        } else {
                                            motion::scale(0.76)
                                        }
                                    })
                                    .transition()
                                    .duration(|| motion::duration(howl_ui::theme::DURATION_RELEASE))
                                    .bg(move || {
                                        if at.get() == i {
                                            colors().text_primary
                                        } else {
                                            colors().line_strong
                                        }
                                    })
                            },
                        ))
                }))
        },
    )
}

/// One share: while this user watches it, its picture with the sharer's
/// name and a close button, and a tap opens its page; this
/// user's own, its preview with who watches, and a tap fills the page
/// with that; else the tile that offers it.
fn tile(state: State, user: UserId, width: impl Fn() -> f32 + Copy + 'static) -> impl IntoElement {
    let l = &PHONE;
    let member = move || state.member(user);
    let name = move || {
        member()
            .map(|m| full_name(&m.name, m.suffix.as_deref(), false))
            .unwrap_or_default()
    };
    let face = move || state.face(user);
    let watched = move || state.live.watch().is_some_and(|w| w.sharer == user);
    let mine = move || state.live.room().is_some_and(|r| r.me == user);
    let base = move || {
        view()
            .w(move || px(width()))
            .h(px(l.tile))
            .rounded(px(styled(
                l.member_card_radius,
                l.material_member_card_radius,
            )))
            .overflow_hidden()
            .relative()
    };
    when(watched, move || {
        // The watch may start from the channel list or a notification, with
        // its tile past the strip's edge.
        let shown = element_ref();
        let reveal = RevealOptions::default()
            .horizontal(ScrollAlignment::Start)
            .vertical(ScrollAlignment::Nearest);
        base()
            .element_ref(&shown)
            .on_layout(move |_: &Bounds<Points>| shown.reveal(reveal))
            .bg(move || colors().viewer)
            .role(AccessibilityRole::Button)
            .label(move || state.live.watch().map(|w| w.label()).unwrap_or_default())
            .tile_feedback()
            .test_id("share-view")
            .on_press(move || state.open_watch())
            .child(when(
                move || state.top() == Page::Room,
                move || {
                    crate::watch::screen(
                        Shows::Watch,
                        move || crate::watch::sharer_face(state),
                        || colors().viewer,
                        Some(crate::watch::Line {
                            state,
                            size: l.emphasis,
                            ink: || colors().text_on_accent,
                        }),
                    )
                },
            ))
            .child(
                name_chip(face, name)
                    .absolute()
                    .left(px(l.tile_inset))
                    .bottom(px(l.tile_inset))
                    .accessibility_elements_hidden(true),
            )
            .child(
                view()
                    .absolute()
                    .top(px(l.tile_inset))
                    .right(px(l.tile_inset))
                    .w(px(l.tile_close))
                    .h(px(l.tile_close))
                    .rounded_full()
                    .items_center()
                    .justify_center()
                    .bg(move || colors().fill_on_picture)
                    .text_color(move || colors().text_on_accent)
                    .hit_slop(crate::look::reach(l.tile_close))
                    .role(AccessibilityRole::Button)
                    .label(strings::STOP_WATCHING)
                    .key_feedback()
                    .test_id("stop-watching")
                    .on_press(move || state.stop_watching())
                    .child(icon("x", l.icon_small_key)),
            )
    })
    .otherwise(move || {
        when(mine, move || preview_tile(state, user, width))
            .otherwise(move || unwatched(state, user, base()))
    })
}

/// The sharer's name with their face, on a picture.
fn name_chip(face: impl Fn() -> Face + 'static, name: impl Fn() -> String + 'static) -> View {
    let l = &PHONE;
    view()
        .h(px(l.chip))
        .max_w(relative(1.0))
        .pl(px(l.message_line_gap))
        .pr(px(l.tile_inset))
        .rounded_full()
        .flex_row()
        .items_center()
        .gap(px(l.tag_gap))
        .bg(move || colors().fill_on_picture)
        .child(avatar(face, l.chip_avatar, || false, || None))
        .child(
            label(name, l.emphasis)
                .font_weight(weight(l.semibold))
                .text_color(move || colors().text_on_accent)
                .truncate()
                .flex_shrink(1.0),
        )
}

/// A share this user does not watch, on `tile`. Its newest picture fills
/// the tile, with a shade and the sharer where the watched tile names them;
/// before there is one, the sharer's face and what they share. The game
/// they play and 观看 keep their places at the bottom, so that a picture
/// that comes moves no key from under a finger.
fn unwatched(state: State, user: UserId, tile: View) -> impl IntoElement {
    let l = &PHONE;
    let member = move || state.member(user);
    let name = move || {
        member()
            .map(|m| full_name(&m.name, m.suffix.as_deref(), false))
            .unwrap_or_default()
    };
    let face = move || state.face(user);
    // Each source is an image of its own to the caches, so only a new
    // picture may make one.
    let still = computed(move || member().and_then(|m| m.still));
    let picture = computed(move || {
        let s = still.get()?;
        Some(ImageSrc::rgba(s.width, s.height, s.rgba))
    });
    let playing = computed(move || {
        let game = member()?.playing?;
        Some(scene::game_name(&game).to_owned())
    });
    let said = move || {
        member()
            .map(|m| share::tile_label(&name(), &m))
            .unwrap_or_default()
    };
    let pictured = move || picture.with(Option::is_some);
    let still = move || {
        view()
            .absolute()
            .inset_0()
            .accessibility_elements_hidden(true)
            .child(
                image(move || picture.get().expect("shown only with a picture"))
                    .object_fit(ResizeMode::Cover)
                    .size_full()
                    .test_id("share-still"),
            )
            .child(
                view()
                    .absolute()
                    .left(px(0.0))
                    .right(px(0.0))
                    .bottom(px(0.0))
                    .h(px(l.tile_shade))
                    .bg_linear_to_b()
                    .gradient_from(move || colors().clear)
                    .gradient_to(move || colors().shade_media),
            )
    };
    let sharer = move || {
        view()
            .absolute()
            .left(px(l.tile_inset))
            .right(px(l.tile_inset))
            .top(px(l.tile_inset))
            .bottom(px(l.tile_inset + l.watch_button + l.tile_inset))
            .items_center()
            .justify_center()
            .gap(px(l.card_gap))
            .accessibility_elements_hidden(true)
            .child(
                view()
                    .rounded_full()
                    .child(avatar(face, l.tile_avatar, || false, || None)),
            )
            .child(
                view()
                    .max_w(relative(1.0))
                    .flex_row()
                    .items_center()
                    .gap(px(l.tag_gap))
                    .text_color(move || colors().media_text)
                    .child(icon("screen", l.icon_small_key))
                    .child(
                        label(
                            move || {
                                member()
                                    .map(|m| share::shares(&name(), &m))
                                    .unwrap_or_default()
                            },
                            l.emphasis,
                        )
                        .font_weight(weight(l.semibold))
                        .truncate()
                        .flex_shrink(1.0),
                    ),
            )
    };
    let game = move || {
        label(move || playing.get().unwrap_or_default(), l.footnote)
            .text_color(move || colors().text_on_accent)
            .truncate()
            .max_w(relative(1.0))
            .test_id("share-game")
    };
    tile.bg(move || colors().surface_media)
        .test_id("share-tile")
        .child(when(pictured, still).otherwise(sharer))
        .child(
            view()
                .absolute()
                .left(px(l.tile_inset))
                .right(px(l.tile_inset))
                .bottom(px(l.tile_inset))
                .min_h(px(l.watch_button))
                .flex_row()
                .items_end()
                .gap(px(l.card_gap))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .items_start()
                        .gap(px(l.tag_gap))
                        .role(AccessibilityRole::Text)
                        .label(said)
                        .child(when(pictured, move || {
                            name_chip(face, name).accessibility_elements_hidden(true)
                        }))
                        .child(when(
                            move || playing.with(Option::is_some),
                            move || game().accessibility_elements_hidden(true),
                        )),
                )
                .child(watch_key(state, user)),
        )
}

/// 观看, where this user may watch `user`'s share.
fn watch_key(state: State, user: UserId) -> impl IntoElement {
    let l = &PHONE;
    let member = move || state.member(user);
    when(
        move || member().is_some_and(|m| state.live.can_watch(&m)),
        move || {
            view()
                .h(px(l.watch_button))
                .px(px(l.watch_pad))
                .flex_none()
                .rounded_full()
                .justify_center()
                .bg(move || colors().action)
                .hit_slop(crate::look::reach(l.watch_button))
                .role(AccessibilityRole::Button)
                .label(move || {
                    member()
                        .map(|m| share::badge_label(true, &m))
                        .unwrap_or_default()
                })
                .key_feedback()
                .test_id("watch")
                .on_press(move || {
                    if let Some(m) = member() {
                        state.watch_share(&m);
                    }
                })
                .child(
                    label(strings::WATCH, l.emphasis)
                        .font_weight(weight(l.semibold))
                        .text_color(move || colors().action_on)
                        .accessibility_elements_hidden(true),
                )
        },
    )
}

/// This user's own share: its preview, as its watchers get it, which a
/// tap fills the page with, and who watches it. Only the room page on top
/// shows the picture, as the preview page takes it when it opens.
fn preview_tile(
    state: State,
    user: UserId,
    width: impl Fn() -> f32 + Copy + 'static,
) -> impl IntoElement {
    let l = &PHONE;
    let watchers = move || {
        let room = state.live.room();
        room.map(|r| strings::watched_by(&share::watchers(&r)))
            .unwrap_or_default()
    };
    view()
        .w(move || px(width()))
        .h(px(l.tile))
        .rounded(px(styled(
            l.member_card_radius,
            l.material_member_card_radius,
        )))
        .overflow_hidden()
        .relative()
        .bg(move || colors().viewer)
        .test_id("preview-tile")
        .child(
            view()
                .absolute()
                .inset_0()
                .role(AccessibilityRole::Button)
                .label(strings::PREVIEW)
                .tile_feedback()
                .test_id("preview")
                .on_press(move || state.open_preview())
                .child(when(
                    move || state.top() == Page::Room,
                    move || {
                        crate::preview::view_of(state, move || state.face(user), || colors().viewer)
                    },
                )),
        )
        // The row spans the tile, so the chip in it grows with its line
        // up to the tile's width.
        .child(
            view()
                .absolute()
                .left(px(l.tile_inset))
                .right(px(l.tile_inset))
                .bottom(px(l.tile_inset))
                .flex_row()
                .test_id("watchers")
                .child(
                    view()
                        .h(px(l.chip))
                        .px(px(l.tile_inset))
                        .rounded_full()
                        .flex_row()
                        .items_center()
                        .bg(move || colors().fill_on_picture)
                        .role(AccessibilityRole::Text)
                        .label(watchers)
                        .child(
                            label(watchers, l.footnote)
                                .text_color(move || colors().media_text)
                                .accessibility_elements_hidden(true),
                        ),
                ),
        )
}

/// The people as cards in two columns, this user first.
fn members(state: State) -> impl IntoElement {
    let l = &PHONE;
    let members = computed(move || people(state));
    motion::arrange_on(move || (members.get(), sharers(state)));
    let width = move || half(window().width.0 - 2.0 * l.room_x - l.room_gap).max(0.0);
    view()
        .flex_row()
        .flex_wrap()
        .gap(px(l.room_gap))
        .child(each(
            move || members.get(),
            |u| *u,
            move |u, _| {
                view()
                    .map(|v| motion::enter(v, l.room_gap, 0.94))
                    .child(member(state, u.get_untracked(), width))
            },
        ))
}

/// A person's card: the face in its middle, the name at its bottom left
/// with 你 or 管理员, a red mark for mic or sound off at its top right.
/// Who speaks has the accent edge and an accent name. A tap opens their
/// volume, or 我 for this user; a long press, an admin's menu.
fn member(state: State, id: UserId, width: impl Fn() -> f32 + Copy + 'static) -> impl IntoElement {
    let l = &PHONE;
    let shown = state.person(id);
    let person = move || shown.get().map(|p| p.member);
    let mark = move || shown.with(|p| p.as_ref().map_or(Mark::None, |p| p.mark));
    let me = move || shown.with(|p| p.as_ref().is_some_and(|p| p.me));
    let face = move || shown.get().map(|p| p.face).unwrap_or_default();
    let speaking = move || mark() == Mark::Speaking;
    let admin = move || person().is_some_and(|m| m.admin);
    let name = move || {
        person()
            .map(|m| full_name(&m.name, m.suffix.as_deref(), false))
            .unwrap_or_default()
    };
    let card = view()
        .relative()
        .w(move || px(width()))
        .h(px(l.member_card))
        .rounded(px(styled(
            l.member_card_radius,
            l.material_member_card_radius,
        )))
        .border(px(l.member_ring))
        .border_color(move || {
            if speaking() {
                colors().accent
            } else {
                colors().clear
            }
        })
        .items_center()
        .justify_center()
        .bg(|| colors().surface_stage)
        .bg_radial()
        .gradient_from(move || colors().avatar_ground(face().color))
        .gradient_to(|| colors().surface_stage)
        .tile_feedback()
        .role(AccessibilityRole::Button)
        .label(move || {
            let said = (person().map(|m| spoken_person(&m, me(), mark()))).unwrap_or_default();
            match person().as_ref().and_then(scene::status_dot) {
                Some(dot) => strings::spoken(&[&said, dot.word().get()]),
                None => said,
            }
        })
        .test_id("card")
        .on_press(move || {
            if untracked(me) {
                state.show_side(Side::Me(None));
            } else if let Some(server) = untracked(|| state.live.server()) {
                state.sheet.set(Some(Sheet::Volume(server.key, id)));
            }
        })
        .child(avatar_on(
            || colors().surface_stage,
            face,
            l.member_avatar,
            || false,
            move || person().as_ref().and_then(scene::status_dot),
        ))
        .child(
            view()
                .absolute()
                .top(px(l.member_name_x))
                .right(px(l.member_name_x))
                .child(voice_mark(mark)),
        )
        .child(
            view()
                .absolute()
                .left(px(l.member_name_x))
                .right(px(l.member_name_x))
                .bottom(px(l.member_name_y))
                .flex_row()
                .items_center()
                .gap(px(l.tag_gap))
                .accessibility_elements_hidden(true)
                .child(
                    label(name, l.footnote)
                        .style_with(move |s| {
                            let (w, c) = if speaking() {
                                (l.semibold, colors().accent_text)
                            } else {
                                (l.medium, colors().text_primary)
                            };
                            s.font_weight(weight(w)).text_color(c)
                        })
                        .truncate()
                        .flex_shrink(1.0),
                )
                .child(when(me, you_tag))
                .child(when(admin, admin_tag)),
        );
    crate::admin::held(state, id, card)
}
