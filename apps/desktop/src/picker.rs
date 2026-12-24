//! The app's own picker of what to share, where the system has none, as
//! on Windows: a window of each screen and each window as a tile with its
//! picture and its name, four to a row under 屏幕 and 窗口, then the
//! share's quality and sound. A press on a tile chooses it and 共享 shares
//! it; 取消, Esc or closing the window shares nothing.

use howl_ui::core::{ShareSource, Still};
use howl_ui::language::Word;
use howl_ui::live::core;
use howl_ui::motion::{self, Feedback};
use howl_ui::share::{self, Asked, ShareChoice, ShareChoices};
use howl_ui::strings;
use howl_ui::task::owned;
use howl_ui::theme::{self, colors};
use nsh_core::desktop::WindowKind;
use nsh_core::element::ImageSrc;
use nsh_core::element::desktop::{OpenChange, window};
use nsh_core::prelude::*;

use crate::controls::{Button, Segments, button, footer, form_row, segmented, switch};
use crate::parts::{Typeset, icon, least_size};
use crate::state::State;

/// Each still taken so far, by its source.
type Stills = Signal<Vec<(ShareSource, Still)>>;

/// Tiles in a row of the grid.
const ROW: usize = 4;

pub fn picker(state: State) -> impl IntoElement {
    window()
        .id("share-picker")
        .kind(WindowKind::Dialog)
        .parent("main")
        .title(strings::SHARE_SCREEN)
        .default_size(size(px(theme::PICKER_WIDTH), px(theme::PICKER_HEIGHT)))
        .attributes(least_size(
            theme::PICKER_MIN_WIDTH,
            theme::PICKER_MIN_HEIGHT,
        ))
        .open(move || state.picking.get().is_some())
        .on_open_change(move |e: &OpenChange| {
            if !e.open {
                state.picking.set(None);
            }
        })
        .content(move || {
            view()
                .flex_1()
                .bg(move || colors().surface_popover)
                .text_color(move || colors().text_primary)
                .child(dynamic(move || {
                    let (asked, choices) = state.picking.get()?;
                    Some(body(state, asked, choices))
                }))
        })
}

/// One pick's tiles, its rows and its buttons. Its stills come one by one
/// while it shows, and stop as it goes.
fn body(state: State, asked: Asked, choices: ShareChoices) -> impl IntoElement {
    let close = move || state.picking.set(None);
    on_key_with("escape", KeyOptions::default(), move |_| close());
    let stills: Stills = signal(Vec::new());
    let sources = (choices.screens.iter().chain(&choices.windows))
        .map(|c| c.pick.source.clone())
        .collect();
    if let Some(mut taken) = core(|c| c.stills(sources)) {
        owned(async move {
            while let Some(still) = taken.recv().await {
                stills.update(|all| all.push(still));
            }
        });
    }
    let chosen = signal(None::<ShareChoice>);
    let size = move || chosen.with(|c| c.as_ref().map(|c| (c.pick.width, c.pick.height)));
    let start = move || {
        if let Some(c) = chosen.get_untracked() {
            state.live.share_pick(asked, c.pick);
            state.picking.set(None);
        }
    };
    let ShareChoices { screens, windows } = choices;
    view()
        .flex_1()
        .test_id("share-picker")
        .child(
            scroll().flex_1().child(
                view()
                    .px(px(theme::SPACE_10))
                    .pt(px(theme::SPACE_6))
                    .pb(px(theme::SPACE_8))
                    .child(grid(strings::SCREEN, screens, chosen, stills))
                    .child(grid(strings::WINDOW, windows, chosen, stills)),
            ),
        )
        .child(
            view()
                .px(px(theme::SPACE_6))
                .border_t(px(theme::SPACE_HAIRLINE))
                .border_color(move || colors().line)
                .child(form_row(
                    text(strings::QUALITY).font(theme::FONT_BODY),
                    dynamic(move || {
                        let size = size();
                        segmented(
                            Segments::Row,
                            strings::QUALITY,
                            share::qualities(size),
                            share::quality_label,
                            move || share::quality_shown(state.live.share_quality(), size),
                            move |q| {
                                core(|c| c.set_share_quality(q));
                            },
                        )
                    }),
                ))
                .child(when(
                    move || state.live.offers_share_sound(None),
                    move || {
                        form_row(
                            text(strings::SHARE_SOUND).font(theme::FONT_BODY),
                            switch(
                                strings::SHARE_SOUND,
                                move || state.live.share_sound(),
                                move |on| {
                                    core(|c| c.set_share_sound(on));
                                },
                            ),
                        )
                    },
                )),
        )
        .child(
            footer()
                .child(button(Button::Secondary, strings::CANCEL).on_press(close))
                .child(
                    button(Button::Primary, strings::SHARE)
                        .disabled(move || chosen.with(Option::is_none))
                        .opacity(move || theme::dimmed(chosen.with(Option::is_none)))
                        .on_press(start),
                ),
        )
}

/// One kind's tiles under its name, four to a row; nothing without any.
fn grid(
    title: Word,
    all: Vec<ShareChoice>,
    chosen: Signal<Option<ShareChoice>>,
    stills: Stills,
) -> Option<impl IntoElement> {
    if all.is_empty() {
        return None;
    }
    let rows: Vec<Vec<ShareChoice>> = all.chunks(ROW).map(<[_]>::to_vec).collect();
    Some(
        view()
            .gap(px(theme::SPACE_7))
            .pt(px(theme::SPACE_6))
            .child(
                text(title)
                    .role(AccessibilityRole::Header)
                    .font(theme::FONT_SECTION)
                    .text_color(move || colors().text_tertiary),
            )
            .children(rows.into_iter().map(move |row| {
                let gaps = ROW - row.len();
                view()
                    .flex_row()
                    .gap(px(theme::SPACE_6))
                    .children(row.into_iter().map(|c| tile(c, chosen, stills)))
                    .children((0..gaps).map(|_| view().flex_1()))
            })),
    )
}

/// A source's still, or its kind's icon until it is taken, over its
/// name; the one chosen ringed.
fn tile(
    choice: ShareChoice,
    chosen: Signal<Option<ShareChoice>>,
    stills: Stills,
) -> impl IntoElement {
    let source = choice.pick.source.clone();
    let window = matches!(source, ShareSource::Window(_));
    let on = {
        let source = source.clone();
        computed(move || chosen.with(|c| c.as_ref().is_some_and(|c| c.pick.source == source)))
    };
    let still = move || {
        stills.with(|all| {
            let (_, still) = all.iter().find(|(s, _)| *s == source)?;
            Some(still.clone())
        })
    };
    let has_still = computed({
        let still = still.clone();
        move || still().is_some()
    });
    let label = choice.label.clone();
    view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(theme::SPACE_3))
        .tile_feedback()
        .role(AccessibilityRole::Button)
        .label(label.clone())
        .focusable(true)
        .accessibility_state(move || AccessibilityState {
            selected: on.get(),
            ..AccessibilityState::default()
        })
        .test_id("source")
        .on_press(move || chosen.set(Some(choice.clone())))
        .child(
            view()
                .p(px(theme::SPACE_1))
                .rounded(px(theme::RADIUS_LARGE_CONTROL))
                .border(px(theme::BORDER_STRONG))
                .transition_colors()
                .duration(|| motion::duration(theme::DURATION_RELEASE))
                .border_color(move || {
                    if on.get() {
                        colors().action
                    } else {
                        colors().clear
                    }
                })
                .child(
                    view()
                        .h(px(theme::STILL_HEIGHT))
                        .items_center()
                        .justify_center()
                        .rounded(px(theme::RADIUS_CONTROL))
                        .overflow_hidden()
                        .bg(move || colors().surface_media)
                        .border(px(theme::SPACE_HAIRLINE))
                        .border_color(move || colors().line)
                        .child(
                            when(
                                move || has_still.get(),
                                move || {
                                    let s = still().expect("shown only with a still");
                                    image(ImageSrc::rgba(s.width, s.height, s.rgba))
                                        .object_fit(ResizeMode::Contain)
                                        .size_full()
                                        .test_id("still")
                                },
                            )
                            .otherwise(move || {
                                let name = if window { "pop-out" } else { "screen" };
                                icon(name, theme::ICON_EMPTY, move || colors().text_tertiary)
                            }),
                        ),
                ),
        )
        .child(
            text(label)
                .font(theme::FONT_CONTROL)
                .style_with(move |s| {
                    if on.get() {
                        s.font_weight(theme::weight(theme::WEIGHT_STRONG))
                    } else {
                        s
                    }
                })
                .text_color(move || {
                    if on.get() {
                        colors().text_primary
                    } else {
                        colors().text_body
                    }
                })
                .number_of_lines(1)
                .px(px(theme::SPACE_1))
                .accessibility_elements_hidden(true),
        )
}
