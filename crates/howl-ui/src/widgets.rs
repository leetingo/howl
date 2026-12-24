//! Shared `nsh-core` view helpers and accessibility builders used by both apps.

use nsh_core::Checked;
use nsh_core::prelude::*;

use crate::scene;
use crate::theme::colors;

fn checked_val(v: bool) -> Checked {
    if v { Checked::True } else { Checked::False }
}

pub fn a11y_checked(checked: bool) -> AccessibilityState {
    AccessibilityState {
        checked: Some(checked_val(checked)),
        ..AccessibilityState::default()
    }
}

pub fn a11y_selected(selected: bool) -> AccessibilityState {
    AccessibilityState {
        selected,
        ..AccessibilityState::default()
    }
}

pub fn a11y_disabled(disabled: bool) -> AccessibilityState {
    AccessibilityState {
        disabled,
        ..AccessibilityState::default()
    }
}

pub fn a11y_pressed(pressed: bool) -> AccessibilityState {
    AccessibilityState {
        pressed: Some(checked_val(pressed)),
        ..AccessibilityState::default()
    }
}

pub fn a11y_expanded(expanded: bool) -> AccessibilityState {
    AccessibilityState {
        expanded: Some(expanded),
        ..AccessibilityState::default()
    }
}

/// Renders a message's runs: each `@` mention, and the bot command, in
/// `weight` on its own fill, rounded by `radius` and padded by `pad_x`;
/// each link underlined in the accent text color, opening its URL in the
/// browser when pressed. `whose` gives the command's span the app's way to
/// say whose it is. The spans stay while the runs are the same: what
/// `runs` reads changes far more often, as the server with each speaker.
pub fn text_spans(
    runs: impl Fn() -> Vec<scene::TextRun> + Copy + 'static,
    weight: FontWeight,
    radius: f32,
    pad_x: f32,
    whose: impl Fn(Text, String) -> Text + Copy + 'static,
) -> Text {
    let chip = move |span: Text| {
        span.font_weight(weight)
            .text_color(move || colors().text_primary)
            .bg(move || colors().fill_mention)
            .rounded(px(radius))
            .px(px(pad_x))
    };
    let runs = computed(runs);
    text("").child(dynamic(move || {
        runs.get()
            .into_iter()
            .map(|run| {
                let span = text(run.text);
                match run.kind {
                    scene::RunKind::Plain => span,
                    scene::RunKind::Mention => chip(span).test_id("mention"),
                    scene::RunKind::Command(bot) => whose(chip(span).test_id("command"), bot),
                    scene::RunKind::Link(url) => span
                        .text_color(move || colors().accent_text)
                        .underline()
                        .role(AccessibilityRole::Link)
                        .test_id("link")
                        .on_press(move || drop(open_url(url.clone()))),
                }
            })
            .collect::<Vec<_>>()
    }))
}

/// What a person of a presence row did: a channel's name in the secondary
/// ink, the words in `faint`.
pub fn presence_did(
    did: impl Fn() -> Vec<scene::PresenceRun> + Copy + 'static,
    faint: fn() -> Rgba,
) -> Text {
    text("").text_color(faint).child(dynamic(move || {
        did()
            .into_iter()
            .map(|run| {
                let span = text(run.text);
                match run.ink {
                    scene::PresenceInk::Place => span.text_color(move || colors().text_secondary),
                    scene::PresenceInk::Word => span.text_color(faint),
                }
            })
            .collect::<Vec<_>>()
    }))
}

mod chat;
pub use chat::{InView, Timeline};
