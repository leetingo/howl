//! One task per blob link. It takes the user's `Get`s and `Put`s one at a
//! time, within the user's budgets, and ends with the user's session. A
//! `Get` reads the blob a `PART` at a time from the database's thread; a
//! `Put` writes its bytes to a file of its own as they come, and goes
//! through the hub, which keeps the index and the disk in one order. So a
//! link holds a part or two of a blob, never the whole of it.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use howl_proto::{
    BLOBS_IN_FLIGHT, BlobRefusal, BlobReply, BlobReq, Hash, IDLE_TIMEOUT, Link, MAX_FILE,
    MAX_PICTURE, PART, SMALL_BLOBS_IN_FLIGHT, UserId, jpeg_dimensions, now_ms,
};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::time::{Instant, sleep_until, timeout};

use crate::WRITE_TIMEOUT;
use crate::hub::{Ask, Grant, ToHub};
use crate::index::Meta;
use crate::pace::Bucket;
use crate::store::{Disk, Get, Put};

/// The whole of a `Put`'s bytes must arrive within this for each
/// `MAX_PICTURE` they hold or begin, as it holds one of the server's
/// `BLOBS_IN_FLIGHT` puts while they do. At 128 kbit/s, 16 000 bytes a
/// second, a MiB takes 65.5 s, so a `MAX_FILE` of 100 MiB takes 6554 s
/// of its 7000.
pub(crate) const PUT_TIMEOUT: Duration = Duration::from_secs(70);

/// What every blob link of the server shares.
pub struct Shared {
    /// The database's thread, which reads the parts, and the pages of
    /// chat for the session links.
    store: Disk,
    /// Held by each large `Get` (`> MAX_PICTURE`) while it sends. When
    /// `egress` is set, large and small permits sum to `BLOBS_IN_FLIGHT`,
    /// so at the slowest `egress` each still sends a part within `PART_TIME`.
    large_gets: Arc<Semaphore>,
    /// Held by each small `Get` (`<= MAX_PICTURE`) while it sends, so
    /// slow large downloads never block avatars, icons, or chat pictures.
    small_gets: Arc<Semaphore>,
    /// Held by each large `Put` (`> MAX_PICTURE`) until its bytes are in
    /// the database or refused, so the files they wait in take
    /// `BLOBS_IN_FLIGHT` times `MAX_FILE` at most.
    large_puts: Arc<Semaphore>,
    /// Held by each small `Put` (`<= MAX_PICTURE`) until its bytes are in
    /// the database or refused, apart from `large_puts`, so slow file
    /// uploads hold up no image or avatar upload.
    small_puts: Arc<Semaphore>,
    /// The pace of all blob bytes the server sends, in bytes per second,
    /// if the operator set one.
    egress: Option<(f64, Mutex<Bucket>)>,
    /// Where each `Put`'s bytes wait, in a file with no name, which goes
    /// with its last handle, even after a crash.
    incoming: PathBuf,
}

impl Shared {
    pub fn new(store: Disk, kbps: Option<u32>, incoming: PathBuf) -> Self {
        let egress = kbps.map(|kbps| {
            let bytes_per_sec = f64::from(kbps) * 1000.0 / 8.0;
            let part = Duration::from_secs_f64(PART as f64 / bytes_per_sec);
            (bytes_per_sec, Mutex::new(Bucket::new(part)))
        });
        let (large_gets, small_gets) = match egress {
            Some(_) => (BLOBS_IN_FLIGHT / 2, BLOBS_IN_FLIGHT - BLOBS_IN_FLIGHT / 2),
            None => (BLOBS_IN_FLIGHT, SMALL_BLOBS_IN_FLIGHT),
        };
        Self {
            store,
            large_gets: Arc::new(Semaphore::new(large_gets)),
            small_gets: Arc::new(Semaphore::new(small_gets)),
            large_puts: Arc::new(Semaphore::new(BLOBS_IN_FLIGHT)),
            small_puts: Arc::new(Semaphore::new(SMALL_BLOBS_IN_FLIGHT)),
            egress,
            incoming,
        }
    }

    pub fn disk(&self) -> &Disk {
        &self.store
    }

    /// The `n`th part of the blob, read after the writes queued before;
    /// `None` when the database has none, `Err` when the read failed.
    fn part(&self, hash: Hash, n: u32) -> oneshot::Receiver<rusqlite::Result<Option<Vec<u8>>>> {
        let (found, read) = oneshot::channel();
        self.store.get(Get { hash, n, found });
        read
    }
}

/// Serves a link that opened with `Open::Blobs`, while the user's session
/// lasts. A link the hub refuses, or one that breaks the protocol, ends
/// without a word: a blob link has no close message.
pub async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    link: Link<S>,
    id: UserId,
    hub: mpsc::Sender<ToHub>,
    shared: Arc<Shared>,
    handshake: Option<crate::HandshakePermit>,
) {
    let (grant, granted) = oneshot::channel();
    if hub.send(ToHub::Blobs { id, grant }).await.is_err() {
        return;
    }
    let Ok(Some(Grant { conn, mut end })) = granted.await else {
        return;
    };
    drop(handshake);
    let mut blobs = Blobs {
        link,
        hub,
        shared,
        id,
        conn,
    };
    tokio::select! {
        _ = end.changed() => {}
        _ = blobs.run() => {}
    }
}

struct Blobs<S> {
    link: Link<S>,
    hub: mpsc::Sender<ToHub>,
    shared: Arc<Shared>,
    id: UserId,
    conn: u64,
}

/// A `Put`'s bytes as they came: in a file, with their hash, and whole
/// when they may be a picture, whose sides need them.
struct Received {
    file: std::fs::File,
    hash: Hash,
    picture: Option<Vec<u8>>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Blobs<S> {
    /// Returns when the link ends, idles or breaks the protocol.
    async fn run(&mut self) {
        loop {
            let Ok(Ok(request)) = timeout(IDLE_TIMEOUT, self.link.recv()).await else {
                return;
            };
            let served = match request {
                BlobReq::Get(hash) => self.get(hash).await,
                BlobReq::Put { hash, size } => self.put(hash, size).await,
                BlobReq::Data(_) => None,
            };
            if served.is_none() {
                return;
            }
        }
    }

    /// Asks the hub and waits for its answer; `None` once the session or
    /// the server has ended.
    async fn ask<T>(&self, ask: impl FnOnce(oneshot::Sender<T>) -> Ask) -> Option<T> {
        let (tx, rx) = oneshot::channel();
        let (id, conn) = (self.id, self.conn);
        let ask = ask(tx);
        self.hub.send(ToHub::Blob { id, conn, ask }).await.ok()?;
        rx.await.ok()
    }

    async fn get(&mut self, hash: Hash) -> Option<()> {
        let Some((at, size)) = self.ask(|at| Ask::Get { hash, at }).await? else {
            return self.send(&BlobReply::Missing).await;
        };
        sleep_until(at).await;
        let shared = self.shared.clone();
        let gets = if size as usize <= MAX_PICTURE {
            &shared.small_gets
        } else {
            &shared.large_gets
        };
        let _held = gets.acquire().await.ok()?;
        let parts = size.div_ceil(PART as u32);
        // The hub may have dropped it meanwhile. A read that failed ends
        // the link, so the client asks again later: the blob may be there.
        let Some(mut part) = shared.part(hash, 0).await.ok()?.ok()? else {
            return self.send(&BlobReply::Missing).await;
        };
        self.send(&BlobReply::Found { size }).await?;
        for n in 1..=parts {
            // The next part comes from the disk while this one goes.
            let next = (n < parts).then(|| shared.part(hash, n));
            if let Some((rate, egress)) = &shared.egress {
                let cost = Duration::from_secs_f64(part.len() as f64 / rate);
                let at = egress.lock().unwrap().take(cost, Instant::now());
                sleep_until(at).await;
            }
            self.send(&BlobReply::Data(part)).await?;
            match next {
                // A blob dropped while it goes ends the link: the client
                // asks again and hears `Missing`.
                Some(next) => part = next.await.ok()?.ok()??,
                None => break,
            }
        }
        Some(())
    }

    async fn put(&mut self, hash: Hash, size: u32) -> Option<()> {
        let size = usize::try_from(size)
            .ok()
            .filter(|s| (1..=MAX_FILE).contains(s))?;
        // `None` when the blob could not fit the quota even after an
        // eviction: the link ends before a byte of it comes.
        let at = self.ask(|at| Ask::Put { hash, size, at }).await??;
        sleep_until(at).await;
        let puts = if size <= MAX_PICTURE {
            Arc::clone(&self.shared.small_puts)
        } else {
            Arc::clone(&self.shared.large_puts)
        };
        let held = puts.acquire_owned().await.ok()?;
        let within = PUT_TIMEOUT * size.div_ceil(MAX_PICTURE) as u32;
        let received = timeout(within, self.receive(size)).await.ok()??;
        let reply = match check(&received, hash) {
            Err(refusal) => BlobReply::Refused(refusal),
            Ok((width, height)) => {
                let meta = Meta {
                    width,
                    height,
                    size: size as u32,
                    used: now_ms(),
                };
                let (done, stored) = oneshot::channel();
                let put = Put {
                    hash,
                    bytes: received.file,
                    meta,
                    done,
                    _held: held,
                };
                let (id, conn, ask) = (self.id, self.conn, Ask::Store(put));
                self.hub.send(ToHub::Blob { id, conn, ask }).await.ok()?;
                // Once on the disk, the index has it too. One the disk
                // refuses ends the link, as one past the quota does: the
                // only `BlobRefusal` says the bytes are wrong.
                stored.await.ok()?;
                BlobReply::Stored
            }
        };
        self.send(&reply).await
    }

    /// The `size` bytes of a `Put`, each part but the last a full one,
    /// written to a file as they come. A file the disk cannot write ends
    /// the link, as a broken one does.
    async fn receive(&mut self, size: usize) -> Option<Received> {
        let file = tempfile::tempfile_in(&self.shared.incoming).ok()?;
        let mut file = tokio::fs::File::from_std(file);
        let mut hashing = Hash::hashing();
        let mut picture = (size <= MAX_PICTURE).then(|| Vec::with_capacity(size));
        let mut got = 0;
        while got < size {
            let BlobReq::Data(part) = self.link.recv().await.ok()? else {
                return None;
            };
            if part.len() != PART.min(size - got) {
                return None;
            }
            hashing.update(&part);
            if let Some(bytes) = &mut picture {
                bytes.extend_from_slice(&part);
            }
            file.write_all(&part).await.ok()?;
            got += part.len();
        }
        // A tokio file writes in the background and reports a failed write
        // (a full disk) only to `flush`; `sync_all` drops it.
        file.flush().await.ok()?;
        // On the disk before the database names it.
        file.sync_all().await.ok()?;
        Some(Received {
            file: file.into_std().await,
            hash: hashing.finish(),
            picture,
        })
    }

    async fn send(&mut self, reply: &BlobReply) -> Option<()> {
        timeout(WRITE_TIMEOUT, self.link.send(reply))
            .await
            .ok()?
            .ok()
    }
}

/// A JPEG's sides, else 0 by 0, if the bytes are the blob named. Any bytes
/// may be a file; what else they may be, `Purpose` tells from the sides,
/// which only a blob within `MAX_PICTURE` needs.
fn check(received: &Received, hash: Hash) -> Result<(u16, u16), BlobRefusal> {
    if received.hash != hash {
        return Err(BlobRefusal::WrongHash);
    }
    let sides = received.picture.as_deref().and_then(jpeg_dimensions);
    Ok(sides.unwrap_or((0, 0)))
}
