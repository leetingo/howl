//! 我, pushed from the dock: this user's face and name with 更换头像,
//! then a row per page of settings, as iOS Settings lists them. 状态:
//! 在线, 暂离 or 请勿打扰 and the status text, where a server knows them.
//! 个人资料: who they are on every server and on each. 语音: noise suppression,
//! echo cancellation, input mode, audio status, and 激活阈值 in 语音激活.
//! 通知: 消息通知 and 提示音. 外观, 语言 and 软件更新. The devices are in the
//! audio panel that the room page's call bar pulls up.

use nsh_base::SliderValue;
use nsh_core::LiveRegion;
use nsh_core::prelude::*;

use howl_ui::core::{FieldProblem, MAX_NAME_CHARS, Server, VERSION};
use howl_ui::core::{LEVEL_FLOOR, Threshold};
use howl_ui::edit::Edit;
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
use howl_ui::transfer::Transfer;
use howl_ui::update::{InstallOutcome, UpdateStatus, can_self_install};

use crate::look::{avatar, avatar_on, label, reach};
use crate::parts::{
    Surface, Tile, bad_image, card, choices, footer, group, item, link, menu_key, picture_menu,
    side_page, slider_thumb, text_key, toggle,
};
use crate::state::{Page, Setting, Side, State, seen};

impl Setting {
    /// In the order 我 lists them: 状态 and 个人资料, then the rest.
    pub const ALL: [Setting; 7] = [
        Setting::Status,
        Setting::Identity,
        Setting::Voice,
        Setting::Notifications,
        Setting::Look,
        Setting::Language,
        Setting::Update,
    ];

    fn title(self) -> Word {
        match self {
            Setting::Status => strings::STATUS,
            Setting::Identity => strings::PROFILE,
            Setting::Voice => strings::VOICE,
            Setting::Notifications => strings::NOTIFICATIONS,
            Setting::Look => strings::LOOK,
            Setting::Language => strings::LANGUAGE,
            Setting::Update => strings::UPDATE,
        }
    }

    fn tile(self) -> Tile {
        let (glyph, fill): (_, fn(&theme::Palette) -> Rgba) = match self {
            Setting::Status => ("clock", |c| c.icon_tile_purple),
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
            Setting::Status => ("me-status", "page-me-status"),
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
            Setting::Status => Some(
                (state.live.settings)
                    .with(|s| scene::status_value(s.as_ref()))
                    .get()
                    .into(),
            ),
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
    let [status, identity, rest @ ..] = Setting::ALL;
    // A server before wire revision 3 shows everyone online: no status to
    // set there.
    let shows_status = computed(move || state.live.shows_status());
    let groups = view()
        .child(profile(state, name))
        .child(bad_image(state))
        .child(card(
            view()
                .child(when(move || shows_status.get(), move || row(status, true)))
                .child(dynamic(move || {
                    Some(row(identity, !shows_status.get()).into_element())
                })),
        ))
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
        Setting::Status => status(state).into_element(),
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

/// The tour's pages in its order, each with what its step points at.
const TOUR: [(Page, GuideTarget); 8] = [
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
];

/// The page the tour may show a step on: the top one, unless something
/// covers it.
fn toured(state: State) -> Option<Page> {
    if !seen() || state.sheet.get().is_some() || state.live.viewed().is_some() {
        return None;
    }
    let page = state.top();
    if page == Page::Root && (!state.live.phase().connected() || keyboard_height().0 > 0.0) {
        return None;
    }
    Some(page)
}

pub fn tour(state: State) -> impl IntoElement {
    state.guide.tour(
        Layout::Phone,
        TOUR,
        move || toured(state),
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

/// The guide's room on `page`, one of the tour's, while its step shows
/// there. It ends `below` points above the page's bottom edge.
pub fn guide_room(
    state: State,
    page: Page,
    below: impl Fn() -> f32 + Copy + 'static,
) -> impl IntoElement {
    when(
        move || state.guide.settings() && toured(state) == Some(page),
        move || state.guide.room().mb(move || px(below())),
    )
}

/// A page's groups, which scroll; the last ends clear of the room
/// `dock::room` keeps at the page's bottom. During the tour the guide's
/// room sits under them, above the keyboard.
fn form(state: State, page: Page, groups: View) -> impl IntoElement {
    view()
        .flex_1()
        .child(
            scroll()
                .flex_1()
                .map(move |scroll| state.guide.follow(scroll))
                .child(
                    groups
                        .gap(px(SPACE_10))
                        .pt(px(SPACE_2))
                        .pb(move || px(crate::dock::room(state, page))),
                ),
        )
        .child(guide_room(state, page, move || {
            crate::dock::room(state, page).max(keyboard_height().0)
        }))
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
                    max: None,
                    corrects: false,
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
        .child(identity_file(state))
}

/// 身份文件: 导出身份… and 导入身份…, the form of the one pressed, how the
/// last one ended, and what one device online means.
fn identity_file(state: State) -> impl IntoElement {
    let l = &PHONE;
    let live = state.live;
    let (first, second) = (signal(String::new()), signal(String::new()));
    let open = move |t: fn(&Transfer) -> bool| move || live.transfer.with(t);
    let exporting = open(|t| matches!(t, Transfer::Export { .. }));
    let importing = open(|t| matches!(t, Transfer::Import { .. }));
    let export =
        move || live.export_identity(state, &first.get_untracked(), &second.get_untracked());
    let import = move || live.import_identity(&first.get_untracked(), crate::admin::ask);
    cleanup(move || live.leave_transfer());
    let rows = view()
        .child(action_row(
            true,
            strings::EXPORT_IDENTITY,
            "export-identity",
            move || {
                batch(|| {
                    first.set(String::new());
                    second.set(String::new());
                    live.start_export();
                })
            },
        ))
        .child(action_row(
            false,
            strings::IMPORT_IDENTITY,
            "import-identity",
            move || {
                first.set(String::new());
                live.pick_identity();
            },
        ))
        .child(when(exporting, move || {
            view()
                .child(passphrase_row(strings::PASSPHRASE, "passphrase", first))
                .child(passphrase_row(
                    strings::PASSPHRASE_AGAIN,
                    "passphrase-again",
                    second,
                ))
                .child(action_row(false, strings::EXPORT, "export", export))
                .child(action_row(
                    false,
                    strings::CANCEL,
                    "cancel-identity",
                    move || live.cancel_transfer(),
                ))
        }))
        .child(when(importing, move || {
            view()
                .child(passphrase_row(strings::PASSPHRASE, "passphrase", first))
                .child(action_row(false, strings::IMPORT, "import", import))
                .child(action_row(
                    false,
                    strings::CANCEL,
                    "cancel-identity",
                    move || live.cancel_transfer(),
                ))
        }))
        .child(dynamic(move || {
            let (line, failed) = live.transfer.with(|t| Some((t.line()?, t.failed())))?;
            Some(
                item(false).child(
                    label(line, l.body)
                        .test_id("identity-line")
                        .accessibility_live_region(|| LiveRegion::Polite)
                        .text_color(move || match failed {
                            true => colors().danger,
                            false => colors().text_secondary,
                        }),
                ),
            )
        }));
    view()
        .child(group(strings::IDENTITY_FILE, rows))
        .child(footer(strings::ONE_DEVICE_ONLINE))
        .child(when(exporting, || footer(strings::KEEP_IDENTITY_SAFE)))
}

/// A row that runs `press`, its title in the action color.
fn action_row(
    first: bool,
    title: Word,
    id: &'static str,
    press: impl Fn() + 'static,
) -> impl IntoElement {
    let l = &PHONE;
    item(first)
        .row_feedback()
        .role(AccessibilityRole::Button)
        .label(title)
        .test_id(id)
        .on_press(press)
        .child(
            label(title, l.row_title)
                .flex_1()
                .text_color(move || colors().action)
                .accessibility_elements_hidden(true),
        )
}

/// A row whose field shows what is typed as dots.
fn passphrase_row(title: Word, id: &'static str, typed: Signal<String>) -> impl IntoElement {
    let l = &PHONE;
    item(false).child(
        theme::field()
            .flex_1()
            .h(px(l.item))
            .text_size(px(l.row_title))
            .masked(true)
            .value(move || typed.get())
            .on_change(move |t: &str| typed.set(t.to_owned()))
            .placeholder(title)
            .role(AccessibilityRole::Textbox)
            .label(title)
            .test_id(id)
            .return_key_type(ReturnKeyType::Done),
    )
}

/// 在线, 暂离 or 请勿打扰, the one chosen checked, then the status text,
/// which every server that knows them shows with it.
fn status(state: State) -> impl IntoElement {
    let choices = move || {
        state
            .live
            .settings
            .with(|s| scene::status_choices(s.as_ref()))
    };
    let note = move || {
        (state.live.settings).with(|s| s.as_ref().and_then(|s| s.note.clone()).unwrap_or_default())
    };
    let rows = untracked(choices).into_iter().enumerate().map(|(i, c)| {
        let chosen = move || choices()[i].chosen;
        crate::parts::choice(i == 0, c.label, c.detail, chosen, move || {
            core(|core| core.set_availability(c.availability));
        })
    });
    view()
        .gap(px(SPACE_10))
        .child(card(choice_group(
            strings::STATUS,
            "status",
            rows.collect(),
        )))
        .child(card(name_row(
            true,
            Some(strings::STATUS_TEXT.into_reactive()),
            Field {
                label: strings::STATUS_TEXT.into_reactive(),
                placeholder: Word::default(),
                test_id: "status-text",
                error_id: Some("status-text-error"),
                max: Some(MAX_NAME_CHARS as u32),
                corrects: true,
            },
            note,
            |t| core(|c| c.set_note(t)),
            None,
        )))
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
            max: None,
            corrects: false,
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
                .child(avatar(face, l.settings_avatar, || false, || None)),
        )
}

/// What a name field says of itself.
pub(crate) struct Field {
    pub(crate) label: Reactive<SharedString>,
    pub(crate) placeholder: Word,
    pub(crate) test_id: &'static str,
    pub(crate) error_id: Option<&'static str>,
    /// The most characters the field takes.
    pub(crate) max: Option<u32>,
    /// Whether the keyboard corrects the words: a name is no such word.
    pub(crate) corrects: bool,
}

/// A name the user types, kept as `Edit` says; a name the core would
/// refuse stays in the field with the reason below it. `end` follows the
/// field.
pub(crate) fn name_row(
    first: bool,
    title: Option<Reactive<SharedString>>,
    field: Field,
    value: impl Fn() -> String + 'static,
    apply: impl Fn(&str) -> Option<Result<(), FieldProblem>> + 'static,
    end: Option<AnyElement>,
) -> impl IntoElement {
    let l = &PHONE;
    let edit = Edit::new(value, apply);
    let problem = edit.problem();
    let (shown, typed, submit) = (edit.clone(), edit.clone(), edit.clone());
    let row_title = title.clone();
    let error_id = field.error_id;
    let input = theme::field()
        .flex_1()
        .h(px(l.item))
        .text_size(px(l.row_title))
        .value(move || shown.text())
        .placeholder(field.placeholder)
        .role(AccessibilityRole::Textbox)
        .label(field.label)
        .test_id(field.test_id)
        .return_key_type(ReturnKeyType::Done)
        .auto_correct(field.corrects)
        .when_some(field.max, |input, max| input.max_length(max))
        .on_change(move |t: &str| typed.write(t))
        .on_submit(move |_: &str| {
            submit.commit();
        })
        .on_blur(move || {
            edit.commit();
        });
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
        .child(avatar_on(
            || colors().surface_stage,
            face,
            l.card_avatar,
            || false,
            move || state.live.me().as_ref().and_then(scene::status_dot),
        ))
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
    let test = move || state.live.voice_settings().mic_test;
    let test_off = move || test().blocked.is_some();
    let threshold = group(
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
                                    .indicator_style(move |s| {
                                        s.h(px(l.track)).bg(|| colors().clear)
                                    })
                                    .range_style(move |s| s.h(px(l.track)).bg(|| colors().clear))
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
                    )
                    .child(
                        text_key(move || test().label)
                            .test_id("mic-test")
                            .disabled(test_off)
                            .opacity(move || if test_off() { l.disabled } else { 1.0 })
                            .on_press(move || state.live.press_mic_test(crate::admin::ask)),
                    ),
            ),
    );
    // Why 试音 is off, under the group.
    let why = move || test().blocked;
    view().child(threshold).child(when(
        move || why().is_some(),
        move || {
            footer(move || why().unwrap_or_default().get())
                .role(AccessibilityRole::Text)
                .test_id("mic-test-why")
        },
    ))
}
