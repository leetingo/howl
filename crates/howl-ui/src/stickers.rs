//! Stickers: a server's set, which its admins fill and every member sends,
//! and 我的表情, which this device keeps for every server. Here are the
//! rules both apps show them by: the box of one, its picture, still or
//! playing, the picker's tabs, and what the user adds to a set.

use std::path::Path;

use howl_client::{Added, ImgState, NotAdded, ServerKey, ShownSticker, Sticker, webp_still};
use nsh_core::element::{ImageSrc, ListViewport};
use nsh_core::picker::{FilePickRequest, PickRequest};
use nsh_core::platform::clipboard::data_uri;
use nsh_core::prelude::*;
use nsh_core::{ResizeMode, prelude::Position};

use crate::core::Set;
use crate::files::READ_MAX;
use crate::language::Word;
use crate::{files, images, strings, theme};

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
    /// A sticker, by its place in the set from 1.
    One(usize, ShownSticker),
}

impl Cell {
    pub fn sticker(&self) -> Option<&ShownSticker> {
        match self {
            Cell::Add => None,
            Cell::One(_, shown) => Some(shown),
        }
    }

    /// Its sticker, or the key that takes that out, as a screen reader says
    /// them apart: `word` is `strings::sticker_at` or its like.
    pub fn label(cell: &Option<Cell>, word: impl Fn(usize) -> String) -> String {
        match cell {
            Some(Cell::One(place, _)) => word(*place),
            Some(Cell::Add) | None => String::new(),
        }
    }
}

/// The places of the grid of `set`, which starts with the key that adds
/// to it for a user who `adds`.
pub fn cells(adds: bool, set: Vec<ShownSticker>) -> Vec<Cell> {
    let add = adds.then_some(Cell::Add);
    add.into_iter()
        .chain((1..).zip(set).map(|(place, shown)| Cell::One(place, shown)))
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
    files::pictures(AT_ONCE)
}

/// What became of the images the user chose for a set, from the last pick on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Adding {
    /// How many have not joined the set yet, those of earlier picks too.
    pub left: usize,
    /// The last pick held more than this many, and only the first went.
    cut: Option<usize>,
    /// How many did not join, and why the last one did not.
    failed: Option<(usize, Word)>,
    /// Once none is left, the line shows until then, in ms since the Unix
    /// epoch.
    until: u64,
}

impl Adding {
    /// The user chose more: what the line said is over.
    pub fn pick(&mut self) {
        *self = Adding {
            left: self.left,
            ..Adding::default()
        };
    }

    /// The pick held more than `most`.
    pub fn cut(&mut self, most: usize, until: u64) {
        self.cut = Some(most);
        self.until = until;
    }

    pub fn fail(&mut self, why: Word, until: u64) {
        let failed = self.failed.map_or(0, |(n, _)| n);
        self.failed = Some((failed + 1, why));
        self.until = until;
    }

    /// The core answered for one of those left.
    pub fn settle(&mut self, added: Added, until: u64) {
        self.left -= 1;
        self.until = until;
        if let Err(why) = added {
            self.fail(not_added_line(why), until);
        }
    }

    /// Why not all of them join, while it shows.
    pub fn line(&self, now: u64) -> Option<String> {
        if self.left == 0 && now >= self.until {
            return None;
        }
        let failed = self.failed.map(|(failed, why)| match failed {
            1 => why.get().to_owned(),
            _ => strings::not_added(failed, why.get()),
        });
        let lines: Vec<_> = (self.cut.map(strings::only_first).into_iter())
            .chain(failed)
            .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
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

    /// What shows while it does not play: all of one that never moves.
    fn at_rest(&self) -> ImageSrc {
        self.still.as_ref().unwrap_or(&self.file).clone().into()
    }

    /// What plays, if it moves.
    fn moving(&self) -> Option<ImageSrc> {
        self.still.as_ref().map(|_| self.file.clone().into())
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
    let moving = computed(move || {
        let playing = plays.get();
        art.with(|a| a.as_ref().filter(|_| playing).and_then(Art::moving))
    });
    // The moving one shows, over the still one. An image that takes another
    // source is empty until that is decoded, so each has an image of its own
    // and the still one hides only then: both at once would show through
    // each other where they are clear.
    let covered = signal(false);
    when(
        move || art.with(Option::is_some),
        move || {
            let at_rest = move || art.with(|a| a.as_ref().map(Art::at_rest));
            view()
                .size_full()
                .child(
                    image(move || at_rest().unwrap_or_else(|| "".into()))
                        .object_fit(ResizeMode::Contain)
                        .size_full()
                        .opacity(move || if covered.get() { 0.0_f32 } else { 1.0 })
                        .accessibility_elements_hidden(true),
                )
                .child(dynamic(move || {
                    moving.get().map(|src| {
                        cleanup(move || {
                            covered.try_set(false);
                        });
                        image(src)
                            // It loads whole: Android fades an image in for
                            // 300 ms unless told, with the still one hidden.
                            .fade_duration(0.0_f32)
                            .object_fit(ResizeMode::Contain)
                            .absolute()
                            .inset_0()
                            .size_full()
                            .accessibility_elements_hidden(true)
                            .test_id("sticker-moving")
                            .on_load(move |_: &Size<DevicePixels>| {
                                covered.try_set(true);
                            })
                    })
                }))
        },
    )
}

#[cfg(test)]
mod tests {
    use howl_client::{ImageError, MAX_PIXELS};

    use super::*;
    use crate::fixture;

    fn shown(width: u16, height: u16, state: ImgState) -> ShownSticker {
        ShownSticker {
            state,
            ..fixture::sticker(width, height)
        }
    }

    /// A photo of any shape comes from the system's picker with no more
    /// pixels than the core reads; one within that comes as it is.
    #[test]
    fn the_system_shrinks_a_photo_the_core_would_not_read() {
        let avatar = images::Target::Avatar(None).request();
        assert_eq!(avatar.limit, 1);
        for request in [files::photos(), photos(), avatar] {
            let sized = |w, h| request.scaled_size(Size::new(DevicePixels(w), DevicePixels(h)));
            for (w, h) in [
                (12_000, 9_000),
                (12_240, 16_320),
                (9_000, 9_000),
                (30_000, 4_000),
            ] {
                let to = sized(w, h);
                assert!(
                    to.width.0 as u64 * to.height.0 as u64 <= MAX_PIXELS,
                    "{to:?}"
                );
            }
            assert_eq!(
                sized(4032, 3024),
                Size::new(DevicePixels(4032), DevicePixels(3024))
            );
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
        let all = cells(true, vec![one.clone(); 2]);
        assert_eq!(
            all,
            [Cell::Add, Cell::One(1, one.clone()), Cell::One(2, one)]
        );
        assert_eq!(cells(false, Vec::new()), []);
        let labels = |word: fn(usize) -> String| Cell::label(&Some(all[2].clone()), word);
        assert_eq!(labels(strings::sticker_at), "表情 2");
        assert_eq!(labels(strings::remove_sticker_at), "删除表情 2");
    }

    #[test]
    fn each_refusal_has_its_line() {
        for (why, line) in [
            (
                NotAdded::Image(ImageError::TooLarge),
                strings::IMAGE_TOO_LARGE,
            ),
            (NotAdded::Full, strings::DENIED_TOO_MANY_STICKERS),
            (NotAdded::NotAdmin, strings::DENIED_NOT_ADMIN),
            (NotAdded::Unavailable, strings::NOT_DONE),
            (NotAdded::NoFile, strings::STICKER_NOT_HERE),
        ] {
            assert_eq!(not_added_line(why).get(), line.get());
        }
    }

    /// The line counts what did not join, with the last reason, beside a pick
    /// that held too many. It stays while any is left and a while after, and
    /// the next pick ends it.
    #[test]
    fn the_line_of_a_set_tells_how_many_did_not_join() {
        let mut adding = Adding {
            left: 3,
            ..Adding::default()
        };
        adding.settle(Ok(()), 10);
        assert_eq!(adding.line(0), None);
        adding.settle(Err(NotAdded::Full), 10);
        assert_eq!(adding.line(99).unwrap(), "表情数量已达上限", "one is left");
        adding.settle(Err(NotAdded::Unavailable), 20);
        let two = "2 个表情未添加：连接断开，操作未完成";
        assert_eq!((adding.left, adding.line(19)), (0, Some(two.into())));
        assert_eq!(adding.line(20), None);
        adding.cut(30, 40);
        let both = format!("一次最多 30 个，只取前 30 个\n{two}");
        assert_eq!(adding.line(30), Some(both));
        adding.pick();
        assert_eq!(adding.line(30), None);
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
        assert_eq!(art.moving(), Some(ImageSrc::from(art.file.clone())));
        // A test of `webp_still` decodes what it gives.
        let still = webp_still(fixture::MOVING_WEBP).unwrap();
        let shown = ImageSrc::from(data_uri("image/webp", &still));
        assert_eq!(art.at_rest(), shown);
        // The first picture of the moving one, as a file of its own.
        let one =
            b"RIFF\x1c\0\0\0WEBPVP8L\x0f\0\0\0/\0\0\0\0\x07\x10\xfd\x8f\xfe\x07\x22\xa2\xff\x01\0";
        std::fs::write(&file, one).unwrap();
        let art = Art::of(&file);
        assert_eq!(art.moving(), None, "one that does not move");
        assert_eq!(art.at_rest(), ImageSrc::from(art.file.clone()));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
