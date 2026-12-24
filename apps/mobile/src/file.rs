//! A file in the chat: its icon, name and size in a box, which a tap
//! fetches and hands to another app; and 发送文件 under the composer's +,
//! which picks files of any type and sends an image among them as a
//! picture.

use howl_ui::core::{Delivery, Message};
use howl_ui::files;
use howl_ui::motion::Feedback;
use howl_ui::scene::Head;
use howl_ui::strings;
use howl_ui::theme::{PHONE, colors};
use nsh_core::prelude::*;

use crate::look::{icon, label};
use crate::state::State;

/// The file of `message`, in the chat in view. A failed message's file does
/// nothing when tapped: the message's own menu sends it again.
pub fn row(state: State, message: ReadSignal<(Head, Message)>) -> impl IntoElement {
    let l = &PHONE;
    let file = move || message.with(|(_, m)| m.file.clone());
    let sent = move || message.with(|(_, m)| m.delivery != Delivery::Failed);
    let opens = move || sent() && file().is_some_and(|f| files::reachable(&f));
    let name = move || file().map(|f| f.name).unwrap_or_default();
    let detail = move || file().map(|f| files::detail(&f)).unwrap_or_default();
    view()
        .max_w(px(l.file_card_width))
        .h(px(l.file_card))
        .px(px(l.file_pad))
        .flex_row()
        .items_center()
        .gap(px(l.file_pad))
        .rounded(px(l.radius_media))
        .border(px(l.hairline))
        .border_color(move || colors().line)
        .bg(move || colors().surface_input)
        .role(AccessibilityRole::Button)
        .label(move || {
            let file = strings::file_of(&name(), &detail());
            strings::spoken(&[strings::OPEN_FILE.get(), &file])
        })
        .accessibility_state(move || AccessibilityState {
            disabled: !opens(),
            ..AccessibilityState::default()
        })
        .tile_feedback()
        .disabled(move || !opens())
        .test_id("file")
        .on_press(move || {
            let at = untracked(|| opens().then(|| state.chat_place()).flatten());
            if let Some(at) = at {
                message.with_untracked(|(_, m)| state.live.open_file(&at, m));
            }
        })
        .child(
            view()
                .w(px(l.file_icon))
                .h(px(l.file_icon))
                .rounded(px(l.radius_media))
                .items_center()
                .justify_center()
                .bg(move || colors().fill_key)
                .text_color(move || colors().text_secondary)
                .child(icon("file", l.icon_sheet)),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .child(
                    label(name, l.body)
                        .font_weight(howl_ui::theme::weight(l.medium))
                        .text_color(move || colors().text_primary)
                        .truncate(),
                )
                .child(
                    label(detail, l.caption)
                        .font_family(crate::look::MONO)
                        .text_color(move || colors().text_tertiary),
                ),
        )
}

/// The composer's +: the system's picker for files of any type, for the
/// chat in view while its server is online; else nothing, as with a
/// draft.
pub fn pick(state: State) {
    let at = untracked(|| state.chat_place().filter(|_| state.live.online()));
    if let Some(at) = at {
        state.live.pick_file(at);
    }
}
