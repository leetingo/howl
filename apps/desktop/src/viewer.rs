//! A chat picture opened whole, over the window: fitted inside the
//! window's margins on the viewer's backdrop. Esc, the close button or a
//! press on the backdrop closes it.

use howl_ui::images::Shown;
use howl_ui::motion::{Feedback, Presence};
use howl_ui::strings;
use howl_ui::theme::{self, colors};
use nsh_core::element::desktop::title_bar;
use nsh_core::prelude::*;

use crate::parts::{Typeset, icon};
use crate::state::State;

/// The viewer, while a picture is open.
pub fn viewer(state: State, picture: Presence<Shown>) -> View {
    let close = move || state.live.viewing.set(None);
    // The message field under the viewer may keep the focus, and it would
    // take Esc itself.
    let keys = KeyOptions {
        when: nsh_core::keymap::When::Always,
        ..KeyOptions::default()
    };
    on_key_with("escape", keys, move |_| close());
    let p = picture.progress;
    picture
        .layer(
            view()
                .absolute()
                .top(px(0.0))
                .bottom(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .p(px(theme::TOOLBAR_HEIGHT))
                .items_center()
                .justify_center()
                .bg(move || colors().viewer)
                .accessible(true)
                .role(AccessibilityRole::Image)
                .label(strings::IMAGE)
                .test_id("viewer")
                .on_press(close),
        )
        .child(dynamic(move || match picture.get()? {
            Shown::Picture(path) => {
                // The viewer can survive a quick dismissal and a second press.
                let (dx, dy, start) = transform(state.picture_source.get(), untracked(window));
                Some(
                    image(path.to_string_lossy().into_owned())
                        .object_fit(ResizeMode::Contain)
                        .size_full()
                        .test_id("opened")
                        .bind_translate_x(&p.interpolate(&[0.0, 1.0], &[dx, 0.0]))
                        .bind_translate_y(&p.interpolate(&[0.0, 1.0], &[dy, 0.0]))
                        .bind_scale(&p.interpolate(&[0.0, 1.0], &[start, 1.0]))
                        .into_element(),
                )
            }
            Shown::Waiting => None,
            Shown::Expired => Some(
                text(strings::IMAGE_EXPIRED)
                    .font(theme::FONT_BODY)
                    .text_color(move || colors().text_on_accent)
                    .into_element(),
            ),
        }))
        .child(
            view()
                .absolute()
                .top(px(theme::half(theme::TOOLBAR_HEIGHT - theme::HIT_MIN)))
                // Clear of the caption buttons Windows draws over the
                // window's top right.
                .right(move || px(theme::SPACE_7 + title_bar().right.0))
                .w(px(theme::HIT_MIN))
                .h(px(theme::HIT_MIN))
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(|| colors().fill_on_picture)
                .key_feedback()
                .role(AccessibilityRole::Button)
                .label(strings::CLOSE)
                .test_id("close-viewer")
                .on_press(close)
                .child(icon("x", theme::ICON_MD, move || colors().text_on_accent)),
        )
}

fn transform(source: Option<Bounds<Points>>, window: Size<Points>) -> (f32, f32, f32) {
    let Some(source) = source else {
        return (0.0, 0.0, 0.92);
    };
    let offset = source.center() - window.center();
    let width = (window.width.0 - theme::TOOLBAR_HEIGHT * 2.0).max(1.0);
    let height = (window.height.0 - theme::TOOLBAR_HEIGHT * 2.0).max(1.0);
    let scale = (source.size.width.0 / width)
        .max(source.size.height.0 / height)
        .min(1.0);
    (offset.x.0, offset.y.0, scale)
}
