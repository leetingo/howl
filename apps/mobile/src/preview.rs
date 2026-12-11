//! This user's own share, filling a page pushed over its room page: the
//! preview as its watchers get it, 统计信息 over it while on, and a line
//! that says so. 更多 at the header's end offers 统计信息. Back returns to
//! the room page, where the tile shows the preview again.

use howl_ui::feeds::Feed;
use howl_ui::images::Face;
use howl_ui::media::Shows;
use howl_ui::strings;
use howl_ui::theme::{PHONE, colors};
use nsh_core::prelude::*;

use crate::look::label;
use crate::state::{Page, State, seen};

pub fn page(state: State) -> impl IntoElement {
    let l = &PHONE;
    let me = move || state.live.room().map(|r| r.me);
    nsh_base::nav_page()
        .key("preview")
        .test_id("page-preview")
        .title(strings::PREVIEW)
        .header_style_with(crate::look::header)
        .header_shadow_visible(false)
        .header_right(crate::watch::more(state, false))
        .on_dismiss(move || state.back_from(Page::Preview))
        .child(
            view()
                .flex_1()
                .bg(move || colors().surface_stage)
                .child(
                    view()
                        .flex_1()
                        .relative()
                        .child(
                            view()
                                .absolute()
                                .inset_0()
                                .accessible(true)
                                .role(AccessibilityRole::Image)
                                .label(strings::PREVIEW)
                                .test_id("preview-view")
                                .child(view_of(
                                    state,
                                    move || me().map(|u| state.face(u)).unwrap_or_default(),
                                    || colors().surface_stage,
                                )),
                        )
                        .child(when(
                            move || state.stats.get(),
                            move || crate::stats::plate(state, move || state.live.send_overlay()),
                        )),
                )
                .child(
                    label(strings::PREVIEW_NOTE, l.footnote)
                        .self_center()
                        .py(px(l.preview_note_y))
                        .mb(move || px(safe_area().bottom.0))
                        .text_color(move || colors().text_secondary),
                ),
        )
}

/// This user's own share over `face`, as its watchers get it. The preview
/// runs while one of these shows and is seen.
pub fn view_of(
    state: State,
    face: impl Fn() -> Face + Copy + 'static,
    bg: fn() -> Rgba,
) -> impl IntoElement {
    state.live.shows(Feed::Preview, seen);
    crate::watch::screen(Shows::Preview, face, bg, None)
}
