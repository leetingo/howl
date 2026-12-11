//! The sheets, one at a time. iOS presents them as the system's page
//! sheets at their detents; Android draws Material 3 bottom sheets.

use howl_ui::scene::full_name;
use howl_ui::strings;
use howl_ui::theme::PHONE;
use nsh_core::prelude::*;

use crate::parts::{Surface, page, present};
use crate::state::{Sheet, State};

pub fn sheets(state: State) -> impl IntoElement {
    each(
        move || state.sheet.get().into_iter().collect::<Vec<_>>(),
        |s| *s,
        move |s, _| match s.get_untracked() {
            Sheet::Join => crate::welcome::sheet(state).into_element(),
            Sheet::Volume(server, user) => {
                let name = move || {
                    state
                        .member_on(server, user)
                        .map(|m| full_name(&m.name, m.suffix.as_deref(), false))
                        .unwrap_or_default()
                };
                // Rests tall enough to show the admin's actions too.
                let height =
                    if untracked(|| crate::admin::admin_actions(state, server, user)).is_empty() {
                        PHONE.sheet_volume
                    } else {
                        PHONE.sheet_person
                    };
                present(
                    state,
                    name,
                    height,
                    page(
                        "volume",
                        name,
                        Surface::Form,
                        crate::volume::page(state, server, user),
                    )
                    .header_title(crate::volume::title(state, server, user)),
                    None,
                )
                .into_element()
            }
            Sheet::ServerSettings(server) => {
                crate::server_settings::sheet(state, server).into_element()
            }
            Sheet::Members(server) => crate::server_settings::members(state, server).into_element(),
            Sheet::Invites(server) => present(
                state,
                || strings::INVITE_LINKS.get().to_owned(),
                PHONE.sheet_server_settings,
                page(
                    "invites",
                    strings::INVITE_LINKS,
                    Surface::Form,
                    crate::invites::page(state, server),
                ),
                None,
            )
            .into_element(),
            Sheet::ShareVolume => present(
                state,
                || strings::SHARE_VOLUME.get().to_owned(),
                PHONE.sheet_volume,
                page(
                    "share-volume",
                    strings::SHARE_VOLUME,
                    Surface::Form,
                    crate::volume::share_page(state),
                ),
                None,
            )
            .into_element(),
        },
    )
}
