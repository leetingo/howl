//! End to end: a local Howl server and two `howl-client` CLI processes.
//! One sets an avatar and posts a picture; the other sees both and opens
//! the picture; an image over `MAX_PIXELS` goes as a file, and an empty
//! file says why it went nowhere.

use crate::common::cli::{Cli, serve};
use crate::common::photo;
use howl_client::Hash;

/// The hash after `word` in a line the CLI printed, and the file after
/// it once ready.
fn after(line: &str, word: &str) -> (Hash, Option<String>) {
    let rest = line.split_once(word).unwrap().1;
    let mut parts = rest.split_whitespace();
    let hash = Hash::parse(parts.next().unwrap()).unwrap();
    let path = match parts.next() {
        Some("ready") => Some(parts.next().unwrap().trim_end_matches([',', ']']).into()),
        _ => None,
    };
    (hash, path)
}

#[test]
fn two_cli_clients_share_an_avatar_and_a_picture() {
    let dir = tempfile::tempdir().unwrap();
    let (_rt, admin) = serve(dir.path());
    let spawn = |name: &str, invite: &str| {
        let config = dir.path().join(name);
        Cli::spawn(&[
            "--config",
            config.to_str().unwrap(),
            "--name",
            name,
            "--invite",
            invite,
        ])
    };
    let file = |name: &str, bytes: &[u8]| {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let face = file("face.jpg", &photo(600, 400, 0));
    let shot = file("shot.jpg", &photo(3000, 2000, 0));
    let mut big = photo(16, 16, 0);
    let sof = big.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    big[sof + 5..sof + 9].copy_from_slice(&[0x13, 0x89, 0x27, 0x10]);
    let big = file("big.jpg", &big);
    let empty = file("empty.jpg", b"");

    let mut ann = spawn("Ann", &admin.link());
    ann.wait_for("Ann online", |l| l == "Online");
    ann.send("/invite");
    let invite = ann.wait_for("an invite", |l| l.starts_with("invite: "));
    let invite = invite.strip_prefix("invite: ").unwrap();
    let mut bob = spawn("Bob", invite);
    bob.wait_for("Bob online", |l| l == "Online");

    ann.send(&format!("/avatar {face}"));
    let line = ann.wait_for("Ann's avatar", |l| {
        l.starts_with("avatar: ") && l.contains(" ready ")
    });
    let (avatar, path) = after(&line, "avatar: ");
    assert_eq!(Hash::of(&std::fs::read(path.unwrap()).unwrap()), avatar);
    bob.wait_for("Bob sees it", |l| {
        l.starts_with("Ann (") && l.contains(&format!("avatar {avatar} ready "))
    });

    ann.send(&format!("/attach {shot}"));
    let line = bob.wait_for("the picture", |l| {
        l.starts_with("Ann (Sent):  [image 2048x1365 thumb ") && l.contains(" ready ")
    });
    let (full, path) = after(&line, " full ");
    assert_eq!(path, None, "fetched only once opened");
    bob.send(&format!("/open-image {full}"));
    let line = bob.wait_for("the full picture", |l| {
        l.contains(&format!("full {full} ready "))
    });
    let bytes = std::fs::read(after(&line, " full ").1.unwrap()).unwrap();
    assert_eq!(Hash::of(&bytes), full);

    ann.send(&format!("/attach {big}"));
    bob.wait_for("the file", |l| {
        l.starts_with("Ann (Sent):  [file \"big.jpg\" ")
    });
    ann.send(&format!("/attach {empty}"));
    ann.wait_for("the reason", |l| l == "not sent: EmptyFile");
    ann.send("hello");
    bob.wait_for("the next message, and none before it", |l| {
        assert!(!l.contains("empty.jpg"), "{l}");
        l.starts_with("Ann (Sent): hello")
    });
    ann.send("/quit");
}
