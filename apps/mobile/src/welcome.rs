//! Joining a server by its invite link or its address: the first-launch
//! screen, which asks a name too, and the sheet that adds another server.

use std::cell::Cell;

use nsh_core::prelude::*;
use nsh_core::{LayoutAnimation, LayoutCurve, LayoutTransition};

use howl_ui::core::Card;
use howl_ui::language::Word;
use howl_ui::onboarding::{Guide, JoinDraft, Layout, Welcome};
use howl_ui::picker::Field;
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
    let side_width = || Layout::Phone.side_width(window());
    let split = move || side_width().is_some();
    let compact = move || available() - safe_area().top.0 < PHONE.welcome_compact;
    let stacked = move || !split() && !compact();
    // A page too short for the artwork keeps the guide's room above its
    // scroll, where no scroll moves it.
    let guide_row = move || !split() && !stacked() && welcome.guiding();
    let last_height = Cell::new(untracked(keyboard_height));
    effect(move || {
        let height = keyboard_height();
        if last_height.replace(height) != height && !reduce_motion() && keyboard_duration() > 0.0 {
            // Fading out controls during a keyboard transition can leave UIKit waiting for completion.
            animate_layout(LayoutAnimation {
                update: Some(LayoutTransition::new(
                    LayoutCurve::Keyboard,
                    keyboard_duration(),
                )),
                create: None,
                delete: None,
            });
        }
    });
    let form = view()
        .w_full()
        .max_w(px(theme::ringed(theme::WELCOME_WIDTH, theme::SPACE_12)))
        .px(px(theme::SPACE_12))
        .gap(px(theme::SPACE_12))
        .child(when(
            move || !typing() && !compact(),
            move || welcome.heading(Layout::Phone),
        ))
        .child(welcome.form(Layout::Phone, muted, join));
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
            px(if typing() && !split() {
                // Leave room for both the focused field and the guide above a tall keyboard.
                let spare = available() - safe_area().top.0 - PHONE.welcome_field - PHONE.touch;
                theme::half(spare).clamp(0.0, theme::SPACE_8)
            } else if typing() || compact() {
                theme::SPACE_8
            } else {
                theme::SPACE_16
            })
        })
        .pb(px(theme::SPACE_8))
        .child(form);
    let content = view()
        .min_h(move || {
            px(available()
                - if guide_row() {
                    safe_area().top.0 + Guide::ROOM
                } else {
                    0.0
                })
        })
        .pt(move || {
            if stacked() || guide_row() {
                px(0.0)
            } else {
                safe_area().top
            }
        })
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
            view()
                .w(move || px(side_width().unwrap_or_default()))
                .child(welcome.artwork().pl_safe_area().pt_safe_area().pb(move || {
                    let key = if typing() {
                        PHONE.touch + theme::SPACE_6
                    } else {
                        0.0
                    };
                    px(bottom() + key)
                }))
        }))
        .child(
            view()
                .flex_1()
                .pb(move || px(bottom()))
                .pr_safe_area()
                .mr(move || {
                    let size = window();
                    px(if typing() && !split() && size.width > size.height {
                        PHONE.touch
                    } else {
                        0.0
                    })
                })
                .child(when(guide_row, move || {
                    state.guide.room().mt(move || safe_area().top)
                }))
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
        // The form can scroll below the keyboard. Its dismiss button must stay in view.
        .child(dynamic(move || {
            typing().then(|| {
                let safe = safe_area();
                let key = if let Some(width) = side_width() {
                    picture_key("chevron-down", PHONE.touch, PHONE.icon_bar)
                        .left(px(theme::half(width + safe.left.0 - PHONE.touch)))
                } else {
                    bar_key("chevron-down")
                        .bg(move || colors().surface_window)
                        .right(px(safe.right.0 + theme::SPACE_12))
                };
                key.absolute()
                    .bottom(px(bottom() + theme::SPACE_6))
                    .label(strings::HIDE_KEYBOARD)
                    .test_id("hide-keyboard")
                    .on_press(dismiss_keyboard)
            })
        }))
}

/// The sheet that adds a server, with 加入 in its header. While an address
/// alone is dialed it says 正在连接 and takes no second press.
pub fn sheet(state: State, host: parts::SheetHost) -> impl IntoElement {
    let l = &PHONE;
    let link = signal(String::new());
    take_opened(state, move |opened| link.set(opened));
    let error = signal(None::<Word>);
    effect(move || {
        link.with(|_| ());
        error.set(None);
        untracked(|| state.address_edited());
    });
    let dials = move || (state.live.address.get()).is_some_and(|a| a.waits_on(None));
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
        .child(card(address_row(link, dials)))
        .child(problem_line(move || {
            let line = check().err().and_then(|p| p.link_form_line(true));
            line.or_else(|| error.get())
                .or_else(|| state.address_line())
                .or_else(|| dials().then_some(strings::CONNECTING))
        }));
    present_confirm(
        host,
        || strings::ADD_SERVER.get().to_owned(),
        l.sheet_join,
        parts::page("join", strings::ADD_SERVER, Surface::Form, content),
        Confirm {
            word: strings::JOIN,
            id: "join",
            ready: move || check().is_ok() && !dials(),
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
/// Both stay as they are while the address `dials`.
fn address_row(link: Signal<String>, dials: impl Fn() -> bool + Copy + 'static) -> View {
    let l = &PHONE;
    let input = Field::new();
    input.follow(move || link.get());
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
                .readonly(dials)
                .role(AccessibilityRole::Textbox)
                .label(strings::ADDRESS)
                .test_id("invite")
                .element_ref(&input.at)
                .on_change(move |t: &str| {
                    input.typed(t);
                    link.set(t.to_owned());
                }),
        )
        .child(
            text_key(|| strings::PASTE)
                .disabled(dials)
                .on_press(move || {
                    owned(async move {
                        let pasted = clipboard_text().await;
                        // Also when the user refuses the system's paste prompt.
                        if !pasted.trim().is_empty() {
                            link.set(pasted.trim().to_owned());
                        }
                    });
                }),
        )
}
