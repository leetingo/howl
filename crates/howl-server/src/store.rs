//! Chat history, the members and the blobs in SQLite. One thread owns the
//! database and writes behind the hub, so a slow or failing disk delays no
//! voice and no news. An exclusive lock file beside the database file, which a symbolic
//! link leads to as well, keeps a second server off it.

use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read as _, Seek as _};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use howl_proto::{
    Ban, BanTarget, ChannelId, ChannelInfo, Chat, ChatFile, Color, DEFAULT_RELAY_BITRATE, HISTORY,
    Hash, Mention, PAGE, PART, Picture, Posted, RELAY_BITRATES, SayId, ServerInfo, Token,
    UNREAD_MENTIONS, UserId, VoiceQuality, now_ms,
};
use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use tokio::sync::{OwnedSemaphorePermit, oneshot};

use crate::index::Meta;
use crate::members::{Book, Invite, Member};
use crate::reads::Reads;

/// Chat writes waiting for the disk, the writer's own among them. When the
/// queue is full, the hub refuses new chat messages with `SayBusy` so a
/// stalled disk neither holds the hub nor lets a client show an unsaved
/// message as sent. The membership is never dropped: the newest copy of
/// the book waits in place of any older one.
pub(crate) const WRITES: usize = 1024;
/// The wait before a batch the disk refused is tried again.
const RETRY: Duration = Duration::from_secs(1);
/// The schema, in `PRAGMA user_version`, which SQLite keeps signed.
const VERSION: i32 = 1;
/// The oldest schema `open` brings up to `VERSION`.
const OLDEST: i32 = 1;
/// `STEPS[i]` brings schema `OLDEST + i` to the next. Each takes the seed
/// channels that `open` takes.
type Step = fn(&Transaction, &[String]) -> io::Result<()>;
const STEPS: [Step; (VERSION - OLDEST) as usize] = [];
/// How many copies from before a migration stay beside the database.
const KEPT_COPIES: usize = 3;

pub struct DbLock {
    _file: Option<File>,
}

/// Handle held by the hub to queue chat, the membership and every blob
/// write: the hub queues those in the order it changes its index, so the
/// disk ends as the index does.
pub struct Writes {
    shared: Arc<(Mutex<Queue>, Condvar)>,
}

/// The links' handle on the same queue, for reads: a read comes after
/// every write queued before it. The part reads that wait are two for
/// each `Get` the blob links' permits let in, and the pages as many as
/// each link's budget does.
#[derive(Clone)]
pub struct Disk {
    shared: Arc<(Mutex<Queue>, Condvar)>,
}

pub enum BlobWrite {
    Put(Put),
    /// An eviction dropped it.
    Drop(Hash),
}

pub struct Put {
    pub hash: Hash,
    /// A file of its own that holds the bytes, read from its start. A
    /// write the disk refused reads it again.
    pub bytes: File,
    pub meta: Meta,
    /// Hears once the blob is on the disk. A put the disk refuses waits
    /// for it unheard.
    pub done: oneshot::Sender<()>,
    /// One of the links' `BLOBS_IN_FLIGHT` puts, held until the bytes are
    /// on the disk: the puts that wait are as many as those let in.
    pub _held: OwnedSemaphorePermit,
}

/// A read of one part of a blob: the `n`th `PART` of its bytes.
pub struct Get {
    pub hash: Hash,
    pub n: u32,
    /// Hears the part's bytes: `None` when the database has none.
    pub found: oneshot::Sender<rusqlite::Result<Option<Vec<u8>>>>,
}

/// A read of the channel's last `PAGE` messages before `before`.
pub struct PageRead {
    pub channel: ChannelId,
    pub before: u64,
    /// Hears them, oldest first, and whether they reach the first one.
    pub found: oneshot::Sender<rusqlite::Result<(VecDeque<Chat>, bool)>>,
}

/// What waits for the disk, and what the writer takes at once. A write
/// the disk refused stays first, in order, until it lands.
#[derive(Default)]
pub struct Batch {
    pub chats: VecDeque<(ChannelId, Chat)>,
    /// The newest read mark of each member in each channel.
    pub reads: HashMap<(UserId, ChannelId), u64>,
    pub book: Option<Book>,
    /// In the order the hub changed its index.
    pub blobs: VecDeque<BlobWrite>,
    /// When a message last named each blob or a client last fetched it.
    pub used: HashMap<Hash, u64>,
    /// Read after the writes before them land or fail.
    pub gets: Vec<Get>,
    /// As `gets`.
    pub pages: Vec<PageRead>,
}

impl Batch {
    fn is_empty(&self) -> bool {
        self.chats.is_empty()
            && self.reads.is_empty()
            && self.book.is_none()
            && self.blobs.is_empty()
            && self.used.is_empty()
            && self.gets.is_empty()
            && self.pages.is_empty()
    }

    /// Puts back, first, what the writer took and the disk refused.
    fn refused(&mut self, mut taken: Batch) {
        // A book queued meanwhile is newer.
        if self.book.is_none() {
            self.book = taken.book;
        }
        taken.chats.append(&mut self.chats);
        self.chats = taken.chats;
        taken.blobs.append(&mut self.blobs);
        self.blobs = taken.blobs;
        for (hash, at) in taken.used {
            self.used.entry(hash).or_insert(at);
        }
        for (at, seq) in taken.reads {
            self.reads.entry(at).or_insert(seq);
        }
    }
}

#[derive(Default)]
struct Queue {
    waiting: Batch,
    /// How many books were ever queued: the last one's number.
    queued: u64,
    /// Each hears once the book of its number, or a newer one, is on the
    /// disk; dropped unheard if the server stops first.
    saved: Vec<(u64, oneshot::Sender<()>)>,
    /// The chats the writer holds, which count against `WRITES`.
    in_hand: usize,
    closed: bool,
    /// The writer is gone: a blob job finds no one to answer it.
    ended: bool,
}

impl Writes {
    fn new() -> (Self, Arc<(Mutex<Queue>, Condvar)>) {
        let shared = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        (
            Self {
                shared: Arc::clone(&shared),
            },
            shared,
        )
    }

    /// A sink with no disk thread, for hub unit tests.
    #[cfg(test)]
    pub fn discard() -> Self {
        Self::new().0
    }

    /// The page reads queued for the disk, for link unit tests.
    #[cfg(test)]
    pub fn pages_waiting(&self) -> usize {
        self.shared.0.lock().unwrap().waiting.pages.len()
    }

    /// Queues a chat message unless the chat queue is full.
    pub fn send_chat(&self, channel: ChannelId, chat: Chat) -> bool {
        let mut q = self.shared.0.lock().unwrap();
        if q.waiting.chats.len() + q.in_hand >= WRITES {
            return false;
        }
        q.waiting.chats.push_back((channel, chat));
        self.shared.1.notify_one();
        true
    }

    /// Notes the newest message `user` has read in `channel`. One mark per
    /// member and channel waits, so the queue stays as large as the
    /// marks.
    pub fn send_read(&self, user: UserId, channel: ChannelId, seq: u64) {
        self.shared
            .0
            .lock()
            .unwrap()
            .waiting
            .reads
            .insert((user, channel), seq);
        self.shared.1.notify_one();
    }

    /// Queues `book`, the whole membership, in place of any older one
    /// still waiting; `saved` hears once it is on the disk.
    pub fn send_book(&self, book: Book, saved: Option<oneshot::Sender<()>>) {
        let mut q = self.shared.0.lock().unwrap();
        q.queued += 1;
        q.waiting.book = Some(book);
        let number = q.queued;
        q.saved.extend(saved.map(|tx| (number, tx)));
        self.shared.1.notify_one();
    }

    /// Notes when a message named the blob or a client fetched it. One
    /// time per blob waits, so the queue stays as large as the index.
    pub fn used(&self, hash: Hash, at: u64) {
        self.shared.0.lock().unwrap().waiting.used.insert(hash, at);
        self.shared.1.notify_one();
    }

    /// Keeps a blob that the index took.
    pub fn put(&self, put: Put) {
        self.blobs([BlobWrite::Put(put)]);
    }

    /// Drops blobs that the index dropped.
    pub fn unblob(&self, hashes: impl IntoIterator<Item = Hash>) {
        self.blobs(hashes.into_iter().map(BlobWrite::Drop));
    }

    fn blobs(&self, writes: impl IntoIterator<Item = BlobWrite>) {
        let mut q = self.shared.0.lock().unwrap();
        if !q.ended {
            q.waiting.blobs.extend(writes);
            self.shared.1.notify_one();
        }
    }

    pub fn disk(&self) -> Disk {
        Disk {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl Disk {
    pub fn get(&self, get: Get) {
        let mut q = self.shared.0.lock().unwrap();
        if !q.ended {
            q.waiting.gets.push(get);
            self.shared.1.notify_one();
        }
    }

    pub fn page(&self, page: PageRead) {
        let mut q = self.shared.0.lock().unwrap();
        if !q.ended {
            q.waiting.pages.push(page);
            self.shared.1.notify_one();
        }
    }
}

impl Drop for Writes {
    fn drop(&mut self) {
        self.shared.0.lock().unwrap().closed = true;
        self.shared.1.notify_one();
    }
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Next to the database file itself, so every path that reaches it
/// through a symbolic link shares one lock. A new file has no links yet.
fn lock_path(db: &Path) -> io::Result<PathBuf> {
    let file = match fs::canonicalize(db) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let name = db.file_name().ok_or(e)?;
            fs::canonicalize(parent_dir(db))?.join(name)
        }
        found => found?,
    };
    let mut os = file.into_os_string();
    os.push(".lock");
    Ok(os.into())
}

/// Where a `Put`'s bytes wait while they come: beside the database, on
/// its disk, as a temporary directory may live in memory. A database
/// kept in memory has no disk, so the system's temporary directory
/// serves.
pub fn incoming(db: &Path) -> io::Result<PathBuf> {
    if db == Path::new(":memory:") || db.as_os_str().is_empty() {
        return Ok(std::env::temp_dir());
    }
    let file = fs::canonicalize(db)?;
    Ok(file.parent().unwrap_or(Path::new("/")).to_owned())
}

fn acquire_lock(path: &Path) -> io::Result<DbLock> {
    if path == Path::new(":memory:") || path.as_os_str().is_empty() {
        return Ok(DbLock { _file: None });
    }
    let lock = lock_path(path)?;
    // Never truncated, and never locked when it holds anything: a lock
    // file stays empty, so such a file belongs to something else.
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)?;
    if file.metadata()?.len() > 0 {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} is not a Howl lock file", lock.display()),
        ));
    }
    match file.try_lock() {
        Ok(()) => Ok(DbLock { _file: Some(file) }),
        Err(TryLockError::WouldBlock) => Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            format!("another Howl server uses {}", path.display()),
        )),
        Err(TryLockError::Error(e)) => Err(io::Error::new(
            e.kind(),
            format!("cannot lock {}: {e}", lock.display()),
        )),
    }
}

/// Opens the database exclusively and refuses one of another schema
/// untouched. It creates the schema in an empty one, or brings one from
/// `OLDEST` on up to date, in one transaction, so a step that fails leaves
/// it as it was. Before it brings one up, it copies it beside itself, as
/// `copy_before_migration` says. `seed` names the initial channels, in
/// order, of a new database; an existing database keeps its own.
pub fn open(path: &Path, seed: &[String]) -> io::Result<(Connection, DbLock)> {
    let lock = acquire_lock(path)?;
    let mut db = Connection::open(path).map_err(io::Error::other)?;
    // The lock keeps every other server off the file, so the version
    // stays as read until the transaction below.
    let version: i32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(io::Error::other)?;
    let objects: i64 = db
        .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
        .map_err(io::Error::other)?;
    let new = match version {
        0 if objects == 0 => true,
        OLDEST..=VERSION => false,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} has schema {version}, and this server reads schemas {OLDEST} to {VERSION}",
                    path.display()
                ),
            ));
        }
    };
    if !new && version < VERSION {
        copy_before_migration(path, version)?;
    }
    // Only now, as the mode stays with the file: one refused stays as it
    // was. WAL lets a commit skip most syncs, so writes keep up with many
    // users. Another connection (e.g. a backup reader) may briefly hold the
    // file; retry for up to 5 s.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match db.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;") {
            Err(e)
                if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                    && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            done => break done.map_err(io::Error::other)?,
        }
    }
    let schema = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(io::Error::other)?;
    if new {
        create(&schema, seed).map_err(io::Error::other)?;
    } else {
        for step in &STEPS[(version - OLDEST) as usize..] {
            step(&schema, seed)?;
        }
    }
    schema
        .pragma_update(None, "user_version", VERSION)
        .map_err(io::Error::other)?;
    schema.commit().map_err(io::Error::other)?;
    Ok((db, lock))
}

/// Copies the database at `path`, of schema `version`, to
/// `<name>.schema-<version>.<unix ms>.bak` beside it, and deletes all but
/// the newest `KEPT_COPIES` such copies. A migration may lose what a later
/// release finds it needed; the copy keeps it, and the copy's name says
/// which build reads it. A copy that fails refuses the migration.
fn copy_before_migration(path: &Path, version: i32) -> io::Result<()> {
    let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a UTF-8 file name", path.display()),
        )
    })?;
    let dir = parent_dir(path);
    let prefix = format!("{name}.schema-");
    let to = dir.join(format!("{prefix}{version}.{}.bak", now_ms()));
    backup(path, &to)?;
    eprintln!(
        "howl-server: copied {} (schema {version}) to {} before the migration to schema {VERSION}",
        path.display(),
        to.display()
    );
    let copy_time = |file: &str| {
        let rest = file.strip_prefix(&prefix)?.strip_suffix(".bak")?;
        let (schema, at) = rest.split_once('.')?;
        schema.parse::<i32>().ok()?;
        at.parse::<u64>().ok()
    };
    let mut copies: Vec<(u64, PathBuf)> = fs::read_dir(dir)?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            Some((copy_time(entry.file_name().to_str()?)?, entry.path()))
        })
        .collect();
    copies.sort();
    let old = copies.len().saturating_sub(KEPT_COPIES);
    for (_, copy) in &copies[..old] {
        // The new copy is made; an old one left behind only takes space.
        if let Err(e) = fs::remove_file(copy) {
            eprintln!("howl-server: cannot delete {}: {e}", copy.display());
        }
    }
    Ok(())
}

/// Copies the database at `db` to `to`, a new file, as it stood at one
/// moment, while a server may be writing it. `VACUUM INTO` reads in one
/// transaction, and in WAL mode a reader never holds up the server's writes.
///
/// The copy fills a file of its own beside `to`, readable by this account
/// alone from its first byte, and takes the name `to` only once it is on
/// the disk, never in place of a file. So a copy that fails or is killed
/// leaves nothing at `to`, and of copies racing for one name, one wins and
/// the others fail with nothing of theirs left behind.
pub fn backup(db: &Path, to: &Path) -> io::Result<()> {
    let exists = || {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("cannot copy to {}: it already exists", to.display()),
        )
    };
    // Before a long copy. The publish below refuses a file made meanwhile.
    if fs::symlink_metadata(to).is_ok() {
        return Err(exists());
    }
    let at_target = |e: io::Error| {
        io::Error::new(
            e.kind(),
            format!("cannot write the copy {}: {e}", to.display()),
        )
    };
    let dir = parent_dir(to);
    // The file is 0600 on Unix, and VACUUM INTO fills it as it is; the
    // path deletes it when dropped on any error below.
    let part = tempfile::Builder::new()
        .prefix("howl-backup-")
        .suffix(".partial")
        .tempfile_in(dir)
        .map_err(at_target)?
        .into_temp_path();
    let target = part.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("cannot copy to {}: the path is not UTF-8", to.display()),
        )
    })?;
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|src| {
            src.busy_timeout(Duration::from_secs(5))?;
            src.execute("VACUUM INTO ?1", [target])
        })
        .map_err(|e| io::Error::other(format!("cannot copy the database {}: {e}", db.display())))?;
    // VACUUM INTO leaves the copy unsynced.
    (OpenOptions::new().write(true).open(&part))
        .and_then(|f| f.sync_all())
        .map_err(at_target)?;
    part.persist_noclobber(to)
        .map_err(|e| match e.error.kind() {
            io::ErrorKind::AlreadyExists => exists(),
            _ => at_target(e.error),
        })?;
    // The new name is on the disk once its directory is. Windows opens no
    // directory as a file; NTFS logs the name.
    if let Ok(dir) = File::open(dir) {
        dir.sync_all().map_err(at_target)?;
    }
    Ok(())
}

fn create(db: &Transaction, seed: &[String]) -> rusqlite::Result<()> {
    db.execute_batch(
        "-- id is the message's seq. A picture has its full blob, its
         -- thumbnail and the full one's sides; a file its blob, name and
         -- size.
         CREATE TABLE chat (
             id INTEGER PRIMARY KEY,
             channel INTEGER NOT NULL,
             sender BLOB NOT NULL,
             name TEXT NOT NULL,
             color INTEGER NOT NULL,
             at INTEGER NOT NULL,
             text TEXT NOT NULL,
             image BLOB,
             thumb BLOB,
             width INTEGER,
             height INTEGER,
             file BLOB,
             file_name TEXT,
             file_size INTEGER,
             say_id BLOB NOT NULL
         ) STRICT;
         CREATE INDEX chat_by_channel ON chat (channel, id);
         -- The members each message mentions, in its order, with the bytes
         -- of its text that each spans.
         CREATE TABLE mention (
             seq INTEGER NOT NULL,
             user BLOB NOT NULL,
             start INTEGER NOT NULL,
             end INTEGER NOT NULL
         ) STRICT;
         CREATE INDEX mention_by_seq ON mention (seq);
         -- The newest message each member has read in each channel.
         CREATE TABLE read (
             user BLOB NOT NULL,
             channel INTEGER NOT NULL,
             seq INTEGER NOT NULL,
             PRIMARY KEY (user, channel)
         ) STRICT, WITHOUT ROWID;
         -- Every channel, in the order of position. voice is the bitrate of
         -- its VoiceQuality.
         CREATE TABLE channel (
             id INTEGER PRIMARY KEY,
             position INTEGER NOT NULL,
             name TEXT NOT NULL,
             icon BLOB,
             voice INTEGER NOT NULL
         ) STRICT;
         CREATE TABLE member (
             user BLOB PRIMARY KEY,
             name TEXT NOT NULL,
             admin INTEGER NOT NULL,
             color INTEGER NOT NULL,
             seen INTEGER NOT NULL,
             silenced INTEGER NOT NULL DEFAULT 0
         ) STRICT;
         -- creator is NULL for an invite the operator asked for;
         -- expires is NULL for one that never expires.
         CREATE TABLE invite (
             token BLOB PRIMARY KEY,
             creator BLOB,
             admin INTEGER NOT NULL,
             expires INTEGER
         ) STRICT;
         -- relay_bitrate is the bound an admin set for each relayed lane,
         -- in bit/s; --relay-mbps may hold lanes lower while it runs.
         CREATE TABLE setting (
             id INTEGER PRIMARY KEY CHECK (id = 0),
             name TEXT,
             icon BLOB,
             relay_bitrate INTEGER NOT NULL,
             open INTEGER NOT NULL DEFAULT 0,
             last_channel INTEGER NOT NULL DEFAULT 0
         ) STRICT;
         -- One identity or one address each: ip holds an IPv4 address's 4
         -- bytes, or the 16 of the first address of an IPv6 /64.
         CREATE TABLE ban (
             user BLOB UNIQUE,
             ip BLOB UNIQUE,
             name TEXT NOT NULL,
             at INTEGER NOT NULL,
             CHECK ((user IS NULL) != (ip IS NULL))
         ) STRICT;
         -- used is when a message last named it or a client last fetched
         -- it, in ms. A blob that is no JPEG has sides 0 by 0.
         CREATE TABLE blob (
             hash BLOB PRIMARY KEY,
             size INTEGER NOT NULL,
             width INTEGER NOT NULL,
             height INTEGER NOT NULL,
             used INTEGER NOT NULL
         ) STRICT;
         -- n counts the parts of the blob from 0.
         CREATE TABLE blob_part (
             hash BLOB NOT NULL,
             n INTEGER NOT NULL,
             bytes BLOB NOT NULL,
             PRIMARY KEY (hash, n)
         ) STRICT;",
    )?;
    for (i, name) in seed.iter().enumerate() {
        put_channel(
            db,
            i,
            &ChannelInfo::new(ChannelId(i as u32 + 1), name.as_str()),
        )?;
    }
    db.execute(
        "INSERT INTO setting (id, relay_bitrate, open, last_channel) VALUES (0, ?1, 0, ?2)",
        params![DEFAULT_RELAY_BITRATE, seed.len() as u32],
    )?;
    Ok(())
}

fn put_channel(db: &Connection, position: usize, c: &ChannelInfo) -> rusqlite::Result<usize> {
    db.prepare_cached(
        "INSERT OR REPLACE INTO channel (id, position, name, icon, voice)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![
        c.id.0,
        position as u32,
        c.name,
        c.icon.map(|h| h.0),
        c.quality.bitrate()
    ])
}

fn color(row: &rusqlite::Row, i: usize) -> rusqlite::Result<Color> {
    let index = row.get(i)?;
    Color::new(index).ok_or(rusqlite::Error::IntegralValueOutOfRange(i, index.into()))
}

fn quality(bitrate: u32) -> VoiceQuality {
    let found = VoiceQuality::ALL
        .into_iter()
        .find(|q| q.bitrate() == bitrate);
    found.unwrap_or_default()
}

fn query_all<T, B: FromIterator<T>>(
    db: &Connection,
    sql: &str,
    map: impl FnMut(&rusqlite::Row) -> rusqlite::Result<T>,
) -> rusqlite::Result<B> {
    db.prepare(sql)?.query_map([], map)?.collect()
}

/// The members, the invites still open at `now_ms`, and the server's
/// info.
pub fn book(db: &Connection, now_ms: u64) -> io::Result<Book> {
    let read = || -> rusqlite::Result<Book> {
        let channels = query_all(
            db,
            "SELECT id, name, icon, voice FROM channel ORDER BY position",
            |row| {
                Ok(ChannelInfo {
                    id: ChannelId(row.get(0)?),
                    name: row.get(1)?,
                    icon: row.get::<_, Option<_>>(2)?.map(Hash),
                    quality: quality(row.get(3)?),
                })
            },
        )?;
        let settings = "SELECT name, icon, relay_bitrate, open, last_channel FROM setting";
        let (info, last_channel) = db.query_row(settings, [], |row| {
            let bounds = RELAY_BITRATES;
            let info = ServerInfo {
                name: row.get(0)?,
                icon: row.get::<_, Option<_>>(1)?.map(Hash),
                channels,
                relay_bitrate: row.get::<_, u32>(2)?.clamp(*bounds.start(), *bounds.end()),
                open: row.get(3)?,
                ..ServerInfo::default()
            };
            Ok((info, ChannelId(row.get(4)?)))
        })?;
        let members = query_all(
            db,
            "SELECT user, name, admin, color, seen, silenced FROM member",
            |row| {
                let member = Member {
                    name: row.get(1)?,
                    admin: row.get(2)?,
                    color: color(row, 3)?,
                    seen: row.get::<_, i64>(4)? as u64,
                    silenced: row.get(5)?,
                };
                Ok((UserId(row.get(0)?), member))
            },
        )?;
        let invites: HashMap<Token, Invite> = query_all(
            db,
            "SELECT token, creator, admin, expires FROM invite",
            |row| {
                let invite = Invite {
                    creator: row.get::<_, Option<[u8; 32]>>(1)?.map(UserId),
                    admin: row.get(2)?,
                    expires: row.get::<_, Option<i64>>(3)?.map(|at| at as u64),
                };
                Ok((Token(row.get(0)?), invite))
            },
        )?;
        let invites = invites.into_iter().filter(|(_, i)| i.live(now_ms));
        let bans = query_all(db, "SELECT user, ip, name, at FROM ban", |row| {
            let user = row.get::<_, Option<[u8; 32]>>(0)?.map(UserId);
            let ip = row.get::<_, Option<Vec<u8>>>(1)?;
            let target = match (user, ip.as_deref().map(<[u8; 4]>::try_from)) {
                (Some(user), _) => BanTarget::User(user),
                (None, Some(Ok(v4))) => BanTarget::ip(IpAddr::from(v4)),
                _ => BanTarget::ip(IpAddr::from(row.get::<_, [u8; 16]>(1)?)),
            };
            let ban = Ban {
                target,
                name: row.get(2)?,
                at: row.get::<_, i64>(3)? as u64,
            };
            Ok((target, ban))
        })?;
        let mut book = Book::new(info, members, invites.collect());
        book.bans = bans;
        book.last_channel = book.last_channel.max(last_channel);
        Ok(book)
    };
    read().map_err(io::Error::other)
}

/// Each channel's last `HISTORY` messages, oldest first.
pub fn recent(db: &Connection) -> io::Result<HashMap<ChannelId, VecDeque<Chat>>> {
    let read = || -> rusqlite::Result<_> {
        let ids: Vec<_> = query_all(db, "SELECT id FROM channel", |row| {
            row.get(0).map(ChannelId)
        })?;
        ids.into_iter()
            .map(|id| Ok((id, older(db, id, u64::MAX, HISTORY)?.0)))
            .collect()
    };
    read().map_err(io::Error::other)
}

/// The columns `chat_row` reads, in its order.
const CHAT_COLUMNS: &str = "chat.id, chat.sender, chat.name, chat.at, chat.text, chat.image,
    chat.thumb, chat.width, chat.height, chat.file, chat.file_name, chat.file_size, chat.color,
    chat.say_id";

/// A message from the columns `CHAT_COLUMNS` names, from the column `i`
/// on, without its mentions.
fn chat_row(row: &rusqlite::Row, i: usize) -> rusqlite::Result<Chat> {
    let image = match (
        row.get(i + 5)?,
        row.get(i + 6)?,
        row.get(i + 7)?,
        row.get(i + 8)?,
    ) {
        (Some(full), Some(thumb), Some(width), Some(height)) => Some(Picture {
            full: Hash(full),
            thumb: Hash(thumb),
            width,
            height,
        }),
        _ => None,
    };
    let file = match (row.get(i + 9)?, row.get(i + 10)?, row.get(i + 11)?) {
        (Some(hash), Some(name), Some(size)) => Some(ChatFile {
            hash: Hash(hash),
            name,
            size,
        }),
        _ => None,
    };
    Ok(Chat {
        seq: row.get::<_, i64>(i)? as u64,
        from: UserId(row.get(i + 1)?),
        say_id: SayId(row.get(i + 13)?),
        name: row.get(i + 2)?,
        color: color(row, i + 12)?,
        at: row.get::<_, i64>(i + 3)? as u64,
        text: row.get(i + 4)?,
        mentions: Vec::new(),
        image,
        file,
    })
}

/// The channel's last `limit` messages before the seq `before`, oldest
/// first, and whether the first of them is the channel's first.
pub fn older(
    db: &Connection,
    channel: ChannelId,
    before: u64,
    limit: usize,
) -> rusqlite::Result<(VecDeque<Chat>, bool)> {
    let mut query = db.prepare_cached(&format!(
        "SELECT {CHAT_COLUMNS} FROM chat WHERE channel = ?1 AND id < ?2 ORDER BY id DESC LIMIT ?3"
    ))?;
    let before = before.min(i64::MAX as u64) as i64;
    let rows = query.query_map(params![channel.0, before, limit as i64 + 1], |row| {
        chat_row(row, 0)
    })?;
    let mut chats = rows.collect::<rusqlite::Result<VecDeque<_>>>()?;
    for chat in &mut chats {
        chat.mentions = mentions(db, chat.seq)?;
    }
    let first = chats.len() <= limit;
    chats.truncate(limit);
    chats.make_contiguous().reverse();
    Ok((chats, first))
}

/// What each member has read, and the newest `UNREAD_MENTIONS` messages
/// that mention them after it in their channels, but their own.
pub fn reads(db: &Connection) -> io::Result<Reads> {
    let read = || -> rusqlite::Result<Reads> {
        let mut marks: HashMap<UserId, HashMap<ChannelId, u64>> = HashMap::new();
        let mut rows = db.prepare("SELECT user, channel, seq FROM read")?;
        let rows = rows.query_map([], |row| {
            let at = (UserId(row.get(0)?), ChannelId(row.get(1)?));
            Ok((at, row.get::<_, i64>(2)? as u64))
        })?;
        for row in rows {
            let ((user, channel), seq) = row?;
            marks.entry(user).or_default().insert(channel, seq);
        }
        let mut unread = db.prepare(&format!(
            "SELECT DISTINCT mention.user, chat.channel, {CHAT_COLUMNS}
             FROM mention
             JOIN chat ON chat.id = mention.seq
             JOIN member ON member.user = mention.user
             LEFT JOIN read ON read.user = mention.user AND read.channel = chat.channel
             WHERE chat.sender != mention.user AND chat.id > coalesce(read.seq, 0)
             ORDER BY mention.user, chat.id DESC"
        ))?;
        let rows = unread.query_map([], |row| {
            let user = UserId(row.get(0)?);
            let channel = ChannelId(row.get(1)?);
            let chat = chat_row(row, 2)?;
            Ok((user, Posted { channel, chat }))
        })?;
        let mut mentioned: HashMap<UserId, VecDeque<Posted>> = HashMap::new();
        for row in rows {
            let (user, mut posted) = row?;
            let theirs = mentioned.entry(user).or_default();
            if theirs.len() < UNREAD_MENTIONS {
                posted.chat.mentions = mentions(db, posted.chat.seq)?;
                theirs.push_front(posted);
            }
        }
        Ok(Reads::new(marks, mentioned))
    };
    read().map_err(io::Error::other)
}

/// The mentions of the message `seq`, in its order.
fn mentions(db: &Connection, seq: u64) -> rusqlite::Result<Vec<Mention>> {
    db.prepare_cached("SELECT user, start, end FROM mention WHERE seq = ?1 ORDER BY rowid")?
        .query_map([seq as i64], |row| {
            Ok(Mention {
                user: UserId(row.get(0)?),
                start: row.get(1)?,
                end: row.get(2)?,
            })
        })?
        .collect()
}

/// Every blob kept, without its bytes.
pub fn blobs(db: &Connection) -> io::Result<HashMap<Hash, Meta>> {
    query_all(
        db,
        "SELECT hash, width, height, size, used FROM blob",
        |row| {
            let meta = Meta {
                width: row.get(1)?,
                height: row.get(2)?,
                size: row.get(3)?,
                used: row.get::<_, i64>(4)? as u64,
            };
            Ok((Hash(row.get(0)?), meta))
        },
    )
    .map_err(io::Error::other)
}

/// The first sequence number to give: above every one kept, and at least
/// `now_ms`, the clock in milliseconds, so that one given to a message
/// whose write was dropped is not given again after a restart, unless the
/// clock stepped back.
pub fn next_seq(db: &Connection, now_ms: u64) -> io::Result<u64> {
    let kept: i64 = db
        .query_row("SELECT coalesce(max(id), 0) FROM chat", [], |row| {
            row.get(0)
        })
        .map_err(io::Error::other)?;
    Ok((kept as u64 + 1).max(now_ms))
}

/// Starts the thread that writes behind the hub and reads blob parts and pages
/// of chat for the links. It ends when the hub drops `Writes`, after it
/// has written all that is queued, or with an error if the disk still
/// refuses a batch then.
pub fn writer(mut db: Connection) -> (Writes, thread::JoinHandle<io::Result<()>>) {
    let (writes, shared) = Writes::new();
    let thread = thread::spawn(move || {
        let (queue, wake) = &*shared;
        let mut refused = false;
        let result = loop {
            let mut q = queue.lock().unwrap();
            if refused {
                q = wake.wait_timeout_while(q, RETRY, |q| !q.closed).unwrap().0;
            }
            while q.waiting.is_empty() && !q.closed {
                q = wake.wait(q).unwrap();
            }
            if q.waiting.is_empty() {
                break Ok(());
            }
            let mut batch = std::mem::take(&mut q.waiting);
            q.in_hand = batch.chats.len();
            // The writer takes every write queued, so the last one taken
            // is the last one queued.
            let last = q.queued;
            drop(q);
            let written = write_batch(&mut db, &mut batch);
            let mut q = queue.lock().unwrap();
            q.in_hand = 0;
            match written {
                Ok(()) => {
                    refused = false;
                    let (done, wait) = std::mem::take(&mut q.saved)
                        .into_iter()
                        .partition(|(n, _)| *n <= last);
                    q.saved = wait;
                    drop(q);
                    for (_, saved) in done {
                        let _ = saved.send(());
                    }
                }
                Err(e) => {
                    refused = true;
                    q.waiting.refused(batch);
                    let w = &q.waiting;
                    let book = if w.book.is_some() {
                        "the members, "
                    } else {
                        ""
                    };
                    let waiting = format!(
                        "{book}{} chat messages and {} blob writes",
                        w.chats.len(),
                        w.blobs.len()
                    );
                    if q.closed {
                        break Err(io::Error::other(format!("{waiting} were not saved: {e}")));
                    }
                    eprintln!("{waiting} wait for the disk: {e}");
                }
            }
        };
        let mut q = queue.lock().unwrap();
        q.ended = true;
        let unanswered = std::mem::take(&mut q.waiting);
        drop(q);
        drop(unanswered);
        // Leaves the whole state in the main file, even when another
        // connection keeps the file open past this one. A connection that
        // still reads can keep the newest changes in the WAL file alone, and
        // the operator must know before copying the main file.
        let busy = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            row.get::<_, i64>(0)
        });
        match busy {
            Ok(0) => {}
            Ok(_) => eprintln!(
                "the server database was not checkpointed: another connection reads it, \
                 so the newest changes may be only in its -wal file"
            ),
            Err(e) => eprintln!("the server database was not checkpointed: {e}"),
        }
        result
    });
    (writes, thread)
}

/// Writes what waits in one transaction, as a commit costs far more
/// than a row, then reads the blob parts and pages asked for. Each chat row
/// fails on its own, and the book lands whole or not at all. What did not
/// land stays in `batch`, and an error says so: the whole batch when the
/// transaction failed, else the book.
pub fn write_batch(db: &mut Connection, batch: &mut Batch) -> rusqlite::Result<()> {
    let mut write = || -> rusqlite::Result<rusqlite::Result<()>> {
        let mut tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (channel, chat) in &batch.chats {
            let saved = tx.savepoint().and_then(|sp| {
                apply_chat(&sp, *channel, chat)?;
                sp.commit()
            });
            if let Err(e) = saved {
                eprintln!("a chat message was not saved: {e}");
            }
        }
        // Before the book, which drops the marks of those no longer
        // members.
        for ((user, channel), seq) in &batch.reads {
            tx.prepare_cached(
                "INSERT OR REPLACE INTO read (user, channel, seq) VALUES (?1, ?2, ?3)",
            )?
            .execute(params![user.0, channel.0, *seq as i64])?;
        }
        let members = match &batch.book {
            Some(book) => tx.savepoint().and_then(|sp| {
                write_book(&sp, book)?;
                sp.commit()
            }),
            None => Ok(()),
        };
        for write in &batch.blobs {
            match write {
                BlobWrite::Put(put) => apply_put(&tx, put)?,
                BlobWrite::Drop(hash) => {
                    tx.prepare_cached("DELETE FROM blob WHERE hash = ?1")?
                        .execute([hash.0])?;
                    tx.prepare_cached("DELETE FROM blob_part WHERE hash = ?1")?
                        .execute([hash.0])?;
                }
            }
        }
        for (hash, at) in &batch.used {
            tx.prepare_cached("UPDATE blob SET used = ?2 WHERE hash = ?1")?
                .execute(params![hash.0, *at as i64])?;
        }
        tx.commit()?;
        Ok(members)
    };
    let written = write().and_then(|members| {
        batch.chats.clear();
        batch.reads.clear();
        batch.used.clear();
        for write in batch.blobs.drain(..) {
            if let BlobWrite::Put(put) = write {
                let _ = put.done.send(());
            }
        }
        if members.is_ok() {
            batch.book = None;
        }
        members
    });
    for Get { hash, n, found } in batch.gets.drain(..) {
        let bytes = read_part(db, hash, n);
        if let Err(e) = &bytes {
            eprintln!("a blob was not read: {e}");
        }
        let _ = found.send(bytes);
    }
    for PageRead {
        channel,
        before,
        found,
    } in batch.pages.drain(..)
    {
        let page = older(db, channel, before, PAGE);
        if let Err(e) = &page {
            eprintln!("a page of chat was not read: {e}");
        }
        let _ = found.send(page);
    }
    written
}

fn read_part(db: &Connection, hash: Hash, n: u32) -> rusqlite::Result<Option<Vec<u8>>> {
    db.prepare_cached("SELECT bytes FROM blob_part WHERE hash = ?1 AND n = ?2")?
        .query_row(params![hash.0, n], |row| row.get(0))
        .optional()
}

/// Keeps the blob's sides and time, and its bytes once: a blob kept
/// already holds the same ones under its hash. The bytes go a `PART` at a
/// time, so the writer holds one part and never the whole blob.
fn apply_put(tx: &Transaction, put: &Put) -> rusqlite::Result<()> {
    let kept = tx
        .prepare_cached("SELECT 1 FROM blob WHERE hash = ?1")?
        .exists([put.hash.0])?;
    tx.prepare_cached(
        "INSERT OR REPLACE INTO blob (hash, size, width, height, used)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![
        put.hash.0,
        put.meta.size,
        put.meta.width,
        put.meta.height,
        put.meta.used as i64
    ])?;
    if kept {
        return Ok(());
    }
    let unread = |e: io::Error| rusqlite::Error::ToSqlConversionFailure(Box::new(e));
    let mut file = &put.bytes;
    file.rewind().map_err(unread)?;
    // A hash names its bytes, so a part some row already holds is the
    // same, and one left without its blob row takes its place.
    let mut insert =
        tx.prepare_cached("INSERT OR REPLACE INTO blob_part (hash, n, bytes) VALUES (?1, ?2, ?3)")?;
    let mut part = vec![0; PART];
    let mut left = put.meta.size as usize;
    for n in 0u32.. {
        if left == 0 {
            break;
        }
        let len = left.min(PART);
        file.read_exact(&mut part[..len]).map_err(unread)?;
        insert.execute(params![put.hash.0, n, &part[..len]])?;
        left -= len;
    }
    Ok(())
}

/// Writes `book` whole or not at all, for what must be on the disk before
/// the server goes on (such as a printed admin invite).
pub fn keep(db: &mut Connection, book: &Book) -> rusqlite::Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    write_book(&tx, book)?;
    tx.commit()
}

/// Puts the tables in the state of `book`. A channel it lacks is gone, and
/// its messages with it.
fn write_book(tx: &Connection, book: &Book) -> rusqlite::Result<()> {
    let info = &book.info;
    let kept = tx
        .prepare("SELECT id FROM channel")?
        .query_map([], |row| row.get(0).map(ChannelId))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in kept.into_iter().filter(|id| info.channel(*id).is_none()) {
        tx.execute(
            "DELETE FROM mention WHERE seq IN (SELECT id FROM chat WHERE channel = ?1)",
            [id.0],
        )?;
        tx.execute("DELETE FROM chat WHERE channel = ?1", [id.0])?;
        tx.execute("DELETE FROM channel WHERE id = ?1", [id.0])?;
    }
    for (position, c) in info.channels.iter().enumerate() {
        put_channel(tx, position, c)?;
    }
    tx.execute(
        "UPDATE setting SET name = ?1, icon = ?2, relay_bitrate = ?3, open = ?4, last_channel = ?5",
        params![
            info.name,
            info.icon.map(|h| h.0),
            book.relay_asked(),
            info.open,
            book.last_channel.0
        ],
    )?;
    tx.execute_batch("DELETE FROM member; DELETE FROM invite; DELETE FROM ban;")?;
    let mut ban =
        tx.prepare_cached("INSERT INTO ban (user, ip, name, at) VALUES (?1, ?2, ?3, ?4)")?;
    for b in book.bans.values() {
        let (user, ip) = match b.target {
            BanTarget::User(id) => (Some(id.0), None),
            BanTarget::Ip(IpAddr::V4(v4)) => (None, Some(v4.octets().to_vec())),
            BanTarget::Ip(IpAddr::V6(v6)) => (None, Some(v6.octets().to_vec())),
        };
        ban.execute(params![user, ip, b.name, b.at as i64])?;
    }
    let mut member = tx.prepare_cached(
        "INSERT INTO member (user, name, admin, color, seen, silenced)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for (id, m) in &book.members {
        member.execute(params![
            id.0,
            m.name,
            m.admin,
            m.color.index(),
            m.seen as i64,
            m.silenced
        ])?;
    }
    let mut invite = tx.prepare_cached(
        "INSERT INTO invite (token, creator, admin, expires) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (token, i) in &book.invites {
        let expires = i.expires.map(|at| at as i64);
        invite.execute(params![token.0, i.creator.map(|c| c.0), i.admin, expires])?;
    }
    tx.execute(
        "DELETE FROM read WHERE user NOT IN (SELECT user FROM member)
             OR channel NOT IN (SELECT id FROM channel)",
        [],
    )?;
    Ok(())
}

/// Inserts the message and its mentions together; the caller's savepoint
/// rolls back both when either fails.
fn apply_chat(tx: &Connection, channel: ChannelId, chat: &Chat) -> rusqlite::Result<()> {
    let (image, file) = (chat.image, chat.file.as_ref());
    tx.prepare_cached(
        "INSERT INTO chat (id, channel, sender, name, color, at, text, image, thumb, width,
             height, file, file_name, file_size, say_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
    )?
    .execute(params![
        chat.seq as i64,
        channel.0,
        chat.from.0,
        chat.name,
        chat.color.index(),
        chat.at as i64,
        chat.text,
        image.map(|p| p.full.0),
        image.map(|p| p.thumb.0),
        image.map(|p| p.width),
        image.map(|p| p.height),
        file.map(|f| f.hash.0),
        file.map(|f| &f.name),
        file.map(|f| f.size),
        chat.say_id.0
    ])?;
    let mut mention =
        tx.prepare_cached("INSERT INTO mention (seq, user, start, end) VALUES (?1, ?2, ?3, ?4)")?;
    for m in &chat.mentions {
        mention.execute(params![chat.seq as i64, m.user.0, m.start, m.end])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Barrier, mpsc};

    use super::*;

    const LOBBY: ChannelId = ChannelId(1);

    /// Opens with the seed every test here uses.
    fn open(path: &Path) -> io::Result<(Connection, DbLock)> {
        super::open(path, &["Lobby".into(), "Side".into()])
    }

    fn chat(seq: u64, text: &str) -> Chat {
        Chat {
            seq,
            from: UserId([1; 32]),
            say_id: SayId([0; 6]),
            name: "Ann".into(),
            color: Color::new(6).unwrap(),
            at: 0,
            text: text.into(),
            mentions: Vec::new(),
            image: None,
            file: None,
        }
    }

    fn meta(size: u32) -> Meta {
        Meta {
            width: 1,
            height: 1,
            size,
            used: 0,
        }
    }

    #[test]
    fn only_one_server_may_open_a_database_file_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        let start = Barrier::new(4);
        let results: Vec<_> = thread::scope(|scope| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        let res = open(&path);
                        // Hold the lock until every contender has tried.
                        start.wait();
                        res.map(|_| ())
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let ok = results.iter().filter(|r| r.is_ok()).count();
        let busy = results
            .iter()
            .filter(|r| {
                r.as_ref()
                    .is_err_and(|e| e.kind() == io::ErrorKind::ResourceBusy)
            })
            .count();
        assert_eq!((ok, busy), (1, 3), "exactly one opener wins the lock");
        // After the holder drops its lock, the next opener succeeds.
        assert!(open(&path).is_ok());
    }

    /// A file that happens to have the lock file's name keeps its bytes,
    /// and the server takes it for no lock.
    #[test]
    fn a_file_with_the_lock_files_name_is_left_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("a.lock");
        fs::write(&other, [7u8; 8192]).unwrap();
        let opened = open(&dir.path().join("a")).map(drop);
        assert!(
            opened
                .as_ref()
                .is_err_and(|e| e.kind() == io::ErrorKind::AlreadyExists),
            "{opened:?}"
        );
        assert_eq!(fs::read(&other).unwrap(), [7u8; 8192]);
    }

    /// A symbolic link to the database reaches the lock of the file itself.
    #[test]
    fn a_link_to_the_database_shares_its_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        let _held = open(&path).unwrap();
        let alias = dir.path().join("alias.db");
        // The one call that makes a link with no platform code. Windows
        // lets only some users make one; there the test has nothing to do.
        #[allow(deprecated)]
        if fs::soft_link(&path, &alias).is_err() {
            return;
        }
        let second = open(&alias).map(drop);
        assert!(
            second
                .as_ref()
                .is_err_and(|e| e.kind() == io::ErrorKind::ResourceBusy),
            "{second:?}"
        );
    }

    /// A seq given to a message whose write was dropped is not given
    /// again after a restart, as the clock has passed it.
    #[test]
    fn the_first_seq_is_above_the_kept_ones_and_the_clock() {
        let dir = tempfile::tempdir().unwrap();
        let (db, _lock) = open(&dir.path().join("chat.db")).unwrap();
        assert_eq!(next_seq(&db, 5_000).unwrap(), 5_000);
        db.execute(
            "INSERT INTO chat (id, channel, sender, name, color, at, text, say_id)
             VALUES (7000, 1, x'00', 'Ann', 0, 0, 'hi', x'000000000000')",
            [],
        )
        .unwrap();
        assert_eq!(next_seq(&db, 5_000).unwrap(), 7_001);
        assert_eq!(next_seq(&db, 9_000).unwrap(), 9_000);
    }

    #[test]
    fn a_row_that_fails_costs_only_itself() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("chat.db")).unwrap();
        db.execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON chat WHEN NEW.text = 'lost'
             BEGIN SELECT RAISE(FAIL, 'refused by the test'); END;",
        )
        .unwrap();
        let lobby = |seq, text| (LOBBY, chat(seq, text));
        let mut batch = Batch {
            chats: VecDeque::from([lobby(1, "before"), lobby(2, "lost"), lobby(3, "after")]),
            ..Batch::default()
        };
        write_batch(&mut db, &mut batch).unwrap();
        let saved = recent(&db).unwrap().remove(&LOBBY).unwrap();
        let texts: Vec<_> = saved.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["before", "after"]);
    }

    /// The book lands whole or not at all: when a member's row fails, the
    /// invite they spent stays, and the book waits to be tried again.
    #[test]
    fn a_book_lands_whole_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("server.db")).unwrap();
        let mut live = Book::default();
        let token = live.admin_invite(false).unwrap();
        keep(&mut db, &live).unwrap();
        db.execute_batch(
            "CREATE TRIGGER refuse_member BEFORE INSERT ON member
             BEGIN SELECT RAISE(ABORT, 'disk error'); END;",
        )
        .unwrap();
        let bob = UserId([2; 32]);
        let ip = [127, 0, 0, 1].into();
        live.admit(bob, ip, "Bob", Some(token), 10, false).unwrap();
        let mut batch = Batch {
            book: Some(live),
            ..Batch::default()
        };
        assert!(write_batch(&mut db, &mut batch).is_err());
        assert!(batch.book.is_some());
        let loaded = book(&db, 10).unwrap();
        assert!(loaded.invites.contains_key(&token));
        assert!(!loaded.members.contains_key(&bob));
    }

    fn bob() -> (UserId, Member) {
        let bob = Member {
            name: "Bob".into(),
            admin: false,
            color: Color::default(),
            seen: 1,
            silenced: false,
        };
        (UserId([2; 32]), bob)
    }

    fn holds(db: &Connection, id: UserId) -> bool {
        let found = "SELECT count(*) FROM member WHERE user = ?1";
        db.query_row(found, [id.0], |row| row.get::<_, i64>(0))
            .unwrap()
            == 1
    }

    /// Whether `saved` hears within `wait`.
    fn heard(saved: &mut oneshot::Receiver<()>, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        while Instant::now() < until {
            if saved.try_recv().is_ok() {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }

    const REFUSE: &str = "CREATE TRIGGER refuse BEFORE DELETE ON member
         BEGIN SELECT RAISE(ABORT, 'disk error'); END;";

    /// A book the disk refuses waits, and a newer one takes its place. It
    /// lands once the disk takes it; whoever waits hears only then.
    #[test]
    fn a_refused_book_lands_once_the_disk_takes_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        let (mut db, _lock) = open(&path).unwrap();
        let (id, member) = bob();
        let mut live = Book::new(
            ServerInfo::default(),
            HashMap::from([(id, member)]),
            HashMap::new(),
        );
        keep(&mut db, &live).unwrap();
        let side = Connection::open(&path).unwrap();
        side.execute_batch(REFUSE).unwrap();
        let (writes, thread) = writer(db);
        let (saved, mut hears) = oneshot::channel();
        live.members.clear();
        writes.send_book(live.clone(), Some(saved));
        assert!(!heard(&mut hears, RETRY + RETRY / 2));
        assert!(holds(&side, id));
        live.info.name = Some("杭州".into());
        writes.send_book(live, None);
        side.execute_batch("DROP TRIGGER refuse").unwrap();
        assert!(heard(&mut hears, RETRY * 4));
        assert!(!holds(&side, id));
        let name: String = (side.query_row("SELECT name FROM setting", [], |r| r.get(0))).unwrap();
        assert_eq!(name, "杭州");
        drop(writes);
        thread.join().unwrap().unwrap();
    }

    /// A server that stops while the disk refuses the book says so, and no
    /// one hears that it was saved.
    #[test]
    fn the_writer_reports_a_book_the_disk_still_refuses_at_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        let (mut db, _lock) = open(&path).unwrap();
        let (id, member) = bob();
        let members = HashMap::from([(id, member)]);
        keep(
            &mut db,
            &Book::new(ServerInfo::default(), members, HashMap::new()),
        )
        .unwrap();
        db.execute_batch(REFUSE).unwrap();
        let (writes, thread) = writer(db);
        let (saved, mut hears) = oneshot::channel();
        writes.send_book(Book::default(), Some(saved));
        drop(writes);
        let ended = thread.join().unwrap();
        assert!(ended.is_err_and(|e| e.to_string().contains("not saved")));
        assert_eq!(hears.try_recv(), Err(oneshot::error::TryRecvError::Closed));
    }

    /// The channels read back in their order with their settings. One the
    /// book lacks is gone with its messages, and its id is never given
    /// again.
    #[test]
    fn channels_settings_and_pictures_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("chat.db")).unwrap();
        let first = book(&db, 0).unwrap();
        assert_eq!(first.info.relay_bitrate, DEFAULT_RELAY_BITRATE);
        let seeded = [
            ChannelInfo::new(LOBBY, "Lobby"),
            ChannelInfo::new(ChannelId(2), "Side"),
        ];
        assert_eq!(first.info.channels, seeded);
        assert_eq!(first.last_channel, ChannelId(2));
        let (a, b) = (Hash([1; 32]), Hash([2; 32]));
        let games = ChannelInfo {
            icon: Some(b),
            quality: VoiceQuality::High,
            ..ChannelInfo::new(ChannelId(3), "Games")
        };
        let lobby = ChannelInfo {
            quality: VoiceQuality::Highest,
            ..seeded[0].clone()
        };
        let info = ServerInfo {
            icon: Some(a),
            channels: vec![games.clone(), lobby.clone(), seeded[1].clone()],
            relay_bitrate: 8_000_000,
            ..ServerInfo::default()
        };
        let live = Book::new(info, HashMap::new(), HashMap::new());
        keep(&mut db, &live).unwrap();
        let picture = Picture {
            full: a,
            thumb: b,
            width: 640,
            height: 480,
        };
        let pictured = Chat {
            image: Some(picture),
            ..chat(1, "")
        };
        let file = ChatFile {
            hash: a,
            name: "报告.pdf".into(),
            size: 7,
        };
        let filed = Chat {
            file: Some(file.clone()),
            ..chat(2, "")
        };
        let mut batch = Batch {
            chats: VecDeque::from([
                (LOBBY, pictured.clone()),
                (LOBBY, filed.clone()),
                (ChannelId(2), chat(3, "side")),
            ]),
            ..Batch::default()
        };
        write_batch(&mut db, &mut batch).unwrap();
        let mut held = book(&db, 0).unwrap();
        assert_eq!(held.info, live.info);
        held.set_relay_ceiling(5_000_000);
        assert_eq!(held.info.relay_bitrate, 5_000_000);
        held.info.channels.pop();
        keep(&mut db, &held).unwrap();
        let read = book(&db, 0).unwrap();
        assert_eq!(read.info.channels, [games, lobby]);
        assert_eq!(read.last_channel, ChannelId(3), "Side's id stays given");
        assert_eq!(
            read.info.relay_bitrate, 8_000_000,
            "the admin's, not the ceiling's"
        );
        let kept = recent(&db).unwrap();
        assert_eq!(kept[&LOBBY], [pictured, filed]);
        assert!(!kept.contains_key(&ChannelId(2)));
        let (side, first) = older(&db, ChannelId(2), u64::MAX, HISTORY).unwrap();
        assert!(side.is_empty() && first, "Side's messages went with it");
    }

    /// Pages of a channel's messages lead back to its first.
    #[test]
    fn older_pages_reach_the_first_message() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("chat.db")).unwrap();
        let chats = (1..=7).map(|seq| (LOBBY, chat(seq * 10, "hi")));
        let mut batch = Batch {
            chats: chats.chain([(ChannelId(2), chat(5, "side"))]).collect(),
            ..Batch::default()
        };
        write_batch(&mut db, &mut batch).unwrap();
        let seqs = |before| {
            let (page, first) = older(&db, LOBBY, before, 3).unwrap();
            (page.iter().map(|c| c.seq).collect::<Vec<_>>(), first)
        };
        assert_eq!(seqs(u64::MAX), (vec![50, 60, 70], false));
        assert_eq!(seqs(50), (vec![20, 30, 40], false));
        assert_eq!(seqs(20), (vec![10], true));
        assert_eq!(seqs(40), (vec![10, 20, 30], true), "exactly the rest");
        assert_eq!(seqs(10), (vec![], true));
    }

    /// Every row of every table in the database at `path`, by table.
    fn rows(path: &Path) -> Vec<(String, Vec<Vec<rusqlite::types::Value>>)> {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut tables = db
            .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
            .unwrap();
        let names: Vec<String> = tables
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        names
            .into_iter()
            .map(|table| {
                let mut all = db.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
                let width = all.column_count();
                let rows = all
                    .query_map([], |row| (0..width).map(|i| row.get(i)).collect())
                    .unwrap()
                    .map(Result::unwrap)
                    .collect();
                (table, rows)
            })
            .collect()
    }

    /// A migration keeps a copy of the database as it was, every row of
    /// it, under a name that says its schema. Only the newest copies stay,
    /// and a database already up to date makes none.
    #[test]
    fn a_migration_keeps_a_copy_of_the_database_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        drop(super::open(&path, &["Lobby".into()]).unwrap());
        let before = rows(&path);
        let older: Vec<_> = (1..=KEPT_COPIES as u64)
            .map(|at| dir.path().join(format!("server.db.schema-0.{at}.bak")))
            .collect();
        let others = ["server.db.schema-0.bak", "other.db.schema-0.1.bak"];
        for file in older.iter().chain(&others.map(|f| dir.path().join(f))) {
            fs::write(file, b"").unwrap();
        }
        super::copy_before_migration(&path, 1).unwrap();
        let mut copies: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with("server.db.schema-") && n != others[0])
            .collect();
        copies.sort();
        assert_eq!(copies.len(), KEPT_COPIES, "{copies:?}");
        assert!(
            !copies.iter().any(|c| c == "server.db.schema-0.1.bak"),
            "the oldest is gone"
        );
        let copy = dir
            .path()
            .join(copies.iter().find(|c| c.contains("schema-1.")).unwrap());
        assert_eq!(rows(&copy), before);
        let version: i32 = Connection::open(&copy)
            .unwrap()
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 1);
        assert!(others.iter().all(|f| dir.path().join(f).exists()));
        let bak_count = || {
            fs::read_dir(dir.path())
                .unwrap()
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .filter(|n| n.ends_with(".bak"))
                .count()
        };
        let before_open = bak_count();
        drop(super::open(&path, &[]).unwrap());
        assert_eq!(
            bak_count(),
            before_open,
            "an up-to-date database makes no copy"
        );
    }

    /// A blob counts as kept only once it is on the disk; then it reads
    /// back a `PART` at a time, and it is gone once dropped.
    #[test]
    fn a_blob_reads_back_until_it_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("chat.db")).unwrap();
        let hash = Hash([7; 32]);
        let bytes: Vec<u8> = (0..PART * 2 + 3).map(|i| i as u8).collect();
        let meta = Meta {
            used: 9,
            ..meta(bytes.len() as u32)
        };
        let (put, stored) = put(hash, bytes.clone(), meta);
        let (reads, parts): (Vec<_>, Vec<_>) = (0..4).map(|n| get(hash, n)).unzip();
        let mut batch = Batch {
            blobs: VecDeque::from([put]),
            gets: reads,
            ..Batch::default()
        };
        write_batch(&mut db, &mut batch).unwrap();
        assert_eq!(stored.blocking_recv(), Ok(()));
        let parts: Vec<_> = parts.into_iter().map(|p| p.blocking_recv()).collect();
        let whole: Vec<Option<Vec<u8>>> = bytes.chunks(PART).map(|p| Some(p.to_vec())).collect();
        let whole: Vec<_> = whole.into_iter().map(|p| Ok(Ok(p))).collect();
        assert_eq!(parts[..3], whole[..]);
        assert_eq!(parts[3], Ok(Ok(None)), "past the last part");
        let mut batch = Batch {
            used: HashMap::from([(hash, 20)]),
            ..Batch::default()
        };
        write_batch(&mut db, &mut batch).unwrap();
        assert_eq!(blobs(&db).unwrap()[&hash], Meta { used: 20, ..meta });
        let (found, read) = get(hash, 0);
        let mut batch = Batch {
            blobs: VecDeque::from([BlobWrite::Drop(hash)]),
            gets: vec![found],
            ..Batch::default()
        };
        write_batch(&mut db, &mut batch).unwrap();
        assert_eq!(read.blocking_recv(), Ok(Ok(None)));
        assert!(blobs(&db).unwrap().is_empty());
        // A read that fails is no answer that the blob is gone.
        db.execute_batch("DROP TABLE blob_part").unwrap();
        let (found, read) = get(hash, 0);
        let mut batch = Batch {
            gets: vec![found],
            ..Batch::default()
        };
        write_batch(&mut db, &mut batch).unwrap();
        assert!(matches!(read.blocking_recv(), Ok(Err(_))));
    }

    type Read = oneshot::Receiver<rusqlite::Result<Option<Vec<u8>>>>;

    fn get(hash: Hash, n: u32) -> (Get, Read) {
        let (found, read) = oneshot::channel();
        (Get { hash, n, found }, read)
    }

    fn put(hash: Hash, bytes: Vec<u8>, meta: Meta) -> (BlobWrite, oneshot::Receiver<()>) {
        use std::io::Write as _;
        let (done, stored) = oneshot::channel();
        let held = Arc::new(tokio::sync::Semaphore::new(1));
        let held = held.try_acquire_owned().unwrap();
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&bytes).unwrap();
        let meta = Meta {
            size: bytes.len() as u32,
            ..meta
        };
        let put = Put {
            hash,
            bytes: file,
            meta,
            done,
            _held: held,
        };
        (BlobWrite::Put(put), stored)
    }

    /// The disk ends as the hub's index does: a blob put after its drop
    /// stays, and one dropped after its put goes.
    #[test]
    fn blob_writes_land_in_the_order_they_were_queued() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("chat.db")).unwrap();
        let (kept, gone) = (Hash([1; 32]), Hash([2; 32]));
        let meta = meta(1);
        let mut batch = Batch {
            blobs: VecDeque::from([put(kept, vec![1], meta).0, put(gone, vec![2], meta).0]),
            ..Batch::default()
        };
        write_batch(&mut db, &mut batch).unwrap();
        let mut batch = Batch {
            blobs: VecDeque::from([
                BlobWrite::Drop(kept),
                put(kept, vec![1], meta).0,
                put(gone, vec![2], meta).0,
                BlobWrite::Drop(gone),
            ]),
            ..Batch::default()
        };
        write_batch(&mut db, &mut batch).unwrap();
        assert_eq!(blobs(&db).unwrap().into_keys().collect::<Vec<_>>(), [kept]);
    }

    /// A batch the disk refuses whole, as while another connection holds
    /// the lock past the busy timeout, is tried again until it lands: no
    /// chat message is lost, and a put hears only once it is on the disk.
    #[test]
    fn a_refused_batch_lands_once_the_disk_takes_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        let (db, _lock) = open(&path).unwrap();
        db.busy_timeout(Duration::ZERO).unwrap();
        let side = Connection::open(&path).unwrap();
        side.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let (writes, thread) = writer(db);
        assert!(writes.send_chat(LOBBY, chat(1, "kept")));
        let (BlobWrite::Put(blob), mut stored) = put(Hash([7; 32]), vec![1], meta(1)) else {
            unreachable!()
        };
        writes.put(blob);
        thread::sleep(RETRY + RETRY / 2);
        assert!(stored.try_recv().is_err(), "not on the disk yet");
        side.execute_batch("COMMIT").unwrap();
        let until = Instant::now() + RETRY * 4;
        while stored.try_recv().is_err() {
            assert!(Instant::now() < until, "the put never landed");
            thread::sleep(Duration::from_millis(10));
        }
        let chats: i64 = side
            .query_row("SELECT count(*) FROM chat WHERE text = 'kept'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(chats, 1);
        assert_eq!(blobs(&side).unwrap().len(), 1);
        drop(writes);
        thread.join().unwrap().unwrap();
    }

    /// The chats the writer holds while it waits for the disk still count,
    /// so a stalled disk holds at most `WRITES` of them in memory.
    #[test]
    fn chats_the_writer_holds_count_against_the_queue() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        let (db, _lock) = open(&path).unwrap();
        db.busy_timeout(RETRY).unwrap();
        let side = Connection::open(&path).unwrap();
        side.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let (writes, thread) = writer(db);
        for seq in 0..WRITES as u64 {
            assert!(writes.send_chat(LOBBY, chat(seq, "hi")));
        }
        // The writer takes them all, then waits for the lock.
        thread::sleep(RETRY / 4);
        assert!(!writes.send_chat(LOBBY, chat(WRITES as u64, "hi")));
        side.execute_batch("COMMIT").unwrap();
        drop(writes);
        thread.join().unwrap().unwrap();
        let chats: i64 = side
            .query_row("SELECT count(*) FROM chat", [], |r| r.get(0))
            .unwrap();
        assert_eq!(chats, WRITES as i64);
    }

    /// What the hub changed reads back at the next start, the members'
    /// colors included, but for the invites that expired.
    #[test]
    fn members_invites_and_the_info_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("chat.db")).unwrap();
        let (ann, bob) = (UserId([1; 32]), UserId([2; 32]));
        let member = Member {
            name: "Ann".into(),
            admin: true,
            color: Color::new(7).unwrap(),
            seen: 5,
            silenced: true,
        };
        let invite = |admin, expires| Invite {
            creator: Some(ann),
            admin,
            expires,
        };
        let info = ServerInfo {
            name: Some("杭州".into()),
            ..ServerInfo::default()
        };
        let members = HashMap::from([(ann, member.clone()), (bob, member.clone())]);
        let invites = HashMap::from([
            (Token([1; 16]), invite(false, None)),
            (Token([2; 16]), invite(false, Some(100))),
            (Token([3; 16]), invite(true, Some(101))),
        ]);
        let mut live = Book::new(info.clone(), members, invites);
        keep(&mut db, &live).unwrap();
        live.members.remove(&bob);
        let mut batch = Batch {
            book: Some(live),
            ..Batch::default()
        };
        write_batch(&mut db, &mut batch).unwrap();
        let book = book(&db, 100).unwrap();
        assert_eq!(book.info, info);
        assert_eq!(book.members, HashMap::from([(ann, member)]));
        let mut tokens: Vec<_> = book
            .invites
            .iter()
            .map(|(t, i)| (t.0[0], i.admin))
            .collect();
        tokens.sort();
        assert_eq!(tokens, [(1, false), (3, true)], "the expired one is gone");
    }

    /// A new operator invite replaces the old one on the disk too.
    #[test]
    fn a_new_operator_invite_replaces_the_old_one_on_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("server.db")).unwrap();
        let mut live = Book::default();
        let old = live.admin_invite(true).unwrap();
        keep(&mut db, &live).unwrap();
        let new = live.admin_invite(true).unwrap();
        keep(&mut db, &live).unwrap();
        let loaded = book(&db, 0).unwrap();
        let kept: Vec<_> = loaded.invites.keys().collect();
        assert_eq!(kept, [&new], "{old:?} is gone");
    }

    #[test]
    fn a_file_that_another_connection_keeps_locked_is_given_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.db");
        let lock = Connection::open(&path).unwrap();
        lock.execute_batch("CREATE TABLE x (a); BEGIN EXCLUSIVE;")
            .unwrap();
        let (done, opened) = mpsc::channel();
        thread::spawn(move || done.send(open(&path).map(drop)));
        let got = opened.recv_timeout(Duration::from_secs(12));
        assert!(matches!(got, Ok(Err(_))), "{got:?}");
    }

    #[test]
    fn failed_mention_rolls_back_its_chat_row_without_blocking_the_batch() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("chat.db")).unwrap();
        db.execute_batch(
            "CREATE TRIGGER refuse_mention BEFORE INSERT ON mention
             WHEN NEW.seq = 2
             BEGIN SELECT RAISE(ABORT, 'bad mention'); END;",
        )
        .unwrap();

        let mut bad = chat(2, "half");
        bad.mentions = vec![Mention {
            user: UserId([2; 32]),
            start: 0,
            end: 4,
        }];
        let mut good = chat(3, "kept");
        good.mentions = vec![Mention {
            user: UserId([2; 32]),
            start: 0,
            end: 4,
        }];

        let mut batch = Batch::default();
        batch.chats.push_back((LOBBY, bad));
        batch.chats.push_back((LOBBY, good));
        write_batch(&mut db, &mut batch).unwrap();

        let chats: Vec<i64> = db
            .prepare("SELECT id FROM chat ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let mentions: Vec<i64> = db
            .prepare("SELECT seq FROM mention ORDER BY seq")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(chats, [3]);
        assert_eq!(mentions, [3]);
    }
}
