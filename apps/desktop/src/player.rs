//! The watched share's picture with its controls over it, wherever it
//! plays: in its tile on the stage, over the whole main window in 全屏,
//! and in the window of its own. The title is at its top left with 统计
//! 信息 under it, 停止观看 at its top right, and one bar at its foot, over
//! a shade that keeps the bar legible on any picture. The controls hide
//! by themselves.

use std::time::Duration;

use howl_ui::core::{Key, Playback, Transport, Volume};
use howl_ui::language::Word;
use howl_ui::live::core;
use howl_ui::media::Shows;
use howl_ui::motion::{self, Feedback};
use howl_ui::share::{self, Watch, scrub};
use howl_ui::stats;
use howl_ui::task::owned;
use howl_ui::theme::{self, colors};
use howl_ui::{scene, strings};
use nsh_base::SliderValue;
use nsh_core::element::desktop::{WindowRef, current_window};
use nsh_core::keymap::{OverFocused, When};
use nsh_core::platform::InputModality;
use nsh_core::prelude::*;
use nsh_core::{Checked, TouchEvent, TouchPhase};

use crate::awake::hold_display;
use crate::controls::{self, Rail};
use crate::parts::{
    Typeset, avatar, blank, face_of, live_tag, screen, seen, tip, tip_of, width_of,
};
use crate::picture::{chip, picture_button, picture_icon, picture_key, picture_menu, plate};
use crate::popup::{ActionMenu, action_menu};
use crate::state::State;
use crate::{call, chat, volume};

/// Where the picture plays.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Its tile on the stage.
    Stage,
    /// The whole main window.
    Full,
    /// The share's own window, in 全屏 or not.
    Window,
}

/// What the bar's left end has beside 播放 and where the share plays. Each
/// has what the one before it has.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Room {
    Least,
    /// The share's mute key. M mutes without it.
    Mute,
    /// The 10 s keys and the words 回到直播. The line above goes back too.
    Steps,
    /// The share's level.
    Level,
}

/// The controls of one picture, and what keeps them in view.
#[derive(Clone, Copy)]
struct Controls {
    state: State,
    place: Place,
    /// The pointer moved over the picture within `DURATION_CONTROLS`, or
    /// one of its keys was pressed.
    moved: Signal<bool>,
    /// Counts what sets `moved`: each starts the wait anew.
    moves: Signal<u64>,
    /// The pointer is on the bar or on 停止观看.
    over: Signal<bool>,
    /// A press that began on the bar is down, wherever the pointer is now.
    pressed: Signal<bool>,
    /// The keyboard has the focus on a control.
    keyed: Signal<bool>,
    /// 更多 is open.
    menu: Signal<bool>,
    /// The user moves the progress line's thumb.
    seeking: Signal<bool>,
    /// The seconds behind live the thumb is at while it moves, and after
    /// that until the core plays there.
    target: Signal<Option<u32>>,
    /// The picture's size, by which the bar gives way.
    size: Signal<Size<Points>>,
}

impl Controls {
    /// They show for a while as the picture comes, so the user sees what
    /// there is.
    fn new(state: State, place: Place) -> Self {
        let c = Self {
            state,
            place,
            moved: signal(true),
            moves: signal(0),
            over: signal(false),
            pressed: signal(false),
            keyed: signal(false),
            menu: signal(false),
            seeking: signal(false),
            target: signal(None),
            size: signal(size(px(0.0), px(0.0))),
        };
        effect(move || {
            c.moves.get();
            // The next run ends this one's wait.
            owned(async move {
                timer(Duration::from_millis(theme::DURATION_CONTROLS as u64)).await;
                c.moved.set(false);
            });
        });
        c
    }

    fn touch(self) {
        self.moved.set(true);
        self.moves.update(|n| *n += 1);
    }

    fn left(self) {
        self.moved.set(false);
        self.over.set(false);
    }

    fn watch(self) -> Option<Watch> {
        match self.place {
            Place::Window => self.state.watch_anywhere(),
            Place::Stage | Place::Full => self.state.live.watch(),
        }
    }

    fn paused(self) -> bool {
        self.watch().is_some_and(|w| w.paused())
    }

    fn live(self) -> bool {
        self.watch().is_none_or(|w| w.behind().is_none())
    }

    /// The seconds behind live it plays.
    fn behind(self) -> u32 {
        match self.watch().map(|w| w.playback) {
            Some(Playback::Behind { seconds, .. }) => seconds,
            _ => 0,
        }
    }

    /// The seconds behind live to show: where the user takes it, or where
    /// it plays.
    fn seconds(self) -> u32 {
        self.target.get().unwrap_or_else(|| self.behind())
    }

    fn shown(self) -> bool {
        self.moved.get()
            || self.over.get()
            || self.pressed.get()
            || self.keyed.get()
            || self.menu.get()
            || self.paused()
    }

    fn send(self, transport: Transport) {
        self.touch();
        let servers = self.state.live.servers.get_untracked();
        if let Some((server, _)) = share::watch_away(&servers, None) {
            core(|c| c.transport(server, transport));
        }
    }

    fn play_or_pause(self) {
        self.send(if untracked(|| self.paused()) {
            Transport::Play
        } else {
            Transport::Pause
        });
    }

    fn mute(self) {
        self.touch();
        let volume = untracked(|| self.state.live.share_volume());
        core(|c| {
            c.set_share_volume(Volume {
                muted: !volume.muted,
                ..volume
            })
        });
    }

    /// What the bar has room for, by the parts `playing` and `going` have
    /// where it is. Live it is as while behind, so no key moves as the
    /// watch goes back.
    fn room(self) -> Room {
        let row = self.size.with(|s| s.width.0) - 2.0 * theme::SPACE_7;
        let room = if self.has_call() {
            // The call's keys stay in the middle.
            let call = 2.0 * theme::WATCH_KEY + theme::SPACE_4;
            theme::half(row - call) - theme::SPACE_4
        } else {
            let going = match self.place {
                Place::Stage | Place::Full => keys_wide(3),
                Place::Window => keys_wide(4),
            };
            let stop = if self.stop_on_bar() {
                theme::SPACE_2 + theme::HEADER_KEY
            } else {
                0.0
            };
            row - theme::SPACE_4 - going - stop
        };
        let time = time();
        let words = theme::SPACE_4 + width_of(theme::FONT_CONTROL, strings::BACK_TO_LIVE.get());
        let steps = keys_wide(4) + theme::SPACE_2 + time + words;
        [
            (steps + LEVEL_WIDTH, Room::Level),
            (steps, Room::Steps),
            (keys_wide(2) + theme::SPACE_2 + time, Room::Mute),
        ]
        .into_iter()
        .find_map(|(least, has)| (least <= room).then_some(has))
        .unwrap_or(Room::Least)
    }

    /// The call's keys are on the bar.
    fn has_call(self) -> bool {
        self.place == Place::Full && self.state.call_here()
    }

    /// 停止观看 is on the bar: the picture is too low for a key of its own
    /// at the top.
    fn stop_on_bar(self) -> bool {
        self.place != Place::Full && self.low()
    }

    /// The picture is too low for a line of controls over the bar's.
    fn low(self) -> bool {
        self.size.with(|s| s.height.0 < theme::WATCH_LOW)
    }
}

/// The width of `n` keys on the bar.
fn keys_wide(n: u8) -> f32 {
    f32::from(n) * (theme::WATCH_KEY + theme::SPACE_2) - theme::SPACE_2
}

/// The width of the time on the key that goes back to live.
fn time() -> f32 {
    2.0 * theme::SPACE_6 + width_of(theme::FONT_CONTROL, &scrub::label(0))
}

/// The least size of the share's own window: as wide as the bar with
/// `Room::Least`, and 16:9, which is not `low`.
pub fn least_window() -> Size<Points> {
    let playing = keys_wide(1) + theme::SPACE_2 + time();
    let width = 2.0 * theme::SPACE_7 + playing + theme::SPACE_4 + keys_wide(4);
    size(px(width), px(theme::widescreen_height(width)))
}

/// The picture at `place`, with its controls and keys. It fills the view
/// it is in.
pub fn player(state: State, place: Place) -> View {
    let c = Controls::new(state, place);
    let window = current_window();
    keys(c, window.clone());
    let hides = move || state.full() && !c.shown();
    let titled = move || (place != Place::Window || state.full()) && !c.low();
    let visible = motion::Presence::while_open(move || c.shown());
    let slide = move |v: View, offset| {
        v.bind_translate_y(&visible.progress.interpolate(&[0.0, 1.0], &[offset, 0.0]))
    };
    // Only crossing a threshold changes the controls. Continuous resizing follows the pointer.
    motion::arrange_on(move || (c.room(), c.low(), c.has_call(), titled()));
    let controls = element_ref();
    let by_keyboard = || untracked(input_modality).is_some_and(|by| by == InputModality::Keyboard);
    controls.on_focus_in(move || c.keyed.set(by_keyboard()));
    controls.on_focus_out(move || c.keyed.set(false));
    view()
        .relative()
        .overflow_hidden()
        .text_color(move || colors().media_text)
        .cursor(move || if hides() { Cursor::None } else { Cursor::Auto })
        .on_layout(move |b: &Bounds<Points>| c.size.set(b.size))
        .on_mouse_enter(move |_: &MouseEvent| c.touch())
        .on_mouse_move(move |_: &MouseEvent| c.touch())
        .on_mouse_leave(move |_: &MouseEvent| c.left())
        .test_id("player")
        .child(picture(c, window).flex_1())
        .child(motion::readout(
            move || state.stats.get() && overlay(state).is_some(),
            move || {
                let under = theme::SPACE_6 + theme::SMALL_KEY + theme::SPACE_2 + theme::SPACE_4;
                plate(state, move || {
                    overlay(state).unwrap_or_else(|| stats::watched(None, &Default::default()))
                })
                .top(move || px(if titled() { under } else { theme::SPACE_6 }))
            },
        ))
        .child(
            // Out of sight they keep the keyboard's focus and a screen
            // reader's way to them, and leave the pointer to the picture,
            // whose move brings them back.
            view()
                .absolute()
                .inset_0()
                .element_ref(&controls)
                .opacity(move || if c.shown() { 1.0_f32 } else { 0.0 })
                .transition_opacity()
                .duration(|| motion::duration(theme::DURATION_RELEASE))
                .pointer_events(move || {
                    if c.shown() {
                        PointerEvents::BoxNone
                    } else {
                        PointerEvents::None
                    }
                })
                // Tab from a key the pointer gave the focus moves within
                // the controls, which brings no focus in.
                .on_key_down(move |e: &KeyEvent| {
                    if &*e.key == "Tab" {
                        c.keyed.set(true);
                    }
                })
                .test_id("watch-controls")
                .child(when(titled, move || {
                    motion::enter(title(c), -theme::SPACE_2, 1.0)
                }))
                .child(when(
                    move || place != Place::Full && !c.low(),
                    move || {
                        view()
                            .absolute()
                            .top(px(theme::SPACE_6))
                            .right(px(theme::SPACE_6))
                            .map(move |v| slide(v, -theme::SPACE_4))
                            .on_mouse_enter(move |_: &MouseEvent| c.over.set(true))
                            .on_mouse_leave(move |_: &MouseEvent| c.over.set(false))
                            .child(
                                motion::enter(view(), 0.0, 1.0)
                                    .child(stop(c).bg(move || colors().fill_on_picture)),
                            )
                    },
                ))
                .child(slide(foot(c), theme::SPACE_4)),
        )
}

/// 统计信息's numbers of the watch, on whatever server it is.
fn overlay(state: State) -> Option<stats::Overlay> {
    let server = (state.live.servers).with(|all| share::watch_away(all, None).map(|(k, _)| k));
    server.map(|k| state.live.watch_overlay(k))
}

/// The picture's keys, for the window it is in: Space plays or pauses, M
/// mutes the share, F takes it into 全屏 and back, and Escape leaves
/// that. A field with the focus keeps them, a control the keyboard
/// focused keeps Space, and an open popover or list takes Escape first.
/// One that is a hotkey too does nothing here, and presses no control a
/// click gave the focus: the user means the hotkey.
fn keys(c: Controls, window: WindowRef) {
    let state = c.state;
    let keys = || KeyOptions {
        when: When::NotEditing,
        ..KeyOptions::default()
    };
    let play = KeyOptions {
        // After a click on another key, Space is still the picture's.
        over_focused: OverFocused::Pointer,
        ..keys()
    };
    let bind = |key: PictureKey, options, act: Box<dyn Fn()>| {
        on_key_with(key.stroke, options, move |_| {
            if untracked(|| key.acts(state)) {
                act();
            }
        });
    };
    bind(PLAY_KEY, play, Box::new(move || c.play_or_pause()));
    bind(MUTE_KEY, keys(), Box::new(move || c.mute()));
    let full = move || state.full_screen.toggle(&window);
    bind(FULL_KEY, keys(), Box::new(full));
    effect(move || {
        if state.full() {
            on_key_with("escape", keys(), move |_| state.full_screen.leave());
        }
    });
}

/// A key of the keyboard the picture has a use for.
#[derive(Clone, Copy)]
struct PictureKey {
    stroke: &'static str,
    /// The same key as hotkeys name it: by its place on the US layout.
    key: Key,
}

impl PictureKey {
    const fn new(stroke: &'static str, usage: u16) -> Self {
        let key = Key::from_usage(usage).unwrap();
        Self { stroke, key }
    }

    /// It is no hotkey of the user's.
    fn acts(self, state: State) -> bool {
        let settings = state.live.settings;
        settings.with(|s| !scene::is_hotkey(s.as_ref(), self.key))
    }
}

const PLAY_KEY: PictureKey = PictureKey::new("space", 0x2C);
const MUTE_KEY: PictureKey = PictureKey::new("m", 0x10);
const FULL_KEY: PictureKey = PictureKey::new("f", 0x09);

/// The watch's picture, and over it the line that says why there is none.
/// A double click takes it into 全屏 and back.
fn picture(c: Controls, window: WindowRef) -> View {
    let state = c.state;
    let line = move || c.watch().and_then(|w| w.state.line());
    let visible = seen();
    hold_display(move || visible() && c.watch().is_some_and(|w| w.plays()));
    view()
        .relative()
        .overflow_hidden()
        .child(
            view()
                .size_full()
                .accessible(true)
                .role(AccessibilityRole::Image)
                .label(move || c.watch().map(|w| w.label()).unwrap_or_default())
                .test_id("share-view")
                // The pointer's alone: 全屏 has its key for the rest.
                .focusable(false)
                .on_press(move |e: &PressEvent| {
                    // The chat's field gives up the keys, as it does to a
                    // press anywhere else.
                    dismiss_keyboard();
                    // A finger has no pointer to move over the picture.
                    c.touch();
                    if e.clicks == 2 {
                        state.full_screen.toggle(&window);
                    }
                })
                .child(screen(Shows::Watch)),
        )
        .child(dynamic(move || {
            line().map(|line| {
                view()
                    .absolute()
                    .inset_0()
                    .items_center()
                    .justify_center()
                    .pointer_events(PointerEvents::None)
                    .accessibility_elements_hidden(true)
                    .child(
                        text(line)
                            .font(theme::FONT_BODY)
                            .text_color(move || colors().media_text),
                    )
            })
        }))
}

/// Whose share it is and what it shows, at the top left.
fn title(c: Controls) -> View {
    let face = move || {
        // Of the watch's own server: the share's window stays while the
        // main one shows another.
        c.state.live.servers.with(|all| {
            let (server, w) = share::watch_away(all, None)?;
            let room = all.iter().find(|s| s.key == server)?.room.as_ref()?;
            room.members.iter().find(|m| m.id == w.shows).map(face_of)
        })
    };
    let shown = computed(move || face().is_some());
    view()
        .absolute()
        .top(px(theme::SPACE_6))
        .left(px(theme::SPACE_6))
        // Clear of 停止观看 at the other end.
        .right(px(theme::SPACE_6 + theme::HEADER_KEY + theme::SPACE_4))
        .items_start()
        .pointer_events(PointerEvents::None)
        .child(
            chip(
                view()
                    .min_w(px(0.0))
                    .flex_shrink(1.0)
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_4))
                    .child(when(
                        move || shown.get(),
                        move || {
                            view().accessibility_elements_hidden(true).child(avatar(
                                move || face().unwrap_or_else(blank),
                                theme::AVATAR_MEMBER,
                                || false,
                            ))
                        },
                    ))
                    .child(
                        text(move || c.watch().map(|w| w.title()).unwrap_or_default())
                            .font(theme::FONT_BODY_STRONG)
                            .text_color(move || colors().media_text)
                            .one_line()
                            .role(AccessibilityRole::Header),
                    ),
            )
            .max_w(relative(1.0)),
        )
}

/// 停止观看.
fn stop(c: Controls) -> View {
    picture_key(|| "x", || strings::STOP_WATCHING, theme::HEADER_KEY)
        .tooltip(tip(strings::STOP_WATCHING))
        .test_id("stop-watching")
        .on_press(move || c.state.stop_watching())
}

/// The bar on its shade. The shade is the picture's to the pointer.
fn foot(c: Controls) -> View {
    view()
        .absolute()
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .pt(move || px(if c.low() { 0.0 } else { theme::WATCH_SHADE }))
        .bg_linear_to_b()
        .gradient_from(move || colors().clear)
        .gradient_to(move || colors().shade_media)
        .pointer_events(PointerEvents::BoxNone)
        .child(
            view()
                .px(px(theme::SPACE_7))
                .pb(px(theme::SPACE_4))
                .on_mouse_enter(move |_: &MouseEvent| c.over.set(true))
                .on_mouse_leave(move |_: &MouseEvent| c.over.set(false))
                // A slider says nothing of a press that has not moved it.
                .on_touch(move |e: &TouchEvent| match e.phase {
                    TouchPhase::Start => c.pressed.set(true),
                    TouchPhase::Move => {}
                    TouchPhase::End | TouchPhase::Cancel => c.pressed.set(false),
                })
                .test_id("watch-bar")
                .child(line(c))
                .child(
                    view()
                        .h(px(theme::WATCH_ROW))
                        .flex_row()
                        .items_center()
                        .gap(px(theme::SPACE_4))
                        .child(playing(c))
                        .child(when(
                            move || c.has_call(),
                            move || {
                                view()
                                    .flex_none()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(theme::SPACE_4))
                                    .child(call::mic_key(c.state, call::on_picture()))
                                    .child(call::sound_key(c.state, call::on_picture()))
                            },
                        ))
                        .child(going(c)),
                ),
        )
}

/// The last minute of the share, live at its right end, with a thumb where
/// it plays. What is not kept is faint, and the thumb stops there. A move
/// asks the core once, as it ends.
fn line(c: Controls) -> impl IntoElement {
    // The core rounds the place up and the reach down, so the place may be
    // the farther of the two. The line keeps its ends under a moving thumb.
    let reach = signal(0);
    effect(move || {
        if !c.seeking.get() {
            let kept = c.watch().map_or(0, |w| w.reach);
            reach.set(kept.max(c.behind()));
        }
    });
    // After a move the thumb stays where the user left it until the core
    // says where it plays. Of a place it is at already it says nothing.
    let playback = computed(move || c.watch().map(|w| w.playback));
    effect(move || {
        playback.get();
        if !c.seeking.get_untracked() {
            c.target.set(None);
        }
    });
    effect(move || {
        if !c.seeking.get() && c.target.get().is_some() {
            owned(async move {
                timer(ANSWER).await;
                c.target.set(None);
            });
        }
    });
    let seek = move |seconds: u32| {
        c.target.set(Some(seconds));
        c.seeking.set(false);
        c.send(Transport::To(seconds));
    };
    let lost = move || scrub::fraction(reach.get()) as f32;
    let seconds = |v: f64| (-v).round() as u32;
    view()
        .h(px(theme::SLIDER))
        .flex_row()
        .items_center()
        .child(
            view()
                .w(move || relative(lost()))
                .h(px(theme::SLIDER))
                .justify_center()
                .focusable(false)
                .accessibility_elements_hidden(true)
                .on_press(move || seek(reach.get_untracked()))
                .test_id("watch-lost")
                .child(
                    view()
                        .h(px(theme::TRACK))
                        .rounded_full()
                        .opacity(0.5)
                        .bg(move || colors().fill_media),
                ),
        )
        .child(
            view().flex_1().min_w(px(0.0)).test_id("watch-line").child(
                controls::slider(
                    || strings::WATCH_PLACE.get().to_owned(),
                    ON_PICTURE,
                    (0.0, 0.0, 1.0),
                    move || -f64::from(c.seconds()),
                    move |v| {
                        c.seeking.set(true);
                        c.target.set(Some(seconds(v)));
                    },
                )
                .min(move || -f64::from(reach.get()))
                .on_change_end(move |v: &SliderValue| seek(seconds(v.end()))),
            ),
        )
}

/// How long the thumb waits for the core to play where the user left it.
const ANSWER: Duration = Duration::from_millis(500);

/// The bar's left end: where the share plays and how loud.
fn playing(c: Controls) -> impl IntoElement {
    let paused = move || c.paused();
    let play_label = move || {
        if paused() {
            strings::PLAY
        } else {
            strings::PAUSE
        }
    };
    let step = move |glyph, label, id, transport| {
        bar_key(move || glyph, move || label, None, id).on_press(move || c.send(transport))
    };
    view()
        // As wide as `going`, so what is between them is in the middle.
        // Too many keys would run past its end, over those: `room` says
        // which it has.
        .flex_1()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_2))
        .child(
            picture_button(play_label, theme::WATCH_KEY)
                .child(motion::crossfade(
                    paused,
                    || picture_icon("play"),
                    || picture_icon("pause"),
                ))
                .tooltip(bar_hint(play_label, Some((c.state, PLAY_KEY))))
                .test_id("play-pause")
                .on_press(move || c.play_or_pause()),
        )
        .child(when(
            move || c.room() >= Room::Steps,
            move || {
                view()
                    .flex_none()
                    .flex_row()
                    .gap(px(theme::SPACE_2))
                    .map(|v| motion::enter(v, 0.0, 1.0))
                    .child(step(
                        "back-10",
                        strings::BACK_10,
                        "back-10",
                        Transport::Back,
                    ))
                    .child(
                        step(
                            "forward-10",
                            strings::FORWARD_10,
                            "forward-10",
                            Transport::Forward,
                        )
                        .disabled(move || c.live())
                        .opacity(move || if c.live() { 0.45_f32 } else { 1.0 }),
                    )
            },
        ))
        .child(when(
            move || c.room() >= Room::Mute,
            move || motion::enter(sound(c), 0.0, 1.0),
        ))
        .child(motion::crossfade(
            move || c.seconds() == 0,
            || view().test_id("at-live").child(live_tag()),
            move || to_live(c),
        ))
}

const LEVEL_WIDTH: f32 =
    theme::SPACE_2 + theme::SPACE_4 + theme::WATCH_LEVEL + theme::SPACE_4 + theme::SPACE_5;

/// The share's mute key, and its level beside it where there is room.
fn sound(c: Controls) -> View {
    let level = motion::Presence::while_open(move || c.room() >= Room::Level);
    let now = move || c.state.live.share_volume();
    let muted = move || now().muted;
    let set = move |v: Volume| {
        core(|k| k.set_share_volume(v));
    };
    view()
        .flex_none()
        .flex_row()
        .items_center()
        .child(
            bar_key(
                move || if muted() { "speaker-off" } else { "speaker" },
                move || {
                    if muted() {
                        strings::UNMUTE_SHARE
                    } else {
                        strings::MUTE_SHARE
                    }
                },
                Some((c.state, MUTE_KEY)),
                "share-mute",
            )
            .on_press(move || c.mute()),
        )
        .child(
            // As high as the keys: the tick at 0 dB and the focus ring
            // reach past the slider.
            view()
                .test_id("level-clip")
                .overflow_hidden()
                .h(px(theme::WATCH_KEY))
                .justify_center()
                .w(move || px(if level.is_open() { LEVEL_WIDTH } else { 0.0 }))
                .child(when(
                    move || level.mounted(),
                    move || {
                        level
                            .layer(view())
                            .w(px(LEVEL_WIDTH))
                            .pl(px(theme::SPACE_2))
                            .pr(px(theme::SPACE_5))
                            .bind_translate_x(
                                &level
                                    .progress
                                    .interpolate(&[0.0, 1.0], &[-theme::SPACE_4, 0.0]),
                            )
                            .tooltip(tip(move || {
                                strings::dotted(&[
                                    strings::SHARE_VOLUME.get(),
                                    &scene::db_label(now().db),
                                ])
                            }))
                            .child(volume::level(
                                || strings::SHARE_VOLUME.get().to_owned(),
                                theme::WATCH_LEVEL,
                                ON_PICTURE,
                                // Silent while muted, so the level says so.
                                now,
                                // Moving it asks to hear the share.
                                move |v| set(Volume { muted: false, ..v }),
                            ))
                    },
                )),
        )
}

/// How far behind live it plays, on a key that goes back to live.
fn to_live(c: Controls) -> impl IntoElement {
    let behind = move || scrub::label(c.seconds());
    let spoken = move || {
        strings::spoken(&[
            strings::BACK_TO_LIVE.get(),
            &strings::behind_live(c.seconds()),
        ])
    };
    view()
        .h(px(theme::HIT_MIN))
        .px(px(theme::SPACE_6))
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_4))
        .rounded_full()
        .bg(move || colors().fill_media)
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(spoken)
        .test_id("to-live")
        .disabled(move || c.seconds() == 0)
        .on_press(move || c.send(Transport::Live))
        .child(
            text(behind)
                .font(theme::FONT_CONTROL)
                .tabular_nums()
                .text_color(move || colors().media_text)
                .accessibility_elements_hidden(true),
        )
        .child(when(
            move || c.room() >= Room::Steps,
            || {
                text(strings::BACK_TO_LIVE)
                    .font(theme::FONT_CONTROL)
                    .text_color(move || colors().media_text)
                    .accessibility_elements_hidden(true)
            },
        ))
}

/// The bar's right end: what the picture may show and where it goes.
fn going(c: Controls) -> impl IntoElement {
    let state = c.state;
    let full = move || state.full();
    let window = current_window();
    let on_top = move || state.on_top.get();
    let row = view()
        .flex_1()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(theme::SPACE_2))
        .child(action_menu(
            ActionMenu::Player,
            c.menu,
            bar_key(|| "ellipsis", || strings::MORE, None, "more"),
            move || picture_menu(state, true),
        ));
    let row = match c.place {
        Place::Stage => row.child(
            bar_key(|| "pop-out", || strings::POP_OUT, None, "pop-out")
                .on_press(move || state.popped.set(true)),
        ),
        Place::Full => row.child(chat::toggles(
            state,
            bar_key(|| "message", chat::toggle_word(state), None, "chat-toggle").bg(move || {
                if state.chat_open.get() {
                    colors().fill_media
                } else {
                    colors().clear
                }
            }),
        )),
        Place::Window => row
            .child(
                bar_key(
                    move || if on_top() { "pin-fill" } else { "pin" },
                    || strings::ON_TOP,
                    None,
                    "on-top",
                )
                .bg(move || {
                    if on_top() {
                        colors().fill_media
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
                bar_key(|| "pop-in", || strings::POP_IN, None, "pop-in-window")
                    .on_press(move || state.popped.set(false)),
            ),
    };
    row.child(
        bar_key(
            move || {
                if full() {
                    "fullscreen-exit"
                } else {
                    "fullscreen"
                }
            },
            move || {
                if full() {
                    strings::EXIT_FULLSCREEN
                } else {
                    strings::FULLSCREEN
                }
            },
            Some((c.state, FULL_KEY)),
            "fullscreen-key",
        )
        .on_press(move || state.full_screen.toggle(&window)),
    )
    .child(when(
        move || c.stop_on_bar(),
        move || motion::enter(view().flex_none(), 0.0, 1.0).child(stop(c)),
    ))
}

/// The level's colors on the picture's shade, in every theme.
const ON_PICTURE: Rail = Rail {
    rest: || colors().fill_media,
    run: || colors().media_text,
};

/// A key of the bar; its tooltip names the key on the keyboard that does
/// the same, while it does.
fn bar_key(
    glyph: impl Fn() -> &'static str + 'static,
    label: impl Fn() -> Word + Copy + 'static,
    keyboard: Option<(State, PictureKey)>,
    id: &'static str,
) -> View {
    picture_key(glyph, label, theme::WATCH_KEY)
        .tooltip(bar_hint(label, keyboard))
        .test_id(id)
}

fn bar_hint(
    label: impl Fn() -> Word + Copy + 'static,
    keyboard: Option<(State, PictureKey)>,
) -> AnyElement {
    match keyboard {
        None => tip(move || label().get()),
        Some((state, k)) => tip_of(
            view()
                .flex_row()
                .gap(px(theme::SPACE_4))
                .child(
                    text(move || label().get())
                        .font(theme::FONT_META)
                        .text_color(move || colors().text_primary),
                )
                .child(when(
                    move || k.acts(state),
                    move || {
                        text(key_label(k.stroke))
                            .font(theme::FONT_META)
                            .text_color(move || colors().text_tertiary)
                    },
                )),
        ),
    }
}
