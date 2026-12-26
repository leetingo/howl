use std::time::{Duration, SystemTime};

use super::super::fixture::jpeg;
use super::*;

const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
const OTHER: &str = "89abcdef0123456789abcdef0123456789abcdef";

/// The pictures of app 570 where its folder holds these files, each written
/// a second after the one before.
fn found(files: &[(&str, &[u8])]) -> [Option<Vec<u8>>; 2] {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("appcache/librarycache/570");
    for (i, (name, bytes)) in (0..).zip(files) {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        let written = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i);
        let file = File::options().write(true).open(&path).unwrap();
        file.set_modified(written).unwrap();
    }
    let art = look_up(dir.path(), 570);
    [art.icon, art.wide].map(|p| p.map(|p| p.to_vec()))
}

/// Every place Steam puts the two pictures in, and which one wins.
#[test]
fn each_layout_of_steams_cache_gives_its_pictures() {
    let (icon, wide) = (jpeg(32, 32), jpeg(460, 215));
    let store = [jpeg(460, 215), vec![0]].concat();
    let icon_name = format!("{HASH}.jpg");
    let (nested, other) = (format!("{HASH}/header.jpg"), format!("{OTHER}/header.jpg"));
    let nested_library = format!("{HASH}/library_header.jpg");
    let (icon, wide, store) = (&icon[..], &wide[..], &store[..]);
    let some = |p: &[u8]| Some(p.to_vec());
    for (what, files, want) in [
        ("no folder", vec![], [None, None]),
        (
            "both in the folder",
            vec![(&icon_name[..], icon), ("header.jpg", wide)],
            [some(icon), some(wide)],
        ),
        (
            "the wide one a level down",
            vec![(&icon_name, icon), (&nested, wide)],
            [some(icon), some(wide)],
        ),
        ("no icon", vec![(&nested, wide)], [None, some(wide)]),
        ("no wide one", vec![(&icon_name, icon)], [some(icon), None]),
        (
            "the library's own over the store's",
            vec![(&nested_library, wide), ("header.jpg", store)],
            [None, some(wide)],
        ),
        (
            "the store's where the library's is damaged",
            vec![("header.jpg", store), (&nested_library, b"half")],
            [None, some(store)],
        ),
        (
            "the newer of two",
            vec![(&nested, wide), (&other, store)],
            [None, some(store)],
        ),
    ] {
        assert_eq!(found(&files), want, "{what}");
    }
}

/// What is no icon or no wide picture gives none, by its name, its size or
/// what its headers say.
#[test]
fn a_file_that_does_not_fit_is_no_picture() {
    let large = [jpeg(32, 32), vec![0; 291 << 10]].concat();
    let huge = [jpeg(460, 215), vec![0; 1 << 20]].concat();
    let name = format!("{HASH}.jpg");
    let short = format!("{}.jpg", &HASH[..39]);
    let not_hex = format!("{}g.jpg", &HASH[..39]);
    for (what, file, bytes) in [
        ("a large file by an icon's name", &name[..], large),
        ("a poster by an icon's name", &name, jpeg(600, 900)),
        ("a wide picture by an icon's name", &name, jpeg(460, 215)),
        ("a large square by an icon's name", &name, jpeg(256, 256)),
        ("an icon by a short name", &short, jpeg(32, 32)),
        ("an icon by another name", &not_hex, jpeg(32, 32)),
        ("an empty icon", &name, vec![]),
        ("half an icon", &name, jpeg(32, 32)[..100].to_vec()),
        ("a PNG", &name, b"\x89PNG\r\n\x1a\n".to_vec()),
        ("a huge header", "header.jpg", huge),
        ("a poster as the header", "header.jpg", jpeg(600, 900)),
        ("a tiny header", "header.jpg", jpeg(46, 21)),
        ("a vast header", "header.jpg", jpeg(46_000, 21_500)),
        ("a header two levels down", "a/b/header.jpg", jpeg(460, 215)),
    ] {
        assert_eq!(found(&[(file, &bytes)]), [None, None], "{what}");
    }
}

/// A folder where a picture belongs, or a file where the folder does, is no
/// error.
#[test]
fn a_cache_of_another_shape_gives_nothing() {
    assert_eq!(found(&[("header.jpg/a", b"")]), [None, None]);
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("appcache/librarycache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("570"), jpeg(460, 215)).unwrap();
    let art = look_up(dir.path(), 570);
    assert!(art.icon.is_none() && art.wide.is_none());
}
