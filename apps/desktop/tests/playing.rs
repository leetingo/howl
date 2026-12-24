//! 正在玩, from Steam's files on this device to what another member sees:
//! nothing while 显示正在玩的游戏 is off, as it starts, the game once the
//! user turns it on, and none as the game ends or they turn it off. 个人资料
//! has the switch only where the device can read the game, which holds for
//! the whole process, so this binary holds this one test.

mod support;

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use howl_desktop::Steam;
use howl_ui::core::Game;
use nsh_core::Checked;
use nsh_core::platform::Os;
use nsh_testing::Headless;
use support::drive::{named, start_on, until};
use support::steam::{DOTA, v41};
use support::{Peer, server};

const SWITCH: &str = "role:switch[显示正在玩的游戏]";

fn shares(app: &Headless) -> Option<Checked> {
    named(app, "显示正在玩的游戏").and_then(|n| n.checked)
}

static STEAM: Mutex<Option<Steam>> = Mutex::new(None);
static READS: AtomicUsize = AtomicUsize::new(0);

fn runs(app: u32, dir: PathBuf) {
    *STEAM.lock().unwrap() = Some(Steam {
        alive: true,
        running_app: app,
        app_flag: app != 0,
        dir,
    });
}

#[test]
fn a_game_shows_to_others_only_while_shared() {
    assert!(!howl_desktop::reads_games());
    howl_desktop::use_steam(|| {
        READS.fetch_add(1, Ordering::SeqCst);
        STEAM.lock().unwrap().clone().unwrap()
    });
    assert!(howl_desktop::reads_games());
    let dirs = tempfile::tempdir().unwrap();
    let steam = dirs.path().join("steam");
    std::fs::create_dir_all(steam.join("appcache")).unwrap();
    std::fs::write(steam.join("appcache/appinfo.vdf"), v41(&[DOTA])).unwrap();
    runs(570, steam.clone());

    let (addr, key) = server();
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "小周", 0, false);
    let config = support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(support::invite(addr)),
    );
    let mut app = start_on(Os::Windows, config);
    until(&mut app, "online", |_| peer.sees_name("林舟"));
    app.wait_id("id:settings");
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[个人资料]");
    app.press("role:tab[个人资料]").unwrap();
    app.wait_id(SWITCH);
    assert_eq!(shares(&app), Some(Checked::False), "off by default");
    assert!(app.has_text("所有服务器的成员都能看到。仅支持 Steam 游戏。"));
    assert_eq!(READS.load(Ordering::SeqCst), 0, "not shared, not read");

    let dota = Game::new(570, "Dota 2", Some("刀塔 2"));
    app.press(SWITCH).unwrap();
    until(&mut app, "the game", |a| {
        peer.sees_playing("林舟") == dota && shares(a) == Some(Checked::True)
    });
    runs(0, steam.clone());
    until(&mut app, "the game's end", |_| {
        peer.sees_playing("林舟").is_none()
    });
    runs(570, steam);
    until(&mut app, "the game again", |_| {
        peer.sees_playing("林舟") == dota
    });
    app.press(SWITCH).unwrap();
    until(&mut app, "no game", |a| {
        peer.sees_playing("林舟").is_none() && shares(a) == Some(Checked::False)
    });
}
