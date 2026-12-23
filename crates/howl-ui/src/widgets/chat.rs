//! Shared scroll anchoring and transitions for the desktop and phone chats.

use std::time::Duration;

use nsh_core::element::{watch_measure, watch_scroll};
use nsh_core::prelude::*;

use crate::core::{Message, ServerKey};
use crate::jump::Jump;
use crate::live::Live;
use crate::motion;
use crate::scene::{self, ChatRow, FoldRow, Folds, Follow, Head, PresenceRow, RowKey, Scroll};
use crate::theme;

/// Whether the list shows any of a row. The list also keeps rows above and
/// below the ones it shows.
#[derive(Clone, Copy)]
pub struct InView {
    /// The list's top in the window and its height.
    list: Signal<(f32, f32)>,
    /// The row's top and bottom in the window.
    row: Signal<(f32, f32)>,
}

/// As long as `motion::recall`.
const LEAVES: Duration = Duration::from_millis(theme::DURATION_RELEASE as u64);

impl InView {
    /// Yes at once, and no after a recall's motion, in which a row may still
    /// be leaving. The wait also spans a list that gets lower and scrolls
    /// back to its end: no row in view stops and starts again. It tells of a
    /// new answer only, not of each step of a scroll.
    pub fn watch(self) -> ReadSignal<bool> {
        let now = computed(move || {
            let ((top, height), (y, bottom)) = (self.list.get(), self.row.get());
            y < top + height && bottom > top
        });
        let shows = signal(false);
        effect(move || {
            if now.get() {
                shows.set(true);
                return;
            }
            // A yes meanwhile ends this task.
            crate::task::owned(async move {
                timer(LEAVES).await;
                shows.set(false);
            });
        });
        shows.read_only()
    }
}

#[derive(Clone, Copy)]
pub struct Timeline {
    rows: Memo<Vec<ChatRow>>,
    folds: Signal<Folds>,
    list: ElementRef,
    offset: Stored<f32>,
    follow: Stored<Follow>,
    /// Its top in the window and its height.
    viewport: Signal<(f32, f32)>,
    anchor: Stored<Option<(RowKey, bool)>>,
    pinned: Stored<bool>,
    closing: Stored<bool>,
    shift: Signal<f32>,
    owner: Owner,
    /// Counts the motions, so that only the last one's end takes `shift`
    /// back.
    motion: Stored<u32>,
    recalls: Stored<Vec<i64>>,
    pub jump: Jump,
}

impl Timeline {
    pub fn new(live: Live, server: impl Fn() -> Option<ServerKey> + Copy + 'static) -> Self {
        let channels = computed(move || live.room().map(|r| r.channels).unwrap_or_default());
        let folds = signal(Folds::default());
        let rows = computed(move || {
            let key = server();
            live.chats.with(|all| {
                let Some(chat) = key.and_then(|k| all.get(&k)) else {
                    return Vec::new();
                };
                channels.with(|c| folds.with(|f| scene::chat_rows(chat, c, f)))
            })
        });
        let list = element_ref();
        let viewport = signal((0.0, 0.0));
        let follow = stored(Follow::default());
        let anchor = stored(None);
        let pinned = stored(true);
        let shift = signal(0.0);
        let closing = stored(false);
        let motion = stored(0);
        watch_measure(
            move || list.node(),
            move |m, _| {
                let height = m.frame.size.height.0;
                let (_, was) = viewport.get_untracked();
                viewport.set((m.page.y.0, height));
                // follow_end also follows a recall that adds an author line.
                // Apply the wider threshold only when the viewport shrinks.
                if height < was && follow.with(|f| f.at_end()) {
                    list.scroll_to_end(false);
                }
            },
        );
        watch_scroll(
            move || list.node(),
            move |e| {
                let end = (e.content_size.height.0 - e.size.height.0).max(0.0);
                let distance = end - e.offset.y.0;
                // Within NSH's PIN_SLACK the list compensates its own ScrollBy.
                // Further away the platform clamps without a ScrollBy.
                pinned.replace(distance <= 2.0);
                if closing.replace(false) && distance < 0.0 {
                    shift.update(|v| *v += distance);
                }
            },
        );
        let offset = stored(0.0);
        let jump = Jump::new(live, server);
        effect(move || {
            rows.with(|all| {
                let Some((key, channel, me)) = untracked(|| {
                    let key = server()?;
                    let channel = live
                        .chats
                        .with(|chats| chats.get(&key).map(|c| c.channel))?;
                    Some((key, channel, live.room()?.me))
                }) else {
                    return;
                };
                let go = follow.with(|f| f.changed((key, channel), all, me));
                if go == Some(Scroll::Open) {
                    // A recall's motion in the chat before is not this one's.
                    motion.with(|n| *n += 1);
                    shift.set(0.0);
                }
                folds.update(|f| f.keep(all, go));
                if let Some(go) = go {
                    list.scroll_to_end(go == Scroll::Follow);
                }
            });
        });
        effect(move || {
            let Some((seq, near)) = jump.landing() else {
                return;
            };
            let at = rows.with_untracked(|all| {
                all.iter()
                    .position(|r| matches!(r, ChatRow::Message(_, m) if m.seq == Some(seq)))
            });
            if let Some(at) = at {
                list.scroll_to_index(at as u32, percentage(0.5), px(0.0), near);
            }
        });
        Self {
            rows,
            folds,
            list,
            offset,
            viewport,
            anchor,
            pinned,
            shift,
            closing,
            owner: Owner::current(),
            motion,
            recalls: live.recalls,
            jump,
            follow,
        }
    }

    pub fn toggle(self, fold: &FoldRow) {
        self.folds.update(|f| f.toggle(fold));
        // Opening a fold at the end must leave its button under the pointer.
        self.list
            .scroll_to(point(px(0.0), px(self.offset.get())), false);
    }

    pub fn list<M: IntoElement, P: IntoElement, F: IntoElement, D: IntoElement>(
        self,
        // The second argument is the opacity of the avatar and the author line.
        message: impl Fn(ReadSignal<(Head, Message)>, AnimatedValue, InView) -> M + Copy + 'static,
        person: impl Fn(ReadSignal<PresenceRow>) -> P + Copy + 'static,
        fold: impl Fn(ReadSignal<FoldRow>) -> F + Copy + 'static,
        day: impl Fn(String) -> D + Copy + 'static,
        ask: impl Fn() + Copy + 'static,
    ) -> List {
        let rows = self.rows;
        list(
            move || rows.with(Vec::len),
            move |at: Position| {
                let item = computed(move || rows.with(|r| r.get(at.index()).cloned()));
                let row = move || item.get();
                let presence = move || match row() {
                    Some(ChatRow::Presence(p)) => vec![p],
                    _ => Vec::new(),
                };
                let folded = move || match row() {
                    Some(ChatRow::Fold(f)) => vec![f],
                    _ => Vec::new(),
                };
                let date = computed(move || row()?.day().map(str::to_owned));
                let cell = element_ref();
                let bounds = self.track(cell, at, item);
                // The two opacity ranges meet at zero to keep the old
                // timestamp and avatar out of the new text.
                let alpha = animated_value(0.0);
                let (said, resizes) = self.message(at, bounds, item, alpha, message);
                view()
                    .element_ref(&cell)
                    // The platform applies the transform immediately. The
                    // inverse frame moves with the other layout frames.
                    .child(
                        view()
                            .relative()
                            .top(move || px(-self.shift.get()))
                            .translate_y(move || px(self.shift.get()))
                            .child(dynamic(move || date.get().map(day)))
                            .child(
                                view()
                                    .relative()
                                    // At rest it shows what stands out of
                                    // it, as the keys over a message do.
                                    .style_with(move |s| {
                                        if resizes.get() {
                                            s.overflow_hidden()
                                        } else {
                                            s
                                        }
                                    })
                                    .child(said)
                                    .child(each(
                                        presence,
                                        |_| (),
                                        move |row, _| {
                                            view()
                                                .bind_opacity(&alpha.interpolate(
                                                    &[0.0, 0.5, 1.0],
                                                    &[1.0, 0.0, 0.0],
                                                ))
                                                .child(person(row))
                                        },
                                    ))
                                    .child(each(folded, |_| (), move |row, _| fold(row))),
                            ),
                    )
            },
        )
        .keys(move || rows.with(|r| r.iter().map(ChatRow::key).collect::<Vec<_>>()))
        .alignment(ListAlignment::Bottom)
        .element_ref(&self.list)
        .on_viewable_items_change(move |v: &ViewableItems| {
            // A short chat can show its entire first page without scrolling.
            if let Some((0, last)) = v.viewable
                && v.previous.is_none()
                && last + 1 == rows.with_untracked(Vec::len)
            {
                untracked(ask);
            }
        })
        .on_scroll(move |e: &ScrollEvent| {
            let y = e.offset.y.0;
            self.offset.replace(y);
            self.follow
                .with(|f| f.scrolled(y, e.content_size.height.0, e.size.height.0));
            if Follow::near_top(y) {
                untracked(ask);
            }
        })
        .flex_1()
    }

    // The measure watch runs before the batch reaches the platform.
    // A scroll after that point would expose one frame at the wrong offset.
    fn track(
        self,
        cell: ElementRef,
        at: Position,
        item: Memo<Option<ChatRow>>,
    ) -> Signal<(f32, f32)> {
        let bounds = signal((0.0, 0.0));
        watch_measure(
            move || cell.node(),
            move |m, _| {
                let y = m.page.y.0;
                let bottom = y + m.frame.size.height.0;
                let (_, old) = bounds.get_untracked();
                bounds.set((y, bottom));
                if let Some((key, animate)) = self.anchor.get()
                    && item.with_untracked(|r| r.as_ref().map(ChatRow::key)) == Some(key)
                {
                    // The row may gain an author line. Its bottom stays
                    // with the text while its top moves to make room.
                    self.anchor.replace(None);
                    let by = (bottom - old).max(-self.offset.get());
                    let (top, height) = self.viewport.get_untracked();
                    self.list.scroll_to_index(
                        at.index() as u32,
                        percentage(1.0),
                        px(old - top - height),
                        false,
                    );
                    if animate {
                        self.shift.update(|v| *v += by);
                    }
                }
            },
        );
        bounds
    }

    /// `anchor` and `closing` wait for the layout of this batch. One that
    /// moves nothing, a gray line as tall as the message, must not leave
    /// them to a later scroll.
    fn expire(self) {
        self.owner.run(|| {
            crate::task::owned(async move {
                next_frame().await;
                self.anchor.replace(None);
                self.closing.replace(false);
            })
        });
    }

    /// The message was recalled a moment ago, and its row eases.
    fn animates(self, id: i64) -> bool {
        self.recalls.with(|ids| ids.contains(&id)) && !untracked(reduce_motion)
    }

    /// The row over `at` eases into a gray line, or is under the list's
    /// end, where nobody sees the difference.
    fn under_a_recall(self, at: Position, bounds: Signal<(f32, f32)>) -> bool {
        let above = untracked(|| {
            let above = at.index().checked_sub(1)?;
            self.rows.with(|rows| rows.get(above).map(ChatRow::key))
        });
        let (top, _) = self.viewport.get_untracked();
        bounds.get_untracked().0 > top
            && matches!(above, Some(RowKey::Message(id)) if self.animates(id))
    }

    /// The list, away from its end, starts within the row or right at it.
    fn cut_by_the_top(self, bounds: Signal<(f32, f32)>) -> bool {
        let (top, _) = self.viewport.get_untracked();
        let (y, bottom) = bounds.get_untracked();
        !self.pinned.get() && y <= top && bottom > top
    }

    /// The message of a cell, and whether the cell's height moves for a
    /// recall, its own or that of the row over it.
    fn message<M: IntoElement>(
        self,
        at: Position,
        bounds: Signal<(f32, f32)>,
        item: Memo<Option<ChatRow>>,
        alpha: AnimatedValue,
        draw: impl Fn(ReadSignal<(Head, Message)>, AnimatedValue, InView) -> M + 'static,
    ) -> (impl IntoElement, Memo<bool>) {
        let shown = signal(Vec::<(Head, Message)>::new());
        let named = animated_value(1.0);
        let retiring = computed(move || item.with(|r| matches!(r, Some(ChatRow::Presence(_)))));
        let opens = signal(false);
        let resizes =
            computed(move || opens.get() || retiring.get() && shown.with(|v| !v.is_empty()));
        // The task outlives a change of the message meanwhile.
        let owner = Owner::current();
        let open = move || {
            opens.set(true);
            let end = motion::named(named);
            owner.run(|| {
                crate::task::owned(async move {
                    // Else a later one still runs, or `named` was set.
                    if end.await {
                        opens.set(false);
                    }
                })
            });
        };
        let named_at_once = move || {
            named.set(1.0);
            opens.set(false);
        };
        effect(move || {
            let row = item.get();
            if let Some(ChatRow::Message(head, m)) = row {
                alpha.set(1.0);
                let same = |(h, was): &(Head, Message)| (was.id == m.id).then_some(h.author);
                let had = shown.with_untracked(|v| v.first().and_then(same));
                match (had, head.author) {
                    (Some(false), true) if self.under_a_recall(at, bounds) => open(),
                    (Some(false), true) if self.cut_by_the_top(bounds) => {
                        // The list would keep its top, and move the text and
                        // all below it down by the author line.
                        named_at_once();
                        self.anchor.replace(Some((RowKey::Message(m.id), false)));
                        self.expire();
                    }
                    // The line may still be on its way.
                    (Some(true), true) => {}
                    _ => named_at_once(),
                }
                shown.set(vec![(head, m)]);
                return;
            }
            // A recycled cell can have held an unrelated message. Only
            // the same message can leave its last frame here.
            let old = shown.with_untracked(|v| v.first().map(|(_, m)| m.id));
            let (top, height) = self.viewport.get_untracked();
            let (y, bottom) = bounds.get_untracked();
            if let Some(id) = old
                && row.as_ref().map(ChatRow::key) == Some(RowKey::Message(id))
                && y < top + height
                && bottom > top
            {
                let animate = self.animates(id);
                let pinned = self.pinned.get();
                if !pinned && y < top && bottom < top + height {
                    let next = self
                        .rows
                        .with_untracked(|rows| rows.get(at.index() + 1).map(ChatRow::key));
                    self.anchor.replace(next.map(|k| (k, animate)));
                } else if animate && !pinned {
                    self.closing.replace(true);
                }
                self.expire();
                if !animate {
                    alpha.set(0.0);
                    shown.set(Vec::new());
                    return;
                }
                let end = motion::recall(alpha);
                let motion = self.motion.with(|n| {
                    *n += 1;
                    *n
                });
                crate::task::owned(async move {
                    if end.await {
                        if self.motion.get() == motion {
                            self.shift.set(0.0);
                        }
                        shown.set(Vec::new());
                    }
                });
            } else {
                alpha.set(0.0);
                shown.set(Vec::new());
            }
        });

        // UIKit drops deleted views immediately. The fading layer must
        // neither contribute height nor expose its controls.
        let layers = each(
            shown,
            |_| (),
            move |row, _| {
                view()
                    .style_with(move |s| {
                        if retiring.get() {
                            s.absolute().top(px(0.0)).left(px(0.0)).right(px(0.0))
                        } else {
                            s
                        }
                    })
                    .pointer_events(move || {
                        if retiring.get() {
                            PointerEvents::None
                        } else {
                            PointerEvents::Auto
                        }
                    })
                    .accessibility_elements_hidden(move || retiring.get())
                    .bind_opacity(&alpha.interpolate(&[0.0, 0.5, 1.0], &[0.0, 0.0, 1.0]))
                    .child(draw(
                        row,
                        named,
                        InView {
                            list: self.viewport,
                            row: bounds,
                        },
                    ))
            },
        );
        (layers, resizes)
    }
}
