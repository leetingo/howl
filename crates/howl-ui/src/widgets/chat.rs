//! A chat keeps the same list cell across a recall. NSH can then anchor
//! both changes of height, including the next message's new author line.

use nsh_core::element::watch_measure;
use nsh_core::prelude::*;

use crate::core::{Message, ServerKey};
use crate::jump::Jump;
use crate::live::Live;
use crate::motion;
use crate::scene::{self, ChatRow, FoldRow, Folds, Follow, Head, PresenceRow, RowKey, Scroll};

#[derive(Clone, Copy)]
pub struct Timeline {
    rows: Memo<Vec<ChatRow>>,
    folds: Signal<Folds>,
    list: ElementRef,
    offset: Stored<f32>,
    follow: Stored<Follow>,
    visible: Stored<ViewableItems>,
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
        let viewport = stored((0.0, 0.0));
        let visible = stored(ViewableItems::default());
        let follow = stored(Follow::default());
        watch_measure(
            move || list.node(),
            move |m, _| {
                let height = m.frame.size.height.0;
                let (_, was) = viewport.replace((m.page.y.0, height));
                // follow_end also follows a recall that adds an author line.
                // Apply the wider threshold only when the viewport shrinks.
                if height < was && follow.with(|f| f.at_end()) {
                    list.scroll_to_end(false);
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
            visible,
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
        message: impl Fn(ReadSignal<(Head, Message)>) -> M + Copy + 'static,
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
                view().child(dynamic(move || date.get().map(day))).child(
                    view()
                        .relative()
                        .overflow_hidden()
                        .child(self.message(at, item, message))
                        .child(each(presence, |_| (), move |row, _| person(row)))
                        .child(each(folded, |_| (), move |row, _| fold(row))),
                )
            },
        )
        .keys(move || rows.with(|r| r.iter().map(ChatRow::key).collect::<Vec<_>>()))
        .alignment(ListAlignment::Bottom)
        .element_ref(&self.list)
        .on_viewable_items_change(move |v: &ViewableItems| {
            self.visible.replace(*v);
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

    fn message<M: IntoElement>(
        self,
        at: Position,
        item: Memo<Option<ChatRow>>,
        draw: impl Fn(ReadSignal<(Head, Message)>) -> M + 'static,
    ) -> impl IntoElement {
        let shown = signal(Vec::<(Head, Message)>::new());
        let alpha = animated_value(1.0);
        let retiring = computed(move || item.with(|r| matches!(r, Some(ChatRow::Presence(_)))));
        effect(move || {
            let row = item.get();
            if let Some(ChatRow::Message(head, m)) = row {
                alpha.set(1.0);
                shown.set(vec![(head, m)]);
                return;
            }
            // A recycled cell can have held an unrelated message. Only
            // the same message can leave its last frame here.
            let old = shown.with_untracked(|v| v.first().map(|(_, m)| m.id));
            if let Some(id) = old
                && row.as_ref().map(ChatRow::key) == Some(RowKey::Message(id))
                && self.visible.get().indices().contains(&at.index())
                && self.recalls.with(|ids| ids.contains(&id))
                && !untracked(reduce_motion)
            {
                let end = motion::recall(alpha);
                crate::task::owned(async move {
                    if end.await {
                        shown.set(Vec::new());
                    }
                });
            } else {
                shown.set(Vec::new());
            }
        });

        // UIKit drops deleted views immediately. The fading layer must
        // neither contribute height nor expose its controls.
        each(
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
                    .bind_opacity(&alpha)
                    .child(draw(row))
            },
        )
    }
}
