//! The server rail on the window's base: every saved server as its
//! mark, the shown one a rounded square with the pill at its left and the
//! call's one with the voice badge, then the key that adds one.

use howl_ui::core::{Server, ServerKey};
use howl_ui::language::Word;
use howl_ui::live::{self, core};
use howl_ui::motion::{self, Feedback, Highlight};
use howl_ui::scene::{self, Phase, Signal};
use howl_ui::theme::{self, colors};
use howl_ui::{images, strings};
use nsh_core::AccessibilityValue;
use nsh_core::prelude::*;

use crate::parts::{Typeset, base, base_ring, dot, icon, icon_picture, mica, tip};
use crate::popup::{self, At, MenuItem};
use crate::state::State;
use crate::volume;

/// Every server as its mark, then the key that adds one right under
/// them. The dock covers the rail's foot, so the list ends above it.
/// With the system's title bar, the rail's top holds no window buttons.
pub fn rail(state: State, system_title_bar: bool) -> View {
    let adding = move || state.adds_server();
    let highlight = Highlight::track(move || state.live.server().map(|s| s.key));
    let top = if system_title_bar {
        theme::SPACE_4
    } else {
        theme::RAIL_TOP
    };
    view()
        .w(px(theme::RAIL_WIDTH))
        .flex_none()
        .pt(px(top))
        .bg(base)
        .window_drag(true)
        .test_id("rail")
        .child(
            scroll().w_full().flex_1().min_h(px(0.0)).child(
                view()
                    .gap(px(theme::SPACE_4))
                    .items_center()
                    .pb(px(theme::COLUMN_FOOT))
                    .child(when(
                        move || state.live.server().is_some(),
                        move || {
                            highlight
                                .marker()
                                .left(px(0.0))
                                .my(px(theme::half(theme::RAIL_ITEM - theme::RAIL_MARKER_SHOWN)))
                                .w(px(theme::RAIL_MARKER))
                                .rounded_full()
                                .bg(|| colors().text_primary)
                                .test_id("marker")
                        },
                    ))
                    .child(each(
                        move || state.live.servers.get(),
                        |s| s.key,
                        move |s, _| server_tile(state, s, highlight),
                    ))
                    .child(add_key(state, adding)),
            ),
        )
}

/// The add key: a circle with +, which opens the card that adds a
/// server, selected while it is open.
fn add_key(state: State, adding: impl Fn() -> bool + Copy + 'static) -> impl IntoElement {
    view()
        .w(px(theme::RAIL_ICON))
        .h(px(theme::RAIL_ICON))
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(move || {
            if adding() {
                colors().fill_key
            } else {
                colors().fill_selected
            }
        })
        // Over Mica the fill alone nearly vanishes: a hairline outlines it,
        // as WinUI's controls on Mica take a stroke.
        .border(move || px(if mica() { theme::SPACE_HAIRLINE } else { 0.0 }))
        .border_color(move || colors().line)
        .key_feedback()
        .hover(|s| s.bg(|| colors().fill_key))
        .role(AccessibilityRole::Button)
        .label(strings::ADD_SERVER)
        .accessibility_state(move || AccessibilityState {
            selected: adding(),
            ..AccessibilityState::default()
        })
        .tooltip(side_tip(strings::ADD_SERVER))
        .test_id("add")
        .on_press(move || state.add_server())
        .child(icon("plus", theme::ICON_LG, move || colors().action))
}

/// A hint beside the rail: over a key this near the window's edge, a long
/// one would leave the window.
fn side_tip(hint: impl IntoReactive<SharedString>) -> impl IntoTooltip {
    nsh_base::tooltip()
        .placement(Placement::Right)
        .child(tip(hint))
}

fn marker(height: f32) -> View {
    view()
        .absolute()
        .left(px(0.0))
        .top(px(theme::half(theme::RAIL_ITEM - height)))
        .w(px(theme::RAIL_MARKER))
        .h(px(height))
        .rounded_full()
        .bg(move || colors().text_primary)
        .accessibility_elements_hidden(true)
}

/// One server: its icon, else its letter on its color, a circle that
/// turns a rounded square while shown; the voice badge while this user's
/// call is there and online, with this user in its voice, and the warning dot while it needs the
/// user. A press only shows it: the call stays where it is. A right click
/// opens the shown server's menu; on another, whose state the window does
/// not show, only 移除服务器. A server that is not connected shows no
/// state.
fn server_tile(
    state: State,
    s: ReadSignal<Server>,
    highlight: Highlight<ServerKey>,
) -> impl IntoElement {
    let key = s.with_untracked(|s| s.key);
    let shown = move || highlight.is_selected(key);
    let online = move || Phase::of(Some(&state.live.shown(s.get()))) == Phase::Online;
    let unread = move || !shown() && state.live.unread(&s.get());
    let call_here = move || state.voice_call().is_some_and(|c| c.key == key) && online();
    let face = move || s.with(images::server_face);
    let picture = move || face().picture.map(|p| p.to_string_lossy().into_owned());
    let tile = move || colors().avatar(face().color);
    view()
        .w(px(theme::RAIL_WIDTH))
        .h(px(theme::RAIL_ITEM))
        .relative()
        .items_center()
        .justify_center()
        .group()
        .map(move |v| highlight.row(v, key))
        .child(when(unread, || {
            marker(theme::UNREAD_MARKER).test_id("unread")
        }))
        .child(when(
            move || !shown(),
            || {
                marker(theme::RAIL_MARKER_HOVER)
                    .opacity(0.0)
                    .transition_opacity()
                    .duration(|| motion::duration(theme::DURATION_FAST))
                    .group_hover(|s| s.opacity(1.0))
            },
        ))
        .child(
            view()
                .relative()
                .w(px(theme::RAIL_ICON))
                .h(px(theme::RAIL_ICON))
                .rounded_full()
                .key_feedback()
                .role(AccessibilityRole::Button)
                .label(move || s.with(|s| s.label.clone()))
                .accessibility_value(move || {
                    let signal = Signal::of(&state.live.shown(s.get())).label();
                    let mut parts = vec![signal.as_str()];
                    if unread() {
                        parts.push(strings::NEW_MESSAGES.get());
                    }
                    Some(AccessibilityValue {
                        text: Some(strings::spoken(&parts).into()),
                        ..AccessibilityValue::default()
                    })
                })
                .accessibility_state(move || AccessibilityState {
                    selected: shown(),
                    ..AccessibilityState::default()
                })
                .tooltip(side_tip(move || s.with(|s| s.label.clone())))
                .on_press(move || state.view(key))
                .on_context_menu(move |e: &ContextMenuEvent| {
                    let items = if untracked(shown) {
                        server_menu(state, &s.get_untracked())
                    } else {
                        remove_menu(&s.get_untracked())
                    };
                    popup::context_menu(items, At::Pointer(e.page_position));
                })
                // The icon clips to the tile; the marks sit over its edge.
                .child(
                    view()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .overflow_hidden()
                        .rounded(move || {
                            px(if shown() {
                                theme::RADIUS_SERVER_TILE
                            } else {
                                theme::half(theme::RAIL_ICON)
                            })
                        })
                        .bg(tile)
                        .transition_all()
                        .duration(|| motion::duration(theme::DURATION_RELEASE))
                        .ease_out()
                        .child(
                            text(move || scene::initial(&s.with(|s| s.label.clone())))
                                .font(theme::FONT_TILE_LETTER)
                                .text_color(move || colors().tile_text)
                                .accessibility_elements_hidden(true),
                        )
                        .child(icon_picture(picture)),
                )
                .child(when(call_here, voice_badge))
                .child(when(
                    move || scene::needs_user(&state.live.shown(s.get())),
                    || dot(move || colors().warning, base_ring).test_id("needs-user"),
                )),
        )
}

/// The voice badge on the call's server: the speaker on the accent,
/// which marks voice.
fn voice_badge() -> impl IntoElement {
    view()
        .absolute()
        .right(px(-theme::RAIL_BADGE_OFFSET))
        .bottom(px(-theme::RAIL_BADGE_OFFSET))
        .p(px(theme::RAIL_BADGE_RING))
        .rounded_full()
        .bg(base_ring)
        .map(|v| motion::enter(v, 0.0, 0.7))
        .test_id("in-call")
        .accessibility_elements_hidden(true)
        .child(
            view()
                .w(px(theme::RAIL_BADGE))
                .h(px(theme::RAIL_BADGE))
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(move || colors().accent)
                .child(icon("speaker", theme::ICON_XS, move || colors().accent_on)),
        )
}

fn item(label: Word, icon: &'static str) -> MenuItem {
    MenuItem::new(label.get()).icon(icon)
}

/// 移除服务器 for a server not in view.
fn remove_menu(server: &Server) -> Vec<MenuItem> {
    let server = server.clone();
    let remove = item(strings::REMOVE_SERVER, "x")
        .destructive(true)
        .on_select(move || live::remove_server(&server, volume::ask));
    vec![remove]
}

/// Copies a new invite link of `key`: an admin's if `admin`.
pub fn copy_invite(state: State, key: ServerKey, admin: bool) {
    // The link copies, and 已复制邀请链接 shows, only for the server shown.
    state.view(key);
    let asked = core(|c| c.copy_invite(key, admin));
    state.live.invite.set(asked);
}

/// A server's menu, from its tile or from the column's header: for an
/// admin an admin's invite; the invite links still open; for an admin the
/// server's settings, for anyone else 成员; then 断开连接 while connected
/// and remove it; last, the server's address and version, which no one
/// chooses. The column's
/// invite key copies a member's link, so the menu does not.
pub fn server_menu(state: State, server: &Server) -> Vec<MenuItem> {
    let menu = scene::server_menu(Some(server));
    let key = server.key;
    let mut items = Vec::new();
    if menu.copy_admin_invite {
        let copy = item(strings::COPY_ADMIN_INVITE, "shield");
        items.push(copy.on_select(move || copy_invite(state, key, true)));
    }
    if menu.invites {
        items.push(item(strings::OPEN_INVITES, "user-plus").on_select(move || {
            state.view(key);
            state.live.invites_open(key);
            state.invites_open.set(Some(key));
        }));
    }
    if menu.server_settings {
        items.push(
            item(strings::SERVER_SETTINGS, "settings").on_select(move || {
                state.view(key);
                core(|c| c.list_members(key));
                state.server_settings_open.set(Some(key));
            }),
        );
    }
    if menu.members {
        items.push(item(strings::MEMBERS, "users").on_select(move || {
            state.view(key);
            core(|c| c.list_members(key));
            state.server_settings_open.set(Some(key));
        }));
    }
    if (menu.disconnect || menu.remove) && !items.is_empty() {
        items.push(MenuItem::separator());
    }
    if menu.disconnect {
        items.push(item(strings::DISCONNECT, "plug").on_select(move || {
            core(|c| c.leave(key));
        }));
    }
    if menu.remove {
        let server = server.clone();
        items.push(
            item(strings::REMOVE_SERVER, "x")
                .destructive(true)
                .on_select(move || live::remove_server(&server, volume::ask)),
        );
    }
    items.push(MenuItem::separator());
    let info = scene::server_info(server).into_iter();
    items.extend(info.map(|line| MenuItem::new(line).disabled(true)));
    items
}
