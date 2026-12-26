//! 正在玩, from Steam's files on this device to what another member sees:
//! nothing while 显示正在玩的游戏 is off, as it starts, the game with its
//! pictures once the user turns it on, and none as the game ends or they
//! turn it off.

mod support;

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use howl_desktop::Steam;
use howl_ui::core::{Img, ImgState, jpeg_dimensions};
use nsh_core::Checked;
use nsh_core::platform::Os;
use nsh_testing::Headless;
use support::drive::{named, start_on, until};
use support::steam::{DOTA, jpeg, v41};
use support::{Peer, server};

const SWITCH: &str = "role:switch[显示正在玩的游戏]";

fn shares(app: &Headless) -> Option<Checked> {
    named(app, "显示正在玩的游戏").and_then(|n| n.checked)
}

/// The sides of a picture that is ready.
fn sides(picture: Option<Img>) -> Option<(u16, u16)> {
    match picture?.state {
        ImgState::Ready(path) => jpeg_dimensions(&std::fs::read(path).unwrap()),
        ImgState::Loading | ImgState::Gone => None,
    }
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
    let dirs = tempfile::tempdir().unwrap();
    let steam = dirs.path().join("steam");
    std::fs::create_dir_all(steam.join("appcache")).unwrap();
    std::fs::write(steam.join("appcache/appinfo.vdf"), v41(&[DOTA])).unwrap();
    let art = steam.join("appcache/librarycache/570");
    let nested = art.join("89abcdef0123456789abcdef0123456789abcdef");
    std::fs::create_dir_all(&nested).unwrap();
    let icon = art.join("0123456789abcdef0123456789abcdef01234567.jpg");
    std::fs::write(icon, jpeg(32, 32)).unwrap();
    std::fs::write(nested.join("library_header.jpg"), jpeg(920, 430)).unwrap();
    runs(570, steam.clone());

    let (addr, key) = server();
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "小周", 0, false);
    let mut config = support::config(
        dirs.path().join("me"),
        addr,
        key,
        Some(support::invite(addr)),
    );
    config.host.steam = Some(|| {
        READS.fetch_add(1, Ordering::SeqCst);
        STEAM.lock().unwrap().clone().unwrap()
    });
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

    let dota = || {
        let game = peer.sees_playing("林舟");
        game.is_some_and(|g| {
            assert_eq!(
                (&g.name[..], g.name_zh.as_deref()),
                ("Dota 2", Some("刀塔 2"))
            );
            sides(g.icon) == Some((32, 32)) && sides(g.wide) == Some((460, 215))
        })
    };
    app.press(SWITCH).unwrap();
    until(&mut app, "the game", |a| {
        dota() && shares(a) == Some(Checked::True)
    });
    runs(0, steam.clone());
    until(&mut app, "the game's end", |_| {
        peer.sees_playing("林舟").is_none()
    });
    runs(570, steam);
    until(&mut app, "the game again", |_| dota());
    app.press(SWITCH).unwrap();
    until(&mut app, "no game", |a| {
        peer.sees_playing("林舟").is_none() && shares(a) == Some(Checked::False)
    });
}
