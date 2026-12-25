use std::cell::Cell;

use nsh_core::element::{Composition, ElementRef, ImageSrc, Input};
use nsh_core::prelude::*;
use nsh_core::{
    AccessibilityValue, AlertDialogRequest, DialogButton, LayoutAnimation, LayoutCurve,
    LayoutTransition, LiveRegion, SubmitBehavior,
};

use super::{Target, Welcome};
use crate::core::FieldProblem;
use crate::invite::Named;
use crate::language::Word;
use crate::motion::{self, Feedback};
use crate::theme::{self, PHONE, colors, weight};
use crate::{icons, strings};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Desktop,
    Phone,
}

impl Layout {
    pub fn side_width(self, size: Size<Points>) -> Option<f32> {
        let w = size.width.0;
        (self == Self::Phone && w > size.height.0 && w >= PHONE.welcome_split)
            .then(|| (w * 0.5).min(w - theme::WELCOME_WIDTH))
    }

    fn field_height(self) -> f32 {
        match self {
            Self::Desktop => theme::WELCOME_FIELD,
            Self::Phone => PHONE.welcome_field,
        }
    }

    fn body(self) -> f32 {
        match self {
            Self::Desktop => theme::FONT_PANE_TITLE.size,
            Self::Phone => PHONE.row_title,
        }
    }
}

impl Welcome {
    pub fn heading(self, layout: Layout) -> View {
        let phone = layout == Layout::Phone;
        let title = theme::FONT_WELCOME;
        let group = view()
            .gap(px(theme::SPACE_3))
            .child(
                text(strings::WELCOME)
                    .text_size(px(if phone { PHONE.brand } else { title.size }))
                    .letter_spacing(px(title.tracking))
                    .font_weight(FontWeight(title.weight))
                    .text_color(move || colors().text_primary)
                    .role(AccessibilityRole::Header),
            )
            .child(
                text(move || {
                    if self.invited() {
                        strings::WELCOME_INVITE.get()
                    } else {
                        strings::WELCOME_VOICE.get()
                    }
                })
                .text_size(px(PHONE.body))
                .text_color(move || colors().text_secondary)
                .role(AccessibilityRole::Text),
            );
        if phone {
            group.items_center().text_center()
        } else {
            group
        }
    }

    pub fn form(
        self,
        layout: Layout,
        mute_switch: impl IntoElement,
        join: impl Fn() + Copy + 'static,
    ) -> View {
        let [name, address, key] = self.inputs;
        let submit = move || {
            if self.waiting() {
                return;
            }
            match self.problem.get_untracked() {
                Some(FieldProblem::NeedName | FieldProblem::BadName) => name.focus(),
                Some(FieldProblem::BadKey) => key.focus(),
                Some(_) => address.focus(),
                None => {
                    dismiss_keyboard();
                    join();
                }
            }
        };
        let phone = layout == Layout::Phone;
        let offer_mute =
            move || self.guide.welcome() && self.ready() && !self.mute_seen.get() && !self.muted();
        let input = move |at, target| {
            self.input(layout, at)
                .on_focus(move || self.editing.set(Some(target)))
                .on_blur(move || {
                    if self.editing.get_untracked() == Some(target) {
                        self.editing.set(None);
                    }
                    if target == Target::Name {
                        self.composing.set(false);
                    }
                })
                .submit_behavior(SubmitBehavior::Submit)
                .return_key_type(move || {
                    if self.ready() && !offer_mute() {
                        ReturnKeyType::Go
                    } else {
                        ReturnKeyType::Next
                    }
                })
                .on_submit(move |_: &str| {
                    if offer_mute() {
                        self.end_edit();
                        dismiss_keyboard();
                    } else {
                        submit();
                    }
                })
        };

        view()
            .test_id("welcome-form")
            .gap(px(theme::SPACE_6))
            .child(
                field(layout, "user", move || {
                    self.problem.get() == Some(FieldProblem::BadName)
                })
                .test_id("name-row")
                .map(self.guide.anchor(Target::Name))
                .child(
                    input(name, Target::Name)
                        .value(move || self.name())
                        .placeholder(strings::DISPLAY_NAME)
                        .label(strings::NAME)
                        .test_id("name")
                        .on_composition_change(move |event: &Composition| {
                            self.composing.set(event.composing)
                        })
                        .on_change(move |s: &str| self.fields.name.set(Some(s.to_owned()))),
                ),
            )
            .child(
                field(layout, "server", move || {
                    matches!(
                        self.problem.get(),
                        Some(FieldProblem::BadAddress | FieldProblem::BadLink)
                    )
                })
                .test_id("address-row")
                .map(self.guide.anchor(Target::Invite))
                .child(self.address_field(layout, input(address, Target::Invite), address))
                .child(
                    text_button(strings::PASTE, layout)
                        .bg(move || colors().surface_window)
                        .disabled(move || self.waiting())
                        .test_id("paste")
                        .on_press(move || {
                            self.end_edit();
                            self.paste();
                        }),
                ),
            )
            .child(when(
                move || self.entering_address(),
                move || {
                    field(layout, "shield", move || {
                        self.problem.get() == Some(FieldProblem::BadKey)
                    })
                    .test_id("key-row")
                    .map(self.guide.anchor(Target::Key))
                    .child(
                        input(key, Target::Key)
                            .value(move || self.fields.key.get())
                            .auto_capitalize(AutoCapitalize::None)
                            .placeholder(strings::SERVER_KEY)
                            .label(strings::SERVER_KEY)
                            .test_id("key")
                            .on_change(move |s: &str| self.fields.key.set(s.to_owned())),
                    )
                },
            ))
            .child(self.feedback())
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .px(px(theme::SPACE_3))
                    .test_id("mute-row")
                    .map(self.guide.anchor(Target::Mute))
                    .min_h(px(if phone {
                        PHONE.touch
                    } else {
                        theme::CONTROL_SIZE
                    }))
                    .gap(px(theme::SPACE_5))
                    .child(
                        view()
                            .flex_row()
                            .flex_1()
                            .items_center()
                            .gap(px(theme::SPACE_5))
                            .accessibility_elements_hidden(true)
                            .focusable(false)
                            .row_feedback()
                            .test_id("mute-label")
                            .on_press(move || self.set_muted(!self.muted()))
                            .child(motion::symbol(
                                move || if self.muted() { "mic-off" } else { "mic" },
                                glyph,
                            ))
                            .child(
                                text(strings::JOIN_MUTED)
                                    .text_size(px(layout.body()))
                                    .text_color(move || colors().text_body),
                            ),
                    )
                    .child(mute_switch),
            )
            .child(
                self.join_button(layout)
                    .map(self.guide.anchor(Target::Join))
                    .mt(px(theme::SPACE_2))
                    .on_press(submit),
            )
            .child(
                text_button(strings::INVITE_HELP, layout)
                    .self_center()
                    .test_id("invite-help")
                    .on_press(help),
            )
    }

    pub(super) fn end_edit(self) {
        let index = match self.editing.get_untracked() {
            Some(Target::Name) => 0,
            Some(Target::Invite) => 1,
            Some(Target::Key) => 2,
            _ => return,
        };
        self.inputs[index].blur();
        self.editing.set(None);
    }

    fn input(self, layout: Layout, at: ElementRef) -> Input {
        theme::field()
            .flex_1()
            .min_w(px(0.0))
            .h(px(layout.field_height() - theme::SPACE_2))
            .text_size(px(layout.body()))
            .text_color(move || colors().text_primary)
            .role(AccessibilityRole::Textbox)
            .readonly(move || self.waiting())
            .element_ref(&at)
    }

    fn address_field(self, layout: Layout, input: Input, at: ElementRef) -> View {
        let phone = layout == Layout::Phone;
        let label = if phone {
            strings::ADDRESS
        } else {
            strings::SERVER_ADDRESS
        };
        let preview = move || self.editing.get() != Some(Target::Invite) && self.invited();
        // Replacing the editor's value after focus clears the native selection.
        let editor = input
            .value(move || self.fields.addr.get())
            .auto_capitalize(AutoCapitalize::None)
            .keyboard_type(KeyboardType::Url)
            .placeholder(strings::WELCOME_ADDRESS)
            .label(label)
            .test_id(if phone { "invite" } else { "address" })
            .select_text_on_focus(move || self.invited())
            .on_change(move |s: &str| self.fields.set_address(s.to_owned()));
        view()
            .relative()
            .flex_1()
            .min_w(px(0.0))
            .h(px(layout.field_height() - theme::SPACE_2))
            // Expose only the destination to screen readers until the user edits the link.
            .child(
                view()
                    .flex_1()
                    .accessibility_elements_hidden(preview)
                    .child(editor),
            )
            .child(when(preview, move || {
                view()
                    .absolute()
                    .inset_0()
                    .justify_center()
                    .bg(move || colors().surface_input)
                    .role(AccessibilityRole::Button)
                    .label(label)
                    .accessibility_value(move || {
                        Some(AccessibilityValue {
                            text: Some(self.destination().into()),
                            ..AccessibilityValue::default()
                        })
                    })
                    .test_id("invite-preview")
                    .tile_feedback()
                    .disabled(move || self.waiting())
                    .on_press(move || at.focus())
                    .child(
                        text(move || self.destination())
                            .truncate()
                            .text_size(px(layout.body()))
                            .text_color(move || colors().text_primary)
                            .accessibility_elements_hidden(true),
                    )
            }))
    }

    fn destination(self) -> String {
        self.target.with(|target| {
            let Some(Named::Invite(invite)) = target else {
                return String::new();
            };
            invite
                .addr
                .strip_suffix(&format!(":{}", howl_client::DEFAULT_PORT))
                .unwrap_or(&invite.addr)
                .to_owned()
        })
    }

    fn feedback(self) -> impl IntoElement {
        let line = computed(move || {
            if let Some(problem) = self.error() {
                return Some(problem.get().to_owned());
            }
            self.target.with(|t| match t {
                Some(Named::Invite(i)) => i.channel.as_deref().map(strings::invite_channel),
                _ => None,
            })
        });
        let visible = move || line.with(Option::is_some);
        let shown = Cell::new(untracked(visible));
        effect(move || {
            let show = visible();
            if shown.replace(show) != show && !reduce_motion() {
                animate_layout(LayoutAnimation::all(LayoutTransition::new(
                    LayoutCurve::EaseOut,
                    theme::DURATION_PANEL,
                )));
            }
        });
        when(visible, move || {
            text(move || line.get().unwrap_or_default())
                .text_size(px(PHONE.footnote))
                .text_color(move || {
                    if self.error().is_some() {
                        colors().danger
                    } else {
                        colors().text_secondary
                    }
                })
                .px(px(theme::SPACE_4))
                .truncate()
                .role(AccessibilityRole::Text)
                .accessibility_live_region(|| LiveRegion::Polite)
                .test_id("reason")
        })
    }

    fn join_button(self, layout: Layout) -> View {
        let word = move || {
            if self.waiting() {
                strings::CONNECTING.get()
            } else {
                strings::JOIN.get()
            }
        };
        view()
            .h(px(layout.field_height()))
            .flex_row()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(move || {
                if self.ready() || self.waiting() {
                    colors().button_primary_bg
                } else {
                    colors().welcome_idle
                }
            })
            .tile_feedback()
            .role(AccessibilityRole::Button)
            .label(word)
            .disabled(move || !self.ready())
            .test_id("join")
            .child(
                text(word)
                    .text_size(px(layout.body()))
                    .font_weight(weight(PHONE.semibold))
                    .text_color(move || {
                        if self.ready() || self.waiting() {
                            colors().button_primary_text
                        } else {
                            colors().welcome_focus
                        }
                    })
                    .accessibility_elements_hidden(true),
            )
    }
}

fn field(layout: Layout, symbol: &'static str, invalid: impl Fn() -> bool + 'static) -> View {
    view()
        .flex_row()
        .items_center()
        .gap(px(theme::SPACE_5))
        .h(px(layout.field_height()))
        .pl(px(theme::SPACE_7))
        .pr(px(theme::SPACE_4))
        .bg(move || colors().surface_input)
        .rounded(px(theme::RADIUS_MEMBER_CARD))
        .border(px(theme::SPACE_HAIRLINE))
        .border_color(move || {
            if invalid() {
                colors().danger
            } else {
                colors().clear
            }
        })
        .focus_within(|s| s.border_color(|| colors().welcome_focus))
        .transition_colors()
        .duration(|| motion::duration(theme::DURATION_FAST))
        .child(glyph(symbol))
}

fn glyph(symbol: &'static str) -> impl IntoElement {
    svg(ImageSrc::svg_markup(icons::svg(symbol).unwrap()))
        .w(px(theme::ICON_LG))
        .h(px(theme::ICON_LG))
        .text_color(move || colors().text_secondary)
        .flex_none()
        .accessibility_elements_hidden(true)
}

fn text_button(word: Word, layout: Layout) -> View {
    let height = if layout == Layout::Phone {
        theme::ROW_FORM
    } else {
        theme::CONTROL_SIZE
    };
    let extra = px((PHONE.touch - height) * 0.5);
    view()
        .min_w(px(PHONE.touch))
        .h(px(height))
        .rounded_full()
        .px(px(theme::SPACE_6))
        .hit_slop(EdgeInsets {
            top: extra,
            bottom: extra,
            ..Default::default()
        })
        .items_center()
        .justify_center()
        .hover(|s| s.bg(|| colors().fill_key))
        .key_feedback()
        .role(AccessibilityRole::Button)
        .label(word)
        .child(
            text(word)
                .text_size(px(if layout == Layout::Phone {
                    PHONE.emphasis
                } else {
                    theme::FONT_BODY.size
                }))
                .font_weight(weight(PHONE.semibold))
                .text_color(move || colors().welcome_focus)
                .accessibility_elements_hidden(true),
        )
}

fn help() {
    drop(nsh_core::element::dialog(AlertDialogRequest {
        id: 0,
        title: Some(strings::INVITE_HELP.get().to_owned()),
        message: Some(strings::ASK_FOR_INVITE.get().to_owned()),
        buttons: vec![DialogButton {
            text: strings::CLOSE.get().to_owned(),
            style: Default::default(),
        }],
        cancelable: true,
        sheet: false,
        input: None,
    }));
}
