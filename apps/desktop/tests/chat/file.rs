//! Files: the + picks any file and a drop sends one, each as a row with
//! its name and size; a press on someone else's saves it where the save
//! dialog says, once fetched.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use crate::support::Peer;
use crate::support::drive::{Driver, engine, named, open_chat, sends, start, until};
use crate::support::pictures::url;
use howl_ui::strings;
use nsh_core::animation::AnimationOp;
use nsh_core::picker::{Pick, PickedFile};
use nsh_core::platform::Os;
use nsh_core::time::Clock;
use nsh_core::{ImageData, MountItem};

fn files(app: &nsh_testing::Headless) -> usize {
    app.screen().count("id:file").unwrap()
}

fn row(name: &str, size: u64) -> String {
    let file = strings::file_of(name, &strings::file_size(size));
    strings::spoken(&[strings::SAVE_FILE.get(), &file])
}

#[test]
fn a_file_goes_by_pick_and_drop_and_saves_where_the_user_chooses() {
    let (addr, key) = crate::support::server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("lan"), addr, key, "阿岚", 0, false);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    open_chat(&mut app);
    app.answer_picks_myself();
    until(&mut app, "the room", |a| named(a, "阿岚").is_some());

    // The + picks files of any type.
    app.press("id:attach").unwrap();
    let Some(Pick::Files(_)) = app.pending_pick() else {
        panic!("the file picker shows");
    };
    let notes = PickedFile::new("会议记录.txt", "text/plain", ImageData::new(vec![7; 3000]));
    app.answer_pick(vec![notes]).unwrap();
    until(&mut app, "the picked file", |a| {
        named(a, &row("会议记录.txt", 3000)).is_some()
    });

    // A drop sends a file; one too large says so.
    let pdf = dirs.path().join("报告.pdf");
    std::fs::write(&pdf, b"%PDF-1.7").unwrap();
    let big = dirs.path().join("big.bin");
    let big_file = std::fs::File::create(&big).unwrap();
    big_file
        .set_len(howl_ui::core::MAX_FILE as u64 + 1)
        .unwrap();
    app.drop_files("id:chat", vec![url(&pdf), url(&big)])
        .unwrap();
    until(&mut app, "the dropped file and the line", |a| {
        let max = strings::file_size(howl_ui::core::MAX_FILE as u64);
        let line = strings::file_too_large(&max);
        files(a) == 2 && named(a, &line).is_some()
    });

    // Someone else's file comes only when pressed, and goes where the
    // save dialog says.
    let bytes: Vec<u8> = (0..=255).cycle().take(300_000).collect();
    let source = howl_client::Source::Bytes(bytes.clone());
    drop((peer.client).attach(peer.server, peer.channel, "数据.zip".into(), source, None));
    let theirs = row("数据.zip", bytes.len() as u64);
    until(&mut app, "their file", |a| named(a, &theirs).is_some());
    let to = dirs.path().join("saved.zip");
    app.on_save_dialog(Some(to.clone())).unwrap();
    app.press(&format!("role:button[{theirs}]")).unwrap();
    until(&mut app, "the saved file", |_| {
        std::fs::read(&to).is_ok_and(|b| b == bytes)
    });
}

/// The line that says why a file did not go enters once, and then stands
/// still while the clock that ends it ticks.
#[test]
fn why_a_file_did_not_go_enters_once() {
    let (addr, key) = crate::support::server();
    let dirs = tempfile::tempdir().unwrap();
    let token = Some(crate::support::invite(addr));
    let config = crate::support::config(dirs.path().join("me"), addr, key, token);
    let mut engine = engine(Os::MacOs, config);
    engine.clock = Clock::manual(SystemTime::now());
    let mut app = Driver::launch(engine);
    open_chat(&mut app);
    until(&mut app, "online", sends);
    let empty = dirs.path().join("empty.txt");
    std::fs::write(&empty, b"").unwrap();
    app.drop_files("id:chat", vec![url(&empty)]).unwrap();
    app.wait_id("id:bad-image");
    app.settle();

    let starts = Arc::new(AtomicUsize::new(0));
    let seen = starts.clone();
    app.observe(move |_, batch| {
        let start = |i: &&MountItem| matches!(i, MountItem::Animation(AnimationOp::Start { .. }));
        let new = batch.items.iter().filter(start).count();
        seen.fetch_add(new, Ordering::Relaxed);
    });
    app.run_for(Duration::from_secs(1)).unwrap();
    assert_eq!(app.count("id:bad-image"), 1, "the line stands");
    assert_eq!(starts.load(Ordering::Relaxed), 0, "it entered again");
}

/// A file saved to a disk that takes no more for a while, here a pipe
/// nobody reads yet, holds up nothing else in the app.
#[test]
fn the_app_goes_on_while_a_file_is_saved_to_a_slow_disk() {
    use std::io::Read;
    use std::sync::mpsc;

    let (addr, key) = crate::support::server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("lan"), addr, key, "阿岚", 0, false);
    let mut app = start(crate::support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(crate::support::invite(addr)),
    ));
    open_chat(&mut app);
    until(&mut app, "the room", |a| named(a, "阿岚").is_some());
    // More than a pipe holds.
    let bytes = vec![7; 1_000_000];
    let source = howl_client::Source::Bytes(bytes.clone());
    drop((peer.client).attach(peer.server, peer.channel, "数据.zip".into(), source, None));
    let theirs = row("数据.zip", bytes.len() as u64);
    until(&mut app, "their file", |a| named(a, &theirs).is_some());

    let slow = dirs.path().join("slow.zip");
    let mkfifo = std::process::Command::new("mkfifo").arg(&slow).status();
    let Ok(made) = mkfifo else {
        return; // Windows has no such pipe.
    };
    assert!(made.success());
    app.on_save_dialog(Some(slow.clone())).unwrap();
    let (opened, copying) = mpsc::channel();
    let (go, wait) = mpsc::channel::<()>();
    let reader = std::thread::spawn(move || {
        // Opens once the copy does.
        let mut file = std::fs::File::open(&slow).unwrap();
        opened.send(()).unwrap();
        // Dropped unread if the test fails, which ends the copy.
        wait.recv().ok()?;
        let mut read = Vec::new();
        file.read_to_end(&mut read).unwrap();
        Some(read)
    });
    app.press(&format!("role:button[{theirs}]")).unwrap();
    until(&mut app, "the copy", |_| copying.try_recv().is_ok());
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[通用]");
    go.send(()).unwrap();
    assert!(reader.join().unwrap() == Some(bytes), "the whole file");
}

/// Every kind of message, a long text, a wide picture and a file, ends
/// inside the chat panel's margin, however wide the kind's own rule.
#[test]
fn every_kind_of_message_stays_inside_the_chat_panel() {
    use crate::support::drive::place;
    use crate::support::pictures::{online_app, picked, png};
    use howl_ui::theme;

    let dirs = tempfile::tempdir().unwrap();
    let mut app = online_app(dirs.path());
    let long = "一段很长的消息".repeat(20);
    app.type_text("id:message", &long).unwrap();
    app.submit("id:message").unwrap();
    app.press("id:attach").unwrap();
    app.answer_pick(vec![picked(png(2000, 400))]).unwrap();
    app.press("id:attach").unwrap();
    let apk = PickedFile::new(
        "base.apk",
        "application/octet-stream",
        ImageData::new(vec![1; 9]),
    );
    app.answer_pick(vec![apk]).unwrap();
    until(&mut app, "the three messages", |a| {
        let n = |id: &str| a.screen().count(id).unwrap();
        n("id:body") == 1 && n("id:picture") == 1 && n("id:file") == 1
    });

    let (panel_x, _, panel_w, _) = place(&app, "id:chat-panel");
    let end = panel_x + panel_w - theme::SPACE_8;
    for id in ["id:body", "id:picture", "id:file"] {
        let (x, _, w, _) = place(&app, id);
        assert!(
            x >= panel_x && x + w <= end,
            "{id} from {x} to {} runs past the panel's margin at {end}",
            x + w
        );
    }
}
