use nsh_core::element::ImageSrc;
use nsh_core::prelude::*;

use super::Welcome;
use crate::theme::{self, colors};

const HOWL: &str = include_str!("../../assets/Howl.svg");
const REPLY: &str = include_str!("../../assets/reply.svg");
const REST: &str = include_str!("../../assets/rest.svg");
const RAYS: &str = include_str!("../../assets/rays.svg");
const WORDMARK: &str = include_str!("../../assets/wordmark.svg");

impl Welcome {
    pub fn artwork(self) -> View {
        let width = signal(0.0_f32);
        let size = move |fraction: f32| move || px(width.get() * fraction);
        let beat = animated_value(1.0);
        let tilt = animated_value(0.0);
        // A pose changes once per step, even when several keystrokes follow.
        let pose = computed(move || {
            if self.muted() {
                (REST, 21.0)
            } else if self.problem.get().is_none() && self.error().is_none() {
                (REPLY, -8.0)
            } else if self.invited() || !self.name().trim().is_empty() {
                (HOWL, 6.0)
            } else {
                (HOWL, 0.0)
            }
        });
        effect(move || {
            let (_, angle) = pose.get();
            if reduce_motion() {
                tilt.set(angle);
                beat.set(1.0);
            } else {
                tilt.timing(angle, 300.0, Easing::EaseOut);
                beat.set(0.0);
                beat.timing(1.0, 880.0, Easing::EaseOut);
            }
        });

        let mark = view()
            .relative()
            .w(size(1.0))
            .h(size(0.367))
            .flex_none()
            .children([1.13, 1.48, 1.83, 2.18].map(move |diameter| {
                view()
                    .absolute()
                    .left(size(0.50 - diameter * 0.5))
                    .top(size(0.18 - diameter * 0.5))
                    .w(size(diameter))
                    .h(size(diameter))
                    .rounded_full()
                    .border(px(theme::SPACE_HAIRLINE))
                    .border_color(move || colors().welcome_cream.alpha(0.10))
                    .bg(move || colors().welcome_cream.alpha(0.026))
                    .bind_scale(&beat.interpolate(&[0.0, 1.0], &[0.94, 1.0]))
            }))
            .child(
                svg(move || ImageSrc::svg_markup(pose.get().0))
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(size(0.367))
                    .h(size(0.367))
                    .bind_translate_y(
                        &beat.interpolate(&[0.0, 0.35, 0.7, 1.0], &[0.0, -9.0, 1.5, 0.0]),
                    )
                    .bind_rotate(&tilt)
                    .bind_scale(&beat.interpolate(&[0.0, 0.35, 1.0], &[0.97, 1.04, 1.0]))
                    .test_id("hello"),
            )
            .child(when(
                move || !self.muted(),
                move || {
                    svg(ImageSrc::svg_markup(RAYS))
                        .absolute()
                        .left(size(0.251))
                        .top(size(-0.033))
                        .w(size(0.088))
                        .h(size(0.088))
                        .bind_scale(
                            &beat.interpolate(&[0.0, 0.42, 0.65, 1.0], &[0.0, 0.0, 1.15, 1.0]),
                        )
                },
            ))
            .child(
                svg(ImageSrc::svg_markup(WORDMARK))
                    .absolute()
                    .left(size(0.373))
                    .top(size(0.091))
                    .w(size(0.595))
                    .h(size(0.202)),
            );

        view()
            .flex_1()
            .overflow_hidden()
            .items_center()
            .justify_center()
            .bg_linear_to_br()
            .gradient_from(move || colors().welcome_glow)
            .gradient_via(move || colors().welcome_orange)
            .gradient_to(move || colors().welcome_ember)
            .accessibility_elements_hidden(true)
            .test_id("welcome-art")
            .child(
                view()
                    .flex_1()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .on_layout(move |b: &Bounds<Points>| {
                        width.set(
                            (b.size.width.0 * 0.73)
                                .min(b.size.height.0 * 1.5)
                                .min(theme::WELCOME_ART),
                        );
                    })
                    .child(mark),
            )
    }
}
