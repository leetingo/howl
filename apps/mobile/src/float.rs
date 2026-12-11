//! The floating window on the root page while this user is in a call's
//! room, whichever server it shows, so it goes and comes with the page:
//! the watched share's picture; else the sharer's face with LIVE, which
//! starts no stream the user did not open; else the face of who speaks on
//! a tint of its color. A tap opens the call's room page. A drag moves
//! it; on release it springs on to the corner it was flung at, which the
//! phone keeps.

use howl_ui::core::{Member, Server};
use howl_ui::scene::{self, Mark, full_name};
use howl_ui::theme::{PHONE, colors, weight};
use howl_ui::{share, strings};
use nsh_core::prelude::*;

use crate::corner::Corner;
use crate::gesture;
use crate::look::{avatar, label, live_tag, styled};
use crate::state::State;

/// What the window shows.
#[derive(Clone, Debug, PartialEq)]
enum Shows {
    /// The share this user watches.
    Picture(Member),
    /// Someone in the channel shares, unwatched.
    Sharer(Member),
    Speaker(Member),
}

impl Shows {
    fn member(&self) -> &Member {
        match self {
            Shows::Picture(m) | Shows::Sharer(m) | Shows::Speaker(m) => m,
        }
    }

    fn picture(&self) -> bool {
        matches!(self, Shows::Picture(_))
    }

    /// Its size: a 16:9 picture, else a square.
    fn size(&self) -> (f32, f32) {
        let l = &PHONE;
        if self.picture() {
            (l.float_live_width, l.float_live_height)
        } else {
            (l.float_square, l.float_square)
        }
    }
}

/// Only once the call has its room, which it shows.
fn shown(state: State) -> bool {
    let call = state.live.call();
    call.is_some_and(|s| s.room.as_ref().and_then(scene::me).is_some())
        && keyboard_height().0 == 0.0
}

/// Who the window shows on the call's server: the watched sharer, then a
/// sharer, then who speaks now, then who spoke last, then this user.
fn shows(state: State, call: &Server, last: Option<Member>) -> Option<Shows> {
    let room = call.room.as_ref()?;
    let me = scene::me(room)?;
    let here = scene::stage(room);
    // The call's own watch, whichever server the root shows.
    let watched = share::watch(room).map(|w| w.shows);
    if let Some(m) = here.iter().find(|m| Some(m.id) == watched) {
        return Some(Shows::Picture(m.clone()));
    }
    if let Some(m) = here.iter().find(|m| m.sharing.is_some()) {
        return Some(Shows::Sharer(m.clone()));
    }
    let speaking = here
        .iter()
        .find(|m| m.id != me.id && state.live.mark(call, m) == Mark::Speaking)
        .or_else(|| {
            last.as_ref()
                .and_then(|l| here.iter().find(|m| m.id == l.id))
        })
        .unwrap_or(me);
    Some(Shows::Speaker(speaking.clone()))
}

pub fn float(state: State) -> impl IntoElement {
    when(move || shown(state), move || window_of(state))
}

fn window_of(state: State) -> impl IntoElement {
    let l = &PHONE;
    let last = signal(None::<Member>);
    let what = computed(move || {
        let call = state.live.call()?;
        shows(state, &call, last.get_untracked())
    });
    effect(move || {
        if let Some(Shows::Speaker(m)) = what.get() {
            last.set(Some(m));
        }
    });
    let corner = state.corner;
    let size = move || what.with(|w| w.as_ref().map_or((0.0, 0.0), Shows::size));
    let top = move || {
        safe_area().top.0 + l.card_top + styled(l.card_header, l.material_card_header) + l.float_gap
    };
    let bottom = move || crate::dock::bottom() + crate::dock::height() + l.float_gap;
    // Where a corner puts the window's top left, for its size now. On a
    // screen too narrow or too short for it, it keeps the left and the top
    // edge, so its tap and its drag stay on the screen.
    let origin = move |c: Corner| {
        let (w, h) = size();
        let screen = window();
        let x = if c.left() {
            l.page
        } else {
            (screen.width.0 - l.page - w).max(l.page)
        };
        let y = if c.top() {
            top()
        } else {
            (screen.height.0 - bottom() - h).max(top())
        };
        (x, y)
    };
    // Where the window's top left may go: the room between the root's bar,
    // the dock and the screen's sides. Past it, a drag meets resistance.
    let room = move || {
        let (w, h) = size();
        let screen = window();
        let right = (screen.width.0 - l.page - w).max(l.page);
        let below = (screen.height.0 - bottom() - h).max(top());
        (l.page, right, top(), below)
    };
    // The drag moves `x` and `y` natively, from the corner's place; the
    // window shows them banded within the room, whose limits, from the
    // corner, follow the layout.
    let x = animated_value(0.0);
    let y = animated_value(0.0);
    let (lo_x, span_x) = (animated_value(0.0), animated_value(1.0));
    let (lo_y, span_y) = (animated_value(0.0), animated_value(1.0));
    let limit = move |c: Corner| {
        let (from_x, from_y) = origin(c);
        let (left, right, high, low) = room();
        let (lo, span) = gesture::limits(left - from_x, right - from_x);
        lo_x.set(lo);
        span_x.set(span);
        let (lo, span) = gesture::limits(high - from_y, low - from_y);
        lo_y.set(lo);
        span_y.set(span);
    };
    effect(move || limit(corner.get()));
    let shown_x = gesture::band(&x, &lo_x, &span_x);
    let shown_y = gesture::band(&y, &lo_y, &span_y);
    // On release it goes to the corner it was flung at, at the finger's
    // speed. A grab on its way catches it where it is.
    let snap = move |e: &PanEvent| {
        let from = corner.get_untracked();
        let (from_x, from_y) = origin(from);
        let (left, right, high, low) = untracked(room);
        let (dx, dy) = (e.value_x.unwrap_or(0.0), e.value_y.unwrap_or(0.0));
        let (w, h) = untracked(size);
        let at_x = gesture::banded(from_x + dx, left, right);
        let at_y = gesture::banded(from_y + dy, high, low);
        let screen = window();
        let to = Corner::flung(
            at_x + w / 2.0,
            at_y + h / 2.0,
            e.velocity_x,
            e.velocity_y,
            screen.width.0,
            screen.height.0,
        );
        let (to_x, to_y) = origin(to);
        corner.set(to);
        // From the new corner, the drag's values show the window where it
        // is: the band is the same room, measured from elsewhere.
        limit(to);
        x.set(from_x + dx - to_x);
        y.set(from_y + dy - to_y);
        gesture::release(&x, 0.0, e.velocity_x);
        gesture::release(&y, 0.0, e.velocity_y);
    };
    let name = move || {
        what.with(|w| {
            w.as_ref()
                .map(|w| full_name(&w.member().name, w.member().suffix.as_deref(), false))
                .unwrap_or_default()
        })
    };
    let face = move || {
        let call = state.live.call();
        let m = what.with(|w| w.as_ref().map(|w| w.member().clone()));
        match (call, m) {
            (Some(s), Some(m)) => state.face_on(&s, &m),
            _ => Default::default(),
        }
    };
    let place = move || {
        let call = state.live.call()?;
        let channel = call.room.as_ref().and_then(scene::my_channel)?.to_owned();
        Some(strings::bar_place(&channel, &call.label))
    };
    let picture = move || what.with(|w| w.as_ref().is_some_and(Shows::picture));
    let sharer = move || what.with(|w| matches!(w, Some(Shows::Sharer(_))));
    // The window keeps the last speaker, or this user, while no one
    // speaks, so it says "speaking" only of one the core says speaks now.
    let speaks = move || {
        let call = state.live.call();
        what.with(|w| match (w, call) {
            (Some(Shows::Speaker(m)), Some(call)) => state.live.mark(&call, m) == Mark::Speaking,
            _ => false,
        })
    };
    view()
        .absolute()
        .left(move || px(origin(corner.get()).0))
        .top(move || px(origin(corner.get()).1))
        .w(move || px(size().0))
        .h(move || px(size().1))
        .rounded(move || {
            px(if picture() {
                l.float_live_radius
            } else {
                l.float_square_radius
            })
        })
        .overflow_hidden()
        .bg(move || {
            if picture() {
                colors().surface_media
            } else {
                colors().avatar_ground(face().color)
            }
        })
        .style_with(move |s| {
            s.shadow(howl_ui::theme::box_shadow(
                howl_ui::theme::shadows().shadow_glass,
            ))
        })
        .items_center()
        .justify_center()
        .pan_activation(PanActivation::default())
        .pan_values(Some(&x), Some(&y))
        .bind_translate_x(&shown_x)
        .bind_translate_y(&shown_y)
        .on_pan_end(snap)
        .role(AccessibilityRole::Button)
        .label(move || {
            let who = name();
            let what = if picture() || sharer() {
                strings::live_of(&who)
            } else if speaks() {
                strings::speaking(&who)
            } else {
                who
            };
            strings::spoken(&[&what, &strings::open_room(&place().unwrap_or_default())])
        })
        .test_id("float")
        .on_press(move || state.open_call())
        .child(
            when(picture, move || {
                crate::watch::screen(
                    howl_ui::media::Shows::Watch,
                    face,
                    || colors().surface_media,
                    None,
                )
            })
            .otherwise(move || avatar(face, l.float_avatar, || false)),
        )
        .child(when(
            move || picture() || sharer(),
            move || {
                view()
                    .absolute()
                    .left(px(l.tile_inset))
                    .bottom(px(l.tile_inset))
                    .h(px(l.chip))
                    .pl(px(l.message_line_gap))
                    .pr(px(l.tile_inset))
                    .rounded_full()
                    .flex_row()
                    .items_center()
                    .gap(px(l.tag_gap))
                    .bg(move || colors().fill_on_picture)
                    .accessibility_elements_hidden(true)
                    .child(live_tag(strings::LIVE))
                    .child(
                        label(name, l.emphasis)
                            .font_weight(weight(l.semibold))
                            .text_color(move || colors().text_on_accent)
                            .truncate(),
                    )
            },
        ))
}
