//! One person's card: who they are, the game they play, how loud they are
//! for this user only, from −30 to +10 dB in whole steps with a tick at 0,
//! a mute only this user hears, and the admin actions this user may take on
//! them. It opens at the row the user clicked, or where they right-clicked
//! it; for an admin, a right-click opens a menu of the same items first,
//! with 移动到 and its submenu of channels, as a submenu needs a menu. The
//! bar over a watched share has the same level.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use howl_ui::core::{MAX_DB, MIN_DB, Member, Playing, ServerKey, UserId, Volume};
use howl_ui::images::{self, Shown};
use howl_ui::language::Word;
use howl_ui::live::core;
use howl_ui::motion::{self, Presence};
use howl_ui::scene::{self, Answer, Confirm, PersonAction};
use howl_ui::strings;
use howl_ui::theme::{self, colors};
use nsh_base::alert_dialog;
use nsh_core::prelude::*;

use crate::controls::{self, Button, Rail, action_row, button, switch};
use crate::parts::{
    Typeset, admin_badge, blank, face_of, game_picture, name_line, sized_avatar, track_press,
};
use crate::popup::{self, At, MenuItem, Popover, Trigger};
use crate::state::State;

/// The track's length: 5.8 points a dB, inset from the card's rows by
/// half a thumb so the thumb's edge lines up with them at either end.
const TRACK: f32 = theme::POPOVER_WIDTH - theme::SPACE_12 - theme::SPACE_12;

/// Right-click menu on a person's row or card: for an admin, the card's
/// items, then 移动到 with the channels to move them to, destructive ones
/// last; otherwise the card itself.
pub fn context_menu(state: State, m: &Member, at: Point<Points>) {
    let Some(server) = state.server_untracked() else {
        return;
    };
    let admin_items = scene::person_menu(&server, m.id, m.admin, m.silenced);
    let volume = scene::has_volume(&server, m.id);
    if admin_items.is_empty() {
        if volume {
            state.open_volume(m, At::Pointer(at));
        }
        return;
    }
    let mut items = Vec::new();
    if volume {
        let member = m.clone();
        items.push(MenuItem::new(strings::VOLUME.get()).on_select(move || {
            state.open_volume(&member, At::Pointer(at));
        }));
        let (user, now) = (m.id, m.volume);
        items.push(
            MenuItem::new(strings::MUTE_FOR_ME.get())
                .checked(now.muted)
                .on_select(move || {
                    let muted = !now.muted;
                    core(|c| c.set_volume(user, Volume { muted, ..now }));
                }),
        );
    }
    let (danger, safe): (Vec<_>, Vec<_>) = admin_items.into_iter().partition(|a| a.is_danger());
    let targets = scene::move_targets(&server, m.id);
    for (n, group) in [safe, danger].into_iter().enumerate() {
        if group.is_empty() {
            continue;
        }
        if !items.is_empty() {
            items.push(MenuItem::separator());
        }
        for action in group {
            let key = server.key;
            let user = m.id;
            let (name, suffix) = (m.name.clone(), m.suffix.clone());
            let item = MenuItem::new(action.label().get()).destructive(action.is_danger());
            items.push(item.on_select(move || {
                let who = (name.as_str(), suffix.as_deref());
                state.live.person_action(key, user, who, action, || {}, ask);
            }));
        }
        if n == 0 && !targets.is_empty() {
            let (key, user) = (server.key, m.id);
            let channels = targets.iter().map(|c| {
                let channel = c.id;
                MenuItem::new(c.name.clone()).on_select(move || {
                    core(|c| c.move_user(key, user, channel));
                })
            });
            items.push(MenuItem::submenu(strings::MOVE_TO.get(), channels));
        }
    }
    popup::context_menu(items, At::Pointer(at));
}

/// A question before an action, as the system's alert; it resolves to
/// the button the user pressed.
pub fn ask(confirm: Confirm) -> impl Future<Output = Answer> + 'static {
    let mut alert = alert_dialog()
        .title(confirm.title)
        .description(confirm.description.get())
        .cancel(Answer::CANCEL_ID, strings::CANCEL.get());
    alert = match confirm.destructive {
        true => alert.destructive(Answer::ACTION_ID, confirm.action.get()),
        false => alert.action(Answer::ACTION_ID, confirm.action.get()),
    };
    if let Some(also) = confirm.also {
        alert = alert.destructive(Answer::ALSO_ID, also.get());
    }
    let answer = alert.show();
    async move { Answer::from_action_id(answer.await.ok().and_then(|r| r.action).as_deref()) }
}

pub fn popover(state: State) -> impl IntoElement {
    let visible = Presence::new(move || state.volume.get());
    each(
        move || visible.get().into_iter().collect::<Vec<_>>(),
        |(_, user, _)| *user,
        move |target, _| {
            let close = move || state.volume.set(None);
            let person = move || -> Option<Member> {
                let (_, user, _) = target.get();
                state
                    .live
                    .room()?
                    .members
                    .into_iter()
                    .find(|m| m.id == user)
            };
            // A game that starts or ends moves the controls under it, as
            // its picture may: both wait for the end of a press on the card.
            let pressed = signal(false);
            let game = signal(None::<Playing>);
            effect(move || {
                if !pressed.get() {
                    game.set(person().and_then(|m| m.playing));
                }
            });
            let plays = move || game.with(Option::is_some);
            let art = move || game.with(|g| images::game_picture(g.as_ref()?.wide.as_ref()));
            motion::arrange_on(move || (plays(), art().is_some()));
            let volume = move || person().map(|m| m.volume).unwrap_or_default();
            let set = move |v: Volume| {
                if let Some(m) = person() {
                    core(|c| c.set_volume(m.id, v));
                }
            };
            let full_name = move || {
                person().map_or_else(String::new, |m| {
                    scene::full_name(&m.name, m.suffix.as_deref(), false)
                })
            };
            popup::popover(
                Popover::Person,
                visible,
                Trigger::At(|(_, _, anchor)| anchor),
                close,
                full_name,
                track_press(view(), pressed)
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(theme::SPACE_6))
                            .px(px(theme::SPACE_8))
                            .pt(px(theme::SPACE_8))
                            .pb(px(theme::SPACE_6))
                            .child(sized_avatar(
                                move || person().map_or_else(blank, |m| face_of(&m)),
                                || theme::AVATAR_POPOVER,
                                || false,
                                move || colors().surface_popover,
                            ))
                            .child(view().flex_1().min_w(px(0.0)).child(name_line(
                                move || person().map(|m| m.name).unwrap_or_default(),
                                move || person().and_then(|m| m.suffix),
                                false,
                                theme::FONT_PANE_TITLE,
                                move || colors().text_primary,
                                || FontWeight(theme::FONT_PANE_TITLE.weight),
                            )))
                            .child(when(move || person().is_some_and(|m| m.admin), admin_badge)),
                    )
                    .child(when(plays, move || {
                        let name = move || {
                            game.with(|g| g.as_ref().map(|g| scene::game_name(g).to_owned()))
                                .unwrap_or_default()
                        };
                        now_playing(name, art)
                    }))
                    .child(section().child(controls_of(
                        strings::VOLUME,
                        move || strings::volume_of(&full_name()),
                        volume,
                        set,
                    )))
                    .child(admin_actions(state, person, close)),
            )
        },
    )
}

/// A part of the card under a separator.
fn section() -> View {
    view()
        .px(px(theme::SPACE_8))
        .py(px(theme::SPACE_6))
        .border_t(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line)
}

/// 正在玩 and the whole name of the `game`, on as many lines as it takes,
/// beside its wide picture; a screen reader hears them as one.
fn now_playing(
    game: impl Fn() -> String + Copy + 'static,
    art: impl Fn() -> Option<Shown> + Copy + 'static,
) -> View {
    let high = theme::GAME_WIDE_POPOVER;
    section()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_6))
        .accessible(true)
        .role(AccessibilityRole::Text)
        .label(move || strings::playing(&game()))
        .test_id("now-playing")
        .child(game_picture(
            art,
            (theme::game_width(high), high),
            theme::RADIUS_ROW,
        ))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(theme::SPACE_1))
                .accessibility_elements_hidden(true)
                .child(
                    text(strings::NOW_PLAYING)
                        .font(theme::FONT_META)
                        .text_color(move || colors().text_tertiary),
                )
                .child(
                    text(game)
                        .font(theme::FONT_BODY_MEDIUM)
                        .text_color(move || colors().text_primary),
                ),
        )
}

/// The level under `title` with its value, 恢复 0 dB while it is off 0,
/// the slider named `label`, and 只对我静音 under it.
fn controls_of(
    title: Word,
    label: impl Fn() -> String + 'static,
    volume: impl Fn() -> Volume + Copy + 'static,
    set: impl Fn(Volume) + Copy + 'static,
) -> impl IntoElement {
    view()
        .gap(px(theme::SPACE_4))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_4))
                .h(px(theme::SMALL_KEY))
                .child(
                    text(title)
                        .font(theme::FONT_NOTE)
                        .flex_1()
                        .text_color(move || colors().text_secondary)
                        // The slider says it.
                        .accessibility_elements_hidden(true),
                )
                .child(
                    text(move || scene::db_label(volume().db))
                        .font(theme::FONT_META)
                        .tabular_nums()
                        .text_color(move || colors().text_body)
                        .test_id("db"),
                )
                .child(when(
                    move || volume().db != 0,
                    move || {
                        button(Button::Text, strings::RESET_VOLUME)
                            .test_id("volume-reset")
                            .on_press(move || set(Volume { db: 0, ..volume() }))
                    },
                )),
        )
        .child(level(label, TRACK, controls::RAIL, volume, set))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .h(px(theme::ROW_INSPECTOR))
                .child(text(strings::MUTE_FOR_ME).font(theme::FONT_BODY))
                .child(switch(
                    strings::MUTE_FOR_ME,
                    move || volume().muted,
                    move |muted| set(Volume { muted, ..volume() }),
                )),
        )
}

/// 管理: the admin actions this user may take on the person, destructive
/// ones last, apart from the others.
fn admin_actions(
    state: State,
    person: impl Fn() -> Option<Member> + Copy + 'static,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    type Item = (ServerKey, UserId, (String, Option<String>), PersonAction);
    let items = move || -> Vec<Item> {
        let Some(server) = state.live.server() else {
            return Vec::new();
        };
        let Some(m) = person() else {
            return Vec::new();
        };
        scene::person_menu(&server, m.id, m.admin, m.silenced)
            .into_iter()
            .map(|a| (server.key, m.id, (m.name.clone(), m.suffix.clone()), a))
            .collect()
    };
    let split = move || {
        let all = items();
        let safe = all.iter().any(|(.., a)| !a.is_danger());
        let danger = all.iter().any(|(.., a)| a.is_danger());
        safe && danger
    };
    when(
        move || !items().is_empty(),
        move || {
            view()
                .px(px(theme::SPACE_3))
                .py(px(theme::SPACE_4))
                .border_t(px(theme::SPACE_HAIRLINE))
                .border_color(move || colors().line)
                .child(
                    text(strings::MANAGE)
                        .role(AccessibilityRole::Header)
                        .font(theme::FONT_SECTION)
                        .text_color(move || colors().text_tertiary)
                        .px(px(theme::SPACE_5))
                        .pt(px(theme::SPACE_1))
                        .pb(px(theme::SPACE_3)),
                )
                .child(each(
                    items,
                    |(.., a)| *a,
                    move |entry, _| {
                        let (.., action) = entry.get_untracked();
                        let gap = move || split() && action.is_danger();
                        view()
                            .child(when(gap, || {
                                view()
                                    .h(px(theme::SPACE_HAIRLINE))
                                    .mx(px(theme::SPACE_5))
                                    .my(px(theme::SPACE_2))
                                    .bg(move || colors().line)
                            }))
                            .child(
                                action_row(action_icon(action), action.label(), action.is_danger())
                                    .disabled(move || !state.live.online())
                                    .on_press(move || {
                                        let (key, user, (name, suffix), action) =
                                            entry.get_untracked();
                                        let who = (name.as_str(), suffix.as_deref());
                                        state
                                            .live
                                            .person_action(key, user, who, action, close, ask);
                                    }),
                            )
                    },
                ))
        },
    )
}

fn action_icon(action: PersonAction) -> &'static str {
    match action {
        PersonAction::GrantAdmin => "shield",
        PersonAction::RevokeAdmin => "shield-off",
        PersonAction::Silence => "mic-off",
        PersonAction::Unsilence => "mic",
        PersonAction::Kick => "hang-up",
        PersonAction::Remove => "user-x",
        PersonAction::Ban { .. } => "ban",
    }
}

/// The slider, `width` wide, and its tick at 0 dB. A double click puts it
/// back to 0.
pub fn level(
    label: impl Fn() -> String + 'static,
    width: f32,
    rail: Rail,
    volume: impl Fn() -> Volume + Copy + 'static,
    set: impl Fn(Volume) + Copy + 'static,
) -> impl IntoElement {
    let last = Rc::new(Cell::new(None));
    view()
        .relative()
        .w(px(width))
        .mx(px(theme::SPACE_4))
        .test_id("volume")
        // The slider takes the presses on it, so the double click is read
        // from the releases that pass through here: two at one spot
        // within the system's usual half second.
        .on_mouse_up(move |e: &MouseEvent| {
            if e.button != Some(MouseButton::Left) {
                return;
            }
            let now = Instant::now();
            let double = last.get().is_some_and(|(at, p): (Instant, Point<Points>)| {
                now - at < Duration::from_millis(500)
                    && (p.x.0 - e.page_position.x.0).abs() < 4.0
                    && (p.y.0 - e.page_position.y.0).abs() < 4.0
            });
            last.set(if double {
                None
            } else {
                Some((now, e.page_position))
            });
            if double {
                set(Volume { db: 0, ..volume() });
            }
        })
        .child(
            // The design starts the tick a hairline under the track.
            view()
                .test_id("zero")
                .absolute()
                .top(px(
                    theme::half(theme::SLIDER + theme::TRACK) + theme::SPACE_HAIRLINE
                ))
                .left(px(
                    scene::db_at(0) * width - theme::half(theme::BORDER_STRONG)
                ))
                .w(px(theme::BORDER_STRONG))
                .h(px(theme::TICK_HEIGHT))
                .rounded_full()
                .bg(move || colors().fill_handle),
        )
        .child(controls::slider(
            label,
            rail,
            (f64::from(MIN_DB), f64::from(MAX_DB), 1.0),
            move || f64::from(volume().db),
            move |db| {
                set(Volume {
                    db: db.round() as i8,
                    ..volume()
                })
            },
        ))
}
