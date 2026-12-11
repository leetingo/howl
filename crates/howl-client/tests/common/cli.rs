//! A `howl-client` CLI process the tests type to and read from, and a
//! local server for it.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use howl_client::{Invite, ServerKey};
use howl_server::{Keypair, Server};
use tokio::runtime::Runtime;

pub struct Cli {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
}

impl Cli {
    pub fn spawn(args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_howl-client"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn howl-client");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        Self {
            child,
            stdin,
            lines,
        }
    }

    pub fn send(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// The first line printed from now on that `holds` is true of.
    pub fn wait_for(&self, what: &str, holds: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut seen = Vec::new();
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.lines.recv_timeout(left) {
                Ok(line) if holds(&line) => return line,
                Ok(line) => seen.push(line),
                Err(_) => break,
            }
        }
        panic!("waited in vain for {what}; saw: {seen:?}");
    }
}

impl Drop for Cli {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A server with one channel, Lobby, its data in `dir`, on the runtime
/// it returns; and the invite of its first admin.
pub fn serve(dir: &Path) -> (Runtime, Invite) {
    let rt = Runtime::new().unwrap();
    let invite = rt.block_on(async {
        let keys = Keypair::generate();
        let key = ServerKey(*keys.public());
        let db = dir.join("server.db");
        let mut server = Server::bind("127.0.0.1:0", keys, vec!["Lobby".into()], &db)
            .await
            .unwrap();
        let token = server.admin_invite(false).unwrap();
        let addr = server.local_addr().unwrap().to_string();
        tokio::spawn(server.run(std::future::pending()));
        Invite {
            addr,
            key,
            token,
            channel: None,
        }
    });
    (rt, invite)
}
