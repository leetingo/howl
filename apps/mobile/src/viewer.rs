//! A chat picture opened whole: over everything, the float too, on a
//! backdrop that keeps the picture's own colors in every theme. The
//! close button, back or a swipe down closes it. It comes up from the
//! bottom, so a swipe takes it back down, the backdrop fading as it goes.

use howl_ui::images::{self, Shown};
use howl_ui::motion::Feedback;
use howl_ui::strings;
use howl_ui::task::owned;
use howl_ui::theme::{PHONE, colors};
use nsh_core::prelude::*;
use nsh_core::{ModalAnimation, ModalPresentation};

use crate::gesture;
use crate::look::{icon, label, picture, square};
use crate::state::State;

pub fn page(state: State) -> impl IntoElement {
    let l = &PHONE;
    let close = move || state.live.viewing.set(None);
    // The swipe moves the picture natively: sideways freely, down 1:1, and
    // up with resistance. The backdrop and the close button fade with how
    // far down it is.
    let (dx, dy) = (animated_value(0.0), animated_value(0.0));
    let down = dy.interpolate_with(
        &[-1.0, 0.0, 1.0],
        AnimationOutput::Numbers(vec![-l.drag_elastic, 0.0, 1.0]),
        Interpolation::extrapolate(Extrapolate::Extend),
    );
    let height = untracked(window).height.0.max(1.0);
    let fade = dy.interpolate(&[0.0, height * l.viewer_dismiss, height], &[1.0, 0.72, 0.0]);
    let scale = dy.interpolate(&[0.0, height], &[1.0, 0.77]);
    // A swipe that takes it away also does its going: the dialog then goes
    // at once, from where the picture already is.
    let swiped = signal(false);
    let let_go = move |e: &PanEvent| {
        let height = window().height.0;
        let at = e.value_y.unwrap_or(0.0);
        if !e.cancelled && gesture::commits(at, e.velocity_y, height * l.viewer_dismiss) {
            swiped.set(true);
            let gone = gesture::away(&dy, height, e.velocity_y);
            // A grab on its way catches it, and its release decides again.
            owned(async move {
                if gone.await {
                    close();
                }
            });
        } else {
            swiped.set(false);
            gesture::release(&dy, 0.0, e.velocity_y);
            gesture::release(&dx, 0.0, e.velocity_x);
        }
    };
    let shown = move || state.live.viewed().map(|i| images::opened(&i));
    let file = move || match shown() {
        Some(Shown::Picture(path)) => Some(path),
        _ => None,
    };
    nsh_base::dialog()
        .label(strings::IMAGE)
        .on_cancel(close)
        .presentation(ModalPresentation::FullScreen)
        .animation(move || {
            if swiped.get() || reduce_motion() {
                ModalAnimation::None
            } else {
                ModalAnimation::Slide
            }
        })
        .child(
            view()
                .flex_1()
                .relative()
                .items_center()
                .justify_center()
                .pan_activation(PanActivation::default().direction(PanDirection::Down))
                .pan_values(Some(&dx), Some(&dy))
                .on_pan_end(let_go)
                .child(
                    view()
                        .absolute()
                        .inset_0()
                        .bg(move || colors().viewer)
                        .bind_opacity(&fade),
                )
                .child(when(
                    move || file().is_some(),
                    move || {
                        picture(file)
                            .object_fit(ResizeMode::Contain)
                            .bind_translate_x(&dx)
                            .bind_translate_y(&down)
                            .when(!untracked(reduce_motion), |v| v.bind_scale(&scale))
                            .role(AccessibilityRole::Image)
                            .label(strings::IMAGE)
                            .test_id("opened")
                    },
                ))
                .child(when(
                    move || shown() == Some(Shown::Expired),
                    move || {
                        label(strings::IMAGE_EXPIRED, l.row_title)
                            .text_color(colors().text_on_accent)
                    },
                ))
                .child(
                    square(l.hit)
                        .absolute()
                        .top(move || px(safe_area().top.0))
                        .left(px(l.bar_inset))
                        .rounded_full()
                        .bg(|| colors().fill_on_picture)
                        .key_feedback()
                        .text_color(move || colors().text_on_accent)
                        .role(AccessibilityRole::Button)
                        .label(strings::CLOSE)
                        .test_id("close-picture")
                        .bind_opacity(&fade)
                        .on_press(close)
                        .child(icon("x", l.icon)),
                ),
        )
}
