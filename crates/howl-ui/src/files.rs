//! Chat files: what the user picked, pasted or dropped to send, which
//! the core sends as a picture if it can make one of it, else mostly as a
//! file, as `Client::attach` says; the line a file shows in the chat; and
//! a fetched file handed on: to the path a desktop's save dialog gave, or
//! under its own name to another app on a phone.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use howl_client::{FileState, MAX_FILE, MAX_IMAGE_BYTES, MAX_PIXELS, MessageFile, Source};
use nsh_core::element::FileDropEvent;
use nsh_core::geometry::DevicePixels;
use nsh_core::picker::{FilePickRequest, PickRequest, PickedFile, PickedStatus};
use nsh_core::{PasteEvent, PastedFile};

use crate::strings;

/// Why a file the user chose, or asked for, went nowhere, where the app
/// and not the core found it; the core says why with `NotSent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileProblem {
    /// Over `READ_MAX`, so the app did not read it.
    TooLarge,
    /// A dropped name that is no local file's path.
    Unreadable,
    /// The server let go of it.
    Expired,
    /// It could not be written on this device, or where the user chose.
    NotSaved,
    /// No app on the phone took it.
    NotOpened,
    /// The user chose more than this many at once, and only the first went.
    TooMany(usize),
}

/// A file's name and its bytes or path, or why the app could not take it.
pub type Chosen = Result<(String, Source), FileProblem>;

/// One paste, drop or pick sends at most this many pictures or files, as
/// Discord takes at most ten files at once.
pub(crate) const AT_ONCE: usize = 10;

/// The largest bytes the app has a system read for it, where the system
/// gives bytes and not a path: a picture may come of an image file larger
/// than any file the core sends as it is.
pub const READ_MAX: u64 = if MAX_IMAGE_BYTES > MAX_FILE as u64 {
    MAX_IMAGE_BYTES
} else {
    MAX_FILE as u64
};

/// What the system's picker asks for: up to `AT_ONCE` files of any type.
pub fn request() -> FilePickRequest {
    FilePickRequest::new(true, AT_ONCE as u32).max_size(READ_MAX)
}

/// What the system's photo picker asks for: up to `AT_ONCE` pictures.
pub fn photos() -> PickRequest {
    pictures(AT_ONCE)
}

/// A pick of at most `most` pictures for the core. The core reads none over
/// `MAX_PIXELS`, so the system shrinks a larger one, and keeps no EXIF of
/// it. Windows shrinks none, and the core refuses such a photo.
pub(crate) fn pictures(most: usize) -> PickRequest {
    let mut request = PickRequest::new(most > 1, most as u32);
    request.max_dimension = Some(DevicePixels(MAX_PIXELS.isqrt() as i32));
    request
}

/// The first `most` of what the user chose, then that there were more.
fn first(most: usize, mut chosen: impl Iterator<Item = Chosen>) -> Vec<Chosen> {
    let mut first: Vec<_> = chosen.by_ref().take(most).collect();
    if chosen.next().is_some() {
        first.push(Err(FileProblem::TooMany(most)));
    }
    first
}

/// The files the system's picker gave, at most `most`.
pub(crate) fn picked(files: Vec<PickedFile>, most: usize) -> Vec<Chosen> {
    let chosen = files.into_iter().map(|f| {
        let read = (f.status == PickedStatus::Read).then(|| f.data.bytes().to_vec());
        file(f.name, f.len, read)
    });
    first(most, chosen)
}

/// The files the system's dialog gave by their paths, at most `most`.
pub(crate) fn chosen(paths: Vec<PathBuf>, most: usize) -> Vec<Chosen> {
    first(most, paths.into_iter().map(|p| Ok(at(p))))
}

/// The files dropped on the chat.
pub fn dropped(drop: &FileDropEvent) -> Vec<Chosen> {
    let given =
        (drop.files.iter()).map(|f| file(f.name.clone(), f.len, Some(f.data.bytes().to_vec())));
    let named = drop.uris.iter().map(|u| read(u));
    first(AT_ONCE, given.chain(named))
}

/// The files a paste sends: a screenshot or an image copied from a page or
/// an app, and files copied in a file manager. None where the user copied
/// text, which goes in the field: an app such as Excel puts a picture of
/// the text beside it, which nobody asked to send. The text beside files
/// copied in a file manager is only their names, and the text beside an
/// image copied in Safari only its address.
pub fn pasted(paste: &PasteEvent) -> Vec<Chosen> {
    let text = paste.text.trim();
    if paste.uris.is_empty() && !text.is_empty() && !is_address(text) {
        return Vec::new();
    }
    let given = |f: &PastedFile| file(f.name.clone(), f.len, Some(f.data.clone()));
    let large = |f: &PastedFile| file(f.name.clone(), f.len, None);
    let chosen = (paste.files.iter().map(given))
        .chain(paste.too_large.iter().map(large))
        .chain(paste.uris.iter().map(|u| read(u)));
    first(AT_ONCE, chosen)
}

/// Whether `text` is one address that an image on a page may have.
fn is_address(text: &str) -> bool {
    !text.contains(char::is_whitespace)
        && url::Url::parse(text).is_ok_and(|u| matches!(u.scheme(), "http" | "https" | "data"))
}

/// A file of `len` bytes by its name, with its bytes if they were read.
fn file(name: String, len: u64, bytes: Option<Vec<u8>>) -> Chosen {
    match bytes {
        Some(b) if len <= READ_MAX && b.len() as u64 <= READ_MAX => Ok((name, Source::Bytes(b))),
        _ => Err(FileProblem::TooLarge),
    }
}

/// The file a `file:` URL names.
fn read(uri: &str) -> Chosen {
    let url = url::Url::parse(uri).map_err(|_| FileProblem::Unreadable)?;
    let path = url.to_file_path().map_err(|()| FileProblem::Unreadable)?;
    Ok(at(path))
}

/// The file at `path`, with its name: the core reads it only as far as it
/// must, and says why if it cannot.
fn at(path: PathBuf) -> (String, Source) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    (name.unwrap_or_default(), Source::Path(path))
}

/// The line under a file's name: its size, or what it waits for.
pub fn detail(file: &MessageFile) -> String {
    match file.state {
        FileState::Loading => strings::FILE_LOADING.get().to_owned(),
        FileState::Gone => strings::FILE_EXPIRED.get().to_owned(),
        FileState::Remote | FileState::Ready(_) => strings::file_size(file.size),
    }
}

/// Whether a press does anything: the file is still somewhere.
pub fn reachable(file: &MessageFile) -> bool {
    file.state != FileState::Gone
}

pub fn problem_line(why: FileProblem) -> String {
    let word = match why {
        FileProblem::TooLarge => {
            return strings::file_too_large(&strings::file_size(MAX_FILE as u64));
        }
        FileProblem::TooMany(most) => return strings::only_first(most),
        FileProblem::Unreadable => strings::FILE_UNREADABLE,
        FileProblem::Expired => strings::FILE_EXPIRED,
        FileProblem::NotSaved => strings::FILE_NOT_SAVED,
        FileProblem::NotOpened => strings::FILE_NOT_OPENED,
    };
    word.get().to_owned()
}

/// Copies the core's file, named by its hash, under the file's own name
/// into `dir`, which holds only the file handed on last, and gives the
/// copy's path. Another app reads the copy, so the core may drop its own.
/// Two at once go one after the other: each empties `dir` first.
pub fn named_copy(from: &Path, dir: &Path, name: &str) -> io::Result<PathBuf> {
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir)?;
    let to = dir.join(name);
    std::fs::copy(from, &to)?;
    Ok(to)
}

#[cfg(test)]
mod tests {
    use howl_client::Hash;
    use nsh_core::ImageData;

    use super::*;

    fn file(state: FileState) -> MessageFile {
        MessageFile {
            hash: Hash([1; 32]),
            name: "报告.pdf".into(),
            size: 1536,
            state,
        }
    }

    #[test]
    fn a_file_shows_its_size_until_it_is_on_its_way_or_gone() {
        assert_eq!(detail(&file(FileState::Remote)), "1.5 KB");
        assert_eq!(detail(&file(FileState::Ready("/f".into()))), "1.5 KB");
        assert_eq!(detail(&file(FileState::Loading)), strings::FILE_LOADING);
        assert_eq!(detail(&file(FileState::Gone)), strings::FILE_EXPIRED);
        assert!(!reachable(&file(FileState::Gone)));
    }

    #[test]
    fn sizes_read_in_bytes_kb_and_mb() {
        assert_eq!(strings::file_size(0), "0 B");
        assert_eq!(strings::file_size(1023), "1023 B");
        assert_eq!(strings::file_size(1024), "1 KB");
        assert_eq!(strings::file_size(10 * 1024 - 1), "9.9 KB");
        assert_eq!(strings::file_size(345 * 1024 + 900), "345 KB");
        assert_eq!(strings::file_size(1024 * 1024), "1 MB");
        assert_eq!(strings::file_size(MAX_FILE as u64), "100 MB");
    }

    /// The line names the bound: the core's for a file the app would not
    /// read, the server's for one it would not take.
    #[test]
    fn the_line_for_a_large_file_names_the_bound() {
        let line = problem_line(FileProblem::TooLarge);
        assert!(line.contains("100 MB"), "{line}");
        let max = 4 * 1024 * 1024;
        let line = crate::drafts::unsent_line(howl_client::NotSent::TooLarge { max });
        assert!(line.contains("4 MB"), "{line}");
    }

    fn given(name: &str, bytes: &[u8]) -> PickedFile {
        let mut f = PickedFile::new(name, "", ImageData::from(bytes.to_vec()));
        f.len = bytes.len() as u64;
        f
    }

    /// Whatever its name or type, each file the user chose goes to the
    /// core, which decides: only one too large to read stays behind.
    #[test]
    fn a_pick_gives_each_file_by_its_name_whatever_its_type() {
        let files = vec![
            given("a.txt", b"hi"),
            given("photo.JPG", b"jpeg"),
            given("empty.txt", b""),
            PickedFile::too_large("huge.png", "", READ_MAX + 1),
        ];
        let chosen = [
            Ok(("a.txt".to_owned(), Source::Bytes(b"hi".to_vec()))),
            Ok(("photo.JPG".to_owned(), Source::Bytes(b"jpeg".to_vec()))),
            Ok(("empty.txt".to_owned(), Source::Bytes(Vec::new()))),
            Err(FileProblem::TooLarge),
        ];
        assert_eq!(picked(files, AT_ONCE), chosen);
        let of = |n| picked(vec![given("a.txt", b"a"); n], AT_ONCE);
        assert_eq!(of(10).iter().filter(|c| c.is_ok()).count(), 10);
        let more = of(12);
        assert_eq!(more[10..], [Err(FileProblem::TooMany(10))]);
        let line = problem_line(FileProblem::TooMany(10));
        assert_eq!(line, "一次最多 10 个，只取前 10 个");
    }

    /// A drop names its files by their paths, which the core reads only
    /// as far as it must: the app reads none of them.
    #[test]
    fn a_drop_gives_each_file_by_its_path() {
        let dir = std::env::temp_dir().join("howl-dropped");
        let url = |name: &str| {
            url::Url::from_file_path(dir.join(name))
                .unwrap()
                .to_string()
        };
        let mut drop = FileDropEvent::default();
        let names = ["notes 1.pdf", "截图 1.PNG"];
        drop.uris = names.map(url).into();
        drop.uris.push("https://example.com/a.pdf".into());
        let chosen = [
            Ok((
                "notes 1.pdf".to_owned(),
                Source::Path(dir.join("notes 1.pdf")),
            )),
            Ok((
                "截图 1.PNG".to_owned(),
                Source::Path(dir.join("截图 1.PNG")),
            )),
            Err(FileProblem::Unreadable),
        ];
        assert_eq!(dropped(&drop), chosen);
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

    /// A paste sends every file in it, an image or not, and text alone
    /// none.
    #[test]
    fn a_paste_sends_its_files_and_text_alone_sends_none() {
        assert_eq!(pasted(&PasteEvent::new("你好")), Vec::new());
        let mut paste = PasteEvent::new("");
        paste
            .files
            .push(PastedFile::new("shot.png", "image/png", PNG.to_vec()));
        let text = PastedFile::new("a.txt", "text/plain", b"a".to_vec());
        paste.files.push(text);
        let large = PastedFile::too_large("b.mov", "video/mp4", u64::MAX);
        paste.too_large.push(large);
        let chosen = vec![
            Ok(("shot.png".to_owned(), Source::Bytes(PNG.to_vec()))),
            Ok(("a.txt".to_owned(), Source::Bytes(b"a".to_vec()))),
            Err(FileProblem::TooLarge),
        ];
        assert_eq!(pasted(&paste), chosen);
        paste.files = vec![PastedFile::image(PNG.to_vec()); 12];
        let pasted = pasted(&paste);
        let more = Err(FileProblem::TooMany(10));
        assert_eq!((pasted.len(), pasted.last()), (11, Some(&more)));
    }

    /// Text that came with a picture of it, as from Excel, goes in the
    /// field, and the picture goes nowhere. A file manager's text is only
    /// the names of the files copied there.
    #[test]
    fn a_paste_of_text_sends_no_picture_of_it() {
        let mut paste = PasteEvent::new("三月\t1200");
        paste.files.push(PastedFile::image(PNG.to_vec()));
        paste
            .too_large
            .push(PastedFile::too_large("b.png", "image/png", u64::MAX));
        assert_eq!(pasted(&paste), Vec::new());
        paste.text = " \r\n".into();
        assert_eq!(pasted(&paste).len(), 2, "white space is no text");
        paste.text = "https://example.com/a.png".into();
        assert_eq!(pasted(&paste).len(), 2, "an image copied in Safari");
        paste.text = "看 https://example.com/a.png".into();
        assert_eq!(pasted(&paste), Vec::new());
        assert_eq!(pasted(&PasteEvent::new("https://example.com")), Vec::new());

        let path = std::env::temp_dir().join("报告.pdf");
        let mut paste = PasteEvent::new("报告.pdf");
        paste.uris = vec![url::Url::from_file_path(&path).unwrap().into()];
        let sent = Ok(("报告.pdf".to_owned(), Source::Path(path)));
        assert_eq!(pasted(&paste), [sent]);
    }

    #[test]
    fn a_copy_handed_on_takes_the_files_name_and_the_place_of_the_last() {
        let dir = std::env::temp_dir().join(format!("howl-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let blob = dir.join("blob");
        std::fs::write(&blob, b"one").unwrap();
        let opened = dir.join("opened");
        let first = named_copy(&blob, &opened, "a.txt").unwrap();
        assert_eq!(first, opened.join("a.txt"));
        let second = named_copy(&blob, &opened, "报告 v2.pdf").unwrap();
        assert_eq!(std::fs::read(&second).unwrap(), b"one");
        assert!(!first.exists(), "only the last stays");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
