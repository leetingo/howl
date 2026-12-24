//! Pictures: a paste, the picker and a drop each send one to the chat,
//! which shows it, and a press opens it whole until Esc or 关闭.

use crate::support::drive::{named, until};
use crate::support::pictures::{online_app, picked, pictures, png, url};
use howl_ui::strings;
use nsh_core::picker::Pick;
use nsh_core::{PasteEvent, PastedFile};

#[test]
fn reopening_during_dismissal_uses_the_new_picture_origin() {
    use crate::support::drive::{WAIT, place};
    use nsh_core::animation::{AnimationOp, Output};
    use nsh_core::{EventKind, EventPayload, MountItem, PointerEvents};
    use std::sync::{Arc, Mutex};

    let dirs = tempfile::tempdir().unwrap();
    let mut app = online_app(dirs.path());
    for (i, (w, h)) in [(160, 90), (90, 180)].into_iter().enumerate() {
        let mut paste = PasteEvent::new("");
        paste.files.push(PastedFile::image(png(w, h)));
        app.paste("id:message", &paste).unwrap();
        until(&mut app, "thumbnail", |a| pictures(a) == i + 1);
    }
    app.press("id:picture >> nth=0").unwrap();
    app.wait_id("id:opened");
    let viewer = app.screen().id("id:viewer").unwrap();
    let (x, y, w, h) = place(&app, "id:picture >> nth=1");
    let (left, top, width, height) = place(&app, "id:opened");
    let expected = [
        x + w * 0.5 - left - width * 0.5,
        y + h * 0.5 - top - height * 0.5,
        (w / width).max(h / height),
    ];
    for (keyboard, expected) in [(false, expected), (true, [0.0, 0.0, 0.92])] {
        // Dispatch the close directly to keep the viewer mounted during dismissal.
        let close = app.screen().id("id:close-viewer").unwrap();
        app.engine()
            .control()
            .dispatch_event(close, EventKind::Press, EventPayload::None);
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            let batch = app
                .next_batch(deadline.saturating_duration_since(std::time::Instant::now()))
                .unwrap();
            if batch.items.iter().any(|item| {
                matches!(item, MountItem::ViewProps { id, props }
                if *id == viewer && props.pointer_events == PointerEvents::None)
            }) {
                break;
            }
        }
        let starts = Arc::new(Mutex::new(Vec::new()));
        let seen = starts.clone();
        app.observe(move |_, batch| {
            for item in &batch.items {
                if let MountItem::Animation(AnimationOp::CreateInterpolate {
                    output: Output::Numbers(values),
                    ..
                }) = item
                {
                    seen.lock().unwrap().push(values[0]);
                }
            }
        });
        if keyboard {
            // Keyboard activation carries no pointer coordinates.
            let first = app.screen().id("id:picture >> nth=0").unwrap();
            app.engine()
                .control()
                .dispatch_event(first, EventKind::Press, EventPayload::None);
            app.settle();
        } else {
            app.press("id:picture >> nth=1").unwrap();
        }
        app.wait_id("id:opened");
        assert_eq!(app.screen().id("id:viewer").unwrap(), viewer);
        let starts = starts.lock().unwrap();
        for v in expected {
            assert!(
                starts.iter().any(|s| (s - v).abs() < 0.001),
                "{v} in {starts:?}"
            );
        }
    }
}

/// What the user copied goes one way: text to the field, though an app put
/// a picture of it beside it, and files copied in Finder to the chat,
/// though Finder put their names beside them as text.
#[test]
fn a_paste_goes_to_the_field_or_to_the_chat_never_both() {
    let dirs = tempfile::tempdir().unwrap();
    let mut app = online_app(dirs.path());
    let field = |a: &nsh_testing::Headless| {
        let text = a.screen().input_text("id:message").unwrap();
        text.map(str::to_owned)
    };

    let mut cells = PasteEvent::new("三月 1200");
    cells.files.push(PastedFile::image(png(640, 480)));
    app.paste("id:message", &cells).unwrap();
    until(&mut app, "the text in the field", |a| {
        field(a).as_deref() == Some("三月 1200")
    });

    let photo = dirs.path().join("photo.png");
    std::fs::write(&photo, png(200, 200)).unwrap();
    let mut copied = PasteEvent::new("photo.png");
    copied.uris.push(url(&photo));
    app.paste("id:message", &copied).unwrap();
    // The core makes the pictures in turn, so one of the cells would show
    // by now.
    until(&mut app, "the pasted file", |a| pictures(a) > 0);
    assert_eq!(pictures(&app), 1, "no picture of the cells");
    assert_eq!(field(&app).as_deref(), Some("三月 1200"));
}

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
