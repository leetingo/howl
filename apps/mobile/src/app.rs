//! The root: the theme, the state, and the screens over them. One stack
//! of pages: the root (the server rail and the channel card), the room
//! page with its chat, watch or preview over it, and 通知 or 我, with a
//! page of its settings over 我. The root page holds the dock and the
//! floating window, which go and come with it.

use nsh_core::element::desktop::window;
use nsh_core::prelude::*;

use howl_ui::strings;
use howl_ui::theme::{PHONE, colors, weight};

use crate::state::{Page, Setting, start};
use crate::{channel, chat, home, inbox, preview, settings, sheets, viewer, watch, welcome};

#[component]
pub fn App() -> impl IntoElement {
    let Some(state) = start() else {
        return window().id("main").content(newer_data);
    };
    let has = move |page: Page| move || state.route.get().pages().contains(&page);
    let launch = howl_ui::onboarding::launch(howl_ui::onboarding::Layout::Phone);
    window().id("main").content(move || {
        view()
            .flex_1()
            .relative()
            .bg(move || colors().surface_rail)
            .text_color(move || colors().text_primary)
            .child(when(
                move || state.live.loaded.get() && state.live.servers.with(Vec::is_empty),
                move || welcome::page(state),
            ))
            .child(when(
                move || state.live.servers.with(|s| !s.is_empty()),
                move || {
                    view()
                        .flex_1()
                        .relative()
                        .child(
                            nsh_base::nav_stack()
                                .flex_1()
                                .child(home::page(state))
                                .child(when(has(Page::Room), move || channel::page(state)))
                                .child(when(has(Page::Chat), move || chat::page(state)))
                                .child(when(
                                    move || state.watch_shown().is_some(),
                                    move || watch::page(state),
                                ))
                                .child(when(
                                    move || state.preview_shown(),
                                    move || preview::page(state),
                                ))
                                .child(when(has(Page::Inbox), move || inbox::page(state)))
                                .child(when(has(Page::Me), move || settings::page(state)))
                                .children(Setting::ALL.map(|s| {
                                    when(has(Page::Setting(s)), move || {
                                        settings::setting_page(state, s)
                                    })
                                })),
                        )
                        .child(settings::tour(state))
                        .child(home::notes(state))
                        .child(sheets::sheets(state))
                        .child(when(
                            move || state.live.viewed().is_some(),
                            move || viewer::page(state),
                        ))
                },
            ))
            .child(launch())
    })
}

/// The page when a later build wrote the app's data: it says so and asks
/// for an update. Nothing on it can change that data.
fn newer_data() -> impl IntoElement {
    let l = &PHONE;
    view()
        .flex_1()
        .justify_center()
        .items_center()
        .gap(px(l.icon_text))
        .bg(move || colors().surface_rail)
        .child(
            text(strings::NEWER_DATA)
                .text_size(px(l.nav_title))
                .font_weight(weight(l.bold))
                .text_color(move || colors().text_primary)
                .role(AccessibilityRole::Text),
        )
        .child(
            text(strings::UPDATE_HOWL)
                .text_size(px(l.body))
                .text_color(move || colors().text_secondary)
                .role(AccessibilityRole::Text),
        )
}
