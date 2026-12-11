//! Pictures: a paste, the picker and a drop each send one to the chat,
//! which shows it, and a press opens it whole until Esc or 关闭.

use crate::support::drive::{named, until};
use crate::support::pictures::{online_app, picked, pictures, png, url};
use howl_ui::strings;
use nsh_core::picker::Pick;
use nsh_core::{PasteEvent, PastedFile};

/// Drives `flows::PICTURE`.
#[test]
fn a_picture_goes_by_paste_pick_and_drop_and_opens_whole() {
    crate::support::drives(&[howl_ui::flows::PICTURE]);
    let dirs = tempfile::tempdir().unwrap();
    let mut app = online_app(dirs.path());

    // A screenshot pasted goes alone; the field keeps no text.
    let mut paste = PasteEvent::new("");
    paste.files.push(PastedFile::image(png(640, 480)));
    app.paste("id:message", &paste).unwrap();
    until(&mut app, "the pasted picture", |a| pictures(a) == 1);
    assert_eq!(app.screen().input_text("id:message").unwrap(), Some(""));

    // The + opens the picker of files, which takes several; an image
    // goes as a picture.
    app.press("id:attach").unwrap();
    let Some(Pick::Files(request)) = app.pending_pick() else {
        panic!("the picker shows");
    };
    assert!(request.multiple());
    app.answer_pick(vec![picked(png(300, 900))]).unwrap();
    until(&mut app, "the picked picture", |a| pictures(a) == 2);

    // A drop sends each image; a file that cannot be read says so.
    let photo = dirs.path().join("photo.png");
    std::fs::write(&photo, png(200, 200)).unwrap();
    let gone = dirs.path().join("gone.png");
    app.drop_files("id:chat", vec![url(&photo), url(&gone)])
        .unwrap();
    until(&mut app, "the dropped picture and the line", |a| {
        pictures(a) == 3 && named(a, strings::FILE_UNREADABLE.get()).is_some()
    });

    // A press opens one whole over the window; Esc closes it, as does
    // 关闭.
    let first = format!("role:button[{}] >> nth=0", strings::OPEN_IMAGE);
    app.press(&first).unwrap();
    app.wait_id("id:viewer >> id:opened");
    app.press_key("escape").unwrap();
    until(&mut app, "the viewer closed by Esc", |a| {
        a.screen().count("id:viewer").unwrap() == 0
    });
    app.press(&first).unwrap();
    app.wait_id("id:viewer");
    app.press(&format!("role:button[{}]", strings::CLOSE))
        .unwrap();
    until(&mut app, "the viewer closed by 关闭", |a| {
        a.screen().count("id:viewer").unwrap() == 0
    });
}
