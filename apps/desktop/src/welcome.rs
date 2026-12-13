use howl_ui::onboarding::{Layout, Welcome};
use howl_ui::strings;
use howl_ui::theme::{self, colors};
use nsh_core::prelude::*;

use crate::controls::switch;
use crate::state::State;
use crate::{dock, lobby};

pub fn page(state: State) -> impl IntoElement {
    // A saved server or a launch invite can arrive after the window opens.
    when(
        move || state.live.loaded.get() && state.joining.get().is_none(),
        move || welcome(state),
    )
    .otherwise(|| {
        view()
            .flex_1()
            .items_center()
            .justify_center()
            .bg(move || colors().surface_window)
            .child(crate::parts::spinner(theme::ICON_LG))
    })
}

fn welcome(state: State) -> View {
    let welcome = Welcome::new(state.live, state.lobby, state.guide);
    let muted = switch(
        strings::JOIN_MUTED,
        move || welcome.muted(),
        move |v| welcome.set_muted(v),
    );
    view()
        .relative()
        .flex_1()
        .flex_row()
        .bg(move || colors().surface_window)
        .test_id("welcome")
        .child(welcome.artwork().window_drag(true))
        .child(
            view()
                .flex_1()
                .min_w(px(theme::WELCOME_WIDTH + theme::RAIL_WIDTH))
                .pt(px(theme::RAIL_TOP))
                .pb(px(theme::SPACE_16))
                .child(
                    scroll()
                        .flex_1()
                        .map(move |scroll| state.guide.follow(scroll))
                        .child(
                            view().flex_grow(1.0).justify_center().items_center().child(
                                view()
                                    .w(px(theme::WELCOME_WIDTH))
                                    .gap(px(theme::SPACE_16))
                                    .child(welcome.heading(Layout::Desktop))
                                    .child(
                                        welcome.form(Layout::Desktop, muted, move || {
                                            lobby::join(state)
                                        }),
                                    ),
                            ),
                        ),
                ),
        )
        .child(dock::welcome_tools(state))
        .child(welcome.tour(Layout::Desktop))
}
