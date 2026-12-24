//! The server rail on the root page's left: one mark per saved server in
//! the saved order, then the add key. The server in view is a rounded
//! square with a pill on its left; the call's server carries a voice
//! badge. A tap shows that server; a held finger opens the system's
//! context menu: 断开连接 on a server with a link, and 移除服务器 on any
//! server not in view. The server in view has its full menu on the
//! card's title.

use howl_ui::core::{Server, ServerKey};
use howl_ui::motion::{self, Feedback, Highlight};
use howl_ui::scene::{self, Phase};
use howl_ui::theme::{PHONE, colors, half, ringed, weight};
use howl_ui::{images, strings};
use nsh_core::prelude::*;

use crate::look::{dot, icon, label};
use crate::state::{Sheet, State};

pub fn rail(state: State) -> impl IntoElement {
    let l = &PHONE;
    let highlight = Highlight::track(move || state.live.server().map(|s| s.key));
    let keys = move || {
        state
            .live
            .servers
            .with(|all| all.iter().map(|s| s.key).collect::<Vec<_>>())
    };
    scroll()
        .w(px(l.rail))
        .flex_none()
        // The scroll clips: the content starts lower by what the unread dot
        // sticks out above a mark, and the scroll starts higher by as much, so
        // the first mark keeps its line with the channel card's top.
        .mt(px(-l.rail_badge_out))
        .scrollbar(nsh_core::ScrollbarSetting::Hidden)
        .role(AccessibilityRole::List)
        .label(strings::SERVERS)
        .test_id("rail")
        .child(
            view()
                .items_center()
                .gap(px(l.rail_gap))
                .pt(px(l.rail_badge_out))
                .pb(move || px(crate::dock::room(state, crate::state::Page::Root)))
                .child(
                    highlight
                        .marker()
                        .left(px(0.0))
                        .my(px(half(l.rail_item - l.rail_pill_height)))
                        .w(px(l.rail_pill))
                        .rounded_r(px(half(l.rail_pill)))
                        .bg(|| colors().text_primary)
                        .test_id("server-highlight"),
                )
                .child(each(
                    keys,
                    |k| *k,
                    move |k, _| item(state, k.get_untracked(), highlight),
                ))
                .child(add(state)),
        )
}

/// 添加服务器: the join sheet.
fn add(state: State) -> impl IntoElement {
    let l = &PHONE;
    view()
        .w(px(l.rail_item))
        .h(px(l.rail_item))
        .rounded_full()
        .items_center()
        .justify_center()
        .bg(move || colors().surface_window)
        .text_color(move || colors().action)
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(strings::ADD_SERVER)
        .test_id("rail-add")
        .on_press(move || state.sheet.set(Some(Sheet::Join)))
        .child(icon("plus", l.icon))
}

/// What a server's mark says after its name: the link's state, or the
/// call's channel. Only the server in view, the call's and one that needs
/// the user have one.
fn line(state: State, server: &Server) -> Option<String> {
    let call = state.live.call().map(|s| s.key);
    let shown = state.live.server().map(|s| s.key);
    let server = state.live.shown(server.clone());
    if Some(server.key) != call && Some(server.key) != shown && !scene::needs_user(&server) {
        return None;
    }
    match Phase::of(Some(&server)) {
        Phase::Lobby(None) => Some(strings::SERVER_LEFT.get().to_owned()),
        Phase::Lobby(Some(why)) => Some(scene::refusal_line(why)),
        Phase::Connecting => Some(strings::CONNECTING.get().to_owned()),
        Phase::Retrying { .. } => Some(strings::RECONNECTING.get().to_owned()),
        Phase::Online => {
            let channel = server.room.as_ref().and_then(scene::my_channel);
            channel
                .filter(|_| Some(server.key) == call)
                .map(strings::in_channel)
        }
        Phase::Welcome => None,
    }
}

fn item(state: State, key: ServerKey, highlight: Highlight<ServerKey>) -> impl IntoElement {
    let l = &PHONE;
    let server = move || {
        state
            .live
            .servers
            .with(|all| all.iter().find(|s| s.key == key).cloned())
    };
    let name = move || server().map(|s| s.label).unwrap_or_default();
    let shown = move || highlight.is_selected(key);
    let in_call = move || state.live.call().is_some_and(|s| s.key == key);
    let unread = move || server().is_some_and(|s| state.live.unread(&s));
    let needs_user = move || server().is_some_and(|s| scene::needs_user(&state.live.shown(s)));
    let line = move || server().and_then(|s| line(state, &s));
    let face = computed(move || {
        server()
            .map(|s| images::server_face(&s))
            .unwrap_or_default()
    });
    let radius = move || {
        px(if shown() {
            l.rail_current_radius
        } else {
            half(l.rail_item)
        })
    };
    let color = move || colors().avatar(face.with(|f| f.color));
    let glyph = view()
        .w(px(l.rail_item))
        .h(px(l.rail_item))
        .rounded(radius)
        .overflow_hidden()
        .items_center()
        .justify_center()
        .bg(color)
        .test_id("server-mark")
        .transition_all()
        .duration(|| motion::duration(howl_ui::theme::DURATION_RELEASE))
        .ease_out()
        .child(
            when(
                move || face.with(|f| f.picture.is_some()),
                move || crate::look::picture(move || face.with(|f| f.picture.clone())),
            )
            .otherwise(move || {
                label(move || face.with(|f| f.initial.clone()), l.rail_text)
                    .font_weight(weight(l.semibold))
                    .text_color(move || colors().text_on_accent)
            }),
        );
    let mark = view()
        .relative()
        .w(px(l.rail_item))
        .h(px(l.rail_item))
        .child(glyph)
        .child(when(in_call, move || {
            view()
                .absolute()
                .right(px(-l.rail_badge_out))
                .bottom(px(-l.rail_badge_out))
                .w(px(ringed(l.rail_badge, l.ring_gap)))
                .h(px(ringed(l.rail_badge, l.ring_gap)))
                .rounded_full()
                .border(px(l.ring_gap))
                .border_color(move || colors().surface_rail)
                .items_center()
                .justify_center()
                .bg(move || colors().accent)
                .text_color(move || colors().accent_on)
                .test_id("rail-voice")
                .map(|v| motion::enter(v, 0.0, 0.65))
                .child(icon("speaker-wave", l.rail_badge_icon))
        }))
        .child(when(unread, move || {
            view()
                .absolute()
                .right(px(-l.rail_badge_out))
                .top(px(-l.rail_badge_out))
                .child(dot(l.unread_dot))
        }))
        // In the unread dot's place, which a server with no link never
        // shows.
        .child(when(needs_user, move || {
            view()
                .absolute()
                .right(px(-l.rail_badge_out))
                .top(px(-l.rail_badge_out))
                .child(dot(l.unread_dot).bg(move || colors().warning))
                .test_id("needs-user")
        }));

    let row = view()
        .relative()
        .w(px(l.rail))
        .items_center()
        .role(AccessibilityRole::Button)
        .label(move || {
            let mut parts = vec![name()];
            parts.extend(line());
            if unread() {
                parts.push(strings::NEW_MESSAGES.get().to_owned());
            }
            strings::spoken(&parts.iter().map(String::as_str).collect::<Vec<_>>())
        })
        .accessibility_state(move || AccessibilityState {
            selected: shown(),
            ..AccessibilityState::default()
        })
        .test_id("rail-server")
        .map(move |v| highlight.row(v, key))
        .rounded_full()
        .key_feedback()
        .on_press(move || {
            if !untracked(shown) {
                haptic(Haptic::Selection);
            }
            state.show_server(key);
        })
        .child(mark);
    let held = move || {
        let menu = scene::server_menu(server().as_ref());
        let disconnect = (menu.disconnect)
            .then(|| nsh_base::MenuButtonItem::new("disconnect", strings::DISCONNECT.get()));
        let remove = (menu.remove && !shown()).then(|| {
            nsh_base::MenuButtonItem::new("remove-server", strings::REMOVE_SERVER.get())
                .icon("trash")
                .destructive(true)
        });
        disconnect.into_iter().chain(remove).collect::<Vec<_>>()
    };
    // A menu keeps the items it opened with: each runs only while offered.
    let chosen = move |id: &SharedString| {
        let offered = untracked(held).iter().any(|i| i.id == *id);
        match untracked(server) {
            Some(s) if offered && &**id == "disconnect" => state.disconnect(s.key),
            Some(s) if offered && &**id == "remove-server" => {
                howl_ui::live::remove_server(&s, crate::admin::ask);
            }
            _ => {}
        }
    };
    // The row itself is the trigger: a hold that opens the menu cancels only
    // the trigger's own press, so with an inner trigger the row's press would
    // still show that server on release.
    nsh_base::context_menu()
        .items(held)
        .disabled(move || held().is_empty())
        .title(move || Some(SharedString::from(name())))
        .on_select(chosen)
        .trigger(row)
}
