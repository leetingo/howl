//! The icon in the macOS menu bar or the Windows tray: its menu says where
//! the call is, mutes and turns the sound off as the call bar does,
//! leaves, opens the window and settings, and quits. In a call the icon is
//! a microphone, a template that follows the bar, and red as a bitmap
//! while muted or with the sound off. Out of one, macOS shows Howl's
//! template and Windows the app's own icon. On macOS a click opens the
//! menu; on Windows it opens the window. Drives `flows::TRAY_MENU`.

use crate::support::drive::{Driver, named, start_on, until, until_step};
use crate::support::tray::Icon;
use crate::support::{Peer, server};
use howl_desktop::Config;
use howl_ui::theme::Theme;
use nsh_core::platform::Os;
use nsh_testing::Headless;

fn open(os: Os, config: Config) -> Driver {
    start_on(os, config)
}

fn open_window(app: &mut Headless, id: &str) -> bool {
    app.window_ids().unwrap().iter().any(|w| w == id)
}

#[test]
fn the_icon_menu_mutes_turns_the_sound_off_opens_and_leaves() {
    crate::support::drives(&[howl_ui::flows::TRAY_MENU]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "小周", 0, false);
    for (os, dir) in [(Os::MacOs, "mac"), (Os::Windows, "win")] {
        let config = crate::support::config(
            dirs.path().join(dir),
            addr,
            key,
            Some(crate::support::invite(addr)),
        );
        let mut app = open(os, config);
        let icon = Icon::watch(&mut app);
        until(&mut app, "the call in the menu", |_| {
            icon.labels().first().map(String::as_str) == Some("大厅 · 杭州")
        });
        assert_eq!(
            icon.menu(),
            [
                ("大厅 · 杭州", false),
                ("闭麦", true),
                ("关闭声音", true),
                ("离开", true),
                ("", false),
                ("打开 Howl", true),
                ("设置…", true),
                ("", false),
                ("退出 Howl", true),
            ]
            .map(|(l, on)| (l.to_owned(), on)),
            "{os:?}"
        );
        let plain = icon.source();
        assert!(plain.is_some() && icon.bitmap().is_none(), "{os:?}");
        assert_eq!(icon.get().unwrap().click == 0, os == Os::MacOs);
        let p = Theme::Light.palette().danger;
        let red = [p.r, p.g, p.b].map(|c| (c * 255.0).round() as u8);

        icon.choose(&mut app, "闭麦");
        until(&mut app, "muted, as the call bar shows", |a| {
            named(a, "取消闭麦").is_some() && icon.labels()[1] == "取消闭麦"
        });
        until(&mut app, "the peer sees it", |_| {
            peer.sees_muted("林舟") == Some(true)
        });
        let muted = icon.bitmap().expect("the muted icon");
        assert_eq!(muted.0, red, "{os:?}");
        icon.choose(&mut app, "取消闭麦");
        until(&mut app, "unmuted", |_| {
            peer.sees_muted("林舟") == Some(false)
        });
        assert_eq!(icon.source(), plain, "{os:?}");

        icon.choose(&mut app, "关闭声音");
        until(&mut app, "the sound off, as the call bar shows", |a| {
            named(a, "打开声音").is_some() && icon.labels()[2] == "打开声音"
        });
        let off = icon.bitmap().expect("the sound off icon");
        assert!(off.0 == red && off.1 != muted.1, "{os:?}: a red speaker");
        icon.choose(&mut app, "打开声音");
        until(&mut app, "the sound on", |a| named(a, "关闭声音").is_some());

        app.press_window_close("main").unwrap();
        until(&mut app, "the window closed", |a| {
            named(a, "离开").is_none()
        });
        icon.choose(&mut app, "打开 Howl");
        until(&mut app, "the window again", |a| named(a, "离开").is_some());
        if os == Os::Windows {
            app.press_window_close("main").unwrap();
            until(&mut app, "the window closed", |a| {
                named(a, "离开").is_none()
            });
            icon.click(&mut app);
            until(&mut app, "a click opens it", |a| named(a, "离开").is_some());
        }

        icon.choose(&mut app, "设置…");
        until_step(&mut app, "settings", |a| open_window(a, "settings"));
        // Open behind the main window, settings come to the front.
        let focused = |a: &mut Headless, id| a.window_state(id).unwrap().is_some_and(|s| s.focused);
        icon.choose(&mut app, "打开 Howl");
        until_step(&mut app, "the main window in front", |a| focused(a, "main"));
        icon.choose(&mut app, "设置…");
        until_step(&mut app, "settings in front", |a| focused(a, "settings"));

        icon.choose(&mut app, "离开");
        until(&mut app, "out of the call", |_| {
            peer.sees_muted("林舟").is_none() && icon.labels()[0] == "未在通话"
        });
        assert!(!icon.labels().contains(&"离开".to_owned()), "{os:?}");
        let out = icon.source();
        match os {
            Os::MacOs => assert!(out.is_some() && out != plain && icon.bitmap().is_none()),
            _ => assert!(out.is_none()),
        }

        icon.choose(&mut app, "退出 Howl");
        until_step(&mut app, "the app quits", Headless::quit);
    }
}
