//! 软件更新 in 设置 › 通用: checks signed `latest.json`, displays the
//! offered version and update banner, downloads with SHA-256 verification,
//! and hands the verified installer to the platform hook. Drives
//! `flows::CHECK_UPDATE`.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

use crate::support::drive::{named, start, until};
use crate::support::{config, invite, server};
use howl_client::signed_manifest_bytes;
use howl_ui::update::{
    InstallOutcome, PlatformUpdater, TestSource, UpdateTarget, clear_platform_updater,
    set_platform_updater, set_test_source,
};

struct Guard;

impl Drop for Guard {
    fn drop(&mut self) {
        set_test_source(None);
        clear_platform_updater();
    }
}

#[test]
fn check_update_downloads_verifies_and_hands_to_installer() {
    crate::support::drives(&[howl_ui::flows::CHECK_UPDATE]);
    let _guard = Guard;

    let seed = [0x17u8; 32];
    let target = UpdateTarget::MacosArm64;
    let payload = b"Howl-9.9.9-verified-installer-payload".to_vec();
    let asset_name = target.asset_name("9.9.9");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let (manifest_json, pubkey) =
        signed_manifest_bytes(&seed, "9.9.9", target, &base, &payload, true);

    let asset_path = format!("/{asset_name}");
    let manifest_arc = Arc::new(manifest_json);
    let payload_arc = Arc::new(payload.clone());
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let manifest = Arc::clone(&manifest_arc);
            let asset = Arc::clone(&payload_arc);
            let asset_path = asset_path.clone();
            thread::spawn(move || {
                let mut stream = stream;
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("");
                let (status, body): (&str, &[u8]) = if path == "/latest.json" {
                    ("200 OK", &manifest)
                } else if path == asset_path {
                    ("200 OK", &asset)
                } else {
                    ("404 Not Found", b"not found")
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            });
        }
    });

    let installed: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let installed_hook = Arc::clone(&installed);
    set_test_source(Some(TestSource {
        url: format!("{base}/latest.json"),
        pubkey,
        allow_local_http: true,
    }));
    set_platform_updater(PlatformUpdater {
        target: Some(target),
        can_install: true,
        proxy: || None,
        install: Arc::new(move |path| {
            *installed_hook.lock().unwrap() = Some(path);
            Ok(InstallOutcome::HandedOff)
        }),
    });

    let (srv_addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = start(config(
        dirs.path().join("me"),
        srv_addr,
        key,
        Some(invite(srv_addr)),
    ));

    app.wait_id("id:settings");
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[通用]");
    app.press("role:tab[通用]").unwrap();
    app.wait_id("id:check-update");
    app.press("id:check-update").unwrap();

    until(&mut app, "update banner and available notice", |a| {
        a.screen().count("id:install-update").unwrap() == 1
            && a.screen().count("id:update-banner").unwrap() == 1
            && named(a, "立即更新").is_some()
    });

    app.press("id:install-update").unwrap();
    until(&mut app, "verified installer handed off", |a| {
        installed.lock().unwrap().is_some() && a.screen().count("id:check-update").unwrap() == 1
    });

    let path = installed.lock().unwrap().clone().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), payload);
}
