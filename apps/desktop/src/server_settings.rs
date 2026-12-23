//! The server settings window: its pages on the left under the server,
//! and the page shown on the right. Another member gets 成员 alone, with
//! those online and no admin action, under the window's title 成员. 概览
//! holds the server's name, its icon, the relay's bitrate, 允许凭地址加入
//! and 服务器版本; 频道 the channels in order, each with its name, place,
//! voice quality and icon, and 新建频道; 成员 the full member list (online and offline) with the
//! admin actions, and the server's extensions apart; 扩展 the extensions
//! with 添加扩展, on a server that has them; 封禁列表 the bans, each with
//! 解除封禁. An extension an admin presses on 成员 or 扩展 opens its page
//! in place, as a bot card's 管理扩展 does; anyone else's press opens the
//! bot's card.

use howl_ui::core::{Channel, ChannelId, DEFAULT_RELAY_BITRATE, ServerKey, UserId, VoiceQuality};
use howl_ui::images::{self, Target};
use howl_ui::language::Word;
use howl_ui::live::core;
use howl_ui::motion::{self, Feedback};
use howl_ui::scene::{self, BanRow, ChannelAction, MemberRow, PersonAction};
use howl_ui::theme::{self, colors};
use howl_ui::{share, strings};
use nsh_core::AccessibilityValue;
use nsh_core::desktop::WindowKind;
use nsh_core::element::ImageSrc;
use nsh_core::element::desktop::{OpenChange, window};
use nsh_core::prelude::*;

use crate::column::{delete_channel, name_channel};
use crate::controls::{
    Button, Field, banner, button, choice_popup, empty_note, form_row, group, nav_tab, separator,
    switch,
};
use crate::extensions;
use crate::look::bare_key;
use crate::parts::{
    Face, ICON_WORDS, Typeset, admin_badge, avatar, bad_image, face, icon, image_menu,
};
use crate::state::State;
use crate::volume::ask;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Overview,
    Channels,
    Members,
    Extensions,
    Bans,
}

impl Page {
    const ALL: [Page; 5] = [
        Page::Overview,
        Page::Channels,
        Page::Members,
        Page::Extensions,
        Page::Bans,
    ];

    fn label(self) -> Word {
        match self {
            Page::Overview => strings::OVERVIEW,
            Page::Channels => strings::CHANNELS,
            Page::Members => strings::MEMBERS,
            Page::Extensions => strings::EXTENSIONS,
            Page::Bans => strings::BANS,
        }
    }

    /// Whether this user may open the page on the server shown: an admin
    /// every one, 扩展 only on a server that has extensions; anyone else
    /// 成员.
    fn allowed(self, state: State) -> bool {
        let menu = state.live.kept_open();
        match self {
            Page::Members => true,
            Page::Extensions => menu.server_settings && menu.extensions,
            _ => menu.server_settings,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Page::Overview => "info",
            Page::Channels => "speaker",
            Page::Members => "users",
            Page::Extensions => "plug",
            Page::Bans => "ban",
        }
    }
}

pub fn dialog(state: State) -> impl IntoElement {
    window()
        .id("server-settings")
        .kind(WindowKind::Dialog)
        .parent("main")
        .title(move || {
            let title = if state.live.kept_open().server_settings {
                strings::SERVER_SETTINGS_TITLE
            } else {
                strings::MEMBERS
            };
            title.get().to_owned()
        })
        .default_size(size(px(theme::DIALOG_WIDTH), px(theme::DIALOG_HEIGHT)))
        .open(state.server_settings_open)
        .on_open_change(move |e: &OpenChange| state.server_settings_open.set(e.open))
        .content(move || content(state))
}

fn content(state: State) -> impl IntoElement {
    let allowed = move || {
        let menu = state.live.kept_open();
        menu.server_settings || menu.members
    };
    let chosen = signal(Page::Overview);
    // The extension whose page shows in place of the page chosen.
    let open = signal(None::<UserId>);
    effect(move || {
        if let Some(id) = state.extension_asked.get() {
            untracked(|| {
                state.extension_asked.set(None);
                chosen.set(Page::Extensions);
                open.set(Some(id));
            });
        }
    });
    // A page this user may not open, as after a demotion, shows 成员. A
    // memo, so the pane is made again only for another page: each update
    // of the server would else drop what the user typed there.
    let page = computed(move || {
        let p = chosen.get();
        if p.allowed(state) { p } else { Page::Members }
    });
    let page = move || page.get();
    view()
        .flex_1()
        .flex_row()
        .bg(move || colors().surface_window)
        .text_color(move || colors().text_primary)
        .child(when(allowed, move || {
            view()
                .flex_1()
                .flex_row()
                .child(nav(state, chosen, open, page))
                .child(pane(state, page, open))
        }))
}

/// The server, then the pages, the one shown marked.
fn nav(
    state: State,
    chosen: Signal<Page>,
    open: Signal<Option<UserId>>,
    page: impl Fn() -> Page + Copy + 'static,
) -> impl IntoElement {
    let label = move || state.live.server().map(|s| s.label).unwrap_or_default();
    view()
        .w(px(theme::SERVER_NAV))
        .flex_none()
        .gap(px(theme::SPACE_1))
        .p(px(theme::SPACE_5))
        .bg(move || colors().surface_sidebar)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_5))
                .px(px(theme::SPACE_5))
                .pt(px(theme::SPACE_2))
                .pb(px(theme::SPACE_7))
                .child(server_tile(state))
                .child(
                    text(label)
                        .font(theme::FONT_BODY_BOLD)
                        .one_line()
                        .accessibility_elements_hidden(true),
                ),
        )
        .child(crate::controls::tabs(
            Page::ALL,
            page,
            move |p| p.allowed(state),
            move |p| {
                nav_tab(
                    theme::ROW_CHANNEL,
                    p.icon(),
                    p.label(),
                    move || page() == p,
                    move || {
                        chosen.set(p);
                        open.set(None);
                    },
                )
            },
        ))
}

/// The server's icon, else its initial on the tile's navy.
fn server_tile(state: State) -> impl IntoElement {
    let server = move || state.live.server();
    let picture = move || {
        server()
            .as_ref()
            .map(images::server_face)
            .and_then(|f| f.picture)
    };
    view()
        .w(px(theme::SERVER_NAV_TILE))
        .h(px(theme::SERVER_NAV_TILE))
        .flex_none()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .rounded(px(theme::RADIUS_PICTURE))
        .bg(move || colors().tile_navy)
        .accessibility_elements_hidden(true)
        .child(
            when(
                move || picture().is_some(),
                move || {
                    image(move || -> ImageSrc {
                        let p = picture().expect("shown only with a picture");
                        p.to_string_lossy().into_owned().into()
                    })
                    .size_full()
                },
            )
            .otherwise(move || {
                text(move || scene::initial(&server().map(|s| s.label).unwrap_or_default()))
                    .font(theme::FONT_BODY_BOLD)
                    .text_color(move || colors().tile_text)
            }),
        )
}

/// The page's title, why the server refused a change, and the page; or
/// the open extension's name after 返回, and its page.
fn pane(
    state: State,
    page: impl Fn() -> Page + Copy + 'static,
    open: Signal<Option<UserId>>,
) -> impl IntoElement {
    // The open extension while the server lists it: a removed one leaves
    // its page.
    let extension = move || {
        let (id, server) = (open.get()?, state.live.server()?);
        let sheet = state.live.extension_sheet(server.key, id)?;
        Some((id, sheet.row.name))
    };
    let opened = computed(move || extension().map(|(id, _)| id));
    let denied = move || state.live.server().as_ref().and_then(scene::denied);
    let count = move || {
        let server = state.live.server()?;
        let n = state
            .live
            .members
            .with(|all| all.get(&server.key).map_or(0, Vec::len));
        Some(n.to_string())
    };
    view()
        .flex_1()
        .min_w(px(0.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_5))
                .h(px(theme::SERVER_HEADER))
                .map(move |v| motion::change(v, page))
                .flex_none()
                .pl(px(theme::SPACE_12))
                .pr(px(theme::SPACE_8))
                .child(when(
                    move || opened.get().is_some(),
                    move || {
                        bare_key(|| "chevron-left", || strings::BACK, || false)
                            .test_id("extension-back")
                            .on_press(move || open.set(None))
                    },
                ))
                .child(
                    text(move || match extension() {
                        Some((_, name)) => name,
                        None => page().label().get().to_owned(),
                    })
                    .role(AccessibilityRole::Header)
                    .font(theme::FONT_PANE_TITLE)
                    .one_line(),
                )
                .child(when(
                    move || page() == Page::Members && opened.get().is_none(),
                    move || {
                        text(move || count().unwrap_or_default())
                            .font(theme::FONT_NOTE)
                            .text_color(move || colors().text_tertiary)
                    },
                )),
        )
        .child(when(
            move || denied().is_some(),
            move || {
                view()
                    .flex_row()
                    .px(px(theme::SPACE_12))
                    .pb(px(theme::SPACE_6))
                    .test_id("server-settings-denied")
                    .child(banner(
                        move || denied().map(scene::denied_line).unwrap_or_default().get(),
                        true,
                    ))
            },
        ))
        .child(
            scroll().flex_1().child(
                view()
                    .px(px(theme::SPACE_12))
                    .pb(px(theme::SPACE_12))
                    .gap(px(theme::SPACE_6))
                    .child(dynamic(move || match opened.get() {
                        Some(id) => extensions::sheet(state, id).into_element(),
                        None => crate::controls::page(page, &Page::ALL, move |p| match p {
                            Page::Overview => overview(state).into_element(),
                            Page::Channels => channels(state).into_element(),
                            Page::Members => members(state, open).into_element(),
                            Page::Extensions => extensions::page(state, open).into_element(),
                            Page::Bans => bans(state).into_element(),
                        })
                        .into_element(),
                    })),
            ),
        )
}

/// 概览: the server's name, its icon and the relay's bitrate, then
/// 服务器版本. A server that relays none shows no bitrate.
fn overview(state: State) -> impl IntoElement {
    let key = move || state.live.server().map(|s| s.key);
    let label = move || state.live.server().map(|s| s.label).unwrap_or_default();
    // What the user typed, and the name it was typed over: it shows until
    // the server's name changes, so a name sent stays as the link drops.
    let draft = signal(None::<(String, String)>);
    let typed = move || (draft.get()).and_then(|(t, over)| (over == label()).then_some(t));
    let problem = signal(None::<Word>);
    let commit = move || {
        let server = state.server_untracked().map(|s| s.key);
        let (Some(next), Some(server)) = (untracked(typed), server) else {
            draft.set(None);
            return;
        };
        let mut res = None;
        core(|c| res = Some(c.rename_server(server, &next)));
        match res {
            Some(Ok(())) => problem.set(None),
            Some(Err(err)) => problem.set(Some(err.line())),
            None => {}
        }
    };
    let server_face = move || {
        let server = state.live.server();
        let label = server.as_ref().map(|s| s.label.clone()).unwrap_or_default();
        Face {
            image: (server.as_ref().map(images::server_face))
                .and_then(|f| f.picture)
                .map(|p| p.to_string_lossy().into_owned().into()),
            initial: scene::initial(&label),
            color: colors().server_mark,
            dot: None,
        }
    };
    let server_set = move || state.live.room().is_some_and(|r| r.icon.is_some());
    let relay = move || {
        let room = state.live.room();
        room.map_or(DEFAULT_RELAY_BITRATE, |r| r.relay_bitrate)
    };
    let choices = move || {
        let room = state.live.room();
        share::relay_choices(room.map_or(0, |r| r.relay_ceiling))
    };
    let relay_menu = move || {
        let (Some(key), now) = (untracked(key), untracked(relay)) else {
            return;
        };
        choice_popup(
            untracked(choices),
            now,
            share::relay_choice,
            move |bitrate| {
                core(|c| c.set_relay_bitrate(key, bitrate));
            },
        );
    };
    view()
        .gap(px(theme::SPACE_6))
        .child(
            group()
                .child(form_row(
                    text(strings::SERVER_NAME).font(theme::FONT_BODY),
                    theme::field()
                        .value(move || typed().unwrap_or_else(label))
                        .on_change(move |v: &str| {
                            draft.set(Some((v.to_owned(), untracked(label))));
                            problem.set(None);
                        })
                        .on_submit(move |_: &str| commit())
                        .on_blur(commit)
                        .placeholder(strings::SERVER_NAME)
                        .label(strings::SERVER_NAME)
                        .test_id("server-name")
                        .w(px(theme::FIELD_WIDTH))
                        .field()
                        .border_color(move || {
                            if problem.get().is_some() {
                                colors().danger
                            } else {
                                colors().line_border
                            }
                        }),
                ))
                .child(field_problem(problem, "server-name-error"))
                .child(separator())
                .child(form_row(
                    text(strings::SERVER_ICON).font(theme::FONT_BODY),
                    image_menu(
                        server_face,
                        || strings::SERVER_ICON.get().into(),
                        ICON_WORDS,
                        server_set,
                        move || {
                            if let Some(key) = untracked(key) {
                                state.live.pick_image(Target::ServerIcon(key));
                            }
                        },
                        move || {
                            if let Some(key) = untracked(key) {
                                core(|c| c.set_server_icon(key, None));
                            }
                        },
                    ),
                ))
                .child(when(
                    move || !choices().is_empty(),
                    move || {
                        view().child(separator()).child(form_row(
                            text(strings::RELAY_LIMIT).font(theme::FONT_BODY),
                            menu_button(
                                || strings::RELAY_LIMIT.get().to_owned(),
                                "relay-limit",
                                move || share::relay_label(relay()),
                            )
                            .on_press(relay_menu),
                        ))
                    },
                )),
        )
        .child(open_server(state))
        .child(dynamic(move || state.live.bad_image_line().map(bad_image)))
        .child(
            text(move || scene::server_version(state.live.server().as_ref()).unwrap_or_default())
                .font(theme::FONT_NOTE)
                .text_color(move || colors().text_secondary)
                .px(px(theme::SPACE_8))
                .test_id("server-version"),
        )
}

/// 允许凭地址加入, and what it does under it.
fn open_server(state: State) -> impl IntoElement {
    let open = move || state.live.room().is_some_and(|r| r.open);
    group()
        .child(form_row(
            text(strings::OPEN_SERVER).font(theme::FONT_BODY),
            switch(strings::OPEN_SERVER, open, move |on| {
                if let Some(key) = state.server_untracked().map(|s| s.key) {
                    core(|c| c.set_open(key, on));
                }
            }),
        ))
        .child(
            text(strings::OPEN_SERVER_DESC)
                .font(theme::FONT_NOTE)
                .text_color(move || colors().text_secondary)
                .px(px(theme::SPACE_8))
                .pb(px(theme::SPACE_5))
                .test_id("open-server-desc"),
        )
}

/// A line under a field at a row's right: why the name was refused.
fn field_problem(problem: Signal<Option<Word>>, id: &'static str) -> impl IntoElement {
    when(
        move || problem.get().is_some(),
        move || {
            view()
                .flex_row()
                .justify_end()
                .px(px(theme::SPACE_8))
                .child(
                    text(move || problem.get().unwrap_or_default().get())
                        .font(theme::FONT_NOTE)
                        .text_color(move || colors().danger)
                        .pb(px(theme::SPACE_3))
                        .test_id(id),
                )
        },
    )
}

/// 频道: the channels in order, each with its name, 上移 and 下移, its
/// voice quality and icon, and 删除频道 while another is left; then
/// 新建频道. A press on a value opens the menu of the choices, with the
/// one set marked.
fn channels(state: State) -> impl IntoElement {
    let key = move || state.live.server().map(|s| s.key);
    let can_create = move || {
        state
            .live
            .server()
            .is_some_and(|s| scene::channel_menu(&s).contains(&ChannelAction::Create))
    };
    let can_delete = move || {
        state
            .live
            .server()
            .is_some_and(|s| scene::channel_menu(&s).contains(&ChannelAction::Delete))
    };
    let all = move || {
        let room = state.live.room();
        let all = room.map(|r| r.channels).unwrap_or_default();
        (all.into_iter().map(|c| (c.id, c))).collect::<Vec<(ChannelId, Channel)>>()
    };
    motion::arrange_on(move || all().into_iter().map(|c| c.0).collect::<Vec<_>>());
    view()
        .gap(px(theme::SPACE_6))
        .child(group().child(each(
            all,
            |c| c.0,
            move |c, _| {
                let id = move || c.with(|c| c.0);
                let name = move || c.with(|c| c.1.name.clone());
                let quality = move || c.with(|c| c.1.quality);
                let quality_menu = move || {
                    let Some(key) = untracked(key) else {
                        return;
                    };
                    let (channel, now) = (untracked(id), untracked(quality));
                    choice_popup(
                        VoiceQuality::ALL,
                        now,
                        |q| scene::voice_quality_label(q).get(),
                        move |q| {
                            core(|c| c.set_channel_quality(key, channel, q));
                        },
                    );
                };
                let at = move || all().iter().position(|c| c.0 == id());
                let place = move |by: isize| {
                    let (Some(key), Some(from)) = (untracked(key), untracked(at)) else {
                        return;
                    };
                    let list: Vec<Channel> = untracked(all).into_iter().map(|c| c.1).collect();
                    let Some(to) = from.checked_add_signed(by) else {
                        return;
                    };
                    if let Some((channel, before)) = scene::channel_place(&list, from, to) {
                        core(|c| c.place_channel(key, channel, before));
                    }
                };
                let last = move || at().is_some_and(|i| i + 1 == all().len());
                let controls = view()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_4))
                    .child(
                        bare_key(|| "chevron-up", || strings::MOVE_UP, || false)
                            .disabled(move || at() == Some(0))
                            .test_id(&format!("channel-up-{}", untracked(id).0))
                            .on_press(move || place(-1)),
                    )
                    .child(
                        bare_key(|| "chevron-down", || strings::MOVE_DOWN, || false)
                            .disabled(last)
                            .test_id(&format!("channel-down-{}", untracked(id).0))
                            .on_press(move || place(1)),
                    )
                    .child(
                        menu_button(
                            move || strings::voice_quality_of(&name()),
                            &format!("voice-quality-{}", untracked(id).0),
                            move || {
                                strings::voice_quality_is(
                                    scene::voice_quality_label(quality()).get(),
                                )
                            },
                        )
                        .on_press(quality_menu),
                    )
                    .child(image_menu(
                        move || face(c.with(|c| images::channel_face(&c.1))),
                        move || strings::icon_of(&name()),
                        ICON_WORDS,
                        move || c.with(|c| c.1.icon.is_some()),
                        move || {
                            if let Some(key) = untracked(key) {
                                let to = Target::ChannelIcon(key, untracked(id));
                                state.live.pick_image(to);
                            }
                        },
                        move || {
                            if let Some(key) = untracked(key) {
                                core(|c| c.set_channel_icon(key, untracked(id), None));
                            }
                        },
                    ))
                    .child(when(can_delete, move || {
                        button(Button::Destructive, strings::DELETE_CHANNEL).on_press(move || {
                            if let Some(key) = untracked(key) {
                                delete_channel(key, untracked(id), &untracked(name));
                            }
                        })
                    }));
                let (draft, problem) = (signal(None), signal(None));
                // Ids are the server's, not places in the list: the first
                // row is whichever channel the server lists first.
                let first = move || all().first().map(|c| c.0) == Some(id());
                view()
                    .child(when(
                        move || !first(),
                        || separator().test_id("channel-rule"),
                    ))
                    .child(form_row(
                        name_field(
                            state,
                            Some(untracked(id)),
                            name,
                            draft,
                            problem,
                            &format!("channel-name-{}", untracked(id).0),
                        ),
                        controls,
                    ))
                    .child(field_problem(problem, "channel-name-error"))
            },
        )))
        .child(when(can_create, move || new_channel(state)))
        .child(dynamic(move || state.live.bad_image_line().map(bad_image)))
}

/// Names `channel` `next`, or creates a channel so named for `None`:
/// done, the field shows the name the server has again; refused, why
/// shows under it.
fn commit_name(
    state: State,
    channel: Option<ChannelId>,
    next: &str,
    draft: Signal<Option<String>>,
    problem: Signal<Option<Word>>,
) {
    let Some(server) = state.server_untracked() else {
        return;
    };
    if channel.is_none() && !scene::channel_menu(&server).contains(&ChannelAction::Create) {
        return;
    }
    match name_channel(server.key, channel, next) {
        Ok(()) => draft.set(None),
        Err(why) => problem.set(Some(why.line())),
    }
}

/// A channel's name: `channel`'s, which Return or a click away saves, or
/// a new one's, which Return creates.
fn name_field(
    state: State,
    channel: Option<ChannelId>,
    name: impl Fn() -> String + Copy + 'static,
    draft: Signal<Option<String>>,
    problem: Signal<Option<Word>>,
    id: &str,
) -> impl IntoElement {
    let commit = move || {
        let Some(next) = draft.get_untracked() else {
            return;
        };
        if channel.is_some() && next == untracked(name) {
            draft.set(None);
            return;
        }
        commit_name(state, channel, &next, draft, problem);
    };
    theme::field()
        .value(move || draft.get().unwrap_or_else(name))
        .on_change(move |v: &str| {
            draft.set(Some(v.to_owned()));
            problem.set(None);
        })
        .on_submit(move |_: &str| commit())
        .on_blur(move || {
            if channel.is_some() {
                commit();
            }
        })
        .placeholder(strings::CHANNEL_NAME)
        .label(strings::CHANNEL_NAME)
        .test_id(id)
        .w(px(theme::FIELD_WIDTH))
        .field()
        .border_color(move || {
            if problem.get().is_some() {
                colors().danger
            } else {
                colors().line_border
            }
        })
}

/// 新建频道: a name, then 创建; the channel goes after the others.
fn new_channel(state: State) -> impl IntoElement {
    let draft = signal(None::<String>);
    let problem = signal(None::<Word>);
    let create = move || {
        let next = draft.get_untracked().unwrap_or_default();
        commit_name(state, None, &next, draft, problem);
    };
    group()
        .child(form_row(
            text(strings::NEW_CHANNEL).font(theme::FONT_BODY),
            view()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_4))
                .child(name_field(
                    state,
                    None,
                    String::new,
                    draft,
                    problem,
                    "channel-new",
                ))
                .child(
                    button(Button::Secondary, strings::CREATE)
                        .test_id("channel-create")
                        .on_press(create),
                ),
        ))
        .child(field_problem(problem, "channel-new-error"))
}

/// A box that shows the value set and opens the menu of the choices.
fn menu_button(
    spoken: impl Fn() -> String + 'static,
    id: &str,
    value: impl Fn() -> String + Clone + 'static,
) -> View {
    let current = value.clone();
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_3))
        .h(px(theme::HIT_MIN))
        .px(px(theme::SPACE_4))
        .rounded(px(theme::RADIUS_CONTROL))
        .bg(move || colors().fill_selected)
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(spoken)
        .test_id(id)
        .accessibility_value(move || {
            Some(AccessibilityValue {
                text: Some(current().into()),
                ..AccessibilityValue::default()
            })
        })
        .child(text(value).font(theme::FONT_CONTROL))
        .child(icon("chevrons-up-down", theme::ICON_XS, move || {
            colors().text_tertiary
        }))
}

/// 成员: the members this user may see, online first, with what they may do
/// to each; then the server's extensions.
fn members(state: State, open: Signal<Option<UserId>>) -> impl IntoElement {
    let rows = move || -> Vec<MemberRow> {
        state
            .live
            .server()
            .map(|s| state.live.member_rows(s.key))
            .unwrap_or_default()
    };
    view()
        .child(group().child(each(rows, |r| r.id, move |r, _| member_row(state, r))))
        .child(extensions::members_group(state, open))
}

/// A member: their avatar, dimmed while offline, their name over whether
/// online or when last seen, and the admin actions this user may take on
/// them, destructive last.
fn member_row(state: State, row: ReadSignal<MemberRow>) -> impl IntoElement {
    let actions = move || -> Vec<(ServerKey, PersonAction)> {
        let Some(server) = state.live.server() else {
            return Vec::new();
        };
        let r = row.get();
        let mut all = scene::person_menu(&server, r.id, r.admin, r.silenced);
        all.sort_by_key(|a| a.is_danger());
        all.into_iter().map(|a| (server.key, a)).collect()
    };
    let face = move || {
        let r = row.get();
        Face {
            image: None,
            initial: scene::initial(&r.name),
            color: colors().avatar(r.color),
            dot: None,
        }
    };
    let online = move || row.with(|r| r.online);
    let spoken = move || row.with(|r| r.spoken(state.live.now.get()));
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_6))
        .min_h(px(theme::ROW_TWO_LINE))
        .px(px(theme::SPACE_8))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_5))
                .flex_1()
                .min_w(px(0.0))
                .accessible(true)
                .label(spoken)
                .child(
                    view()
                        .opacity(move || theme::dimmed(!online()))
                        .child(avatar(face, theme::AVATAR_INSPECTOR, || false)),
                )
                .child(
                    view()
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                        .child(
                            text(move || row.with(MemberRow::full_name))
                                .font(theme::FONT_BODY)
                                .text_color(move || {
                                    if online() {
                                        colors().text_primary
                                    } else {
                                        colors().text_secondary
                                    }
                                })
                                .one_line(),
                        )
                        .child(
                            text(move || row.with(|r| r.status(state.live.now.get())))
                                .font(theme::FONT_META)
                                .text_color(move || colors().text_tertiary)
                                .one_line(),
                        ),
                )
                .child(when(move || row.get().admin, admin_badge)),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_4))
                .child(each(
                    actions,
                    |(_, a)| *a,
                    move |entry, _| {
                        let (_, action) = entry.get_untracked();
                        let kind = if action.is_danger() {
                            Button::Destructive
                        } else {
                            Button::Secondary
                        };
                        button(kind, action.label()).on_press(move || {
                            let (key, action) = entry.get_untracked();
                            let r = row.get_untracked();
                            let who = (r.name.as_str(), r.suffix.as_deref());
                            state.live.person_action(key, r.id, who, action, || {}, ask);
                        })
                    },
                )),
        )
}

/// 封禁列表: the server's bans, newest first, each with 解除封禁; asked
/// for as the page opens. 没有封禁 once the server says there are none.
fn bans(state: State) -> impl IntoElement {
    let key = move || state.live.server().map(|s| s.key);
    if let Some(key) = untracked(key) {
        core(|c| c.list_bans(key));
    }
    let answered = move || key().and_then(|k| state.live.ban_rows(k));
    let rows = move || -> Vec<BanRow> { answered().unwrap_or_default() };
    group().child(
        when(
            move || answered().is_some_and(|r| r.is_empty()),
            || empty_note(strings::NO_BANS),
        )
        .otherwise(move || {
            each(
                rows,
                |r| r.target,
                move |r, at| {
                    let first = move || at.get() == 0;
                    view()
                        .child(when(move || !first(), separator))
                        .child(ban_row(state, r))
                },
            )
        }),
    )
}

/// A ban: the name, the address for a ban of one, and 解除封禁.
fn ban_row(state: State, row: ReadSignal<BanRow>) -> impl IntoElement {
    let spoken = move || row.with(BanRow::spoken);
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_6))
        .min_h(px(theme::ROW_TWO_LINE))
        .px(px(theme::SPACE_8))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(theme::SPACE_1))
                .accessible(true)
                .label(spoken)
                .child(
                    text(move || row.with(|r| r.name.clone()))
                        .font(theme::FONT_BODY)
                        .one_line(),
                )
                .child(when(
                    move || row.with(|r| r.detail.is_some()),
                    move || {
                        text(move || row.with(|r| r.detail.clone().unwrap_or_default()))
                            .font(theme::FONT_NOTE)
                            .text_color(move || colors().text_secondary)
                    },
                )),
        )
        .child(button(Button::Secondary, strings::UNBAN).on_press(move || {
            let target = row.with_untracked(|r| r.target);
            if let Some(key) = state.server_untracked().map(|s| s.key) {
                core(|c| c.unban(key, target));
            }
        }))
}
