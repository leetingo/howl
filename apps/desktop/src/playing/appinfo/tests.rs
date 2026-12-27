use std::io::Cursor;

use super::*;
use crate::playing::fixture::{App, DOTA, Val, data, v40, v40_of, v41, v42, write};

const SDK: App = App {
    id: 211,
    kind: Some("Tool"),
    name: "Source SDK",
    zh: None,
};
const BLANK: App = App {
    id: 7,
    kind: None,
    name: "Unreleased",
    zh: None,
};
const APPS: [App; 3] = [SDK, DOTA, BLANK];

fn found(file: &[u8], app: u32) -> io::Result<Option<AppInfo>> {
    find(Cursor::new(file), app)
}

fn dota() -> AppInfo {
    AppInfo {
        kind: "Game".into(),
        name: "Dota 2".into(),
        name_zh: Some("刀塔 2".into()),
    }
}

/// Each version gives the app asked for, past the others, and tells an
/// app it lacks from one with no type.
#[test]
fn each_version_gives_an_apps_type_and_names() {
    for (version, file) in [(40, v40(&APPS)), (41, v41(&APPS)), (42, v42(&APPS))] {
        assert_eq!(found(&file, 570).unwrap(), Some(dota()), "{version}");
        let sdk = found(&file, 211).unwrap().unwrap();
        assert_eq!((sdk.kind.as_str(), sdk.name_zh), ("Tool", None));
        assert_eq!(found(&file, 440).unwrap(), None, "{version}: no such app");
        assert!(found(&file, 7).is_err(), "{version}: no type");
    }
}

/// A file cut anywhere before the end of what the look-up needs fails:
/// it never answers with something else.
#[test]
fn a_file_cut_short_gives_nothing() {
    for (version, file) in [(40, v40(&[DOTA])), (41, v41(&[DOTA])), (42, v42(&[DOTA]))] {
        // The end of a version 40 file is the mark after its last app,
        // which a look-up of that app never reaches.
        let whole = file.len() - if version == 40 { 4 } else { 0 };
        for len in 0..whole {
            assert!(found(&file[..len], 570).is_err(), "{version}: {len}");
        }
    }
}

/// Whatever one byte of a file becomes, a look-up ends without a panic.
#[test]
fn a_file_with_any_byte_changed_never_panics() {
    for file in [v40(&APPS), v41(&APPS), v42(&APPS)] {
        for at in 0..file.len() {
            for byte in [0, 1, 8, 0x7F, 0xFF] {
                let mut file = file.clone();
                file[at] = byte;
                for app in [570, 440] {
                    let _ = found(&file, app);
                }
            }
        }
    }
}

/// Sizes and counts past what the file holds fail, and take no memory for
/// what they claim.
#[test]
fn sizes_past_the_file_fail() {
    let set = |mut file: Vec<u8>, at: usize, n: u32| {
        file[at..at + 4].copy_from_slice(&n.to_le_bytes());
        file
    };
    let table = u64::from_le_bytes(v41(&[DOTA])[8..16].try_into().unwrap()) as usize;
    for (what, file) in [
        ("an entry", set(v40(&[DOTA]), 12, u32::MAX)),
        ("an entry within the cap", set(v40(&[DOTA]), 12, 1 << 20)),
        ("an entry with no head", set(v40(&[DOTA]), 12, 3)),
        ("the table's place", set(v41(&[DOTA]), 12, u32::MAX)),
        ("the table's count", set(v41(&[DOTA]), table, u32::MAX)),
        ("the index", set(v42(&[DOTA]), 20, u32::MAX)),
        ("the string count", set(v42(&[DOTA]), 24, u32::MAX)),
        ("the string table", set(v42(&[DOTA]), 28, u32::MAX)),
        ("the data", set(v42(&[DOTA]), 32, 1)),
        ("an app's place", set(v42(&[DOTA]), 48, u32::MAX)),
        ("an app's size", set(v42(&[DOTA]), 52, u32::MAX)),
    ] {
        assert!(found(&file, 570).is_err(), "{what}");
    }
    // The count of apps, for an app the shard lacks.
    assert!(found(&set(v42(&[DOTA]), 16, u32::MAX), 440).is_err());
}

#[test]
fn a_format_of_another_version_fails() {
    for magic in [0x0756_4427u32, 0x0756_442B, 0] {
        let mut file = v40(&[DOTA]);
        file[..4].copy_from_slice(&magic.to_le_bytes());
        assert!(found(&file, 570).is_err(), "{magic:#x}");
    }
}

/// Data nested deeper than Steam's, of another app, or with bytes after
/// its end is not this app's.
#[test]
fn data_that_does_not_hold_together_fails() {
    let mut deep = [0u8, b'a', 0].repeat(100_000);
    deep.extend([8; 100_001]);
    let mut longer = data(&DOTA, &mut None);
    longer.push(8);
    for (what, data) in [
        ("deep", deep),
        ("another app's", data(&SDK, &mut None)),
        ("longer", longer),
    ] {
        assert!(found(&v40_of(&[(570, data)]), 570).is_err(), "{what}");
    }
}

/// Steam may write a name of digits alone as a number, and a key in any
/// case.
#[test]
fn a_name_of_digits_and_a_key_in_another_case_read() {
    let common = vec![("Name", Val::Int(140)), ("TYPE", Val::Str("game"))];
    let root = vec![("appid", Val::Int(242_820)), ("Common", Val::Obj(common))];
    let mut data = Vec::new();
    write("appinfo", &Val::Obj(root), &mut None, &mut data);
    data.push(8);
    let info = found(&v40_of(&[(242_820, data)]), 242_820)
        .unwrap()
        .unwrap();
    assert_eq!((info.name.as_str(), info.kind.as_str()), ("140", "game"));
}

/// MurmurHash3's finalizer, whose value for 1 is 0x514E28B7.
#[test]
fn an_app_is_in_the_shard_its_hash_names() {
    assert_eq!((shard_of(0), shard_of(1)), (0, 0xB7));
}

/// The shard goes before the one file, which still answers for an app the
/// shard lacks; with neither, Steam knows no app.
#[test]
fn a_look_up_takes_the_shard_first_and_then_the_one_file() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(look_up(dir.path(), 570).unwrap(), None);
    let cache = dir.path().join("appcache");
    std::fs::create_dir_all(cache.join("appinfo")).unwrap();
    std::fs::write(cache.join("appinfo.vdf"), v41(&APPS)).unwrap();
    assert_eq!(look_up(dir.path(), 570).unwrap(), Some(dota()));

    let shard = cache.join(format!("appinfo/appinfo_{:02x}.vdf", shard_of(570)));
    std::fs::write(&shard, v42(&[SDK])).unwrap();
    assert_eq!(look_up(dir.path(), 570).unwrap(), Some(dota()));
    let newer = App {
        name: "Dota 3",
        ..DOTA
    };
    std::fs::write(&shard, v42(&[newer])).unwrap();
    assert_eq!(look_up(dir.path(), 570).unwrap().unwrap().name, "Dota 3");
}
