//! Shares on the stage. The watched share is a large tile: its picture,
//! and over its place the line that says why there is none yet or any
//! more. Beside it the preview of this user's own share, once their card
//! put it there. Each other share in this user's channel is a small tile
//! with 观看. While the watched share plays in a window of its own, its
//! tile brings it back. The watch's one screen view moves between the
//! stage, 全屏 and that window; the watch and its lane stay as they are.
//! 统计信息 lays a plate over each big picture.

use howl_ui::core::Member;
use howl_ui::feeds::Feed;
use howl_ui::language::Word;
use howl_ui::media::Shows;
use howl_ui::motion::{self, Feedback};
use howl_ui::share;
use howl_ui::theme::{self, colors};
use howl_ui::{scene, strings};
use nsh_core::desktop::{WindowAttributes, WindowLevel};
use nsh_core::element::ImageSrc;
use nsh_core::element::desktop::{OpenChange, window};
use nsh_core::prelude::*;

use crate::look;
use crate::parts::{Typeset, fluent, icon, live_tag, screen, seen, spinner, tip};
use crate::picture::{chip, picture_key, picture_menu, plate, stats_key};
use crate::player::{Place, least_window, player};
use crate::popup::{ActionMenu, action_menu};
use crate::state::State;

/// The live tiles at the stage's top: the watched share large, with its
/// keys over the picture, then each share in this user's channel that
/// this user does not watch, small, with 观看. The large one is as high as
/// 16:9 of its width asks, and gives way to a row of people and the small
/// tiles as the window gets short.
pub fn tiles(state: State, live: Memo<Vec<Member>>) -> impl IntoElement {
    let watching = move || state.live.watch().is_some();
    let preview = move || preview_big(state);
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

fn big_tile() -> View {
    view()
        .relative()
        .flex_1()
        .min_w(px(0.0))
        .overflow_hidden()
        .rounded(px(look::radius_tile()))
        .bg(move || colors().surface_media)
        .text_color(move || colors().media_text)
}

/// Makes the big tile it is in as high as 16:9 of its width asks, most
/// screens' shape, until the tiles' row has to give way. A child holds
/// the shape, as the layout gives a flexed view no height from an aspect
/// ratio of its own.
fn shape() -> View {
    view()
        .w_full()
        .flex_shrink(0.0)
        .aspect_ratio(16.0 / 9.0)
        .pointer_events(PointerEvents::None)
}

/// The watched share: the picture with its controls; while it plays in a
/// window of its own, the title, 已在新窗口中打开 and 收回.
fn watched(state: State) -> impl IntoElement {
    // Under 全屏 the tile keeps its shape, for the picture's way back.
    let tile = big_tile().child(when(move || !state.popped.get(), shape));
    motion::enter(tile.origin_top(), -theme::SPACE_4, 0.95).child(
        when(
            move || state.popped.get(),
            move || popped(state).into_element(),
        )
        .otherwise(move || {
            when(
                move || !state.main_full(),
                move || {
                    view()
                        .absolute()
                        .inset_0()
                        .child(player(state, Place::Stage).flex_1())
                },
            )
            .into_element()
        }),
    )
}

/// A share this user does not watch: its newest picture whole, once there
/// is one, then 直播, the sharer and the game they play, and 观看. Low, to
/// keep space for people when several shares await a viewer.
fn small_tile(state: State, m: ReadSignal<Member>) -> impl IntoElement {
    let name = move || {
        let m = m.get();
        scene::full_name(&m.name, m.suffix.as_deref(), false)
    };
    let watchable = move || state.live.can_watch(&m.get());
    // Each source is an image of its own to the caches, so only a new
    // picture may make one.
    let still = computed(move || m.with(|m| m.still.clone()));
    let picture = computed(move || {
        let s = still.get()?;
        Some(ImageSrc::rgba(s.width, s.height, s.rgba))
    });
    let pictured = move || picture.with(Option::is_some);
    let game =
        computed(move || m.with(|m| m.playing.as_ref().map(|g| scene::game_name(g).to_owned())));
    view()
        .w(px(theme::LIVE_TILE_SMALL))
        .flex_grow(1.0)
        .h(px(theme::LIVE_TILE_SMALL_HEIGHT))
        .pl(move || px(if pictured() { 0.0 } else { theme::SPACE_6 }))
        .pr(px(theme::SPACE_6))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_4))
        .overflow_hidden()
        .rounded(px(look::radius_tile()))
        .bg(move || colors().surface_stage)
        .accessible(true)
        .role(AccessibilityRole::Group)
        .label(move || m.with(|m| share::tile_label(&name(), m)))
        .test_id("live-note")
        .map(|v| motion::enter(v, -theme::SPACE_4, 0.97))
        .child(when(pictured, move || {
            view()
                .flex_none()
                .h_full()
                .w(px(theme::widescreen(theme::LIVE_TILE_SMALL_HEIGHT)))
                .bg(move || colors().surface_media)
                .accessibility_elements_hidden(true)
                .child(
                    image(move || picture.get().expect("shown only with a picture"))
                        .object_fit(ResizeMode::Contain)
                        .size_full()
                        .test_id("share-still"),
                )
        }))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(theme::SPACE_1))
                .child(
                    view()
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
                .child(when(
                    move || game.with(Option::is_some),
                    move || {
                        text(move || game.get().unwrap_or_default())
                            .font(theme::FONT_NOTE)
                            .text_color(move || colors().text_secondary)
                            .one_line()
                            .accessibility_elements_hidden(true)
                            .test_id("share-game")
                    },
                )),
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

/// Whether this user shares in the room in view: their card there
/// shows the preview, or the stage does, big.
pub fn previews(state: State) -> bool {
    state.live.room().is_some_and(|r| r.share.is_some())
}

pub fn preview_big(state: State) -> bool {
    state.preview_big.get() && previews(state)
}

/// The preview's picture, in the card or big. It runs while the window
/// shows it, which 全屏 of a watched share does not, and turns until the
/// core decodes it.
pub fn preview(state: State) -> impl IntoElement {
    let live = state.live;
    let visible = seen();
    live.shows(Feed::Preview, move || visible() && !state.main_full());
    view()
        .size_full()
        .relative()
        .child(screen(Shows::Preview))
        .child(when(
            move || !live.previewing(),
            move || {
                view()
                    .absolute()
                    .inset_0()
                    .items_center()
                    .justify_center()
                    .text_color(move || colors().media_text)
                    .test_id("preview-waits")
                    .child(spinner(theme::ICON_MD))
            },
        ))
}

/// The preview big on the stage, beside any watched share: 预览 at its
/// bottom left, its menu and 关闭, which puts it back in the card, at its
/// top right.
fn preview_tile(state: State) -> impl IntoElement {
    big_tile()
        .test_id("preview-big")
        .map(|v| motion::enter(v.origin_bottom(), theme::SPACE_4, 0.95))
        .child(shape())
        .child(
            view()
                .absolute()
                .inset_0()
                .accessible(true)
                .role(AccessibilityRole::Image)
                .label(strings::PREVIEW)
                .child(preview(state)),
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
                .child(action_menu(
                    ActionMenu::Preview,
                    signal(false),
                    stage_key("ellipsis", strings::MORE, "preview-more"),
                    move || picture_menu(state, false),
                ))
                .child(
                    stage_key("x", strings::CLOSE, "preview-close")
                        .on_press(move || state.preview_big.set(false)),
                ),
        )
}

/// The big preview goes back to the card once this user no longer shares
/// in the room in view, 全屏 ends once its window no longer holds the
/// watch, and 统计信息's key works in the window it is made in.
pub fn media(state: State) {
    effect(move || {
        if !previews(state) {
            state.preview_big.set(false);
        }
    });
    // The watch leaves its window as it ends, or pops out or in, or the
    // main window shows another server or none.
    let held = computed(move || {
        let here = state.live.server().map(|s| s.key);
        if state.popped.get() {
            (true, state.watch_anywhere().is_some().then_some(None))
        } else {
            (false, state.live.watch().is_some().then_some(here))
        }
    });
    effect(move || {
        held.get();
        state.full_screen.leave();
    });
    state.full_screen.follow();
    stats_key(state);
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

/// A key over a big picture, on a dark fill in every theme.
fn stage_key(name: &'static str, label: Word, id: &'static str) -> View {
    picture_key(move || name, move || label, theme::HEADER_KEY)
        .bg(move || colors().fill_on_picture)
        .tooltip(tip(label))
        .test_id(id)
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
/// watch ends or the main window closes. The picture fills it, with its
/// controls over it.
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
            attributes.min_size = Some(Some(least_window()));
            // The system's full screen is over the rest by itself.
            attributes.level = Some(if state.on_top.get() && !state.full() {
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
                .child(player(state, Place::Window).flex_1())
        })
}
