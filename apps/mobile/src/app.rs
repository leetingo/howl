//! The root: the theme, the state, and the screens over them. One stack
//! of pages: the root (the server rail and the channel card), the room
//! page with its chat, watch or preview over it, and 通知, 我 with
//! 个人资料 over it, or 设置 with one of its pages over it. The root page
//! holds the dock and the floating window, which go and come with it.

use nsh_core::element::desktop::window;
use nsh_core::prelude::*;

use howl_ui::live::NoCore;
use howl_ui::strings;
use howl_ui::theme::{PHONE, colors, weight};
use howl_ui::update::RELEASES_URL;

use crate::parts::primary;
use crate::state::{Page, Setting, start};
use crate::{channel, chat, home, inbox, preview, settings, sheets, viewer, watch, welcome};

#[component]
pub fn App() -> impl IntoElement {
    let state = match start() {
        Ok(state) => state,
        Err(why) => return window().id("main").content(move || no_core(why)),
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
                move || state.live.died.get(),
                || no_core(NoCore::Died),
            ))
            .child(when(
                move || {
                    let empty = state.live.servers.with(Vec::is_empty);
                    state.live.loaded.get() && empty && !state.live.died.get()
                },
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
                                .child(when(has(Page::Watch), move || watch::page(state)))
                                .child(when(
                                    move || state.preview_shown(),
                                    move || preview::page(state),
                                ))
                                .child(when(has(Page::Inbox), move || inbox::page(state)))
                                .child(when(has(Page::Me), move || settings::me_page(state)))
                                .child(when(has(Page::Profile), move || {
                                    settings::profile_page(state)
                                }))
                                .child(when(has(Page::Settings), move || settings::page(state)))
                                .children(Setting::ALL.map(|s| {
                                    when(has(Page::Setting(s)), move || {
                                        settings::setting_page(state, s)
                                    })
                                })),
                        )
                        .child(settings::tour(state))
                        .child(home::notes(state))
                        .child(home::holds(state))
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

/// The page while no core runs: it says why and what to do. Nothing on it
/// starts one.
fn no_core(why: NoCore) -> impl IntoElement {
    let l = &PHONE;
    let (wrong, remedy) = why.lines();
    view()
        .flex_1()
        .justify_center()
        .items_center()
        .gap(px(l.icon_text))
        .bg(move || colors().surface_rail)
        .child(
            text(wrong)
                .text_size(px(l.nav_title))
                .font_weight(weight(l.bold))
                .text_color(move || colors().text_primary)
                .role(AccessibilityRole::Text),
        )
        .child(
            text(remedy)
                .text_size(px(l.body))
                .text_color(move || colors().text_secondary)
                .role(AccessibilityRole::Text),
        )
        .child(why.needs_update().then(|| {
            primary(|| strings::OPEN_RELEASE_PAGE)
                .mt(px(l.stage_actions_top))
                .on_press(|| drop(open_url(RELEASES_URL)))
        }))
}
