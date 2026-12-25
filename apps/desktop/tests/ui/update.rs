//! 软件更新 in 设置 › 通用: checks signed `latest.json`, displays the
//! offered version and update banner, downloads with SHA-256 verification,
//! and hands the verified installer to the platform hook. Drives
//! `flows::CHECK_UPDATE`.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use crate::support::drive::{Driver, engine, named, start, until, until_step};
use crate::support::{config, invite, server};
use howl_client::signed_manifest_bytes;
use howl_ui::update::{
    InstallOutcome, PlatformUpdater, TestSource, UpdateTarget, clear_platform_updater,
    set_platform_updater, set_test_source,
};
use nsh_core::platform::Os;
use nsh_core::time::Clock;
use nsh_testing::Headless;

/// The updater of one test at a time: its platform and source are the
/// process's.
struct Guard(#[expect(dead_code)] MutexGuard<'static, ()>);

impl Guard {
    fn new() -> Self {
        static ONE: Mutex<()> = Mutex::new(());
        Self(ONE.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        set_test_source(None);
        clear_platform_updater();
    }
}

fn serve(listener: TcpListener, answer: impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static) {
    let answer = Arc::new(answer);
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let answer = Arc::clone(&answer);
            thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("");
                let (status, body) = match answer(path) {
                    Some(body) => ("200 OK", body),
                    None => ("404 Not Found", Vec::new()),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            });
        }
    });
}

#[test]
fn check_update_downloads_verifies_and_hands_to_installer() {
    crate::support::drives(&[howl_ui::flows::CHECK_UPDATE]);
    let _guard = Guard::new();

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
    let asset = payload.clone();
    serve(listener, move |path| match path {
        "/latest.json" => Some(manifest_json.clone()),
        _ => (path == asset_path).then(|| asset.clone()),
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

/// Howl finds a release while it runs: after a check that failed, and
/// again when a newer one comes hours later.
#[test]
fn a_silent_check_comes_again() {
    let _guard = Guard::new();
    let target = UpdateTarget::MacosArm64;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let release = |version| signed_manifest_bytes(&[0x17; 32], version, target, &base, b"x", true);
    let (first, pubkey) = release("9.9.8");
    let (second, _) = release("9.9.9");

    let latest = Arc::new(Mutex::new(None));
    let asked = Arc::new(AtomicUsize::new(0));
    let (answer, count) = (Arc::clone(&latest), Arc::clone(&asked));
    serve(listener, move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        answer.lock().unwrap().clone()
    });
    set_test_source(Some(TestSource {
        url: format!("{base}/latest.json"),
        pubkey,
        allow_local_http: true,
    }));
    set_platform_updater(PlatformUpdater {
        target: Some(target),
        can_install: true,
        proxy: || None,
        install: Arc::new(|_| unreachable!("nobody installs")),
    });

    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let mut me = config(dirs.path().join("me"), addr, key, Some(invite(addr)));
    me.check_updates = true;
    let mut engine = engine(Os::MacOs, me);
    engine.clock = Clock::manual(SystemTime::now());
    let mut app = Driver::launch(engine);
    let banner = |a: &Headless| a.screen().count("id:update-banner").unwrap() == 1;

    app.fast_forward(Duration::from_secs(3)).unwrap();
    until(&mut app, "the first check", |_| {
        asked.load(Ordering::Relaxed) == 1
    });
    assert!(!banner(&app), "a failure shows nothing");
    *latest.lock().unwrap() = Some(first);
    until_step(&mut app, "a check after the failure", |a| {
        a.fast_forward(Duration::from_secs(1)).unwrap();
        banner(a)
    });

    app.press("id:banner-update-later").unwrap();
    until(&mut app, "no banner", |a| !banner(a));
    *latest.lock().unwrap() = Some(second);
    until_step(&mut app, "a check hours later", |a| {
        a.fast_forward(Duration::from_secs(60 * 60)).unwrap();
        banner(a)
    });
}

/// The app at 软件更新 with an update offered, whose installer answers
/// `installs`.
fn offered(
    dirs: &std::path::Path,
    installs: fn(PathBuf) -> Result<InstallOutcome, String>,
) -> Driver {
    let target = UpdateTarget::MacosArm64;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (manifest, pubkey) = signed_manifest_bytes(&[0x17; 32], "9.9.9", target, &base, b"x", true);
    serve(listener, move |path| match path {
        "/latest.json" => Some(manifest.clone()),
        _ => Some(b"x".to_vec()),
    });
    set_test_source(Some(TestSource {
        url: format!("{base}/latest.json"),
        pubkey,
        allow_local_http: true,
    }));
    set_platform_updater(PlatformUpdater {
        target: Some(target),
        can_install: true,
        proxy: || None,
        install: Arc::new(installs),
    });
    let (addr, key) = server();
    let mut app = start(config(dirs.join("me"), addr, key, Some(invite(addr))));
    app.wait_id("id:settings");
    app.press("id:settings").unwrap();
    app.wait_id("role:tab[通用]");
    app.press("role:tab[通用]").unwrap();
    app.wait_id("id:check-update");
    app.press("id:check-update").unwrap();
    app.wait_id("id:install-update");
    app
}

/// An installer that fails says so, and leads to the release page.
#[test]
fn a_failed_install_says_so_and_leads_to_the_release_page() {
    let _guard = Guard::new();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = offered(dirs.path(), |_| Err("the disk is full".into()));
    app.press("id:install-update").unwrap();
    until(&mut app, "the failure", |a| {
        a.screen()
            .count("text:安装更新失败，请前往发布页手动下载")
            .unwrap()
            == 1
            && a.screen().count("id:update-release-page").unwrap() == 1
            && a.screen().count("id:check-update").unwrap() == 1
    });
}

/// A package that no installer opens has not opened one.
#[test]
fn a_package_that_did_not_open_is_a_failure() {
    let _guard = Guard::new();
    let dirs = tempfile::tempdir().unwrap();
    let mut app = offered(dirs.path(), |path| Ok(InstallOutcome::OpenPath(path)));
    app.press("id:install-update").unwrap();
    until(&mut app, "the failure", |a| {
        assert_eq!(
            a.screen()
                .count("text:已打开安装程序，请按提示完成更新")
                .unwrap(),
            0,
            "nothing opened"
        );
        a.screen()
            .count("text:安装更新失败，请前往发布页手动下载")
            .unwrap()
            == 1
    });
}
