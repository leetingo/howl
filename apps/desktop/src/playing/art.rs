//! The pictures of one app in Steam's library cache on this device,
//! `appcache/librarycache/<app>`: its icon, `<40 hex digits>.jpg` in that
//! folder, and its wide picture, in that folder or in one of the folders
//! there, which Steam names by a hash. Steam fetched them for its own
//! library; Howl fetches none.
//!
//! Any program may write these files: how many are looked at, how much of
//! one is read and what its headers claim are all bounded, and what does not
//! fit is no picture. The core decodes them and makes its own.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use howl_ui::core::jpeg_dimensions;

/// The most entries of the app's folder looked at: Steam keeps about ten.
const MAX_ENTRIES: usize = 256;
/// The most bytes of a file read. Steam's icons are about 1 KB and its wide
/// pictures about 50 KB, but a large picture may go by an icon's name.
const MAX_ICON: u64 = 32 << 10;
const MAX_WIDE: u64 = 1 << 20;
/// The sides an icon may have: Steam's are 32.
const ICON_SIDES: std::ops::RangeInclusive<u16> = 16..=64;
/// The widths a wide picture may have, and its shape: Steam's are 460 by
/// 215, or twice that.
const WIDE_WIDTHS: std::ops::RangeInclusive<u16> = 230..=1840;
const WIDE: (u32, u32) = (460, 215);
/// The wide picture's names, the better one first. Steam draws
/// `library_header.jpg` for its library. `header.jpg` is the picture of the
/// store page, which a publisher may change for a sale or an event.
const WIDE_NAMES: [&str; 2] = ["library_header.jpg", "header.jpg"];

/// The app's pictures, each a whole JPEG file.
#[derive(Default)]
pub(super) struct Art {
    pub icon: Option<Arc<[u8]>>,
    pub wide: Option<Arc<[u8]>>,
}

/// The pictures the Steam in `dir` keeps of `app`.
pub(super) fn look_up(dir: &Path, app: u32) -> Art {
    let root = dir.join("appcache/librarycache").join(app.to_string());
    let (mut icons, mut folders) = (Vec::new(), vec![root.clone()]);
    let entries = fs::read_dir(&root).into_iter().flatten();
    for entry in entries.take(MAX_ENTRIES).flatten() {
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => folders.push(entry.path()),
            Ok(kind) if kind.is_file() && names_icon(&entry.path()) => icons.push(entry.path()),
            _ => {}
        }
    }
    let wides = WIDE_NAMES.into_iter().flat_map(|name| {
        let files = folders.iter().map(|f| f.join(name)).collect();
        newest_first(files)
    });
    Art {
        icon: first(newest_first(icons), MAX_ICON, is_icon),
        wide: first(wides, MAX_WIDE, is_wide),
    }
}

/// Whether the file goes by the name of an icon: 40 hex digits.
fn names_icon(path: &Path) -> bool {
    let hash = path.file_stem().and_then(|s| s.to_str());
    path.extension().is_some_and(|e| e == "jpg")
        && hash.is_some_and(|h| h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_icon((width, height): (u16, u16)) -> bool {
    width == height && ICON_SIDES.contains(&width)
}

/// Whether the sides are those of a wide picture, within a tenth.
fn is_wide((width, height): (u16, u16)) -> bool {
    let across = u32::from(width) * WIDE.1;
    let down = u32::from(height) * WIDE.0;
    WIDE_WIDTHS.contains(&width) && across.abs_diff(down) * 10 <= down
}

/// Those that are files, the one written last first: Steam may keep the
/// picture from before a change.
fn newest_first(paths: Vec<PathBuf>) -> impl Iterator<Item = PathBuf> {
    let mut files: Vec<(SystemTime, PathBuf)> = (paths.into_iter())
        .filter_map(|path| {
            let meta = fs::symlink_metadata(&path).ok()?;
            let written = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            meta.is_file().then_some((written, path))
        })
        .collect();
    files.sort_unstable_by(|a, b| b.cmp(a));
    files.into_iter().map(|(_, path)| path)
}

/// The first file that is a JPEG of at most `max` bytes with sides that fit.
fn first(
    paths: impl Iterator<Item = PathBuf>,
    max: u64,
    fits: fn((u16, u16)) -> bool,
) -> Option<Arc<[u8]>> {
    paths.into_iter().find_map(|path| {
        let mut bytes = Vec::new();
        let file = File::open(path).ok()?;
        file.take(max + 1).read_to_end(&mut bytes).ok()?;
        (bytes.len() as u64 <= max && jpeg_dimensions(&bytes).is_some_and(fits))
            .then(|| bytes.into())
    })
}

#[cfg(test)]
mod tests;
