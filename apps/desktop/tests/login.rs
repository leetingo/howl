//! 开机时启动 in 通用 shows the system's login item each time the page
//! shows, and changes it. A change the system takes but leaves off waits
//! for the user in the system's settings, which the page opens; one the
//! system refuses says so. A launch at login opens no window: the app runs
//! in the menu bar or the tray, in its call, until asked to show it.
//! Drives `flows::LAUNCH_AT_LOGIN`.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use howl_desktop::Config;
use nsh_core::Checked;
use nsh_core::desktop::{LoginItemBackend, LoginItemStatus};
use nsh_core::platform::Os;
use nsh_testing::Headless;
use support::drive::{Driver, WAIT, engine, named, to_front, until, until_step};
use support::tray::Icon;
use support::{Peer, server};

/// The system's login item: it keeps what the app sets, or with
/// `approval` leaves a registration waiting for the user.
#[derive(Default)]
struct Fake {
    status: Mutex<Option<LoginItemStatus>>,
    approval: bool,
    sets: Mutex<Vec<bool>>,
}

impl LoginItemBackend for Fake {
    fn status(&self) -> std::io::Result<LoginItemStatus> {
        Ok(self
            .status
            .lock()
            .unwrap()
            .unwrap_or(LoginItemStatus::Disabled))
    }

    fn set(&self, enabled: bool) -> std::io::Result<LoginItemStatus> {
        self.sets.lock().unwrap().push(enabled);
        let now = match (enabled, self.approval) {
            (true, true) => LoginItemStatus::RequiresApproval,
            (true, false) => LoginItemStatus::Enabled,
            (false, _) => LoginItemStatus::Disabled,
        };
        *self.status.lock().unwrap() = Some(now);
        Ok(now)
    }
}

fn open(os: Os, mut config: Config, item: Option<Arc<Fake>>) -> Driver {
    config.host.login_mark = Some(|| {
        MARKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    });
    let mut engine = engine(os, config);
    engine.login_item = item.map(|i| i as Arc<dyn LoginItemBackend>);
    Driver::launch(engine)
}

fn config(dir: &std::path::Path) -> Config {
    let (addr, key) = server();
    support::config(dir, addr, key, Some(support::invite(addr)))
}

/// 通用 in settings, opened from the dock.
fn general(app: &mut Headless) {
    app.wait_for_within("id:settings", WAIT).unwrap();
    app.press("id:settings").unwrap();
    app.wait_for_within("role:tab[通用]", WAIT).unwrap();
    app.press("role:tab[通用]").unwrap();
}

fn switch(app: &Headless) -> Option<Checked> {
    named(app, "开机时启动").and_then(|n| n.checked)
}

#[test]
fn the_switch_shows_and_changes_the_login_item() {
    support::drives(&[howl_ui::flows::LAUNCH_AT_LOGIN]);
    let _one = TURNING_ON.lock().unwrap_or_else(|e| e.into_inner());
    let dirs = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake {
        status: Mutex::new(Some(LoginItemStatus::Enabled)),
        ..Fake::default()
    });
    let mut app = open(Os::MacOs, config(dirs.path()), Some(fake.clone()));
    general(&mut app);
    until(&mut app, "on, as the system has it", |a| {
        switch(a) == Some(Checked::True)
    });
    app.press("role:switch[开机时启动]").unwrap();
    until(&mut app, "off", |a| switch(a) == Some(Checked::False));
    // The user turns it on in the system's settings: the page reads it
    // again as it shows.
    *fake.status.lock().unwrap() = Some(LoginItemStatus::Enabled);
    app.press("role:tab[外观]").unwrap();
    app.press("role:tab[通用]").unwrap();
    until(&mut app, "on again", |a| switch(a) == Some(Checked::True));
    app.press("role:switch[开机时启动]").unwrap();
    until(&mut app, "off again", |a| switch(a) == Some(Checked::False));
    app.press("role:switch[开机时启动]").unwrap();
    until(&mut app, "on", |a| switch(a) == Some(Checked::True));
    assert_eq!(*fake.sets.lock().unwrap(), [false, false, true]);
    assert!(named(&app, "请在系统设置中允许 Howl 开机时启动").is_none());
}

static MARKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Held by each test that turns the item on, so the marks count one.
static TURNING_ON: Mutex<()> = Mutex::new(());

fn marked() -> usize {
    MARKS.load(std::sync::atomic::Ordering::Relaxed)
}

/// A login item waiting for approval is written and marked as a launch
/// at login, so once the user approves it, it starts with no window. Back
/// in front after that, the page shows it on and asks for nothing.
#[test]
fn a_login_item_waiting_for_approval_opens_the_system_settings() {
    let _one = TURNING_ON.lock().unwrap_or_else(|e| e.into_inner());
    for (os, url) in [
        (
            Os::MacOs,
            "x-apple.systempreferences:com.apple.LoginItems-Settings.extension",
        ),
        (Os::Windows, "ms-settings:startupapps"),
    ] {
        let dirs = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake {
            approval: true,
            ..Fake::default()
        });
        let mut app = open(os, config(dirs.path()), Some(fake.clone()));
        general(&mut app);
        until(&mut app, "off", |a| switch(a) == Some(Checked::False));
        let before = marked();
        app.press("role:switch[开机时启动]").unwrap();
        until(&mut app, "the line", |a| {
            named(a, "请在系统设置中允许 Howl 开机时启动").is_some()
        });
        assert_eq!(marked(), before + 1, "{os:?}: marked");
        assert_eq!(
            switch(&app),
            Some(Checked::False),
            "{os:?}: off until approved"
        );
        app.press("id:login-items").unwrap();
        until(&mut app, "the system's settings", |a| {
            a.screen().opened_urls().iter().any(|u| u == url)
        });

        to_front(&mut app, false);
        *fake.status.lock().unwrap() = Some(LoginItemStatus::Enabled);
        to_front(&mut app, true);
        until(&mut app, "on, with no line", |a| {
            switch(a) == Some(Checked::True)
                && named(a, "请在系统设置中允许 Howl 开机时启动").is_none()
        });
    }
}

#[test]
fn a_run_without_a_login_item_says_it_cannot_change_it() {
    let dirs = tempfile::tempdir().unwrap();
    let mut app = open(Os::MacOs, config(dirs.path()), None);
    general(&mut app);
    until(&mut app, "off", |a| switch(a) == Some(Checked::False));
    app.press("role:switch[开机时启动]").unwrap();
    until(&mut app, "the failure", |a| {
        named(a, "无法更改开机时启动").is_some() && switch(a) == Some(Checked::False)
    });
}

#[test]
fn a_launch_at_login_runs_with_no_window_until_asked() {
    let (addr, key) = server();
    let dirs = tempfile::tempdir().unwrap();
    let peer = Peer::join(&dirs.path().join("peer"), addr, key, "小周", 0, false);
    for (os, dir) in [(Os::MacOs, "mac"), (Os::Windows, "win")] {
        let config = Config {
            at_login: Box::pin(std::future::ready(true)),
            ..support::config(
                dirs.path().join(dir),
                addr,
                key,
                Some(support::invite(addr)),
            )
        };
        let mut app = open(os, config, None);
        let icon = Icon::watch(&mut app);
        until(&mut app, "in the call, in the menu", |_| {
            icon.labels().first().map(String::as_str) == Some("大厅 · 杭州")
        });
        assert!(peer.sees_muted("林舟").is_some(), "{os:?}");
        assert!(app.window_ids().unwrap().is_empty(), "{os:?}: no window");
        assert!(!app.quit(), "{os:?}");
        icon.choose(&mut app, "打开 Howl");
        until_step(&mut app, "the window", |a| {
            a.window_ids().unwrap().iter().any(|w| w == "main")
        });
        until(&mut app, "the call in it", |a| {
            named(a, "离开语音").is_some()
        });
    }
}

/// macOS says how it opened the app only after the app started.
#[test]
fn the_window_waits_for_how_the_app_was_opened() {
    for (at_login, dir) in [(false, "by hand"), (true, "at login")] {
        let dirs = tempfile::tempdir().unwrap();
        let (say, said) = tokio::sync::oneshot::channel();
        let config = Config {
            at_login: Box::pin(async move { said.await.unwrap() }),
            ..support::first_launch(dirs.path().join(dir))
        };
        let mut app = open(Os::MacOs, config, None);
        let icon = Icon::watch(&mut app);
        until(&mut app, "in the menu", |_| !icon.labels().is_empty());
        assert!(app.window_ids().unwrap().is_empty(), "{dir}: too early");
        say.send(at_login).unwrap();
        if at_login {
            for _ in 0..5 {
                app.wait(Duration::from_millis(50)).unwrap();
                assert!(app.window_ids().unwrap().is_empty(), "{dir}");
            }
        } else {
            until_step(&mut app, "the window", |a| {
                a.window_ids().unwrap().iter().any(|w| w == "main")
            });
        }
    }
}
