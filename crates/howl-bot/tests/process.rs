//! The howl-bot binary, run as a process: `dev` needs no other server.

use std::future::Future;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::timeout;

async fn within<T>(what: &str, step: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(15), step)
        .await
        .unwrap_or_else(|_| panic!("timed out: {what}"))
}

/// `howl-bot dev` on the plugin in `dir`, its stdin and stdout pipes that
/// the test holds.
fn dev(dir: &Path, stderr: impl Into<Stdio>) -> Child {
    Command::new(env!("CARGO_BIN_EXE_howl-bot"))
        .arg("dev")
        .arg(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(stderr)
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

/// The directory of a plugin that may say, its program and arguments `run`.
fn plugin(run: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let manifest = serde_json::json!({
        "api": 1, "name": "bot", "version": "1", "run": run, "scopes": ["chat.write"],
    });
    std::fs::write(dir.path().join("plugin.json"), manifest.to_string()).unwrap();
    dir
}

#[tokio::test]
async fn dev_ends_on_an_error_while_its_input_stays_open() {
    let dir = plugin(&["no-such-program"]);
    let mut dev = dev(dir.path(), Stdio::null());
    // `wait` closes a stdin the child still holds, which would end `dev`.
    let _typing = dev.stdin.take().unwrap();
    let status = within("dev ends", dev.wait()).await.unwrap();
    assert_eq!(status.code(), Some(1));
}

/// A plugin on a Chinese Windows logs in GBK: what reads of the line
/// shows. An action line not in UTF-8 is skipped, and the next one goes.
#[tokio::test]
async fn lines_not_in_utf8_show_in_the_log_and_skip_as_actions() {
    let dir = plugin(&[
        "python3",
        "-c",
        r#"import sys
sys.stderr.buffer.write(b'[WinError 10061] \xd3\xc9\xd3\xda\n')
sys.stdout.buffer.write(b'\xd3\n{"t":"say","channel":1,"text":"up"}\n')"#,
    ]);
    let mut dev = dev(dir.path(), Stdio::piped());
    let mut log = BufReader::new(dev.stderr.take().unwrap()).lines();
    let said = within("the plugin's log line", async {
        loop {
            let line = log.next_line().await.unwrap().expect("the log goes on");
            if let Some(said) = line.strip_prefix("plugin: ") {
                return said.to_owned();
            }
        }
    })
    .await;
    assert!(said.starts_with("[WinError 10061] "), "{said}");
    let mut shown = BufReader::new(dev.stdout.take().unwrap()).lines();
    let said = within("the plugin's message", shown.next_line()).await;
    assert_eq!(said.unwrap().as_deref(), Some("bot: up"));
}

/// A log that takes no more, as a file on a full disk, costs its lines
/// and not the bot.
#[tokio::test]
async fn a_log_that_cannot_be_written_leaves_the_bot_running() {
    let (unread, log) = std::io::pipe().unwrap();
    drop(unread);
    let dice = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/dice");
    let mut dev = dev(&dice, log);
    let mut typing = dev.stdin.take().unwrap();
    let mut shown = BufReader::new(dev.stdout.take().unwrap()).lines();
    let mut next = async || within("a line", shown.next_line()).await.unwrap();
    assert_eq!(next().await.as_deref(), Some("* 骰子 joined"));
    typing.write_all(b"/roll 3d6\n").await.unwrap();
    let said = next().await.expect("dev runs on");
    assert!(said.starts_with("骰子: @dev 3d6："), "{said}");
}
