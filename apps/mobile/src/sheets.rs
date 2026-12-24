//! The sheets, one at a time. iOS presents them as the system's page
//! sheets at their detents; Android draws Material 3 bottom sheets.

use std::rc::Rc;

use howl_ui::core::{ServerKey, UserId};
use howl_ui::scene::full_name;
use howl_ui::strings;
use howl_ui::theme::PHONE;
use nsh_core::prelude::*;

use crate::extensions::{self, Over};
use crate::parts::{Deeper, SheetHost, Surface, page, present};
use crate::state::{Sheet, State};

pub fn sheets(state: State) -> impl IntoElement {
    // UIKit owns its dismissal. The Android sheet needs to stay mounted
    // until the host finishes sliding it and its scrim out of view.
    let current = if crate::look::ios() {
        state.sheet
    } else {
        let current = signal(None);
        effect(move || {
            if let Some(sheet) = state.sheet.get() {
                current.set(Some(sheet));
            }
        });
        current
    };
    each(
        move || current.get().into_iter().collect::<Vec<_>>(),
        |s| *s,
        move |s, _| {
            let host = SheetHost {
                active: state.sheet,
                current,
                sheet: s.get_untracked(),
            };
            content(state, host)
        },
    )
}

fn content(state: State, host: SheetHost) -> AnyElement {
    match host.sheet {
        Sheet::Join => crate::welcome::sheet(state, host).into_element(),
        Sheet::Volume(server, user) => {
            let name = move || {
                state
                    .member_on(server, user)
                    .map(|m| full_name(&m.name, m.suffix.as_deref(), false))
                    .unwrap_or_default()
            };
            // Rests tall enough to show the admin's actions too.
            let height =
                if untracked(|| crate::volume::shown_actions(state, server, user)).is_empty() {
                    PHONE.sheet_volume
                } else {
                    PHONE.sheet_person
                };
            present(
                host,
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
        Sheet::Bot(server, id) => bot(state, server, id, host).into_element(),
        Sheet::ServerSettings(server) => {
            crate::server_settings::sheet(state, server, host).into_element()
        }
        Sheet::Members(server) => {
            crate::server_settings::members(state, server, host).into_element()
        }
        Sheet::Invites(server) => present(
            host,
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
        Sheet::Network(server) => crate::network::sheet(state, server, host).into_element(),
        Sheet::ShareVolume => present(
            host,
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
    }
}

/// A bot's card, with the extension's admin page pushed over it
/// by 管理扩展.
fn bot(state: State, server: ServerKey, id: UserId, host: SheetHost) -> impl IntoElement {
    let managing = signal(false);
    let up = move || managing.set(false);
    let named = move || crate::bot::name(state, server, id);
    let manage = move || managing.set(true);
    present(
        host,
        named,
        PHONE.sheet_bot,
        crate::bot::page(state, server, id, Some(manage)),
        Some(Deeper {
            shown: Rc::new(move || managing.get()),
            up: Rc::new(up),
            pages: vec![
                when(
                    move || managing.get(),
                    move || extensions::over_page(state, server, Over::One(id), up),
                )
                .into_element(),
            ],
        }),
    )
}
