//! An admin's server settings, and anyone else's member list, which is
//! their 成员 group and the server's extensions. The settings: the
//! server's name, its channels, its bans, its stickers and its extensions
//! on pages of their own, whether its address alone lets people in,
//! its icon and its channels' icons, each channel's voice quality, the
//! relay's bitrate, and its members online first, offline ones too, each
//! with their role and whether they are online, then the server's
//! version. A tap on a member opens the system's menu of what the admin
//! may do to them.

use std::path::PathBuf;
use std::rc::Rc;

use howl_ui::core::{ChannelId, DEFAULT_RELAY_BITRATE, ServerKey, VoiceQuality};
use howl_ui::images::{self, Target};
use howl_ui::language::Word;
use howl_ui::live::{self, core};
use howl_ui::motion::{self, Feedback};
use howl_ui::scene::{self, BanRow, ChannelAction, MemberRow, name_tail};
use howl_ui::theme::{PHONE, SPACE_1, SPACE_10, SPACE_12, colors};
use howl_ui::{share, strings};
use nsh_core::prelude::*;

use crate::admin;
use crate::extensions::{self, Over};
use crate::look::{admin_tag, avatar, channel_avatar, icon, label, mark, square};
use crate::parts::{
    Deeper, SheetHost, Surface, Tile, bad_image, card, footer, group, groups, item, link, menu_key,
    page, picture_menu, present, scrolled, toggle, word_key,
};
use crate::state::State;
use crate::stickers;

/// The sheet: the main page, and 频道, 封禁列表, 表情 or 扩展 pushed over it,
/// with an extension or 添加扩展 over 扩展. 频道 has 编辑 at its header's
/// end, which shows 上移 and 下移 on each channel until 完成.
pub fn sheet(state: State, server: ServerKey, host: SheetHost) -> impl IntoElement {
    let l = &PHONE;
    let deep = signal(None::<Deep>);
    let over = signal(None::<Over>);
    let editing = signal(false);
    let open = move |to: Option<Deep>| {
        batch(|| {
            deep.set(to);
            over.set(None);
            editing.set(false);
        });
    };
    let up = move || match over.get_untracked() {
        Some(_) => over.set(None),
        None => open(None),
    };
    let channels_page = move || {
        let word = move || {
            if editing.get() {
                strings::DONE
            } else {
                strings::EDIT
            }
        };
        let flip = move || editing.update(|e| *e = !*e);
        let page = page(
            "channels",
            strings::CHANNELS,
            Surface::Form,
            channels(state, server, editing),
        )
        .on_dismiss(move || open(None));
        word_key(page, word, "channels-edit", || true, flip)
    };
    let bans_page = move || {
        page("bans", strings::BANS, Surface::Form, bans(state, server))
            .on_dismiss(move || open(None))
    };
    let stickers_page = move || {
        let content = stickers::page_content(state, server);
        page("stickers", strings::STICKERS, Surface::Form, content).on_dismiss(move || open(None))
    };
    let extensions_page = move || {
        let content = extensions::page_content(state, server, move |to| over.set(Some(to)));
        page("extensions", strings::EXTENSIONS, Surface::Form, content)
            .on_dismiss(move || open(None))
    };
    present(
        host,
        || strings::SERVER_SETTINGS_TITLE.get().to_owned(),
        l.sheet_server_settings,
        page(
            "main",
            strings::SERVER_SETTINGS_TITLE,
            Surface::Form,
            main(state, server, move |to| open(Some(to))),
        ),
        Some(Deeper {
            shown: Rc::new(move || deep.get().is_some()),
            up: Rc::new(up),
            pages: vec![
                when(move || deep.get() == Some(Deep::Channels), channels_page).into_element(),
                when(move || deep.get() == Some(Deep::Bans), bans_page).into_element(),
                when(move || deep.get() == Some(Deep::Stickers), stickers_page).into_element(),
                when(
                    move || deep.get() == Some(Deep::Extensions),
                    extensions_page,
                )
                .into_element(),
                over_page(state, server, over),
            ],
        }),
    )
}

/// The page `over` names, while it does.
fn over_page(state: State, server: ServerKey, over: Signal<Option<Over>>) -> AnyElement {
    let up = move || over.set(None);
    let page = move || {
        let to = untracked(|| over.get()).unwrap_or_else(|| unreachable!("shown with a page"));
        extensions::over_page(state, server, to, up)
    };
    when(move || over.get().is_some(), page).into_element()
}

/// A page the main one pushes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Deep {
    Channels,
    Bans,
    Stickers,
    Extensions,
}

impl Deep {
    fn tile(self) -> Tile {
        match self {
            Deep::Channels => Tile {
                glyph: "channel",
                fill: |c| c.icon_tile_indigo,
            },
            Deep::Bans => Tile {
                glyph: "ban",
                fill: |c| c.icon_tile_red,
            },
            Deep::Stickers => stickers::TILE,
            Deep::Extensions => extensions::TILE,
        }
    }
}

/// The sheet of a member who is no admin: the members online, each with
/// their role and whether they are online, then the server's
/// extensions, each of which opens its bot's card.
pub fn members(state: State, server: ServerKey, host: SheetHost) -> impl IntoElement {
    let l = &PHONE;
    let rows = move || state.live.member_rows(server);
    let over = signal(None::<Over>);
    present(
        host,
        || strings::MEMBERS.get().to_owned(),
        l.sheet_server_settings,
        page(
            "members",
            strings::MEMBERS,
            Surface::Form,
            scrolled(
                groups(state)
                    .child(card(each(
                        rows,
                        |r| r.id,
                        move |r, i| member(state, server, r, i),
                    )))
                    .child(extensions::members_group(state, server, move |to| {
                        over.set(Some(to));
                    })),
            ),
        ),
        Some(Deeper {
            shown: Rc::new(move || over.get().is_some()),
            up: Rc::new(move || over.set(None)),
            pages: vec![over_page(state, server, over)],
        }),
    )
}

fn main(state: State, server: ServerKey, open: impl Fn(Deep) + Copy + 'static) -> impl IntoElement {
    let rows = move || state.live.member_rows(server);
    let offers = move || state.live.kept_open();
    scrolled(
        groups(state)
            .child(name(state, server))
            .child(card(
                view()
                    .child(
                        link(true, Deep::Channels.tile(), strings::CHANNELS, || None)
                            .test_id("settings-channels")
                            .on_press(move || open(Deep::Channels)),
                    )
                    .child(
                        link(false, Deep::Bans.tile(), strings::BANS, || None)
                            .test_id("settings-bans")
                            .on_press(move || open(Deep::Bans)),
                    )
                    .child(when(
                        move || offers().stickers,
                        move || {
                            let held = move || Some(stickers::held(state, server).into());
                            link(false, Deep::Stickers.tile(), strings::STICKERS, held)
                                .test_id("settings-stickers")
                                .on_press(move || open(Deep::Stickers))
                        },
                    ))
                    .child(when(
                        move || offers().extensions,
                        move || {
                            link(false, Deep::Extensions.tile(), strings::EXTENSIONS, || None)
                                .test_id("settings-extensions")
                                .on_press(move || open(Deep::Extensions))
                        },
                    )),
            ))
            .child(open_server(state, server))
            .child(icons(state, server))
            .child(media(state, server))
            .child(group(
                strings::MEMBERS,
                each(rows, |r| r.id, move |r, i| member(state, server, r, i)),
            ))
            .child(version(state, server)),
    )
}

/// 服务器版本, as the server told it at this session's start.
fn version(state: State, server: ServerKey) -> impl IntoElement {
    let line = move || {
        let shown = state.live.server().filter(|s| s.key == server);
        scene::server_version(shown.as_ref()).unwrap_or_default()
    };
    footer(line).test_id("server-version")
}

/// 允许凭地址加入, the platform's switch, with what it does under it.
fn open_server(state: State, server: ServerKey) -> impl IntoElement {
    let l = &PHONE;
    let on = move || {
        (state.live.server().filter(|s| s.key == server))
            .and_then(|s| s.room)
            .is_some_and(|r| r.open)
    };
    view()
        .child(card(
            item(true)
                .child(label(strings::OPEN_SERVER, l.row_title).flex_1())
                .child(toggle(strings::OPEN_SERVER, on, move |open| {
                    core(|c| c.set_open(server, open));
                })),
        ))
        .child(footer(strings::OPEN_SERVER_DESC))
}

/// 频道: the channels in order. A long press on one opens the system's
/// menu of `scene::channel_menu`; a deletion asks first. In the edit mode,
/// 上移 and 下移 at the end of each row place it. 新建频道 comes last, while
/// that menu offers it.
fn channels(state: State, server: ServerKey, editing: Signal<bool>) -> impl IntoElement {
    let shown = move || state.live.server().filter(|s| s.key == server);
    let ids = move || {
        (shown().and_then(|s| s.room))
            .map(|r| r.channels.iter().map(|c| c.id).collect::<Vec<_>>())
            .unwrap_or_default()
    };
    motion::arrange_on(move || (editing.get(), ids()));
    // Through a drop the app hides, it stays.
    let creates = move || {
        let shown = shown().map(|s| state.live.shown(s));
        shown.is_some_and(|s| scene::channel_menu(&s).contains(&ChannelAction::Create))
    };
    scrolled(
        groups(state).child(card(
            view()
                .child(each(
                    ids,
                    |c| *c,
                    move |c, at| channel_row(state, server, c.get_untracked(), at, editing),
                ))
                .child(when(creates, move || new_channel(server))),
        )),
    )
}

fn channel_row(
    state: State,
    server: ServerKey,
    id: ChannelId,
    at: ReadSignal<usize>,
    editing: Signal<bool>,
) -> impl IntoElement {
    let l = &PHONE;
    let shown = move || state.live.server().filter(|s| s.key == server);
    let all = move || {
        shown()
            .and_then(|s| s.room)
            .map(|r| r.channels)
            .unwrap_or_default()
    };
    let name = move || {
        (all().into_iter().find(|c| c.id == id))
            .map(|c| c.name)
            .unwrap_or_default()
    };
    let menu = move || {
        if editing.get() {
            return Vec::new();
        }
        shown().map(|s| scene::channel_menu(&s)).unwrap_or_default()
    };
    // What `Core::place_channel` takes to move this channel to the place
    // `to` gives, while there is one.
    let key = move |glyph: &'static str, word: Word, to: fn(usize) -> Option<usize>| {
        let place = move || {
            let from = at.get();
            to(from).and_then(|to| scene::channel_place(&all(), from, to))
        };
        let can = move || place().is_some();
        square(l.hit)
            .rounded_full()
            .key_feedback()
            .role(AccessibilityRole::Button)
            .label(move || strings::spoken(&[word.get(), &name()]))
            .disabled(move || !can())
            .opacity(move || if can() { 1.0 } else { l.disabled })
            .text_color(|| colors().action)
            .on_press(move || {
                if let Some((channel, before)) = untracked(place) {
                    core(|c| c.place_channel(server, channel, before));
                }
            })
            .child(icon(glyph, l.icon))
    };
    let row = item(true)
        .border_t(move || px(if at.get() > 0 { l.hairline } else { 0.0 }))
        .border_color(move || colors().line)
        .role(AccessibilityRole::Text)
        .label(name)
        .test_id("settings-channel")
        .child(label(name, l.row_title).flex_1().truncate())
        .child(when(
            move || editing.get(),
            move || {
                view()
                    .flex_row()
                    .child(key("chevron-up", strings::MOVE_UP, |at| at.checked_sub(1)))
                    .child(key("chevron-down", strings::MOVE_DOWN, |at| Some(at + 1)))
                    .map(|v| motion::enter_from(v.origin_right(), l.page, 0.0, 0.92))
            },
        ));
    let choose = move |chosen: &SharedString| {
        let Some(action) = untracked(menu)
            .into_iter()
            .find(|a| channel_action_id(*a) == chosen.as_ref())
        else {
            return;
        };
        match action {
            ChannelAction::Rename => admin::ask_name(
                strings::RENAME,
                strings::RENAME,
                untracked(name),
                move |n| core(|c| c.rename_channel(server, id, n)),
            ),
            ChannelAction::Create => ask_new_channel(server),
            ChannelAction::Delete => live::confirmed(
                scene::delete_channel_confirm(&untracked(name)),
                admin::ask,
                move || {
                    core(|c| c.delete_channel(server, id));
                },
            ),
        }
    };
    nsh_base::context_menu()
        .items(move || {
            (menu().into_iter())
                .map(|a| {
                    nsh_base::MenuButtonItem::new(channel_action_id(a), a.label().get())
                        .destructive(a.is_danger())
                })
                .collect::<Vec<_>>()
        })
        .disabled(move || menu().is_empty())
        .title(move || Some(SharedString::from(name())))
        .on_select(choose)
        .trigger(row)
}

/// What the platform's menu reports when `action` is chosen.
fn channel_action_id(action: ChannelAction) -> &'static str {
    match action {
        ChannelAction::Rename => "rename",
        ChannelAction::Create => "create",
        ChannelAction::Delete => "delete",
    }
}

fn ask_new_channel(server: ServerKey) {
    admin::ask_name(
        strings::NEW_CHANNEL,
        strings::CREATE,
        String::new(),
        move |n| core(|c| c.create_channel(server, n)),
    );
}

/// 新建频道: the row that asks for a new channel's name.
fn new_channel(server: ServerKey) -> impl IntoElement {
    let l = &PHONE;
    item(false)
        .row_feedback()
        .role(AccessibilityRole::Button)
        .label(strings::NEW_CHANNEL)
        .test_id("new-channel")
        .text_color(|| colors().action)
        .on_press(move || ask_new_channel(server))
        .child(icon("plus", l.icon_row))
        .child(label(strings::NEW_CHANNEL, l.row_title).flex_1())
}

/// 封禁列表: the server's bans, newest first, as the server answers the
/// ask this page makes as it opens; 解除封禁 lifts one. 没有封禁 once the
/// server says there are none.
fn bans(state: State, server: ServerKey) -> impl IntoElement {
    let l = &PHONE;
    core(|c| c.list_bans(server));
    let rows = move || state.live.ban_rows(server);
    let none = move || rows().is_some_and(|r| r.is_empty());
    scrolled(
        groups(state)
            .child(when(none, move || {
                label(strings::NO_BANS, l.row_title)
                    .self_center()
                    .pt(px(SPACE_12))
                    .text_color(move || colors().text_secondary)
                    .role(AccessibilityRole::Text)
            }))
            .child(when(
                move || rows().is_some_and(|r| !r.is_empty()),
                move || {
                    card(each(
                        move || rows().unwrap_or_default(),
                        |r| r.target,
                        move |r, at| ban_row(server, r, at),
                    ))
                },
            )),
    )
}

fn ban_row(server: ServerKey, row: ReadSignal<BanRow>, at: ReadSignal<usize>) -> impl IntoElement {
    let l = &PHONE;
    let words = move || row.with(BanRow::spoken);
    item(true)
        .border_t(move || px(if at.get() > 0 { l.hairline } else { 0.0 }))
        .border_color(move || colors().line)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(SPACE_1))
                .role(AccessibilityRole::Text)
                .label(words)
                .child(label(move || row.with(|r| r.name.clone()), l.row_title).truncate())
                .child(when(
                    move || row.with(|r| r.detail.is_some()),
                    move || {
                        label(
                            move || row.with(|r| r.detail.clone()).unwrap_or_default(),
                            l.body,
                        )
                        .text_color(move || colors().text_secondary)
                        .accessibility_elements_hidden(true)
                    },
                )),
        )
        .child(
            view()
                .min_w(px(l.touch))
                .h(px(l.touch))
                .rounded_full()
                .items_center()
                .justify_center()
                .key_feedback()
                .role(AccessibilityRole::Button)
                .label(move || strings::spoken(&[strings::UNBAN.get(), &words()]))
                .on_press(move || {
                    let target = row.with_untracked(|r| r.target);
                    core(|c| c.unban(server, target));
                })
                .child(
                    label(strings::UNBAN, l.row_title)
                        .text_color(|| colors().action)
                        .accessibility_elements_hidden(true),
                ),
        )
}

/// The server's name: an edit goes to the server once the user is done
/// with the field or closes the sheet; a name the core would refuse stays
/// in the field with the reason below it.
fn name(state: State, server: ServerKey) -> impl IntoElement {
    let named = move || {
        (state.live.server().filter(|s| s.key == server))
            .map(|s| s.label)
            .unwrap_or_default()
    };
    group(
        strings::SERVER_NAME,
        crate::settings::name_row(
            true,
            None,
            crate::settings::Field {
                label: strings::SERVER_NAME.into_reactive(),
                placeholder: strings::SERVER_NAME,
                test_id: "server-name",
                error_id: Some("server-name-error"),
                max: None,
                corrects: false,
            },
            named,
            move |t| state.live.rename_server(server, t),
            None,
        ),
    )
}

/// The server's icon and each channel's: a tap opens the system's menu to
/// choose a picture, or to remove the one set.
fn icons(state: State, server: ServerKey) -> impl IntoElement {
    let l = &PHONE;
    let shown = move || state.live.server().filter(|s| s.key == server);
    let channels = move || {
        let room = shown().and_then(|s| s.room);
        room.map(|r| r.channels).unwrap_or_default()
    };
    let label_of = move || shown().map(|s| s.label).unwrap_or_default();
    let server_face = move || shown().map(|s| images::server_face(&s)).unwrap_or_default();
    let server_icon = move || server_face().picture;
    view()
        .gap(px(SPACE_10))
        .child(group(
            strings::SERVER_ICON,
            icon_row(
                state,
                true,
                (label_of, || strings::SERVER_ICON.get().to_owned()),
                server_icon,
                mark(
                    server_face,
                    l.header_mark,
                    l.header_mark_radius,
                    l.channel_mark_text,
                ),
                Target::ServerIcon(server),
                move || {
                    core(|c| c.set_server_icon(server, None));
                },
            ),
        ))
        .child(bad_image(state))
        .child(group(
            strings::CHANNEL_ICON,
            each(
                move || {
                    channels()
                        .iter()
                        .map(|c| c.id)
                        .enumerate()
                        .collect::<Vec<_>>()
                },
                |i| *i,
                move |i, _| {
                    let (at, channel) = i.get_untracked();
                    let find = move || channels().into_iter().find(|c| c.id == channel);
                    let name = move || find().map(|c| c.name).unwrap_or_default();
                    let face = move || find().map(|c| images::channel_face(&c)).unwrap_or_default();
                    let picture = move || face().picture;
                    icon_row(
                        state,
                        at == 0,
                        (name, move || {
                            strings::spoken(&[&name(), strings::CHANNEL_ICON.get()])
                        }),
                        picture,
                        channel_avatar(face),
                        Target::ChannelIcon(server, channel),
                        move || {
                            core(|c| c.set_channel_icon(server, channel, None));
                        },
                    )
                },
            ),
        ))
}

/// Each channel's voice quality, then the relay's bitrate: a tap opens the
/// system's menu of the choices, with the one set checked. A server that
/// relays none shows no bitrate.
fn media(state: State, server: ServerKey) -> impl IntoElement {
    let shown = move || state.live.server().filter(|s| s.key == server);
    let channels = move || {
        let room = shown().and_then(|s| s.room);
        room.map(|r| r.channels).unwrap_or_default()
    };
    let relay = move || {
        let room = shown().and_then(|s| s.room);
        room.map_or(DEFAULT_RELAY_BITRATE, |r| r.relay_bitrate)
    };
    let choices = move || {
        let room = shown().and_then(|s| s.room);
        share::relay_choices(room.map_or(0, |r| r.relay_ceiling))
    };
    view()
        .gap(px(SPACE_10))
        .child(group(
            strings::VOICE_QUALITY,
            each(
                move || {
                    channels()
                        .iter()
                        .map(|c| c.id)
                        .enumerate()
                        .collect::<Vec<_>>()
                },
                |i| *i,
                move |i, _| {
                    let (at, channel) = i.get_untracked();
                    let find = move || channels().into_iter().find(|c| c.id == channel);
                    let name = move || find().map(|c| c.name).unwrap_or_default();
                    let quality = move || find().map(|c| c.quality);
                    choice_row(
                        at == 0,
                        (name, move || strings::voice_quality_of(&name())),
                        move || {
                            quality()
                                .map_or("", |q| scene::voice_quality_label(q).get())
                                .to_owned()
                        },
                        move || {
                            (VoiceQuality::ALL.into_iter())
                                .map(|q| {
                                    (
                                        scene::voice_quality_label(q).get().to_owned(),
                                        Some(q) == quality(),
                                    )
                                })
                                .collect()
                        },
                        move |at| {
                            if let Some(&q) = VoiceQuality::ALL.get(at) {
                                core(|c| c.set_channel_quality(server, channel, q));
                            }
                        },
                    )
                },
            ),
        ))
        .child(when(
            move || !choices().is_empty(),
            move || {
                group(
                    strings::RELAY_LIMIT,
                    choice_row(
                        true,
                        (
                            || strings::RELAY_LIMIT.get().to_owned(),
                            || strings::RELAY_LIMIT.get().to_owned(),
                        ),
                        move || share::relay_label(relay()),
                        move || {
                            (choices().into_iter())
                                .map(|b| (share::relay_choice(b), b == relay()))
                                .collect()
                        },
                        move |at| {
                            if let Some(&bitrate) = choices().get(at) {
                                core(|c| c.set_relay_bitrate(server, bitrate));
                            }
                        },
                    ),
                )
            },
        ))
}

/// A row of one setting: its name, then the value set, which screen
/// readers hear after `spoken`. A tap opens the system's menu of the
/// `choices`, each a label and whether it is set; `pick` gets the index of
/// the one chosen.
fn choice_row(
    first: bool,
    named: (
        impl Fn() -> String + Copy + 'static,
        impl Fn() -> String + Copy + 'static,
    ),
    value: impl Fn() -> String + Copy + 'static,
    choices: impl Fn() -> Vec<(String, bool)> + 'static,
    pick: impl Fn(usize) + 'static,
) -> impl IntoElement {
    let l = &PHONE;
    let (name, spoken) = named;
    let spoken = move || strings::spoken(&[&spoken(), &value()]);
    menu_key()
        .items(move || {
            let choice = (choices().into_iter().enumerate()).map(|(at, (label, set))| {
                nsh_base::MenuButtonItem::new(at.to_string(), label).checked(set)
            });
            vec![nsh_base::MenuButtonItem::section("", choice).single_selection(true)]
        })
        .title(move || Some(SharedString::from(name())))
        .accessibility_label(move || Some(SharedString::from(spoken())))
        .on_select(move |choice: &SharedString| {
            if let Ok(at) = choice.parse() {
                pick(at);
            }
        })
        .child(
            item(first)
                .row_feedback()
                .label(spoken)
                .accessibility_elements_hidden(true)
                .child(label(name, l.row_title).flex_1().truncate())
                .child(label(value, l.row_title).text_color(move || colors().text_secondary)),
        )
}

/// One icon's row: its name, then the icon as it shows. `named` is the
/// row's name and what screen readers hear of it.
fn icon_row(
    state: State,
    first: bool,
    named: (
        impl Fn() -> String + Copy + 'static,
        impl Fn() -> String + Copy + 'static,
    ),
    picture: impl Fn() -> Option<PathBuf> + 'static,
    shown: impl IntoElement,
    to: Target,
    remove: impl Fn() + 'static,
) -> impl IntoElement {
    let l = &PHONE;
    let (name, spoken) = named;
    menu_key()
        .items(move || {
            picture_menu(
                strings::CHOOSE_ICON,
                strings::REMOVE_ICON,
                picture().is_some(),
            )
        })
        .title(move || Some(SharedString::from(name())))
        .accessibility_label(move || Some(SharedString::from(spoken())))
        .on_select(move |choice: &SharedString| match choice.as_ref() {
            "choose" => state.live.pick_image(to.clone()),
            _ => remove(),
        })
        // The row keeps the button's words for finding it.
        .child(
            item(first)
                .row_feedback()
                .label(spoken)
                .accessibility_elements_hidden(true)
                .child(label(name, l.row_title).flex_1().truncate())
                .child(shown),
        )
}

/// A member's row. With actions this user may take on them, it opens the
/// system's menu of them; a removal asks first.
fn member(
    state: State,
    server: ServerKey,
    row: ReadSignal<MemberRow>,
    at: ReadSignal<usize>,
) -> impl IntoElement {
    let actions = move || {
        let r = row.get();
        (state.live.server().filter(|s| s.key == server))
            .map(|s| scene::person_menu(&s, r.id, r.admin, r.silenced))
            .unwrap_or_default()
    };
    let spoken = move || row.with(|r| r.spoken(state.live.now.get()));
    when(
        move || !actions().is_empty(),
        move || {
            menu_key()
                .items(move || {
                    actions()
                        .into_iter()
                        .map(|a| {
                            nsh_base::MenuButtonItem::new(admin::action_id(a), a.label().get())
                                .destructive(a.is_danger())
                        })
                        .collect::<Vec<_>>()
                })
                .title(move || Some(SharedString::from(row.with(MemberRow::full_name))))
                .accessibility_label(move || Some(SharedString::from(spoken())))
                .on_select(move |id: &SharedString| {
                    let Some(action) = actions()
                        .into_iter()
                        .find(|a| admin::action_id(*a) == id.as_ref())
                    else {
                        return;
                    };
                    let r = row.get_untracked();
                    let who = (r.name.as_str(), r.suffix.as_deref());
                    state
                        .live
                        .person_action(server, r.id, who, action, || {}, admin::ask);
                })
                // The system's button over the row is what screen readers
                // reach; the row keeps the same words for finding it.
                .child(
                    body(state, server, row, at, true)
                        .label(spoken)
                        .accessibility_elements_hidden(true),
                )
        },
    )
    .otherwise(move || {
        body(state, server, row, at, false)
            .role(AccessibilityRole::Text)
            .label(spoken)
    })
}

/// The row as it shows: avatar, name and whether online or when last
/// seen, the admin tag,
/// and with a menu the more glyph. A hairline above all but the first.
/// The name truncates; the suffix and `（你）` after it never do.
fn body(
    state: State,
    server: ServerKey,
    row: ReadSignal<MemberRow>,
    at: ReadSignal<usize>,
    menu: bool,
) -> View {
    let l = &PHONE;
    let name = move || row.with(|r| r.name.clone());
    // Only a member online has a face the room lists.
    let face = move || row.with(|r| state.live.member_face_on(server, r));
    view()
        .min_h(px(l.item))
        .flex_row()
        .items_center()
        .gap(px(l.member_gap))
        .px(px(l.item_x))
        .border_t(move || px(if at.get() > 0 { l.hairline } else { 0.0 }))
        .border_color(move || colors().line_strong)
        .when(menu, Feedback::row_feedback)
        .child(avatar(face, l.avatar, || false, || None))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(SPACE_1))
                .child(
                    view()
                        .flex_row()
                        .items_baseline()
                        .child(label(name, l.row_title).truncate().flex_shrink(1.0))
                        .child(
                            label(
                                move || row.with(|r| name_tail(r.suffix.as_deref(), r.is_me)),
                                l.row_title,
                            )
                            .text_color(move || colors().text_tertiary)
                            .flex_none(),
                        ),
                )
                .child(
                    label(move || row.with(|r| r.status(state.live.now.get())), l.body)
                        .text_color(move || colors().text_secondary),
                ),
        )
        .child(when(move || row.with(|r| r.admin), admin_tag))
        .children(menu.then(|| {
            view()
                .text_color(move || colors().text_secondary)
                .child(icon("ellipsis", l.icon))
        }))
}
