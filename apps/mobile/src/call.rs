//! The room page's call bar at its bottom: a grab handle over four equal
//! keys, the mic, the sound, 共享屏幕 and 离开语音. The bar follows a pull;
//! pulling it up, or a tap on the handle, shows 降噪, 回声消除 and the
//! devices under the keys; pulling it down hides them. 按键说话 talks while
//! the mic key is held.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use howl_ui::core::{ShareBitrate, ShareFps, ShareProblem, ShareSource};
use howl_ui::live::core;
use howl_ui::motion::{self, Feedback};
use howl_ui::scene::{Leave, MicButton, shows_talk_button};
use howl_ui::share::{self, PhoneShare};
use howl_ui::strings;
use howl_ui::task::{outlive, owned};
use howl_ui::theme::{self, PHONE, colors, half};
use nsh_base::MenuButtonItem;
use nsh_core::platform::Lifecycle;
use nsh_core::prelude::*;
use nsh_core::{Checked, LayoutCurve, LayoutTransition, TouchEvent, TouchPhase};

use crate::gesture;
use crate::look::{floating, icon, ios, reach, styled};
use crate::parts::menu_key;
use crate::state::{Panel, Setting, Side, State};

// A press follows the platform sheet curve. A drag keeps the release spring.
fn panel_transition(dragged: bool) -> LayoutTransition {
    let l = &PHONE;
    if dragged {
        LayoutTransition::spring(gesture::release_spring(0.0, false))
    } else if ios() {
        LayoutTransition::new(LayoutCurve::bezier(0.32, 0.72, 0.0, 1.0), l.panel_slide)
    } else {
        LayoutTransition::new(
            LayoutCurve::bezier(0.05, 0.7, 0.1, 1.0),
            l.material_panel_slide,
        )
    }
}

pub fn bar(state: State) -> impl IntoElement {
    when(
        move || {
            crate::dock::room_foot(state) == Some(crate::dock::Foot::Call)
                && keyboard_height().0 == 0.0
        },
        move || visible_bar(state),
    )
}

#[derive(Clone, Copy, PartialEq)]
enum BarPhase {
    Idle,
    Dragging,
    Released(f32),
    Sliding(f32),
    Restoring,
}

// A keyboard or the end of a call can remove the bar mid-gesture.
// The drag values must share the lifetime of the tasks that reset them.
fn visible_bar(state: State) -> View {
    let l = &PHONE;
    let open = move || state.panel.get() != Panel::Down;
    let at = element_ref();
    let travel = computed(move || l.panel_top + crate::voice::height(state));
    // A second tap reverses the slide with the same duration. It still
    // needs its own wait before the bottom clip can come off.
    let phase = signal_with(BarPhase::Idle, SignalEquals::Never);
    let panel = motion::Presence::while_open(move || {
        open() || matches!(phase.get(), BarPhase::Dragging | BarPhase::Released(_))
    });
    let slide = move |to, dragged| {
        haptic(Haptic::Selection);
        if reduce_motion() {
            phase.set(BarPhase::Restoring);
        } else {
            let transition = panel_transition(dragged);
            phase.set(BarPhase::Sliding(transition.run_ms()));
            at.animate_layout(transition);
        }
        state.panel.set(to);
    };
    // The layout transition has no completion callback. A new gesture
    // cancels this effect's wait for the current transition.
    effect(move || match phase.get() {
        BarPhase::Sliding(ms) => {
            owned(async move {
                next_frame().await;
                timer(Duration::from_secs_f32(ms / 1000.0)).await;
                phase.set(BarPhase::Restoring);
            });
        }
        BarPhase::Restoring => {
            // UIKit can remove a parent's clip before resizing its glass.
            // Commit the resting bounds first, then reveal the shadow.
            owned(async move {
                next_frame().await;
                phase.set(BarPhase::Idle);
            });
        }
        _ => {}
    });
    // The drag moves `lift` natively: the bar follows the finger toward
    // the other state as far as the panel reaches, and the other way, or
    // further, with resistance.
    let lift = animated_value(0.0);
    let range = move || {
        let travel = travel.get();
        if open() {
            (0.0, travel)
        } else {
            (-travel, 0.0)
        }
    };
    let (lo, span) = (animated_value(0.0), animated_value(1.0));
    effect(move || {
        let (min, max) = range();
        let (a, b) = gesture::limits(min, max);
        lo.set(a);
        span.set(b);
    });
    let shown = gesture::band(&lift, &lo, &span);
    let pulled = move |e: &PanEvent| {
        let dy = e.value_y.unwrap_or(0.0);
        let opened = untracked(open);
        let (toward, speed) = if opened {
            (dy, e.velocity_y)
        } else {
            (-dy, -e.velocity_y)
        };
        if e.cancelled || !gesture::commits(toward, speed, l.panel_pull) {
            let end = gesture::release(&lift, 0.0, e.velocity_y);
            owned(async move {
                if end.await && phase.get_untracked() == BarPhase::Dragging {
                    phase.set(BarPhase::Restoring);
                }
            });
            return;
        }
        let (min, max) = untracked(range);
        // Transfer the native translation to layout without moving the handle.
        phase.set(BarPhase::Released(gesture::banded(dy, min, max)));
        lift.set(0.0);
        let to = if opened { Panel::Down } else { Panel::Open };
        owned(async move {
            next_frame().await;
            if matches!(phase.get_untracked(), BarPhase::Released(_)) {
                slide(to, true);
            }
        });
    };
    let radius = styled(l.call_bar_radius, l.material_call_bar_radius);
    let height = move || {
        let rest = crate::dock::call_bar() + if open() { travel.get() } else { 0.0 };
        px(match phase.get() {
            BarPhase::Released(offset) => (rest - offset).max(0.0),
            _ => rest,
        })
    };
    // UIKit resizes its glass before the content reaches its new frame.
    // Keep a continuous backdrop under the outgoing controls.
    let surface = move || match phase.get() {
        BarPhase::Idle | BarPhase::Restoring => height(),
        _ => px(crate::dock::call_bar() + travel.get()).max(height()),
    };
    let content = view()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .h(surface)
        .rounded(px(radius))
        .overflow_hidden()
        .child(handle(state, move |to| slide(to, false)))
        .child(
            view()
                .flex_none()
                .h(px(l.call_keys))
                .px(px(l.call_keys_x))
                .flex_row()
                .items_center()
                .justify_between()
                .child(mic(state))
                .child(sound(state))
                .child(share(state))
                .child(leave(state)),
        )
        .child(when(
            move || panel.mounted(),
            move || {
                panel
                    .fade(view())
                    .flex_none()
                    .pointer_events(move || {
                        if open() {
                            PointerEvents::Auto
                        } else {
                            PointerEvents::None
                        }
                    })
                    .accessibility_elements_hidden(move || !open())
                    .mt(px(l.panel_top))
                    .mx(px(l.panel_x))
                    .rounded(px(l.group_radius))
                    .overflow_hidden()
                    .bg(|| styled(colors().fill_key, colors().surface_card))
                    .child(crate::voice::page(state))
            },
        ));
    view()
        .absolute()
        .left(px(styled(l.dock_x, l.material_dock_x)))
        .right(px(styled(l.dock_x, l.material_dock_x)))
        .bottom(|| px(crate::dock::bottom()))
        .top(px(0.0))
        .rounded_b(px(radius))
        .style_with(move |s| {
            if phase.get() == BarPhase::Idle {
                s
            } else {
                s.overflow_hidden()
            }
        })
        .test_id("call-clip")
        .pointer_events(PointerEvents::BoxNone)
        .child(
            view()
                .absolute()
                .left(px(0.0))
                .right(px(0.0))
                .bottom(px(0.0))
                .h(height)
                .element_ref(&at)
                .role(AccessibilityRole::Group)
                .label(strings::CALL)
                .test_id("call")
                .pan_activation(PanActivation::default())
                .pan_values(None, Some(&lift))
                .bind_translate_y(&shown)
                .on_pan_start(move |_: &PanEvent| phase.set(BarPhase::Dragging))
                .on_pan_end(pulled)
                .child(floating(
                    view()
                        .test_id("call-surface")
                        .absolute()
                        .left(px(0.0))
                        .right(px(0.0))
                        .top(px(0.0))
                        .h(surface)
                        .rounded(px(radius))
                        .pointer_events(PointerEvents::None),
                ))
                .child(content),
        )
}

/// The grab handle: a tap shows or hides the audio settings.
fn handle(state: State, slide: impl Fn(Panel) + 'static) -> impl IntoElement {
    let l = &PHONE;
    let open = move || state.panel.get() != Panel::Down;
    view()
        .flex_none()
        .self_center()
        .w(px(l.call_handle_area))
        .h(px(styled(l.call_handle, l.material_call_handle)))
        .hit_slop(reach(styled(l.call_handle, l.material_call_handle)))
        .items_center()
        .justify_center()
        .role(AccessibilityRole::Button)
        .label(strings::AUDIO_SETTINGS)
        .accessibility_state(move || AccessibilityState {
            expanded: Some(open()),
            ..AccessibilityState::default()
        })
        .test_id("call-handle")
        .group()
        .focus_ring()
        .on_press(move || {
            let to = if untracked(open) {
                Panel::Down
            } else {
                Panel::Open
            };
            slide(to);
        })
        .child(
            view()
                .w(px(styled(
                    l.call_handle_width,
                    l.material_call_handle_width,
                )))
                .h(px(styled(
                    l.call_handle_height,
                    l.material_call_handle_height,
                )))
                .rounded_full()
                .bg(move || {
                    if open() {
                        colors().text_secondary
                    } else {
                        colors().fill_handle
                    }
                })
                .scale_x(move || if open() { motion::scale(1.24) } else { 1.0 })
                .group_active(|s| s.scale_x(|| motion::scale(1.42)))
                .transition()
                .duration(|| motion::duration(theme::DURATION_RELEASE))
                .ease_out(),
        )
}

/// A key of the bar: a circle on iOS, Material 3's rounded square on
/// Android, `call_key` across. `fill` gives the fill and the ink.
fn key(
    fill: impl Fn() -> (Rgba, Rgba) + Copy + 'static,
    glyph: impl Fn() -> &'static str + 'static,
) -> View {
    let l = &PHONE;
    let radius = styled(half(l.call_key), l.material_call_key_radius);
    view().flex_none().rounded(px(radius)).child(
        view()
            .w(px(l.call_key))
            .h(px(l.call_key))
            .rounded(px(radius))
            .items_center()
            .justify_center()
            .bg(move || fill().0)
            .text_color(move || fill().1)
            .test_id("fill")
            .transition_colors()
            .duration(|| motion::duration(theme::DURATION_FAST))
            .child(motion::symbol(glyph, move |name| icon(name, l.icon_call))),
    )
}

/// One item of the share key's menu.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Choice {
    Share(PhoneShare),
    Fps(ShareFps),
    Bitrate(ShareBitrate),
    Sound,
}

impl Choice {
    /// What the system's menu reports when it is chosen.
    fn id(self) -> String {
        match self {
            Choice::Share(PhoneShare::Screen) => "screen".into(),
            Choice::Share(PhoneShare::Camera) => "camera".into(),
            Choice::Share(PhoneShare::SwitchLens) => "switch-lens".into(),
            Choice::Share(PhoneShare::Stop) => "stop".into(),
            Choice::Fps(f) => format!("fps-{}", f.fps()),
            Choice::Bitrate(b) => match b.mbps() {
                Some(mbps) => format!("bitrate-{mbps}"),
                None => "bitrate-auto".into(),
            },
            Choice::Sound => "sound".into(),
        }
    }
}

/// What this user shares, on any server, from the moment they ask.
fn my_source(state: State) -> Option<ShareSource> {
    (state.live.servers).with(|all| share::my_source(all).map(|(_, s)| s.clone()))
}

/// The share key's menu: what starts, changes or stops a share; then the
/// share's options, 帧率, 码率 and, where the device carries the sound,
/// 共享声音; 停止共享 last.
fn menu(state: State) -> Vec<MenuButtonItem> {
    let choices = state.live.phone_choices();
    let item = |c: Choice, label: String| MenuButtonItem::new(c.id(), label);
    let (stop, start): (Vec<_>, Vec<_>) =
        (choices.into_iter()).partition(|c| *c == PhoneShare::Stop);
    let most = state.live.most_fps.get();
    let fps = share::fps_shown(state.live.share_fps(), most);
    let bitrate = state.live.share_bitrate();
    let fps = (share::fps_choices(most).into_iter())
        .map(|f| item(Choice::Fps(f), share::fps_label(f)).checked(f == fps));
    let bitrates = (share::bitrate_choices().into_iter())
        .map(|b| item(Choice::Bitrate(b), share::bitrate_label(b)).checked(b == bitrate));
    let sound = (state.live.offers_share_sound(my_source(state).as_ref())).then(|| {
        item(Choice::Sound, strings::SHARE_SOUND.get().into()).checked(state.live.share_sound())
    });
    let options = [
        MenuButtonItem::submenu(strings::FRAME_RATE.get(), fps).single_selection(true),
        MenuButtonItem::submenu(strings::BITRATE.get(), bitrates).single_selection(true),
    ];
    (start.into_iter())
        .map(|c| item(Choice::Share(c), c.label().get().into()))
        .chain([MenuButtonItem::section(
            "",
            options.into_iter().chain(sound),
        )])
        .chain(
            stop.into_iter()
                .map(|c| item(Choice::Share(c), c.label().get().into()).destructive(true)),
        )
        .collect()
}

/// The choice of `menu` the system reports as `id`.
fn chosen(state: State, id: &str) -> Option<Choice> {
    let most = untracked(|| state.live.most_fps.get());
    let shares = untracked(|| state.live.phone_choices())
        .into_iter()
        .map(Choice::Share);
    let fps = share::fps_choices(most).into_iter().map(Choice::Fps);
    let bitrates = share::bitrate_choices().into_iter().map(Choice::Bitrate);
    (shares.chain(fps).chain(bitrates).chain([Choice::Sound])).find(|c| c.id() == id)
}

/// 共享屏幕 on a phone that can share: the system's menu of `menu`. It
/// shows the live color while this user shares.
fn share(state: State) -> impl IntoElement {
    let l = &PHONE;
    let choices = move || state.live.phone_choices();
    let on = move || choices().contains(&PhoneShare::Stop);
    let usable = move || !choices().is_empty();
    let fill = move || {
        if on() {
            (colors().live, colors().live_on)
        } else {
            (
                styled(colors().fill_key, colors().surface_card),
                colors().text_primary,
            )
        }
    };
    let word = move || {
        if on() {
            strings::STOP_SHARE
        } else {
            strings::SHARE_SCREEN
        }
    };
    menu_key()
        .items(move || menu(state))
        .disabled(move || !usable())
        .accessibility_label(move || Some(SharedString::from(word().get())))
        .test_id("share")
        .opacity(move || if usable() { 1.0 } else { l.disabled })
        .on_select(move |id: &SharedString| match chosen(state, id) {
            Some(Choice::Share(c)) => choose(state, c),
            Some(Choice::Fps(f)) => {
                core(|c| c.set_share_fps(f));
            }
            Some(Choice::Bitrate(b)) => {
                core(|c| c.set_share_bitrate(b));
            }
            Some(Choice::Sound) => {
                let on = untracked(|| state.live.share_sound());
                core(|c| c.set_share_sound(!on));
            }
            None => {}
        })
        .child(key(fill, || "broadcast"))
}

fn mic(state: State) -> impl IntoElement {
    let fill = move || match mic_tone(state) {
        MicTone::Off => (colors().danger, colors().danger_on),
        MicTone::Sending => (colors().accent, colors().accent_on),
        MicTone::On => (
            styled(colors().fill_key, colors().surface_card),
            colors().text_primary,
        ),
    };
    mic_key(state, key(fill, move || mic_glyph(state))).test_id("mic")
}

/// Whether the mic key stands on a page over the room page: while the
/// room page has the call bar, whose key it is.
pub fn has_mic(state: State) -> bool {
    crate::dock::room_foot(state) == Some(crate::dock::Foot::Call)
}

/// What the color of a mic key says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicTone {
    /// Muted, with the sound off, or with no microphone: red.
    Off,
    /// This user's voice goes out: the accent.
    Sending,
    On,
}

pub fn mic_tone(state: State) -> MicTone {
    if mic_off(state) {
        MicTone::Off
    } else if state.live.sending() {
        MicTone::Sending
    } else {
        MicTone::On
    }
}

fn mic_off(state: State) -> bool {
    state.live.voice_status().mic != MicButton::Toggle { muted: false } || state.live.sound_off()
}

/// The glyph of a mic key.
pub fn mic_glyph(state: State) -> &'static str {
    match state.live.voice_status().mic {
        MicButton::Error(_) => "alert",
        MicButton::Toggle { muted: true } => "mic-off",
        MicButton::Toggle { muted: false } if state.live.sound_off() => "mic-off",
        MicButton::Toggle { muted: false } => "mic",
    }
}

/// Makes `key`, which shows `mic_tone` and `mic_glyph`, the mic key: its
/// name and state, a tap that mutes, and in 按键说话 a hold that talks.
pub fn mic_key(state: State, key: View) -> View {
    let button = move || state.live.voice_status().mic;
    let problem = move || matches!(button(), MicButton::Error(_));
    let off = move || mic_off(state);
    let by_key = move || state.live.settings.with(|s| shows_talk_button(s.as_ref()));
    let held = move || state.live.talk.with(|t| t.held);
    let hold = |down| {
        core(|c| c.talk(down));
    };
    // The press in flight, by count, so only its own timer starts talking;
    // whether it talks now; and whether it talked, so its press does not
    // also mute. A screen reader's activation is a press alone: a tap.
    let press = Rc::new(Cell::new(0u64));
    let holding = Rc::new(Cell::new(false));
    let talked = Rc::new(Cell::new(false));
    // What says that the finger is on the key. The system ends the press
    // once the finger drifts, and the claimed touch once another finger
    // scrolls, so the talk lasts until both ended.
    let down_by = Rc::new(Cell::new(Down::default()));
    // The app leaving the front or the key going ends the press, and its
    // timer with it, so nothing talks without a finger on the key.
    let release = {
        let (press, holding, down_by) = (press.clone(), holding.clone(), down_by.clone());
        move || {
            press.set(press.get() + 1);
            holding.set(false);
            down_by.set(Down::default());
            hold(false);
        }
    };
    effect({
        let release = release.clone();
        move || {
            if lifecycle() != Lifecycle::Active {
                release();
            }
        }
    });
    cleanup(release);
    let tap = move || {
        if !untracked(problem) {
            haptic(Haptic::Selection);
        }
        if core(|c| c.press_mic(untracked(button))) == Some(true) {
            state.show_side(Side::Me(Some(Setting::Voice)));
        }
    };
    let down = {
        let (press, holding, talked) = (press.clone(), holding.clone(), talked.clone());
        move || {
            talked.set(false);
            if !untracked(by_key) || untracked(off) {
                return;
            }
            let n = press.get() + 1;
            press.set(n);
            let (press, holding, talked) = (press.clone(), holding.clone(), talked.clone());
            outlive(async move {
                timer(Duration::from_millis(PHONE.ptt_hold as u64)).await;
                if press.get() == n {
                    talked.set(true);
                    holding.set(true);
                    hold(true);
                }
            });
        }
    };
    let up = {
        let press = press.clone();
        move || {
            press.set(press.get() + 1);
            if holding.replace(false) {
                hold(false);
            }
        }
    };
    let finger = Finger(Rc::new(move |change| {
        let was = down_by.get();
        let mut now = was;
        change(&mut now);
        down_by.set(now);
        match (was.any(), now.any()) {
            (false, true) => down(),
            (true, false) => up(),
            _ => {}
        }
    }));
    let lifted = finger.on(|d| d.touch = false);
    let pressed = move || {
        if !talked.replace(false) {
            tap();
        }
    };
    let talks = move || by_key() && !off();
    key.key_feedback()
        .role(AccessibilityRole::Button)
        .label(move || {
            if talks() {
                strings::HOLD_TO_TALK
            } else {
                button().label()
            }
            .get()
        })
        // In 按键说话 the key says whether it talks; else whether it mutes.
        .accessibility_state(move || AccessibilityState {
            pressed: match button() {
                _ if talks() => Some(if held() {
                    Checked::True
                } else {
                    Checked::False
                }),
                MicButton::Toggle { muted: true } => Some(Checked::True),
                MicButton::Toggle { muted: false } => Some(Checked::False),
                MicButton::Error(_) => None,
            },
            ..AccessibilityState::default()
        })
        .on_press_down(finger.on::<PressEvent>(|d| d.press = true))
        .on_press_up(finger.on::<PressEvent>(|d| d.press = false))
        // Else a drift of the finger pulls the call bar, whose pan ends
        // the press.
        .claim_touches(TouchClaim::on_start().ask(move |r: &ClaimRequest| {
            if untracked(talks) {
                r.claim();
            }
        }))
        .keep_touches(true)
        .on_responder_grant(finger.on(|d| d.touch = true))
        // The responder hears its release only as the last finger on the
        // screen lifts.
        .on_touch(move |e: &TouchEvent| {
            if e.phase == TouchPhase::End {
                lifted(e);
            }
        })
        .on_responder_release(finger.on(|d| d.touch = false))
        .on_responder_terminate(finger.on(|d| d.touch = false))
        .on_press(pressed)
}

/// What says that a finger is on the mic key.
#[derive(Clone, Copy, Default)]
struct Down {
    press: bool,
    touch: bool,
}

impl Down {
    fn any(self) -> bool {
        self.press || self.touch
    }
}

type Change = fn(&mut Down);

/// Changes the mic key's `Down`, and starts or ends the talk with it.
struct Finger(Rc<dyn Fn(Change)>);

impl Finger {
    /// The listener that makes `change`.
    fn on<E>(&self, change: Change) -> impl Fn(&E) + 'static {
        let finger = self.0.clone();
        move |_| finger(change)
    }
}

/// 关闭声音 and 打开声音: sound off also mutes, and sound on brings the
/// mic back as it was.
fn sound(state: State) -> impl IntoElement {
    let off = move || state.live.sound_off();
    let face = move || {
        if off() {
            "headphones-off"
        } else {
            "headphones"
        }
    };
    key(
        move || {
            if off() {
                (colors().danger, colors().danger_on)
            } else {
                (
                    styled(colors().fill_key, colors().surface_card),
                    colors().text_primary,
                )
            }
        },
        face,
    )
    .key_feedback()
    .role(AccessibilityRole::Button)
    .label(move || {
        if off() {
            strings::SOUND_ON
        } else {
            strings::SOUND_OFF
        }
        .get()
    })
    .accessibility_state(move || howl_ui::widgets::a11y_pressed(off()))
    .test_id("sound")
    .on_press(move || {
        haptic(Haptic::Selection);
        let off = untracked(off);
        core(|c| c.set_sound_off(!off));
    })
}

/// 离开语音: this user leaves the voice and stays on the server, and the
/// room page stays for its chat. A server that knows no voice apart from
/// being online has 离开 instead: the call ends with the link, and the
/// channel tree shows, where the server says 已离开.
fn leave(state: State) -> impl IntoElement {
    let leave = move || {
        let call = state.live.call().map(|s| state.live.shown(s));
        call.map_or(Leave::Server, |s| Leave::of(&s))
    };
    key(
        move || (colors().danger_soft, colors().danger),
        move || match leave() {
            Leave::Voice => "hang-up",
            Leave::Server => "log-out",
        },
    )
    .key_feedback()
    .role(AccessibilityRole::Button)
    .label(move || leave().label().get())
    .test_id("leave")
    .on_press(move || {
        if let Some((server, Leave::Server)) = state.live.leave_call() {
            state.room_left(server);
        }
    })
}

/// One of 直播's choices, which shares where it was pressed. Android asks
/// for the camera here first; iOS's video asks the system itself.
pub fn choose(state: State, choice: PhoneShare) {
    let asked = state.live.phone_asked();
    if choice != PhoneShare::Camera {
        return state.live.phone_share(choice, asked);
    }
    outlive(async move {
        if crate::platform::camera_allowed().await {
            state.live.phone_share(choice, asked);
        } else {
            state.live.pick_failed(ShareProblem::NoCamera);
        }
    });
}
