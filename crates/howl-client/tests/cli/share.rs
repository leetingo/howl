//! End to end: a local Howl server and two `howl-client` CLI processes.
//! --share shares once the client is in the call, and --watch watches the
//! named user each time they share, also when held to H.265. A share held
//! to H.265 refuses a watcher that decodes only H.264.

use std::cell::Cell;

use crate::common::cli::{Cli, serve};
use howl_client::{Codec, DeviceVideo, Video};

#[test]
fn share_and_watch_from_the_command_line_wait_for_the_call() {
    if !DeviceVideo::new(|_, _| {}, |_| {})
        .encodes()
        .has(Codec::H264)
    {
        eprintln!("skipped: this device encodes no H.264");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (_rt, admin) = serve(dir.path());
    let config = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
    let (ann_dir, bob_dir) = (config("ann"), config("bob"));
    let admin = admin.link();
    let mut ann = Cli::spawn(&[
        "--config", &ann_dir, "--name", "Ann", "--invite", &admin, "--silent", "--share", "test",
    ]);
    ann.wait_for("Ann shares", |l| {
        l.starts_with("Ann (") && l.ends_with(", sharing")
    });
    ann.send("/invite");
    let invite = ann.wait_for("an invite", |l| l.starts_with("invite: "));
    let invite = invite.strip_prefix("invite: ").unwrap();
    let bob = Cli::spawn(&[
        "--config", &bob_dir, "--name", "Bob", "--invite", invite, "--silent", "--watch", "Ann",
        "--codec", "h265",
    ]);
    let watching = |l: &str| {
        assert!(!l.starts_with("video: "), "{l}");
        l == "watching Ann"
    };
    bob.wait_for("Bob watches Ann", watching);
    ann.send("/share off");
    bob.wait_for("the share ends", |l| l == "watching no one");
    ann.send("/share test");
    bob.wait_for("Bob watches Ann's next share", watching);
    ann.send("/quit");
}

#[test]
fn a_share_held_to_h265_refuses_a_watcher_of_h264_alone() {
    if !DeviceVideo::new(|_, _| {}, |_| {})
        .encodes()
        .has(Codec::H265)
    {
        eprintln!("skipped: this device encodes no H.265");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (_rt, admin) = serve(dir.path());
    let config = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
    let (ann_dir, bob_dir) = (config("ann"), config("bob"));
    let admin = admin.link();
    let mut ann = Cli::spawn(&[
        "--config", &ann_dir, "--name", "Ann", "--invite", &admin, "--silent", "--share", "test",
        "--codec", "h265",
    ]);
    ann.wait_for("Ann shares", |l| {
        l.starts_with("Ann (") && l.ends_with(", sharing")
    });
    ann.send("/invite");
    let invite = ann.wait_for("an invite", |l| l.starts_with("invite: "));
    let invite = invite.strip_prefix("invite: ").unwrap();
    let bob = Cli::spawn(&[
        "--config", &bob_dir, "--name", "Bob", "--invite", invite, "--silent", "--watch", "Ann",
        "--codec", "h264",
    ]);
    bob.wait_for("Bob is refused", |l| {
        assert_ne!(l, "watching Ann");
        l == "video: Unsupported"
    });
    ann.send("/quit");
}

/// A sharer who previews their own share and watches another share gets
/// pictures from both decoders at once: the preview does not stop the
/// watch.
#[test]
fn a_preview_and_a_watch_from_the_command_line_both_show_pictures() {
    if !DeviceVideo::new(|_, _| {}, |_| {})
        .encodes()
        .has(Codec::H264)
    {
        eprintln!("skipped: this device encodes no H.264");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (_rt, admin) = serve(dir.path());
    let config = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
    let (ann_dir, bob_dir) = (config("ann"), config("bob"));
    let admin = admin.link();
    let mut ann = Cli::spawn(&[
        "--config",
        &ann_dir,
        "--name",
        "Ann",
        "--invite",
        &admin,
        "--silent",
        "--share",
        "test:640x360@30",
        "--preview",
        "--watch",
        "Bob",
        "--report",
        "1",
    ]);
    ann.wait_for("Ann shares", |l| {
        l.starts_with("Ann (") && l.ends_with(", sharing")
    });
    ann.send("/invite");
    let invite = ann.wait_for("an invite", |l| l.starts_with("invite: "));
    let invite = invite.strip_prefix("invite: ").unwrap();
    let _bob = Cli::spawn(&[
        "--config",
        &bob_dir,
        "--name",
        "Bob",
        "--invite",
        invite,
        "--silent",
        "--share",
        "test:320x180@30",
    ]);
    ann.wait_for("Ann watches Bob", |l| l == "watching Bob");
    // A report line has 0 pictures until a screen's first picture.
    let (watch, preview) = (Cell::new(false), Cell::new(false));
    ann.wait_for("pictures on both screens in one report", |l| {
        let shown = |prefix: &str| {
            l.strip_prefix(prefix)
                .is_some_and(|rest| !rest.contains(" pictures 0 "))
        };
        let report = l.contains(" s, pictures ");
        watch.set(watch.get() || report && shown("video: "));
        preview.set(preview.get() || report && shown("video preview: "));
        watch.get() && preview.get()
    });
    ann.send("/quit");
}
