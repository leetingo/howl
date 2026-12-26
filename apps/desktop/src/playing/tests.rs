use std::path::PathBuf;

use super::fixture::{DOTA, jpeg, v41};
use super::*;

fn info(kind: &str) -> AppInfo {
    AppInfo {
        kind: kind.into(),
        name: "Dota 2".into(),
        name_zh: Some("刀塔 2".into()),
    }
}

/// Only a game or a demo that Steam itself runs, by its process, its mark
/// and its data, shows.
#[test]
fn only_a_game_steam_vouches_for_is_played() {
    let steam = Steam {
        alive: true,
        running_app: 570,
        app_flag: true,
        dir: PathBuf::new(),
    };
    let emulator = Steam {
        app_flag: false,
        ..steam.clone()
    };
    let shortcut = Steam {
        running_app: 1 << 31 | 570,
        ..steam.clone()
    };
    let died = Steam {
        alive: false,
        ..steam.clone()
    };
    let nothing = Steam {
        running_app: 0,
        ..steam.clone()
    };
    for (what, steam, info, plays) in [
        ("a game", &steam, Some(info("game")), true),
        ("a game in capitals", &steam, Some(info("Game")), true),
        ("a demo", &steam, Some(info("Demo")), true),
        ("a tool", &steam, Some(info("Tool")), false),
        ("an application", &steam, Some(info("Application")), false),
        ("another type", &steam, Some(info("Music")), false),
        ("an unknown type", &steam, None, false),
        ("an emulator", &emulator, Some(info("game")), false),
        ("a shortcut", &shortcut, Some(info("game")), false),
        (
            "flags of a Steam that died",
            &died,
            Some(info("game")),
            false,
        ),
        ("no app", &nothing, Some(info("game")), false),
    ] {
        let game = Game::new(570, "Dota 2", Some("刀塔 2")).filter(|_| plays);
        assert_eq!(playing(steam, info.as_ref()), game, "{what}");
    }
}

/// Steam's files are read until they tell of the game, and not again while
/// it runs.
#[test]
fn a_game_is_looked_up_until_steams_data_tells_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("appcache");
    std::fs::create_dir_all(&cache).unwrap();
    let steam = Steam {
        alive: true,
        running_app: 570,
        app_flag: true,
        dir: dir.path().into(),
    };
    let mut finder = Finder::default();
    assert_eq!(finder.game(&steam), None, "Steam has no data of it");
    let file = v41(&[DOTA]);
    std::fs::write(cache.join("appinfo.vdf"), &file[..file.len() / 2]).unwrap();
    assert_eq!(finder.game(&steam), None, "Steam is writing it");
    std::fs::write(cache.join("appinfo.vdf"), &file).unwrap();
    let game = Game::new(570, "Dota 2", Some("刀塔 2"));
    assert_eq!(finder.game(&steam), game, "written");
    std::fs::remove_file(cache.join("appinfo.vdf")).unwrap();
    assert_eq!(finder.game(&steam), game, "kept while it runs");
    assert_eq!(finder.game(&Steam::default()), None, "the game ended");
    assert_eq!(finder.game(&steam), None, "looked up again");
}

/// The game is told of before its pictures are read, then with them, and
/// they are read once for each time it starts.
#[test]
fn a_games_pictures_follow_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("appcache");
    let art = cache.join("librarycache/570");
    std::fs::create_dir_all(&art).unwrap();
    std::fs::write(cache.join("appinfo.vdf"), v41(&[DOTA])).unwrap();
    std::fs::write(art.join("header.jpg"), jpeg(460, 215)).unwrap();
    let steam = Steam {
        alive: true,
        running_app: 570,
        app_flag: true,
        dir: dir.path().into(),
    };
    let mut finder = Finder::default();
    let named = Game::new(570, "Dota 2", Some("刀塔 2"));
    assert_eq!(finder.game(&steam), named);
    assert!(finder.lacks_art());
    finder.read_art(&steam);
    let game = finder.game(&steam).unwrap();
    assert_eq!(game.wide.as_deref(), Some(&jpeg(460, 215)[..]));
    assert_eq!(game.icon, None);
    assert!(
        !finder.lacks_art(),
        "a missing icon is not looked for again"
    );
    finder.game(&Steam::default());
    assert_eq!(finder.game(&steam), named, "started again");
    assert!(finder.lacks_art());
}
