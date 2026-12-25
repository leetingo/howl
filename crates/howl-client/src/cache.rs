//! The images and chat files on this device: files in one directory,
//! named by their hash, so one blob from any number of servers is one
//! file, and a file is whole once it has its name. The core keeps the
//! index. One task writes, checks and deletes the files off the core's
//! thread, in the order the core asks, so a delete never takes a file
//! written after it. A chat file comes as a part file of the directory,
//! written as its bytes came, so no one holds it whole in memory.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use howl_proto::Hashing;
use tempfile::TempPath;
use tokio::sync::mpsc;
use tokio::task::spawn_blocking;

use crate::view::Hash;

pub const IMAGES_DIR: &str = "images";
/// The bytes the files may take before the ones used longest ago go.
pub const CACHE_BYTES: u64 = 1 << 30;
const EXT: &str = "jpg";
const PART_EXT: &str = "part";

fn is_large(size: u64) -> bool {
    size > howl_proto::MAX_PICTURE as u64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// To be written: the file may not be there yet.
    Saving,
    /// Found at the start, and may have changed since.
    Unchecked,
    Checking,
    /// Written in this run, or checked.
    Ready,
}

struct File {
    size: u64,
    /// Orders the uses.
    tick: u64,
    state: State,
}

pub struct Cache {
    dir: PathBuf,
    files: HashMap<Hash, File>,
    total: u64,
    large_total: u64,
    quota: u64,
    next_tick: u64,
}

impl Cache {
    /// Reads the directory, which it makes when missing, and deletes what
    /// a write left half done. The files' times give their order of use;
    /// each is checked once first used.
    pub fn open(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let mut found = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let ext = path.extension().and_then(|e| e.to_str());
            if ext == Some(PART_EXT) {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            let stem = path.file_stem().and_then(|s| s.to_str());
            let Some(hash) = stem.and_then(Hash::parse).filter(|_| ext == Some(EXT)) else {
                continue;
            };
            let meta = entry.metadata()?;
            found.push((meta.modified().ok(), hash, meta.len()));
        }
        found.sort();
        let mut cache = Self::empty(dir.to_owned());
        for (_, hash, size) in found {
            cache.add(hash, size, State::Unchecked);
        }
        Ok(cache)
    }

    pub fn empty(dir: PathBuf) -> Self {
        Self {
            dir,
            files: HashMap::new(),
            total: 0,
            large_total: 0,
            quota: CACHE_BYTES,
            next_tick: 0,
        }
    }

    fn large_quota(&self) -> u64 {
        self.quota
            .saturating_sub(self.quota / 4)
            .max(howl_proto::MAX_FILE as u64)
            .min(self.quota)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path(&self, hash: Hash) -> PathBuf {
        path(&self.dir, hash)
    }

    /// Whether the file is there and holds its image.
    pub fn ready(&self, hash: Hash) -> bool {
        self.files
            .get(&hash)
            .is_some_and(|f| f.state == State::Ready)
    }

    /// Whether the cache has the image or is getting its file ready.
    pub fn has(&self, hash: Hash) -> bool {
        self.files.contains_key(&hash)
    }

    /// Whether the file is being written or checked.
    pub fn busy(&self, hash: Hash) -> bool {
        (self.files.get(&hash)).is_some_and(|f| matches!(f.state, State::Saving | State::Checking))
    }

    /// Takes a blob to keep; the job writes it, unless the cache has it
    /// already.
    pub fn save(&mut self, hash: Hash, content: Content) -> Option<FileJob> {
        if self
            .files
            .get(&hash)
            .is_some_and(|f| f.state != State::Unchecked)
        {
            self.touch(hash);
            return None;
        }
        self.add(hash, content.len(), State::Saving);
        Some(FileJob::Write(hash, content))
    }

    /// A use of the image, as shown or sent; the job checks a file found
    /// at the start before its first use.
    pub fn touch(&mut self, hash: Hash) -> Option<FileJob> {
        let tick = self.tick();
        let file = self.files.get_mut(&hash)?;
        file.tick = tick;
        (file.state == State::Unchecked).then(|| {
            file.state = State::Checking;
            FileJob::Check(hash)
        })
    }

    /// Every blob the cache has or is getting a file ready of.
    pub fn blobs(&self) -> impl Iterator<Item = Hash> + '_ {
        self.files.keys().copied()
    }

    /// What the files task did. A file it could not write, or that did
    /// not hold its image, is gone: returns its hash.
    pub fn done(&mut self, done: FileDone) -> Option<Hash> {
        let (hash, ok, was) = match done {
            FileDone::Saved(hash, ok) => (hash, ok, State::Saving),
            FileDone::Checked(hash, ok) => (hash, ok, State::Checking),
        };
        // A later job may have changed it since.
        let file = self.files.get_mut(&hash).filter(|f| f.state == was)?;
        if ok {
            file.state = State::Ready;
            return None;
        }
        self.remove(hash).map(|_| hash)
    }

    pub fn over(&self) -> bool {
        self.total > self.quota || self.large_total > self.large_quota()
    }

    /// Forgets the files used longest ago until large files fit
    /// `large_quota` and all files fit `quota`, never dropping `pinned`,
    /// and returns the job that deletes them.
    pub fn evict(&mut self, pinned: &HashSet<Hash>) -> Option<FileJob> {
        let large_cap = self.large_quota();
        if self.total <= self.quota && self.large_total <= large_cap {
            return None;
        }
        let mut old: Vec<_> = (self.files.iter())
            .filter(|(h, _)| !pinned.contains(h))
            .map(|(h, f)| (f.tick, *h, is_large(f.size)))
            .collect();
        old.sort_unstable();
        let mut gone = Vec::new();
        if self.large_total > large_cap {
            for &(_, hash, large) in &old {
                if self.large_total <= large_cap {
                    break;
                }
                if !large {
                    continue;
                }
                self.remove(hash);
                gone.push(hash);
            }
        }
        for (_, hash, _) in old {
            if self.total <= self.quota {
                break;
            }
            if self.remove(hash).is_some() {
                gone.push(hash);
            }
        }
        (!gone.is_empty()).then_some(FileJob::Delete(gone))
    }

    /// Forgets the files, and returns the job that deletes them.
    pub fn drop(&mut self, hashes: Vec<Hash>) -> Option<FileJob> {
        let held = |h: &Hash| self.remove(*h).is_some();
        let gone: Vec<_> = hashes.into_iter().filter(held).collect();
        (!gone.is_empty()).then_some(FileJob::Delete(gone))
    }

    fn remove(&mut self, hash: Hash) -> Option<File> {
        let gone = self.files.remove(&hash)?;
        self.total -= gone.size;
        if is_large(gone.size) {
            self.large_total -= gone.size;
        }
        Some(gone)
    }

    fn add(&mut self, hash: Hash, size: u64, state: State) {
        let tick = self.tick();
        let old = self.files.insert(hash, File { size, tick, state });
        self.total += size;
        if is_large(size) {
            self.large_total += size;
        }
        if let Some(old) = old {
            self.total -= old.size;
            if is_large(old.size) {
                self.large_total -= old.size;
            }
        }
    }

    fn tick(&mut self) -> u64 {
        self.next_tick += 1;
        self.next_tick
    }

    #[cfg(test)]
    pub fn set_quota(&mut self, bytes: u64) {
        self.quota = bytes;
    }
}

pub fn path(dir: &Path, hash: Hash) -> PathBuf {
    dir.join(format!("{hash}.{EXT}"))
}

/// A blob's bytes: in memory, or in a part file of the cache's directory.
#[derive(Debug, PartialEq, Eq)]
pub enum Content {
    Bytes(Vec<u8>),
    Part(Part),
}

impl Content {
    pub fn len(&self) -> u64 {
        match self {
            Self::Bytes(bytes) => bytes.len() as u64,
            Self::Part(part) => part.size(),
        }
    }
}

/// A file of the cache's directory that holds a blob's bytes but not yet
/// its name. It goes when dropped, and the next start deletes one that a
/// crash left.
#[derive(Debug)]
pub struct Part {
    path: TempPath,
    size: u64,
}

impl PartialEq for Part {
    fn eq(&self, other: &Self) -> bool {
        *self.path == *other.path
    }
}

impl Eq for Part {}

impl Part {
    pub fn size(&self) -> u64 {
        self.size
    }
}

/// Writes a blob's bytes into a part file of the cache's directory, and
/// takes their hash as they go.
pub struct PartWriter {
    file: std::fs::File,
    path: TempPath,
    hashing: Hashing,
    size: u64,
}

impl PartWriter {
    pub fn new(dir: &Path) -> io::Result<Self> {
        let named = tempfile::Builder::new()
            .suffix(&format!(".{PART_EXT}"))
            .tempfile_in(dir)?;
        let (file, path) = named.into_parts();
        Ok(Self {
            file,
            path,
            hashing: Hash::hashing(),
            size: 0,
        })
    }

    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all(bytes)?;
        self.hashing.update(bytes);
        self.size += bytes.len() as u64;
        Ok(())
    }

    /// The bytes written, on the disk, and their hash.
    pub fn finish(self) -> io::Result<(Hash, Part)> {
        self.file.sync_all()?;
        let part = Part {
            path: self.path,
            size: self.size,
        };
        Ok((self.hashing.finish(), part))
    }
}

/// Work on the files, done in the order asked.
#[derive(Debug, PartialEq, Eq)]
pub enum FileJob {
    /// Keeps the bytes, which are the blob `hash`, as its file.
    Write(Hash, Content),
    Delete(Vec<Hash>),
    /// Reads the file to see that it still holds its image.
    Check(Hash),
}

#[derive(Debug, PartialEq, Eq)]
pub enum FileDone {
    Saved(Hash, bool),
    Checked(Hash, bool),
}

/// Does the jobs one at a time, in order, on blocking threads, until the
/// core drops its sender.
pub async fn run(
    dir: PathBuf,
    mut jobs: mpsc::UnboundedReceiver<FileJob>,
    tell: impl Fn(FileDone),
) {
    while let Some(job) = jobs.recv().await {
        let dir = dir.clone();
        // What a job that panics answers.
        let failed = match &job {
            FileJob::Write(hash, _) => Some(FileDone::Saved(*hash, false)),
            FileJob::Check(hash) => Some(FileDone::Checked(*hash, false)),
            FileJob::Delete(_) => None,
        };
        let done = spawn_blocking(move || job.run(&dir)).await;
        if let Some(done) = done.unwrap_or(failed) {
            tell(done);
        }
    }
}

impl FileJob {
    pub(crate) fn run(self, dir: &Path) -> Option<FileDone> {
        match self {
            Self::Write(hash, content) => {
                let part = match content {
                    Content::Bytes(bytes) => part_of(dir, &bytes),
                    Content::Part(part) => Ok(part),
                };
                let to = path(dir, hash);
                let saved = part.is_ok_and(|part| part.path.persist(to).is_ok());
                Some(FileDone::Saved(hash, saved))
            }
            Self::Delete(hashes) => {
                for hash in hashes {
                    let _ = std::fs::remove_file(path(dir, hash));
                }
                None
            }
            Self::Check(hash) => {
                let path = path(dir, hash);
                let ok = hash_of(&path).is_ok_and(|h| h == hash);
                if ok {
                    // The next start orders the files by this time.
                    let file = std::fs::File::options().write(true).open(&path);
                    let _ = file.and_then(|f| f.set_modified(SystemTime::now()));
                } else {
                    let _ = std::fs::remove_file(&path);
                }
                Some(FileDone::Checked(hash, ok))
            }
        }
    }
}

/// The hash of the file's bytes, read a part at a time.
fn hash_of(path: &Path) -> io::Result<Hash> {
    let mut hashing = Hash::hashing();
    let mut file = std::fs::File::open(path)?;
    let mut buf = vec![0; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => return Ok(hashing.finish()),
            Ok(n) => hashing.update(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// The bytes in a part file, on the disk before it takes the blob's name, so
/// no reader, nor a start after a crash, sees part of one.
fn part_of(dir: &Path, bytes: &[u8]) -> io::Result<Part> {
    let mut part = PartWriter::new(dir)?;
    part.write(bytes)?;
    part.finish().map(|(_, part)| part)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(n: u8) -> Hash {
        Hash([n; 32])
    }

    /// Runs the jobs as the files task does, in order.
    async fn files(dir: &Path, jobs: Vec<FileJob>) -> Vec<FileDone> {
        let (tx, rx) = mpsc::unbounded_channel();
        for job in jobs {
            tx.send(job).unwrap();
        }
        drop(tx);
        let (done, mut dones) = mpsc::unbounded_channel();
        run(dir.into(), rx, move |d| {
            let _ = done.send(d);
        })
        .await;
        std::iter::from_fn(|| dones.try_recv().ok()).collect()
    }

    #[tokio::test]
    async fn files_reopen_by_hash_and_half_written_ones_go() {
        let dir = tempfile::tempdir().unwrap();
        let a = Hash::of(b"one");
        let saved = files(
            dir.path(),
            vec![FileJob::Write(a, Content::Bytes(b"one".to_vec()))],
        )
        .await;
        assert_eq!(saved, [FileDone::Saved(a, true)]);
        std::fs::write(dir.path().join(format!("{a}.7.part")), b"o").unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"x").unwrap();
        let mut cache = Cache::open(dir.path()).unwrap();
        assert!(cache.has(a) && !cache.ready(a), "unchecked");
        assert_eq!(std::fs::read(cache.path(a)).unwrap(), b"one");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        assert_eq!(cache.touch(a), Some(FileJob::Check(a)));
        assert_eq!(cache.touch(a), None, "on its way");
    }

    /// A file that changed since it was written no longer holds its
    /// image: its first use finds that out, and it goes.
    #[tokio::test]
    async fn a_file_that_changed_is_gone_once_first_used() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (Hash::of(b"one"), Hash::of(b"two"));
        let jobs = vec![
            FileJob::Write(a, Content::Bytes(b"one".to_vec())),
            FileJob::Write(b, Content::Bytes(b"two".to_vec())),
        ];
        files(dir.path(), jobs).await;
        std::fs::write(path(dir.path(), b), b"other").unwrap();
        let mut cache = Cache::open(dir.path()).unwrap();
        let checks = [a, b].map(|h| cache.touch(h).unwrap());
        for done in files(dir.path(), checks.into()).await {
            cache.done(done);
        }
        assert!(cache.ready(a));
        assert!(!cache.has(b));
        assert!(!path(dir.path(), b).exists());
    }

    /// The jobs run in the order asked, so a file written again after its
    /// delete stays.
    #[tokio::test]
    async fn a_file_written_after_its_delete_stays() {
        let dir = tempfile::tempdir().unwrap();
        let a = Hash::of(b"one");
        let jobs = vec![
            FileJob::Write(a, Content::Bytes(b"one".to_vec())),
            FileJob::Delete(vec![a]),
            FileJob::Write(a, Content::Bytes(b"one".to_vec())),
        ];
        files(dir.path(), jobs).await;
        assert_eq!(std::fs::read(path(dir.path(), a)).unwrap(), b"one");
    }

    /// A part file takes its name whole, and one never kept leaves
    /// nothing behind.
    #[tokio::test]
    async fn a_part_file_takes_the_name_of_its_hash() {
        let dir = tempfile::tempdir().unwrap();
        // The cache opens once, at the client's start, before any part.
        let mut cache = Cache::open(dir.path()).unwrap();
        let mut writer = PartWriter::new(dir.path()).unwrap();
        writer.write(b"o").unwrap();
        writer.write(b"ne").unwrap();
        let (hash, part) = writer.finish().unwrap();
        assert_eq!(hash, Hash::of(b"one"));
        assert!(!cache.has(hash), "a part is no file of the cache");
        let job = cache.save(hash, Content::Part(part)).unwrap();
        assert_eq!(
            files(dir.path(), vec![job]).await,
            [FileDone::Saved(hash, true)]
        );
        assert_eq!(std::fs::read(path(dir.path(), hash)).unwrap(), b"one");
        let dropped = PartWriter::new(dir.path()).unwrap().finish().unwrap();
        drop(dropped);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn the_files_used_longest_ago_go_first_but_never_a_pinned_one() {
        let mut cache = Cache::empty("/i".into());
        cache.set_quota(25);
        for n in 1..=3 {
            cache.save(h(n), Content::Bytes(vec![0; 10]));
        }
        cache.touch(h(1));
        let pinned = HashSet::from([h(2)]);
        assert_eq!(cache.evict(&pinned), Some(FileJob::Delete(vec![h(3)])));
        assert_eq!(cache.evict(&pinned), None);
        cache.save(h(4), Content::Bytes(vec![0; 20]));
        let gone = cache.evict(&pinned);
        assert_eq!(gone, Some(FileJob::Delete(vec![h(1), h(4)])));
        assert!(cache.has(h(2)));
    }

    #[test]
    fn large_files_evict_each_other_before_older_small_images() {
        let mb = 1024 * 1024;
        let mut cache = Cache::empty("/i".into());
        cache.set_quota(400 * mb);
        for n in 1..=80u8 {
            cache.save(h(n), Content::Bytes(vec![0; mb as usize]));
        }
        let large_bytes = 100 * mb as usize;
        for n in 201..=203u8 {
            cache.save(h(n), Content::Bytes(vec![0; large_bytes]));
        }
        assert!(!cache.over(), "300 MiB large fits 75%");
        cache.save(h(204), Content::Bytes(vec![0; large_bytes]));
        assert!(cache.over());
        assert_eq!(
            cache.evict(&HashSet::new()),
            Some(FileJob::Delete(vec![h(201)]))
        );
        assert!(cache.has(h(1)));
    }
}
