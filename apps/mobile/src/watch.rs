//! The share this user watches, filling a page pushed over its channel's:
//! the picture over the sharer's face, and the line that says why there is
//! none yet or any more; 统计信息 over it while on. At the header's end,
//! 更多 offers 观看画质 and 统计信息, and 共享音量 opens the share's
//! volume. Back returns to the channel's page, where the watch goes on in
//! its tile. A tap on the picture shows its keys: 后退 10 秒, 播放 or 暂停,
//! and 前进 10 秒 in the middle; 直播, or how far behind live it plays and
//! 回到直播, at the bottom; 全屏 in the corner. Fullscreen turns the page
//! to landscape with no system bars or header; back or the key turns it
//! back.

use std::time::Duration;

use howl_ui::core::Transport;
use howl_ui::images::Face;
use howl_ui::live::core;
use howl_ui::media::{Shows, screen_view};
use howl_ui::motion::{self, Feedback, Presence};
use howl_ui::share::layer_menu;
use howl_ui::task::owned;
use howl_ui::{stats, strings};
use nsh_base::MenuButtonItem;
use nsh_core::PointerEvents;
use nsh_core::prelude::*;

use crate::look::{MONO, avatar, icon, ios, label, live_tag, picture_key, reach, square};
use crate::parts::menu_key;
use crate::state::{Page, Sheet, State};
use howl_ui::theme::{DURATION_CONTROLS, PHONE, SPACE_3, colors, weight};

pub fn page(state: State) -> impl IntoElement {
    // Out of the page made again below, so the keys stay up as it turns.
    let controls = Controls::new(state);
    let visible = Presence::while_open(move || controls.shown.get());
    // NSH takes a page's orientations once, so the page is made again as
    // fullscreen flips: the core keeps the page and its views in place.
    dynamic(move || {
        let fullscreen = state.fullscreen();
        untracked(move || made(controls, visible, fullscreen))
    })
}

fn made(controls: Controls, visible: Presence<()>, fullscreen: bool) -> impl IntoElement {
    let state = controls.state;
    let title = move || state.live.watch().map(|w| w.title()).unwrap_or_default();
    let l = &PHONE;
    nsh_base::nav_page()
        .key("watch")
        .test_id("page-watch")
        .title(title)
        .header_style_with(crate::look::header)
        .header_shadow_visible(false)
        .header_visible(!fullscreen)
        .status_bar(StatusBarSetting::default().hidden(fullscreen))
        .supported_orientations(fullscreen.then_some(Orientation::Landscape))
        .pop_on_back(!fullscreen)
        .on_back_press(move || state.set_fullscreen(false))
        .header_right(
            view()
                .flex_row()
                .items_center()
                .child(more(state, true))
                .child(volume_button(state)),
        )
        .on_dismiss(move || state.back_from(Page::Watch))
        .child(
            back_swipe(state, fullscreen, view())
                .flex_1()
                .relative()
                .bg(move || stage(fullscreen))
                .child(
                    fill(view())
                        .accessible(true)
                        .role(AccessibilityRole::Image)
                        .label(move || state.live.watch().map(|w| w.label()).unwrap_or_default())
                        .test_id("share-view")
                        .on_press(move || controls.toggle())
                        .child(screen(
                            Shows::Watch,
                            move || sharer_face(state),
                            if fullscreen {
                                || colors().surface_media
                            } else {
                                || colors().surface_stage
                            },
                            Some(Line {
                                state,
                                size: l.row_title,
                                ink: || colors().text_secondary,
                            }),
                        )),
                )
                .child(crate::stats::plate(state, move || {
                    let server = state.live.server().map(|s| s.key);
                    let overlay = server.map(|k| state.live.watch_overlay(k));
                    overlay.unwrap_or_else(|| stats::watched(None, &Default::default()))
                }))
                .child(when(
                    move || visible.mounted(),
                    move || keys(controls, visible),
                ))
                .children((fullscreen && !ios()).then(|| native(crate::NAV_BAR_HIDDEN))),
        )
}

/// Around the picture: the page's stage, or in fullscreen the dark of a
/// video's.
fn stage(fullscreen: bool) -> Rgba {
    if fullscreen {
        colors().surface_media
    } else {
        colors().surface_stage
    }
}

/// In fullscreen on iOS, a swipe in from the left edge leaves fullscreen,
/// as the swipe back would leave the page: the page keeps its swipe back
/// from popping it, and so UIKit no longer sees one.
fn back_swipe(state: State, fullscreen: bool, v: View) -> View {
    if !(fullscreen && ios()) {
        return v;
    }
    v.pan_activation(PanActivation::default().edge(PanEdge::Left))
        .on_pan_end(move |e: &PanEvent| {
            if !e.cancelled && e.velocity_x >= 0.0 {
                state.set_fullscreen(false);
            }
        })
}

/// Whether the keys over the picture show: from a tap on it until
/// `DURATION_CONTROLS` after the last touch, or on while it holds still.
#[derive(Clone, Copy)]
struct Controls {
    state: State,
    shown: Signal<bool>,
    /// Touches so far, so only the last one's wait hides the keys.
    touches: Signal<u64>,
    /// The page's, which owns the signals: the wait to hide the keys
    /// goes with them. A key's own view may go first, as the play key
    /// is made again when it turns to pause.
    owner: Owner,
}

impl Controls {
    fn new(state: State) -> Self {
        Self {
            state,
            shown: signal(false),
            touches: signal(0),
            owner: Owner::current(),
        }
    }

    fn toggle(self) {
        if self.shown.get_untracked() {
            self.shown.set(false);
        } else {
            self.touch();
        }
    }

    /// Shows the keys for `DURATION_CONTROLS` from now.
    fn touch(self) {
        self.shown.set(true);
        let touch = self.touches.get_untracked() + 1;
        self.touches.set(touch);
        self.owner.run(|| {
            owned(async move {
                timer(Duration::from_millis(DURATION_CONTROLS as u64)).await;
                let paused = untracked(|| self.state.live.watch()).is_some_and(|w| w.paused());
                if self.touches.get_untracked() == touch && !paused {
                    self.shown.set(false);
                }
            })
        });
    }

    /// Moves where the watch plays, and keeps the keys up a while.
    fn send(self, transport: Transport) {
        self.touch();
        if let Some(server) = untracked(|| self.state.live.server()) {
            core(|core| core.transport(server.key, transport));
        }
    }
}

/// The keys over the picture, on a dimmed picture that lets a tap
/// through to it, as the Apple TV app lays them out.
fn keys(controls: Controls, visible: Presence<()>) -> impl IntoElement {
    let l = &PHONE;
    let state = controls.state;
    let watch = move || state.live.watch();
    let live = move || watch().is_none_or(|w| w.behind().is_none());
    let paused = computed(move || watch().is_some_and(|w| w.paused()));
    let p = visible.progress;
    let step = move |glyph, word: howl_ui::language::Word, id, transport| {
        picture_key(glyph, l.step_key, l.step_icon)
            .label(word)
            .test_id(id)
            .on_press(move || controls.send(transport))
    };
    let play = dynamic(move || {
        let (glyph, word, transport) = match paused.get() {
            true => ("play", strings::PLAY, Transport::Play),
            false => ("pause", strings::PAUSE, Transport::Pause),
        };
        view().map(|v| motion::enter(v, 0.0, 0.89)).child(
            picture_key(glyph, l.play_key, l.play_icon)
                .label(word)
                .test_id("play-pause")
                .on_press(move || controls.send(transport)),
        )
    });
    visible
        .fade(fill(view()))
        .test_id("watch-keys")
        .accessibility_elements_hidden(move || !visible.is_open())
        .pointer_events(move || {
            if visible.is_open() {
                PointerEvents::BoxNone
            } else {
                PointerEvents::None
            }
        })
        .child(
            fill(view())
                .bg(move || colors().scrim)
                .pointer_events(PointerEvents::None),
        )
        .child(
            fill(view())
                .items_center()
                .justify_center()
                .pointer_events(PointerEvents::BoxNone)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(l.transport_gap))
                        .bind_scale(&p.interpolate(&[0.0, 0.84, 1.0], &[0.78, 1.016, 1.0]))
                        .pointer_events(PointerEvents::BoxNone)
                        .child(step(
                            "back-10",
                            strings::BACK_10,
                            "back-10",
                            Transport::Back,
                        ))
                        .child(play)
                        .child(
                            step(
                                "forward-10",
                                strings::FORWARD_10,
                                "forward-10",
                                Transport::Forward,
                            )
                            .disabled(live)
                            .opacity(move || if live() { l.disabled } else { 1.0 }),
                        ),
                ),
        )
        // The corner keys stay clear of the home indicator, the navigation
        // bar, and in landscape the camera housing.
        .child(
            view()
                .absolute()
                .left(move || px(safe_area().left.0 + l.tile_inset))
                .bottom(move || px(safe_area().bottom.0 + l.tile_inset))
                .bind_translate_y(&p.interpolate(&[0.0, 1.0], &[l.tile_inset, 0.0]))
                .child(
                    when(live, || {
                        view().test_id("at-live").child(live_tag(strings::AT_LIVE))
                    })
                    .otherwise(move || to_live(controls)),
                ),
        )
        .child(
            view()
                .absolute()
                .right(move || px(safe_area().right.0 + l.tile_inset))
                .bottom(move || px(safe_area().bottom.0 + l.tile_inset))
                .bind_translate_y(&p.interpolate(&[0.0, 1.0], &[l.tile_inset, 0.0]))
                .child(fullscreen_key(controls)),
        )
}

/// 全屏 over the picture, or 退出全屏 in fullscreen.
fn fullscreen_key(controls: Controls) -> impl IntoElement {
    let l = &PHONE;
    let state = controls.state;
    let on = move || state.fullscreen();
    dynamic(move || {
        let (glyph, word) = match on() {
            true => ("fullscreen-exit", strings::EXIT_FULLSCREEN),
            false => ("fullscreen", strings::FULLSCREEN),
        };
        picture_key(glyph, l.tile_close, l.icon_small_key)
            .hit_slop(reach(l.tile_close))
            .label(word)
            .test_id("fullscreen")
            .on_press(move || {
                controls.touch();
                state.set_fullscreen(!untracked(on));
            })
    })
}

/// How far behind live the watch plays, on a key that goes back to live.
fn to_live(controls: Controls) -> impl IntoElement {
    let l = &PHONE;
    let state = controls.state;
    let playback = move || state.live.watch().map(|w| w.playback);
    let behind = move || {
        let watch = state.live.watch();
        watch.and_then(|w| w.behind()).unwrap_or_default()
    };
    let spoken = move || {
        let seconds = match playback() {
            Some(howl_ui::core::Playback::Behind { seconds, .. }) => seconds,
            _ => 0,
        };
        strings::spoken(&[strings::BACK_TO_LIVE.get(), &strings::behind_live(seconds)])
    };
    view()
        .h(px(l.chip))
        .px(px(l.tile_inset))
        .rounded_full()
        .flex_row()
        .items_center()
        .gap(px(l.tag_gap))
        .bg(move || colors().fill_on_picture)
        .role(AccessibilityRole::Button)
        .label(spoken)
        .test_id("to-live")
        .tile_feedback()
        .on_press(move || controls.send(Transport::Live))
        .child(
            label(behind, l.emphasis)
                .font_family(MONO)
                .text_color(move || colors().text_on_accent),
        )
        .child(
            label(strings::BACK_TO_LIVE, l.emphasis)
                .font_weight(weight(l.semibold))
                .text_color(move || colors().text_on_accent),
        )
}

/// What 更多 reports when a choice is chosen.
const STATS: &str = "stats";

/// 更多 over a large picture: 观看画质, the layer to watch, where
/// `watching` and the sharer sends more than one; and 统计信息, checked
/// while the plate shows.
pub fn more(state: State, watching: bool) -> impl IntoElement {
    let l = &PHONE;
    let layers = move || {
        let watch = state.live.watch().filter(|_| watching);
        watch.map(|w| layer_menu(&w.layers)).unwrap_or_default()
    };
    let items = move || {
        let layers = layers();
        let quality = (!layers.is_empty()).then(|| {
            let each = layers
                .into_iter()
                .map(|c| MenuButtonItem::new(layer_id(c.layer), c.label).checked(c.checked));
            MenuButtonItem::submenu(strings::WATCH_QUALITY.get(), each).single_selection(true)
        });
        let stats = MenuButtonItem::new(STATS, strings::STATS.get()).checked(state.stats.get());
        quality.into_iter().chain([stats]).collect::<Vec<_>>()
    };
    menu_key()
        .items(items)
        .accessibility_label(strings::MORE)
        .test_id("more")
        .on_select(move |id: &SharedString| {
            if &**id == STATS {
                return state.stats.update(|on| *on = !*on);
            }
            let layer = untracked(layers)
                .into_iter()
                .find(|c| layer_id(c.layer) == **id);
            let server = untracked(|| state.live.server()).map(|s| s.key);
            if let (Some(c), Some(server)) = (layer, server) {
                core(|core| core.watch_layer(server, c.layer));
            }
        })
        .w(px(l.hit))
        .h(px(l.hit))
        .items_center()
        .justify_center()
        .text_color(move || colors().text_primary)
        .child(icon(
            if ios() {
                "ellipsis"
            } else {
                "ellipsis-vertical"
            },
            l.icon,
        ))
}

/// What 更多 reports for a layer of 观看画质: 自动 or its place.
fn layer_id(layer: Option<u8>) -> String {
    match layer {
        Some(n) => format!("layer-{n}"),
        None => "layer-auto".to_owned(),
    }
}

/// The picture of `shows` over the face of who shares it, filling its
/// box. The screen view is clear until it paints a picture, so the face
/// shows until then: as the watch connects, before the first frame, and
/// in a new view of a paused share. The line, at its size and color, says
/// over both why no new picture comes to the watch in view.
pub fn screen(
    shows: Shows,
    face: impl Fn() -> Face + Copy + 'static,
    bg: fn() -> Rgba,
    line: Option<Line>,
) -> impl IntoElement {
    let l = &PHONE;
    // The face and the line stack alike in both layers, so the line goes
    // under the face's place and over the picture.
    let layer = move |front: bool| {
        fill(view())
            .items_center()
            .justify_center()
            .gap(px(SPACE_3))
            .accessibility_elements_hidden(true)
            .child(if front {
                view().w(px(l.float_avatar)).h(px(l.float_avatar))
            } else {
                (view().test_id("screen-face")).child(avatar(face, l.float_avatar, || false))
            })
            .children(line.map(|Line { state, size, ink }| {
                dynamic(move || {
                    let said = state.live.watch().and_then(|w| w.state.line());
                    said.map(|said| {
                        label(said, size)
                            .text_color(ink)
                            .opacity(if front { 1.0 } else { 0.0 })
                    })
                })
            }))
    };
    fill(view())
        .bg(bg)
        .child(layer(false))
        .child(fill(native(screen_view(shows))))
        .child(layer(true))
}

/// How `screen` says why no new picture comes to the watch in view.
#[derive(Clone, Copy)]
pub struct Line {
    pub state: State,
    pub size: f32,
    pub ink: fn() -> Rgba,
}

/// The face of the sharer this user watches on the server in view.
pub fn sharer_face(state: State) -> Face {
    let sharer = state.live.watch().map(|w| w.sharer);
    sharer.map(|u| state.face(u)).unwrap_or_default()
}

fn fill<E: Styled>(e: E) -> E {
    e.absolute()
        .top(px(0.0))
        .bottom(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
}

/// The speaker, struck through while the share is muted.
fn volume_button(state: State) -> impl IntoElement {
    let l = &PHONE;
    let muted = move || state.live.share_volume().muted;
    square(l.hit)
        .rounded_full()
        .key_feedback()
        .text_color(move || colors().text_primary)
        .role(AccessibilityRole::Button)
        .label(strings::SHARE_VOLUME)
        .test_id("share-volume")
        .on_press(move || state.sheet.set(Some(Sheet::ShareVolume)))
        .child(motion::symbol(
            move || if muted() { "speaker-off" } else { "speaker" },
            move |name| icon(name, l.icon),
        ))
}
