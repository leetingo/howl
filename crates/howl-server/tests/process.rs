#![cfg(unix)]
//! The server binary, run as a process.

use std::io::{BufRead, BufReader, ErrorKind, Read};
use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use howl_proto::{
    ChannelId, ClientMsg, Invite, Keypair, Open, PublicKey, SayId, ServerMsg, Token,
    load_or_create_keypair, parse_key,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Few enough that the idle connections below use them all up.
const FDS: usize = 32;

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A server on a new database, with the admin invite it printed.
fn start_server(dir: &std::path::Path) -> (Running, SocketAddr, PublicKey, Invite) {
    let (server, addr, key, invite) = start_server_with(dir, "", true);
    (server, addr, key, invite.unwrap())
}

/// Reads the admin invite only when told to, as a server with an admin
/// prints none, and the read would wait forever.
fn start_server_with(
    dir: &std::path::Path,
    flags: &str,
    invite: bool,
) -> (Running, SocketAddr, PublicKey, Option<Invite>) {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(format!(
            "umask 022 && ulimit -n {FDS} && exec \"$0\" --listen 127.0.0.1:0 --key \"$1\" --db \"$2\" {flags}"
        ))
        .arg(env!("CARGO_BIN_EXE_howl-server"))
        .arg(dir.join("server.key"))
        .arg(dir.join("server.db"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut field = |prefix: &str| {
        let line = lines.next().unwrap().unwrap();
        line.strip_prefix(prefix).unwrap().to_owned()
    };
    let addr = field("listening on ").parse().unwrap();
    let key = parse_key(&field("server key ")).unwrap();
    let invite = invite.then(|| Invite::parse(&field("admin invite ")).unwrap());
    (Running(child), addr, key, invite)
}

fn open(token: Token) -> Open {
    Open::Session {
        name: "Ann".into(),
        avatar: None,
        invite: Some(token),
        off: false,
        channel: None,
        recalled: 0,
    }
}

fn say(text: &str) -> ClientMsg {
    ClientMsg::Say {
        channel: None,
        say_id: SayId::generate(),
        text: text.into(),
        mentions: Vec::new(),
        image: None,
        file: None,
        command: None,
        reply: None,
        sticker: None,
    }
}

/// With its output lost, as on a full disk or with a pipe whose reader
/// ended, the server starts, and runs on when the disk refuses a write,
/// which it logs.
#[tokio::test]
async fn a_server_that_cannot_print_starts_and_runs_on() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    let key_file = dir.path().join("server.key");
    let key = *load_or_create_keypair(&key_file).unwrap().public();
    // Free a moment ago: the server cannot say which port it picked.
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = free.local_addr().unwrap();
    drop(free);
    let (reader, output) = std::io::pipe().unwrap();
    drop(reader);
    let child = Command::new(env!("CARGO_BIN_EXE_howl-server"))
        .args(["--listen", &addr.to_string()])
        .arg("--key")
        .arg(&key_file)
        .arg("--db")
        .arg(&db)
        .stdout(output.try_clone().unwrap())
        .stderr(output)
        .spawn()
        .unwrap();
    let mut server = Running(child);
    let stream = loop {
        match tokio::net::TcpStream::connect(addr).await {
            Ok(stream) => break stream,
            Err(_) => assert_eq!(server.0.try_wait().unwrap(), None, "the server ended"),
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let mut link = howl_proto::connect(stream, &Keypair::generate(), &key)
        .await
        .expect("the server ended as it started");
    let side = rusqlite::Connection::open(&db).unwrap();
    let invite = side
        .query_row("SELECT token FROM invite", [], |row| row.get(0))
        .map(Token)
        .unwrap();
    link.send(&open(invite)).await.unwrap();
    side.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON chat
         BEGIN SELECT RAISE(ABORT, 'disk error'); END;",
    )
    .unwrap();
    let mut answer = async |text: &str| {
        link.send(&say(text)).await.unwrap();
        loop {
            let heard = link.recv().await.expect("the server ended");
            if matches!(heard, ServerMsg::SayBusy(_) | ServerMsg::Chat { .. }) {
                break heard;
            }
        }
    };
    assert!(matches!(answer("refused").await, ServerMsg::SayBusy(_)));
    side.execute_batch("DROP TRIGGER refuse").unwrap();
    assert!(matches!(answer("kept").await, ServerMsg::Chat { .. }));
}

/// No other account on the host can read a new database, which holds every
/// message, file and open invite: not where `--db` is a link to a file not
/// made yet, nor under the umask most hosts have.
#[tokio::test]
async fn a_new_database_is_readable_by_its_own_account_alone() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let (plain, linked) = (dir.path().join("plain"), dir.path().join("linked"));
    std::fs::create_dir(&plain).unwrap();
    std::fs::create_dir_all(linked.join("data")).unwrap();
    std::os::unix::fs::symlink("data/real.db", linked.join("server.db")).unwrap();
    for (dir, db) in [(&plain, "server.db"), (&linked, "data/real.db")] {
        let (_server, addr, key, invite) = start_server(dir);
        let welcome = log_in(
            addr,
            &key,
            &Keypair::generate(),
            &open(invite.token.unwrap()),
        )
        .await;
        assert!(matches!(welcome, ServerMsg::Welcome { .. }));
        for end in ["", "-wal", "-shm"] {
            let file = dir.join(format!("{db}{end}"));
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{}", file.display());
        }
    }
}

#[tokio::test]
async fn the_server_survives_running_out_of_file_descriptors() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, addr, key, invite) = start_server(dir.path());

    let mut idle = Vec::new();
    for _ in 0..2 * FDS {
        idle.push(tokio::net::TcpStream::connect(addr).await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    // macOS drops the connection at the head of the queue when an accept
    // finds no descriptor, so the login waits until the server has let go
    // of every idle one: closed or dropped, each was taken off its queue.
    let let_go = async {
        for mut stream in idle {
            // Fails on one the server dropped already, which the read shows.
            let _ = stream.shutdown().await;
            match stream.read(&mut [0; 1]).await {
                Ok(0) => {}
                Err(e) if e.kind() == ErrorKind::ConnectionReset => {}
                other => panic!("an idle connection read {other:?}"),
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), let_go)
        .await
        .unwrap();

    let login = async {
        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut link = howl_proto::connect(stream, &Keypair::generate(), &key)
            .await
            .unwrap();
        link.send(&open(invite.token.unwrap())).await.unwrap();
        link.recv::<ServerMsg>().await.unwrap()
    };
    let answer = tokio::time::timeout(Duration::from_secs(10), login)
        .await
        .unwrap();
    assert!(matches!(answer, ServerMsg::Welcome { .. }));
}

/// A reader holds the newest chat in the WAL file past the stop, which
/// the server must report.
#[tokio::test]
async fn sigterm_stops_the_server_with_the_chat_saved_and_reports_a_reader() {
    let dir = tempfile::tempdir().unwrap();
    let (mut server, addr, key, invite) = start_server(dir.path());
    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut link = howl_proto::connect(stream, &Keypair::generate(), &key)
        .await
        .unwrap();
    link.send(&open(invite.token.unwrap())).await.unwrap();
    link.send(&say("kept")).await.unwrap();
    while !matches!(link.recv().await.unwrap(), ServerMsg::Chat { .. }) {}
    let reader = rusqlite::Connection::open(dir.path().join("server.db")).unwrap();
    reader
        .execute_batch("BEGIN; SELECT count(*) FROM chat;")
        .unwrap();

    let pid = server.0.id().to_string();
    let sent = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
    assert!(sent.success());
    assert!(
        link.recv::<ServerMsg>().await.is_err(),
        "the link outlived the server"
    );
    let mut exited = None;
    for _ in 0..1000 {
        exited = server.0.try_wait().unwrap();
        if exited.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(exited.is_some_and(|status| status.success()));
    let mut said = String::new();
    let stderr = server.0.stderr.take().unwrap();
    BufReader::new(stderr).read_to_string(&mut said).unwrap();
    assert!(said.contains("not checkpointed"), "{said}");
    drop(reader);
    let kept: i64 = rusqlite::Connection::open(dir.path().join("server.db"))
        .unwrap()
        .query_row("SELECT count(*) FROM chat WHERE text = 'kept'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(kept, 1);
}

async fn log_in(addr: SocketAddr, key: &PublicKey, me: &Keypair, open: &Open) -> ServerMsg {
    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut link = howl_proto::connect(stream, me, key).await.unwrap();
    link.send(open).await.unwrap();
    link.recv().await.unwrap()
}

/// The first admin comes from the link a new server prints, and a new
/// admin from `--admin-invite` once every admin lost their key.
#[tokio::test]
async fn the_printed_admin_invite_makes_its_user_an_admin() {
    let dir = tempfile::tempdir().unwrap();
    let (server, addr, key, invite) = start_server(dir.path());
    assert_eq!(invite.addr, addr.to_string());
    assert_eq!(invite.key.0, key);
    let ann = Keypair::generate();
    let welcome = log_in(addr, &key, &ann, &open(invite.token.unwrap())).await;
    let ServerMsg::Welcome { users, .. } = welcome else {
        panic!("no Welcome")
    };
    assert!(users.iter().any(|u| u.id.0 == *ann.public() && u.admin));
    drop(server);

    let flags = "--admin-invite --address voice.example:7000";
    let (_server, addr, key, again) = start_server_with(dir.path(), flags, true);
    let again = again.unwrap();
    assert_ne!(again.token, invite.token);
    assert_eq!(again.addr, "voice.example:7000");
    let bob = Keypair::generate();
    let welcome = log_in(addr, &key, &bob, &open(again.token.unwrap())).await;
    let ServerMsg::Welcome { users, .. } = welcome else {
        panic!("no Welcome")
    };
    assert!(users.iter().any(|u| u.id.0 == *bob.public() && u.admin));
    let used = log_in(
        addr,
        &key,
        &Keypair::generate(),
        &open(invite.token.unwrap()),
    )
    .await;
    assert_eq!(used, ServerMsg::Closed(howl_proto::CloseReason::BadInvite));
}

/// A server killed before the disk took a recall told no one of it, and
/// still has the message: it can be recalled again.
#[tokio::test]
async fn a_recall_lost_in_a_crash_was_told_to_no_one() {
    let dir = tempfile::tempdir().unwrap();
    let (server, addr, key, invite) = start_server(dir.path());
    let ann = Keypair::generate();
    let log_in = async |addr, key: &PublicKey, invite| {
        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut link = howl_proto::connect(stream, &ann, key).await.unwrap();
        let open = Open::Session {
            name: "Ann".into(),
            avatar: None,
            invite,
            off: false,
            channel: None,
            recalled: 0,
        };
        link.send(&open).await.unwrap();
        link
    };
    let mut link = log_in(addr, &key, invite.token).await;
    link.send(&say("regretted")).await.unwrap();
    let said = loop {
        if let ServerMsg::Chat { chat, .. } = link.recv().await.unwrap() {
            break chat;
        }
    };
    let recall = ClientMsg::Recall {
        channel: ChannelId(1),
        seq: said.seq,
    };
    let holder = rusqlite::Connection::open(dir.path().join("server.db")).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    link.send(&recall).await.unwrap();
    // The answer comes after the server took the recall.
    link.send(&ClientMsg::Members).await.unwrap();
    loop {
        match link.recv().await.unwrap() {
            ServerMsg::Recalled { .. } => panic!("told before the disk took it"),
            ServerMsg::Members(_) => break,
            _ => {}
        }
    }
    drop(server);
    drop(holder);

    let (_server, addr, key, _) = start_server_with(dir.path(), "", false);
    let mut link = log_in(addr, &key, None).await;
    loop {
        match link.recv().await.unwrap() {
            ServerMsg::Recalled { .. } => panic!("a recall that never landed"),
            ServerMsg::History { chats, .. } => {
                assert_eq!(chats, [said]);
                break;
            }
            _ => {}
        }
    }
    link.send(&recall).await.unwrap();
    while !matches!(link.recv().await.unwrap(), ServerMsg::Recalled { .. }) {}
}

/// `backup` copies the database of a running server, readable by this
/// account alone. The restore its help gives (stop, find the real path,
/// put the copy there, delete that path's -wal and -shm) brings back the
/// members, even after a crash left a -wal file behind, and with --db a
/// symbolic link, whose -wal file is not beside the link.
#[tokio::test]
async fn a_backup_of_a_running_server_restores_its_members() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    std::fs::create_dir(dir.path().join("data")).unwrap();
    std::os::unix::fs::symlink("data/real.db", &db).unwrap();
    let (server, addr, key, invite) = start_server(dir.path());
    let ann = Keypair::generate();
    let welcome = log_in(addr, &key, &ann, &open(invite.token.unwrap())).await;
    assert!(matches!(welcome, ServerMsg::Welcome { .. }));
    let reader = rusqlite::Connection::open(&db).unwrap();
    let members = || -> i64 {
        reader
            .query_row("SELECT count(*) FROM member", [], |row| row.get(0))
            .unwrap()
    };
    for _ in 0..1000 {
        if members() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(members(), 1);

    let copy = dir.path().join("copy.db");
    let backup = Command::new(env!("CARGO_BIN_EXE_howl-server"))
        .arg("backup")
        .arg("--db")
        .arg(&db)
        .arg(&copy)
        .output()
        .unwrap();
    assert!(
        backup.status.success(),
        "{}",
        String::from_utf8_lossy(&backup.stderr)
    );
    let mode = std::fs::metadata(&copy).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "{mode:o}");
    drop(reader);
    // SIGKILL: the server leaves its -wal file behind.
    drop(server);
    let side = |db: &std::path::Path, suffix: &str| {
        let mut path = db.to_owned().into_os_string();
        path.push(suffix);
        std::path::PathBuf::from(path)
    };
    let real = std::fs::canonicalize(&db).unwrap();
    assert!(!side(&db, "-wal").exists());
    assert!(side(&real, "-wal").exists());

    std::fs::rename(&copy, &real).unwrap();
    std::fs::remove_file(side(&real, "-wal")).unwrap();
    std::fs::remove_file(side(&real, "-shm")).unwrap();
    let (_server, addr, key, _) = start_server_with(dir.path(), "", false);
    let back = Open::Session {
        name: "Ann".into(),
        avatar: None,
        invite: None,
        off: false,
        channel: None,
        recalled: 0,
    };
    let welcome = log_in(addr, &key, &ann, &back).await;
    assert!(matches!(welcome, ServerMsg::Welcome { .. }), "{welcome:?}");
}

/// The restore steps an operator reads name the real path and the key
/// file, which the copy lacks.
#[test]
fn the_backup_help_names_the_real_path_and_the_key_file() {
    let help = Command::new(env!("CARGO_BIN_EXE_howl-server"))
        .args(["backup", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout).unwrap();
    for named in ["realpath <db>", "--key file", "-wal and -shm"] {
        assert!(help.contains(named), "{named:?} missing from:\n{help}");
    }
}

/// A command line the server refuses stops it with usage's exit code
/// before it opens or makes any file, naming the option.
#[test]
fn a_refused_command_line_makes_no_file() {
    for (args, named) in [
        (&["--bogus"][..], "'--bogus'"),
        (&["--key", "--help"], "'--key'"),
        (&["--db", ""], "'--db'"),
        (
            &["--blob-quota", "256", "--blob-quota", "0"],
            "'--blob-quota'",
        ),
        (&["backup", "--db", "", "c.db"], "'--db'"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_howl-server"))
            .current_dir(dir.path())
            .args(
                ["--listen", "127.0.0.1:0"]
                    .iter()
                    .filter(|_| args[0] != "backup"),
            )
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() > deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("{args:?} ran");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let said = String::from_utf8(out.stderr).unwrap();
        assert!(
            said.starts_with("error: ") && said.contains(named),
            "{args:?}: {said}"
        );
        assert!(out.stdout.is_empty(), "{args:?}");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "{args:?}"
        );
    }
}

/// A backup that fails says first what failed, then the path, as one line
/// of text.
#[test]
fn a_failed_backup_says_what_failed() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    let fails = |db: &std::path::Path, copy: &std::path::Path| {
        let out = Command::new(env!("CARGO_BIN_EXE_howl-server"))
            .arg("backup")
            .arg("--db")
            .arg(db)
            .arg(copy)
            .output()
            .unwrap();
        assert!(!out.status.success());
        String::from_utf8(out.stderr).unwrap()
    };
    let missing = dir.path().join("missing.db");
    let said = fails(&missing, &dir.path().join("copy.db"));
    let start = format!("cannot copy the database {}: ", missing.display());
    assert!(said.starts_with(&start), "{said}");
    assert_eq!(said.lines().count(), 1, "{said}");

    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("CREATE TABLE t (x)")
        .unwrap();
    let nowhere = dir.path().join("no folder").join("copy.db");
    let said = fails(&db, &nowhere);
    let start = format!("cannot write the copy {}: ", nowhere.display());
    assert!(said.starts_with(&start), "{said}");
    let said = fails(&db, &db);
    assert_eq!(
        said,
        format!("cannot copy to {}: it already exists\n", db.display())
    );
}

/// A backup killed during its copy leaves nothing at its target, so the
/// next try makes the copy.
#[test]
fn a_killed_backup_leaves_no_file_at_its_target() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    // About 64 MB: the copy takes long enough to be killed during it.
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TABLE t (x BLOB);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 64000)
             INSERT INTO t SELECT randomblob(1000) FROM n;",
        )
        .unwrap();
    let copy = dir.path().join("copy.db");
    let backup = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_howl-server"));
        command.arg("backup").arg("--db").arg(&db).arg(&copy);
        command
    };
    // A file beside the database has its first pages: the copy is under
    // way, whatever the file's name.
    let copying = || {
        std::fs::read_dir(dir.path()).unwrap().any(|e| {
            let e = e.unwrap();
            !e.file_name().to_string_lossy().starts_with("server.db")
                && e.metadata().is_ok_and(|m| m.len() > 0)
        })
    };

    let mut child = backup().spawn().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !copying() {
        assert!(std::time::Instant::now() < deadline, "no copy began");
        assert!(child.try_wait().unwrap().is_none(), "the copy ended first");
        std::thread::sleep(Duration::from_millis(1));
    }
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(!status.success());
    assert!(std::fs::symlink_metadata(&copy).is_err());

    let again = backup().output().unwrap();
    assert!(
        again.status.success(),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
    let rows: i64 = rusqlite::Connection::open(&copy)
        .unwrap()
        .query_row("SELECT count(*) FROM t", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 64000);
}

/// The server's resident memory in KiB, as `ps` reads it.
fn resident(server: &Running) -> u64 {
    let pid = server.0.id().to_string();
    let out = Command::new("ps").args(["-o", "rss=", "-p", &pid]).output();
    String::from_utf8(out.unwrap().stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// The bytes of a whole `MAX_FILE`, made a part at a time, so the test
/// holds no more of it than the server should.
fn parts() -> impl Iterator<Item = Vec<u8>> {
    use howl_proto::{MAX_FILE, PART};
    (0..MAX_FILE.div_ceil(PART)).map(|n| {
        let len = PART.min(MAX_FILE - n * PART);
        (0..len).map(|i| ((n * PART + i) % 251) as u8).collect()
    })
}

/// A whole `MAX_FILE` goes up to the server and back down through its
/// disk: the server's resident memory, sampled as the bytes move, grows by
/// far less than the file, as each transfer holds about one `PART`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whole_file_up_and_down_takes_little_of_the_servers_memory() {
    use howl_proto::{BlobReply, BlobReq, Hash, MAX_FILE};
    let dir = tempfile::tempdir().unwrap();
    let (server, addr, key, invite) = start_server(dir.path());
    let me = Keypair::generate();
    // A blob link serves a user online.
    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut session = howl_proto::connect(stream, &me, &key).await.unwrap();
    session.send(&open(invite.token.unwrap())).await.unwrap();
    let welcome = session.recv::<ServerMsg>().await.unwrap();
    assert!(matches!(welcome, ServerMsg::Welcome { .. }));
    let mut hashing = Hash::hashing();
    parts().for_each(|p| hashing.update(&p));
    let hash = hashing.finish();
    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut link = howl_proto::connect(stream, &me, &key).await.unwrap();
    link.send(&howl_proto::Open::Blobs).await.unwrap();
    // A file's worth of the server's memory would show past this.
    let before = resident(&server);
    let server = std::sync::Arc::new(server);
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sampler = {
        let (server, done) = (server.clone(), done.clone());
        std::thread::spawn(move || {
            let mut most = 0;
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                most = most.max(resident(&server));
                std::thread::sleep(Duration::from_millis(10));
            }
            most
        })
    };
    let size = MAX_FILE as u32;
    link.send(&BlobReq::Put { hash, size }).await.unwrap();
    for part in parts() {
        link.send(&BlobReq::Data(part)).await.unwrap();
    }
    assert_eq!(link.recv::<BlobReply>().await.unwrap(), BlobReply::Stored);
    link.send(&BlobReq::Get(hash)).await.unwrap();
    assert_eq!(
        link.recv::<BlobReply>().await.unwrap(),
        BlobReply::Found { size }
    );
    let mut got = Hash::hashing();
    let mut left = MAX_FILE;
    while left > 0 {
        let Ok(BlobReply::Data(part)) = link.recv().await else {
            panic!("no Data")
        };
        left -= part.len();
        got.update(&part);
    }
    assert_eq!(got.finish(), hash);
    drop(session);
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    let most = sampler.join().unwrap();
    let grew = most.saturating_sub(before);
    eprintln!("the server's resident memory: {before} KiB before, {most} KiB at most");
    assert!(
        grew < (MAX_FILE / 1024 / 4) as u64,
        "the server's memory grew by {grew} KiB for a file of {} KiB",
        MAX_FILE / 1024
    );
}
