//! The `howl-client` command line, run as a process: what it refuses
//! leaves nothing behind, and what it leaves out keeps the saved setting.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use howl_client::{Invite, ServerKey, hex};
use howl_server::{Keypair, Server};

/// The exit of a run of `args` in `dir`, killed if it runs for long.
fn ended(dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_howl-client"))
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = child.wait_with_output().unwrap();
    (out.status.code(), String::from_utf8(out.stderr).unwrap())
}

/// A refused command line stops with usage's exit code before the client
/// makes its config or opens a device.
#[test]
fn a_refused_command_line_makes_no_file() {
    let key = "0".repeat(64);
    let call = [
        "--silent",
        "--server",
        "127.0.0.1:9",
        "--server-key",
        &key,
        "--config",
        "config",
    ];
    for (more, named) in [
        (
            &["--name", "n", "--watch", "--list-devices"][..],
            "'--watch'",
        ),
        (&["--name", "n", "--name", "m"], "'--name'"),
        (&["--name", ""], "'--name'"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (code, said) = ended(dir.path(), &[&call[..], more].concat());
        assert_eq!(code, Some(2), "{more:?}: {said}");
        assert!(
            said.starts_with("error: ") && said.contains(named),
            "{said}"
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "{more:?}"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let (code, said) = ended(
        dir.path(),
        &[&call[..5], &["--config", "", "--name", "n"]].concat(),
    );
    assert_eq!(code, Some(2), "{said}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// A run without --quality, --fps or --bitrate keeps the choice saved
/// before it.
#[test]
fn a_left_out_quality_keeps_the_saved_one() {
    let dir = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (addr, key, admin) = rt.block_on(async {
        let keys = Keypair::generate();
        let key = *keys.public();
        let db = dir.path().join("server.db");
        let mut server = Server::bind("127.0.0.1:0", keys, vec!["Lobby".into()], &db)
            .await
            .unwrap();
        let admin = server.admin_invite(false).unwrap().unwrap();
        let addr = server.local_addr().unwrap();
        tokio::spawn(server.run(std::future::pending()));
        (addr, key, admin)
    });
    let invite = Invite {
        addr: addr.to_string(),
        key: ServerKey(key),
        token: Some(admin),
        channel: None,
    }
    .link();
    let config = dir.path().join("ann");
    let run = |more: &[&str]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_howl-client"))
            .args(["--silent", "--name", "Ann", "--config"])
            .arg(&config)
            .args(more)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let (tx, lines) = mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        while lines
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
            != "Online"
        {}
        writeln!(child.stdin.take().unwrap(), "/quit").unwrap();
        assert!(child.wait().unwrap().success());
        let store = rusqlite::Connection::open(config.join("howl.db")).unwrap();
        let saved = "SELECT share_quality, share_fps, share_bitrate FROM setting";
        let row = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
        store
            .query_row::<(i64, i64, i64), _, _>(saved, [], row)
            .unwrap()
    };
    let chosen = ["--quality", "720p", "--fps", "30", "--bitrate", "8"];
    assert_eq!(
        run(&[&["--invite", &invite][..], &chosen].concat()),
        (720, 30, 8)
    );
    let addr = addr.to_string();
    let key = hex(&key);
    assert_eq!(
        run(&["--server", &addr, "--server-key", &key]),
        (720, 30, 8)
    );
}
