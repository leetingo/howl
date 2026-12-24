//! One run of the plugin's program: a task writes its stdin from a
//! bounded queue, one reads its stdout into actions, one passes its
//! stderr on to the runner's, and one waits for it to end, or kills it
//! once its stdin takes no more. The runner never waits on them. Only the
//! stdout reader waits on the runner, which takes an action when it can
//! send one: so a plugin that writes faster than the server reads waits
//! on its own stdout, and no action is lost.

use std::io;
use std::path::{Path, PathBuf, is_separator};
use std::process::Stdio;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::manifest::Manifest;

/// The lines the runner holds for a plugin that does not read them. One
/// more means the plugin hangs.
pub const QUEUE: usize = 256;
/// The longest line either way: a `say` of `MAX_CHAT_CHARS` characters
/// with its mentions takes well under it.
pub const MAX_LINE: usize = 64 * 1024;

/// Where every run of the plugin sends what it says and how it ended,
/// each tagged with its run's number.
#[derive(Clone)]
pub struct Outputs {
    /// Bounded, so that a plugin that writes faster than the server reads
    /// waits on its own stdout.
    pub lines: mpsc::Sender<(u64, String)>,
    pub exits: mpsc::UnboundedSender<(u64, String)>,
}

/// A running plugin. Dropping it kills the program.
pub struct Plugin {
    pub run: u64,
    pub started: Instant,
    lines: mpsc::Sender<String>,
    _kill: oneshot::Sender<()>,
}

pub enum Push {
    Queued,
    /// The plugin left `QUEUE` lines unread.
    Full,
    /// The program has ended or closed its stdin, and its exit is on the
    /// way.
    Ended,
}

impl Plugin {
    /// Starts `manifest.run` in `dir` as run number `run`, its tasks in
    /// `tasks`.
    pub fn start(
        manifest: &Manifest,
        dir: &Path,
        run: u64,
        out: &Outputs,
        trace: bool,
        tasks: &mut JoinSet<()>,
    ) -> io::Result<Self> {
        let mut child = Command::new(program(&manifest.run[0], dir)?)
            .args(&manifest.run[1..])
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // As a backstop for a runner that ends without dropping its
            // `Plugin`.
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let stderr = BufReader::new(child.stderr.take().unwrap());
        let (lines, mut queued) = mpsc::channel::<String>(QUEUE);
        // Dropped when the writer ends, so the waiter learns of it.
        let (writing, stdin_gone) = oneshot::channel::<()>();
        tasks.spawn(async move {
            let _writing = writing;
            while let Some(mut line) = queued.recv().await {
                if trace {
                    log!("-> {line}");
                }
                line.push('\n');
                if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        let actions = out.lines.clone();
        tasks.spawn(read_lines(stdout, move |line| {
            let actions = actions.clone();
            async move {
                match String::from_utf8(line) {
                    Ok(line) => actions.send((run, line)).await.is_ok(),
                    Err(_) => {
                        log!("howl-bot: skipped a plugin line not in UTF-8");
                        true
                    }
                }
            }
        }));
        // Lossy, as a program may log in the encoding of its locale, and
        // the rest of the line still says what went wrong.
        tasks.spawn(read_lines(stderr, |line| async move {
            log!("plugin: {}", String::from_utf8_lossy(&line));
            true
        }));
        let (kill, killed) = oneshot::channel::<()>();
        let exits = out.exits.clone();
        tasks.spawn(async move {
            let why = tokio::select! {
                status = child.wait() => match status {
                    Ok(s) => s.to_string(),
                    Err(e) => e.to_string(),
                },
                _ = killed => {
                    let _ = child.kill().await;
                    "killed".into()
                }
                // A plugin that closed its stdin and runs on would never
                // hear another event.
                _ = stdin_gone => match child.try_wait() {
                    Ok(Some(s)) => s.to_string(),
                    _ => {
                        let _ = child.kill().await;
                        "it closed its stdin, so the runner killed it".into()
                    }
                },
            };
            let _ = exits.send((run, why));
        });
        Ok(Self {
            run,
            started: Instant::now(),
            lines,
            _kill: kill,
        })
    }

    /// Queues `line` for the plugin's stdin without waiting.
    pub fn push(&self, line: String) -> Push {
        match self.lines.try_send(line) {
            Ok(()) => Push::Queued,
            Err(mpsc::error::TrySendError::Full(_)) => Push::Full,
            Err(mpsc::error::TrySendError::Closed(_)) => Push::Ended,
        }
    }
}

/// The program `run` names: a relative path from the plugin's directory
/// `dir`, which Windows would take from the runner's own, or a bare name,
/// which the OS looks up in PATH.
fn program(run: &str, dir: &Path) -> io::Result<PathBuf> {
    if run.contains(is_separator) {
        std::path::absolute(dir.join(run))
    } else {
        Ok(run.into())
    }
}

/// Passes each line of `from` to `each` until the stream ends or `each`
/// says to stop. A line longer than `MAX_LINE` is logged and skipped.
async fn read_lines<R, F, Fut>(mut from: R, mut each: F)
where
    R: AsyncBufRead + Unpin,
    F: FnMut(Vec<u8>) -> Fut,
    Fut: Future<Output = bool>,
{
    loop {
        let line = match next_line(&mut from).await {
            Ok(Some(Ok(line))) => line,
            Ok(Some(Err(TooLong))) => {
                log!("howl-bot: skipped a plugin line longer than 64 KiB");
                continue;
            }
            Ok(None) | Err(_) => return,
        };
        if !each(line).await {
            return;
        }
    }
}

/// A line longer than `MAX_LINE`.
#[derive(Debug, PartialEq)]
struct TooLong;

/// The next line without its line end, or `None` at the end. It holds at
/// most `MAX_LINE` bytes of it.
async fn next_line<R: AsyncBufRead + Unpin>(
    from: &mut R,
) -> io::Result<Option<Result<Vec<u8>, TooLong>>> {
    let mut buf = Vec::new();
    let n = (&mut *from)
        .take(MAX_LINE as u64 + 1)
        .read_until(b'\n', &mut buf)
        .await?;
    if n == 0 {
        return Ok(None);
    }
    let ended = buf.last() == Some(&b'\n');
    if !ended && buf.len() > MAX_LINE {
        loop {
            let mut rest = Vec::new();
            let n = (&mut *from)
                .take(MAX_LINE as u64)
                .read_until(b'\n', &mut rest)
                .await?;
            if n == 0 || rest.last() == Some(&b'\n') {
                break;
            }
        }
        return Ok(Some(Err(TooLong)));
    }
    if ended {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    Ok(Some(Ok(buf)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_path_starts_at_the_plugin_directory() {
        let dir = Path::new("plugins/bot");
        let here = std::env::current_dir().unwrap();
        assert_eq!(program("./bot", dir).unwrap(), here.join("plugins/bot/bot"));
        let whole = here.join("bot");
        assert_eq!(program(whole.to_str().unwrap(), dir).unwrap(), whole);
        assert_eq!(program("python3", dir).unwrap(), Path::new("python3"));
    }

    #[tokio::test]
    async fn lines_end_at_a_newline_and_long_ones_are_skipped() {
        let long = "x".repeat(MAX_LINE + 10);
        let text = format!("a\r\n{long}\nb\nlast");
        let mut from = text.as_bytes();
        let mut got = Vec::new();
        while let Some(line) = next_line(&mut from).await.unwrap() {
            got.push(line);
        }
        assert_eq!(
            got,
            [
                Ok(b"a".to_vec()),
                Err(TooLong),
                Ok(b"b".to_vec()),
                Ok(b"last".to_vec()),
            ]
        );
    }
}
