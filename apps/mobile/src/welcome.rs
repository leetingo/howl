//! Joining a server by its invite link or its address: the first-launch
//! screen, which asks a name too, and the sheet that adds another server.

use nsh_core::prelude::*;

use howl_ui::core::Card;
use howl_ui::language::Word;
use howl_ui::strings;
use howl_ui::task::owned;
use howl_ui::theme::{PHONE, SPACE_2, SPACE_7, SPACE_10, colors, field, weight};

use crate::look::{icon, label, styled};
use crate::parts::{self, Confirm, Surface, card, item, present_confirm, primary, text_key};
use crate::state::State;

pub fn page(state: State) -> impl IntoElement {
    let name = signal(String::new());
    let link = signal(String::new());
    take_opened(state, link);
    let error = signal(None::<Word>);
    effect(move || {
        name.with(|_| ());
        link.with(|_| ());
        error.set(None);
        untracked(|| state.address_edited());
    });
    let check = move || {
        name.with(|n| {
            link.with(|l| {
                state.check_join(
                    None,
                    Card {
                        name: Some(n),
                        addr: l,
                        key: "",
                    },
                )
            })
        })
    };
    let ready = move || check().is_ok();
    // Says what stops the form, once the user has written something wrong.
    let problem = move || {
        let has_name = name.with(|n| !n.trim().is_empty());
        let line = check().err().and_then(|p| p.link_form_line(has_name));
        line.or_else(|| error.get())
            .or_else(|| state.address_line())
    };
    let l = &PHONE;
    view()
        .flex_1()
        .bg(move || colors().surface_sidebar)
        .p_safe_area()
        .child(
            view()
                .mt(px(l.welcome_top))
                .items_center()
                .gap(px(SPACE_7))
                .child(
                    view()
                        .w(px(l.logo))
                        .h(px(l.logo))
                        .rounded(px(l.logo_radius))
                        .items_center()
                        .justify_center()
                        .bg(move || colors().text_primary)
                        .text_color(move || colors().surface_window)
                        .child(icon("wave", l.logo_icon)),
                )
                .child(
                    label(strings::APP_NAME, l.brand)
                        .font_weight(weight(PHONE.bold))
                        .role(AccessibilityRole::Header),
                ),
        )
        .child(
            view()
                .mt(px(l.form_top))
                .gap(px(l.form_gap))
                .child(card(
                    view()
                        .child(
                            item(true)
                                .child(label(strings::NAME, l.row_title).w(px(l.field_label)))
                                .child(
                                    field()
                                        .flex_1()
                                        .h(px(l.item))
                                        .text_size(px(l.row_title))
                                        .value(move || name.get())
                                        .role(AccessibilityRole::Textbox)
                                        .label(strings::NAME)
                                        .test_id("name")
                                        .on_change(move |t: &str| name.set(t.to_owned())),
                                ),
                        )
                        .child(address_row(link, false)),
                ))
                .child(problem_line(problem))
                .child(
                    primary(|| strings::JOIN)
                        .mx(px(l.page))
                        .test_id("join")
                        .opacity(move || if ready() { 1.0_f32 } else { l.disabled })
                        .disabled(move || !ready())
                        .on_press(move || {
                            let n = name.get_untracked();
                            let l = link.get_untracked();
                            if let Some(Err(why)) = state.join_card(
                                None,
                                Card {
                                    name: Some(&n),
                                    addr: &l,
                                    key: "",
                                },
                            ) {
                                error.set(Some(why.line()));
                            }
                        }),
                ),
        )
}

/// The sheet that adds a server, with 加入 in its header.
pub fn sheet(state: State) -> impl IntoElement {
    let l = &PHONE;
    let link = signal(String::new());
    take_opened(state, link);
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
        .child(address_field(link))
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
fn take_opened(state: State, link: Signal<String>) {
    effect(move || {
        if let Some(opened) = state.opened.get() {
            untracked(|| {
                state.opened.set(None);
                link.set(opened);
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

/// The one field that takes an invite link or a server's address, in a
/// group of its own.
fn address_field(link: Signal<String>) -> impl IntoElement {
    card(address_row(link, true))
}

/// The address with a paste key: a link is meant to be pasted, not typed.
fn address_row(link: Signal<String>, first: bool) -> View {
    let l = &PHONE;
    item(first)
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
