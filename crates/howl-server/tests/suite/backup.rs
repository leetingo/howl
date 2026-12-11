//! Copies of the database, taken while a server holds it.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::Connection;

/// Rows in each of the writer's transactions.
const ROWS: i64 = 10;
/// Rows before the first transaction: enough that a copy takes long enough
/// for commits to land while it reads.
const FILL: i64 = ROWS * 2000;

fn chats(db: &Path) -> i64 {
    let db = Connection::open(db).unwrap();
    let check: String = db
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(check, "ok");
    db.query_row("SELECT count(*) FROM chat", [], |row| row.get(0))
        .unwrap()
}

/// Each copy taken while another connection commits opens, passes
/// SQLite's integrity check, holds whole transactions only, and holds
/// every commit made before it began, also those still in the WAL file.
#[tokio::test]
async fn a_backup_during_writes_holds_whole_transactions() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    // Holds the database open in WAL mode, as a running server does.
    let _server = crate::common::bind(&["Lobby"], &db).await;
    let commits = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let writer = thread::spawn({
        let (db, commits, stop) = (db.clone(), Arc::clone(&commits), Arc::clone(&stop));
        move || {
            let mut db = Connection::open(db).unwrap();
            db.busy_timeout(Duration::from_secs(5)).unwrap();
            let fill = format!(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {})
                 INSERT INTO chat (channel, sender, name, color, at, text, say_id)
                 SELECT 1, zeroblob(32), 'Ann', 0, i, printf('%.200c', 'x'), zeroblob(6) FROM n",
                FILL
            );
            db.execute_batch(&fill).unwrap();
            while !stop.load(Ordering::Relaxed) {
                let tx = db.transaction().unwrap();
                for at in 0..ROWS {
                    tx.execute(
                        "INSERT INTO chat (channel, sender, name, color, at, text, say_id)
                         VALUES (1, zeroblob(32), 'Ann', 0, ?1, 'hi', zeroblob(6))",
                        [at],
                    )
                    .unwrap();
                }
                tx.commit().unwrap();
                commits.fetch_add(1, Ordering::Release);
            }
        }
    });
    let next_commit = |seen: u64| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while commits.load(Ordering::Acquire) == seen {
            assert!(Instant::now() < deadline, "the writer stalled");
            thread::sleep(Duration::from_millis(1));
        }
    };

    let mut overlapped = 0;
    for i in 0..5 {
        next_commit(commits.load(Ordering::Acquire));
        let before = commits.load(Ordering::Acquire);
        let copy = dir.path().join(format!("copy{i}.db"));
        howl_server::backup(&db, &copy).unwrap();
        overlapped += u32::from(commits.load(Ordering::Acquire) > before);
        let count = chats(&copy);
        assert_eq!(count % ROWS, 0, "a copy split a transaction");
        let committed = FILL + ROWS * i64::try_from(before).unwrap();
        assert!(
            count >= committed,
            "a copy lost commits: {count} < {committed}"
        );
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
    assert!(overlapped > 0, "no commit landed while a copy was taken");
}

/// A copy never replaces a file, the database included; a failed copy
/// leaves no file behind.
#[tokio::test]
async fn a_backup_never_replaces_a_file_and_leaves_none_when_it_fails() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    let server = crate::common::bind(&["Lobby"], &db).await;
    Connection::open(&db)
        .unwrap()
        .execute(
            "INSERT INTO chat (channel, sender, name, color, at, text, say_id)
             VALUES (1, zeroblob(32), 'Ann', 0, 0, 'kept', zeroblob(6))",
            [],
        )
        .unwrap();

    let refused = howl_server::backup(&db, &db).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(chats(&db), 1);

    let copy = dir.path().join("copy.db");
    assert!(howl_server::backup(&dir.path().join("missing.db"), &copy).is_err());
    assert!(!copy.exists());

    // A stopped server's database has no -shm file for a reader to share.
    drop(server);
    howl_server::backup(&db, &copy).unwrap();
    assert_eq!(chats(&copy), 1);
}

/// Of backups racing for one new name, exactly one makes it, whole; the
/// others fail, and none leaves its partial file behind.
#[tokio::test]
async fn backups_racing_for_one_name_leave_one_whole_copy() {
    const RACERS: usize = 8;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    let _server = crate::common::bind(&["Lobby"], &db).await;
    Connection::open(&db)
        .unwrap()
        .execute_batch(&format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {FILL})
             INSERT INTO chat (channel, sender, name, color, at, text, say_id)
             SELECT 1, zeroblob(32), 'Ann', 0, i, printf('%.200c', 'x'), zeroblob(6) FROM n"
        ))
        .unwrap();
    let copy = dir.path().join("copy.db");
    let start = Arc::new(Barrier::new(RACERS));
    let racers: Vec<_> = (0..RACERS)
        .map(|_| {
            let (db, copy, start) = (db.clone(), copy.clone(), Arc::clone(&start));
            thread::spawn(move || {
                start.wait();
                howl_server::backup(&db, &copy)
            })
        })
        .collect();
    let results: Vec<_> = racers.into_iter().map(|r| r.join().unwrap()).collect();

    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    for refused in results.iter().filter_map(|r| r.as_ref().err()) {
        assert_eq!(refused.kind(), std::io::ErrorKind::AlreadyExists);
    }
    assert_eq!(chats(&copy), FILL);
    let mut left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| !name.starts_with("server.db"))
        .collect();
    left.sort();
    assert_eq!(left, ["copy.db"]);
}
