//! One person: their volume for this user only, and the actions this user
//! may take on them as an admin. The watched share's sound has the same
//! volume and mute.

use howl_ui::core::{MAX_DB, MIN_DB, ServerKey, UserId, Volume};
use howl_ui::live::core;
use howl_ui::motion::{self, Feedback};
use howl_ui::scene::{self, PersonAction, db_label, full_name, name_tail};
use howl_ui::strings;
use howl_ui::theme::{PHONE, SPACE_2, SPACE_6, SPACE_10, box_shadow, colors, shadows, weight};
use nsh_base::SliderValue;
use nsh_core::prelude::*;

use crate::admin;
use crate::look::{avatar_on, ios, label, styled};
use crate::parts::{item, scrolled, slider_thumb, toggle};
use crate::state::State;

/// The volume sheet's title: the person's avatar and name, and under the
/// name their status while it says more than 在线, which screen readers
/// hear once, as the header.
pub fn title(state: State, server: ServerKey, user: UserId) -> AnyElement {
    let l = &PHONE;
    let member = move || state.member_on(server, user);
    let name = move || member().map(|m| m.name).unwrap_or_default();
    let full = move || {
        member()
            .map(|m| full_name(&m.name, m.suffix.as_deref(), false))
            .unwrap_or_default()
    };
    let dot = move || member().as_ref().and_then(scene::status_dot);
    let status = move || {
        let m = member()?;
        let more = scene::status_dot(&m).is_some() || m.note.is_some() || m.playing.is_some();
        more.then(|| scene::status_line(&m))?.map(|s| s.to_string())
    };
    view()
        .role(AccessibilityRole::Header)
        .label(move || match status() {
            Some(status) => strings::spoken(&[&full(), &status]),
            None => full(),
        })
        .flex_row()
        .items_center()
        .gap(px(l.volume_title_gap))
        .child(avatar_on(
            || colors().surface_stage,
            move || state.face(user),
            l.volume_avatar,
            || false,
            dot,
        ))
        .child(
            view()
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .accessibility_elements_hidden(true)
                .child(
                    view()
                        .flex_row()
                        .items_baseline()
                        .child(label(name, l.nav_title).font_weight(weight(PHONE.bold)))
                        .child(
                            label(
                                move || {
                                    member()
                                        .map(|m| name_tail(m.suffix.as_deref(), false))
                                        .unwrap_or_default()
                                },
                                l.nav_title,
                            )
                            .text_color(move || colors().text_tertiary),
                        ),
                )
                .child(when(
                    move || status().is_some(),
                    move || {
                        label(move || status().unwrap_or_default(), l.meta)
                            .text_color(move || colors().text_secondary)
                            .truncate()
                            .test_id("person-status")
                    },
                )),
        )
        .into_element()
}

/// The height a person's sheet rests at: all of `page` shows, an admin's
/// actions too.
pub fn height(state: State, server: ServerKey, user: UserId) -> f32 {
    let l = &PHONE;
    match untracked(|| shown_actions(state, server, user)).len() {
        0 => l.sheet_volume,
        rows => l.sheet_volume + SPACE_10 + rows as f32 * styled(l.item, l.material_item),
    }
}

/// One person's volume for this user: −30 to +10 dB in whole steps, and a
/// mute only this user hears; then an admin's actions.
pub fn page(state: State, server: ServerKey, user: UserId) -> impl IntoElement {
    let member = move || state.member_on(server, user);
    let volume = move || member().map(|m| m.volume).unwrap_or_default();
    let who = move || {
        member()
            .map(|m| full_name(&m.name, m.suffix.as_deref(), false))
            .unwrap_or_default()
    };
    let set = move |v: Volume| {
        core(|c| c.set_volume(user, v));
    };
    // Large text or a low window can make it higher than the sheet.
    scrolled(
        view()
            .pt(px(SPACE_2))
            .pb(px(SPACE_10))
            .child(controls(move || strings::volume_of(&who()), volume, set))
            .child(actions(state, server, user)),
    )
}

/// The sound of the shares this user watches, on every server: its level
/// and a mute, as a person's.
pub fn share_page(state: State) -> impl IntoElement {
    let volume = move || state.live.share_volume();
    let set = move |v: Volume| {
        core(|c| c.set_share_volume(v));
    };
    view().flex_1().pt(px(SPACE_2)).child(controls(
        || strings::SHARE_VOLUME.get().to_owned(),
        volume,
        set,
    ))
}

/// −30 to +10 dB in whole steps on a slider named `name`, and
/// 只对我静音.
fn controls(
    name: impl Fn() -> String + 'static,
    volume: impl Fn() -> Volume + Copy + 'static,
    set: impl Fn(Volume) + Copy + 'static,
) -> impl IntoElement {
    let l = &PHONE;
    let db = move || db_label(volume().db);
    let db_ref = element_ref();
    view()
        .mx(px(l.group_x))
        .rounded(px(l.group_radius))
        .overflow_hidden()
        .bg(move || colors().surface_card)
        .child(
            view()
                .px(px(l.item_x))
                .py(px(SPACE_6))
                .gap(px(SPACE_6))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .child(label(strings::VOLUME, l.row_title).flex_1())
                        .child(
                            label(db, l.row_title)
                                .tabular_nums()
                                .text_color(move || colors().text_secondary)
                                .element_ref(&db_ref),
                        ),
                )
                .child(
                    nsh_base::slider()
                        .min(f64::from(MIN_DB))
                        .max(f64::from(MAX_DB))
                        .step(1.0)
                        .value(move || Some(SliderValue::Single(f64::from(volume().db))))
                        .accessibility_label(move || Some(name().into()))
                        .accessibility_described_by(db_ref)
                        .test_id("volume")
                        // The track takes touches over the full
                        // touch-target height; the indicator draws the
                        // 6 pt rail centered inside it.
                        .track_style(move |s| s.h(px(l.touch)).justify_center())
                        .indicator_style(move |s| {
                            s.h(px(l.track)).rounded_full().bg(|| colors().line_strong)
                        })
                        .range_style(move |s| {
                            s.h(px(l.track)).rounded_full().bg(|| colors().action)
                        })
                        .thumb_style(move |s| {
                            slider_thumb(s).w(px(styled(l.slider, l.threshold_mark)))
                        })
                        .render_thumb(|_: &nsh_base::SliderThumbContext| {
                            let thumb = motion::slider_thumb();
                            if ios() {
                                thumb
                                    .bg(|| colors().knob)
                                    .style_with(|s| s.shadow(box_shadow(shadows().shadow_e1)))
                            } else {
                                thumb.bg(|| colors().action)
                            }
                        })
                        .on_change(move |v: &SliderValue| {
                            if let SliderValue::Single(db) = *v {
                                set(Volume {
                                    db: db.round() as i8,
                                    muted: volume().muted,
                                });
                            }
                        }),
                ),
        )
        .child(
            item(false)
                .child(label(strings::MUTE_FOR_ME, l.row_title).flex_1())
                .child(toggle(
                    strings::MUTE_FOR_ME,
                    move || volume().muted,
                    move |muted| set(Volume { muted, ..volume() }),
                )),
        )
}

/// `admin::admin_actions` on the server as the app shows it: a drop the app
/// hides takes no row from an open sheet.
fn shown_actions(state: State, server: ServerKey, user: UserId) -> Vec<PersonAction> {
    let shown = state.live.server().filter(|s| s.key == server);
    let shown = shown.map(|s| state.live.shown(s));
    shown.map_or_else(Vec::new, |s| admin::admin_actions(state, &s, user))
}

/// The admin's actions as a group of rows, a removal in red. The sheet
/// closes once one is sent; a removal asks first.
fn actions(state: State, server: ServerKey, user: UserId) -> impl IntoElement {
    let l = &PHONE;
    let all = move || shown_actions(state, server, user);
    when(
        move || !all().is_empty(),
        move || {
            view()
                .mt(px(SPACE_10))
                .mx(px(l.group_x))
                .rounded(px(l.group_radius))
                .overflow_hidden()
                .bg(move || colors().surface_card)
                .child(each(
                    all,
                    |a| *a,
                    move |a, i| {
                        let what = move || a.get().label();
                        item(i.get_untracked() == 0)
                            .role(AccessibilityRole::Button)
                            .label(move || what().get())
                            .row_feedback()
                            .disabled(move || !state.live.online())
                            .on_press(move || {
                                let Some(m) = state.member_on(server, user) else {
                                    return;
                                };
                                state.live.person_action(
                                    server,
                                    user,
                                    (&m.name, m.suffix.as_deref()),
                                    a.get_untracked(),
                                    move || state.sheet.set(None),
                                    admin::ask,
                                );
                            })
                            .child(
                                label(move || what().get(), l.row_title)
                                    .flex_1()
                                    .text_color(move || {
                                        if a.get().is_danger() {
                                            colors().danger
                                        } else {
                                            colors().text_primary
                                        }
                                    }),
                            )
                    },
                ))
        },
    )
}
