//! 我, pushed from the dock: this user's face and name with 更换头像,
//! then a row per page of settings, as iOS Settings lists them. 身份:
//! who they are on every server and on each. 语音: noise suppression, echo
//! cancellation, input mode, audio status, and 激活阈值 in 语音激活. 通知: 消息通知 and
//! 提示音. 外观, 语言 and 软件更新. The devices are in the audio panel that the room
//! page's call bar pulls up.

use std::cell::RefCell;
use std::rc::Rc;

use nsh_base::SliderValue;
use nsh_core::prelude::*;

use howl_ui::core::{FieldProblem, Server, VERSION};
use howl_ui::core::{LEVEL_FLOOR, Threshold};
use howl_ui::feeds::Feed;
use howl_ui::images::{self, Target};
use howl_ui::language::{self, Language, Word};
use howl_ui::live::core;
use howl_ui::motion::{self, Feedback};
use howl_ui::notify::{self, Permission, permission_line};
use howl_ui::onboarding::{Layout, Target as GuideTarget};
use howl_ui::scene::{self, GateControl, TRANSMITS, db_label, transmit_label};
use howl_ui::strings;
use howl_ui::task::{outlive, owned};
use howl_ui::theme::{
    self, Appearance, PHONE, SPACE_2, SPACE_4, SPACE_6, SPACE_10, colors, dimmed, weight,
};
use howl_ui::update::{InstallOutcome, UpdateStatus, can_self_install};

use crate::look::{avatar, label, reach};
use crate::parts::{
    Surface, Tile, bad_image, card, choices, group, item, link, menu_key, picture_menu, side_page,
    slider_thumb, toggle,
};
use crate::state::{Page, Setting, Side, State, seen};

impl Setting {
    /// In the order 我 lists them: 身份 alone, then the rest.
    pub const ALL: [Setting; 6] = [
        Setting::Identity,
        Setting::Voice,
        Setting::Notifications,
        Setting::Look,
        Setting::Language,
        Setting::Update,
    ];

    fn title(self) -> Word {
        match self {
            Setting::Identity => strings::IDENTITY,
            Setting::Voice => strings::VOICE,
            Setting::Notifications => strings::NOTIFICATIONS,
            Setting::Look => strings::LOOK,
            Setting::Language => strings::LANGUAGE,
            Setting::Update => strings::UPDATE,
        }
    }

    fn tile(self) -> Tile {
        let (glyph, fill): (_, fn(&theme::Palette) -> Rgba) = match self {
            Setting::Identity => ("user", |c| c.icon_tile_orange),
            Setting::Voice => ("mic", |c| c.icon_tile_green),
            Setting::Notifications => ("bell", |c| c.icon_tile_red),
            Setting::Look => ("contrast", |c| c.icon_tile_blue),
            Setting::Language => ("globe", |c| c.icon_tile_purple),
            Setting::Update => ("rotate", |c| c.icon_tile_green),
        };
        Tile { glyph, fill }
    }

    /// The page's key on the stack, which is its row's id too, and the
    /// page's id.
    fn ids(self) -> (&'static str, &'static str) {
        match self {
            Setting::Identity => ("me-identity", "page-me-identity"),
            Setting::Voice => ("me-voice", "page-me-voice"),
            Setting::Notifications => ("me-notifications", "page-me-notifications"),
            Setting::Look => ("me-look", "page-me-look"),
            Setting::Language => ("me-language", "page-me-language"),
            Setting::Update => ("me-update", "page-me-update"),
        }
    }

    /// What its row says is set now, where one choice of a few is.
    fn value(self, state: State) -> Option<SharedString> {
        match self {
            Setting::Voice => state
                .live
                .settings
                .with(|s| s.as_ref().map(|s| transmit_label(s.transmit).get().into())),
            Setting::Look => Some(theme::picked().label().get().into()),
            Setting::Language => Some(strings::language_name(language::picked()).get().into()),
            Setting::Update => Some(match state.updater.available_version() {
                Some(v) => strings::new_version_badge(v).into(),
                None => strings::version_tag(VERSION).into(),
            }),
            Setting::Identity | Setting::Notifications => None,
        }
    }
}

pub fn page(state: State) -> impl IntoElement {
    let name = move || state.live.global_name();
    let row = move |setting: Setting, first: bool| {
        link(first, setting.tile(), setting.title(), move || {
            setting.value(state)
        })
        .test_id(setting.ids().0)
        .on_press(move || state.open_setting(setting))
        .when(
            setting == Setting::Voice,
            state.guide.anchor(GuideTarget::MeVoice),
        )
    };
    let [identity, rest @ ..] = Setting::ALL;
    let groups = view()
        .child(profile(state, name))
        .child(bad_image(state))
        .child(card(row(identity, true)))
        .child(card(view().children(
            rest.iter().enumerate().map(|(i, &s)| row(s, i == 0)),
        )));
    side_page(
        state,
        Side::Me(None),
        strings::ME,
        form(state, Page::Me, groups),
    )
}

/// The page of `setting`, pushed over 我.
pub fn setting_page(state: State, setting: Setting) -> impl IntoElement {
    let content = match setting {
        Setting::Identity => identity(state).into_element(),
        Setting::Voice => voice(state).into_element(),
        Setting::Notifications => notifications(state).into_element(),
        Setting::Look => card(choice_group(
            strings::LOOK,
            "look",
            choices(
                true,
                Appearance::ALL,
                Appearance::label,
                || Some(theme::picked()),
                theme::pick,
            ),
        ))
        .map(state.guide.anchor(GuideTarget::Look))
        .into_element(),
        Setting::Language => card(choice_group(
            strings::LANGUAGE,
            "language",
            choices(
                true,
                Language::ALL,
                strings::language_name,
                || Some(language::picked()),
                language::pick,
            ),
        ))
        .map(state.guide.anchor(GuideTarget::Language))
        .into_element(),
        Setting::Update => update(state).into_element(),
    };
    let (key, id) = setting.ids();
    let groups = form(state, Page::Setting(setting), view().child(content));
    crate::parts::page(key, setting.title(), Surface::Form, groups)
        .test_id(id)
        .on_dismiss(move || state.back_from(Page::Setting(setting)))
}

pub fn tour(state: State) -> impl IntoElement {
    let visible = move || {
        if !seen() || state.sheet.get().is_some() || state.live.viewed().is_some() {
            return None;
        }
        let page = state.top();
        if page == Page::Root && (!state.live.phase().connected() || keyboard_height().0 > 0.0) {
            return None;
        }
        Some(page)
    };
    state.guide.tour(
        Layout::Phone,
        [
            (Page::Root, GuideTarget::Dock),
            (Page::Me, GuideTarget::MeVoice),
            (Page::Setting(Setting::Voice), GuideTarget::Voice),
            (
                Page::Setting(Setting::Notifications),
                GuideTarget::Notifications,
            ),
            (Page::Setting(Setting::Look), GuideTarget::Look),
            (Page::Setting(Setting::Identity), GuideTarget::Identity),
            (Page::Setting(Setting::Language), GuideTarget::Language),
            (Page::Setting(Setting::Update), GuideTarget::Update),
        ],
        visible,
        move |page| match page {
            Some(Page::Setting(next)) => state.show_side(Side::Me(Some(next))),
            None => batch(|| {
                state.back_from(state.top());
                state.back_from(Page::Me);
            }),
            _ => {}
        },
    )
}

/// A page's groups, which scroll; the last ends clear of the room
/// `dock::room` keeps at the page's bottom.
fn form(state: State, page: Page, groups: View) -> impl IntoElement {
    scroll()
        .flex_1()
        .map(move |scroll| state.guide.follow(scroll))
        .child(
            groups
                .gap(px(SPACE_10))
                .pt(px(SPACE_2))
                .pb(move || px(crate::dock::room(state, page))),
        )
}

/// The name everywhere, why a picture was of no use, and each server's own
/// name and avatar.
fn identity(state: State) -> impl IntoElement {
    let name = move || state.live.global_name();
    view()
        .gap(px(SPACE_10))
        .child(bad_image(state))
        .child(
            card(name_row(
                true,
                Some(strings::NAME.into_reactive()),
                Field {
                    label: strings::NAME.into_reactive(),
                    placeholder: Word::default(),
                    test_id: "name",
                    error_id: None,
                },
                name,
                |t| core(|c| c.set_name(t)),
                None,
            ))
            .map(state.guide.anchor(GuideTarget::Identity)),
        )
        .child(when(
            move || !state.live.servers.get().is_empty(),
            move || {
                group(
                    strings::NAME_ON_SERVERS,
                    view().child(each(
                        move || state.live.servers.get(),
                        |s: &Server| s.key,
                        move |s: ReadSignal<Server>, i| {
                            server_name_row(state, s, i.get_untracked() == 0)
                        },
                    )),
                )
            },
        ))
}

/// 消息通知 with what the system allows under it, and 提示音.
fn notifications(state: State) -> impl IntoElement {
    let l = &PHONE;
    let notify = move || {
        state
            .live
            .settings
            .with(|s| s.as_ref().is_some_and(|s| s.notify))
    };
    let cues = move || {
        state
            .live
            .settings
            .with(|s| s.as_ref().is_some_and(|s| s.cues))
    };
    let permission = signal(Permission::Default);
    notify::check(permission);
    card(
        view()
            .child(
                item(true)
                    .map(state.guide.anchor(GuideTarget::Notifications))
                    .child(label(strings::NOTIFY, l.row_title).flex_1())
                    .child(toggle(strings::NOTIFY, notify, move |on| {
                        core(|c| notify::set(c, on, permission));
                    })),
            )
            .child(dynamic(move || {
                permission_line(notify(), permission.get()).map(|line| {
                    item(false)
                        .child(label(line, l.body).text_color(move || colors().text_secondary))
                })
            }))
            .child(
                item(false)
                    .child(label(strings::CUES, l.row_title).flex_1())
                    .child(toggle(strings::CUES, cues, |on| {
                        core(|c| c.set_cues(on));
                    })),
            ),
    )
}

fn install_update(state: State) {
    state.updater.install(|outcome| match outcome {
        InstallOutcome::OpenPath(path) => {
            outlive(async move {
                let _ = open_path(path).await;
            });
        }
        InstallOutcome::Restart | InstallOutcome::Quit | InstallOutcome::HandedOff => {}
    });
}

/// 软件更新: current version, check/install actions, and release notes.
fn update(state: State) -> impl IntoElement {
    let l = &PHONE;
    let action_card = card(
        view()
            .child(
                item(true)
                    .child(label(strings::CURRENT_VERSION, l.row_title).flex_1())
                    .child(
                        label(strings::version_tag(VERSION), l.row_title)
                            .text_color(move || colors().text_secondary),
                    ),
            )
            .child(dynamic(move || match state.updater.status.get() {
                UpdateStatus::Checking => Some(
                    item(false)
                        .child(
                            label(strings::CHECKING_UPDATE, l.row_title)
                                .text_color(move || colors().text_secondary),
                        )
                        .into_element(),
                ),
                UpdateStatus::Downloading {
                    received, total, ..
                } => Some(
                    item(false)
                        .child(
                            label(strings::downloading_update(received, total), l.row_title)
                                .text_color(move || colors().text_secondary),
                        )
                        .into_element(),
                ),
                UpdateStatus::Installing { .. } => Some(
                    item(false)
                        .child(
                            label(strings::INSTALLING_UPDATE, l.row_title)
                                .text_color(move || colors().text_secondary),
                        )
                        .into_element(),
                ),
                UpdateStatus::Available(u) => {
                    let button = if can_self_install() {
                        strings::UPDATE_NOW
                    } else {
                        strings::DOWNLOAD_UPDATE
                    };
                    Some(
                        view()
                            .child(
                                item(false).child(
                                    label(strings::update_available(u.version), l.body)
                                        .text_color(move || colors().text_secondary),
                                ),
                            )
                            .child(
                                item(false)
                                    .row_feedback()
                                    .role(AccessibilityRole::Button)
                                    .label(button)
                                    .test_id("install-update")
                                    .on_press(move || install_update(state))
                                    .child(
                                        label(button, l.row_title)
                                            .font_weight(weight(l.semibold))
                                            .text_color(move || colors().action)
                                            .accessibility_elements_hidden(true),
                                    ),
                            )
                            .into_element(),
                    )
                }
                UpdateStatus::Idle
                | UpdateStatus::UpToDate
                | UpdateStatus::HandedOff { .. }
                | UpdateStatus::Failed { .. } => Some(
                    item(false)
                        .row_feedback()
                        .role(AccessibilityRole::Button)
                        .label(strings::CHECK_UPDATE)
                        .test_id("check-update")
                        .on_press(move || state.updater.check_now())
                        .child(
                            label(strings::CHECK_UPDATE, l.row_title)
                                .font_weight(weight(l.semibold))
                                .text_color(move || colors().action)
                                .accessibility_elements_hidden(true),
                        )
                        .into_element(),
                ),
            })),
    );
    view()
        .gap(px(SPACE_10))
        .child(action_card.map(state.guide.anchor(GuideTarget::Update)))
        .child(dynamic(move || match state.updater.status.get() {
            UpdateStatus::UpToDate => Some(
                card(item(true).child(
                    label(strings::UP_TO_DATE, l.body).text_color(move || colors().text_secondary),
                ))
                .into_element(),
            ),
            UpdateStatus::Available(u) => Some(
                card(
                    item(true)
                        .row_feedback()
                        .role(AccessibilityRole::Button)
                        .label(strings::RELEASE_NOTES)
                        .test_id("update-notes")
                        .on_press(move || {
                            let url = u.notes_url.clone();
                            owned(async move {
                                let _ = open_url(&url).await;
                            });
                        })
                        .child(
                            label(strings::RELEASE_NOTES, l.row_title)
                                .flex_1()
                                .text_color(move || colors().action)
                                .accessibility_elements_hidden(true),
                        ),
                )
                .into_element(),
            ),
            UpdateStatus::HandedOff { .. } => Some(
                card(
                    item(true).child(
                        label(strings::INSTALLER_OPENED, l.body)
                            .text_color(move || colors().text_secondary),
                    ),
                )
                .into_element(),
            ),
            UpdateStatus::Failed { kind, notes_url } => Some(
                card(
                    view()
                        .child(item(true).child(
                            label(kind.message(), l.body).text_color(move || colors().danger),
                        ))
                        .child(dynamic(move || {
                            let url = notes_url.clone()?;
                            Some(
                                item(false)
                                    .row_feedback()
                                    .role(AccessibilityRole::Button)
                                    .label(strings::OPEN_RELEASE_PAGE)
                                    .test_id("update-release-page")
                                    .on_press(move || {
                                        let url = url.clone();
                                        owned(async move {
                                            let _ = open_url(&url).await;
                                        });
                                    })
                                    .child(
                                        label(strings::OPEN_RELEASE_PAGE, l.row_title)
                                            .flex_1()
                                            .text_color(move || colors().action)
                                            .accessibility_elements_hidden(true),
                                    ),
                            )
                        })),
                )
                .into_element(),
            ),
            UpdateStatus::Idle
            | UpdateStatus::Checking
            | UpdateStatus::Downloading { .. }
            | UpdateStatus::Installing { .. } => None,
        }))
}

/// The rows of one choice, named for screen readers and tests.
fn choice_group(what: Word, id: &'static str, rows: Vec<View>) -> impl IntoElement {
    view()
        .role(AccessibilityRole::Radiogroup)
        .label(what)
        .test_id(id)
        .children(rows)
}

/// One server's own avatar and name; without them, the server shows the
/// global ones.
fn server_name_row(state: State, s: ReadSignal<Server>, first: bool) -> impl IntoElement {
    let key = s.get_untracked().key;
    let place = s.get_untracked().label;
    name_row(
        first,
        Some(Reactive::Static(place.clone().into())),
        Field {
            label: (move || strings::name_on(&place)).into_reactive(),
            placeholder: strings::SAME_AS_GLOBAL,
            test_id: "server-name",
            error_id: None,
        },
        move || s.get().name.unwrap_or_default(),
        move |t| core(|c| c.set_server_name(key, t, &state.live.global_name())),
        Some(server_avatar(state, s).into_element()),
    )
}

/// The face this user shows on server `s`, as `avatar_row`'s: a tap
/// opens the system's menu to choose the server's own picture, or to
/// remove it.
fn server_avatar(state: State, s: ReadSignal<Server>) -> impl IntoElement {
    let l = &PHONE;
    let key = s.get_untracked().key;
    let name = move || {
        Some(SharedString::from(strings::avatar_on(
            &s.with(|s| s.label.clone()),
        )))
    };
    let face = move || {
        let s = s.get();
        let name = s.name.clone().unwrap_or_else(|| state.live.global_name());
        images::my_face(state.live.settings.get().as_ref(), Some(&s), &name)
    };
    menu_key()
        .items(move || {
            let set = s.with(|s| s.avatar.is_some());
            picture_menu(strings::CHOOSE_AVATAR, strings::REMOVE_AVATAR, set)
        })
        .title(name)
        .accessibility_label(name)
        .test_id("server-avatar")
        .on_select(move |choice: &SharedString| match choice.as_ref() {
            "choose" => state.live.pick_image(Target::Avatar(Some(key))),
            _ => {
                core(|c| c.set_avatar(Some(key), None));
            }
        })
        // The face is smaller than a finger; its box is the touch target,
        // and the face ends where the global row's does.
        .child(
            view()
                .w(px(l.touch))
                .h(px(l.touch))
                .mr(px(-reach(l.settings_avatar).top.0))
                .items_center()
                .justify_center()
                .child(avatar(face, l.settings_avatar, || false)),
        )
}

/// What a name field says of itself.
pub(crate) struct Field {
    pub(crate) label: Reactive<SharedString>,
    pub(crate) placeholder: Word,
    pub(crate) test_id: &'static str,
    pub(crate) error_id: Option<&'static str>,
}

/// A name the user types: kept when they leave the field or close the
/// sheet, as the platforms keep a field's edit; a name the core would
/// refuse stays in the field with the reason below it. `apply` is `None`
/// with no core. `end` follows the field.
pub(crate) fn name_row(
    first: bool,
    title: Option<Reactive<SharedString>>,
    field: Field,
    value: impl Fn() -> String + Copy + 'static,
    apply: impl Fn(&str) -> Option<Result<(), FieldProblem>> + Copy + 'static,
    end: Option<AnyElement>,
) -> impl IntoElement {
    let l = &PHONE;
    let draft = signal(None::<String>);
    let problem = signal(None::<Word>);
    // The sheet's signals are gone by the time it closes, so the close
    // keeps its own copy of the edit.
    let typed = Rc::new(RefCell::new(None::<String>));
    let closing = typed.clone();
    let kept = typed.clone();
    let keep = Rc::new(move || {
        if let Some(t) = draft.get_untracked() {
            match apply(&t) {
                Some(Ok(())) => {
                    draft.set(None);
                    kept.take();
                }
                Some(Err(why)) => problem.set(Some(why.line())),
                None => {}
            }
        }
    });
    let submit = keep.clone();
    cleanup(move || {
        if let Some(t) = closing.take() {
            apply(&t);
        }
    });
    let row_title = title.clone();
    let error_id = field.error_id;
    let input = theme::field()
        .flex_1()
        .h(px(l.item))
        .text_size(px(l.row_title))
        .value(move || draft.get().unwrap_or_else(value))
        .placeholder(field.placeholder)
        .role(AccessibilityRole::Textbox)
        .label(field.label)
        .test_id(field.test_id)
        .return_key_type(ReturnKeyType::Done)
        .on_change(move |t: &str| {
            draft.set(Some(t.to_owned()));
            *typed.borrow_mut() = Some(t.to_owned());
            problem.set(None);
        })
        .on_submit(move |_: &str| submit())
        .on_blur(move || keep());
    let input = if title.is_some() {
        input
            .min_w(px(l.field_min))
            .text_color(move || colors().text_secondary)
    } else {
        input
    };
    view()
        .child(
            item(first)
                // A server's name may take the whole row: it ends short,
                // and the field and `end` keep their room.
                .children(row_title.map(|t| {
                    label(t, l.row_title)
                        .truncate()
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                }))
                .child(input)
                .children(end),
        )
        .child(when(
            move || problem.get().is_some(),
            move || {
                let err = label(move || problem.get().unwrap_or_default().get(), l.body)
                    .text_color(move || colors().text_secondary);
                item(false).child(if let Some(id) = error_id {
                    err.test_id(id)
                } else {
                    err
                })
            },
        ))
}

/// This user's big face and name, and 更换头像, which opens the
/// system's menu: choose a picture for every server without one of its
/// own, or remove the one set.
fn profile(state: State, name: impl Fn() -> String + Copy + 'static) -> impl IntoElement {
    let l = &PHONE;
    let set = move || {
        let settings = state.live.settings.get();
        settings.is_some_and(|s| s.avatar.is_some())
    };
    let face = move || images::my_face(state.live.settings.get().as_ref(), None, &name());
    view()
        .items_center()
        .gap(px(SPACE_4))
        .pt(px(SPACE_6))
        .child(avatar(face, l.card_avatar, || false))
        .child(
            label(name, l.big_name)
                .font_weight(weight(l.semibold))
                .role(AccessibilityRole::Header),
        )
        .child(
            menu_key()
                .items(move || picture_menu(strings::CHOOSE_AVATAR, strings::REMOVE_AVATAR, set()))
                .title(strings::AVATAR)
                .accessibility_label(strings::CHOOSE_AVATAR)
                .test_id("avatar")
                .on_select(move |choice: &SharedString| match choice.as_ref() {
                    "choose" => state.live.pick_image(Target::Avatar(None)),
                    _ => {
                        core(|c| c.set_avatar(None, None));
                    }
                })
                .h(px(l.profile_button))
                .px(px(l.profile_button_pad))
                .rounded_full()
                .justify_center()
                .bg(move || colors().fill_control)
                .child(
                    label(strings::CHOOSE_AVATAR, l.body)
                        .font_weight(weight(l.semibold))
                        .text_color(move || colors().text_control)
                        .accessibility_elements_hidden(true),
                ),
        )
}

/// Noise suppression, echo cancellation and why the user cannot talk, with the way to the
/// system's settings where they allow the microphone, and a line when the
/// system did not open them; the input mode (the phone talks by the 按住说话
/// button in a call: no key to bind); and 激活阈值 in 语音激活.
fn voice(state: State) -> impl IntoElement {
    let l = &PHONE;
    let error = move || state.live.voice_settings().error;
    let unopened = signal(false);
    let problems = card(
        view()
            .child(
                item(true)
                    .child(label(strings::NOISE_SUPPRESSION, l.row_title).flex_1())
                    .child(toggle(
                        strings::NOISE_SUPPRESSION,
                        move || state.live.voice_settings().denoise,
                        |on| {
                            core(|c| c.set_denoise(on));
                        },
                    )),
            )
            .child(
                item(false)
                    .child(label(strings::ECHO_CANCELLATION, l.row_title).flex_1())
                    .child(toggle(
                        strings::ECHO_CANCELLATION,
                        move || state.live.voice_settings().echo_cancel,
                        |on| {
                            core(|c| c.set_echo_cancel(on));
                        },
                    )),
            )
            .child(when(
                move || error().is_some(),
                move || {
                    let why = move || error().unwrap_or_default();
                    item(false).child(
                        label(move || why().get(), l.row_title)
                            .flex_1()
                            .text_color(move || colors().danger)
                            .role(AccessibilityRole::Alert)
                            .label(move || why().get()),
                    )
                },
            ))
            .child(when(
                move || state.live.voice_settings().allow_mic,
                move || {
                    item(false)
                        .role(AccessibilityRole::Button)
                        .map(state.guide.anchor(GuideTarget::Permission))
                        .label(strings::OPEN_SYSTEM_SETTINGS)
                        .row_feedback()
                        .on_press(move || {
                            unopened.set(false);
                            let opened = open_app_settings();
                            owned(async move { unopened.set(!matches!(opened.await, Ok(true))) });
                        })
                        .child(
                            label(strings::OPEN_SYSTEM_SETTINGS, l.row_title)
                                .flex_1()
                                .text_color(move || colors().action),
                        )
                },
            ))
            .child(when(
                move || unopened.get() && state.live.voice_settings().allow_mic,
                move || {
                    item(false).child(
                        label(strings::SYSTEM_SETTINGS_UNOPENED, l.row_title)
                            .flex_1()
                            .text_color(move || colors().danger)
                            .role(AccessibilityRole::Alert)
                            .label(strings::SYSTEM_SETTINGS_UNOPENED),
                    )
                },
            )),
    );
    let has_threshold = move || state.live.voice_settings().gate.is_some();
    motion::arrange_on(has_threshold);
    let mode = group(
        strings::INPUT_MODE,
        view()
            .map(state.guide.anchor(GuideTarget::Voice))
            .children(choices(
                true,
                TRANSMITS,
                transmit_label,
                move || state.live.settings.with(|s| s.as_ref().map(|s| s.transmit)),
                |t| {
                    core(|c| c.set_transmit(t));
                },
            )),
    );
    view()
        .gap(px(SPACE_10))
        .child(problems)
        .child(mode)
        .child(when(has_threshold, move || {
            motion::reveal(threshold(state))
        }))
}

/// 激活阈值, in 语音激活: the 自动 row with its switch, then the
/// microphone's level with the threshold's mark across it, in the accent
/// color while the voice goes out. A move of the mark sets the threshold
/// there and turns 自动 off; while 自动 is on, the mark shows dimmed where
/// it would start. The level comes only while this group shows and the
/// app is in front.
fn threshold(state: State) -> impl IntoElement {
    let l = &PHONE;
    // The group shows only in 语音激活, where the gate is there.
    let gate = move || {
        let gate = state.live.voice_settings().gate;
        gate.unwrap_or(GateControl {
            auto: true,
            db: LEVEL_FLOOR,
        })
    };
    let meter = move || scene::meter(state.live.meter.get());
    state.live.shows(Feed::Meter, seen);
    let db_ref = element_ref();
    group(
        strings::VOICE_THRESHOLD,
        view()
            .child(
                item(true)
                    .child(label(strings::THRESHOLD_AUTO, l.row_title).flex_1())
                    .child(toggle(
                        strings::THRESHOLD_AUTO,
                        move || gate().auto,
                        move |_| {
                            let to = untracked(gate).toggled();
                            core(|c| c.set_threshold(to));
                        },
                    )),
            )
            .child(
                item(false)
                    .child(
                        view()
                            .flex_1()
                            .h(px(l.touch))
                            .justify_center()
                            .child(
                                view()
                                    .absolute()
                                    .left(px(0.0))
                                    .right(px(0.0))
                                    .h(px(l.track))
                                    .rounded_full()
                                    .overflow_hidden()
                                    .bg(move || colors().line_strong)
                                    .test_id("meter")
                                    .child(
                                        view()
                                            .h_full()
                                            .w(move || relative(meter().fill))
                                            .test_id("meter-level")
                                            .bg(move || {
                                                if meter().open {
                                                    colors().accent
                                                } else {
                                                    colors().text_secondary
                                                }
                                            }),
                                    ),
                            )
                            .child(
                                nsh_base::slider()
                                    .min(f64::from(LEVEL_FLOOR))
                                    .max(0.0)
                                    .step(1.0)
                                    .value(move || Some(SliderValue::Single(f64::from(gate().db))))
                                    .accessibility_label(strings::VOICE_THRESHOLD)
                                    .accessibility_described_by(db_ref)
                                    .test_id("threshold")
                                    .opacity(move || dimmed(gate().auto))
                                    .track_style(move |s| s.h(px(l.touch)).justify_center())
                                    .indicator_style(move |s| s.h(px(l.track)).bg(colors().clear))
                                    .range_style(move |s| s.h(px(l.track)).bg(colors().clear))
                                    .thumb_style(move |s| slider_thumb(s).w(px(l.threshold_mark)))
                                    .render_thumb(|_: &nsh_base::SliderThumbContext| {
                                        motion::slider_thumb().bg(|| colors().action)
                                    })
                                    .on_change(move |v: &SliderValue| {
                                        if let SliderValue::Single(db) = *v {
                                            let db = db.round() as i8;
                                            core(|c| c.set_threshold(Threshold::Level(db)));
                                        }
                                    }),
                            ),
                    )
                    .child(
                        label(move || db_label(gate().db), l.row_title)
                            .tabular_nums()
                            .text_color(move || colors().text_secondary)
                            .element_ref(&db_ref),
                    ),
            ),
    )
}
