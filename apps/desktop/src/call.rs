//! The call bar, floating at the stage's foot while the call is on the
//! server in view and this user in its voice: 麦克风, 声音, 共享屏幕 and
//! 离开语音 (离开 where the server knows no voice apart), then ⌃, which opens
//! the audio settings. Above it, a strip says what goes wrong: the link
//! on its way or retrying, with 立即重试; the audio device or the talk
//! key; a share that failed; and 正在观看 while a watch runs elsewhere.
//! 共享屏幕 opens the sharing options. A running share opens 我的直播.

use std::cell::Cell;
use std::rc::Rc;

use howl_ui::core::{Server, ServerKey, Talk};
use howl_ui::language::Word;
use howl_ui::live::core;
use howl_ui::motion::{self, Feedback, Presence};
use howl_ui::scene::{
    self, DeviceControl, MicButton, Phase, PhaseAction, TalkLine, shows_talk_button,
};
use howl_ui::share::{self, ShareButton};
use howl_ui::strings;
use howl_ui::theme::{self, colors};
use nsh_core::overlay::{OverlayAnchor, Placement};
use nsh_core::prelude::*;
use nsh_core::{AccessibilityValue, Checked, LiveRegion};

use crate::controls::{device_button, switch};
use crate::look::{self, floating};
use crate::parts::{Typeset, fluent, icon, live_tag, spinner, tip};
use crate::state::{Page, State};

/// The bar and the strip over it, for the call; with no call, gone.
pub fn bar(state: State) -> impl IntoElement {
    each(
        move || {
            state
                .live
                .call()
                .map(|s| state.live.shown(s))
                .into_iter()
                .collect::<Vec<_>>()
        },
        |s| s.key,
        move |s, _| foot(state, s),
    )
}

/// The strip alone, for the server in view while its link is down and no
/// call bar or 加入 stands on the stage, such as one out of voice: the
/// state word, why the last try failed, and 立即重试.
pub fn link_strip(state: State) -> impl IntoElement {
    each(
        move || {
            let down = |s: &Server| Phase::of(Some(s)).dims_room();
            let shown = state.live.server().map(|s| state.live.shown(s));
            shown.filter(down).into_iter().collect::<Vec<_>>()
        },
        |s| s.key,
        move |s, _| {
            view()
                .absolute()
                .left(px(0.0))
                .right(px(0.0))
                .bottom(px(theme::CALL_BAR_BOTTOM))
                .items_center()
                .pointer_events(PointerEvents::BoxNone)
                .test_id("link-strip")
                .child(waiting(state, s, true))
        },
    )
}

pub fn bar_height() -> f32 {
    if fluent() {
        theme::CALL_BAR_FLUENT
    } else {
        theme::CALL_BAR
    }
}

/// The strip, then the bar, centered on the stage's foot; the space
/// around them lets presses through to the stage.
fn foot(state: State, s: ReadSignal<Server>) -> impl IntoElement {
    // The bar's own: gone with the bar, so it never opens by itself when
    // the bar comes back.
    let audio_open = signal(false);
    // Made again only as the link drops or comes back, so the alert
    // speaks once.
    let mode = computed(move || match Phase::of(Some(&s.get())) {
        Phase::Online => Mode::Online,
        Phase::Retrying { .. } => Mode::Retrying,
        _ => Mode::Connecting,
    });
    motion::arrange_on(move || mode.get());
    let shape = view()
        .h(px(bar_height()))
        .px(px(theme::SPACE_4))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_4))
        .role(AccessibilityRole::Group)
        .label(strings::CALL)
        .test_id("call");
    let shape = if fluent() {
        shape.rounded(px(theme::RADIUS_FLUENT))
    } else {
        shape.rounded_full()
    };
    view()
        .absolute()
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(theme::CALL_BAR_BOTTOM))
        .items_center()
        .gap(px(theme::SPACE_4))
        .pointer_events(PointerEvents::BoxNone)
        .child(dynamic(move || match mode.get() {
            Mode::Online => None,
            mode => Some(waiting(state, s, mode == Mode::Retrying)),
        }))
        .child(problems(state, s))
        .child(
            floating(shape)
                .map(|v| motion::enter(v, theme::SPACE_6, 0.94))
                .text_color(move || colors().text_primary)
                .child(mic_key(state, on_bar()))
                .child(sound_key(state, on_bar()))
                .child(live_key(state, s))
                .child(leave_key(s))
                .child(
                    view()
                        .w(px(theme::SPACE_HAIRLINE))
                        .h(px(theme::CONTROL_SIZE))
                        .bg(move || colors().line_strong),
                )
                .child(audio_key(state, audio_open)),
        )
}

/// 离开语音 where the server knows voice apart from being online: the
/// link stays for the chat, and the server menu disconnects. Elsewhere,
/// and on the way to a room, 离开 disconnects.
fn leave_key(s: ReadSignal<Server>) -> View {
    let voice = move || scene::can_leave_voice(&s.get());
    let word = move || {
        if voice() {
            strings::LEAVE_VOICE
        } else {
            strings::LEAVE
        }
    };
    key(
        on_bar(),
        move || if voice() { "hang-up" } else { "leave" },
        || (colors().danger, colors().danger_on),
        move || word().get().to_owned(),
    )
    .tooltip(tip(move || word().get()))
    .test_id("leave")
    .on_press(move || {
        let (key, voice) = s.with_untracked(|s| (s.key, scene::can_leave_voice(s)));
        if voice {
            core(|c| c.leave_voice(key));
        } else {
            core(|c| c.leave(key));
        }
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Online,
    Connecting,
    Retrying,
}

/// A line of the strip: a floating pill.
fn strip_line() -> View {
    let line = view()
        .min_h(px(theme::HIT_MIN))
        .max_w(px(theme::INBOX_WIDTH))
        .px(px(theme::SPACE_6))
        .py(px(theme::SPACE_3))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_4));
    let line = if fluent() {
        line.rounded(px(theme::RADIUS_FLUENT))
    } else {
        line.rounded(px(theme::half(theme::HIT_MIN) + theme::SPACE_3))
    };
    motion::enter(floating(line).origin_bottom(), theme::SPACE_4, 0.94)
}

/// Where the call is: its channel, then the server.
fn call_place(s: &Server) -> String {
    let channel = s.room.as_ref().and_then(scene::my_channel);
    strings::call_place(channel.unwrap_or_default(), &s.label)
}

/// The spinner and the state word; while the core waits to retry, why the
/// last try failed and the wait under it, and 立即重试 under both, as
/// v0.1.2's. While retrying, an
/// alert says 正在重连 and where, once as it appears, and the button holds
/// the wait, which a screen reader never hears counting.
fn waiting(state: State, s: ReadSignal<Server>, retrying: bool) -> View {
    let phase = move || Phase::of(Some(&s.get()));
    let word = move || phase().call_state().unwrap_or_default();
    let notice = move || phase().notice(state.live.now.get());
    let left = move || notice().and_then(|n| n.retry_left);
    let why = move || notice().and_then(|n| n.why);
    let retries = move || notice().and_then(|n| n.action) == Some(PhaseAction::RetryNow);
    let row = view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_5))
        .label(move || strings::spoken(&[word().get(), &call_place(&s.get())]))
        .child(spinner(theme::ICON_MD))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .accessibility_elements_hidden(true)
                .child(
                    text(move || word().get())
                        .font(theme::FONT_BODY_BOLD)
                        .text_color(move || colors().text_primary),
                )
                .child(when(
                    move || left().is_some(),
                    move || {
                        text(move || {
                            let wait = strings::retry_in(&left().unwrap_or_default());
                            strings::dotted(&[why().map_or("", Word::get), &wait])
                        })
                        .font(theme::FONT_META)
                        .tabular_nums()
                        .text_color(move || colors().text_tertiary)
                        .test_id("retry-line")
                    },
                )),
        );
    if !retrying {
        return strip_line()
            .w(px(theme::AUDIO_WIDTH))
            .test_id("call-state")
            .child(row.accessible(true).role(AccessibilityRole::Text));
    }
    // As wide however the count runs, so 立即重试 never moves.
    strip_line()
        .w(px(theme::AUDIO_WIDTH))
        .gap(px(theme::SPACE_6))
        .test_id("call-state")
        .role(AccessibilityRole::Alert)
        .label(move || strings::spoken(&[word().get(), &call_place(&s.get())]))
        .accessibility_live_region(|| LiveRegion::Polite)
        .child(row)
        .child(when(retries, move || {
            small_key(strings::RETRY_NOW, move || {
                core(|c| c.retry_now(s.with_untracked(|s| s.key)));
            })
            .accessibility_value(move || {
                Some(AccessibilityValue {
                    text: Some(strings::reconnecting(why(), left().as_deref()).into()),
                    ..AccessibilityValue::default()
                })
            })
            .test_id("retry")
        }))
}

/// The strip's key: 26 high, on the key fill.
fn small_key(label: Word, press: impl Fn() + 'static) -> View {
    view()
        .h(px(theme::SMALL_KEY))
        .px(px(theme::SPACE_4))
        .flex_none()
        .justify_center()
        .rounded(px(look::radius_row()))
        .bg(move || colors().fill_selected)
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(label)
        .on_press(press)
        .child(
            text(label)
                .font(theme::FONT_CONTROL)
                .text_color(move || colors().text_primary)
                .accessibility_elements_hidden(true),
        )
}

/// What failed, each on a red line with the warning icon: the audio
/// device, or the talk key in the key mode; and why a share or a watch
/// ended. Then, while the user watches a share on a server out of view,
/// 正在观看 and whom, which a press goes back to.
fn problems(state: State, s: ReadSignal<Server>) -> impl IntoElement {
    let audio = computed(move || {
        let status = state.live.voice_status();
        status.error.or_else(|| match state.talk_line() {
            Some(TalkLine::Problem(line)) => Some(line),
            _ => None,
        })
    });
    let share_line = computed(move || {
        let picker = state.live.pick_problem.get().map(|(why, _)| why);
        let can = state.live.can_share();
        state
            .live
            .servers
            .with(|all| share::share_line(all, Some(&s.get()), can, picker))
    });
    let away = computed(move || {
        let view = state.live.server().map(|v| v.key);
        state.live.servers.with(|all| share::watch_away(all, view))
    });
    motion::arrange_on(move || {
        (
            audio.get(),
            share_line.get(),
            away.with(|s| s.as_ref().map(|w| w.0)),
        )
    });
    view()
        .items_center()
        .gap(px(theme::SPACE_3))
        .pointer_events(PointerEvents::BoxNone)
        .child(dynamic(move || {
            audio.get().map(|line| problem(line, "voice-problem"))
        }))
        .child(dynamic(move || {
            share_line.get().map(|line| problem(line, "share-problem"))
        }))
        .child(dynamic(move || {
            let (server, watch) = away.get()?;
            let line = strings::watching(&watch.name);
            Some(
                strip_line()
                    .row_feedback()
                    .role(AccessibilityRole::Button)
                    .label(line.clone())
                    .focusable(true)
                    .tooltip(tip(line.clone()))
                    .test_id("watching")
                    .on_press(move || state.back_to_watch(server))
                    .child(icon("screen", theme::ICON_SM, move || {
                        colors().text_secondary
                    }))
                    .child(
                        text(line)
                            .font(theme::FONT_CONTROL)
                            .text_color(move || colors().text_secondary)
                            .one_line()
                            .accessibility_elements_hidden(true),
                    ),
            )
        }))
}

/// A red line with the warning icon, said once as it appears.
fn problem(line: Word, id: &'static str) -> View {
    strip_line()
        .role(AccessibilityRole::Alert)
        .label(line)
        .tooltip(tip(line))
        .test_id(id)
        .child(icon("alert", theme::ICON_SM, move || colors().danger))
        .child(
            text(line)
                .font(theme::FONT_CONTROL)
                .text_color(move || colors().danger)
                .one_line()
                .accessibility_elements_hidden(true),
        )
}

/// One key of the bar: a 44 circle on macOS, a 40 rounded square on
/// Windows; the icon on `fill`.
fn key(
    look: KeyLook,
    glyph: impl Fn() -> &'static str + Copy + 'static,
    fill: impl Fn() -> (Rgba, Rgba) + Copy + 'static,
    label: impl Fn() -> String + 'static,
) -> View {
    view()
        .w(px(look.size))
        .h(px(look.size))
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(look.radius))
        .bg(move || fill().0)
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(label)
        .child(motion::symbol(glyph, move |name| {
            icon(name, look.icon, move || fill().1)
        }))
}

/// How the microphone's and the sound's key are drawn where they are:
/// their size, and their fill and ink while nothing is off.
#[derive(Clone, Copy)]
pub struct KeyLook {
    size: f32,
    radius: f32,
    icon: f32,
    plain: fn() -> (Rgba, Rgba),
}

/// On the call bar.
fn on_bar() -> KeyLook {
    let (size, radius) = if fluent() {
        (theme::CALL_KEY_FLUENT, theme::RADIUS_FLUENT_KEY)
    } else {
        (theme::CALL_KEY, theme::half(theme::CALL_KEY))
    };
    KeyLook {
        size,
        radius,
        icon: theme::ICON_LG,
        plain: || (colors().fill_key, colors().text_primary),
    }
}

/// On the bar over a full-screen picture.
pub fn on_picture() -> KeyLook {
    KeyLook {
        size: theme::WATCH_KEY,
        radius: if fluent() {
            theme::RADIUS_FLUENT_KEY
        } else {
            theme::half(theme::WATCH_KEY)
        },
        icon: theme::ICON_TOOL,
        plain: || (colors().fill_media, colors().media_text),
    }
}

/// ⇧⌘M, Ctrl+Shift+M on Windows, as v0.1.2, for the main window's root:
/// it mutes and unmutes whenever a call runs, whatever server the window
/// shows, and so with no call bar in view. In 按键说话 the talk key only
/// talks, so this is how the user mutes there.
pub fn mute_key(state: State) {
    let keys = KeyOptions {
        when: nsh_core::keymap::When::Always,
        ..KeyOptions::default()
    };
    on_key_with("mod+shift+m", keys, move |_| {
        if untracked(|| state.live.call()).is_none() {
            return;
        }
        if let toggle @ MicButton::Toggle { .. } = untracked(|| state.live.mic()) {
            core(|c| c.press_mic(toggle));
        }
    });
}

/// Reserve the voice color for speech. An open microphone can be silent.
/// In the key mode, holding it talks, as the talk key does; muted, a
/// press unmutes. A broken device makes it red, and a press opens
/// settings.
pub fn mic_key(state: State, look: KeyLook) -> impl IntoElement {
    let mic = move || state.live.mic();
    let by_key = move || {
        state.live.settings.with(|s| shows_talk_button(s.as_ref()))
            && mic() == MicButton::Toggle { muted: false }
    };
    let held = move || state.live.talk.with(|t| t.held);
    let hold = |down| {
        core(|c| c.talk(down));
    };
    // A press ends the talk it began, and no other's, as it lifts and as
    // its key goes, as the full-screen picture's does. `held` cannot tell
    // which: a quick press lifts before the core sets it.
    let began = Rc::new(Cell::new(false));
    let pressed = began.clone();
    cleanup(move || {
        // A signal is gone by now.
        if pressed.get() {
            hold(false);
        }
    });
    let released = began.clone();
    let fill = move || match mic() {
        MicButton::Toggle { muted: true } | MicButton::Error(_) => {
            (colors().danger, colors().danger_on)
        }
        MicButton::Toggle { muted: false } if state.live.sending() => {
            (colors().accent, colors().accent_on)
        }
        MicButton::Toggle { muted: false } => (look.plain)(),
    };
    let glyph = move || match mic() {
        MicButton::Toggle { muted: false } => "mic",
        MicButton::Toggle { muted: true } => "mic-off",
        MicButton::Error(_) => "alert",
    };
    let label = move || {
        if !by_key() {
            return mic().label().get().to_owned();
        }
        // The hint as if let go, so the name holds while the key is held.
        let free = Talk {
            held: false,
            ..state.live.talk.get()
        };
        match state
            .live
            .settings
            .with(|s| scene::talk_line(s.as_ref(), &free))
        {
            Some(TalkLine::Hint(hint)) => hint,
            _ => strings::HOLD_TO_TALK.get().to_owned(),
        }
    };
    key(look, glyph, fill, label)
        .tooltip(tip(label))
        .accessibility_state(move || AccessibilityState {
            pressed: if by_key() {
                Some(if held() {
                    Checked::True
                } else {
                    Checked::False
                })
            } else {
                match mic() {
                    MicButton::Toggle { muted } => {
                        Some(if muted { Checked::True } else { Checked::False })
                    }
                    MicButton::Error(_) => None,
                }
            },
            ..AccessibilityState::default()
        })
        .test_id("mic")
        .on_press_down(move || {
            if by_key() {
                began.set(true);
                hold(true);
            }
        })
        .on_press_up(move || {
            if released.replace(false) {
                hold(false);
            }
        })
        .on_press(move || {
            if untracked(by_key) {
                return;
            }
            let mut settings = false;
            core(|c| settings = c.press_mic(untracked(mic)));
            if settings {
                state.open_settings_at(Page::Voice);
            }
        })
}

/// 声音: red with the slashed headphones while off.
pub fn sound_key(state: State, look: KeyLook) -> impl IntoElement {
    let off = move || state.live.sound_off();
    let label = move || {
        if off() {
            strings::SOUND_ON
        } else {
            strings::SOUND_OFF
        }
    };
    key(
        look,
        move || {
            if off() {
                "headphones-off"
            } else {
                "headphones"
            }
        },
        move || {
            if off() {
                (colors().danger, colors().danger_on)
            } else {
                (look.plain)()
            }
        },
        move || label().get().to_owned(),
    )
    .tooltip(tip(move || label().get()))
    .accessibility_state(move || AccessibilityState {
        pressed: Some(if off() { Checked::True } else { Checked::False }),
        ..AccessibilityState::default()
    })
    .test_id("headphones")
    .on_press(move || {
        core(|c| c.set_sound_off(!off()));
    })
}

type LiveMenu = (Option<ServerKey>, OverlayAnchor);

/// 共享屏幕: opens its popover, which starts a share while the call is
/// online; during one, its icon is in the live color and its name 我的直播.
fn live_key(state: State, s: ReadSignal<Server>) -> impl IntoElement {
    let at = element_ref();
    let button = move || {
        state
            .live
            .servers
            .with(|all| share::share_button(all, Some(&s.get()), state.live.starts()))
    };
    let on = move || button().on();
    let label = move || match button() {
        ShareButton::Stop(_) => strings::MY_LIVE,
        b => b.label(),
    };
    // The popover closes as the button changes: a share starts or ends,
    // or the call or the channel's room for a share goes. It opens closed.
    let changed = computed(button);
    effect(move || {
        changed.get();
        state.my_live.set(None);
    });
    let visible = Presence::new(move || {
        let anchor = state.my_live.get()?;
        match changed.get() {
            ShareButton::Stop(key) => Some((Some(key), anchor)),
            ShareButton::Start => Some((None, anchor)),
            _ => None,
        }
    });
    view()
        .child(
            key(
                on_bar(),
                || "screen",
                move || {
                    let (fill, ink) = (on_bar().plain)();
                    (fill, if on() { colors().live } else { ink })
                },
                move || label().get().to_owned(),
            )
            .tooltip(tip(move || label().get()))
            .disabled(move || !button().enabled())
            .accessibility_state(move || AccessibilityState {
                pressed: Some(if on() { Checked::True } else { Checked::False }),
                disabled: !button().enabled(),
                expanded: Some(state.my_live.get().is_some()),
                has_popup: true,
                ..AccessibilityState::default()
            })
            .element_ref(&at)
            .test_id("share")
            .on_press(move || {
                if untracked(button).enabled()
                    && let Some(node) = at.node()
                {
                    state.my_live.update(|menu| {
                        *menu = menu.is_none().then_some(OverlayAnchor::Node(node));
                    });
                }
            }),
        )
        .child(each(
            move || visible.get().into_iter().collect::<Vec<_>>(),
            |(key, _)| *key,
            move |target, _| live_popover(state, s, target.get_untracked().0, visible),
        ))
}

/// The 直播 popover. Before a share, as v0.1.2's start sheet: 帧率, 码率,
/// 共享声音 and 共享, which opens the picker. During one, 我的直播: who
/// watches, the quality, 帧率, 码率, 共享声音, a note on the preview, and
/// 停止共享 last, which stops it on whatever server it is. 共享声音 shows
/// only where the device carries a share's sound.
fn live_popover(
    state: State,
    call: ReadSignal<Server>,
    sharing: Option<ServerKey>,
    visible: Presence<LiveMenu>,
) -> impl IntoElement {
    let close = move || state.my_live.set(None);
    let watchers = move || {
        let names = state
            .live
            .servers
            .with(|all| share::my_watchers(all))
            .unwrap_or_default();
        strings::watched_by_all(&names)
    };
    let sound = move || state.live.share_sound();
    let offers_sound = move || {
        let source = (state.live.servers).with(|all| share::my_source(all).map(|(_, s)| s.clone()));
        state.live.offers_share_sound(source.as_ref())
    };
    let row = |label: Word, control: AnyElement| {
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .child(text(label).font(theme::FONT_BODY))
            .child(control)
    };
    let action = |label: Word, fill: fn() -> (Rgba, Rgba), id: &'static str| {
        view()
            .h(px(theme::HIT_MIN))
            .items_center()
            .justify_center()
            .rounded(px(look::radius_row()))
            .bg(move || fill().0)
            .key_feedback()
            .role(AccessibilityRole::Button)
            .label(label)
            .test_id(id)
            .child(
                text(label)
                    .font(theme::FONT_BODY_STRONG)
                    .text_color(move || fill().1)
                    .accessibility_elements_hidden(true),
            )
    };
    let card = floating(
        view()
            .w(px(theme::POPOVER_LIVE_WIDTH))
            .p(px(theme::SPACE_8))
            .gap(px(theme::SPACE_6))
            .rounded(px(look::radius_float())),
    )
    .text_color(move || colors().text_primary)
    .test_id("my-live")
    .child(
        view()
            .flex_row()
            .items_center()
            .gap(px(theme::SPACE_4))
            .child(sharing.map(|_| live_tag()))
            .child(
                text(if sharing.is_some() {
                    strings::MY_LIVE
                } else {
                    strings::SHARE_SCREEN
                })
                .font(theme::FONT_PANE_TITLE)
                .role(AccessibilityRole::Header),
            ),
    )
    .child(sharing.map(|_| {
        text(watchers)
            .font(theme::FONT_BODY)
            .text_color(move || colors().text_secondary)
            .label(watchers)
            .test_id("watchers")
    }))
    .child(sharing.map(|_| {
        row(
            strings::QUALITY,
            menu_key(
                strings::QUALITY,
                move || {
                    let size = state.live.picked_size.get();
                    let q = share::quality_shown(state.live.share_quality(), size);
                    share::quality_label(q).get().to_owned()
                },
                "quality",
                move || state.quality_menu(),
            )
            .into_element(),
        )
    }))
    .child(row(
        strings::FRAME_RATE,
        menu_key(
            strings::FRAME_RATE,
            move || {
                let most = state.live.most_fps.get();
                share::fps_label(share::fps_shown(state.live.share_fps(), most))
            },
            "fps",
            move || state.fps_menu(),
        )
        .into_element(),
    ))
    .child(row(
        strings::BITRATE,
        menu_key(
            strings::BITRATE,
            move || share::bitrate_label(state.live.share_bitrate()),
            "bitrate",
            move || state.bitrate_menu(),
        )
        .into_element(),
    ))
    .child(when(offers_sound, move || {
        row(
            strings::SHARE_SOUND,
            view()
                .test_id("share-sound")
                .child(switch(strings::SHARE_SOUND, sound, move |on| {
                    core(|c| c.set_share_sound(on));
                }))
                .into_element(),
        )
    }))
    .child(sharing.map(|_| {
        text(strings::PREVIEW_NOTE)
            .font(theme::FONT_NOTE)
            .text_color(move || colors().text_secondary)
    }))
    .child(match sharing {
        Some(key) => action(
            strings::STOP_SHARE,
            || (colors().danger_soft, colors().danger),
            "stop-share",
        )
        .on_press(move || {
            close();
            core(|c| c.stop_share(key));
        }),
        None => action(
            strings::SHARE,
            || (colors().action, colors().action_on),
            "start-share",
        )
        .on_press(move || {
            close();
            state.pick_source(&call.get_untracked());
        }),
    });
    let layer = overlay()
        .offset(px(theme::SPACE_6))
        .on_press_outside(move |_: &Point<Points>| close())
        .on_cancel(close);
    look::popup(
        layer,
        visible,
        Placement::Top,
        Align::Center,
        look::Trigger::Anchor(|(_, anchor)| anchor),
        card,
    )
}

/// A share option as chosen, which opens the menu of its choices.
fn menu_key(
    title: Word,
    label: impl Fn() -> String + Copy + 'static,
    id: &'static str,
    press: impl Fn() + 'static,
) -> impl IntoElement {
    view()
        .h(px(theme::HIT_MIN))
        .px(px(theme::SPACE_4))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_2))
        .rounded(px(look::radius_row()))
        .bg(move || colors().fill_key)
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(move || strings::option_of(title.get(), &label()))
        .focusable(true)
        .tooltip(tip(title))
        .test_id(id)
        .on_press(press)
        .child(
            text(label)
                .font(theme::FONT_BODY)
                .text_color(move || colors().text_primary)
                .accessibility_elements_hidden(true),
        )
        .child(icon("chevron-down", theme::ICON_XS, move || {
            colors().text_secondary
        }))
}

/// ⌃: opens the audio settings over the bar.
fn audio_key(state: State, audio_open: Signal<bool>) -> impl IntoElement {
    let open = move || audio_open.get();
    let close = move || audio_open.set(false);
    let visible = Presence::while_open(open);
    let at = element_ref();
    look::bare_key(|| "chevron-up", || strings::AUDIO_SETTINGS, open)
        .element_ref(&at)
        .accessibility_state(move || AccessibilityState {
            expanded: Some(open()),
            has_popup: true,
            ..AccessibilityState::default()
        })
        .tooltip(tip(strings::AUDIO_SETTINGS))
        .test_id("audio")
        .on_press(move || audio_open.update(|o| *o = !*o))
        .child(when(
            move || visible.mounted(),
            move || {
                let layer = overlay()
                    .anchor_content(&at)
                    .offset(px(theme::SPACE_8 + theme::SPACE_4))
                    .on_press_outside(move |_: &Point<Points>| close())
                    .on_cancel(close);
                look::popup(
                    layer,
                    visible,
                    Placement::Top,
                    Align::End,
                    look::Trigger::Button(at),
                    audio(state, audio_open),
                )
            },
        ))
}

/// The audio settings: 降噪, 回声消除, the input and the output devices, each a
/// pop-up menu, then 语音设置…, which opens the 语音 page.
fn audio(state: State, audio_open: Signal<bool>) -> View {
    let voice = move || state.live.voice_settings();
    floating(
        view()
            .w(px(theme::AUDIO_WIDTH))
            .px(px(theme::SPACE_7))
            .py(px(theme::SPACE_3))
            .rounded(px(look::radius_float())),
    )
    .text_color(move || colors().text_primary)
    .role(AccessibilityRole::Dialog)
    .label(strings::AUDIO_SETTINGS)
    .test_id("audio-settings")
    .child(
        audio_row(strings::NOISE_SUPPRESSION).child(view().test_id("denoise").child(switch(
            strings::NOISE_SUPPRESSION,
            move || voice().denoise,
            move |on| {
                core(|c| c.set_denoise(on));
            },
        ))),
    )
    .child(
        audio_row(strings::ECHO_CANCELLATION).child(view().test_id("echo").child(switch(
            strings::ECHO_CANCELLATION,
            move || voice().echo_cancel,
            move |on| {
                core(|c| c.set_echo_cancel(on));
            },
        ))),
    )
    .child(rule())
    .child(device_row(state, true))
    .child(device_row(state, false))
    // One rule, not two, where the platform lists no devices.
    .child(dynamic(move || {
        let v = voice();
        let listed = |c| matches!(c, DeviceControl::Picker { .. });
        (listed(v.input) || listed(v.output)).then(rule)
    }))
    .child(
        audio_row(strings::VOICE_SETTINGS)
            .row_feedback()
            .role(AccessibilityRole::Button)
            .label(strings::VOICE_SETTINGS)
            .test_id("voice-settings")
            .on_press(move || {
                audio_open.set(false);
                state.open_settings_at(Page::Voice);
            }),
    )
}

fn rule() -> impl IntoElement {
    view()
        .h(px(theme::SPACE_HAIRLINE))
        .my(px(theme::SPACE_2))
        .bg(move || colors().line)
}

/// A row of the audio settings: the name, then its control at the end.
fn audio_row(label: Word) -> View {
    view()
        .h(px(if fluent() {
            theme::ROW_FLUENT
        } else {
            theme::HIT_MIN + theme::SPACE_4
        }))
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_4))
        .rounded(px(look::radius_row()))
        .child(
            text(label)
                .font(theme::FONT_BODY)
                .flex_1()
                .accessibility_elements_hidden(true),
        )
}

/// A side's device, or that the one chosen is gone and which runs, as a
/// pop-up button; no row where the platform lists none.
fn device_row(state: State, input: bool) -> impl IntoElement {
    let control = move || {
        let v = state.live.voice_settings();
        if input { v.input } else { v.output }
    };
    let id = if input { "audio-input" } else { "audio-output" };
    when(
        move || control() != DeviceControl::Hidden,
        move || {
            audio_row(untracked(control).name()).child(
                device_button(input, id, control, move || control().line())
                    .max_w(px(theme::half(theme::AUDIO_WIDTH))),
            )
        },
    )
}
