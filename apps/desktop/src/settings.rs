//! The settings window: its pages on the left, 通用, 语音, 通知, 外观 and 身份,
//! and the page shown, under its title, on the right.

use howl_ui::core::{
    Hotkey, LEVEL_FLOOR, STATUS_TEXT_CHARS, Server, ServerKey, Threshold, VERSION,
};
use howl_ui::feeds::Feed;
use howl_ui::images::Target;
use howl_ui::language::{self, Language, Word};
use howl_ui::live::{Live, core};
use howl_ui::motion::{self, Feedback};
use howl_ui::notify::{self, Permission, permission_line};
use howl_ui::onboarding::{Layout, Target as GuideTarget};
use howl_ui::scene::{self, DeviceControl, DeviceOption, TRANSMITS, TalkProblem};
use howl_ui::strings;
use howl_ui::task;
use howl_ui::theme::{self, colors};
use howl_ui::theme::{Appearance, Theme};
use howl_ui::transfer::Transfer;
use howl_ui::update::{InstallOutcome, UpdateStatus, can_self_install};
use nsh_base::SliderValue;
use nsh_core::desktop::WindowKind;
use nsh_core::element::desktop::{
    OpenChange, launch_at_login, quit, restart, set_launch_at_login, window,
};
use nsh_core::prelude::*;
use nsh_core::{AccessibilityValue, Checked, LiveRegion};

use crate::controls::{
    Button, Field, Segments, banner, button, section_header, segmented, separator, setting_row,
    switch,
};
use crate::parts::{AVATAR_WORDS, Typeset, bad_image, icon, image_menu, seen};
use crate::playing::reads_games;
use crate::state::{Page, State};

impl Page {
    const ALL: [Page; 5] = [
        Page::General,
        Page::Voice,
        Page::Notifications,
        Page::Look,
        Page::Identity,
    ];

    fn label(self) -> Word {
        match self {
            Page::General => strings::GENERAL,
            Page::Voice => strings::VOICE,
            Page::Notifications => strings::NOTIFICATIONS,
            Page::Look => strings::LOOK,
            Page::Identity => strings::IDENTITY,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Page::General => "settings",
            Page::Voice => "mic",
            Page::Notifications => "bell",
            Page::Look => "contrast",
            Page::Identity => "user",
        }
    }
}

impl State {
    pub fn open_settings(&self) {
        self.open_profile(self.settings_page.get_untracked());
    }

    pub fn open_profile(&self, usual: Page) {
        // Only the first guided entry overrides the remembered tab or the page asked for.
        let tour = self.guide.settings() && !self.settings_open.get_untracked();
        self.open_settings_at(if tour { Page::Voice } else { usual });
    }

    pub fn open_settings_at(&self, page: Page) {
        show(*self, self.settings_page, page);
        core(|c| c.open_settings());
        match self.settings_window.get() {
            Some(window) if self.settings_open.get_untracked() => window.focus(),
            _ => self.settings_open.set(true),
        }
    }
}

fn show(state: State, shown: Signal<Page>, page: Page) {
    if page != Page::Voice {
        end_binding(state);
    }
    shown.set(page);
}

pub fn settings(state: State) -> impl IntoElement {
    let page = state.settings_page;
    window()
        .id("settings")
        .kind(WindowKind::Dialog)
        .parent("main")
        .title(strings::SETTINGS)
        .default_size(size(px(theme::SETTINGS_WIDTH), px(theme::SETTINGS_HEIGHT)))
        .open(state.settings_open)
        .on_open_change(move |e: &OpenChange| {
            state.settings_open.set(e.open);
            if !e.open {
                end_binding(state);
                state.guide.leave_settings();
            }
        })
        .content(move || content(state, page))
}

/// A binding waits only while its row shows: closing the window or
/// leaving 语音 ends it, so a later press binds nothing unseen.
fn end_binding(state: State) {
    if state.live.talk.with_untracked(|t| t.capturing.is_some()) {
        core(|c| c.cancel_binding());
    }
}

fn content(state: State, page: Signal<Page>) -> impl IntoElement {
    crate::state::hold_window(state.settings_window);
    view()
        .relative()
        .flex_1()
        .flex_row()
        .capture_keys(move || state.key_capture())
        .on_key_down(move |e: &KeyEvent| {
            let hidden = || state.talk_settings().keys_hidden();
            if &*e.key == "Escape" && untracked(hidden) {
                core(|c| c.cancel_binding());
            }
        })
        .bg(move || colors().surface_window)
        .text_color(move || colors().text_primary)
        .child(pages(state, page))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .border_l(px(theme::SPACE_HAIRLINE))
                .border_color(move || colors().line)
                .child(
                    view()
                        .h(px(theme::TOOLBAR_HEIGHT))
                        .map(move |v| motion::change(v, move || page.get()))
                        .flex_none()
                        .justify_center()
                        .px(px(theme::SPACE_14))
                        .border_b(px(theme::SPACE_HAIRLINE))
                        .border_color(move || colors().line)
                        .child(
                            text(move || page.get().label().get())
                                .role(AccessibilityRole::Header)
                                .font(theme::FONT_PANE_TITLE),
                        ),
                )
                .child(
                    scroll()
                        .flex_1()
                        .map(move |scroll| state.guide.follow(scroll))
                        .child(
                            view()
                                .px(px(theme::SPACE_6))
                                .pt(px(theme::SPACE_6))
                                .pb(px(theme::SPACE_10))
                                .child(crate::controls::page(
                                    move || page.get(),
                                    &Page::ALL,
                                    move |p| match p {
                                        Page::General => general(state).into_element(),
                                        Page::Voice => voice(state).into_element(),
                                        Page::Notifications => notifications(state).into_element(),
                                        Page::Look => look(state).into_element(),
                                        Page::Identity => identity(state).into_element(),
                                    },
                                )),
                        ),
                )
                .child(when(
                    move || state.guide.settings(),
                    move || state.guide.room(),
                )),
        )
        .child(state.guide.tour(
            Layout::Desktop,
            [
                (Page::Voice, GuideTarget::Voice),
                (Page::Notifications, GuideTarget::Notifications),
                (Page::Look, GuideTarget::Look),
                (Page::Identity, GuideTarget::Identity),
                (Page::General, GuideTarget::General),
            ],
            move || Some(page.get()),
            move |p| match p {
                Some(next) => show(state, page, next),
                None => state.settings_open.set(false),
            },
        ))
}

/// The list of pages, the one shown marked.
fn pages(state: State, page: Signal<Page>) -> impl IntoElement {
    view()
        .w(px(theme::SETTINGS_LIST))
        .flex_none()
        .gap(px(theme::SPACE_1))
        .p(px(theme::SPACE_5))
        .bg(move || colors().surface_sidebar)
        .child(crate::controls::tabs(
            Page::ALL,
            move || page.get(),
            |_| true,
            move |p| {
                crate::controls::nav_tab(
                    theme::ROW_MENU,
                    p.icon(),
                    p.label(),
                    move || page.get() == p,
                    move || show(state, page, p),
                )
            },
        ))
}

/// 通用: 开机时启动, as the system has it each time the page shows, and
/// 关闭窗口后继续在后台运行. A change the system takes but does not turn on
/// waits for the user's approval in its settings, which a button opens.
fn general(state: State) -> impl IntoElement {
    let login = signal(false);
    let problem = signal(None::<Word>);
    task::owned(async move { login.set(launch_at_login().await) });
    let change = move |on: bool| {
        login.set(on);
        problem.set(None);
        task::owned(async move {
            let done = set_launch_at_login(on).await;
            // The system wrote the item, also one that waits for the
            // user's approval: once approved, it starts with the mark.
            if done.is_ok() && on {
                crate::parts::mark_login_item();
            }
            let now = launch_at_login().await;
            login.set(now);
            problem.set(match done {
                Err(_) => Some(strings::LOGIN_ITEM_FAILED),
                Ok(()) if on && !now => Some(strings::LOGIN_ITEM_APPROVAL),
                Ok(()) => None,
            });
        });
    };
    view()
        .child(section_header(strings::RUNNING, true))
        .child(setting_row(
            strings::LAUNCH_AT_LOGIN,
            switch(strings::LAUNCH_AT_LOGIN, move || login.get(), change),
        ))
        .child(dynamic(move || {
            let line = problem.get()?;
            let row = note_row(banner(line, line != strings::LOGIN_ITEM_APPROVAL));
            Some(if line == strings::LOGIN_ITEM_APPROVAL {
                row.child(
                    button(Button::Secondary, strings::OPEN_SYSTEM_SETTINGS)
                        .test_id("login-items")
                        .on_press(move || {
                            task::owned(async move {
                                if !open_url(login_items_url()).await {
                                    problem.set(Some(strings::SYSTEM_SETTINGS_UNOPENED));
                                }
                            });
                        }),
                )
            } else {
                row
            })
        }))
        .child(setting_row(
            strings::KEEP_RUNNING,
            switch(
                strings::KEEP_RUNNING,
                move || state.keep_running.get(),
                move |on| state.keep_running.set(on),
            ),
        ))
        .child(section_header(strings::LANGUAGE, false))
        .child(
            setting_row(
                strings::LANGUAGE,
                segmented(
                    Segments::Row,
                    strings::LANGUAGE,
                    Language::ALL,
                    strings::language_name,
                    language::picked,
                    language::pick,
                )
                .test_id("language"),
            )
            .map(state.guide.anchor(GuideTarget::General)),
        )
        .child(section_header(strings::UPDATE, false))
        .child(setting_row(
            strings::CURRENT_VERSION,
            update_controls(state),
        ))
        .child(dynamic(move || update_note(state)))
}

/// Installs the update currently offered, running the platform outcome on
/// the UI thread.
pub fn install_update(state: State) {
    state.updater.install(|outcome| match outcome {
        InstallOutcome::Restart => restart(),
        InstallOutcome::Quit => quit(),
        InstallOutcome::OpenPath(path) => {
            task::outlive(async move {
                let _ = open_path(path).await;
            });
        }
        InstallOutcome::HandedOff => {}
    });
}

fn update_controls(state: State) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_5))
        .child(
            text(strings::version_tag(VERSION))
                .font(theme::FONT_BODY)
                .text_color(move || colors().text_secondary),
        )
        .child(dynamic(move || match state.updater.status.get() {
            UpdateStatus::Checking => text(strings::CHECKING_UPDATE)
                .font(theme::FONT_BODY)
                .text_color(move || colors().text_secondary)
                .into_element(),
            UpdateStatus::Available(_) => {
                let label = if can_self_install() {
                    strings::UPDATE_NOW
                } else {
                    strings::DOWNLOAD_UPDATE
                };
                button(Button::Primary, label)
                    .test_id("install-update")
                    .on_press(move || install_update(state))
                    .into_element()
            }
            UpdateStatus::Downloading {
                received, total, ..
            } => text(SharedString::from(strings::downloading_update(
                received, total,
            )))
            .font(theme::FONT_BODY)
            .text_color(move || colors().text_secondary)
            .into_element(),
            UpdateStatus::Installing { .. } => text(strings::INSTALLING_UPDATE)
                .font(theme::FONT_BODY)
                .text_color(move || colors().text_secondary)
                .into_element(),
            UpdateStatus::Idle
            | UpdateStatus::UpToDate
            | UpdateStatus::HandedOff { .. }
            | UpdateStatus::Failed { .. } => button(Button::Secondary, strings::CHECK_UPDATE)
                .test_id("check-update")
                .on_press(move || state.updater.check_now())
                .into_element(),
        }))
}

fn update_note(state: State) -> Option<View> {
    match state.updater.status.get() {
        UpdateStatus::UpToDate => Some(note_row(banner(strings::UP_TO_DATE, false))),
        UpdateStatus::Available(u) => Some(
            note_row(banner(
                SharedString::from(strings::update_available(u.version)),
                false,
            ))
            .child(
                button(Button::Secondary, strings::RELEASE_NOTES)
                    .test_id("update-notes")
                    .on_press(move || {
                        let url = u.notes_url.clone();
                        task::owned(async move {
                            let _ = open_url(&url).await;
                        });
                    }),
            ),
        ),
        UpdateStatus::HandedOff { .. } => Some(note_row(banner(strings::INSTALLER_OPENED, false))),
        UpdateStatus::Failed { kind, notes_url } => {
            let mut row = note_row(banner(kind.message(), true));
            if let Some(url) = notes_url {
                row = row.child(
                    button(Button::Secondary, strings::OPEN_RELEASE_PAGE)
                        .test_id("update-release-page")
                        .on_press(move || {
                            let url = url.clone();
                            task::owned(async move {
                                let _ = open_url(&url).await;
                            });
                        }),
                );
            }
            Some(row)
        }
        UpdateStatus::Idle
        | UpdateStatus::Checking
        | UpdateStatus::Downloading { .. }
        | UpdateStatus::Installing { .. } => None,
    }
}

/// Where the system lists the apps that open at login: macOS's Login
/// Items, Windows' Startup apps.
fn login_items_url() -> &'static str {
    if crate::parts::fluent() {
        "ms-settings:startupapps"
    } else {
        "x-apple.systempreferences:com.apple.LoginItems-Settings.extension"
    }
}

/// Where the system lists the apps that may use the microphone.
fn microphone_url() -> &'static str {
    if crate::parts::fluent() {
        "ms-settings:privacy-microphone"
    } else {
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
    }
}

/// Why the user cannot talk, with a button to the system's settings where
/// they denied the microphone.
fn voice_problem(state: State, unopened: Signal<bool>) -> Option<View> {
    let page = state.live.voice_settings();
    let line = page.error?;
    if !page.allow_mic {
        return Some(note_row(banner(line, true)));
    }
    let line = match unopened.get() {
        true => strings::SYSTEM_SETTINGS_UNOPENED,
        false => line,
    };
    Some(
        note_row(banner(line, true)).child(
            button(Button::Secondary, strings::OPEN_SYSTEM_SETTINGS)
                .test_id("allow-mic")
                .on_press(move || {
                    task::owned(async move {
                        unopened.set(!open_url(microphone_url()).await);
                    });
                }),
        ),
    )
}

/// 语音: the devices of each side as a list, then how the mic sends and
/// what processes it.
fn voice(state: State) -> impl IntoElement {
    let unopened = signal(false);
    motion::arrange_on(move || state.talk_settings().transmit);
    view()
        .child(
            view()
                .flex_row()
                .gap(px(theme::SPACE_12))
                .px(px(theme::SPACE_8))
                .pt(px(theme::SPACE_9))
                .child(dynamic(move || {
                    devices(true, state.live.voice_settings().input)
                }))
                .child(dynamic(move || {
                    devices(false, state.live.voice_settings().output)
                })),
        )
        .child(dynamic(move || voice_problem(state, unopened)))
        .child(section_header(strings::SPEECH, false))
        .child(
            setting_row(
                strings::INPUT_MODE,
                segmented(
                    Segments::Row,
                    strings::INPUT_MODE,
                    TRANSMITS,
                    scene::transmit_label,
                    move || state.talk_settings().transmit,
                    move |t| {
                        core(|c| c.set_transmit(t));
                    },
                ),
            )
            .map(state.guide.anchor(GuideTarget::Voice)),
        )
        .child(when(
            move || state.talk_settings().row(Hotkey::Talk).is_some(),
            move || key_row(state, Hotkey::Talk).map(motion::reveal),
        ))
        .child(key_row(state, Hotkey::Mute))
        .child(key_row(state, Hotkey::Deafen))
        .child(dynamic(move || {
            state.talk_settings().problem.map(talk_problem)
        }))
        .child(when(
            move || state.live.voice_settings().gate.is_some(),
            move || motion::reveal(threshold(state)),
        ))
        .child(section_header(strings::SOUND_PROCESSING, false))
        .child(setting_row(
            strings::NOISE_SUPPRESSION,
            switch(
                strings::NOISE_SUPPRESSION,
                move || state.live.voice_settings().denoise,
                move |on| {
                    core(|c| c.set_denoise(on));
                },
            ),
        ))
        .child(setting_row(
            strings::ECHO_CANCELLATION,
            switch(
                strings::ECHO_CANCELLATION,
                move || state.live.voice_settings().echo_cancel,
                move |on| {
                    core(|c| c.set_echo_cancel(on));
                },
            ),
        ))
}

/// 激活阈值, in 语音激活: the 自动 row with its switch, then the
/// microphone's level with the mark the user drags, which sets the
/// threshold and so turns 自动 off. The microphone runs for the meter only
/// while this group shows and is seen.
fn threshold(state: State) -> impl IntoElement {
    state.live.shows(Feed::Meter, seen());
    let gate = move || state.live.voice_settings().gate;
    let auto = move || gate().is_some_and(|g| g.auto);
    let db = move || gate().map_or(LEVEL_FLOOR, |g| g.db);
    let meter = move || scene::meter(state.live.meter.get());
    let bar = view()
        .relative()
        .flex_1()
        .h(px(theme::SLIDER))
        .justify_center()
        .child(
            view()
                .h(px(theme::METER))
                .rounded_full()
                .overflow_hidden()
                .bg(move || colors().fill_track)
                .accessibility_elements_hidden(true)
                .child(
                    view()
                        .h_full()
                        .w(move || percentage(meter().fill))
                        .bg(move || {
                            if meter().open {
                                colors().accent
                            } else {
                                colors().text_secondary
                            }
                        })
                        .test_id("meter"),
                ),
        )
        .child(
            view()
                .absolute()
                .top(px(0.0))
                .bottom(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .opacity(move || theme::dimmed(auto()))
                .transition_opacity()
                .duration(|| motion::duration(theme::DURATION_FAST))
                .child(
                    nsh_base::slider()
                        .min(f64::from(LEVEL_FLOOR))
                        .max(0.0)
                        .step(1.0)
                        .value(move || Some(SliderValue::Single(f64::from(db()))))
                        .accessibility_label(strings::VOICE_THRESHOLD)
                        .w_full()
                        .test_id("threshold")
                        .track_style(|s| s.h(px(theme::SLIDER)).justify_center())
                        .indicator_style(|s| s.h(px(theme::METER)).bg(colors().clear))
                        .range_style(|s| s.bg(colors().clear))
                        .thumb_style(|s| s.w(px(theme::METER_MARK)).h(px(theme::SLIDER)))
                        .render_thumb(|_: &nsh_base::SliderThumbContext| {
                            motion::slider_thumb().bg(|| colors().text_primary)
                        })
                        .on_change(move |v: &SliderValue| {
                            if let SliderValue::Single(db) = *v {
                                core(|c| c.set_threshold(Threshold::Level(db.round() as i8)));
                            }
                        }),
                ),
        );
    view()
        .test_id("voice-threshold")
        .child(section_header(strings::VOICE_THRESHOLD, false))
        .child(setting_row(
            strings::THRESHOLD_AUTO,
            switch(strings::THRESHOLD_AUTO, auto, move |_| {
                if let Some(g) = untracked(gate) {
                    core(|c| c.set_threshold(g.toggled()));
                }
            }),
        ))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_6))
                .px(px(theme::SPACE_8))
                .pb(px(theme::SPACE_3))
                .child(bar)
                .child(dynamic(move || mic_test(state))),
        )
        .child(dynamic(move || {
            let why = state.live.voice_settings().mic_test.blocked?;
            Some(
                text(why)
                    .font(theme::FONT_NOTE)
                    .text_color(move || colors().text_secondary)
                    .px(px(theme::SPACE_8))
                    .pb(px(theme::SPACE_3))
                    .role(AccessibilityRole::Text)
                    .test_id("mic-test-why"),
            )
        }))
}

/// 试音, which starts or ends with a press, after a question where the
/// output may play into the room; off, with the line under the meter
/// saying why, while it cannot start.
fn mic_test(state: State) -> View {
    let test = state.live.voice_settings().mic_test;
    let off = test.blocked.is_some();
    button(Button::Secondary, test.label)
        .test_id("mic-test")
        .disabled(off)
        .opacity(theme::dimmed(off))
        .on_press(move || state.live.press_mic_test(crate::volume::ask))
}

/// A banner's place under a group of rows.
fn note_row(content: impl IntoElement) -> View {
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_4))
        .px(px(theme::SPACE_8))
        .pt(px(theme::SPACE_3))
        .child(content)
}

/// One side's devices, 跟随系统 first, the one in use checked. Each pick
/// updates the core and persists in settings. A chosen device that is
/// gone checks none, and the device that runs instead shows under them.
fn devices(input: bool, control: DeviceControl) -> Option<AnyElement> {
    let DeviceControl::Picker {
        name: label,
        current,
        options,
    } = control
    else {
        return None;
    };
    let id = if input {
        "input-device"
    } else {
        "output-device"
    };
    let missing = !options.iter().any(|o| o.selected);
    let value = current.clone();
    Some(
        view()
            .flex_1()
            .min_w(px(0.0))
            .gap(px(theme::SPACE_1))
            .role(AccessibilityRole::Radiogroup)
            .label(label)
            .test_id(id)
            .accessibility_value(move || {
                Some(AccessibilityValue {
                    text: Some(value.clone().into()),
                    ..AccessibilityValue::default()
                })
            })
            .child(
                text(label)
                    .font(theme::FONT_SECTION)
                    .text_color(move || colors().text_tertiary)
                    .pb(px(theme::SPACE_3))
                    .accessibility_elements_hidden(true),
            )
            .children(options.into_iter().map(move |o| device(input, o)))
            .child(missing.then(|| {
                text(current)
                    .font(theme::FONT_NOTE)
                    .text_color(move || colors().text_tertiary)
                    .px(px(theme::SPACE_4))
                    .pt(px(theme::SPACE_2))
            }))
            .into_element(),
    )
}

fn device(input: bool, option: DeviceOption) -> impl IntoElement {
    let DeviceOption {
        uid,
        label,
        selected,
        ..
    } = option;
    let ink = move || {
        if selected {
            colors().text_primary
        } else {
            colors().text_secondary
        }
    };
    let font = if selected {
        theme::FONT_BODY_STRONG
    } else {
        theme::FONT_BODY
    };
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_4))
        .h(px(theme::ROW_MENU))
        .px(px(theme::SPACE_4))
        .rounded(px(theme::RADIUS_ROW))
        .bg(move || {
            if selected {
                colors().fill_selected
            } else {
                colors().clear
            }
        })
        .row_feedback()
        .role(AccessibilityRole::Radio)
        .label(label.clone())
        .accessibility_state(move || AccessibilityState {
            checked: Some(if selected {
                Checked::True
            } else {
                Checked::False
            }),
            ..AccessibilityState::default()
        })
        .on_press(move || {
            let uid = uid.clone();
            core(|c| {
                if input {
                    c.set_input_device(uid);
                } else {
                    c.set_output_device(uid);
                }
            });
        })
        .child(view().opacity(if selected { 1.0 } else { 0.0 }).child(icon(
            "check",
            theme::ICON_SM,
            ink,
        )))
        .child(
            text(label)
                .font(font)
                .text_color(ink)
                .one_line()
                .accessibility_elements_hidden(true),
        )
}

/// A hotkey's row, and under it why its key does not act now.
fn key_row(state: State, hotkey: Hotkey) -> View {
    let problem = move || state.talk_settings().row(hotkey)?.problem;
    view()
        .child(separator())
        .child(setting_row(
            scene::key_label(hotkey),
            key_control(state, hotkey),
        ))
        .child(dynamic(move || {
            problem().map(|line| note_row(banner(line, true)))
        }))
}

/// Names the row's key in test ids.
fn key_id(hotkey: Hotkey) -> &'static str {
    match hotkey {
        Hotkey::Talk => "talk",
        Hotkey::Mute => "mute",
        Hotkey::Deafen => "deafen",
    }
}

/// 清除 while a key is bound, then the key's button.
fn key_control(state: State, hotkey: Hotkey) -> View {
    let can_clear = move || {
        let shown = state.talk_settings();
        shown.row(hotkey).is_some_and(|k| k.can_clear)
    };
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_5))
        .child(when(can_clear, move || {
            button(Button::Secondary, strings::CLEAR_KEY)
                .test_id(&format!("clear-{}-key", key_id(hotkey)))
                .on_press(move || {
                    core(|c| c.clear_key(hotkey));
                })
        }))
        .child(key_button(state, hotkey))
}

/// Shows the hotkey's key; a press waits for the next key or mouse
/// button, and a second press, or Esc, stops waiting. It stays while the
/// key changes, so it keeps the focus.
fn key_button(state: State, hotkey: Hotkey) -> View {
    let key = move || state.talk_settings().row(hotkey).cloned();
    let value = move || key().map(|k| k.value).unwrap_or_default();
    let capturing = move || key().is_some_and(|k| k.capturing);
    let off = move || key().is_some_and(|k| !k.can_bind && !k.capturing);
    let at = element_ref();
    view()
        .flex_row()
        .items_center()
        .flex_none()
        .w(px(theme::SETTINGS_CONTROL))
        .h(px(theme::HIT_MIN))
        .px(px(theme::SPACE_5))
        .rounded(px(theme::RADIUS_CONTROL))
        .bg(move || colors().fill_key)
        .border(px(theme::SPACE_HAIRLINE))
        .border_color(move || {
            if capturing() {
                colors().text_primary
            } else {
                colors().clear
            }
        })
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(scene::key_label(hotkey))
        .test_id(&format!("{}-key", key_id(hotkey)))
        .accessibility_value(move || {
            Some(AccessibilityValue {
                text: Some(value().into()),
                ..AccessibilityValue::default()
            })
        })
        .element_ref(&at)
        .disabled(off)
        .opacity(move || theme::dimmed(off()))
        .on_press(move || {
            if untracked(capturing) {
                core(|c| c.cancel_binding());
            } else {
                // The window's capture rule holds only over a view with the
                // focus: without one, Esc would close the window.
                at.focus();
                core(|c| c.bind_key(hotkey));
            }
        })
        .child(
            text(value)
                .font(theme::FONT_BODY)
                .one_line()
                .accessibility_elements_hidden(true),
        )
}

/// Why no key acts now, or why the talk key does not talk. macOS asks for
/// Input Monitoring only on the user's press: of 允许, or of a key row.
fn talk_problem(problem: TalkProblem) -> impl IntoElement {
    note_row(banner(problem.line, true)).child(problem.ask.then(|| {
        button(Button::Secondary, strings::ALLOW).on_press(move || {
            core(|c| c.request_key_access());
        })
    }))
}

/// 通知: 提示音 under 声音, 消息通知 under 消息, and why the system shows
/// no notifications while it is on.
fn notifications(state: State) -> impl IntoElement {
    let notify = move || state.switches().1;
    let permission = signal(Permission::Default);
    notify::check(permission);
    view()
        .child(section_header(strings::SOUND, true))
        .child(setting_row(
            strings::CUES,
            switch(
                strings::CUES,
                move || state.switches().0,
                move |on| {
                    core(|c| c.set_cues(on));
                },
            ),
        ))
        .child(section_header(strings::MESSAGE, false))
        .child(
            setting_row(
                strings::NOTIFY,
                switch(strings::NOTIFY, notify, move |on| {
                    core(|c| notify::set(c, on, permission));
                }),
            )
            .map(state.guide.anchor(GuideTarget::Notifications)),
        )
        .child(dynamic(move || {
            let line = permission_line(notify(), permission.get())?;
            Some(note_row(banner(line, false)))
        }))
}

/// 外观: a card of each look, 跟随系统 showing its two side by side.
fn look(state: State) -> impl IntoElement {
    view().child(section_header(strings::THEME, true)).child(
        view()
            .flex_row()
            .gap(px(theme::SPACE_6))
            .px(px(theme::SPACE_8))
            .role(AccessibilityRole::Radiogroup)
            .label(strings::LOOK)
            .children(Appearance::ALL.map(theme_card))
            .map(state.guide.anchor(GuideTarget::Look)),
    )
}

/// A small window in a look's colors: the rail, the sidebar and the
/// pane, with its name under it.
fn theme_card(a: Appearance) -> impl IntoElement {
    let on = move || theme::picked() == a;
    let looks = match a {
        Appearance::System => vec![Theme::Light, Theme::Dark],
        other => vec![other.theme(false)],
    };
    view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(theme::SPACE_4))
        .tile_feedback()
        .role(AccessibilityRole::Radio)
        .label(a.label())
        .accessibility_state(move || AccessibilityState {
            checked: Some(if on() { Checked::True } else { Checked::False }),
            ..AccessibilityState::default()
        })
        .on_press(move || theme::pick(a))
        .child(
            view()
                .h(px(theme::PREVIEW_HEIGHT))
                .p(px(theme::SPACE_2))
                .rounded(px(theme::RADIUS_WINDOW))
                .border(px(theme::BORDER_STRONG))
                .transition()
                .duration(|| motion::duration(theme::DURATION_RELEASE))
                .scale(move || if on() { motion::scale(1.025) } else { 1.0 })
                .border_color(move || {
                    if on() {
                        colors().action
                    } else {
                        colors().clear
                    }
                })
                .child(
                    view()
                        .flex_1()
                        .flex_row()
                        .rounded(px(theme::RADIUS_CONTROL))
                        .overflow_hidden()
                        .border(px(theme::SPACE_HAIRLINE))
                        .border_color(move || colors().line_border)
                        .children(looks.into_iter().map(|t| {
                            let p = t.palette();
                            view()
                                .flex_1()
                                .flex_row()
                                .bg(p.surface_window)
                                .child(view().w(px(theme::PREVIEW_SIDEBAR)).bg(p.surface_rail))
                                .child(view().w(px(theme::PREVIEW_SIDEBAR)).bg(p.surface_sidebar))
                                .child(
                                    view()
                                        .flex_1()
                                        .m(px(theme::SPACE_3))
                                        .rounded(px(theme::PREVIEW_RADIUS))
                                        .bg(p.surface_input),
                                )
                        })),
                ),
        )
        .child(
            text(a.label())
                .font(theme::FONT_CONTROL)
                .style_with(move |s| {
                    if on() {
                        s.font_weight(theme::weight(theme::WEIGHT_STRONG))
                    } else {
                        s
                    }
                })
                .text_color(move || {
                    if on() {
                        colors().text_primary
                    } else {
                        colors().text_secondary
                    }
                })
                .px(px(theme::SPACE_2))
                .accessibility_elements_hidden(true),
        )
}

/// 身份: this user's picture and name on every server, the status text
/// where a server knows it, and 显示正在玩的游戏 where this device can read
/// the game, then the name on each server where it differs.
fn identity(state: State) -> impl IntoElement {
    let global = move || state.live.global_name();
    let set = move || {
        state
            .live
            .settings
            .with(|s| s.as_ref().is_some_and(|s| s.avatar.is_some()))
    };
    view()
        .child(setting_row(
            strings::AVATAR,
            image_menu(
                move || state.my_face(None, &global()),
                || strings::AVATAR.get().into(),
                AVATAR_WORDS,
                set,
                move || state.live.pick_image(Target::Avatar(None)),
                move || {
                    core(|c| c.set_avatar(None, None));
                },
            ),
        ))
        .child(separator())
        .child(
            setting_row(
                strings::NAME,
                // A name the core would refuse is dropped, and the field shows
                // the kept one again.
                name_field(strings::NAME, global, strings::NAME, move |name| {
                    let _ = core(|c| c.set_name(&name));
                }),
            )
            .map(state.guide.anchor(GuideTarget::Identity)),
        )
        .child(when(
            move || state.live.shows_status(),
            move || {
                view()
                    .child(separator())
                    .child(setting_row(strings::STATUS_TEXT, status_field(state)))
            },
        ))
        .child(when(reads_games, move || share_game(state)))
        .child(dynamic(move || {
            let line = state.live.bad_image_line()?;
            Some(note_row(bad_image(line)))
        }))
        .child(when(
            move || !state.live.servers.get().is_empty(),
            move || {
                view()
                    .child(section_header(strings::NAME_ON_SERVERS, false))
                    .child(each(
                        move || state.live.servers.get(),
                        |s: &Server| s.key,
                        move |s: ReadSignal<Server>, _| override_row(state, s),
                    ))
            },
        ))
        .child(identity_file(state))
}

/// 显示正在玩的游戏, and under it who sees the game and which games show.
fn share_game(state: State) -> impl IntoElement {
    view()
        .child(separator())
        .child(setting_row(
            strings::SHARE_GAME,
            switch(
                strings::SHARE_GAME,
                move || state.live.share_game(),
                move |on| {
                    core(|c| c.set_share_game(on));
                },
            ),
        ))
        .child(
            text(strings::SHARE_GAME_NOTE)
                .font(theme::FONT_NOTE)
                .text_color(move || colors().text_secondary)
                .px(px(theme::SPACE_8))
                .pb(px(theme::SPACE_3))
                .role(AccessibilityRole::Text),
        )
}

/// 身份文件: 导出身份… and 导入身份…, what one device online means, the
/// form of the one pressed, and how the last one ended.
fn identity_file(state: State) -> impl IntoElement {
    let live = state.live;
    let (first, second) = (signal(String::new()), signal(String::new()));
    let open = move |t: fn(&Transfer) -> bool| move || live.transfer.with(t);
    let exporting = open(|t| matches!(t, Transfer::Export { .. }));
    let importing = open(|t| matches!(t, Transfer::Import { .. }));
    let export =
        move || live.export_identity(state, &first.get_untracked(), &second.get_untracked());
    let import = move || live.import_identity(&first.get_untracked(), crate::volume::ask);
    view()
        .child(section_header(strings::IDENTITY_FILE, false))
        .child(
            view()
                .flex_row()
                .gap(px(theme::SPACE_4))
                .px(px(theme::SPACE_8))
                .child(
                    button(Button::Secondary, strings::EXPORT_IDENTITY).on_press(move || {
                        batch(|| {
                            first.set(String::new());
                            second.set(String::new());
                            live.start_export();
                        })
                    }),
                )
                .child(
                    button(Button::Secondary, strings::IMPORT_IDENTITY).on_press(move || {
                        first.set(String::new());
                        live.pick_identity();
                    }),
                ),
        )
        .child(note_row(note(strings::ONE_DEVICE_ONLINE, false)))
        .child(when(exporting, move || {
            view()
                .child(passphrase_row(strings::PASSPHRASE, first, None))
                .child(passphrase_row(
                    strings::PASSPHRASE_AGAIN,
                    second,
                    Some(Box::new(export)),
                ))
                .child(note_row(note(strings::KEEP_IDENTITY_SAFE, false)))
                .child(form_keys(live, strings::EXPORT, export))
        }))
        .child(when(importing, move || {
            view()
                .child(passphrase_row(
                    strings::PASSPHRASE,
                    first,
                    Some(Box::new(import)),
                ))
                .child(form_keys(live, strings::IMPORT, import))
        }))
        .child(dynamic(move || {
            let (line, failed) = live.transfer.with(|t| Some((t.line()?, t.failed())))?;
            Some(note_row(
                note(line, failed)
                    .test_id("identity-line")
                    .accessibility_live_region(|| LiveRegion::Polite),
            ))
        }))
}

/// A field whose text shows as dots, its Enter running `submit`.
fn passphrase_row(
    label: Word,
    typed: Signal<String>,
    submit: Option<Box<dyn Fn()>>,
) -> impl IntoElement {
    setting_row(
        label,
        theme::field()
            .masked(true)
            .value(move || typed.get())
            .on_change(move |v: &str| typed.set(v.to_owned()))
            .on_submit(move |_: &str| {
                if let Some(submit) = &submit {
                    submit();
                }
            })
            .label(label)
            .w(px(theme::FIELD_WIDTH))
            .field(),
    )
}

/// 取消 and the form's own key, `action`, which runs `run`.
fn form_keys(live: Live, action: Word, run: impl Fn() + 'static) -> impl IntoElement {
    view()
        .flex_row()
        .justify_end()
        .gap(px(theme::SPACE_4))
        .px(px(theme::SPACE_8))
        .pt(px(theme::SPACE_4))
        .child(button(Button::Secondary, strings::CANCEL).on_press(move || live.cancel_transfer()))
        .child(button(Button::Primary, action).on_press(run))
}

fn note(line: impl IntoReactive<SharedString>, failed: bool) -> View {
    view()
        .flex_1()
        .child(text(line).font(theme::FONT_BODY).text_color(move || {
            if failed {
                colors().danger
            } else {
                colors().text_secondary
            }
        }))
}

/// One server's own picture and name; empty, the server uses the global
/// ones.
fn override_row(state: State, s: ReadSignal<Server>) -> impl IntoElement {
    let key: ServerKey = s.get_untracked().key;
    let global = move || state.live.global_name();
    setting_row(
        move || s.with(|s| s.label.clone()),
        view()
            .flex_row()
            .items_center()
            .gap(px(theme::SPACE_4))
            .child(image_menu(
                move || {
                    let s = s.get();
                    let name = s.name.clone().unwrap_or_else(global);
                    state.my_face(Some(&s), &name)
                },
                move || s.with(|s| strings::avatar_on(&s.label)),
                AVATAR_WORDS,
                move || s.with(|s| s.avatar.is_some()),
                move || state.live.pick_image(Target::Avatar(Some(key))),
                move || {
                    core(|c| c.set_avatar(Some(key), None));
                },
            ))
            .child(name_field(
                strings::SAME_AS_GLOBAL,
                move || s.get().name.unwrap_or_default(),
                move || s.with(|s| strings::name_on(&s.label)),
                move |name| {
                    let _ = core(|c| c.set_server_name(key, &name, &global()));
                },
            )),
    )
}

/// 状态文字, as a name applies; empty clears it. 设置状态文字… focuses it
/// once the page shows.
fn status_field(state: State) -> impl IntoElement {
    let at = element_ref();
    effect(move || {
        if state.note_asked.get() {
            state.note_asked.set(false);
            task::owned(async move {
                next_frame().await;
                at.focus();
            });
        }
    });
    let note = move || {
        let settings = state.live.settings.get();
        settings.and_then(|s| s.note).unwrap_or_default()
    };
    name_field(strings::STATUS_TEXT, note, strings::STATUS_TEXT, |note| {
        let _ = core(|c| c.set_note(&note));
    })
    .max_length(STATUS_TEXT_CHARS)
    .element_ref(&at)
    .test_id("status-text")
}

/// A name that applies when the field loses the focus or on Enter, so a
/// half-typed name never reaches the core.
fn name_field(
    placeholder: Word,
    value: impl Fn() -> String + Copy + 'static,
    label: impl IntoReactive<SharedString>,
    apply: impl Fn(String) + Copy + 'static,
) -> Input {
    let draft = signal(None::<String>);
    let commit = move || {
        if let Some(d) = draft.get_untracked() {
            draft.set(None);
            apply(d.trim().to_owned());
        }
    };
    theme::field()
        .value(move || draft.get().unwrap_or_else(value))
        .on_change(move |v: &str| draft.set(Some(v.to_owned())))
        .on_submit(move |_: &str| commit())
        .on_blur(commit)
        .placeholder(placeholder)
        .label(label)
        .w(px(theme::FIELD_WIDTH))
        .field()
}
