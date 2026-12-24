//! Chat history, the members and the blobs in SQLite. One thread owns the
//! database and writes behind the hub, so a slow or failing disk delays no
//! voice and no news but chat, which reaches no one before the disk keeps
//! it. An exclusive lock file beside the database file, which a symbolic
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
    Ban, BanTarget, ChannelId, ChannelInfo, Chat, ChatFile, Color, Command, DEFAULT_RELAY_BITRATE,
    Format, HISTORY, Hash, Image, Invoke, KEPT_MENTIONS, KEPT_RECALLS, Mention, PAGE, PART,
    PRESENCE_LINES, PRESENCE_REV, Picture, Posted, Presence, Quote, RECALL_REV, RELAY_BITRATES,
    RecalledBy, STICKERS_REV, SayId, Scopes, ServerInfo, Spot, Sticker, Token, UserId,
    VoiceQuality, WIRE_REV, log, now_ms,
};
use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use tokio::sync::{OwnedSemaphorePermit, oneshot, watch};

use crate::index::Meta;
use crate::members::{Book, Extension, ExtensionLink, Invite, Member};
use crate::reads::Reads;
use crate::recalls::Recalls;

/// The wait before a batch the disk refused is tried again.
pub(crate) const RETRY: Duration = Duration::from_secs(1);
/// The schema, in `PRAGMA user_version`, which SQLite keeps signed.
const VERSION: i32 = 5;
/// The oldest schema `open` brings up to `VERSION`.
const OLDEST: i32 = 1;
/// `STEPS[i]` brings schema `OLDEST + i` to the next. A new database takes
/// schema `OLDEST` and every step, so it ends as a migrated one does.
type Step = fn(&Transaction) -> io::Result<()>;
const STEPS: [Step; (VERSION - OLDEST) as usize] =
    [extensions, commands, presence, replies_recalls_and_stickers];
/// How many copies from before a migration stay beside the database.
const KEPT_COPIES: usize = 3;

pub struct DbLock {
    _file: Option<File>,
}

/// Handle held by the hub to queue chat, the membership, every blob
/// write and the mention reads of logins. The hub queues the blob writes in
/// the order it changes its index, and undoes there a put that
/// `take_put_end` says the disk refused, so the disk ends as the index does.
pub struct Writes {
    shared: Arc<(Mutex<Queue>, Condvar)>,
}

/// The links' handle on the same queue, for reads: a page comes after every
/// line queued before it, and a part after the `Put` of its blob. The part
/// reads that wait are two for each `Get` the blob links' permits let in,
/// and the pages as many as each link's budget does.
#[derive(Clone)]
pub struct Disk {
    shared: Arc<(Mutex<Queue>, Condvar)>,
}

pub enum BlobWrite {
    /// The put and the blobs evicted for it, which may name the put's own:
    /// the disk takes all of it or nothing.
    Put(Put, Vec<Hash>),
    /// An eviction dropped it.
    Drop(Hash),
}

/// What the disk made of a put and of the drops that came with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutEnd {
    Landed,
    /// Refused, but the disk has had the blob since before.
    Kept,
    /// Refused, and the disk has no such blob.
    Lost,
}

pub struct Put {
    pub hash: Hash,
    /// A file of its own that holds the bytes, read from its start. A
    /// write that met a lock reads it again.
    pub bytes: File,
    pub meta: Meta,
    /// Hears once the blob is on the disk, and closes unheard when the
    /// disk refuses it.
    pub done: oneshot::Sender<()>,
    /// One of the links' `BLOBS_IN_FLIGHT` puts, held until the bytes are
    /// on the disk or refused: the puts that wait are as many as those let
    /// in.
    pub _held: OwnedSemaphorePermit,
}

/// A read of one part of a blob: the `n`th `PART` of its bytes.
pub struct Get {
    pub hash: Hash,
    pub n: u32,
    /// Hears the part's bytes: `None` when the database has none.
    pub found: oneshot::Sender<rusqlite::Result<Option<Vec<u8>>>>,
}

/// A read of the channel's last `PAGE` messages before `before`, with at
/// most `PRESENCE_LINES` presence lines among them, as `page` finds them for
/// a peer of `rev`.
pub struct PageRead {
    pub channel: ChannelId,
    pub before: u64,
    pub rev: u16,
    /// Hears them, oldest first.
    pub found: oneshot::Sender<rusqlite::Result<Lines>>,
}

/// A run of a channel's lines with none between them left out, each kind
/// oldest first.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Lines {
    pub chats: VecDeque<Chat>,
    pub events: VecDeque<Presence>,
    /// They reach the channel's first line.
    pub start: bool,
}

/// A read of the newest `KEPT_MENTIONS` messages a peer of `rev` reads that
/// mention `user`, but their own, past what they read in each channel
/// `marks` names.
pub struct MentionRead {
    pub user: UserId,
    pub rev: u16,
    /// By channel: the seq of the newest message read.
    pub marks: HashMap<ChannelId, u64>,
    /// Hears them, oldest first, as the disk holds them once the writes
    /// queued before this read landed or failed, and once `saved` covers
    /// those that landed.
    pub found: oneshot::Sender<Vec<Posted>>,
}

/// A recall of the message `seq` of `channel`, asked by `by`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecallWrite {
    /// The recall's number, from the seqs of the messages.
    pub number: u64,
    pub channel: ChannelId,
    pub seq: u64,
    pub by: UserId,
    /// `by` may recall anyone's message, as of when they asked.
    pub admin: bool,
}

/// What the disk made of a recall. The author stands on the message's row
/// alone, as the hub holds only each channel's last messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecallEnd {
    Done(Box<Recalled>),
    /// Someone else's message, and `by` is no admin.
    NotYours,
    /// The channel has no such message, or it is recalled already.
    Nothing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recalled {
    /// The message as the chat keeps it now.
    pub posted: Posted,
    /// The newest message its channel has left, of those before the recall;
    /// 0 for none.
    pub last: u64,
    /// The last `HISTORY` messages before the recall that a peer of
    /// `PLAIN_REV` reads in its channel, oldest first.
    pub plain: VecDeque<Chat>,
    /// The blobs it named that no other message names.
    pub unnamed: Vec<Hash>,
}

/// A write whose end the hub waits for. All three kinds take their numbers
/// from the one count of seqs, and queue, land and end in that order.
#[expect(
    clippy::large_enum_variant,
    reason = "at most the `WRITES` of the hub wait"
)]
pub enum Line {
    /// Of a reply, `Chat::reply` gives the original's seq alone: the disk
    /// has the original, so its quote comes with the end.
    Chat(ChannelId, Chat),
    Presence(ChannelId, Presence),
    Recall(RecallWrite),
}

impl Line {
    fn seq(&self) -> u64 {
        match self {
            Self::Chat(_, chat) => chat.seq,
            Self::Presence(_, presence) => presence.seq,
            Self::Recall(recall) => recall.number,
        }
    }
}

/// What the disk made of a line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineEnd {
    /// It holds the chat message or the presence line. A reply has its
    /// quote, unless its channel has no such message.
    Kept(Option<Quote>),
    Recall(RecallEnd),
    /// It failed on its own: dropped, as it may fail every time.
    Dropped,
}

/// What waits for the disk but the blob writes, and what the writer takes
/// at once. A write the disk refused stays first, in order, until it lands.
#[derive(Default)]
pub struct Batch {
    /// In seq order.
    pub lines: VecDeque<Line>,
    /// The newest read mark of each member in each channel.
    pub reads: HashMap<(UserId, ChannelId), u64>,
    pub book: Option<Book>,
    /// When a message last named each blob or a client last fetched it.
    pub used: HashMap<Hash, u64>,
    pub gets: Vec<Get>,
    /// Read after the writes before them land or fail.
    pub pages: Vec<PageRead>,
    /// As `pages`.
    pub mentions: Vec<MentionRead>,
}

impl Batch {
    fn is_empty(&self) -> bool {
        self.lines.is_empty()
            && self.reads.is_empty()
            && self.book.is_none()
            && self.used.is_empty()
            && self.gets.is_empty()
            && self.pages.is_empty()
            && self.mentions.is_empty()
    }

    /// Puts back, first, what the writer took and did not finish: writes
    /// the disk refused, and part reads whose blob still waits for it.
    fn put_back(&mut self, mut taken: Batch) {
        // A book queued meanwhile is newer.
        if self.book.is_none() {
            self.book = taken.book;
        }
        taken.lines.append(&mut self.lines);
        self.lines = taken.lines;
        taken.gets.append(&mut self.gets);
        self.gets = taken.gets;
        for (hash, at) in taken.used {
            self.used.entry(hash).or_insert(at);
        }
        for (at, seq) in taken.reads {
            self.reads.entry(at).or_insert(seq);
        }
    }
}

/// How far the disk got with the writes the hub waits on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    /// The number of the newest book on the disk.
    pub book: u64,
    /// The seq of the newest line that the disk is done with:
    /// `Writes::take_ends` says what became of each queued up to it.
    pub chat: u64,
    /// How many puts the disk took or refused.
    pub puts: u64,
}

#[derive(Default)]
struct Queue {
    waiting: Batch,
    /// In the order the hub changed its index, but for a drop the disk
    /// refused, which goes last.
    blobs: VecDeque<BlobWrite>,
    /// How many books were ever queued: the last one's number.
    queued: u64,
    saved: watch::Sender<Saved>,
    /// The end of each line the disk is done with, in seq order, until the
    /// hub takes it. The hub holds each, so at most its `WRITES`.
    ends: Vec<(u64, LineEnd)>,
    /// What became of the last put, until the hub takes it.
    put_end: Option<PutEnd>,
    closed: bool,
    /// The writer is gone: a blob job finds no one to answer it.
    ended: bool,
}

impl Queue {
    /// Notes what a committed transaction kept: the lines that have `ends`,
    /// and the book numbered `book`.
    fn landed(&mut self, ends: Vec<(u64, LineEnd)>, book: Option<u64>) {
        let last = ends.last().map(|(seq, _)| *seq);
        // Before `saved` moves, which wakes the hub.
        self.ends.extend(ends);
        self.saved.send_if_modified(|saved| {
            let before = *saved;
            saved.chat = last.unwrap_or(saved.chat);
            saved.book = book.unwrap_or(saved.book);
            *saved != before
        });
    }

    /// Whether a put of the blob waits.
    fn puts(&self, hash: Hash) -> bool {
        (self.blobs.iter()).any(|w| matches!(w, BlobWrite::Put(put, _) if put.hash == hash))
    }

    fn end_put(&mut self, end: PutEnd) {
        // Before `saved` moves, which wakes the hub.
        self.put_end = Some(end);
        self.saved.send_modify(|saved| saved.puts += 1);
    }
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

    /// Takes all that is queued as a disk that held nothing before would,
    /// but answers no read, for hub unit tests.
    #[cfg(test)]
    pub fn land(&self) {
        let mut q = self.shared.0.lock().unwrap();
        let batch = std::mem::take(&mut q.waiting);
        q.blobs.clear();
        let end = |line: &Line| match line {
            Line::Chat(..) | Line::Presence(..) => LineEnd::Kept(None),
            Line::Recall(_) => LineEnd::Recall(RecallEnd::Nothing),
        };
        let ends = batch.lines.iter().map(|l| (l.seq(), end(l))).collect();
        let book = q.queued;
        q.landed(ends, Some(book));
    }

    /// Queues a line, whose news the hub holds until `take_ends` gives its
    /// end: the hub queues them in seq order and holds at most its `WRITES`.
    pub fn send(&self, line: Line) {
        let mut q = self.shared.0.lock().unwrap();
        q.waiting.lines.push_back(line);
        self.shared.1.notify_one();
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
    /// still waiting, and gives its number.
    pub fn send_book(&self, book: Book) -> u64 {
        let mut q = self.shared.0.lock().unwrap();
        q.queued += 1;
        q.waiting.book = Some(book);
        self.shared.1.notify_one();
        q.queued
    }

    /// The number of the last book queued, which the disk has once
    /// `saved` reaches it.
    pub fn last_book(&self) -> u64 {
        self.shared.0.lock().unwrap().queued
    }

    /// How far the disk got, which changes as it does.
    pub fn saved(&self) -> watch::Receiver<Saved> {
        self.shared.0.lock().unwrap().saved.subscribe()
    }

    /// The end of each line the disk was done with since the last call, by
    /// seq and in that order. Each is here before `saved` passes it.
    pub fn take_ends(&self) -> Vec<(u64, LineEnd)> {
        std::mem::take(&mut self.shared.0.lock().unwrap().ends)
    }

    /// What became of the last put, once; `None` while it waits. The put's
    /// request ends only after this has it.
    pub fn take_put_end(&self) -> Option<PutEnd> {
        self.shared.0.lock().unwrap().put_end.take()
    }

    /// Notes when a message named the blob or a client fetched it. One
    /// time per blob waits, so the queue stays as large as the index.
    pub fn used(&self, hash: Hash, at: u64) {
        self.shared.0.lock().unwrap().waiting.used.insert(hash, at);
        self.shared.1.notify_one();
    }

    /// Keeps a blob that the index took, in place of the `evicted` ones it
    /// dropped for it. The hub queues the next put only once `take_put_end`
    /// gave this one's end.
    pub fn put(&self, put: Put, evicted: Vec<Hash>) {
        let mut q = self.shared.0.lock().unwrap();
        if !q.ended {
            q.blobs.push_back(BlobWrite::Put(put, evicted));
            self.shared.1.notify_one();
        }
    }

    /// Drops blobs that the index dropped.
    pub fn unblob(&self, hashes: impl IntoIterator<Item = Hash>) {
        let mut q = self.shared.0.lock().unwrap();
        if !q.ended {
            q.blobs.extend(hashes.into_iter().map(BlobWrite::Drop));
            self.shared.1.notify_one();
        }
    }

    /// Queues a read of the mentions a login hears of.
    pub fn mentions(&self, read: MentionRead) {
        let mut q = self.shared.0.lock().unwrap();
        if !q.ended {
            q.waiting.mentions.push(read);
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
    /// Whether the book that waits has everyone whose read marks wait, for
    /// hub unit tests.
    #[cfg(test)]
    pub fn marks_have_members(&self) -> bool {
        let q = self.shared.0.lock().unwrap();
        let has = |id| (q.waiting.book.iter()).any(|b| b.members.contains_key(id));
        q.waiting.reads.keys().all(|(user, _)| has(user))
    }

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

/// Whether `db` names a database that SQLite keeps in memory, with no file.
fn in_memory(db: &Path) -> bool {
    db == Path::new(":memory:") || db.as_os_str().is_empty()
}

/// Where a `Put`'s bytes wait while they come: beside the database, on
/// its disk, as a temporary directory may live in memory. A database
/// kept in memory has no disk, so the system's temporary directory
/// serves.
pub fn incoming(db: &Path) -> io::Result<PathBuf> {
    if in_memory(db) {
        return Ok(std::env::temp_dir());
    }
    let file = fs::canonicalize(db)?;
    Ok(file.parent().unwrap_or(Path::new("/")).to_owned())
}

fn acquire_lock(path: &Path) -> io::Result<DbLock> {
    if in_memory(path) {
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

/// Makes the empty file of a new database, which this account alone may
/// read: SQLite would make one the umask opens to every account. The -wal
/// and -shm files take its mode.
fn create_private(path: &Path) -> io::Result<()> {
    let mut file = OpenOptions::new();
    file.append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
    file.open(path).map(drop)
}

/// Opens the database exclusively and refuses one of another schema
/// untouched. It creates the schema in an empty one, or brings one from
/// `OLDEST` on up to date, in one transaction, so a step that fails leaves
/// it as it was. Before it brings one up, it copies it beside itself, as
/// `copy_before_migration` says. `seed` names the initial channels, in
/// order, of a new database; an existing database keeps its own.
pub fn open(path: &Path, seed: &[String]) -> io::Result<(Connection, DbLock)> {
    let lock = acquire_lock(path)?;
    if !in_memory(path) && !path.exists() {
        create_private(path)?;
    }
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
    let from = if new {
        create(&schema, seed).map_err(io::Error::other)?;
        OLDEST
    } else {
        version
    };
    for step in &STEPS[(from - OLDEST) as usize..] {
        step(&schema)?;
    }
    schema
        .pragma_update(None, "user_version", VERSION)
        .map_err(io::Error::other)?;
    schema.commit().map_err(io::Error::other)?;
    Ok((db, lock))
}

/// Copies the database that `path` leads to, of schema `version`, to
/// `<name>.schema-<version>.<unix ms>.bak` beside it, and deletes all but
/// the newest `KEPT_COPIES` such copies. A migration may lose what a later
/// release finds it needed; the copy keeps it, and the copy's name says
/// which build reads it. A copy that fails refuses the migration.
fn copy_before_migration(path: &Path, version: i32) -> io::Result<()> {
    let path = &fs::canonicalize(path)?;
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
    log(format_args!(
        "howl-server: copied {} (schema {version}) to {} before the migration to schema {VERSION}",
        path.display(),
        to.display()
    ));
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
            log(format_args!(
                "howl-server: cannot delete {}: {e}",
                copy.display()
            ));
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

/// Schema 2: the extensions, their links, and the bot mark of a message.
fn extensions(db: &Transaction) -> io::Result<()> {
    db.execute_batch(
        "-- wants, granted and decided hold Scopes bits. approver is NULL
         -- until an admin sets the grant; at is when one did, or when it
         -- registered. new_name is a name that waits for an admin.
         CREATE TABLE extension (
             user BLOB PRIMARY KEY,
             name TEXT NOT NULL,
             new_name TEXT,
             avatar BLOB,
             version TEXT NOT NULL,
             wants INTEGER NOT NULL,
             granted INTEGER NOT NULL,
             decided INTEGER NOT NULL,
             enabled INTEGER NOT NULL,
             approver BLOB,
             at INTEGER NOT NULL
         ) STRICT;
         -- creator is NULL for a link the operator asked for.
         CREATE TABLE extension_link (
             token BLOB PRIMARY KEY,
             creator BLOB,
             expires INTEGER NOT NULL
         ) STRICT;
         ALTER TABLE chat ADD COLUMN bot INTEGER NOT NULL DEFAULT 0;",
    )
    .map_err(io::Error::other)
}

/// Schema 3: what each extension says it does, its commands, and the
/// command a message invokes.
fn commands(db: &Transaction) -> io::Result<()> {
    db.execute_batch(
        "ALTER TABLE extension ADD COLUMN about TEXT NOT NULL DEFAULT '';
         -- Each extension's commands, in their order from 0.
         CREATE TABLE extension_command (
             user BLOB NOT NULL,
             position INTEGER NOT NULL,
             name TEXT NOT NULL,
             args TEXT NOT NULL,
             about TEXT NOT NULL,
             PRIMARY KEY (user, position)
         ) STRICT, WITHOUT ROWID;
         -- Both NULL for a message that invokes no command.
         ALTER TABLE chat ADD COLUMN command_bot BLOB;
         ALTER TABLE chat ADD COLUMN command_name TEXT;",
    )
    .map_err(io::Error::other)
}

/// Schema 4: the presence lines of each channel.
fn presence(db: &Transaction) -> io::Result<()> {
    db.execute_batch(
        "-- id is the line's seq, from the numbers of chat messages. A change
         -- of channel is a row in each channel, each with a seq of its own.
         -- Both from_ columns are NULL for a member who was offline, both
         -- to_ ones for one who went offline.
         CREATE TABLE presence (
             id INTEGER PRIMARY KEY,
             channel INTEGER NOT NULL,
             user BLOB NOT NULL,
             name TEXT NOT NULL,
             color INTEGER NOT NULL,
             at INTEGER NOT NULL,
             from_channel INTEGER,
             from_voice INTEGER,
             to_channel INTEGER,
             to_voice INTEGER,
             CHECK ((from_channel IS NULL) = (from_voice IS NULL)),
             CHECK ((to_channel IS NULL) = (to_voice IS NULL))
         ) STRICT;
         CREATE INDEX presence_by_channel ON presence (channel, id);",
    )
    .map_err(io::Error::other)
}

/// Schema 5: the message each message replies to, the recalls, and the
/// stickers.
fn replies_recalls_and_stickers(db: &Transaction) -> io::Result<()> {
    db.execute_batch(
        "-- reply is the id of the message it replies to, in the same
         -- channel. recalled is the recall's number, from the numbers of
         -- the messages, and recalled_by 0 for the author, 1 for an admin;
         -- both NULL while it is not recalled. A recalled message keeps its
         -- sender, name, color, at, say_id and bot, and nothing else.
         ALTER TABLE chat ADD COLUMN reply INTEGER;
         ALTER TABLE chat ADD COLUMN recalled INTEGER;
         ALTER TABLE chat ADD COLUMN recalled_by INTEGER
             CHECK ((recalled IS NULL) = (recalled_by IS NULL));
         CREATE INDEX chat_by_reply ON chat (reply) WHERE reply IS NOT NULL;
         CREATE INDEX chat_by_recall ON chat (recalled) WHERE recalled IS NOT NULL;
         -- Whether a message still names a blob.
         CREATE INDEX chat_by_image ON chat (image) WHERE image IS NOT NULL;
         CREATE INDEX chat_by_thumb ON chat (thumb) WHERE thumb IS NOT NULL;
         CREATE INDEX chat_by_file ON chat (file) WHERE file IS NOT NULL;
         -- A message with a sticker has no picture, and width and height
         -- are the sticker's.
         ALTER TABLE chat ADD COLUMN sticker BLOB;
         CREATE INDEX chat_by_sticker ON chat (sticker) WHERE sticker IS NOT NULL;
         -- Whether width and height are those of a WebP, else of a JPEG. A
         -- WebP kept before is a file of no sides until it is put again.
         ALTER TABLE blob ADD COLUMN webp INTEGER NOT NULL DEFAULT 0;
         -- The server's set, by the order added.
         CREATE TABLE sticker (
             hash BLOB PRIMARY KEY,
             position INTEGER NOT NULL,
             width INTEGER NOT NULL,
             height INTEGER NOT NULL
         ) STRICT;",
    )
    .map_err(io::Error::other)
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
        let mut commands: HashMap<UserId, Vec<Command>> = HashMap::new();
        let listed: Vec<(UserId, Command)> = query_all(
            db,
            "SELECT user, name, args, about FROM extension_command ORDER BY user, position",
            |row| {
                let command = Command {
                    name: row.get(1)?,
                    args: row.get(2)?,
                    about: row.get(3)?,
                };
                Ok((UserId(row.get(0)?), command))
            },
        )?;
        for (id, command) in listed {
            commands.entry(id).or_default().push(command);
        }
        let extensions = query_all(
            db,
            "SELECT user, name, avatar, version, wants, granted, decided, enabled, approver, at,
                 new_name, about
             FROM extension",
            |row| {
                let extension = Extension {
                    name: row.get(1)?,
                    avatar: row.get::<_, Option<_>>(2)?.map(Hash),
                    version: row.get(3)?,
                    wants: Scopes(row.get(4)?),
                    grant: Scopes(row.get(5)?),
                    decided: Scopes(row.get(6)?),
                    enabled: row.get(7)?,
                    by: row.get::<_, Option<[u8; 32]>>(8)?.map(UserId),
                    at: row.get::<_, i64>(9)? as u64,
                    new_name: row.get(10)?,
                    about: row.get(11)?,
                    commands: commands.remove(&UserId(row.get(0)?)).unwrap_or_default(),
                };
                Ok((UserId(row.get(0)?), extension))
            },
        )?;
        let links: HashMap<Token, ExtensionLink> = query_all(
            db,
            "SELECT token, creator, expires FROM extension_link",
            |row| {
                let link = ExtensionLink {
                    creator: row.get::<_, Option<[u8; 32]>>(1)?.map(UserId),
                    expires: row.get::<_, i64>(2)? as u64,
                };
                Ok((Token(row.get(0)?), link))
            },
        )?;
        let stickers = query_all(
            db,
            "SELECT hash, width, height FROM sticker ORDER BY position",
            |row| {
                Ok(Sticker {
                    hash: Hash(row.get(0)?),
                    width: row.get(1)?,
                    height: row.get(2)?,
                })
            },
        )?;
        let mut book = Book::new(info, members, invites.collect());
        book.stickers = stickers;
        book.bans = bans;
        book.extensions = extensions;
        book.extension_links = (links.into_iter())
            .filter(|(_, l)| now_ms < l.expires)
            .collect();
        book.last_channel = book.last_channel.max(last_channel);
        Ok(book)
    };
    read().map_err(io::Error::other)
}

/// The last wire revision whose peers read neither recalled messages nor
/// stickers.
pub const PLAIN_REV: u16 = RECALL_REV - 1;
const _: () = assert!(STICKERS_REV == RECALL_REV);

/// Each channel's last `HISTORY` messages and last `PRESENCE_LINES`
/// presence lines, and its last `HISTORY` messages that a peer of
/// `PLAIN_REV` reads, oldest first.
#[allow(clippy::type_complexity)]
pub fn recent(
    db: &Connection,
) -> io::Result<(
    HashMap<ChannelId, VecDeque<Chat>>,
    HashMap<ChannelId, VecDeque<Presence>>,
    HashMap<ChannelId, VecDeque<Chat>>,
)> {
    let read = || -> rusqlite::Result<_> {
        let ids: Vec<_> = query_all(db, "SELECT id FROM channel", |row| {
            row.get(0).map(ChannelId)
        })?;
        let mut chats = HashMap::new();
        let mut events = HashMap::new();
        let mut plain = HashMap::new();
        for id in ids {
            chats.insert(id, older(db, id, u64::MAX, HISTORY, WIRE_REV)?.0);
            events.insert(id, older_events(db, id, u64::MAX, PRESENCE_LINES)?.0);
            plain.insert(id, older(db, id, u64::MAX, HISTORY, PLAIN_REV)?.0);
        }
        Ok((chats, events, plain))
    };
    read().map_err(io::Error::other)
}

/// The columns `chat_row` reads, in its order.
const CHAT_COLUMNS: &str = "chat.id, chat.sender, chat.name, chat.at, chat.text, chat.image,
    chat.thumb, chat.width, chat.height, chat.file, chat.file_name, chat.file_size, chat.color,
    chat.say_id, chat.bot, chat.command_bot, chat.command_name, chat.reply, chat.recalled_by,
    chat.sticker";

/// A message from the columns `CHAT_COLUMNS` names, without what `complete`
/// adds: its mentions, and what its quote shows.
fn chat_row(row: &rusqlite::Row) -> rusqlite::Result<Chat> {
    let image = match (row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?) {
        (Some(full), Some(thumb), Some(width), Some(height)) => Some(Picture {
            full: Hash(full),
            thumb: Hash(thumb),
            width,
            height,
        }),
        _ => None,
    };
    let sticker = match (row.get(19)?, row.get(7)?, row.get(8)?) {
        (Some(hash), Some(width), Some(height)) => Some(Sticker {
            hash: Hash(hash),
            width,
            height,
        }),
        _ => None,
    };
    let file = match (row.get(9)?, row.get(10)?, row.get(11)?) {
        (Some(hash), Some(name), Some(size)) => Some(ChatFile {
            hash: Hash(hash),
            name,
            size,
        }),
        _ => None,
    };
    Ok(Chat {
        seq: row.get::<_, i64>(0)? as u64,
        from: UserId(row.get(1)?),
        say_id: SayId(row.get(13)?),
        name: row.get(2)?,
        color: color(row, 12)?,
        at: row.get::<_, i64>(3)? as u64,
        text: row.get(4)?,
        mentions: Vec::new(),
        image,
        file,
        bot: row.get(14)?,
        command: match (row.get(15)?, row.get(16)?) {
            (Some(bot), Some(name)) => Some(Invoke {
                bot: UserId(bot),
                name,
            }),
            _ => None,
        },
        reply: (row.get::<_, Option<i64>>(17)?).map(|seq| Quote {
            seq: seq as u64,
            said: None,
        }),
        recalled: (row.get::<_, Option<bool>>(18)?).map(|admin| match admin {
            true => RecalledBy::Admin,
            false => RecalledBy::Author,
        }),
        sticker,
    })
}

/// Adds to a message `chat_row` read its mentions, and to its quote what
/// that shows.
fn complete(db: &Connection, chat: &mut Chat) -> rusqlite::Result<()> {
    chat.mentions = mentions(db, chat.seq)?;
    if let Some(reply) = &chat.reply {
        chat.reply = quote(db, reply.seq)?;
    }
    Ok(())
}

/// The quote of the message `seq`, as the message is now.
fn quote(db: &Connection, seq: u64) -> rusqlite::Result<Option<Quote>> {
    db.prepare_cached(&format!("SELECT {CHAT_COLUMNS} FROM chat WHERE id = ?1"))?
        .query_row([seq as i64], |row| {
            let said = chat_row(row)?.excerpt();
            Ok(Quote { seq, said })
        })
        .optional()
}

/// The channel's last `limit` messages before the seq `before` that a peer
/// of `rev` reads, oldest first, and whether the first of them is the first
/// such message. A peer before `RECALL_REV` reads no recalled one, and one
/// before `STICKERS_REV` no sticker: a page of those alone would come to it
/// empty, with nothing to page on from.
pub fn older(
    db: &Connection,
    channel: ChannelId,
    before: u64,
    limit: usize,
    rev: u16,
) -> rusqlite::Result<(VecDeque<Chat>, bool)> {
    let mut query = db.prepare_cached(&format!(
        "SELECT {CHAT_COLUMNS} FROM chat
         WHERE channel = ?1 AND id < ?2 AND (?4 OR recalled IS NULL)
             AND (?5 OR sticker IS NULL)
         ORDER BY id DESC LIMIT ?3"
    ))?;
    let before = before.min(i64::MAX as u64) as i64;
    let (recalled, stickers) = (rev >= RECALL_REV, rev >= STICKERS_REV);
    let limits = params![channel.0, before, limit as i64 + 1, recalled, stickers];
    let rows = query.query_map(limits, chat_row)?;
    let mut chats = rows.collect::<rusqlite::Result<VecDeque<_>>>()?;
    let first = chats.len() <= limit;
    chats.truncate(limit);
    for chat in &mut chats {
        complete(db, chat)?;
    }
    chats.make_contiguous().reverse();
    Ok((chats, first))
}

/// The channel's last `limit` presence lines before the seq `before`,
/// oldest first, and whether the first of them is the channel's first.
pub fn older_events(
    db: &Connection,
    channel: ChannelId,
    before: u64,
    limit: usize,
) -> rusqlite::Result<(VecDeque<Presence>, bool)> {
    let mut query = db.prepare_cached(
        "SELECT id, user, name, color, at, from_channel, from_voice, to_channel, to_voice
         FROM presence WHERE channel = ?1 AND id < ?2 ORDER BY id DESC LIMIT ?3",
    )?;
    let before = before.min(i64::MAX as u64) as i64;
    let spot = |row: &rusqlite::Row, i| -> rusqlite::Result<Option<Spot>> {
        let channel: Option<u32> = row.get(i)?;
        let voice: Option<bool> = row.get(i + 1)?;
        Ok(channel.zip(voice).map(|(channel, voice)| Spot {
            channel: ChannelId(channel),
            voice,
        }))
    };
    let rows = query.query_map(params![channel.0, before, limit as i64 + 1], |row| {
        Ok(Presence {
            seq: row.get::<_, i64>(0)? as u64,
            user: UserId(row.get(1)?),
            name: row.get(2)?,
            color: color(row, 3)?,
            at: row.get::<_, i64>(4)? as u64,
            from: spot(row, 5)?,
            to: spot(row, 7)?,
        })
    })?;
    let mut events = rows.collect::<rusqlite::Result<VecDeque<_>>>()?;
    let first = events.len() <= limit;
    events.truncate(limit);
    events.make_contiguous().reverse();
    Ok((events, first))
}

/// The channel's lines before the seq `before` that a peer of `rev` reads:
/// the newest ones with at most `limits` messages and presence lines.
pub fn page(
    db: &Connection,
    channel: ChannelId,
    before: u64,
    (chats, presences): (usize, usize),
    rev: u16,
) -> rusqlite::Result<Lines> {
    let chats = older(db, channel, before, chats, rev)?;
    let events = match rev >= PRESENCE_REV {
        true => older_events(db, channel, before, presences)?,
        false => (VecDeque::new(), true),
    };
    Ok(lines(chats, events))
}

/// `chats` and `events`, each the newest of its kind before one bound and
/// oldest first, with whether each reaches the channel's first: without
/// the lines of either kind older than the oldest of a kind that does
/// not, so none between them is left out. Read with more presence lines
/// than messages, it drops a message only when every presence line read
/// is newer and more lie before them.
pub fn lines(
    (mut chats, chats_start): (VecDeque<Chat>, bool),
    (mut events, events_start): (VecDeque<Presence>, bool),
) -> Lines {
    let floor = |start: bool, oldest: Option<u64>| (!start).then_some(oldest).flatten();
    let floor = floor(chats_start, chats.front().map(|c| c.seq))
        .max(floor(events_start, events.front().map(|e| e.seq)));
    if let Some(floor) = floor {
        chats.retain(|c| c.seq >= floor);
        events.retain(|e| e.seq >= floor);
    }
    Lines {
        chats,
        events,
        start: chats_start && events_start,
    }
}

/// What each member has read.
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
        Ok(Reads::new(marks))
    };
    read().map_err(io::Error::other)
}

/// What `read` asks, from the disk.
fn unread_mentions(db: &Connection, read: &MentionRead) -> rusqlite::Result<Vec<Posted>> {
    let MentionRead {
        user, rev, marks, ..
    } = read;
    // The scan reads no text: only the messages kept are read whole.
    let oldest = marks.values().min().copied().unwrap_or(u64::MAX);
    // A reply to a recalled message shows no author, so it calls on no one,
    // as `Chat::names` says. A sticker calls on someone only as a reply, and
    // a recalled message on no one.
    let mut scan = db.prepare_cached(
        "SELECT mention.seq, chat.channel FROM mention JOIN chat ON chat.id = mention.seq
         WHERE mention.user = ?1 AND mention.seq > ?2 AND chat.sender != ?1
         UNION
         SELECT chat.id, chat.channel FROM chat INDEXED BY chat_by_reply
             JOIN chat AS original ON original.id = chat.reply
         WHERE chat.reply IS NOT NULL AND chat.id > ?2 AND chat.sender != ?1
             AND original.sender = ?1 AND original.recalled IS NULL
             AND (?3 OR chat.sticker IS NULL)
         ORDER BY 1 DESC",
    )?;
    let oldest = oldest.min(i64::MAX as u64) as i64;
    let mut rows = scan.query(params![user.0, oldest, *rev >= STICKERS_REV])?;
    let mut kept: Vec<(u64, ChannelId)> = Vec::new();
    while kept.len() < KEPT_MENTIONS
        && let Some(row) = rows.next()?
    {
        let (seq, channel) = (row.get::<_, i64>(0)? as u64, ChannelId(row.get(1)?));
        if marks.get(&channel).is_some_and(|mark| seq > *mark) {
            kept.push((seq, channel));
        }
    }
    let mut whole = db.prepare_cached(&format!("SELECT {CHAT_COLUMNS} FROM chat WHERE id = ?1"))?;
    // Oldest first: the scan found them newest first.
    (kept.into_iter().rev())
        .map(|(seq, channel)| {
            let mut chat = whole.query_row([seq as i64], chat_row)?;
            complete(db, &mut chat)?;
            Ok(Posted { channel, chat })
        })
        .collect()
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

/// The newest recalls, oldest first, each with its number: one more than a
/// login may hear of, so that `Recalls` knows whether it left any out.
pub fn recalls(db: &Connection) -> io::Result<Recalls> {
    let read = || -> rusqlite::Result<Vec<_>> {
        let mut query = db.prepare(&format!(
            "SELECT {CHAT_COLUMNS}, chat.recalled, chat.channel FROM chat
             WHERE recalled IS NOT NULL ORDER BY recalled DESC LIMIT ?1"
        ))?;
        let mut newest = query
            .query_map([KEPT_RECALLS as i64 + 1], |row| {
                let posted = Posted {
                    channel: ChannelId(row.get(21)?),
                    chat: chat_row(row)?,
                };
                Ok((row.get::<_, i64>(20)? as u64, posted))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        newest.reverse();
        let with_last = |(number, posted): (u64, Posted)| {
            let last = last_left(db, posted.channel, i64::MAX as u64)?;
            Ok((number, posted, last))
        };
        newest.into_iter().map(with_last).collect()
    };
    let mut recalls = Recalls::default();
    for (number, posted, last) in read().map_err(io::Error::other)? {
        recalls.add(number, posted, last);
    }
    Ok(recalls)
}

/// Every blob kept, without its bytes.
pub fn blobs(db: &Connection) -> io::Result<HashMap<Hash, Meta>> {
    query_all(
        db,
        "SELECT hash, width, height, size, used, webp FROM blob",
        |row| {
            let format = match row.get(5)? {
                true => Format::Webp,
                false => Format::Jpeg,
            };
            let (width, height) = (row.get(1)?, row.get(2)?);
            let image = Image {
                format,
                width,
                height,
            };
            let meta = Meta {
                image: ((width, height) != (0, 0)).then_some(image),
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
        .query_row(
            "SELECT max((SELECT coalesce(max(id), 0) FROM chat),
                        (SELECT coalesce(max(id), 0) FROM presence),
                        (SELECT coalesce(max(recalled), 0) FROM chat))",
            [],
            |row| row.get(0),
        )
        .map_err(io::Error::other)?;
    Ok((kept as u64 + 1).max(now_ms))
}

/// Starts the thread that writes behind the hub and reads blob parts and pages
/// of chat for the links. It ends when the hub drops `Writes`, after it
/// has written all that is queued, or with an error if the disk still
/// refuses a write then. It holds `lock` until it has closed `db`.
pub fn writer(mut db: Connection, lock: DbLock) -> (Writes, thread::JoinHandle<io::Result<()>>) {
    let (writes, shared) = Writes::new();
    let thread = thread::spawn(move || {
        let (queue, wake) = &*shared;
        let mut refused = false;
        let result = loop {
            let mut q = queue.lock().unwrap();
            if refused {
                q = wake.wait_timeout_while(q, RETRY, |q| !q.closed).unwrap().0;
            }
            while q.waiting.is_empty() && q.blobs.is_empty() && !q.closed {
                q = wake.wait(q).unwrap();
            }
            if q.waiting.is_empty() && q.blobs.is_empty() {
                break Ok(());
            }
            let mut batch = std::mem::take(&mut q.waiting);
            // The writer takes the last book queued.
            let last = q.queued;
            drop(q);
            let mut error = match write_batch(&mut db, &mut batch) {
                Ok(Landed { ends, book }) => {
                    let mut q = queue.lock().unwrap();
                    q.landed(ends, book.is_ok().then_some(last));
                    book.err()
                }
                Err(e) => Some(e),
            };
            // Once `saved` covers this commit: a login that hears of a
            // message from the disk finds the hub has posted it.
            read_batch(&db, &mut batch, |hash| queue.lock().unwrap().puts(hash));
            // One blob a round, so chat waits for one at most. After a
            // refused batch too: the file of a put that waits takes room on
            // the same disk, so a full one may take the batch only once the
            // put went.
            let mut settled = false;
            if !error.as_ref().is_some_and(is_locked) {
                match write_next_blob(&mut db, queue) {
                    Ok(wrote) => settled = wrote,
                    Err(e) => error = error.or(Some(e)),
                }
            }
            let mut q = queue.lock().unwrap();
            q.waiting.put_back(batch);
            refused = error.is_some();
            if let Some(e) = error {
                let w = &q.waiting;
                let book = if w.book.is_some() {
                    "the members, "
                } else {
                    ""
                };
                let (mut chats, mut events, mut recalls) = (0, 0, 0);
                for line in &w.lines {
                    *match line {
                        Line::Chat(..) => &mut chats,
                        Line::Presence(..) => &mut events,
                        Line::Recall(_) => &mut recalls,
                    } += 1;
                }
                let waiting = format!(
                    "{book}{chats} chat messages, {events} presence lines, {recalls} recalls \
                     and {} blob writes",
                    q.blobs.len()
                );
                if q.closed && !settled {
                    break Err(io::Error::other(format!("{waiting} were not saved: {e}")));
                }
                // Not with the queue held, or a log that blocks holds the hub.
                drop(q);
                log(format_args!("{waiting} wait for the disk: {e}"));
            }
        };
        let mut q = queue.lock().unwrap();
        q.ended = true;
        let unanswered = (std::mem::take(&mut q.waiting), std::mem::take(&mut q.blobs));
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
            Ok(_) => log(format_args!(
                "the server database was not checkpointed: another connection reads it, \
                 so the newest changes may be only in its -wal file"
            )),
            Err(e) => log(format_args!(
                "the server database was not checkpointed: {e}"
            )),
        }
        drop(db);
        drop(lock);
        result
    });
    (writes, thread)
}

/// What a committed transaction made of its batch.
pub struct Landed {
    /// Of each line, in seq order.
    pub ends: Vec<(u64, LineEnd)>,
    /// Why the book did not land, if it did not: it stays in the batch.
    pub book: rusqlite::Result<()>,
}

/// Whether another connection's lock kept the write from the disk, which
/// takes it once the lock goes.
fn is_locked(e: &rusqlite::Error) -> bool {
    e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
}

/// Writes what waits in one transaction, as a commit costs far more than a
/// row. Each line fails on its own, and the book lands whole or not at all.
/// What did not land stays in `batch`, but for the lines dropped: all of it
/// with an error when the transaction failed.
pub fn write_batch(db: &mut Connection, batch: &mut Batch) -> rusqlite::Result<Landed> {
    let mut write = || -> rusqlite::Result<Landed> {
        let mut tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ends = write_lines(&mut tx, &batch.lines)?;
        // Before the book, which drops the marks of those no longer
        // members.
        for ((user, channel), seq) in &batch.reads {
            tx.prepare_cached(
                "INSERT OR REPLACE INTO read (user, channel, seq) VALUES (?1, ?2, ?3)",
            )?
            .execute(params![user.0, channel.0, *seq as i64])?;
        }
        let members = match &batch.book {
            Some(book) => {
                let saved = tx.savepoint().and_then(|sp| {
                    write_book(&sp, book)?;
                    sp.commit()
                });
                match saved {
                    // As for a line. The commit would fail too, but not say
                    // why.
                    Err(e) if tx.is_autocommit() => return Err(e),
                    saved => saved,
                }
            }
            None => Ok(()),
        };
        for (hash, at) in &batch.used {
            tx.prepare_cached("UPDATE blob SET used = ?2 WHERE hash = ?1")?
                .execute(params![hash.0, *at as i64])?;
        }
        tx.commit()?;
        Ok(Landed {
            ends,
            book: members,
        })
    };
    write().inspect(|landed| {
        batch.lines.clear();
        batch.reads.clear();
        batch.used.clear();
        if landed.book.is_ok() {
            batch.book = None;
        }
    })
}

/// Writes each line in a savepoint of its own, in seq order: so a recall
/// comes after the message it takes away. Gives the end of each, in order.
fn write_lines(
    tx: &mut Transaction,
    lines: &VecDeque<Line>,
) -> rusqlite::Result<Vec<(u64, LineEnd)>> {
    let mut ends = Vec::with_capacity(lines.len());
    for line in lines {
        let saved = tx.savepoint().and_then(|sp| {
            let end = match line {
                Line::Chat(channel, chat) => {
                    apply_chat(&sp, *channel, chat)?;
                    LineEnd::Kept(None)
                }
                Line::Presence(channel, presence) => {
                    apply_presence(&sp, *channel, presence)?;
                    LineEnd::Kept(None)
                }
                Line::Recall(recall) => LineEnd::Recall(apply_recall(&sp, recall)?),
            };
            sp.commit()?;
            Ok(end)
        });
        let end = match saved {
            Ok(end) => end,
            // SQLite ended the whole transaction with it, as it may on a full
            // disk: the lines before it are gone, and any after it would land
            // on its own.
            Err(e) if tx.is_autocommit() => return Err(e),
            Err(e) => {
                let what = match line {
                    Line::Chat(..) => "a chat message",
                    Line::Presence(..) => "a presence line",
                    Line::Recall(_) => "a recall",
                };
                log(format_args!("{what} was not saved: {e}"));
                LineEnd::Dropped
            }
        };
        ends.push((line.seq(), end));
    }
    // After the recalls, so no quote holds what one took away.
    for (line, (seq, end)) in lines.iter().zip(&mut ends) {
        if let (Line::Chat(_, chat), LineEnd::Kept(quote)) = (line, end)
            && chat.reply.is_some()
        {
            *quote = quote_of(tx, *seq).unwrap_or_else(|e| {
                log(format_args!("the original of a reply was not read: {e}"));
                None
            });
        }
    }
    Ok(ends)
}

/// Writes the first blob write that waits, in a transaction of its own, so
/// a blob the disk refuses costs nothing else. A refused put is gone: its
/// file frees its room, and the hub hears of it through `take_put_end`. A
/// refused drop goes last, to be tried again, and the next write has its
/// turn. One that met a lock stays first. Returns whether one landed or was
/// refused for good, and fails with what waits for the disk.
fn write_next_blob(db: &mut Connection, queue: &Mutex<Queue>) -> rusqlite::Result<bool> {
    let turns = queue.lock().unwrap().blobs.len();
    let mut refused = None;
    for _ in 0..turns {
        // Only this thread takes writes out of the queue.
        let write = queue.lock().unwrap().blobs.pop_front().unwrap();
        let landed = write_blob(db, &write);
        match (write, landed) {
            (BlobWrite::Put(put, _), Ok(())) => {
                queue.lock().unwrap().end_put(PutEnd::Landed);
                let _ = put.done.send(());
                return Ok(true);
            }
            (BlobWrite::Drop(_), Ok(())) => return Ok(true),
            (write, Err(e)) if is_locked(&e) => {
                queue.lock().unwrap().blobs.push_front(write);
                return Err(e);
            }
            (BlobWrite::Put(put, _), Err(e)) => {
                log(format_args!("a blob was not saved: {e}"));
                if has_blob(db, put.hash).unwrap_or(false) {
                    queue.lock().unwrap().end_put(PutEnd::Kept);
                    let _ = put.done.send(());
                } else {
                    queue.lock().unwrap().end_put(PutEnd::Lost);
                }
                return Ok(true);
            }
            (BlobWrite::Drop(hash), Err(e)) => {
                let mut q = queue.lock().unwrap();
                // A put that waits finds the blob still kept.
                if !q.puts(hash) {
                    q.blobs.push_back(BlobWrite::Drop(hash));
                }
                refused = Some(e);
            }
        }
    }
    refused.map_or(Ok(false), Err)
}

fn write_blob(db: &mut Connection, write: &BlobWrite) -> rusqlite::Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    match write {
        BlobWrite::Put(put, evicted) => {
            // First, so the put can take the room they had.
            for hash in evicted {
                drop_blob(&tx, *hash)?;
            }
            if !evicted.contains(&put.hash) {
                apply_put(&tx, put)?;
            }
        }
        BlobWrite::Drop(hash) => drop_blob(&tx, *hash)?,
    }
    tx.commit()
}

fn drop_blob(tx: &Transaction, hash: Hash) -> rusqlite::Result<()> {
    tx.prepare_cached("DELETE FROM blob WHERE hash = ?1")?
        .execute([hash.0])?;
    tx.prepare_cached("DELETE FROM blob_part WHERE hash = ?1")?
        .execute([hash.0])?;
    Ok(())
}

fn has_blob(db: &Connection, hash: Hash) -> rusqlite::Result<bool> {
    db.prepare_cached("SELECT 1 FROM blob WHERE hash = ?1")?
        .exists([hash.0])
}

/// Answers the mentions, blob parts and pages `batch` asks for, from the
/// disk alone: after `write_batch`, so a login hears of no message the
/// disk dropped. A part of a blob that `waits` for the disk stays in
/// `batch`: it is not missing.
pub fn read_batch(db: &Connection, batch: &mut Batch, waits: impl Fn(Hash) -> bool) {
    for read in batch.mentions.drain(..) {
        let found = unread_mentions(db, &read).unwrap_or_else(|e| {
            log(format_args!("the mentions of a login were not read: {e}"));
            Vec::new()
        });
        let _ = read.found.send(found);
    }
    for get in std::mem::take(&mut batch.gets) {
        let bytes = read_part(db, get.hash, get.n);
        match &bytes {
            Ok(None) if waits(get.hash) => {
                batch.gets.push(get);
                continue;
            }
            Err(e) => log(format_args!("a blob was not read: {e}")),
            Ok(_) => {}
        }
        let _ = get.found.send(bytes);
    }
    for PageRead {
        channel,
        before,
        rev,
        found,
    } in batch.pages.drain(..)
    {
        let page = page(db, channel, before, (PAGE, PRESENCE_LINES), rev);
        if let Err(e) = &page {
            log(format_args!("a page of chat was not read: {e}"));
        }
        let _ = found.send(page);
    }
}

fn read_part(db: &Connection, hash: Hash, n: u32) -> rusqlite::Result<Option<Vec<u8>>> {
    db.prepare_cached("SELECT bytes FROM blob_part WHERE hash = ?1 AND n = ?2")?
        .query_row(params![hash.0, n], |row| row.get(0))
        .optional()
}

/// Keeps the blob's image and time, and its bytes once: a blob kept
/// already holds the same ones under its hash. The bytes go a `PART` at a
/// time, so the writer holds one part and never the whole blob.
fn apply_put(tx: &Transaction, put: &Put) -> rusqlite::Result<()> {
    let kept = has_blob(tx, put.hash)?;
    tx.prepare_cached(
        "INSERT OR REPLACE INTO blob (hash, size, width, height, used, webp)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![
        put.hash.0,
        put.meta.size,
        put.meta.image.map_or(0, |i| i.width),
        put.meta.image.map_or(0, |i| i.height),
        put.meta.used as i64,
        put.meta.image.is_some_and(|i| i.format == Format::Webp)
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

/// Lets the database grow by `bytes` and no more: past them SQLite answers
/// `SQLITE_FULL`, as on a full disk.
#[cfg(any(test, feature = "test-support"))]
pub fn leave_room(db: &Connection, bytes: u32) -> rusqlite::Result<()> {
    let ask = |pragma| db.pragma_query_value(None, pragma, |row| row.get::<_, i64>(0));
    let max = ask("page_count")? + i64::from(bytes) / ask("page_size")?;
    db.pragma_update_and_check(None, "max_page_count", max, |_| Ok(()))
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
        tx.execute("DELETE FROM presence WHERE channel = ?1", [id.0])?;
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
    tx.execute_batch(
        "DELETE FROM member; DELETE FROM invite; DELETE FROM ban;
         DELETE FROM extension; DELETE FROM extension_command; DELETE FROM extension_link;
         DELETE FROM sticker;",
    )?;
    let mut sticker = tx.prepare_cached(
        "INSERT INTO sticker (hash, position, width, height) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (position, s) in book.stickers.iter().enumerate() {
        sticker.execute(params![s.hash.0, position as u32, s.width, s.height])?;
    }
    let mut extension = tx.prepare_cached(
        "INSERT INTO extension
             (user, name, avatar, version, wants, granted, decided, enabled, approver, at,
              new_name, about)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )?;
    let mut command = tx.prepare_cached(
        "INSERT INTO extension_command (user, position, name, args, about)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (id, e) in &book.extensions {
        for (i, c) in e.commands.iter().enumerate() {
            command.execute(params![id.0, i as u32, c.name, c.args, c.about])?;
        }
        extension.execute(params![
            id.0,
            e.name,
            e.avatar.map(|h| h.0),
            e.version,
            e.wants.0,
            e.grant.0,
            e.decided.0,
            e.enabled,
            e.by.map(|b| b.0),
            e.at as i64,
            e.new_name,
            e.about
        ])?;
    }
    let mut link = tx.prepare_cached(
        "INSERT INTO extension_link (token, creator, expires) VALUES (?1, ?2, ?3)",
    )?;
    for (token, l) in &book.extension_links {
        link.execute(params![token.0, l.creator.map(|c| c.0), l.expires as i64])?;
    }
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
/// rolls back both when either fails. It keeps a reply only to a message its
/// channel holds.
fn apply_chat(tx: &Connection, channel: ChannelId, chat: &Chat) -> rusqlite::Result<()> {
    let (image, file, sticker) = (chat.image, chat.file.as_ref(), chat.sticker);
    tx.prepare_cached(
        "INSERT INTO chat (id, channel, sender, name, color, at, text, image, thumb, width,
             height, file, file_name, file_size, say_id, bot, command_bot, command_name, sticker,
             reply)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
             ?18, ?19, (SELECT id FROM chat WHERE id = ?20 AND channel = ?2))",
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
        image.map(|p| p.width).or(sticker.map(|s| s.width)),
        image.map(|p| p.height).or(sticker.map(|s| s.height)),
        file.map(|f| f.hash.0),
        file.map(|f| &f.name),
        file.map(|f| f.size),
        chat.say_id.0,
        chat.bot,
        chat.command.as_ref().map(|c| c.bot.0),
        chat.command.as_ref().map(|c| &c.name),
        sticker.map(|s| s.hash.0),
        chat.reply.as_ref().map(|q| q.seq as i64)
    ])?;
    let mut mention =
        tx.prepare_cached("INSERT INTO mention (seq, user, start, end) VALUES (?1, ?2, ?3, ?4)")?;
    for m in &chat.mentions {
        mention.execute(params![chat.seq as i64, m.user.0, m.start, m.end])?;
    }
    Ok(())
}

/// The quote the message `seq` shows, if it is a reply.
fn quote_of(db: &Connection, seq: u64) -> rusqlite::Result<Option<Quote>> {
    let original: Option<i64> = db
        .prepare_cached("SELECT reply FROM chat WHERE id = ?1")?
        .query_row([seq as i64], |row| row.get(0))
        .optional()?
        .flatten();
    match original {
        Some(original) => quote(db, original as u64),
        None => Ok(None),
    }
}

/// Takes from the message's row what `Chat::recall` takes, for its author
/// or an admin.
fn apply_recall(tx: &Connection, recall: &RecallWrite) -> rusqlite::Result<RecallEnd> {
    let (seq, channel) = (recall.seq as i64, recall.channel);
    let found = tx
        .prepare_cached(&format!(
            "SELECT {CHAT_COLUMNS} FROM chat WHERE id = ?1 AND channel = ?2"
        ))?
        .query_row(params![seq, channel.0], chat_row)
        .optional()?;
    let Some(mut chat) = found.filter(|c| c.recalled.is_none()) else {
        return Ok(RecallEnd::Nothing);
    };
    let by = match chat.from == recall.by {
        true => RecalledBy::Author,
        false if recall.admin => RecalledBy::Admin,
        false => return Ok(RecallEnd::NotYours),
    };
    let named: Vec<Hash> = chat.blobs().collect();
    chat.recall(by);
    tx.prepare_cached(
        "UPDATE chat SET text = '', image = NULL, thumb = NULL, width = NULL, height = NULL,
             file = NULL, file_name = NULL, file_size = NULL, command_bot = NULL,
             command_name = NULL, sticker = NULL, reply = NULL, recalled = ?2,
             recalled_by = ?3
         WHERE id = ?1",
    )?
    .execute(params![seq, recall.number as i64, by == RecalledBy::Admin])?;
    tx.prepare_cached("DELETE FROM mention WHERE seq = ?1")?
        .execute([seq])?;
    let mut still_named = tx.prepare_cached(
        "SELECT 1 FROM chat WHERE image = ?1
         UNION ALL SELECT 1 FROM chat WHERE thumb = ?1
         UNION ALL SELECT 1 FROM chat WHERE file = ?1
         UNION ALL SELECT 1 FROM chat WHERE sticker = ?1",
    )?;
    let mut unnamed = Vec::new();
    for hash in named {
        if !still_named.exists([hash.0])? {
            unnamed.push(hash);
        }
    }
    Ok(RecallEnd::Done(Box::new(Recalled {
        posted: Posted { channel, chat },
        last: last_left(tx, channel, recall.number)?,
        plain: older(tx, channel, recall.number, HISTORY, PLAIN_REV)?.0,
        unnamed,
    })))
}

/// The newest message of `channel` with a seq below `before` that is not
/// recalled; 0 for none.
fn last_left(db: &Connection, channel: ChannelId, before: u64) -> rusqlite::Result<u64> {
    let last = db
        .prepare_cached(
            "SELECT id FROM chat WHERE channel = ?1 AND id < ?2 AND recalled IS NULL
             ORDER BY id DESC LIMIT 1",
        )?
        .query_row(params![channel.0, before as i64], |row| {
            row.get::<_, i64>(0)
        })
        .optional()?;
    Ok(last.unwrap_or(0) as u64)
}

fn apply_presence(tx: &Connection, channel: ChannelId, p: &Presence) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "INSERT INTO presence (id, channel, user, name, color, at, from_channel, from_voice,
             to_channel, to_voice)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?
    .execute(params![
        p.seq as i64,
        channel.0,
        p.user.0,
        p.name,
        p.color.index(),
        p.at as i64,
        p.from.map(|s| s.channel.0),
        p.from.map(|s| s.voice),
        p.to.map(|s| s.channel.0),
        p.to.map(|s| s.voice)
    ])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Barrier, mpsc};

    use super::*;

    const LOBBY: ChannelId = ChannelId(1);
    const SIDE: ChannelId = ChannelId(2);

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
            bot: false,
            command: None,
            reply: None,
            recalled: None,
            sticker: None,
        }
    }

    fn meta(size: u32) -> Meta {
        Meta {
            image: Some(Image {
                format: Format::Jpeg,
                width: 1,
                height: 1,
            }),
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
        let lobby = |seq, text| Line::Chat(LOBBY, chat(seq, text));
        let mut batch = Batch {
            lines: [lobby(1, "before"), lobby(2, "lost"), lobby(3, "after")].into(),
            ..Batch::default()
        };
        let landed = write_batch(&mut db, &mut batch).unwrap();
        let kept = |seq| (seq, LineEnd::Kept(None));
        let ends = [kept(1), (2, LineEnd::Dropped), kept(3)];
        assert_eq!(landed.ends, ends, "the hub hears which");
        let saved = recent(&db).unwrap().0.remove(&LOBBY).unwrap();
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
        assert!(write_batch(&mut db, &mut batch).unwrap().book.is_err());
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
    fn heard(saved: &watch::Receiver<Saved>, number: u64, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        while Instant::now() < until {
            if saved.borrow().book >= number {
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
        let (mut db, lock) = open(&path).unwrap();
        let (id, member) = bob();
        let mut live = Book::new(
            ServerInfo::default(),
            HashMap::from([(id, member)]),
            HashMap::new(),
        );
        keep(&mut db, &live).unwrap();
        let side = Connection::open(&path).unwrap();
        side.execute_batch(REFUSE).unwrap();
        let (writes, thread) = writer(db, lock);
        let saved = writes.saved();
        live.members.clear();
        let number = writes.send_book(live.clone());
        assert!(!heard(&saved, number, RETRY + RETRY / 2));
        assert!(holds(&side, id));
        live.info.name = Some("杭州".into());
        writes.send_book(live);
        side.execute_batch("DROP TRIGGER refuse").unwrap();
        assert!(heard(&saved, number, RETRY * 4));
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
        let (mut db, lock) = open(&path).unwrap();
        let (id, member) = bob();
        let members = HashMap::from([(id, member)]);
        keep(
            &mut db,
            &Book::new(ServerInfo::default(), members, HashMap::new()),
        )
        .unwrap();
        db.execute_batch(REFUSE).unwrap();
        let (writes, thread) = writer(db, lock);
        let saved = writes.saved();
        writes.send_book(Book::default());
        drop(writes);
        let ended = thread.join().unwrap();
        assert!(ended.is_err_and(|e| e.to_string().contains("not saved")));
        assert_eq!(*saved.borrow(), Saved::default());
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
            lines: [
                Line::Chat(LOBBY, pictured.clone()),
                Line::Chat(LOBBY, filed.clone()),
                Line::Chat(ChannelId(2), chat(3, "side")),
            ]
            .into(),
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
        let kept = recent(&db).unwrap().0;
        assert_eq!(kept[&LOBBY], [pictured, filed]);
        assert!(!kept.contains_key(&ChannelId(2)));
        let (side, first) = older(&db, ChannelId(2), u64::MAX, HISTORY, WIRE_REV).unwrap();
        assert!(side.is_empty() && first, "Side's messages went with it");
    }

    /// Pages of a channel's messages lead back to its first.
    #[test]
    fn older_pages_reach_the_first_message() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("chat.db")).unwrap();
        let chats = (1..=7).map(|seq| Line::Chat(LOBBY, chat(seq * 10, "hi")));
        let mut batch = Batch {
            lines: chats
                .chain([Line::Chat(ChannelId(2), chat(5, "side"))])
                .collect(),
            ..Batch::default()
        };
        write_batch(&mut db, &mut batch).unwrap();
        let seqs = |before| {
            let (page, first) = older(&db, LOBBY, before, 3, WIRE_REV).unwrap();
            (page.iter().map(|c| c.seq).collect::<Vec<_>>(), first)
        };
        assert_eq!(seqs(u64::MAX), (vec![50, 60, 70], false));
        assert_eq!(seqs(50), (vec![20, 30, 40], false));
        assert_eq!(seqs(20), (vec![10], true));
        assert_eq!(seqs(40), (vec![10, 20, 30], true), "exactly the rest");
        assert_eq!(seqs(10), (vec![], true));
    }

    fn line(seq: u64, from: Option<(u32, bool)>, to: Option<(u32, bool)>) -> Presence {
        let spot = |s: Option<(u32, bool)>| {
            s.map(|(channel, voice)| Spot {
                channel: ChannelId(channel),
                voice,
            })
        };
        Presence {
            seq,
            user: UserId([2; 32]),
            name: "阿青".into(),
            color: Color::new(3).unwrap(),
            at: seq * 1000,
            from: spot(from),
            to: spot(to),
        }
    }

    /// A page holds a channel's messages and presence lines in one order,
    /// at most its limit of each kind and none between them left out, and
    /// reaches the start once both kinds do. Presence lines past their
    /// limit crowd older messages out; a looser limit keeps them. Without
    /// presence lines, as a peer before revision 5 reads, it holds its
    /// messages whatever lines lie between them.
    #[test]
    fn a_page_holds_messages_and_presence_lines_in_one_order() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("chat.db")).unwrap();
        // Messages 10, 20, 30; presence lines 11..=15 and 31, and one in
        // Side.
        let online = Some((1, true));
        let events = (11..=15)
            .chain([31])
            .map(|seq| Line::Presence(LOBBY, line(seq, None, online)));
        let chats = (1..=3).map(|n| Line::Chat(LOBBY, chat(n * 10, "hi")));
        let side = Line::Presence(SIDE, line(16, None, Some((2, false))));
        let mut batch = Batch {
            lines: chats.chain(events).chain([side]).collect(),
            ..Batch::default()
        };
        write_batch(&mut db, &mut batch).unwrap();
        let seqs = |before, limits, events| {
            let rev = if events { WIRE_REV } else { PRESENCE_REV - 1 };
            let lines = page(&db, LOBBY, before, limits, rev).unwrap();
            let mut seqs: Vec<u64> = lines.chats.iter().map(|c| c.seq).collect();
            seqs.extend(lines.events.iter().map(|e| e.seq));
            seqs.sort();
            (seqs, lines.start)
        };
        // The newest three presence lines reach back to 14 only.
        let tight = (3, 3);
        assert_eq!(
            seqs(u64::MAX, tight, true),
            (vec![14, 15, 20, 30, 31], false)
        );
        assert_eq!(seqs(14, tight, true), (vec![10, 11, 12, 13], true));
        assert_eq!(seqs(u64::MAX, tight, false), (vec![10, 20, 30], true));
        let all: Vec<u64> = [10, 11, 12, 13, 14, 15, 20, 30, 31].into();
        assert_eq!(seqs(u64::MAX, (3, 6), true), (all, true));
        let side = page(&db, SIDE, u64::MAX, tight, WIRE_REV).unwrap();
        assert_eq!(side.events, [line(16, None, Some((2, false)))]);
        assert!(side.chats.is_empty() && side.start);
        assert_eq!(
            recent(&db).unwrap().1[&LOBBY].back(),
            Some(&line(31, None, online))
        );
        assert_eq!(next_seq(&db, 0).unwrap(), 32, "above every line kept");
    }

    /// A channel's presence lines go with it.
    #[test]
    fn a_channel_deleted_takes_its_presence_lines() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("chat.db")).unwrap();
        let mut book = book(&db, 0).unwrap();
        let mut batch = Batch {
            lines: [Line::Presence(SIDE, line(5, None, Some((2, true))))].into(),
            ..Batch::default()
        };
        write_batch(&mut db, &mut batch).unwrap();
        book.info.channels.retain(|c| c.id != SIDE);
        keep(&mut db, &book).unwrap();
        let (side, start) = older_events(&db, SIDE, u64::MAX, HISTORY).unwrap();
        assert!(side.is_empty() && start);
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
        super::copy_before_migration(&path, VERSION).unwrap();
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
        let copy = dir.path().join(
            copies
                .iter()
                .find(|c| c.contains(&format!("schema-{VERSION}.")))
                .unwrap(),
        );
        assert_eq!(rows(&copy), before);
        let version: i32 = Connection::open(&copy)
            .unwrap()
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, VERSION);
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

    /// The copy goes where the database is, whose disk held it so far, and
    /// not beside a symbolic link that leads there.
    #[cfg(unix)]
    #[test]
    fn a_migration_copies_the_database_beside_the_file_a_link_leads_to() {
        let dir = tempfile::tempdir().unwrap();
        let (link, data) = (dir.path().join("server.db"), dir.path().join("data"));
        fs::create_dir(&data).unwrap();
        std::os::unix::fs::symlink(data.join("real.db"), &link).unwrap();
        drop(open(&link).unwrap());
        super::copy_before_migration(&link, VERSION).unwrap();
        let copies = |dir: &Path| {
            let names =
                (fs::read_dir(dir).unwrap()).map(|e| e.unwrap().file_name().into_string().unwrap());
            names.filter(|n| n.ends_with(".bak")).collect::<Vec<_>>()
        };
        assert_eq!(copies(dir.path()), [""; 0]);
        let beside = copies(&data);
        assert!(
            matches!(&beside[..], [name] if name.starts_with("real.db.schema-")),
            "{beside:?}"
        );
    }

    /// A blob on the disk reads back a `PART` at a time, and it is gone once
    /// dropped.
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
        write_blob(&mut db, &put(hash, bytes.clone(), meta).0).unwrap();
        let (reads, parts): (Vec<_>, Vec<_>) = (0..4).map(|n| get(hash, n)).unzip();
        let mut batch = Batch {
            gets: reads,
            ..Batch::default()
        };
        read_batch(&db, &mut batch, |_| false);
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
        write_blob(&mut db, &BlobWrite::Drop(hash)).unwrap();
        let mut batch = Batch {
            gets: vec![found],
            ..Batch::default()
        };
        read_batch(&db, &mut batch, |_| false);
        assert_eq!(read.blocking_recv(), Ok(Ok(None)));
        assert!(blobs(&db).unwrap().is_empty());
        // A read that fails is no answer that the blob is gone.
        db.execute_batch("DROP TABLE blob_part").unwrap();
        let (found, read) = get(hash, 0);
        let mut batch = Batch {
            gets: vec![found],
            ..Batch::default()
        };
        read_batch(&db, &mut batch, |_| false);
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
        (BlobWrite::Put(put, Vec::new()), stored)
    }

    /// Queues the blob's put, and gives what hears of it.
    fn queue_put(writes: &Writes, hash: Hash, bytes: Vec<u8>) -> oneshot::Receiver<()> {
        let (BlobWrite::Put(put, evicted), stored) = put(hash, bytes, meta(0)) else {
            unreachable!()
        };
        writes.put(put, evicted);
        stored
    }

    /// The disk ends as the hub's index does: a blob put after its drop
    /// stays, and one dropped after its put goes.
    #[test]
    fn blob_writes_land_in_the_order_they_were_queued() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.db");
        let (db, lock) = open(&path).unwrap();
        let (kept, gone) = (Hash([1; 32]), Hash([2; 32]));
        let (writes, thread) = writer(db, lock);
        queue_put(&writes, kept, vec![1]);
        queue_put(&writes, gone, vec![2]);
        writes.unblob([kept]);
        queue_put(&writes, kept, vec![1]);
        queue_put(&writes, gone, vec![2]);
        writes.unblob([gone]);
        drop(writes);
        thread.join().unwrap().unwrap();
        let (db, _lock) = open(&path).unwrap();
        assert_eq!(blobs(&db).unwrap().into_keys().collect::<Vec<_>>(), [kept]);
    }

    /// A blob too large for the room left fails alone and hears so. The
    /// messages, the book and the blobs around it land, also when all wait
    /// at the stop.
    #[test]
    fn a_blob_a_full_disk_refuses_costs_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        let (db, lock) = open(&path).unwrap();
        let mut live = book(&db, 0).unwrap();
        leave_room(&db, 1 << 20).unwrap();
        // All of it waits in one queue until the lock goes.
        let side = Connection::open(&path).unwrap();
        side.execute_batch("BEGIN IMMEDIATE").unwrap();
        let (writes, thread) = writer(db, lock);
        let (small, large, last) = (Hash([1; 32]), Hash([2; 32]), Hash([3; 32]));
        writes.send(Line::Chat(LOBBY, chat(1, "before")));
        let before = queue_put(&writes, small, vec![1; PART]);
        let refused = queue_put(&writes, large, vec![2; 4 << 20]);
        let after = queue_put(&writes, last, vec![3; PART]);
        writes.send(Line::Chat(LOBBY, chat(2, "after")));
        let (id, member) = bob();
        live.members.insert(id, member);
        writes.send_book(live);
        side.execute_batch("COMMIT").unwrap();
        assert_eq!(before.blocking_recv(), Ok(()));
        assert!(refused.blocking_recv().is_err());
        assert_eq!(after.blocking_recv(), Ok(()));
        let refused = queue_put(&writes, large, vec![2; 4 << 20]);
        writes.send(Line::Chat(SIDE, chat(3, "at the stop")));
        drop(writes);
        thread.join().unwrap().unwrap();
        assert!(refused.blocking_recv().is_err());
        assert!(holds(&side, id));
        let kept: HashMap<_, _> = blobs(&side).unwrap();
        assert_eq!(kept.len(), 2);
        assert!(kept.contains_key(&small) && kept.contains_key(&last));
        let parts = "SELECT count(*) FROM blob_part";
        let parts: i64 = side.query_row(parts, [], |row| row.get(0)).unwrap();
        assert_eq!(parts, 2, "no part of the refused one stays");
        let chats: i64 = (side.query_row("SELECT count(*) FROM chat", [], |r| r.get(0))).unwrap();
        assert_eq!(chats, 3);
    }

    /// A batch the disk refuses whole waits, first, for the next try: each of
    /// its lines and of those queued meanwhile lands once, in seq order. A
    /// server that stops while it waits says how many lines were lost.
    #[test]
    fn a_refused_batch_of_every_kind_lands_once_and_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        let (db, lock) = open(&path).unwrap();
        let side = Connection::open(&path).unwrap();
        // The marks come after the lines, in their transaction.
        let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON read
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;";
        side.execute_batch(refuse).unwrap();
        let (writes, thread) = writer(db, lock);
        let send = |seq| {
            writes.send(Line::Chat(LOBBY, chat(seq, "hi")));
            writes.send(Line::Presence(LOBBY, line(seq + 1, None, Some((1, true)))));
            writes.send(Line::Recall(recall_of(seq + 2, seq)));
        };
        send(1);
        writes.send_read(bob().0, LOBBY, 1);
        thread::sleep(RETRY / 2);
        send(4);
        assert_eq!(writes.take_ends(), [], "not on the disk yet");
        side.execute_batch("DROP TRIGGER refuse").unwrap();
        let mut saved = writes.saved();
        while saved.borrow_and_update().chat < 6 {
            thread::sleep(Duration::from_millis(1));
        }
        let ends = writes.take_ends();
        assert!(ends.iter().map(|(seq, _)| *seq).eq(1..=6), "{ends:?}");
        for (seq, end) in ends {
            match end {
                LineEnd::Recall(RecallEnd::Done(_)) => assert_eq!(seq % 3, 0),
                end => assert_eq!((end, seq % 3 != 0), (LineEnd::Kept(None), true)),
            }
        }

        side.execute_batch(refuse).unwrap();
        writes.send_read(bob().0, LOBBY, 7);
        send(7);
        drop(writes);
        let lost = thread.join().unwrap().unwrap_err().to_string();
        let lines = "1 chat messages, 1 presence lines, 1 recalls and 0 blob writes were not saved";
        assert!(lost.starts_with(lines), "{lost}");
    }

    /// SQLite may end the whole transaction with the statement that found no
    /// room, not that statement alone. The lines before it wait with it then,
    /// and those after it do not land apart.
    #[test]
    fn a_disk_that_fills_in_the_middle_of_a_batch_takes_all_of_it_later() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("chat.db")).unwrap();
        let mut batch = Batch::default();
        let say = |seq, text: &str| Line::Chat(LOBBY, chat(seq, text));
        batch.lines.push_back(say(1, "recalled below"));
        write_batch(&mut db, &mut batch).unwrap();
        leave_room(&db, 16 << 10).unwrap();
        batch.lines.extend([
            say(2, "before"),
            Line::Presence(LOBBY, line(3, None, Some((1, true)))),
            say(4, &"x".repeat(64 << 10)),
            Line::Recall(recall_of(5, 1)),
            say(6, "after"),
        ]);
        assert!(write_batch(&mut db, &mut batch).is_err());
        let seqs = |db: &Connection| {
            let page = page(db, LOBBY, u64::MAX, (9, 9), WIRE_REV).unwrap();
            let chats = page.chats.iter().map(|c| (c.seq, c.recalled.is_some()));
            let events = page.events.iter().map(|e| e.seq);
            (chats.collect::<Vec<_>>(), events.collect::<Vec<_>>())
        };
        assert_eq!(seqs(&db), (vec![(1, false)], vec![]), "all of it waits");

        leave_room(&db, 1 << 20).unwrap();
        let ends = write_batch(&mut db, &mut batch).unwrap().ends;
        assert!(ends.iter().map(|(seq, _)| *seq).eq(2..=6));
        assert!(ends.iter().all(|(_, end)| *end != LineEnd::Dropped));
        let all = vec![(1, true), (2, false), (4, false), (6, false)];
        assert_eq!(seqs(&db), (all, vec![3]));
    }

    /// The same with a book that found no room, and the error is that of the
    /// disk: the operator reads it.
    #[test]
    fn a_book_that_fills_the_disk_leaves_its_batch_to_wait() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("chat.db")).unwrap();
        let mut live = book(&db, 0).unwrap();
        let (_, member) = bob();
        let many = (0..=u8::MAX).map(|n| (UserId([n; 32]), member.clone()));
        live.members.extend(many);
        let mut batch = Batch {
            lines: [Line::Chat(LOBBY, chat(1, "waits"))].into(),
            book: Some(live),
            ..Batch::default()
        };
        leave_room(&db, 4 << 10).unwrap();
        let e = write_batch(&mut db, &mut batch).err().unwrap();
        assert_eq!(e.sqlite_error_code(), Some(ErrorCode::DiskFull), "{e}");
        assert_eq!((batch.lines.len(), batch.book.is_some()), (1, true));

        leave_room(&db, 1 << 20).unwrap();
        let landed = write_batch(&mut db, &mut batch).unwrap();
        assert_eq!(landed.ends, [(1, LineEnd::Kept(None))]);
        assert!(landed.book.is_ok());
        assert!(holds(&db, bob().0));
    }

    /// A blob kept before is not lost when the disk refuses it again.
    #[test]
    fn a_refused_blob_is_lost_only_when_the_disk_has_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        let (db, lock) = open(&path).unwrap();
        let side = Connection::open(&path).unwrap();
        let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON blob
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;";
        let (writes, thread) = writer(db, lock);
        let hash = Hash([7; 32]);
        side.execute_batch(refuse).unwrap();
        let refused = queue_put(&writes, hash, vec![7]);
        assert!(refused.blocking_recv().is_err());
        assert_eq!(writes.take_put_end(), Some(PutEnd::Lost));
        side.execute_batch("DROP TRIGGER refuse").unwrap();
        let stored = queue_put(&writes, hash, vec![7]);
        assert_eq!(stored.blocking_recv(), Ok(()));
        assert_eq!(writes.take_put_end(), Some(PutEnd::Landed));
        side.execute_batch(refuse).unwrap();
        let again = queue_put(&writes, hash, vec![7]);
        assert_eq!(again.blocking_recv(), Ok(()), "kept already");
        assert_eq!(writes.take_put_end(), Some(PutEnd::Kept));
        drop(writes);
        thread.join().unwrap().unwrap();
        assert_eq!(blobs(&side).unwrap().len(), 1);
    }

    /// A drop the disk refuses is tried again, and holds up no put.
    #[test]
    fn a_refused_drop_waits_behind_the_other_blobs_until_it_lands() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        let (db, lock) = open(&path).unwrap();
        let side = Connection::open(&path).unwrap();
        let (writes, thread) = writer(db, lock);
        let (old, new) = (Hash([1; 32]), Hash([2; 32]));
        assert_eq!(queue_put(&writes, old, vec![1]).blocking_recv(), Ok(()));
        side.execute_batch(
            "CREATE TRIGGER refuse BEFORE DELETE ON blob
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
        )
        .unwrap();
        writes.unblob([old]);
        assert_eq!(queue_put(&writes, new, vec![2]).blocking_recv(), Ok(()));
        assert_eq!(blobs(&side).unwrap().len(), 2);
        side.execute_batch("DROP TRIGGER refuse").unwrap();
        drop(writes);
        thread.join().unwrap().unwrap();
        assert_eq!(blobs(&side).unwrap().into_keys().collect::<Vec<_>>(), [new]);
    }

    /// A part of a blob whose put still waits is not missing: its reader
    /// hears once the blob is on the disk.
    #[test]
    fn a_part_read_waits_for_the_put_of_its_blob() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        let (db, lock) = open(&path).unwrap();
        let side = Connection::open(&path).unwrap();
        side.execute_batch("BEGIN IMMEDIATE").unwrap();
        let (writes, thread) = writer(db, lock);
        for n in 1..=4 {
            queue_put(&writes, Hash([n; 32]), vec![n]);
        }
        let (read, part) = get(Hash([4; 32]), 0);
        writes.disk().get(read);
        side.execute_batch("COMMIT").unwrap();
        assert_eq!(part.blocking_recv(), Ok(Ok(Some(vec![4]))));
        drop(writes);
        thread.join().unwrap().unwrap();
    }

    /// A batch the disk refuses whole, as while another connection holds
    /// the lock past the busy timeout, is tried again until it lands: no
    /// chat message is lost, and a put hears only once it is on the disk.
    #[test]
    fn a_refused_batch_lands_once_the_disk_takes_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        let (db, lock) = open(&path).unwrap();
        db.busy_timeout(Duration::ZERO).unwrap();
        let side = Connection::open(&path).unwrap();
        side.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let (writes, thread) = writer(db, lock);
        writes.send(Line::Chat(LOBBY, chat(1, "kept")));
        let mut stored = queue_put(&writes, Hash([7; 32]), vec![1]);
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

    /// A database of schema 1 comes up to date with every row it held, and
    /// with the tables and columns of a new database.
    #[test]
    fn a_schema_1_database_keeps_its_rows_and_ends_as_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        {
            let mut db = Connection::open(&path).unwrap();
            let tx = db.transaction().unwrap();
            create(&tx, &["Lobby".into()]).unwrap();
            tx.pragma_update(None, "user_version", 1).unwrap();
            tx.commit().unwrap();
            // As a schema 1 server wrote them.
            db.execute(
                "INSERT INTO chat (id, channel, sender, name, color, at, text, say_id)
                 VALUES (7, 1, ?1, 'Ann', 6, 0, 'old', ?2)",
                params![[1u8; 32], [0u8; 6]],
            )
            .unwrap();
            db.execute(
                "INSERT INTO member (user, name, admin, color, seen) VALUES (?1, 'Ann', 1, 2, 3)",
                [[1u8; 32]],
            )
            .unwrap();
        }
        let before = rows(&path);
        let (db, _lock) = super::open(&path, &[]).unwrap();
        let after = rows(&path);
        for (table, old) in &before {
            let (_, new) = after.iter().find(|(t, _)| t == table).unwrap();
            let old: Vec<_> = (old.iter())
                .map(|row| {
                    let mut row = row.clone();
                    if table == "chat" {
                        use rusqlite::types::Value::{Integer, Null};
                        row.extend([Integer(0), Null, Null, Null, Null, Null, Null]);
                    }
                    row
                })
                .collect();
            assert_eq!(
                *new, old,
                "{table}, a plain message: no extension's, of no command, no reply, no sticker"
            );
        }
        let (chats, _) = older(&db, ChannelId(1), u64::MAX, 1, WIRE_REV).unwrap();
        assert_eq!(chats[0], chat(7, "old"));
        let (fresh, _fresh_lock) =
            super::open(&dir.path().join("new.db"), &["Lobby".into()]).unwrap();
        assert_eq!(columns(&db), columns(&fresh));
    }

    /// Each table's columns and their types, by name.
    fn columns(db: &Connection) -> Vec<(String, String)> {
        let tables: Vec<String> = query_all(
            db,
            "SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name",
            |row| row.get(0),
        )
        .unwrap();
        let mut all = Vec::new();
        for table in tables {
            let sql = format!("SELECT name, type FROM pragma_table_info('{table}')");
            let cols: Vec<(String, String)> =
                query_all(db, &sql, |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
            all.extend(cols.into_iter().map(|(c, t)| (format!("{table}.{c}"), t)));
        }
        all
    }

    /// A database of schema 2 keeps its extensions and its messages, each
    /// extension saying nothing of what it does until its next link, and
    /// keeps a copy of itself; it ends as a new one.
    #[test]
    fn a_schema_2_database_keeps_its_extensions_and_ends_as_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        let dice = UserId([5; 32]);
        {
            let mut db = Connection::open(&path).unwrap();
            let tx = db.transaction().unwrap();
            create(&tx, &["Lobby".into()]).unwrap();
            extensions(&tx).unwrap();
            tx.pragma_update(None, "user_version", 2).unwrap();
            tx.commit().unwrap();
            // As a schema 2 server wrote them.
            db.execute(
                "INSERT INTO chat (id, channel, sender, name, color, at, text, say_id, bot)
                 VALUES (7, 1, ?1, 'Ann', 6, 0, '4', ?2, 1)",
                params![[1u8; 32], [0u8; 6]],
            )
            .unwrap();
            db.execute(
                "INSERT INTO extension
                     (user, name, version, wants, granted, decided, enabled, at)
                 VALUES (?1, '骰子', '0.1.0', 15, 1, 15, 1, 9)",
                [dice.0],
            )
            .unwrap();
        }
        let (db, _lock) = super::open(&path, &[]).unwrap();
        let book = book(&db, 0).unwrap();
        let e = &book.extensions[&dice];
        assert_eq!(
            (e.name.as_str(), e.wants, e.grant),
            ("骰子", Scopes(15), Scopes(1))
        );
        assert_eq!((e.about.as_str(), e.commands.len()), ("", 0));
        let (chats, _) = older(&db, ChannelId(1), u64::MAX, 1, WIRE_REV).unwrap();
        let said = Chat {
            bot: true,
            ..chat(7, "4")
        };
        assert_eq!(chats, [said]);
        let copies = fs::read_dir(dir.path()).unwrap().filter(|f| {
            let name = f.as_ref().unwrap().file_name();
            name.to_str().unwrap().starts_with("server.db.schema-2.")
        });
        assert_eq!(copies.count(), 1);
        let (fresh, _fresh_lock) =
            super::open(&dir.path().join("new.db"), &["Lobby".into()]).unwrap();
        assert_eq!(columns(&db), columns(&fresh));
    }

    /// A database of schema 3 keeps its messages and a copy of itself, and
    /// ends as a new one, with no presence line.
    #[test]
    fn a_schema_3_database_keeps_its_messages_and_ends_as_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        {
            let mut db = Connection::open(&path).unwrap();
            let tx = db.transaction().unwrap();
            create(&tx, &["Lobby".into()]).unwrap();
            extensions(&tx).unwrap();
            commands(&tx).unwrap();
            tx.pragma_update(None, "user_version", 3).unwrap();
            tx.commit().unwrap();
            // As a schema 3 server wrote it.
            db.execute(
                "INSERT INTO chat (id, channel, sender, name, color, at, text, say_id)
                 VALUES (7, 1, ?1, 'Ann', 6, 0, '4', ?2)",
                params![[1u8; 32], [0u8; 6]],
            )
            .unwrap();
        }
        let (db, _lock) = super::open(&path, &[]).unwrap();
        let (chats, _) = older(&db, ChannelId(1), u64::MAX, 1, WIRE_REV).unwrap();
        assert_eq!(chats, [chat(7, "4")]);
        let (events, start) = older_events(&db, ChannelId(1), u64::MAX, 1).unwrap();
        assert!(events.is_empty() && start);
        assert_eq!(next_seq(&db, 0).unwrap(), 8);
        let copies = fs::read_dir(dir.path()).unwrap().filter(|f| {
            let name = f.as_ref().unwrap().file_name();
            name.to_str().unwrap().starts_with("server.db.schema-3.")
        });
        assert_eq!(copies.count(), 1);
        let (fresh, _fresh_lock) =
            super::open(&dir.path().join("new.db"), &["Lobby".into()]).unwrap();
        assert_eq!(columns(&db), columns(&fresh));
    }

    /// A database of schema 4 keeps its messages, none of them a reply or
    /// recalled, and a copy of itself, and ends as a new one.
    #[test]
    fn a_schema_4_database_keeps_its_messages_and_ends_as_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        {
            let mut db = Connection::open(&path).unwrap();
            let tx = db.transaction().unwrap();
            create(&tx, &["Lobby".into()]).unwrap();
            for step in &STEPS[..3] {
                step(&tx).unwrap();
            }
            tx.pragma_update(None, "user_version", 4).unwrap();
            tx.commit().unwrap();
            // As a schema 4 server wrote it.
            db.execute(
                "INSERT INTO chat (id, channel, sender, name, color, at, text, say_id)
                 VALUES (7, 1, ?1, 'Ann', 6, 0, '5', ?2)",
                params![[1u8; 32], [0u8; 6]],
            )
            .unwrap();
        }
        let (db, _lock) = super::open(&path, &[]).unwrap();
        let (chats, _) = older(&db, LOBBY, u64::MAX, 1, WIRE_REV).unwrap();
        assert_eq!(chats, [chat(7, "5")]);
        assert_eq!(recalls(&db).unwrap().after(0, |_| 0), None);
        let copies = fs::read_dir(dir.path()).unwrap().filter(|f| {
            let name = f.as_ref().unwrap().file_name();
            name.to_str().unwrap().starts_with("server.db.schema-4.")
        });
        assert_eq!(copies.count(), 1);
        let (fresh, _fresh_lock) =
            super::open(&dir.path().join("new.db"), &["Lobby".into()]).unwrap();
        assert_eq!(columns(&db), columns(&fresh));
    }

    fn recall_of(number: u64, seq: u64) -> RecallWrite {
        RecallWrite {
            number,
            channel: LOBBY,
            seq,
            by: UserId([1; 32]),
            admin: false,
        }
    }

    /// One batch holds a message, a reply to it, one more that names its
    /// file, and its recall: the reply quotes a recalled message, and the
    /// file is still named. The next number to give is past the recall's.
    #[test]
    fn a_recall_counts_for_what_is_queued_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("server.db")).unwrap();
        let with_file = |seq, file| Chat {
            file: Some(ChatFile {
                hash: Hash([file; 32]),
                name: "a.zip".into(),
                size: 1,
            }),
            ..chat(seq, "take it")
        };
        let reply = Chat {
            reply: Some(Quote { seq: 1, said: None }),
            ..with_file(2, 9)
        };
        let mut batch = Batch {
            lines: [
                Line::Chat(LOBBY, with_file(1, 9)),
                Line::Chat(LOBBY, reply.clone()),
                Line::Chat(LOBBY, with_file(3, 8)),
                Line::Recall(recall_of(4, 1)),
                Line::Recall(recall_of(5, 3)),
                Line::Recall(recall_of(6, 3)),
            ]
            .into(),
            ..Batch::default()
        };
        let ends = write_batch(&mut db, &mut batch).unwrap().ends;
        let quote = Some(Quote { seq: 1, said: None });
        // What the messages before each recall leave an older peer.
        let done = |mut chat: Chat, last, plain: &[Chat], unnamed| {
            chat.recall(RecalledBy::Author);
            let posted = Posted {
                channel: LOBBY,
                chat,
            };
            LineEnd::Recall(RecallEnd::Done(Box::new(Recalled {
                posted,
                last,
                plain: plain.iter().cloned().collect(),
                unnamed,
            })))
        };
        assert_eq!(
            ends,
            [
                (1, LineEnd::Kept(None)),
                (2, LineEnd::Kept(quote)),
                (3, LineEnd::Kept(None)),
                (
                    4,
                    done(
                        with_file(1, 9),
                        3,
                        &[reply.clone(), with_file(3, 8)],
                        vec![]
                    )
                ),
                (5, done(with_file(3, 8), 2, &[reply], vec![Hash([8; 32])])),
                (6, LineEnd::Recall(RecallEnd::Nothing)),
            ]
        );
        assert_eq!(next_seq(&db, 0).unwrap(), 6);
    }

    /// A recall the disk refuses while another connection holds the lock
    /// has no end until it lands; one refused for itself is given back as
    /// dropped, and its message stays whole.
    #[test]
    fn a_refused_recall_waits_or_leaves_its_message_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        let (db, lock) = open(&path).unwrap();
        db.busy_timeout(Duration::ZERO).unwrap();
        let side = Connection::open(&path).unwrap();
        let (writes, thread) = writer(db, lock);
        let mut saved = writes.saved();
        let mut until = |seq| {
            while saved.borrow_and_update().chat < seq {
                thread::sleep(Duration::from_millis(1));
            }
        };
        writes.send(Line::Chat(LOBBY, chat(1, "one")));
        writes.send(Line::Chat(LOBBY, chat(2, "two")));
        until(2);
        assert_eq!(writes.take_ends().len(), 2);
        side.execute_batch("BEGIN EXCLUSIVE").unwrap();
        writes.send(Line::Recall(recall_of(3, 1)));
        thread::sleep(RETRY / 2);
        assert_eq!(writes.take_ends(), [], "not on the disk yet");
        side.execute_batch("COMMIT").unwrap();
        until(3);
        assert!(matches!(
            writes.take_ends()[..],
            [(3, LineEnd::Recall(RecallEnd::Done(_)))]
        ));
        side.execute_batch(
            "CREATE TRIGGER refuse BEFORE UPDATE ON chat
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
        )
        .unwrap();
        writes.send(Line::Recall(recall_of(4, 2)));
        until(4);
        assert_eq!(writes.take_ends(), [(4, LineEnd::Dropped)]);
        drop(writes);
        thread.join().unwrap().unwrap();
        let (chats, _) = older(&side, LOBBY, u64::MAX, 1, WIRE_REV).unwrap();
        assert_eq!(chats, [chat(2, "two")]);
    }

    /// Extensions with what they say they do, their links still open, and
    /// a message's bot mark and command read back as the hub kept them.
    #[test]
    fn extensions_and_the_bot_mark_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("server.db")).unwrap();
        let mut live = Book::default();
        live.info.channels = vec![ChannelInfo::new(ChannelId(1), "Lobby")];
        let extension = Extension {
            name: "骰子".into(),
            new_name: Some("Dice".into()),
            avatar: Some(Hash([4; 32])),
            version: "0.1.0".into(),
            wants: Scopes::ALL,
            grant: Scopes::PRESENCE,
            decided: Scopes::PRESENCE | Scopes::CHAT_READ,
            enabled: false,
            by: Some(UserId([1; 32])),
            at: 9,
            about: "掷骰子".into(),
            commands: ["roll", "flip"]
                .map(|name| Command {
                    name: name.into(),
                    args: "[NdM]".into(),
                    about: "掷".into(),
                })
                .into(),
        };
        live.extensions.insert(UserId([5; 32]), extension.clone());
        let link = |expires| ExtensionLink {
            creator: None,
            expires,
        };
        live.extension_links.insert(Token([1; 16]), link(100));
        live.extension_links.insert(Token([2; 16]), link(101));
        let said = Chat {
            bot: true,
            ..chat(3, "4")
        };
        let invoking = Chat {
            command: Some(Invoke {
                bot: UserId([5; 32]),
                name: "roll".into(),
            }),
            ..chat(4, "/roll 2d20")
        };
        let mut batch = Batch {
            book: Some(live),
            lines: [
                Line::Chat(ChannelId(1), said.clone()),
                Line::Chat(ChannelId(1), invoking.clone()),
            ]
            .into(),
            ..Batch::default()
        };
        write_batch(&mut db, &mut batch).unwrap();
        let book = book(&db, 100).unwrap();
        assert_eq!(
            book.extensions,
            HashMap::from([(UserId([5; 32]), extension)])
        );
        let open: Vec<_> = book.extension_links.keys().collect();
        assert_eq!(open, [&Token([2; 16])], "the expired one is gone");
        let (chats, _) = older(&db, ChannelId(1), u64::MAX, 2, WIRE_REV).unwrap();
        assert_eq!(chats, [said, invoking]);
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

    /// A login hears of the newest `KEPT_MENTIONS` messages that mention
    /// its user past what they read in each channel it names, oldest
    /// first: each once, none of their own, and only those on the disk.
    #[test]
    fn a_mention_read_takes_the_newest_unread_from_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, _lock) = open(&dir.path().join("chat.db")).unwrap();
        let bob = UserId([2; 32]);
        let to_bob = |seq, text| {
            let mut chat = chat(seq, text);
            let at = Mention {
                user: bob,
                start: 0,
                end: 4,
            };
            chat.mentions = vec![at, at];
            chat
        };
        let mut own = to_bob(3, "own");
        own.from = bob;
        let mut batch = Batch::default();
        batch.lines.extend([
            Line::Chat(LOBBY, to_bob(1, "read")),
            Line::Chat(SIDE, to_bob(2, "side")),
            Line::Chat(LOBBY, own),
            Line::Chat(ChannelId(3), to_bob(4, "gone")),
        ]);
        write_batch(&mut db, &mut batch).unwrap();
        let read = |db: &mut Connection, batch: &mut Batch, marks: &[(ChannelId, u64)]| {
            let (found, mut heard) = oneshot::channel();
            let marks = marks.iter().copied().collect();
            (batch.mentions).push(MentionRead {
                user: bob,
                rev: WIRE_REV,
                marks,
                found,
            });
            let _ = write_batch(db, batch);
            read_batch(db, batch, |_| false);
            let found = heard.try_recv().unwrap();
            let seqs: Vec<u64> = found.iter().map(|p| p.chat.seq).collect();
            (found, seqs)
        };

        // The disk refuses the batch, so the queued chat waits, unheard.
        db.execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON read
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
        )
        .unwrap();
        batch
            .lines
            .push_back(Line::Chat(LOBBY, to_bob(5, "queued")));
        batch.reads.insert((bob, LOBBY), 1);
        let (found, seqs) = read(&mut db, &mut batch, &[(LOBBY, 1), (SIDE, 0)]);
        assert_eq!(seqs, [2]);
        assert_eq!(found[0].channel, SIDE);
        assert_eq!(found[0].chat, to_bob(2, "side"), "with its mentions");
        assert_eq!(batch.lines.len(), 1, "still queued");
        db.execute_batch("DROP TRIGGER refuse").unwrap();

        let (_, seqs) = read(&mut db, &mut batch, &[(LOBBY, 1), (SIDE, 0)]);
        assert_eq!(seqs, [2, 5], "once it lands");

        let newest = 6..6 + KEPT_MENTIONS as u64;
        let to_lobby = |seq| Line::Chat(LOBBY, to_bob(seq, "lobby"));
        batch.lines.extend(newest.clone().map(to_lobby));
        write_batch(&mut db, &mut batch).unwrap();
        let (_, seqs) = read(&mut db, &mut batch, &[(LOBBY, 0), (SIDE, 0)]);
        assert_eq!(seqs, newest.collect::<Vec<_>>());
    }

    /// A mention read answers only once `saved` covers the chat messages
    /// it found: the hub posts all that `saved` covers before it lets the
    /// login in, so the login hears of no message the hub has not posted.
    #[test]
    fn a_mention_read_answers_once_saved_covers_what_it_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.db");
        let (db, lock) = open(&path).unwrap();
        // Another connection holds the write lock: the writer waits in its
        // transaction with the chat and the read in hand.
        let side = Connection::open(&path).unwrap();
        side.execute_batch("BEGIN IMMEDIATE").unwrap();
        let (writes, thread) = writer(db, lock);
        let bob = UserId([2; 32]);
        let mut said = chat(1, "@bob");
        said.mentions = vec![Mention {
            user: bob,
            start: 0,
            end: 4,
        }];
        let (found, mut heard) = oneshot::channel();
        let (queue, wake) = &*writes.shared;
        {
            // In one batch, as the writer takes all that waits.
            let mut q = queue.lock().unwrap();
            q.waiting.lines.push_back(Line::Chat(LOBBY, said));
            q.waiting.mentions.push(MentionRead {
                user: bob,
                rev: WIRE_REV,
                marks: HashMap::from([(LOBBY, 0)]),
                found,
            });
            wake.notify_one();
        }
        // The test holds the queue, where the writer notes what landed.
        let q = loop {
            let q = queue.lock().unwrap();
            if q.waiting.is_empty() {
                break q;
            }
            drop(q);
            thread::sleep(Duration::from_millis(1));
        };
        side.execute_batch("COMMIT").unwrap();
        let until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < until {
            if heard.try_recv().is_ok() {
                panic!(
                    "heard at saved {:?}, before saved covered it",
                    *q.saved.borrow()
                );
            }
            thread::sleep(Duration::from_millis(5));
        }
        drop(q);
        let found = heard.blocking_recv().unwrap();
        let seqs: Vec<u64> = found.iter().map(|p| p.chat.seq).collect();
        assert_eq!(seqs, [1]);
        assert_eq!(writes.saved().borrow().chat, 1);
        drop(writes);
        thread.join().unwrap().unwrap();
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
        batch.lines.push_back(Line::Chat(LOBBY, bad));
        batch.lines.push_back(Line::Chat(LOBBY, good));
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

    /// Every field of a message comes back from the disk, and a recall leaves
    /// its row what `Chat::recall` leaves, and nothing in any column but the
    /// ones schema 5 names.
    #[test]
    fn a_message_reads_back_whole_and_a_recall_empties_every_other_column() {
        let (ann, bot) = (UserId([1; 32]), UserId([2; 32]));
        let picture = Picture {
            full: Hash([3; 32]),
            thumb: Hash([4; 32]),
            width: 5,
            height: 6,
        };
        let sticker = Sticker {
            hash: Hash([7; 32]),
            width: 8,
            height: 9,
        };
        // No `..`: a new field needs its value here.
        let full = |image, sticker| Chat {
            seq: 2,
            from: ann,
            say_id: SayId([10; 6]),
            name: "Ann".into(),
            color: Color::of(&ann.0),
            at: 11,
            text: "/roll @Ann".into(),
            mentions: vec![Mention {
                user: ann,
                start: 6,
                end: 10,
            }],
            image,
            file: Some(ChatFile {
                hash: Hash([12; 32]),
                name: "a.txt".into(),
                size: 13,
            }),
            bot: true,
            command: Some(Invoke {
                bot,
                name: "roll".into(),
            }),
            reply: Some(Quote {
                seq: 1,
                said: chat(1, "original").excerpt(),
            }),
            recalled: None,
            sticker,
        };
        for mut said in [full(Some(picture), None), full(None, Some(sticker))] {
            let dir = tempfile::tempdir().unwrap();
            let (mut db, _lock) = open(&dir.path().join("server.db")).unwrap();
            let read = |db: &Connection| older(db, LOBBY, u64::MAX, 1, WIRE_REV).unwrap().0;
            let mut batch = Batch::default();
            batch
                .lines
                .push_back(Line::Chat(LOBBY, chat(1, "original")));
            batch.lines.push_back(Line::Chat(LOBBY, said.clone()));
            write_batch(&mut db, &mut batch).unwrap();
            assert_eq!(read(&db), [said.clone()]);

            batch.lines.push_back(Line::Recall(recall_of(3, 2)));
            let ends = write_batch(&mut db, &mut batch).unwrap().ends;
            let [(3, LineEnd::Recall(RecallEnd::Done(done)))] = &ends[..] else {
                panic!("{ends:?}")
            };
            assert_eq!(done.unnamed, said.blobs().collect::<Vec<_>>());
            said.recall(RecalledBy::Author);
            assert_eq!(read(&db), [said]);
            let kept = "id channel sender name color at say_id bot recalled recalled_by";
            let columns: Vec<String> =
                query_all(&db, "SELECT name FROM pragma_table_info('chat')", |row| {
                    row.get(0)
                })
                .unwrap();
            for column in columns.iter().filter(|c| !kept.split(' ').any(|k| k == *c)) {
                let holds = format!("SELECT coalesce({column}, '') != '' FROM chat WHERE id = 2");
                let holds: bool = db.query_row(&holds, [], |row| row.get(0)).unwrap();
                assert!(!holds, "chat.{column} outlives the recall");
            }
        }
    }

    /// `create` and each step make what `schema.lock` holds, so a database an
    /// older release left on a disk is as the ones the tests here make.
    /// `SCHEMA_LOCK=update` adds a new schema, under the newest release of
    /// that day, and rewrites one only until `RELEASES` has a newer.
    #[test]
    fn a_released_schema_never_changes() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/schema.lock");
        let lock = fs::read_to_string(path).unwrap_or_default();
        let update = std::env::var("SCHEMA_LOCK").as_deref() == Ok("update");
        let newest = howl_proto::RELEASES.last().unwrap().version;
        let mut held = lock.split("== ").skip(1);
        let mut db = Connection::open_in_memory().unwrap();
        let tx = db.transaction().unwrap();
        create(&tx, &[]).unwrap();
        let mut now = String::new();
        for version in OLDEST..=VERSION {
            if version > OLDEST {
                STEPS[(version - OLDEST - 1) as usize](&tx).unwrap();
            }
            let made: Vec<String> = query_all(
                &tx,
                "SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY type, name",
                |row| row.get(0),
            )
            .unwrap();
            let words = |sql: &String| sql.split_whitespace().collect::<Vec<_>>().join(" ");
            let made: Vec<_> = made.iter().map(words).collect();
            let new = format!("schema {version}, after release {newest}");
            let (head, sql) = (held.next()).map_or((&*new, ""), |h| h.split_once('\n').unwrap());
            let may_change = head == new;
            assert!(
                sql.lines().eq(&made) || (update && may_change),
                "schema.lock has another schema {version} (may change: {may_change})"
            );
            now += &format!("== {head}\n{}\n", made.join("\n"));
        }
        if update {
            fs::write(path, now).unwrap();
        } else {
            assert_eq!(held.next(), None, "a schema this build lacks");
        }
    }
}
