//! Closing the main window keeps Howl and its call running while 关闭窗口
//! 后继续在后台运行 holds, as it does until the user turns it off: the
//! Dock or a later launch opens the window again. Off, closing it ends the
//! app, on Windows and on macOS alike. However the app ends, its last
//! window closed or Quit (Command-Q) with the window still open, the core
//! ends first, so the user leaves the room rather than stay in it unseen.
//! Drives `flows::KEEP_RUNNING`.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::support::drive::{Driver, WAIT, named, point_at_picture, start_on, until};
use crate::support::video::{self, FakeVideo};
use crate::support::{Peer, server};
use howl_client::ShareSource;
use howl_desktop::Config;
use nsh_core::desktop::DesktopCommand;
use nsh_core::platform::Os;
use nsh_core::{Checked, Command};
use nsh_testing::Headless;

fn open(os: Os, config: Config) -> Driver {
    start_on(os, config)
}

/// The app is in the room, as `peer` sees it.
fn in_room(app: &mut Headless, peer: &Peer) {
    until(app, "the room", |a| named(a, "离开语音").is_some());
    until(app, "the peer sees this user", |_| {
        peer.sees_muted("林舟").is_some()
    });
}

/// The platform stops the app's engine once it quit; then `peer` sees
/// this user leave.
fn ends(app: Driver, peer: &Peer, how: &str) {
    drop(app);
    let left = Instant::now() + WAIT;
    while peer.sees_muted("林舟").is_some() {
        assert!(Instant::now() < left, "{how}: still in the room");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn open_window(app: &mut Headless, id: &str) -> bool {
    app.window_ids().unwrap().iter().any(|w| w == id)
}

#[test]
fn closing_the_window_keeps_the_call_until_the_app_quits() {
    crate::support::drives(&[howl_ui::flows::KEEP_RUNNING]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "小周", 0, false);
    let config = |dir| {
        crate::support::config(
            dirs.path().join(dir),
            addr,
            key,
            Some(crate::support::invite(addr)),
        )
    };
    for (os, dir) in [(Os::Windows, "win"), (Os::MacOs, "mac")] {
        let mut app = open(os, config(dir));
        in_room(&mut app, &peer);
        app.press_window_close("main").unwrap();
        until(&mut app, "the window closed", |a| {
            named(a, "离开语音").is_none()
        });
        assert!(!open_window(&mut app, "main"), "{os:?}: the window is gone");
        assert!(!app.quit(), "{os:?}: the app runs on");
        // The Dock on macOS, a later launch on Windows.
        app.reopen().unwrap();
        until(&mut app, "the window again, in the call", |a| {
            named(a, "离开语音").is_some()
        });
        assert!(
            peer.sees_muted("林舟").is_some(),
            "{os:?}: still in the room"
        );
        if os == Os::MacOs {
            // Command-Q, the app menu's Quit, asks nothing: the platform
            // stops the app at once.
            app.press_key("cmd+q").unwrap();
        }
        ends(app, &peer, &format!("{os:?} quit"));
    }
}

/// A watch goes on with the window closed, but only its sound: the app
/// lets go of its decoder. The picture comes back with the window, also
/// where the share was in a window of its own, which closes with the main
/// one. While that one is open, it shows the picture.
#[test]
fn a_watch_keeps_only_its_sound_while_the_window_is_closed() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let shares = FakeVideo::default();
    let source = ShareSource::Window(7);
    let dir = dirs.path().join("peer");
    let peer = Peer::sharing(&dir, addr, key, "老许", 0, shares.clone(), source);
    for (os, dir) in [(Os::Windows, "win"), (Os::MacOs, "mac")] {
        let video = FakeVideo::default();
        let mut app = open(os, video::config(&dirs.path().join(dir), addr, key, &video));
        until(&mut app, "the share", |a| {
            named(a, "观看老许的窗口").is_some()
        });
        app.press("id:tree >> role:button[观看老许的窗口]").unwrap();
        until(&mut app, "the picture", |_| video.decoded() > 0);
        for own_window in [false, true] {
            if own_window {
                point_at_picture(&mut app);
                app.press("id:pop-out").unwrap();
                until(&mut app, "its own window", |a| {
                    a.screen().count("id:popped").unwrap() == 1
                });
                let before = video.decoded();
                until(&mut app, "the picture there", |_| {
                    video.decoded() > before + 5
                });
            }
            let watches = video.watches.load(Ordering::Relaxed);
            app.press_window_close("main").unwrap();
            until(&mut app, "no decoder", |_| !video.watching());
            assert!(!open_window(&mut app, "share"), "{os:?}");
            let kept = peer.watchers() == 1 && shares.hearing() == 1;
            assert!(kept, "{os:?}: the watch and its sound go on");

            let before = video.decoded();
            app.reopen().unwrap();
            until(&mut app, "the picture again", |a| {
                video.decoded() > before + 5 && a.screen().count("id:share-view").unwrap() == 1
            });
            let again = video.watches.load(Ordering::Relaxed) - watches;
            assert_eq!(again, 1, "{os:?}: one decoder more, of the same watch");
        }
        drop(app);
        let left = Instant::now() + WAIT;
        while peer.watchers() > 0 {
            assert!(Instant::now() < left, "{os:?}: still watching");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn with_the_switch_off_closing_the_window_quits() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "小周", 0, false);
    for (os, dir) in [(Os::Windows, "win"), (Os::MacOs, "mac")] {
        let dir = dirs.path().join(dir);
        let config =
            crate::support::config(dir.clone(), addr, key, Some(crate::support::invite(addr)));
        let mut app = open(os, config);
        in_room(&mut app, &peer);
        app.press("id:settings").unwrap();
        app.wait_id("role:tab[通用]");
        app.press("role:tab[通用]").unwrap();
        let checked = |a: &Headless| named(a, "关闭窗口后继续在后台运行").and_then(|n| n.checked);
        until(&mut app, "on until turned off", |a| {
            checked(a) == Some(Checked::True)
        });
        app.press("role:switch[关闭窗口后继续在后台运行]").unwrap();
        until(&mut app, "off", |a| checked(a) == Some(Checked::False));
        let kept = std::fs::read_to_string(dir.join("keep-running")).unwrap();
        assert_eq!(kept, "off", "kept for the next launch");
        // Settings closed leave the main window the last one.
        app.press_window_close("settings").unwrap();
        assert!(!open_window(&mut app, "settings"), "{os:?}");
        assert!(!app.quit(), "{os:?}: the main window is still open");
        app.press_window_close("main").unwrap();
        assert!(app.quit(), "{os:?}: the app ends");
        ends(app, &peer, &format!("{os:?} closed"));
    }
}

/// macOS asks the app before a log out, restart or shut down, and Howl
/// answers with a quit, also from the menu bar with its window closed: a
/// request no one answers cancels what the user chose.
#[test]
fn a_log_out_on_macos_is_answered_with_a_quit() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "小周", 0, false);
    let invite = Some(crate::support::invite(addr));
    let config = crate::support::config(dirs.path().join("mac"), addr, key, invite);
    let mut app = open(Os::MacOs, config);
    in_room(&mut app, &peer);
    let asked = (app.screen().commands().iter()).any(|(_, c)| match c {
        Command::Desktop(d) => {
            matches!(&**d, DesktopCommand::SetQuitRequestOptions(o) if o.system)
        }
        _ => false,
    });
    assert!(asked, "the system's requests come to the app");
    app.press_window_close("main").unwrap();
    assert!(!app.quit(), "the app runs on");
    app.quit_request().unwrap();
    assert!(app.quit(), "the app quits");
    ends(app, &peer, "log out");
}
