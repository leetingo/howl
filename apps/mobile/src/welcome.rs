//! Joining a server by its invite link or its address: the first-launch
//! screen, which asks a name too, and the sheet that adds another server.

use std::cell::Cell;

use nsh_core::prelude::*;
use nsh_core::{LayoutAnimation, LayoutCurve, LayoutTransition};

use howl_ui::core::Card;
use howl_ui::language::Word;
use howl_ui::onboarding::{JoinDraft, Layout, Welcome};
use howl_ui::strings;
use howl_ui::task::owned;
use howl_ui::theme::{self, PHONE, SPACE_2, SPACE_10, colors, field};

use crate::look::{bar_key, label, picture_key, styled};
use crate::parts::{self, Confirm, Surface, card, item, present_confirm, text_key, toggle};
use crate::state::State;

pub fn page(state: State) -> impl IntoElement {
    let fields = JoinDraft::default();
    let welcome = Welcome::new(state.live, fields, state.guide);
    take_opened(state, move |link| fields.set_address(link));
    let join = move || {
        if let Some(Err(problem)) = fields.with_card(|card| state.join_card(None, card)) {
            fields.problem.set(Some(problem.line()));
        }
    };
    let muted = toggle(
        strings::JOIN_MUTED,
        move || welcome.muted(),
        move |v| welcome.set_muted(v),
    );
    let bottom = move || safe_area().bottom.0.max(keyboard_height().0);
    let available = move || window().height.0 - bottom();
    let typing = || keyboard_height().0 > 0.0;
    let split = || {
        let size = window();
        size.width > size.height && size.width.0 >= PHONE.welcome_split
    };
    let compact = move || available() - safe_area().top.0 < PHONE.welcome_compact;
    let stacked = move || !split() && !compact();
    let last_height = Cell::new(untracked(keyboard_height));
    effect(move || {
        let height = keyboard_height();
        if last_height.replace(height) != height && !reduce_motion() && keyboard_duration() > 0.0 {
            let slide = LayoutTransition::new(LayoutCurve::Keyboard, keyboard_duration());
            // Fading out the landscape button can leave UIKit waiting for an animation to finish.
            animate_layout(if split() {
                LayoutAnimation {
                    update: Some(slide),
                    create: None,
                    delete: None,
                }
            } else {
                LayoutAnimation::all(slide)
            });
        }
    });
    let hide_keyboard = |key: View| {
        key.label(strings::HIDE_KEYBOARD)
            .test_id("hide-keyboard")
            .on_press(dismiss_keyboard)
    };
    let form = view()
        .w_full()
        .max_w(px(theme::ringed(theme::WELCOME_WIDTH, theme::SPACE_12)))
        .px(px(theme::SPACE_12))
        .gap(px(theme::SPACE_12))
        .child(when(
            move || !typing() && !compact(),
            move || welcome.heading(Layout::Phone),
        ))
        .child(welcome.form(Layout::Phone, muted, join))
        .child(when(
            move || typing() && !split(),
            move || {
                hide_keyboard(bar_key("chevron-down"))
                    .absolute()
                    .bottom_0()
                    .right(px(theme::SPACE_12))
            },
        ));
    let panel = view()
        .items_center()
        .justify_center()
        .flex_grow(move || if stacked() { 0.0_f32 } else { 1.0 })
        .bg(move || colors().surface_window)
        .rounded_t(px(theme::SPACE_16))
        .mt(move || {
            if stacked() {
                px(-theme::SPACE_12)
            } else {
                px(0.0)
            }
        })
        .pt(move || {
            px(if typing() || compact() {
                theme::SPACE_8
            } else {
                theme::SPACE_16
            })
        })
        .pb(px(theme::SPACE_8))
        .child(form);
    let content = view()
        .min_h(move || px(available()))
        .pt(move || if stacked() { px(0.0) } else { safe_area().top })
        .child(when(stacked, move || {
            welcome
                .artwork()
                .min_h(move || px(safe_area().top.0 + PHONE.welcome_art))
                .pt_safe_area()
                .pb(px(theme::SPACE_12))
        }))
        .child(panel);
    view()
        .flex_1()
        .flex_row()
        .bg(move || colors().surface_window)
        .relative()
        .test_id("welcome")
        .child(when(split, move || {
            // A landscape keyboard can leave only two fields visible in the scroll view.
            view()
                .relative()
                .flex_1()
                .child(welcome.artwork().pl_safe_area().pt_safe_area().pb(move || {
                    let key = if typing() {
                        PHONE.touch + theme::SPACE_6
                    } else {
                        0.0
                    };
                    px(bottom() + key)
                }))
                .child(when(typing, move || {
                    view()
                        .absolute()
                        .left_0()
                        .right_0()
                        .pl_safe_area()
                        .bottom(move || px(bottom() + theme::SPACE_6))
                        .items_center()
                        .child(hide_keyboard(picture_key(
                            "chevron-down",
                            PHONE.touch,
                            PHONE.icon_bar,
                        )))
                }))
        }))
        .child(
            view()
                .flex_1()
                .min_w(move || {
                    if split() {
                        px(theme::WELCOME_WIDTH)
                    } else {
                        px(0.0)
                    }
                })
                .pb(move || px(bottom()))
                .pr_safe_area()
                .child(
                    scroll()
                        .flex_1()
                        .keyboard_taps(KeyboardTaps::Handled)
                        .keyboard_dismiss_mode(KeyboardDismissMode::OnDrag)
                        .test_id("welcome-scroll")
                        .map(move |scroll| state.guide.follow(scroll))
                        .child(content),
                ),
        )
        .child(welcome.tour(Layout::Phone))
}

/// The sheet that adds a server, with 加入 in its header.
pub fn sheet(state: State) -> impl IntoElement {
    let l = &PHONE;
    let link = signal(String::new());
    take_opened(state, move |opened| link.set(opened));
    let error = signal(None::<Word>);
    effect(move || {
        link.with(|_| ());
        error.set(None);
        untracked(|| state.address_edited());
    });
    let check = move || {
        link.with(|l| {
            state.check_join(
                None,
                Card {
                    name: None,
                    addr: l,
                    key: "",
                },
            )
        })
    };
    let content = view()
        .flex_1()
        .gap(px(SPACE_10))
        .pt(px(SPACE_2))
        .child(card(address_row(link)))
        .child(problem_line(move || {
            let line = check().err().and_then(|p| p.link_form_line(true));
            line.or_else(|| error.get())
                .or_else(|| state.address_line())
        }));
    present_confirm(
        state,
        || strings::ADD_SERVER.get().to_owned(),
        l.sheet_join,
        parts::page("join", strings::ADD_SERVER, Surface::Form, content),
        Confirm {
            word: strings::JOIN,
            id: "join",
            ready: move || check().is_ok(),
            press: move || {
                let l = link.get_untracked();
                if let Some(Err(why)) = state.join_card(
                    None,
                    Card {
                        name: None,
                        addr: &l,
                        key: "",
                    },
                ) {
                    error.set(Some(why.line()));
                }
            },
        },
    )
}

/// A link opened outside the app goes in the field, as if pasted.
fn take_opened(state: State, put: impl Fn(String) + 'static) {
    effect(move || {
        if let Some(opened) = state.opened.get() {
            untracked(|| {
                state.opened.set(None);
                put(opened);
            });
        }
    });
}

fn problem_line(problem: impl Fn() -> Option<Word> + Copy + 'static) -> impl IntoElement {
    let l = &PHONE;
    when(
        move || problem().is_some(),
        move || {
            label(move || problem().unwrap_or_default().get(), l.body)
                .px(px(styled(l.group_heading_x, l.page)))
                .text_color(move || colors().text_secondary)
        },
    )
}

/// The address with a paste key: a link is meant to be pasted, not typed.
fn address_row(link: Signal<String>) -> View {
    let l = &PHONE;
    item(true)
        .child(label(strings::ADDRESS, l.row_title).w(px(l.field_label)))
        .child(
            field()
                .flex_1()
                .h(px(l.item))
                .text_size(px(l.row_title))
                .value(move || link.get())
                .auto_capitalize(AutoCapitalize::None)
                .auto_correct(false)
                .keyboard_type(KeyboardType::Url)
                .placeholder(strings::address_example)
                .role(AccessibilityRole::Textbox)
                .label(strings::ADDRESS)
                .test_id("invite")
                .on_change(move |t: &str| link.set(t.to_owned())),
        )
        .child(text_key(|| strings::PASTE).on_press(move || {
            owned(async move {
                link.set(clipboard_string().await.trim().to_owned());
            });
        }))
}
