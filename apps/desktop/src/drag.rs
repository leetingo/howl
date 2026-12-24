//! A person dragged from their row in the column or their card on the
//! stage onto a channel in the column. howl-ui's `MoveDrag` decides; this
//! feeds it the pointer and the channel shown under it. Where the
//! channels are is measured as the drag starts, when the room changes or
//! the list scrolls, and again before a drop, so a drop lands only on the
//! channel under the pointer then. A drop sends the move, and the column
//! then follows the server. Esc, a second finger, or the dragged person
//! leaving their channel cancels it. The menu stays the keyboard's and
//! screen readers' way.

use howl_ui::core::{ChannelId, Member, Server, UserId};
use howl_ui::drag::MoveDrag;
use howl_ui::live::{Live, core};
use howl_ui::scene::Landing;
use howl_ui::task::outlive;
use howl_ui::theme::{self, box_shadow, colors, shadows};
use nsh_core::keymap::{OverFocused, When};
use nsh_core::prelude::*;

use crate::look;
use crate::parts::{avatar, blank, face_of, name_line};

/// A view the drag measures.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// A channel's block: its row and the people under it.
    Channel(ChannelId),
    /// The scroll view of the channels: a block counts only inside it.
    List,
    /// A view over the list, such as the dock: no block counts under it.
    Cover,
}

/// Where the parts were when last measured, in the root view's
/// coordinates, as the pointer's.
#[derive(Default)]
struct Seen {
    list: Option<Bounds<Points>>,
    covers: Vec<Bounds<Points>>,
    channels: Vec<(ChannelId, Bounds<Points>)>,
}

impl Seen {
    /// The channel whose block shows at `at`.
    fn under(&self, at: Point<Points>) -> Option<ChannelId> {
        let shown = self.list.is_some_and(|l| l.contains(&at))
            && !self.covers.iter().any(|c| c.contains(&at));
        if !shown {
            return None;
        }
        (self.channels.iter())
            .find(|(_, b)| b.contains(&at))
            .map(|(c, _)| *c)
    }
}

#[derive(Clone, Copy)]
pub struct Mover {
    live: Live,
    drag: Signal<MoveDrag>,
    /// The parts, under a serial number so a part mounted again drops
    /// only its own entry.
    parts: Stored<Vec<(u64, Part, ElementRef)>>,
    serial: Stored<u64>,
    seen: Stored<Seen>,
    /// The measuring last asked for: an older one's answers are stale.
    measuring: Stored<u64>,
    /// Where the pointer lifted: the drop waits for the measures asked
    /// for then.
    held: Stored<Option<Point<Points>>>,
}

impl Mover {
    pub fn new(live: Live) -> Self {
        Mover {
            live,
            drag: signal(MoveDrag::Idle),
            parts: stored(Vec::new()),
            serial: stored(0),
            seen: stored(Seen::default()),
            measuring: stored(0),
            held: stored(None),
        }
    }

    /// Who is being dragged.
    pub fn dragged(self) -> Option<UserId> {
        self.drag.with(|d| d.dragged())
    }

    /// The channel a drop now would land on.
    pub fn target(self) -> Option<ChannelId> {
        self.drag.with(|d| d.target())
    }

    /// Makes `view` the drag's `part` while the calling view lives.
    pub fn part(self, part: Part, view: ElementRef) {
        let n = self.serial.with(|s| {
            *s += 1;
            *s
        });
        self.parts.with(|all| all.push((n, part, view)));
        cleanup(move || {
            self.parts.try_with(|all| all.retain(|(k, ..)| *k != n));
        });
    }

    /// The parts moved, as when the list scrolled: measured again while
    /// a drag runs.
    pub fn shifted(self) {
        if self.dragged().is_some() {
            self.measure();
        }
    }

    /// Whether the pointer, pressed on `who` and moved as `r` says, now
    /// drags them. One finger only: a drag never starts while another is
    /// down.
    fn ask(self, who: UserId, r: &ClaimRequest) {
        let Some(server) = untracked(|| self.live.server()) else {
            return;
        };
        let g = r.event.gesture;
        if g.active_touches != 1 {
            return;
        }
        let next = MoveDrag::press(who, g.origin).moved(g.position, None, &server);
        if next.dragged().is_some() {
            self.drag.set(next);
            r.claim();
        }
    }

    /// The drag took the pointer from `source`: its press ends without
    /// its release, so the drop never also opens what a click opens.
    fn start(self, source: ElementRef) {
        source.cancel_press();
        self.held.replace(None);
        self.measure();
    }

    /// Measures the parts, in one task whose answers come with the next
    /// commit; then the pointer is looked at again, or the held drop
    /// lands.
    fn measure(self) {
        let n = self.measuring.with(|m| {
            *m += 1;
            *m
        });
        let parts = self.parts.get();
        outlive(async move {
            let pending: Vec<_> = (parts.iter())
                .map(|(_, part, view)| (*part, view.measure()))
                .collect();
            let mut seen = Seen::default();
            for (part, m) in pending {
                let Some(m) = m.await else { continue };
                let b = Bounds {
                    origin: m.page,
                    size: m.frame.size,
                };
                match part {
                    Part::Channel(c) => seen.channels.push((c, b)),
                    Part::List => seen.list = Some(b),
                    Part::Cover => seen.covers.push(b),
                }
            }
            if self.measuring.get() != n {
                return;
            }
            self.seen.replace(seen);
            if let Some(at) = self.held.replace(None) {
                self.land(at);
            } else if let Some(at) = self.drag.get_untracked().pointer() {
                self.move_to(at);
            }
        });
    }

    fn move_to(self, at: Point<Points>) {
        let drag = self.drag.get_untracked();
        if drag == MoveDrag::Idle {
            return;
        }
        let Some(server) = untracked(|| self.live.server()) else {
            return self.cancel();
        };
        let under = self.seen.with(|s| s.under(at));
        let next = drag.moved(at, under, &server);
        if next != drag {
            self.drag.set(next);
        }
    }

    /// The pointer lifted at `at`: the drop waits for the parts measured
    /// now, which may have moved since the last measures.
    fn drop_at(self, at: Point<Points>) {
        if self.dragged().is_some() {
            self.held.replace(Some(at));
            self.measure();
        }
    }

    fn land(self, at: Point<Points>) {
        self.move_to(at);
        let landing = self.drag.get_untracked().release();
        self.cancel();
        let Some(server) = untracked(|| self.live.server()) else {
            return;
        };
        match landing {
            Some(Landing::Join(channel)) => {
                let linked = untracked(|| self.live.linked(server));
                linked.and_then(|s| core(|c| c.join(&s, channel)));
            }
            Some(Landing::Move(user, channel)) => {
                core(|c| c.move_user(server.key, user, channel));
            }
            None => {}
        }
    }

    /// `server` changed while a drag may run: it ends if the person may
    /// no longer be dragged from where they were, else the parts, which
    /// the change may have moved, are measured again.
    fn follow(self, server: Option<&Server>) {
        let drag = self.drag.get_untracked();
        if drag.dragged().is_none() {
            return;
        }
        match server.map(|s| drag.checked(s)) {
            Some(MoveDrag::Dragging { .. }) => self.measure(),
            _ => self.cancel(),
        }
    }

    fn cancel(self) {
        self.held.replace(None);
        if self.drag.get_untracked() != MoveDrag::Idle {
            self.drag.set(MoveDrag::Idle);
        }
    }
}

/// Makes `v`, the row or card of `who` that `source` is on, drag them; it
/// dims while they are dragged.
pub fn draggable<V: Interactive + Styled>(
    v: V,
    mover: Mover,
    source: ElementRef,
    who: impl Fn() -> UserId + Copy + 'static,
) -> V {
    v.claim_touches(TouchClaim::on_move().ask(move |r: &ClaimRequest| mover.ask(untracked(who), r)))
        .keep_touches(true)
        .on_responder_grant(move |_: &ResponderEvent| mover.start(source))
        // Another finger went down; the drag keeps the touches until all
        // lift, so no other drag starts meanwhile.
        .on_responder_start(move |e: &ResponderEvent| {
            if e.gesture.active_touches > 1 {
                mover.cancel();
            }
        })
        .on_responder_move(move |e: &ResponderEvent| mover.move_to(e.page))
        .on_responder_release(move |e: &ResponderEvent| mover.drop_at(e.page))
        .on_responder_reject(move |_: &ResponderEvent| mover.cancel())
        .on_responder_terminate(move |_: &ResponderEvent| mover.cancel())
        .opacity(move || theme::dimmed(mover.dragged() == Some(who())))
}

/// While a drag runs: the dragged person's avatar and name on a chip
/// beside the pointer, and Esc, which cancels it.
pub fn chip(mover: Mover) -> impl IntoElement {
    let dragging = computed(move || mover.dragged().is_some());
    effect(move || {
        let server = mover.live.server();
        untracked(|| mover.follow(server.as_ref()));
    });
    effect(move || {
        if !dragging.get() {
            return;
        }
        let keys = KeyOptions {
            when: When::Always,
            over_focused: OverFocused::Always,
            ..KeyOptions::default()
        };
        on_key_with("escape", keys, move |_| mover.cancel());
    });
    let x = animated_value(0.0);
    let y = animated_value(0.0);
    effect(move || {
        if let Some(at) = mover.drag.with(|d| d.pointer()) {
            x.set(at.x.0);
            y.set(at.y.0);
        }
    });
    let person = move || -> Option<Member> {
        let who = mover.dragged()?;
        mover.live.room()?.members.into_iter().find(|m| m.id == who)
    };
    when(
        move || dragging.get(),
        move || {
            overlay()
                .pointer_events(PointerEvents::None)
                .focusable(false)
                .left(Points::ZERO)
                .top(Points::ZERO)
                .bind_translate_x(&x)
                .bind_translate_y(&y)
                .child(
                    view()
                        .ml(px(theme::SPACE_4))
                        .mt(px(theme::SPACE_4))
                        .h(px(theme::ROW_MEMBER))
                        .px(px(theme::SPACE_4))
                        .flex_row()
                        .items_center()
                        .gap(px(theme::SPACE_4))
                        .rounded(px(look::radius_row()))
                        .bg(move || colors().surface_popover)
                        .border(px(theme::SPACE_HAIRLINE))
                        .border_color(move || colors().line_border)
                        .style_with(move |s| s.shadow(box_shadow(shadows().shadow_e2)))
                        .accessibility_elements_hidden(true)
                        .test_id("drag-chip")
                        .child(avatar(
                            move || person().map_or_else(blank, |m| face_of(&m)),
                            theme::AVATAR_MEMBER,
                            || false,
                        ))
                        .child(name_line(
                            move || person().map(|m| m.name).unwrap_or_default(),
                            move || person().and_then(|m| m.suffix),
                            false,
                            theme::FONT_BODY,
                            move || colors().text_primary,
                            || FontWeight(theme::FONT_BODY.weight),
                        )),
                )
        },
    )
}
