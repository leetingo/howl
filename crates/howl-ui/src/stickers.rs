//! Stickers: a server's set, which its admins fill and every member sends,
//! and 我的表情, which this device keeps for every server. Here are the
//! rules both apps show them by: the box of one, its picture, still or
//! playing, the picker's tabs, and what the user adds to a set.

use std::path::Path;

use howl_client::{ImgState, NotAdded, ServerKey, ShownSticker, Sticker, webp_still};
use nsh_core::element::{ImageSrc, ListViewport};
use nsh_core::picker::{FilePickRequest, PickRequest};
use nsh_core::platform::clipboard::data_uri;
use nsh_core::prelude::*;
use nsh_core::{ResizeMode, prelude::Position};

use crate::core::Set;
use crate::files::READ_MAX;
use crate::language::Word;
use crate::{images, strings, theme};

/// One pick adds at most this many to a set. Their bytes are all in memory
/// at once, as the system's picker gives them.
pub(crate) const AT_ONCE: usize = 30;

/// The picker's tabs, in order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Server,
    Mine,
}

impl Tab {
    pub const ALL: [Tab; 2] = [Tab::Server, Tab::Mine];

    pub fn label(self) -> Word {
        match self {
            Tab::Server => strings::SERVER_STICKERS,
            Tab::Mine => strings::MY_STICKERS,
        }
    }

    /// The set the tab shows in the chat of `server`.
    pub fn set(self, server: ServerKey) -> Set {
        match self {
            Tab::Server => Some(server),
            Tab::Mine => None,
        }
    }
}

/// One place of a set's grid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cell {
    /// The key that adds to the set.
    Add,
    One(ShownSticker),
}

impl Cell {
    pub fn sticker(&self) -> Option<&ShownSticker> {
        match self {
            Cell::Add => None,
            Cell::One(shown) => Some(shown),
        }
    }
}

/// The places of the grid of `set`, which starts with the key that adds
/// to it for a user who `adds`.
pub fn cells(adds: bool, set: Vec<ShownSticker>) -> Vec<Cell> {
    let add = adds.then_some(Cell::Add);
    add.into_iter()
        .chain(set.into_iter().map(Cell::One))
        .collect()
}

/// `cells` in `columns`, each `height` high with `gap` around, drawn by
/// `draw`. Only those near what shows exist, and one made is used again for
/// another place, so `draw` gets a reader.
pub fn grid<V: IntoElement>(
    cells: Memo<Vec<Cell>>,
    columns: u32,
    (height, gap): (f32, f32),
    viewport: ListViewport,
    draw: impl Fn(Memo<Option<Cell>>) -> V + 'static,
) -> List {
    list(
        move || cells.with(Vec::len),
        move |at: Position| {
            let cell = computed(move || cells.with(|c| c.get(at.index()).cloned()));
            view()
                .h(px(height + gap))
                .p(px(theme::half(gap)))
                .child(draw(cell))
        },
    )
    .keys(move || {
        cells
            .with(|c| (c.iter().map(|c| c.sticker().map(|s| s.sticker.hash.0))).collect::<Vec<_>>())
    })
    .columns(columns)
    .estimated_item_size(px(height + gap))
    .viewport(viewport)
}

/// What the system's picker of files asks for, to add to a set.
pub fn files() -> FilePickRequest {
    FilePickRequest::new(true, AT_ONCE as u32).max_size(READ_MAX)
}

/// What the system's photo picker asks for, to add to a set.
pub fn photos() -> PickRequest {
    PickRequest::new(true, AT_ONCE as u32)
}

/// The line that says why a sticker did not join a set.
pub fn not_added_line(why: NotAdded) -> Word {
    match why {
        NotAdded::Image(why) => images::bad_image_line(why),
        NotAdded::Full => strings::DENIED_TOO_MANY_STICKERS,
        NotAdded::NotAdmin => strings::DENIED_NOT_ADMIN,
        NotAdded::Unavailable => strings::NOT_DONE,
        NotAdded::NoFile => strings::STICKER_NOT_HERE,
    }
}

/// The size of a sticker in points: its shape within `most` a side, never
/// above its own pixels.
pub fn fit(sticker: Sticker, most: f32) -> (f32, f32) {
    let sides = [sticker.width, sticker.height].map(|n| f32::from(n.max(1)));
    let scale = (most / sides[0].max(sides[1])).min(1.0);
    let [w, h] = sides.map(|n| (n * scale).round().max(1.0));
    (w, h)
}

/// `fit` in the chat, within `STICKER` a side. One the server let go of has
/// room for the line that says so.
pub fn message_box(shown: &ShownSticker) -> (f32, f32) {
    let least = match shown.state {
        ImgState::Gone => theme::PICTURE_MIN,
        ImgState::Ready(_) | ImgState::Loading => 0.0,
    };
    let (w, h) = fit(shown.sticker, theme::STICKER);
    (w.max(least), h.max(least))
}

/// A sticker's file as an image shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Art {
    file: String,
    /// The first picture of a moving one.
    still: Option<String>,
}

impl Art {
    fn of(file: &Path) -> Art {
        let bytes = std::fs::read(file).unwrap_or_default();
        Art {
            file: file.to_string_lossy().into_owned(),
            still: webp_still(&bytes).map(|webp| data_uri("image/webp", &webp)),
        }
    }

    fn src(&self, plays: bool) -> ImageSrc {
        match &self.still {
            Some(still) if !plays => still.clone(),
            _ => self.file.clone(),
        }
        .into()
    }
}

/// A sticker's picture, whole within the view it fills; nothing before its
/// file is here. A moving one plays while `plays`, and stands still
/// otherwise and while the system asks for less motion.
pub fn art(
    shown: impl Fn() -> Option<ShownSticker> + 'static,
    plays: impl Fn() -> bool + 'static,
) -> impl IntoElement {
    // By the file's path, so that nothing else about it reads it again.
    let file = computed(move || match shown()?.state {
        ImgState::Ready(path) => Some(path),
        ImgState::Loading | ImgState::Gone => None,
    });
    let art = computed(move || file.with(|f| f.as_deref().map(Art::of)));
    let plays = computed(move || plays() && !reduce_motion());
    let src = move |plays: bool| art.with(|a| a.as_ref().map(|a| a.src(plays)));
    when(
        move || art.with(Option::is_some),
        move || {
            image(move || src(plays.get()).unwrap_or_else(|| "".into()))
                // It stands in while the moving file decodes.
                .placeholder(move || src(false).unwrap_or_else(|| "".into()))
                .object_fit(ResizeMode::Contain)
                .size_full()
                .accessibility_elements_hidden(true)
        },
    )
}

#[cfg(test)]
mod tests {
    use howl_client::ImageError;

    use super::*;
    use crate::fixture;

    fn shown(width: u16, height: u16, state: ImgState) -> ShownSticker {
        ShownSticker {
            state,
            ..fixture::sticker(width, height)
        }
    }

    #[test]
    fn a_sticker_keeps_its_shape_within_120_points_and_never_grows() {
        let size = |w, h| message_box(&shown(w, h, ImgState::Loading));
        assert_eq!(size(320, 320), (120.0, 120.0));
        assert_eq!(size(320, 200), (120.0, 75.0));
        assert_eq!(size(48, 40), (48.0, 40.0), "a small one");
        assert_eq!(size(320, 1), (120.0, 1.0));
        let gone = message_box(&shown(48, 320, ImgState::Gone));
        assert_eq!(gone, (theme::PICTURE_MIN, 120.0), "room for its line");
    }

    #[test]
    fn a_grid_starts_with_the_key_that_adds() {
        let one = shown(9, 9, ImgState::Loading);
        assert_eq!(cells(true, vec![one.clone()]), [Cell::Add, Cell::One(one)]);
        assert_eq!(cells(false, Vec::new()), []);
    }

    #[test]
    fn each_refusal_has_its_line() {
        let all = [
            NotAdded::Image(ImageError::TooLarge),
            NotAdded::Full,
            NotAdded::NotAdmin,
            NotAdded::Unavailable,
            NotAdded::NoFile,
        ];
        let lines: std::collections::HashSet<_> = all.map(|why| not_added_line(why).get()).into();
        assert_eq!(lines.len(), all.len());
    }

    /// Only a moving one has a still beside its file, and the still is a
    /// picture any viewer reads.
    #[test]
    fn a_moving_sticker_stands_still_unless_it_plays() {
        let dir = std::env::temp_dir().join(format!("howl-art-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("moving.jpg");
        std::fs::write(&file, fixture::MOVING_WEBP).unwrap();
        let art = Art::of(&file);
        assert_eq!(art.src(true), ImageSrc::from(art.file.clone()));
        assert_ne!(art.src(false), art.src(true));
        assert!(art.still.unwrap().starts_with("data:image/webp;base64,"));
        std::fs::write(&file, b"no webp").unwrap();
        let art = Art::of(&file);
        assert_eq!(art.src(false), art.src(true), "one that does not move");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
