//! Images the core reads, and the app online with the picker answered by
//! the test.

use std::io::Cursor;
use std::path::Path;

use nsh_core::ImageData;
use nsh_core::file_dialog::{FileRequest, OpenDialog};
use nsh_core::picker::PickedFile;
use nsh_testing::Headless;

use super::drive::{Driver, open_chat, sends, start, until};

/// A PNG the core reads, of `width` × `height`.
pub fn png(width: u32, height: u32) -> Vec<u8> {
    let image = image::RgbImage::from_fn(width, height, |x, y| image::Rgb([x as u8, y as u8, 128]));
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

pub fn picked(bytes: Vec<u8>) -> PickedFile {
    PickedFile::new("photo.png", "image/png", ImageData::new(bytes))
}

/// Writes `files` into `dir`, and answers with them each dialog of the
/// system's that opens files.
pub fn chooses(app: &mut Headless, dir: &Path, files: &[Vec<u8>]) {
    let paths = files.iter().enumerate().map(|(n, bytes)| {
        let path = dir.join(format!("chosen-{n}.png"));
        std::fs::write(&path, bytes).unwrap();
        path
    });
    let paths = paths.collect();
    app.on_open_dialog(paths).unwrap();
}

/// The system's dialogs that opened files so far.
pub fn open_dialogs(app: &Headless) -> Vec<OpenDialog> {
    let asked = app.screen().file_requests().iter();
    asked
        .filter_map(|r| match r {
            FileRequest::OpenDialog(dialog) => Some(dialog.clone()),
            _ => None,
        })
        .collect()
}

pub fn url(path: &Path) -> String {
    format!("file://{}", path.display())
}

pub fn pictures(app: &Headless) -> usize {
    app.screen().count("id:thumbnail").unwrap()
}

/// The sources of the images shown that no `fail_images` failed: headless
/// runs load none, so each of them waits. The screen tells them only as it
/// prints itself.
pub fn sources(app: &Headless) -> Vec<String> {
    let screen = format!("{:?}", app.screen());
    let (_, waiting) = screen.split_once("loading_images: {").unwrap();
    let (waiting, _) = waiting.split_once('}').unwrap();
    let quoted = waiting.split('"').skip(1).step_by(2);
    quoted.map(str::to_owned).collect()
}

pub fn online_app(dir: &Path) -> Driver {
    let (addr, key) = super::server();
    let mut app = start(super::config(
        dir.join("me"),
        addr,
        key,
        Some(super::invite(addr)),
    ));
    app.answer_picks_myself();
    open_chat(&mut app);
    until(&mut app, "online", sends);
    app
}
