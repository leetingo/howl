//! A server's blob links: one uploads, one downloads images/avatars, and
//! one downloads files so a large file never blocks a picture or thumbnail.
//! Each connects when it first has work, takes its requests one at a time,
//! as `Way::rank` orders those that wait, and lets the link go once idle,
//! before the server would.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use howl_proto::{
    BlobReply, BlobReq, Hash, Image, Link, MAX_FILE, MAX_PICTURE, Open, PART, PART_TIME,
    PUT_REFILL, Purpose,
};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::{Instant, timeout, timeout_at};

use crate::cache::{self, Content, PartWriter};
use crate::link::{CONNECT_TIMEOUT, Dial, WRITE_TIMEOUT, connect};
use crate::model::BlobEvent;
use crate::survive::survive;

/// Under the server's `IDLE_TIMEOUT`, so the client ends an idle link
/// before the server does and never sends on one that is closing.
const IDLE: Duration = Duration::from_secs(10);
/// For each answer, beyond what a server's budgets make a request wait.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(120);

/// The core's end of a server's blob links. Dropping it ends them.
pub struct Blobs {
    up: mpsc::UnboundedSender<Way>,
    down: mpsc::UnboundedSender<Way>,
    files: mpsc::UnboundedSender<Way>,
    tasks: Vec<JoinHandle<()>>,
}

impl Blobs {
    /// `dir` is the cache's, which uploads come from and files go to.
    pub fn spawn(
        dial: Dial,
        dir: PathBuf,
        tell: impl Fn(BlobEvent) + Clone + Send + 'static,
    ) -> Self {
        let (up, ups) = mpsc::unbounded_channel();
        let (down, downs) = mpsc::unbounded_channel();
        let (files, file_rx) = mpsc::unbounded_channel();
        let tasks = vec![
            tokio::spawn(run(dial.clone(), dir.clone(), ups, tell.clone())),
            tokio::spawn(run(dial.clone(), dir.clone(), downs, tell.clone())),
            tokio::spawn(run(dial, dir, file_rx, tell)),
        ];
        Self {
            up,
            down,
            files,
            tasks,
        }
    }

    pub fn put(&self, hash: Hash) {
        let _ = self.up.send(Way::Put(hash));
    }

    /// The bytes must fit `purpose`: the image it names, but for a file.
    pub fn get(&self, hash: Hash, purpose: Purpose) {
        let target = match purpose {
            Purpose::File => &self.files,
            _ => &self.down,
        };
        let _ = target.send(Way::Get(hash, purpose));
    }
}

impl Drop for Blobs {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

type Blob = Link<TcpStream>;

enum Way {
    Put(Hash),
    Get(Hash, Purpose),
}

impl Way {
    /// Of the requests that wait, one of the lowest rank goes first: the
    /// picture the user opened, then what the chat and the members show, then
    /// the pictures of the games they play. A set of stickers, asked for
    /// whole as its picker opens, may be 100 MB.
    fn rank(&self) -> u8 {
        match self {
            Way::Put(_) | Way::Get(_, Purpose::Full | Purpose::File) => 0,
            Way::Get(_, Purpose::Thumb | Purpose::Avatar) => 1,
            Way::Get(_, Purpose::GameIcon | Purpose::GameWide) => 2,
            Way::Get(_, Purpose::Sticker) => 3,
        }
    }
}

/// What a request did, and whether the link is still good.
struct Done {
    event: BlobEvent,
    keep: bool,
}

async fn run(
    dial: Dial,
    dir: PathBuf,
    mut requests: mpsc::UnboundedReceiver<Way>,
    tell: impl Fn(BlobEvent),
) {
    let mut link = None;
    let mut waiting = Vec::new();
    loop {
        if waiting.is_empty() {
            let next = match link {
                Some(_) => timeout(IDLE, requests.recv()).await,
                None => Ok(requests.recv().await),
            };
            match next {
                Ok(Some(way)) => waiting.push(way),
                Ok(None) => return,
                Err(_) => {
                    link = None;
                    continue;
                }
            }
        }
        waiting.extend(std::iter::from_fn(|| requests.try_recv().ok()));
        // The first of its rank, so equal ones keep their order.
        let next = (0..waiting.len()).min_by_key(|&i| Way::rank(&waiting[i]));
        let way = waiting.remove(next.unwrap());
        let failed = Done {
            event: match way {
                Way::Put(hash) => BlobEvent::Unstored(hash),
                Way::Get(hash, _) => BlobEvent::Unfetched(hash),
            },
            keep: false,
        };
        let work = async {
            if link.is_none() {
                link = open(&dial).await;
            }
            let blob = link.as_mut()?;
            Some(match way {
                Way::Put(hash) => put(blob, &dir, hash).await,
                Way::Get(hash, purpose) => get(blob, &dir, hash, purpose).await,
            })
        };
        let done = survive(work).await.flatten().unwrap_or(failed);
        if !done.keep {
            link = None;
        }
        tell(done.event);
    }
}

async fn open(dial: &Dial) -> Option<Blob> {
    let (mut link, ..) = timeout(CONNECT_TIMEOUT, connect(dial)).await.ok()?.ok()?;
    send(&mut link, &Open::Blobs).await?;
    Some(link)
}

async fn put(link: &mut Blob, dir: &Path, hash: Hash) -> Done {
    let unstored = |keep| Done {
        event: BlobEvent::Unstored(hash),
        keep,
    };
    let path = cache::path(dir, hash);
    let open = move || {
        let file = std::fs::File::open(path)?;
        let size = file.metadata()?.len();
        Ok::<_, std::io::Error>((file, size))
    };
    let Ok(Ok((mut file, size))) = spawn_blocking(open).await else {
        return unstored(true);
    };
    let Some(size) = u32::try_from(size).ok().filter(|s| *s as usize <= MAX_FILE) else {
        return unstored(true);
    };
    if send(link, &BlobReq::Put { hash, size }).await.is_none() {
        return unstored(false);
    }
    // The server reads the bytes only once the user's budget lets the
    // `Put` go, at most `PUT_REFILL` for each `MAX_PICTURE` it begins,
    // so a write may wait that long before the bytes move.
    let cost = PUT_REFILL * (size as usize).div_ceil(MAX_PICTURE) as u32;
    let budget = Instant::now() + ANSWER_TIMEOUT + cost;
    let mut left = size as usize;
    while left > 0 {
        // A part at a time, off the core's thread. A file changed since
        // it was kept is no longer the blob: the server refuses it, and
        // one cut short ends the link before the bytes promised.
        let len = left.min(PART);
        let read = spawn_blocking(move || {
            let mut part = vec![0; len];
            file.read_exact(&mut part).map(|()| (file, part))
        });
        let Ok(Ok((back, part))) = read.await else {
            return unstored(false);
        };
        file = back;
        let by = budget.max(Instant::now() + WRITE_TIMEOUT);
        let sent = timeout_at(by, link.send(&BlobReq::Data(part))).await;
        if !matches!(sent, Ok(Ok(()))) {
            return unstored(false);
        }
        left -= len;
    }
    match recv(link, Instant::now() + ANSWER_TIMEOUT).await {
        Some(BlobReply::Stored) => Done {
            event: BlobEvent::Stored(hash),
            keep: true,
        },
        Some(BlobReply::Refused(_)) => unstored(true),
        _ => unstored(false),
    }
}

/// Where a blob's bytes go as they come: a picture's into memory, as its
/// sides need them whole, a file's into a part file of the cache's
/// directory, so no file is ever whole in memory.
enum Sink {
    Memory(Vec<u8>),
    Disk(PartWriter),
}

/// The blob, if it comes as a server must send it: its size within what
/// its purpose holds, in parts of `PART` but the last, each within
/// `PART_TIME` on average, and the image or file it is named for.
async fn get(link: &mut Blob, dir: &Path, hash: Hash, purpose: Purpose) -> Done {
    let unfetched = Done {
        event: BlobEvent::Unfetched(hash),
        keep: false,
    };
    // The parts on their way end the link with it.
    let unwritten = Done {
        event: BlobEvent::Unwritten(hash),
        keep: false,
    };
    if send(link, &BlobReq::Get(hash)).await.is_none() {
        return unfetched;
    }
    let size = match recv(link, Instant::now() + ANSWER_TIMEOUT).await {
        Some(BlobReply::Found { size }) if (1..=purpose.largest()).contains(&(size as usize)) => {
            size as usize
        }
        Some(BlobReply::Missing) => {
            return Done {
                event: BlobEvent::Missing(hash),
                keep: true,
            };
        }
        _ => return unfetched,
    };
    let mut sink = match purpose {
        Purpose::File => {
            let dir = dir.to_owned();
            match spawn_blocking(move || PartWriter::new(&dir)).await {
                Ok(Ok(part)) => Sink::Disk(part),
                _ => return unwritten,
            }
        }
        _ => Sink::Memory(Vec::with_capacity(size)),
    };
    let deadline = Instant::now() + PART_TIME * size.div_ceil(PART) as u32;
    let mut got = 0;
    while got < size {
        let part = match recv(link, deadline).await {
            Some(BlobReply::Data(part)) if part.len() == PART.min(size - got) => part,
            _ => return unfetched,
        };
        got += part.len();
        sink = match sink {
            Sink::Memory(mut bytes) => {
                bytes.extend_from_slice(&part);
                Sink::Memory(bytes)
            }
            Sink::Disk(mut writer) => {
                let write = move || writer.write(&part).map(|()| writer);
                match spawn_blocking(write).await {
                    Ok(Ok(writer)) => Sink::Disk(writer),
                    _ => return unwritten,
                }
            }
        };
    }
    // Off the core's thread, which carries the voice. A server that sends
    // other bytes under the name may not fill the cache with them.
    let checked = move || match sink {
        Sink::Memory(bytes) => {
            let fits = purpose.allows(Image::of(&bytes), bytes.len());
            Ok((fits && Hash::of(&bytes) == hash).then_some(Content::Bytes(bytes)))
        }
        Sink::Disk(writer) => {
            let (got, part) = writer.finish()?;
            Ok::<_, std::io::Error>((got == hash).then_some(Content::Part(part)))
        }
    };
    match spawn_blocking(checked).await {
        Ok(Ok(Some(content))) => Done {
            event: BlobEvent::Fetched(hash, content),
            keep: true,
        },
        Ok(Err(_)) => unwritten,
        _ => unfetched,
    }
}

async fn send<T: howl_proto::wire::Wire>(link: &mut Blob, msg: &T) -> Option<()> {
    timeout(WRITE_TIMEOUT, link.send(msg)).await.ok()?.ok()
}

async fn recv(link: &mut Blob, deadline: Instant) -> Option<BlobReply> {
    timeout_at(deadline, link.recv()).await.ok()?.ok()
}

#[cfg(test)]
mod tests {
    use howl_proto::{AVATAR_SIDE, Keypair, MAX_FILE, PUT_REFILL, THUMB_SIDE, accept};
    use image::codecs::jpeg::JpegEncoder;
    use tokio::net::TcpListener;

    use super::*;

    /// Runs `test` on the paused clock with auto-advance held off, so that
    /// only `advance` moves time: tokio holds it off while a blocking task
    /// runs, and it would jump while loopback data is in flight.
    use crate::harness::held;

    fn jpeg(width: u16, height: u16) -> Vec<u8> {
        let image = image::RgbImage::from_fn(width.into(), height.into(), |x, y| {
            image::Rgb([x as u8, y as u8, 7])
        });
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 80)
            .encode_image(&image)
            .unwrap();
        out
    }

    /// The replies a server that keeps to the rules sends for the blob.
    fn found(bytes: &[u8]) -> Vec<BlobReply> {
        let size = bytes.len() as u32;
        let parts = bytes.chunks(PART).map(|p| BlobReply::Data(p.to_vec()));
        std::iter::once(BlobReply::Found { size })
            .chain(parts)
            .collect()
    }

    /// A server that answers each `Get` with `replies`, whatever was asked,
    /// until the link goes. It tells `answered` once it sent each answer.
    async fn serving(replies: Vec<BlobReply>) -> (Dial, JoinHandle<()>) {
        serving_with(replies, mpsc::unbounded_channel().0).await
    }

    async fn serving_with(
        replies: Vec<BlobReply>,
        answered: mpsc::UnboundedSender<()>,
    ) -> (Dial, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let key = Keypair::generate();
        let dial = Dial {
            channel: None,
            recalled: 0,
            addr: listener.local_addr().unwrap().to_string(),
            me: Keypair::generate(),
            server: *key.public(),
            name: "Ann".into(),
            avatar: None,
            invite: None,
            off: false,
        };
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (mut link, _) = accept(stream, &key).await.unwrap();
            assert_eq!(link.recv::<Open>().await.unwrap(), Open::Blobs);
            while let Ok(BlobReq::Get(_)) = link.recv().await {
                for reply in &replies {
                    link.send(reply).await.unwrap();
                }
                let _ = answered.send(());
            }
        });
        (dial, server)
    }

    /// What one `get` of `hash` for `purpose` from the server comes to, and
    /// whether the server saw the link go after it.
    async fn fetch(replies: Vec<BlobReply>, hash: Hash, purpose: Purpose) -> (BlobEvent, bool) {
        let dir = tempfile::tempdir().unwrap();
        fetch_into(dir.path(), replies, hash, purpose).await
    }

    /// As `fetch`, with the cache's directory `dir`.
    async fn fetch_into(
        dir: &Path,
        replies: Vec<BlobReply>,
        hash: Hash,
        purpose: Purpose,
    ) -> (BlobEvent, bool) {
        let (dial, server) = serving(replies).await;
        let (tx, mut events) = mpsc::unbounded_channel();
        let blobs = Blobs::spawn(dial, dir.to_owned(), move |e| {
            let _ = tx.send(e);
        });
        blobs.get(hash, purpose);
        let event = timeout(Duration::from_secs(5), events.recv()).await;
        let event = event.expect("an answer in time").unwrap();
        let ended = timeout(Duration::from_secs(1), server).await.is_ok();
        (event, ended)
    }

    /// A server may send other bytes than the blob asked for; the client
    /// never takes them, and the link that brought them goes.
    #[tokio::test]
    async fn bytes_that_are_not_the_blob_asked_for_are_not_taken() {
        let (asked, other) = (jpeg(64, 48), jpeg(48, 64));
        let hash = Hash::of(&asked);
        let (event, ended) = fetch(found(&other), hash, Purpose::Thumb).await;
        assert_eq!((event, ended), (BlobEvent::Unfetched(hash), true));
        let (event, _) = fetch(found(&asked), hash, Purpose::Thumb).await;
        assert_eq!(event, BlobEvent::Fetched(hash, Content::Bytes(asked)));
    }

    /// A blob that does not fit what the client asked it for is not taken,
    /// even under its own hash; a file may be any bytes.
    #[tokio::test]
    async fn a_blob_that_does_not_fit_its_purpose_is_not_taken() {
        let thumb = jpeg(THUMB_SIDE, 64);
        let hash = Hash::of(&thumb);
        let (event, _) = fetch(found(&thumb), hash, Purpose::Avatar).await;
        assert_eq!(event, BlobEvent::Unfetched(hash));
        let text = b"hello".to_vec();
        let (event, _) = fetch(found(&text), Hash::of(&text), Purpose::Full).await;
        assert_eq!(event, BlobEvent::Unfetched(Hash::of(&text)));
        let avatar = jpeg(AVATAR_SIDE, AVATAR_SIDE);
        let hash = Hash::of(&avatar);
        let (event, _) = fetch(found(&avatar), hash, Purpose::Avatar).await;
        assert_eq!(event, BlobEvent::Fetched(hash, Content::Bytes(avatar)));
        let (event, _) = fetch(found(&text), Hash::of(&text), Purpose::File).await;
        assert!(matches!(event, BlobEvent::Fetched(_, Content::Part(_))));
    }

    /// A file comes into a part file of the cache's directory, never
    /// whole in memory, and takes its name only once its hash is right:
    /// other bytes leave nothing behind.
    #[tokio::test]
    async fn a_file_comes_to_the_disk_a_part_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let file: Vec<u8> = (0..3 * PART + 5).map(|i| (i % 253) as u8).collect();
        let hash = Hash::of(&file);
        let (event, _) = fetch_into(dir.path(), found(&file), hash, Purpose::File).await;
        let BlobEvent::Fetched(got, content) = event else {
            panic!("not fetched: {event:?}")
        };
        assert_eq!((got, content.len()), (hash, file.len() as u64));
        let job = cache::FileJob::Write(hash, content);
        assert_eq!(
            job.run(dir.path()),
            Some(cache::FileDone::Saved(hash, true))
        );
        assert_eq!(std::fs::read(cache::path(dir.path(), hash)).unwrap(), file);
        let other: Vec<u8> = file.iter().map(|b| b ^ 1).collect();
        let (event, _) = fetch_into(dir.path(), found(&other), hash, Purpose::File).await;
        assert_eq!(event, BlobEvent::Unfetched(hash));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// A blob must come as a server must send it: a size within what its
    /// purpose holds and above 0, in parts of `PART` but the last.
    #[tokio::test]
    async fn a_blob_sent_against_the_rules_is_not_taken() {
        let image = jpeg(1000, 1000);
        assert!(image.len() > PART, "two parts");
        let hash = Hash::of(&image);
        let mut halves = found(&image);
        let BlobReply::Data(first) = halves.remove(1) else {
            unreachable!()
        };
        let (a, b) = first.split_at(PART / 2);
        halves.splice(1..1, [a, b].map(|p| BlobReply::Data(p.to_vec())));
        let big = howl_proto::MAX_PICTURE as u32 + 1;
        let empty = vec![BlobReply::Found { size: 0 }, BlobReply::Data(Vec::new())];
        for replies in [halves, vec![BlobReply::Found { size: big }], empty] {
            let (event, ended) = fetch(replies, hash, Purpose::Full).await;
            assert_eq!((event, ended), (BlobEvent::Unfetched(hash), true));
        }
        let (event, _) = fetch(found(&image), hash, Purpose::Full).await;
        assert_eq!(event, BlobEvent::Fetched(hash, Content::Bytes(image)));
    }

    /// A blob's parts must come within `PART_TIME` each on average, from
    /// its `Found`: a server that sends one part and stalls is let go.
    #[tokio::test(start_paused = true)]
    async fn a_blob_that_stalls_is_let_go_in_part_time_per_part() {
        held(async {
            let image = jpeg(1000, 1000);
            let hash = Hash::of(&image);
            let mut replies = found(&image);
            replies.truncate(2);
            let (answered, mut answer) = mpsc::unbounded_channel();
            let (dial, server) = serving_with(replies, answered).await;
            let (tx, mut events) = mpsc::unbounded_channel();
            let blobs = Blobs::spawn(dial, PathBuf::new(), move |e| {
                let _ = tx.send(e);
            });
            blobs.get(hash, Purpose::Full);
            answer.recv().await.unwrap();
            // Lets the client read what came, while the clock stands.
            spawn_blocking(|| std::thread::sleep(Duration::from_millis(100)))
                .await
                .unwrap();
            let parts = image.len().div_ceil(PART) as u32;
            tokio::time::advance(PART_TIME * parts - Duration::from_millis(1)).await;
            assert!(events.try_recv().is_err(), "still on its way");
            tokio::time::advance(Duration::from_millis(2)).await;
            assert_eq!(events.recv().await, Some(BlobEvent::Unfetched(hash)));
            server.await.unwrap();
        })
        .await;
    }

    /// A server whose budget holds a `Put` back reads none of its bytes
    /// for up to `PUT_REFILL` for each `MAX_PICTURE` it begins; the upload
    /// waits for it, well past one write's `WRITE_TIMEOUT`, and then goes
    /// through.
    #[tokio::test(start_paused = true)]
    async fn an_upload_waits_out_the_servers_budget() {
        held(async {
            let dir = tempfile::tempdir().unwrap();
            let bytes: Vec<u8> = (0..MAX_FILE).map(|i| (i * 7 / 5) as u8).collect();
            let hash = Hash::of(&bytes);
            std::fs::write(cache::path(dir.path(), hash), &bytes).unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let key = Keypair::generate();
            let dial = Dial {
                channel: None,
                recalled: 0,
                addr: listener.local_addr().unwrap().to_string(),
                me: Keypair::generate(),
                server: *key.public(),
                name: "Ann".into(),
                avatar: None,
                invite: None,
                off: false,
            };
            let (asked, mut put) = mpsc::unbounded_channel();
            let (go, budget) = tokio::sync::oneshot::channel::<()>();
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let (mut link, _) = accept(stream, &key).await.unwrap();
                assert_eq!(link.recv::<Open>().await.unwrap(), Open::Blobs);
                let Ok(BlobReq::Put { size, .. }) = link.recv().await else {
                    panic!("no put")
                };
                asked.send(()).unwrap();
                budget.await.unwrap();
                let mut got = 0;
                while got < size as usize {
                    let Ok(BlobReq::Data(part)) = link.recv().await else {
                        panic!("no data")
                    };
                    got += part.len();
                }
                link.send(&BlobReply::Stored).await.unwrap();
            });
            let (tx, mut events) = mpsc::unbounded_channel();
            let blobs = Blobs::spawn(dial, dir.path().to_owned(), move |e| {
                let _ = tx.send(e);
            });
            blobs.put(hash);
            put.recv().await.unwrap();
            // Lets the client fill what the socket holds, while the clock
            // stands.
            spawn_blocking(|| std::thread::sleep(Duration::from_millis(300)))
                .await
                .unwrap();
            let refill = PUT_REFILL * MAX_FILE.div_ceil(MAX_PICTURE) as u32;
            tokio::time::advance(refill + ANSWER_TIMEOUT / 2).await;
            assert!(events.try_recv().is_err(), "still on its way");
            go.send(()).unwrap();
            assert_eq!(events.recv().await, Some(BlobEvent::Stored(hash)));
            server.await.unwrap();
        })
        .await;
    }

    /// The picture the user opens goes before the stickers that wait, and so
    /// does what the chat shows: a set of stickers comes whole, over many
    /// seconds. Those of one kind come in the order asked.
    #[tokio::test]
    async fn an_opened_picture_goes_before_the_stickers_that_wait() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let key = Keypair::generate();
        let dial = Dial {
            channel: None,
            recalled: 0,
            addr: listener.local_addr().unwrap().to_string(),
            me: Keypair::generate(),
            server: *key.public(),
            name: "Ann".into(),
            avatar: None,
            invite: None,
            off: false,
        };
        let (asked, mut asks) = mpsc::unbounded_channel();
        let (go, mut answer) = mpsc::unbounded_channel::<()>();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (mut link, _) = accept(stream, &key).await.unwrap();
            assert_eq!(link.recv::<Open>().await.unwrap(), Open::Blobs);
            while let Ok(BlobReq::Get(hash)) = link.recv().await {
                asked.send(hash.0[0]).unwrap();
                answer.recv().await;
                link.send(&BlobReply::Missing).await.unwrap();
            }
        });
        let blobs = Blobs::spawn(dial, PathBuf::new(), |_| {});
        let get = |n, purpose| blobs.get(Hash([n; 32]), purpose);
        let mut next = async || timeout(Duration::from_secs(5), asks.recv()).await.unwrap();
        get(1, Purpose::Sticker);
        assert_eq!(next().await, Some(1));
        get(2, Purpose::Sticker);
        get(3, Purpose::Sticker);
        get(4, Purpose::Thumb);
        get(5, Purpose::Avatar);
        get(6, Purpose::Full);
        for expected in [6, 4, 5, 2, 3] {
            go.send(()).unwrap();
            assert_eq!(next().await, Some(expected));
        }
    }

    /// The client lets an idle link go before the server's `IDLE_TIMEOUT`
    /// would end it.
    #[tokio::test(start_paused = true)]
    async fn an_idle_link_goes_before_the_server_ends_it() {
        held(async {
            const { assert!(IDLE.as_secs() < howl_proto::IDLE_TIMEOUT.as_secs()) };
            let avatar = jpeg(AVATAR_SIDE, AVATAR_SIDE);
            let hash = Hash::of(&avatar);
            let (dial, server) = serving(found(&avatar)).await;
            let (tx, mut events) = mpsc::unbounded_channel();
            let blobs = Blobs::spawn(dial, PathBuf::new(), move |e| {
                let _ = tx.send(e);
            });
            blobs.get(hash, Purpose::Avatar);
            assert!(matches!(events.recv().await, Some(BlobEvent::Fetched(..))));
            tokio::time::advance(IDLE).await;
            server.await.unwrap();
            drop(blobs);
        })
        .await;
    }

    /// On wire revision 3, a slow `Purpose::File` download uses its own link
    /// so a `Purpose::Thumb` download completes without waiting for it.
    #[tokio::test]
    async fn file_download_does_not_block_concurrent_image_download() {
        let dir = tempfile::tempdir().unwrap();
        let file = vec![7u8; PART];
        let thumb = jpeg(64, 48);
        let file_hash = Hash::of(&file);
        let thumb_hash = Hash::of(&thumb);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let key = Keypair::generate();
        let dial = Dial {
            channel: None,
            recalled: 0,
            addr: listener.local_addr().unwrap().to_string(),
            me: Keypair::generate(),
            server: *key.public(),
            name: "Ann".into(),
            avatar: None,
            invite: None,
            off: false,
        };
        let (file_started, mut on_file_started) = tokio::sync::oneshot::channel::<()>();
        let (release_file, wait_release) = tokio::sync::oneshot::channel::<()>();
        let file_clone = file.clone();
        let thumb_clone = thumb.clone();
        let server = tokio::spawn(async move {
            let mut file_started = Some(file_started);
            let mut wait_release = Some(wait_release);
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let (mut link, _) = accept(stream, &key).await.unwrap();
                let file_started = file_started.take();
                let wait_release = wait_release.take();
                let file_bytes = file_clone.clone();
                let thumb_bytes = thumb_clone.clone();
                tokio::spawn(async move {
                    assert_eq!(link.recv::<Open>().await.unwrap(), Open::Blobs);
                    match link.recv::<BlobReq>().await.unwrap() {
                        BlobReq::Get(h) if h == file_hash => {
                            if let Some(tx) = file_started {
                                let _ = tx.send(());
                            }
                            if let Some(rx) = wait_release {
                                let _ = rx.await;
                            }
                            link.send(&BlobReply::Found {
                                size: file_bytes.len() as u32,
                            })
                            .await
                            .unwrap();
                            link.send(&BlobReply::Data(file_bytes)).await.unwrap();
                        }
                        BlobReq::Get(h) if h == thumb_hash => {
                            link.send(&BlobReply::Found {
                                size: thumb_bytes.len() as u32,
                            })
                            .await
                            .unwrap();
                            link.send(&BlobReply::Data(thumb_bytes)).await.unwrap();
                        }
                        other => panic!("unexpected req: {other:?}"),
                    }
                });
            }
        });
        let (tx, mut events) = mpsc::unbounded_channel();
        let blobs = Blobs::spawn(dial, dir.path().to_owned(), move |e| {
            let _ = tx.send(e);
        });
        blobs.get(file_hash, Purpose::File);
        timeout(Duration::from_secs(5), &mut on_file_started)
            .await
            .unwrap()
            .unwrap();
        blobs.get(thumb_hash, Purpose::Thumb);
        let first = timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first, BlobEvent::Fetched(thumb_hash, Content::Bytes(thumb)));
        release_file.send(()).unwrap();
        let second = timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            second,
            BlobEvent::Fetched(h, Content::Part(_)) if h == file_hash
        ));
        server.await.unwrap();
    }
}
