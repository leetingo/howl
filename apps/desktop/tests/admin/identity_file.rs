//! 个人资料's identity file: 导出身份… saves this user's key sealed with a
//! passphrase typed twice; 导入身份… opens another one and, once confirmed,
//! makes this device that user.

use crate::support::drive::{open_chat, sends, start, until};
use crate::support::{Peer, config, invite, server};
use howl_server::Keypair;
use howl_ui::strings;
use nsh_core::ImageData;
use nsh_core::picker::PickedFile;
use nsh_testing::{DialogAnswer, Headless};

fn shows(app: &Headless, line: &str) -> bool {
    app.screen().texts().contains(&line)
}

fn press(app: &mut Headless, word: &str) {
    app.press(&format!("role:button[{word}]")).unwrap();
}

fn type_in(app: &mut Headless, field: &str, text: &str) {
    let label = format!("label:{field}");
    app.clear(&label).unwrap();
    app.type_text(&label, text).unwrap();
}

/// Drives `flows::IDENTITY_FILE`.
#[test]
fn an_identity_file_exports_and_another_replaces_this_users_key() {
    crate::support::drives(&[howl_ui::flows::IDENTITY_FILE]);
    let dirs = tempfile::tempdir().unwrap();
    let key_file = dirs.path().join("me").join(howl_client::IDENTITY_FILE);
    let (addr, key) = server();
    let peer_dir = dirs.path().join("peer");
    let peer = Peer::join(&peer_dir, addr, key, "老许", 0, false);
    let mut app = start(config(
        dirs.path().join("me"),
        addr,
        key,
        Some(invite(addr)),
    ));
    app.answer_picks_myself();
    open_chat(&mut app);
    until(&mut app, "online", sends);
    let mine = on_disk(&key_file);
    app.press("id:settings").unwrap();
    app.press("role:tab[个人资料]").unwrap();
    // What an export means shows with its form.
    let notes = [strings::ONE_DEVICE_ONLINE, strings::KEEP_IDENTITY_SAFE];
    assert!(notes.iter().all(|n| !shows(&app, n.get())));

    // 导出: a passphrase too short, then two that differ, then one typed
    // twice, kept where the save dialog says.
    press(&mut app, strings::EXPORT_IDENTITY.get());
    assert!(notes.iter().all(|n| shows(&app, n.get())));
    let (pass, again) = (strings::PASSPHRASE.get(), strings::PASSPHRASE_AGAIN.get());
    type_in(&mut app, pass, "short");
    type_in(&mut app, again, "short");
    press(&mut app, strings::EXPORT.get());
    assert!(shows(&app, strings::PASSPHRASE_TOO_SHORT.get()));
    type_in(&mut app, pass, "correct horse");
    type_in(&mut app, again, "correct hors");
    press(&mut app, strings::EXPORT.get());
    assert!(shows(&app, strings::PASSPHRASE_MISMATCH.get()));
    let saved = dirs.path().join("saved.howlid");
    app.on_pick_save_path(Some(saved.clone())).unwrap();
    type_in(&mut app, again, "correct horse");
    press(&mut app, strings::EXPORT.get());
    until(&mut app, "exported", |a| {
        shows(a, strings::IDENTITY_EXPORTED.get())
    });
    let exported = std::fs::read(&saved).unwrap();
    let back = Keypair::import(&exported, b"correct horse").unwrap();
    assert_eq!(*back.public(), mine);

    // 导入: 老许's file; a wrong passphrase leaves the key, the right one
    // asks first, then replaces it, and this device logs in as 老许.
    let other = Keypair::from_private(
        std::fs::read(peer_dir.join(howl_client::IDENTITY_FILE))
            .unwrap()
            .try_into()
            .unwrap(),
    );
    let file = other.export(b"other passphrase");
    let picked = file.clone();
    app.on_pick(move |_| {
        let data = ImageData::new(picked.clone());
        vec![PickedFile::new(
            "Howl identity.howlid",
            "application/octet-stream",
            data,
        )]
    });
    press(&mut app, strings::IMPORT_IDENTITY.get());
    type_in(&mut app, pass, "wrong passphrase");
    press(&mut app, strings::IMPORT.get());
    until(&mut app, "a wrong passphrase", |a| {
        shows(a, strings::WRONG_PASSPHRASE.get())
    });
    assert_eq!(on_disk(&key_file), mine);
    app.answer_dialogs_myself();
    type_in(&mut app, pass, "other passphrase");
    press(&mut app, strings::IMPORT.get());
    until(&mut app, "the question", |a| a.pending_dialog().is_some());
    let replace = DialogAnswer::Press(strings::REPLACE_IDENTITY.get().into());
    app.answer_dialog(replace).unwrap();
    until(&mut app, "imported", |a| {
        shows(a, strings::IDENTITY_IMPORTED.get())
    });
    assert_eq!(on_disk(&key_file), *other.public());
    until(&mut app, "online again as 老许", sends);
    drop(peer);

    // The same file again changes nothing and asks nothing.
    press(&mut app, strings::IMPORT_IDENTITY.get());
    type_in(&mut app, pass, "other passphrase");
    press(&mut app, strings::IMPORT.get());
    until(&mut app, "the same identity", |a| {
        shows(a, strings::IDENTITY_SAME.get())
    });
    assert!(app.pending_dialog().is_none());
}

/// The public key of the private key at `path`.
fn on_disk(path: &std::path::Path) -> [u8; 32] {
    let private = std::fs::read(path).unwrap().try_into().unwrap();
    *Keypair::from_private(private).public()
}
