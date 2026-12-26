//! The preview of this user's own share: in their card on the stage, and
//! big beside a watched share, with 统计信息 of what the share sends.

use crate::support::drive::{named, start, until};
use crate::support::video::{FakeVideo, config};
use crate::support::{Peer, server};
use howl_client::ShareSource;
use nsh_core::platform::Lifecycle;

fn count(app: &nsh_testing::Headless, id: &str) -> usize {
    app.screen().count(&format!("id:{id}")).unwrap()
}

/// While this user shares, their card shows the preview, which decodes
/// what the share sends with no one watching. A press puts it big on the
/// stage, beside the share this user watches, which goes on playing;
/// 统计信息 there names each layer and the watchers. 关闭 puts it back in
/// the card, and it goes as the share ends.
/// Drives `flows::PREVIEW`.
#[test]
fn the_preview_shows_in_the_card_and_big_beside_a_watch() {
    crate::support::drives(&[howl_ui::flows::PREVIEW]);
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let _xu = Peer::sharing(
        &dirs.path().join("xu"),
        addr,
        key,
        "老许",
        0,
        FakeVideo::default(),
        ShareSource::Screen(1),
    );
    let video = FakeVideo::default();
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "the room", |a| {
        named(a, "共享屏幕").is_some_and(|n| !n.disabled)
    });
    assert_eq!(count(&app, "preview"), 0, "no share, no preview");

    app.press("id:share").unwrap();
    app.press("id:start-share").unwrap();
    until(&mut app, "the picker", |_| video.picking());
    video.answer(Ok(Some(ShareSource::Screen(1))));
    // It waits only until the core decodes it.
    until(&mut app, "the preview in the card", |a| {
        count(a, "preview") == 1 && video.previewed() > 3 && count(a, "preview-waits") == 0
    });

    app.press("id:tree >> role:button[观看老许的屏幕]").unwrap();
    until(&mut app, "the watch", |a| {
        count(a, "share-view") == 1 && video.decoded() > 0
    });
    app.press("id:preview").unwrap();
    until(&mut app, "the preview big beside the watch", |a| {
        count(a, "preview-big") == 1 && count(a, "preview") == 0 && count(a, "share-view") == 1
    });
    let (decoded, previewed) = (video.decoded(), video.previewed());
    until(&mut app, "both pictures play", |_| {
        video.decoded() > decoded + 3 && video.previewed() > previewed + 3
    });

    app.press("id:preview-more").unwrap();
    let items: Vec<_> = (app.menu().expect("the menu").into_iter())
        .map(|e| e.label)
        .collect();
    assert_eq!(items, ["统计信息"]);
    app.choose_menu_item("统计信息").unwrap();
    until(&mut app, "what the share sends", |a| {
        named(a, "观看人数，0").is_some() && a.screen().count("id:stats").unwrap() == 2
    });

    app.press("id:preview-close").unwrap();
    until(&mut app, "the preview back in the card", |a| {
        count(a, "preview-big") == 0 && count(a, "preview") == 1
    });
    app.press("id:share").unwrap();
    app.press("id:stop-share").unwrap();
    until(&mut app, "no preview after the share", |a| {
        count(a, "preview") == 0 && named(a, "共享屏幕").is_some()
    });
}

/// The card shows this user's game at its top, and none over the preview
/// of what they share.
#[test]
fn the_preview_hides_the_game() {
    use crate::support::drive::start_on;
    use crate::support::steam::{DOTA, v41};
    use howl_desktop::Steam;
    use nsh_core::platform::Os;
    use std::path::PathBuf;
    use std::sync::OnceLock;

    static STEAM: OnceLock<PathBuf> = OnceLock::new();
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let steam = STEAM.get_or_init(|| dirs.path().join("steam"));
    std::fs::create_dir_all(steam.join("appcache")).unwrap();
    std::fs::write(steam.join("appcache/appinfo.vdf"), v41(&[DOTA])).unwrap();
    let video = FakeVideo::default();
    let mut config = config(dirs.path(), addr, key, &video);
    config.host.steam = Some(|| Steam {
        alive: true,
        running_app: DOTA.id,
        app_flag: true,
        dir: STEAM.get().unwrap().clone(),
    });
    let mut app = start_on(Os::Windows, config);
    until(&mut app, "the room", |a| {
        named(a, "共享屏幕").is_some_and(|n| !n.disabled)
    });
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[个人资料]");
    app.press("role:tab[个人资料]").unwrap();
    app.wait_id("role:switch[显示正在玩的游戏]");
    app.press("role:switch[显示正在玩的游戏]").unwrap();
    until(&mut app, "the game", |a| count(a, "card-game") == 1);

    app.press("id:share").unwrap();
    app.press("id:start-share").unwrap();
    until(&mut app, "the picker", |_| video.picking());
    video.answer(Ok(Some(ShareSource::Screen(1))));
    until(&mut app, "the preview alone in the card", |a| {
        count(a, "preview") == 1 && count(a, "card-game") == 0
    });
    app.press("id:share").unwrap();
    app.press("id:stop-share").unwrap();
    until(&mut app, "the game back", |a| {
        count(a, "preview") == 0 && count(a, "card-game") == 1
    });
}

/// The preview and 统计信息 run only while the window shows them: hidden
/// with the app, minimized or closed to the menu bar, the preview's
/// decoder stops. The preview stays big and 统计信息 on, and both come
/// back with the window.
#[test]
fn the_preview_stops_while_the_window_is_hidden_and_keeps_its_place() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let video = FakeVideo::default();
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "the room", |a| {
        named(a, "共享屏幕").is_some_and(|n| !n.disabled)
    });
    app.press("id:share").unwrap();
    app.press("id:start-share").unwrap();
    until(&mut app, "the picker", |_| video.picking());
    video.answer(Ok(Some(ShareSource::Screen(1))));
    until(&mut app, "the preview in the card", |a| {
        count(a, "preview") == 1 && video.previewing()
    });
    app.press("id:preview").unwrap();
    app.press("id:preview-more").unwrap();
    app.choose_menu_item("统计信息").unwrap();
    until(&mut app, "the preview big with its stats", |a| {
        count(a, "preview-big") == 1 && count(a, "stats") == 1
    });

    app.set_environment("the app hidden", |e| {
        e.lifecycle = Lifecycle::Background;
    })
    .unwrap();
    until(&mut app, "no preview while hidden", |_| !video.previewing());
    app.set_environment("the app shown", |e| e.lifecycle = Lifecycle::Active)
        .unwrap();
    until(&mut app, "the preview big again, with its stats", |a| {
        video.previewing() && count(a, "preview-big") == 1 && count(a, "stats") == 1
    });

    app.press_window_close("main").unwrap();
    until(&mut app, "no preview with the window closed", |_| {
        !video.previewing()
    });
}

/// 全屏 of the watched share covers the card, so the preview under it does
/// not decode, and comes back with the card.
#[test]
fn the_preview_stops_under_a_full_screen_watch() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let _xu = Peer::sharing(
        &dirs.path().join("xu"),
        addr,
        key,
        "老许",
        0,
        FakeVideo::default(),
        ShareSource::Screen(1),
    );
    let video = FakeVideo::default();
    let mut app = start(config(dirs.path(), addr, key, &video));
    until(&mut app, "the room", |a| {
        named(a, "共享屏幕").is_some_and(|n| !n.disabled)
    });
    app.press("id:share").unwrap();
    app.press("id:start-share").unwrap();
    until(&mut app, "the picker", |_| video.picking());
    video.answer(Ok(Some(ShareSource::Screen(1))));
    app.press("id:tree >> role:button[观看老许的屏幕]").unwrap();
    until(&mut app, "the watch beside the preview", |a| {
        count(a, "share-view") == 1 && count(a, "preview") == 1 && video.previewing()
    });

    app.press_key("f").unwrap();
    until(&mut app, "no preview under the picture", |a| {
        count(a, "fullscreen") == 1 && !video.previewing()
    });
    app.press_key("escape").unwrap();
    until(&mut app, "the preview back in the card", |a| {
        count(a, "fullscreen") == 0 && video.previewing()
    });
}
