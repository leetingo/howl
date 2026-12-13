//! Shares on the stage. The watched share is a large tile: its picture,
//! and over its place the line that says why there is none yet or any
//! more. Beside it the preview of this user's own share, once their card
//! put it there. Each other share in this user's channel is a small tile
//! with 观看. While the watched share plays in a window of its own, its
//! tile brings it back; that window shows the picture whole with its keys
//! floating over it. The watch's one screen view moves between the two; the
//! watch and its lane stay as they are. 统计信息 lays a plate over each
//! big picture.

use howl_ui::core::Member;
use howl_ui::feeds::Feed;
use howl_ui::language::Word;
use howl_ui::live::{Shell, core};
use howl_ui::media::Shows;
use howl_ui::motion::{self, Feedback};
use howl_ui::share::{self, Watch};
use howl_ui::stats::{self, Overlay};
use howl_ui::theme::{self, box_shadow, colors, shadows};
use howl_ui::{scene, strings};
use nsh_core::Checked;
use nsh_core::desktop::{WindowAttributes, WindowLevel};
use nsh_core::element::desktop::{MenuItem, OpenChange, popup_menu, window};
use nsh_core::overlay::OverlayAnchor;
use nsh_core::prelude::*;

use crate::look;
use crate::parts::{Typeset, fluent, icon, live_tag, screen, seen, tip};
use crate::state::State;
use crate::volume;

/// The live tiles at the stage's top: the watched share large, with its
/// keys over the picture, then each share in this user's channel that
/// this user does not watch, small, with 观看. The large one gets
/// smaller while the chat is open, and gives way as the window gets
/// short.
pub fn tiles(state: State, live: Memo<Vec<Member>>) -> impl IntoElement {
    let watching = move || state.live.watch().is_some();
    let preview = move || preview_big(state);
    let height = move || {
        if Shell::chat_shown(state).is_some() {
            theme::LIVE_TILE_CHAT
        } else {
            theme::LIVE_TILE
        }
    };
    let big = move || watching() || preview();
    let notes = move || live.with(|m| !m.is_empty());
    when(
        move || big() || notes(),
        move || {
            view()
                .flex_shrink(1.0)
                .min_h(px(0.0))
                .gap(px(theme::SPACE_4))
                .child(when(big, move || {
                    view()
                        .h(move || px(height()))
                        .flex_shrink(1.0)
                        .min_h(px(theme::LIVE_TILE_MIN))
                        .flex_row()
                        .gap(px(theme::SPACE_4))
                        .child(when(watching, move || watched(state)))
                        .child(when(preview, move || preview_tile(state)))
                }))
                .child(when(notes, move || {
                    view()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(theme::SPACE_4))
                        .child(each(
                            move || live.get(),
                            |m| m.id,
                            move |m, _| small_tile(state, m),
                        ))
                }))
        },
    )
}

/// The watched share: the picture with LIVE and the title at its bottom
/// left and its keys at its top right; while it plays in a window of its
/// own, the title, 已在新窗口中打开 and 收回.
fn watched(state: State) -> impl IntoElement {
    let watch = move || state.live.watch();
    let tile = view()
        .relative()
        .flex_1()
        .min_w(px(0.0))
        .overflow_hidden()
        .rounded(px(look::radius_tile()))
        .bg(move || colors().surface_media)
        .text_color(move || colors().media_text);
    motion::enter(tile.origin_top(), -theme::SPACE_4, 0.95).child(
        when(
            move || state.popped.get(),
            move || popped(state).into_element(),
        )
        .otherwise(move || {
            view()
                .absolute()
                .top(px(0.0))
                .bottom(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .child(picture(state, watch).flex_1())
                .child(
                    view()
                        .absolute()
                        .left(px(theme::SPACE_6))
                        .bottom(px(theme::SPACE_6))
                        .max_w(px(theme::LIVE_TILE))
                        .child(chip(title(state, theme::FONT_BODY_STRONG))),
                )
                .child(
                    view()
                        .absolute()
                        .top(px(theme::SPACE_6))
                        .right(px(theme::SPACE_6))
                        .flex_row()
                        .gap(px(theme::SPACE_3))
                        .child(share_volume(state, |name, press| {
                            stage_key(name, strings::SHARE_VOLUME, "share-volume", press)
                        }))
                        .child(stage_key(
                            || "ellipsis",
                            strings::MORE,
                            "more",
                            move || picture_menu(state, true),
                        ))
                        .child(stage_key(
                            || "pop-out",
                            strings::POP_OUT,
                            "pop-out",
                            move || state.popped.set(true),
                        ))
                        .child(stage_key(
                            || "x",
                            strings::STOP_WATCHING,
                            "stop-watching",
                            move || state.stop_watching(),
                        )),
                )
                .into_element()
        }),
    )
}

/// A dark capsule over the picture, which keeps what it holds legible on
/// any picture.
fn chip(content: impl IntoElement) -> View {
    view()
        .h(px(theme::SMALL_KEY + theme::SPACE_2))
        .px(px(theme::SPACE_4))
        .flex_row()
        .items_center()
        .rounded_full()
        .bg(move || colors().fill_on_picture)
        .child(content)
}

/// Keep space for people when several shares await a viewer.
fn small_tile(state: State, m: ReadSignal<Member>) -> impl IntoElement {
    let name = move || {
        let m = m.get();
        scene::full_name(&m.name, m.suffix.as_deref(), false)
    };
    let watchable = move || state.live.can_watch(&m.get());
    view()
        .w(px(theme::LIVE_TILE_SMALL))
        .flex_grow(1.0)
        .h(px(theme::LIVE_TILE_SMALL_HEIGHT))
        .px(px(theme::SPACE_6))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_4))
        .rounded(px(look::radius_tile()))
        .bg(move || colors().surface_stage)
        .accessible(true)
        .role(AccessibilityRole::Group)
        .label(move || m.with(|m| share::shares(&name(), m)))
        .test_id("live-note")
        .map(|v| motion::enter(v, -theme::SPACE_4, 0.97))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_3))
                .child(live_tag())
                .child(
                    text(name)
                        .font(theme::FONT_BODY_STRONG)
                        .text_color(move || colors().text_primary)
                        .one_line()
                        .accessibility_elements_hidden(true),
                ),
        )
        .child(when(watchable, move || {
            let key = view()
                .h(px(theme::CONTROL_SIZE))
                .px(px(theme::SPACE_8))
                .justify_center()
                .bg(move || colors().action)
                .key_feedback()
                .role(AccessibilityRole::Button)
                .label(move || share::badge_label(true, &m.get()))
                .test_id("watch")
                .on_press(move || state.watch_share(&m.get_untracked()))
                .child(
                    text(strings::WATCH)
                        .font(theme::FONT_BODY_STRONG)
                        .text_color(move || colors().action_on)
                        .accessibility_elements_hidden(true),
                );
            if fluent() {
                key.rounded(px(theme::RADIUS_FLUENT_ROW))
            } else {
                key.rounded_full()
            }
        }))
}

/// The watch's picture, and over it the line that says why there is
/// none and, while on, 统计信息.
fn picture(state: State, watch: impl Fn() -> Option<Watch> + Copy + 'static) -> View {
    let line = move || watch().and_then(|w| w.state.line());
    let overlay = move || {
        let server = (state.live.servers).with(|all| share::watch_away(all, None).map(|(k, _)| k));
        server.map(|k| state.live.watch_overlay(k))
    };
    view()
        .relative()
        .overflow_hidden()
        .child(
            view()
                .size_full()
                .accessible(true)
                .role(AccessibilityRole::Image)
                .label(move || watch().map(|w| w.label()).unwrap_or_default())
                .test_id("share-view")
                .child(screen(state.live, Shows::Watch)),
        )
        .child(dynamic(move || {
            line().map(|line| {
                view()
                    .absolute()
                    .top(px(0.0))
                    .bottom(px(0.0))
                    .left(px(0.0))
                    .right(px(0.0))
                    .items_center()
                    .justify_center()
                    .accessibility_elements_hidden(true)
                    .child(
                        text(line)
                            .font(theme::FONT_BODY)
                            .text_color(move || colors().media_text),
                    )
            })
        }))
        .child(motion::readout(
            move || state.stats.get() && overlay().is_some(),
            move || {
                plate(state, move || {
                    overlay().unwrap_or_else(|| stats::watched(None, &Default::default()))
                })
            },
        ))
}

/// Whether this user shares in the room in view: their card there
/// shows the preview, or the stage does, big.
pub fn previews(state: State) -> bool {
    state.live.room().is_some_and(|r| r.share.is_some())
}

pub fn preview_big(state: State) -> bool {
    state.preview_big.get() && previews(state)
}

/// The preview big on the stage, beside any watched share: 预览 at its
/// bottom left, its menu and 关闭, which puts it back in the card, at its
/// top right.
fn preview_tile(state: State) -> impl IntoElement {
    view()
        .relative()
        .flex_1()
        .min_w(px(0.0))
        .overflow_hidden()
        .rounded(px(look::radius_tile()))
        .bg(move || colors().surface_media)
        .text_color(move || colors().media_text)
        .test_id("preview-big")
        .map(|v| motion::enter(v.origin_bottom(), theme::SPACE_4, 0.95))
        .child(
            view()
                .size_full()
                .accessible(true)
                .role(AccessibilityRole::Image)
                .label(strings::PREVIEW)
                .child(screen(state.live, Shows::Preview)),
        )
        .child(motion::readout(
            move || state.stats.get(),
            move || plate(state, move || state.live.send_overlay()),
        ))
        .child(
            view()
                .absolute()
                .left(px(theme::SPACE_6))
                .bottom(px(theme::SPACE_6))
                .child(chip(
                    text(strings::PREVIEW)
                        .font(theme::FONT_BODY_STRONG)
                        .text_color(move || colors().media_text)
                        .accessibility_elements_hidden(true),
                )),
        )
        .child(
            view()
                .absolute()
                .top(px(theme::SPACE_6))
                .right(px(theme::SPACE_6))
                .flex_row()
                .gap(px(theme::SPACE_3))
                .child(stage_key(
                    || "ellipsis",
                    strings::MORE,
                    "preview-more",
                    move || picture_menu(state, false),
                ))
                .child(stage_key(
                    || "x",
                    strings::CLOSE,
                    "preview-close",
                    move || state.preview_big.set(false),
                )),
        )
}

/// The menu of a big picture: 观看画质 over a watched share of more than
/// one layer, and 统计信息.
fn picture_menu(state: State, watch: bool) {
    let mut items = Vec::new();
    let watched = untracked(|| state.live.servers.with(|all| share::watch_away(all, None)));
    if let Some((server, w)) = watched.filter(|_| watch) {
        let layers = share::layer_menu(&w.layers);
        if !layers.is_empty() {
            let choices = layers.into_iter().map(|c| {
                MenuItem::new(c.label)
                    .checked(c.checked)
                    .on_select(move || {
                        core(|k| k.watch_layer(server, c.layer));
                    })
            });
            items.push(MenuItem::submenu(strings::WATCH_QUALITY.get(), choices));
        }
    }
    items.push(
        MenuItem::new(strings::STATS.get())
            .checked(state.stats.get_untracked())
            .shortcut(STATS_KEY)
            .on_select(move || state.stats.update(|on| *on = !*on)),
    );
    drop(popup_menu(items));
}

/// 统计信息's shortcut, wherever a big picture shows.
const STATS_KEY: &str = "mod+shift+i";

/// The big preview goes back to the card once this user no longer shares
/// in the room in view, and 统计信息's key works in the window it is
/// made in.
pub fn media(state: State) {
    effect(move || {
        if !previews(state) {
            state.preview_big.set(false);
        }
    });
    stats_key(state);
}

/// 统计信息's key, in the window that calls it: the main window and the
/// share's own.
fn stats_key(state: State) {
    let keys = KeyOptions {
        when: nsh_core::keymap::When::Always,
        ..KeyOptions::default()
    };
    on_key_with(STATS_KEY, keys, move |_| {
        state.stats.update(|on| *on = !*on)
    });
}

/// 统计信息 at a picture's top left: a dark plate with light text in
/// every theme, a line per number, then the minute's charts. The stats
/// come while a plate shows and is seen.
fn plate(state: State, overlay: impl Fn() -> Overlay + Copy + 'static) -> View {
    let visible = seen();
    state
        .live
        .shows(Feed::Stats, move || state.stats.get() && visible());
    let lines = move || overlay().lines;
    let charts = move || overlay().charts.to_vec();
    view()
        .absolute()
        .top(px(theme::SPACE_6))
        .left(px(theme::SPACE_6))
        .p(px(theme::SPACE_5))
        .gap(px(theme::SPACE_3))
        .rounded(px(look::radius_row()))
        .bg(move || colors().fill_on_picture)
        .role(AccessibilityRole::Group)
        .label(strings::STATS)
        .test_id("stats")
        .child(each(
            lines,
            |l| l.name.clone(),
            move |l, _| {
                let spoken = move || l.with(|l| strings::spoken(&[&l.name, &l.value]));
                view()
                    .flex_row()
                    .justify_between()
                    .gap(px(theme::SPACE_6))
                    .accessible(true)
                    .label(spoken)
                    .child(stat_text(move || l.get().name))
                    .child(stat_text(move || l.get().value))
            },
        ))
        .child(each(
            charts,
            |c| c.name,
            move |c, _| {
                let spoken = move || c.with(|c| strings::spoken(&[c.name.get(), &c.now]));
                view()
                    .gap(px(theme::SPACE_1))
                    .accessible(true)
                    .label(spoken)
                    .child(
                        view()
                            .flex_row()
                            .justify_between()
                            .gap(px(theme::SPACE_6))
                            .child(stat_text(move || c.get().name.get().to_owned()))
                            .child(stat_text(move || c.get().now)),
                    )
                    .child(
                        canvas(move || {
                            c.with(|c| {
                                stats::sparkline(
                                    &c.points,
                                    theme::SPARKLINE_WIDTH,
                                    theme::SPARKLINE_HEIGHT,
                                    colors().media_text,
                                )
                            })
                        })
                        .w(px(theme::SPARKLINE_WIDTH))
                        .h(px(theme::SPARKLINE_HEIGHT))
                        .accessibility_elements_hidden(true),
                    )
            },
        ))
}

fn stat_text(value: impl Fn() -> String + 'static) -> impl IntoElement {
    text(value)
        .font(theme::FONT_META)
        .tabular_nums()
        .text_color(move || colors().media_text)
        .accessibility_elements_hidden(true)
}

/// The share's title on the stage: LIVE, then whose share.
fn title(state: State, font: theme::Font) -> impl IntoElement {
    view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_5))
        .child(live_tag())
        .child(
            text(move || state.live.watch().map(|w| w.title()).unwrap_or_default())
                .font(font)
                .text_color(move || colors().media_text)
                .one_line()
                .role(AccessibilityRole::Header),
        )
}

/// A key over the picture, on a dark fill in every theme.
fn stage_key(
    name: impl Fn() -> &'static str + 'static,
    label: Word,
    id: &'static str,
    press: impl Fn() + 'static,
) -> View {
    view()
        .w(px(theme::HEADER_KEY))
        .h(px(theme::HEADER_KEY))
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(look::radius_row()))
        .bg(move || colors().fill_on_picture)
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(label)
        .tooltip(tip(label))
        .test_id(id)
        .on_press(press)
        .child(motion::symbol(name, |glyph| {
            icon(glyph, theme::ICON_MD, || colors().media_text)
        }))
}

/// 共享音量: the speaker, struck through while muted, which opens the
/// share's level under it, built by `key`. It goes with the watch, in the
/// main window or in the share's own.
fn share_volume(
    state: State,
    key: impl FnOnce(Box<dyn Fn() -> &'static str>, Box<dyn Fn()>) -> View,
) -> impl IntoElement {
    let at = element_ref();
    let open = signal(None::<OverlayAnchor>);
    let muted = move || state.live.share_volume().muted;
    let name = move || if muted() { "speaker-off" } else { "speaker" };
    let press = move || {
        if let Some(node) = at.node() {
            open.set(Some(OverlayAnchor::Node(node)));
        }
    };
    view()
        .child(key(Box::new(name), Box::new(press)).element_ref(&at))
        .child(volume::share_popover(state, open))
}

/// The tile while the share plays in its own window: what plays, and
/// 收回, which brings it back to the stage.
fn popped(state: State) -> impl IntoElement {
    view()
        .flex_1()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_5))
        .px(px(theme::SPACE_8))
        .test_id("popped")
        .child(title(state, theme::FONT_BODY_STRONG))
        .child(
            text(strings::POPPED)
                .font(theme::FONT_CONTROL)
                .text_color(move || colors().media_text)
                .flex_none(),
        )
        .child(
            view()
                .h(px(theme::SMALL_KEY))
                .px(px(theme::SPACE_4))
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_2))
                .rounded(px(look::radius_row()))
                .bg(move || colors().fill_selected)
                .key_feedback()
                .role(AccessibilityRole::Button)
                .label(strings::POP_IN)
                .test_id("pop-in")
                .on_press(move || state.popped.set(false))
                .child(icon("pop-in", theme::ICON_SM, move || {
                    colors().text_primary
                }))
                .child(
                    text(strings::POP_IN)
                        .font(theme::FONT_CONTROL)
                        .text_color(move || colors().text_primary)
                        .accessibility_elements_hidden(true),
                ),
        )
}

/// The watched share's own window, open from 在新窗口中打开 until the
/// user closes it, which puts the share back on the stage, or the
/// watch ends. The picture fills it; its keys float over the picture's
/// foot.
pub fn own_window(state: State) -> impl IntoElement {
    let watch = move || state.watch_anywhere();
    window()
        .id("share")
        .title(move || watch().map(|w| w.title()).unwrap_or_default())
        .default_size(size(px(theme::POP_OUT_WIDTH), px(theme::POP_OUT_HEIGHT)))
        .open(move || state.popped.get() && watch().is_some())
        .on_open_change(move |e: &OpenChange| {
            if !e.open {
                state.popped.set(false);
            }
        })
        .attributes(move || {
            let mut attributes = WindowAttributes::default();
            attributes.level = Some(if state.on_top.get() {
                WindowLevel::Floating
            } else {
                WindowLevel::Normal
            });
            attributes
        })
        .content(move || {
            stats_key(state);
            view()
                .flex_1()
                .relative()
                .bg(move || colors().surface_media)
                .text_color(move || colors().media_text)
                .child(picture(state, watch).flex_1())
                .child(
                    view()
                        .absolute()
                        .left(px(0.0))
                        .right(px(0.0))
                        .bottom(px(theme::SPACE_9))
                        .items_center()
                        .child(window_keys(state)),
                )
        })
}

/// 共享音量, 更多, 总在最前, 收回 and 停止观看, on glass.
fn window_keys(state: State) -> impl IntoElement {
    let on_top = move || state.on_top.get();
    let key = |name: Box<dyn Fn() -> &'static str>, label: Word, id: &'static str| {
        view()
            .w(px(theme::CONTROL_SIZE))
            .h(px(theme::CONTROL_SIZE))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded_full()
            .key_feedback()
            .role(AccessibilityRole::Button)
            .label(label)
            .tooltip(tip(label))
            .test_id(id)
            .child(motion::symbol(name, |glyph| {
                icon(glyph, theme::ICON_TOOL, || colors().text_control)
            }))
    };
    view()
        .h(px(theme::CONTROL_SIZE + theme::SPACE_6))
        .px(px(theme::SPACE_3))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_1))
        .rounded_full()
        .bg(move || colors().surface_popover)
        .test_id("window-keys")
        .border(px(theme::SPACE_HAIRLINE))
        .border_color(move || colors().line_border)
        .style_with(move |s| s.shadow(box_shadow(shadows().shadow_e2)))
        .child(share_volume(state, move |name, press| {
            key(name, strings::SHARE_VOLUME, "share-volume").on_press(press)
        }))
        .child(
            key(Box::new(|| "ellipsis"), strings::MORE, "more-window")
                .on_press(move || picture_menu(state, true)),
        )
        .child(
            key(
                Box::new(move || if on_top() { "pin-fill" } else { "pin" }),
                strings::ON_TOP,
                "on-top",
            )
            .bg(move || {
                // The app's pressed plate (`look::header_key`'s):
                // fill-selected is the bar's own color in the dark.
                if on_top() {
                    colors().fill_track
                } else {
                    colors().clear
                }
            })
            .accessibility_state(move || AccessibilityState {
                pressed: Some(if on_top() {
                    Checked::True
                } else {
                    Checked::False
                }),
                ..AccessibilityState::default()
            })
            .on_press(move || state.on_top.update(|on| *on = !*on)),
        )
        .child(
            key(Box::new(|| "pop-in"), strings::POP_IN, "pop-in-window")
                .on_press(move || state.popped.set(false)),
        )
        .child(
            view()
                .w(px(theme::CONTROL_SIZE))
                .h(px(theme::CONTROL_SIZE))
                .flex_none()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(move || colors().fill_key)
                .key_feedback()
                .role(AccessibilityRole::Button)
                .label(strings::STOP_WATCHING)
                .tooltip(tip(strings::STOP_WATCHING))
                .test_id("stop-watching-window")
                .on_press(move || state.stop_watching())
                .child(icon("x", theme::ICON_SM, move || colors().text_control)),
        )
}
