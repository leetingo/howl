//! The display stays on while a watch plays in a window the user can see,
//! and at no other time. The hold is the whole process's, so this binary
//! holds this one test.

mod support;

use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};

use howl_client::ShareSource;
use nsh_core::platform::Lifecycle;
use nsh_testing::Headless;
use support::drive::{named, point_at_picture, start, until};
use support::video::{FakeVideo, config};
use support::{Peer, server};

static HELD: AtomicUsize = AtomicUsize::new(0);

struct Hold;

impl Drop for Hold {
    fn drop(&mut self) {
        HELD.fetch_sub(1, Ordering::SeqCst);
    }
}

fn hold() -> Box<dyn Any> {
    HELD.fetch_add(1, Ordering::SeqCst);
    Box::new(Hold)
}

fn held() -> bool {
    HELD.load(Ordering::SeqCst) > 0
}

fn count(app: &Headless, id: &str) -> usize {
    app.screen().count(&format!("id:{id}")).unwrap()
}

#[test]
fn the_display_stays_on_only_while_a_watch_plays_in_sight() {
    howl_desktop::use_display_hold(hold);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let xu = Peer::sharing(
        &dirs.path().join("xu"),
        addr,
        key,
        "老许",
        0,
        FakeVideo::default(),
        ShareSource::Window(7),
    );
    let video = FakeVideo::default();
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "老许's badge", |a| {
        named(a, "观看老许的窗口").is_some()
    });

    // This user's own preview needs no display.
    app.press("id:share").unwrap();
    app.press("id:start-share").unwrap();
    until(&mut app, "the picker", |_| video.picking());
    video.answer(Ok(Some(ShareSource::Screen(1))));
    until(&mut app, "the preview", |a| {
        count(a, "preview") == 1 && video.previewed() > 3
    });
    assert!(!held(), "a preview alone");

    app.press("id:tree >> role:button[观看老许的窗口]").unwrap();
    until(&mut app, "a watch that plays", |_| held());

    point_at_picture(&mut app);
    app.press_key("space").unwrap();
    until(&mut app, "paused", |_| !held());
    app.press_key("space").unwrap();
    until(&mut app, "played on", |_| held());

    point_at_picture(&mut app);
    app.press("id:pop-out").unwrap();
    until(&mut app, "its own window", |a| {
        count(a, "popped") == 1 && held()
    });
    app.press_window_close("share").unwrap();
    until(&mut app, "back on the stage", |a| {
        count(a, "popped") == 0 && held()
    });

    app.set_environment("the app hidden", |e| {
        e.lifecycle = Lifecycle::Background;
    })
    .unwrap();
    until(&mut app, "out of sight", |_| !held());
    app.set_environment("the app shown", |e| e.lifecycle = Lifecycle::Active)
        .unwrap();
    until(&mut app, "in sight", |_| held());
    app.press_window_close("main").unwrap();
    until(&mut app, "no window", |_| !held());
    app.reopen().unwrap();
    until(&mut app, "the window again", |_| held());

    drop(xu);
    until(&mut app, "the sharer gone", |_| !held());
}
