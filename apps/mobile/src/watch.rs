//! Portrait keeps chat below the picture. Landscape reserves the full width until the viewer opens chat.
//! Fullscreen follows the share and keeps the mic over the picture. Upright fullscreen returns to the page for chat.

use std::time::Duration;

use howl_ui::core::Transport;
use howl_ui::images::Face;
use howl_ui::language::Word;
use howl_ui::live::core;
use howl_ui::media::{Shows, screen_view};
use howl_ui::motion::{self, Feedback, Presence};
use howl_ui::share::{layer_menu, scrub};
use howl_ui::task::owned;
use howl_ui::{stats, strings};
use nsh_base::MenuButtonItem;
use nsh_core::PointerEvents;
use nsh_core::prelude::*;

use crate::call::{MicTone, has_mic, mic_glyph, mic_key, mic_tone};
use crate::chat::{self, Fit};
use crate::look::{MONO, avatar, dot, icon, ios, label, live_tag, picture_key, square};
use crate::parts::menu_key;
use crate::seek::{self, Seek};
use crate::state::{Page, Sheet, State, wide};
use howl_ui::theme::{DURATION_CONTROLS, PHONE, SPACE_3, colors, weight};

pub fn page(state: State) -> impl IntoElement {
    // Out of the page made again below, so the keys stay up as it turns.
    let controls = Controls::new(state);
    let visible = Presence::while_open(move || controls.shown.get());
    // NSH takes a page's orientations once, so the page is made again as
    // fullscreen flips or its picture turns: the core keeps the page and
    // its views in place.
    let fullscreen = computed(move || state.fullscreen());
    motion::arrange_on(move || (fullscreen.get(), ChatAt::of(state)));
    let side = Presence::while_open(move || ChatAt::of(state) == ChatAt::Beside);
    dynamic(move || {
        let fullscreen = fullscreen.get();
        untracked(move || made(controls, visible, side, fullscreen))
    })
}

/// Where the watch page has the channel's chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatAt {
    /// Under the picture, which is as wide as the page.
    Under,
    /// In a column at the right, which takes its width from the picture.
    Beside,
    /// Landscape with the full width available for video.
    Closed,
    /// Nowhere: portrait fullscreen, which keeps its whole picture clear of
    /// the camera housing and the home indicator.
    Upright,
}

impl ChatAt {
    fn of(state: State) -> ChatAt {
        match state.fullscreen() {
            Some(Orientation::Portrait) => ChatAt::Upright,
            None if !wide() => ChatAt::Under,
            _ if state.side_chat() => ChatAt::Beside,
            _ => ChatAt::Closed,
        }
    }

    fn has_key(self) -> bool {
        matches!(self, ChatAt::Closed | ChatAt::Upright)
    }

    /// What the screen's safe area takes from the picture at each side:
    /// the page keeps a picture beside the chat clear of the camera
    /// housing itself, and an upright one clear of everything.
    fn insets(self) -> EdgeInsets {
        let safe = safe_area();
        match self {
            ChatAt::Under | ChatAt::Upright => EdgeInsets::default(),
            ChatAt::Beside => EdgeInsets {
                left: Points(0.0),
                right: Points(0.0),
                ..safe
            },
            ChatAt::Closed => safe,
        }
    }
}

/// The height of the picture over its chat: 16:9 as wide as the page, and
/// for an upright picture as much as it needs, up to half the window's.
fn picture_height(state: State) -> f32 {
    let window = window();
    let lying = window.width.0 * 9.0 / 16.0;
    let upright = state.watch().filter(|w| w.upright()).and_then(|w| w.size);
    upright.map_or(lying, |s| {
        let whole = window.width.0 * s.height as f32 / s.width as f32;
        whole.min(window.height.0 / 2.0).max(lying)
    })
}

/// The page, filling the screen the way of `turned` in fullscreen.
fn made(
    controls: Controls,
    visible: Presence<()>,
    side: Presence<()>,
    turned: Option<Orientation>,
) -> impl IntoElement {
    let state = controls.state;
    let fullscreen = turned.is_some();
    let title = move || state.watch().map(|w| w.title()).unwrap_or_default();
    let l = &PHONE;
    let at = computed(move || ChatAt::of(state));
    let under = move || at.get() == ChatAt::Under;
    nsh_base::nav_page()
        .key("watch")
        .test_id("page-watch")
        .title(title)
        .header_style_with(crate::look::header)
        .header_shadow_visible(false)
        .header_visible(!fullscreen)
        .status_bar(StatusBarSetting::default().hidden(fullscreen))
        .supported_orientations(turned)
        .pop_on_back(!fullscreen)
        .on_back_press(move || state.set_fullscreen(false))
        .header_right(
            view()
                .flex_row()
                .items_center()
                .child(when(move || has_mic(state), move || header_mic(state)))
                .child(more(state, true)),
        )
        .on_dismiss(move || state.back_from(Page::Watch))
        .child(
            back_swipe(state, fullscreen, view())
                .flex_1()
                .bg(move || {
                    if under() {
                        colors().surface_window
                    } else {
                        colors().surface_media
                    }
                })
                .style_with(move |s| match at.get() {
                    ChatAt::Under => s,
                    ChatAt::Beside => s.flex_row().pl(safe_area().left),
                    ChatAt::Closed => s.flex_row(),
                    ChatAt::Upright => s.pt(safe_area().top).pb(safe_area().bottom),
                })
                .child(
                    view()
                        .relative()
                        .overflow_hidden()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        // A screen too short for the picture and `chat_least`
                        // takes from the picture.
                        .style_with(move |s| match under() {
                            true => s.h(px(picture_height(state))).flex_shrink(1.0),
                            false => s.flex_1(),
                        })
                        .child(picture(controls))
                        .child(crate::stats::plate(
                            state,
                            move || at.get().insets(),
                            move || {
                                let server = state.live.server().map(|s| s.key);
                                let overlay = server.map(|k| state.live.watch_overlay(k));
                                overlay.unwrap_or_else(|| stats::watched(None, &Default::default()))
                            },
                        ))
                        .child(when(
                            move || visible.mounted(),
                            move || keys(controls, visible),
                        ))
                        .children(fullscreen.then(|| {
                            when(
                                move || has_mic(state),
                                move || motion::enter(picture_mic(state), -l.tile_inset, 1.0),
                            )
                        })),
                )
                .child(when(under, move || {
                    motion::enter(view(), SPACE_3, 1.0)
                        .flex_1()
                        .min_h(move || px(chat_least(state)))
                        .child(chat::body(state, chat_fit(false)))
                }))
                // A fixed inner width preserves line breaks as the host moves the clip with the picture.
                .child(
                    view()
                        .flex_none()
                        .overflow_hidden()
                        .w(move || {
                            px(if side.is_open() {
                                l.watch_chat + safe_area().right.0
                            } else {
                                0.0
                            })
                        })
                        .child(when(
                            move || {
                                side.mounted()
                                    && matches!(at.get(), ChatAt::Beside | ChatAt::Closed)
                            },
                            move || {
                                side.layer(view())
                                    .flex_1()
                                    .w(move || px(l.watch_chat + safe_area().right.0))
                                    .pr(move || safe_area().right)
                                    .bg(move || colors().surface_window)
                                    .child(chat_head(state, fullscreen))
                                    .child(chat::body(state, chat_fit(fullscreen)))
                            },
                        )),
                )
                .children((fullscreen && !ios()).then(|| native(crate::NAV_BAR_HIDDEN))),
        )
}

/// The least height of the chat under the picture: its composer with the
/// reply's bar, whole over the keyboard, and enough of the messages to read
/// the newest, as those count as read.
fn chat_least(state: State) -> f32 {
    let composer = PHONE.touch + state.reply_height();
    crate::dock::page_end(state) + PHONE.bar_stack_gap + composer + PHONE.watch_list_min
}

fn chat_fit(fullscreen: bool) -> Fit {
    let head = |_: State| safe_area().top.0 + PHONE.hit;
    if fullscreen {
        Fit {
            above: head,
            attaches: false,
        }
    } else {
        Fit {
            above: |state| {
                let head = safe_area().top.0 + PHONE.hit;
                // As the page shrinks it for `chat_least`.
                let most = (window().height.0 - head - chat_least(state)).max(0.0);
                if wide() {
                    return head + PHONE.hit;
                }
                let picture = picture_height(state);
                head + picture.min(most)
            },
            attaches: true,
        }
    }
}

fn chat_head(state: State, fullscreen: bool) -> impl IntoElement {
    let l = &PHONE;
    view()
        .flex_none()
        .mt(move || if fullscreen { safe_area().top } else { px(0.0) })
        .h(px(l.hit))
        .pl(px(l.page))
        .flex_row()
        .items_center()
        .justify_between()
        .text_color(move || colors().text_primary)
        .child(
            label(strings::CHAT, l.name)
                .font_weight(weight(l.bold))
                .role(AccessibilityRole::Header),
        )
        .child(
            square(l.hit)
                .rounded_full()
                .key_feedback()
                .role(AccessibilityRole::Button)
                .label(strings::HIDE_CHAT)
                .test_id("close-chat")
                .disabled(move || !state.side_chat())
                .on_press(move || {
                    dismiss_keyboard();
                    state.set_side_chat(false);
                })
                .child(icon("x", l.icon_row)),
        )
}

/// The call bar's mic key as a key of the header: its glyph alone takes
/// the color.
fn header_mic(state: State) -> impl IntoElement {
    let l = &PHONE;
    let key = square(l.hit)
        .rounded_full()
        .text_color(move || match mic_tone(state) {
            MicTone::Off => colors().danger,
            MicTone::Sending => colors().accent_text,
            MicTone::On => colors().text_primary,
        })
        .child(motion::symbol(
            move || mic_glyph(state),
            move |name| icon(name, l.icon),
        ));
    mic_key(state, key).test_id("watch-mic")
}

/// The call bar's mic key over a picture in fullscreen, where no header
/// has it. It stays as the other keys hide.
fn picture_mic(state: State) -> View {
    let l = &PHONE;
    let fill = move || match mic_tone(state) {
        MicTone::Off => (colors().danger, colors().danger_on),
        MicTone::Sending => (colors().accent, colors().accent_on),
        MicTone::On => (colors().fill_on_picture, colors().text_on_accent),
    };
    let key = square(l.hit)
        .rounded_full()
        .bg(move || fill().0)
        .text_color(move || fill().1)
        .child(motion::symbol(
            move || mic_glyph(state),
            move |name| icon(name, l.icon),
        ));
    view()
        .absolute()
        .top(move || px(ChatAt::of(state).insets().top.0 + l.tile_inset))
        .right(move || px(ChatAt::of(state).insets().right.0 + l.tile_inset))
        .child(mic_key(state, key).test_id("watch-mic"))
}

/// The watched picture; a tap shows its keys or hides them.
fn picture(controls: Controls) -> impl IntoElement {
    let state = controls.state;
    fill(view())
        .accessible(true)
        .role(AccessibilityRole::Image)
        .label(move || state.watch().map(|w| w.label()).unwrap_or_default())
        .test_id("share-view")
        .on_press(move || controls.toggle())
        .child(screen(
            Shows::Watch,
            move || sharer_face(state),
            || colors().surface_media,
            Some(Line {
                state,
                size: PHONE.row_title,
                ink: || colors().media_text,
            }),
        ))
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
/// `DURATION_CONTROLS` after the last touch, or on while it holds still or
/// a finger is on its line.
#[derive(Clone, Copy)]
struct Controls {
    state: State,
    shown: Signal<bool>,
    /// Touches so far, so only the last one's wait hides the keys.
    touches: Signal<u64>,
    /// The place picked on the line.
    seek: Seek,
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
            seek: Seek::new(state),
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
                let paused = untracked(|| self.state.watch()).is_some_and(|w| w.paused());
                let stay = paused || self.seek.held();
                if self.touches.get_untracked() == touch && !stay {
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
    let watch = move || state.watch();
    let live = move || watch().is_none_or(|w| w.behind().is_none());
    let insets = move || ChatAt::of(state).insets();
    let paused = computed(move || watch().is_some_and(|w| w.paused()));
    let p = visible.progress;
    let at_live = move || controls.seek.seconds() == 0;
    let chat = Presence::while_open(move || ChatAt::of(state).has_key());
    let under = computed(move || ChatAt::of(state) == ChatAt::Under);
    let sized = move |portrait: f32, wide: f32| match under.get_untracked() {
        true => portrait,
        false => wide,
    };
    let step = move |glyph, word: Word, id, transport| {
        let size = sized(l.step_key_portrait, l.step_key);
        picture_key(glyph, size, sized(l.step_icon_portrait, l.step_icon))
            .label(word)
            .test_id(id)
            .on_press(move || controls.send(transport))
    };
    let play = move || {
        let size = sized(l.play_key_portrait, l.play_key);
        let icon = sized(l.play_icon_portrait, l.play_icon);
        dynamic(move || {
            let (glyph, word, transport) = match paused.get() {
                true => ("play", strings::PLAY, Transport::Play),
                false => ("pause", strings::PAUSE, Transport::Pause),
            };
            view().map(|v| motion::enter(v, 0.0, 0.89)).child(
                picture_key(glyph, size, icon)
                    .label(word)
                    .test_id("play-pause")
                    .on_press(move || controls.send(transport)),
            )
        })
    };
    let transport = move || {
        view()
            .flex_row()
            .items_center()
            .gap(px(sized(l.transport_gap_portrait, l.transport_gap)))
            .pointer_events(PointerEvents::BoxNone)
            .child(step(
                "back-10",
                strings::BACK_10,
                "back-10",
                Transport::Back,
            ))
            .child(play())
            .child(
                step(
                    "forward-10",
                    strings::FORWARD_10,
                    "forward-10",
                    Transport::Forward,
                )
                .disabled(live)
                .opacity(move || if live() { l.disabled } else { 1.0 }),
            )
    };
    // The line is under the keys of the bottom row, whose touches end
    // where it begins.
    let row = move || px(insets().bottom.0 + l.hit);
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
                        // Half of the margin moves what is centered.
                        .mb(move || match under.get() {
                            true => px(l.transport_foot),
                            false => px(0.0),
                        })
                        .bind_scale(&p.interpolate(&[0.0, 0.84, 1.0], &[0.78, 1.016, 1.0]))
                        .pointer_events(PointerEvents::BoxNone)
                        // Made again as the phone turns: a key's size is
                        // its glass's and its glyph's too.
                        .child(dynamic(move || {
                            under.get();
                            untracked(transport)
                        })),
                ),
        )
        // The line and the corner keys stay clear of the home indicator,
        // the navigation bar and the camera housing.
        .child(
            seek::line(
                controls.seek,
                move || controls.touch(),
                move |transport| controls.send(transport),
            )
            .absolute()
            .left(move || px(insets().left.0))
            .right(move || px(insets().right.0))
            .bottom(move || px(insets().bottom.0))
            .bind_translate_y(&p.interpolate(&[0.0, 1.0], &[l.tile_inset, 0.0])),
        )
        .child(
            view()
                .absolute()
                .left(move || px(insets().left.0 + l.tile_inset))
                .bottom(row)
                .bind_translate_y(&p.interpolate(&[0.0, 1.0], &[l.tile_inset, 0.0]))
                .child(motion::crossfade(
                    at_live,
                    || view().test_id("at-live").child(live_tag(strings::AT_LIVE)),
                    move || to_live(controls),
                )),
        )
        .child(
            view()
                .absolute()
                .right(move || px(insets().right.0 + l.tile_inset))
                .bottom(row)
                .bind_translate_y(&p.interpolate(&[0.0, 1.0], &[l.tile_inset, 0.0]))
                .flex_row()
                .gap(px(l.picture_keys_gap))
                .child(when(
                    move || chat.mounted(),
                    move || chat.layer(chat_key(controls)),
                ))
                .child(volume_key(controls))
                .child(fullscreen_key(controls)),
        )
}

/// A small key in the picture's corner, its glyph and name as `face`
/// gives them. Its touches reach the touch target: half way to the key
/// beside it, and up, away from the line under it.
fn corner_key(
    controls: Controls,
    face: impl Fn() -> (&'static str, String) + 'static,
    active: impl Fn() -> bool + Copy + 'static,
    id: &'static str,
    press: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let l = &PHONE;
    let face = computed(face);
    let glyph = computed(move || face.get().0);
    let side = Points(l.picture_keys_gap / 2.0);
    dynamic(move || {
        let glyph = glyph.get();
        picture_key(glyph, l.tile_close, l.icon_small_key)
            .hit_slop(EdgeInsets {
                left: side,
                right: side,
                ..above(l.tile_close)
            })
            .label(move || face.get().1)
            .disabled(move || !controls.shown.get() || !active())
            .test_id(id)
            .on_press(move || {
                controls.touch();
                press();
            })
    })
}

/// Upright fullscreen has no room for a column. The key returns to the page for chat.
fn chat_key(controls: Controls) -> View {
    let l = &PHONE;
    let state = controls.state;
    let unread = move || state.chat_news();
    let name = move || match unread() {
        true => strings::spoken(&[strings::CHAT.get(), strings::NEW_MESSAGES.get()]),
        false => strings::CHAT.get().to_owned(),
    };
    view()
        .relative()
        .child(corner_key(
            controls,
            move || ("message", name()),
            move || ChatAt::of(state).has_key(),
            "watch-chat",
            move || state.set_side_chat(true),
        ))
        .child(motion::readout(unread, move || {
            dot(l.unread_dot)
                .absolute()
                .top(px(0.0))
                .right(px(0.0))
                .test_id("chat-unread")
        }))
}

/// 共享音量 opens the share's volume; the speaker is struck through while
/// the share is muted.
fn volume_key(controls: Controls) -> impl IntoElement {
    let state = controls.state;
    let glyph = move || match state.live.share_volume().muted {
        true => "speaker-off",
        false => "speaker",
    };
    corner_key(
        controls,
        move || (glyph(), strings::SHARE_VOLUME.get().to_owned()),
        || true,
        "share-volume",
        move || state.sheet.set(Some(Sheet::ShareVolume)),
    )
}

/// 全屏 over the picture, or 退出全屏 in fullscreen.
fn fullscreen_key(controls: Controls) -> impl IntoElement {
    let state = controls.state;
    let face = move || match state.fullscreen().is_some() {
        true => ("fullscreen-exit", strings::EXIT_FULLSCREEN),
        false => ("fullscreen", strings::FULLSCREEN),
    };
    corner_key(
        controls,
        move || {
            let (glyph, word) = face();
            (glyph, word.get().to_owned())
        },
        || true,
        "fullscreen",
        move || state.set_fullscreen(untracked(|| state.fullscreen()).is_none()),
    )
}

/// What a key `size` high adds above it to reach the touch target.
fn above(size: f32) -> EdgeInsets {
    EdgeInsets {
        top: Points((PHONE.touch - size).max(0.0)),
        ..EdgeInsets::default()
    }
}

/// How far behind live the watch plays, on a key that goes back to live.
/// While a finger is on the line, how far behind it would play.
fn to_live(controls: Controls) -> impl IntoElement {
    let l = &PHONE;
    let seconds = move || controls.seek.seconds();
    let spoken = move || {
        strings::spoken(&[
            strings::BACK_TO_LIVE.get(),
            &strings::behind_live(seconds()),
        ])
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
        .disabled(move || seconds() == 0)
        .hit_slop(above(l.chip))
        .tile_feedback()
        .on_press(move || controls.send(Transport::Live))
        .child(
            label(move || scrub::label(seconds()), l.emphasis)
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
        let watch = state.watch().filter(|_| watching);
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
                (view().test_id("screen-face")).child(avatar(
                    face,
                    l.float_avatar,
                    || false,
                    || None,
                ))
            })
            .children(line.map(|Line { state, size, ink }| {
                dynamic(move || {
                    let said = state.watch().and_then(|w| w.state.line());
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
    let sharer = state.watch().map(|w| w.sharer);
    sharer.map(|u| state.face(u)).unwrap_or_default()
}

fn fill<E: Styled>(e: E) -> E {
    e.absolute()
        .top(px(0.0))
        .bottom(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
}
