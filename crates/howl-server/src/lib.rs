//! The Howl server: accepts encrypted links, lets in its members, keeps the
//! list of users online and their channels, relays voice, passes on and
//! keeps chat, and keeps the images and files its users share.

// They panic when the line cannot be written; `log` does not.
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

mod blobs;
mod conn;
mod extension;
mod hub;
mod index;
mod members;
mod pace;
mod reads;
mod recalls;
mod relay;
mod share;
mod stills;
mod store;
#[cfg(feature = "test-support")]
pub mod testing;
pub mod update;
mod voice;

use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt::Display;
use std::io::{self, Write as _};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

// What `bind`, `public_key` and `admin_invite` take and give, so a caller
// needs no howl-proto.
pub use howl_proto::{Keypair, PublicKey, Scopes, Token};
use howl_proto::{MAX_CHANNELS, host_of, now_ms, valid_name};
pub use hub::OFFLINE_GRACE;
use rusqlite::Connection;
pub use store::backup;
use tokio::net::{TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{self, AbortHandle, JoinError, JoinSet};
use tokio::time::timeout;

use crate::blobs::Shared;
use crate::conn::Bounds;
use crate::hub::{Ending, Kept, ToHub};
use crate::index::Index;
use crate::store::DbLock;

const ACCEPT_RETRY: Duration = Duration::from_millis(100);
/// How many port 0 pairs `bind` tries, as each pick's UDP port may be in
/// use.
const BIND_TRIES: usize = 8;
/// How long a stop waits for the server's tasks. rusqlite's busy timeout
/// holds each statement's wait for a lock to 5 s, and once the hub has
/// stopped, the writer meets a lock that stays at most three times: in the
/// write it started, in one more try, and in the checkpoint. The rest is
/// for the disk, which has no bound of its own, so this bounds the stop,
/// not the writer.
const STOP_WAIT: Duration = Duration::from_secs(20);
const WRITER: &str = "database writer";
/// A client that stops reading must not hold its task forever.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// The bytes the blobs may take on the disk before the ones used longest
/// ago go: about 9000 chat pictures, or 1 GiB reserved for pictures plus
/// 30 whole 100 MiB files.
pub const BLOB_QUOTA: u64 = 4 << 30;
/// Unauthenticated connections completing the handshake or awaiting
/// admission: bounded globally and per IP so a connection flood cannot
/// exhaust file descriptors or handshake CPU.
const MAX_HANDSHAKES: usize = 128;
const MAX_IP_HANDSHAKES: usize = 16;
const MAX_CONNS: usize = howl_proto::MAX_ONLINE * (1 + howl_proto::BLOB_LINKS) + MAX_HANDSHAKES;
/// The slowest pace `set_blob_kbps` takes. At it, the parts of every `Get`
/// in flight at once still go within `PART_TIME` each, as clients expect.
pub const MIN_BLOB_KBPS: u32 = 128;
const _: () = assert!(
    (howl_proto::BLOBS_IN_FLIGHT * howl_proto::PART * 8) as u64
        <= MIN_BLOB_KBPS as u64 * 1000 * howl_proto::PART_TIME.as_secs()
);

/// What the relayed lanes may carry together by default, in Mbit/s: twelve
/// lanes at the default relay bitrate.
pub const RELAY_MBPS: u32 = 50;

/// Writes a line to the server's log, its stderr. The log may be on the full
/// disk that the line tells of, or a pipe whose reader has ended, and the
/// server runs on without the line.
pub fn log(line: impl Display) {
    let _ = writeln!(io::stderr(), "{line}");
}

/// TCP carries the links and UDP the voice and relayed lanes, both on one
/// port number.
pub struct Server {
    listener: TcpListener,
    udp: UdpSocket,
    key: Arc<Keypair>,
    db: Connection,
    lock: DbLock,
    kept: Kept,
    blob_kbps: Option<u32>,
    /// Where each `Put`'s bytes wait until the database takes them.
    incoming: PathBuf,
    address: Option<String>,
    relay_mbps: u32,
}

impl Server {
    /// `db` holds the channels, the chat, the members, the images and the
    /// files, and is created when missing; `:memory:` keeps them only while
    /// the server runs. A new one lets in only whom it invites, and has the
    /// channels `seed` names, in order: users land in the first. A
    /// database from before channels had ids takes them too, and keeps
    /// its other channels after them.
    pub async fn bind(
        addr: impl ToSocketAddrs,
        key: Keypair,
        seed: Vec<String>,
        db: &Path,
    ) -> io::Result<Self> {
        check_channels(&seed)?;
        let (conn, lock) = store::open(db, &seed)?;
        let incoming = store::incoming(db)?;
        let db = conn;
        let (recent, events, plain) = store::recent(&db)?;
        let kept = Kept {
            next_seq: store::next_seq(&db, now_ms())?,
            book: store::book(&db, now_ms())?,
            index: Index::new(store::blobs(&db)?, BLOB_QUOTA),
            recent,
            events,
            plain,
            reads: store::reads(&db)?,
            recalls: store::recalls(&db)?,
        };
        let (listener, udp) = bind_port_pair(addr, |addr| async move {
            let listener = TcpListener::bind(addr).await?;
            let udp = UdpSocket::bind(listener.local_addr()?).await?;
            Ok((listener, udp))
        })
        .await?;
        Ok(Self {
            listener,
            udp,
            key: Arc::new(key),
            db,
            lock,
            kept,
            blob_kbps: None,
            incoming,
            address: None,
            relay_mbps: RELAY_MBPS,
        })
    }

    /// The bytes the blobs may take before the ones used longest ago go;
    /// `BLOB_QUOTA` until set.
    pub fn set_blob_quota(&mut self, bytes: u64) {
        self.kept.index.quota = bytes;
    }

    /// What the lanes the server relays may carry together, in Mbit/s;
    /// `RELAY_MBPS` until set. 0 relays none.
    pub fn set_relay_mbps(&mut self, mbps: u32) {
        self.relay_mbps = mbps;
    }

    /// The pace, in kbit/s, of all the blob bytes the server sends, so
    /// that pictures and files leave room on a small uplink for the voice. None
    /// until set; at least `MIN_BLOB_KBPS`.
    pub fn set_blob_kbps(&mut self, kbps: u32) -> io::Result<()> {
        if kbps < MIN_BLOB_KBPS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("--blob-kbps {kbps} is below {MIN_BLOB_KBPS}"),
            ));
        }
        self.blob_kbps = Some(kbps);
        Ok(())
    }

    /// Sets the server's public `host:port`, returned in `ServerMsg::Invite`
    /// so LAN admins produce reachable links.
    pub fn set_address(&mut self, addr: String) -> io::Result<()> {
        if host_of(&addr).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("bad --address {addr:?}"),
            ));
        }
        self.address = Some(addr);
        Ok(())
    }

    /// The invite that makes its user an admin, once kept on the disk, so
    /// that the operator can give it to the first admin. Without `new`,
    /// the one not used yet, or a new one while the server has no admin;
    /// `None` once it has one. `new` makes one even then, for when every
    /// admin lost their key.
    pub fn admin_invite(&mut self, new: bool) -> io::Result<Option<Token>> {
        self.change_book(|book| book.admin_invite(new))
    }

    /// Whether anyone who connects becomes a member, without an invite,
    /// once kept on the disk. Admins may change it while the server runs.
    pub fn set_open(&mut self, open: bool) -> io::Result<()> {
        self.change_book(|book| book.set_open(open))
    }

    /// `n` member invites from the operator, once kept on the disk, for
    /// tests that need members without an admin to invite them. They never
    /// expire and outlast a new `admin_invite`.
    #[cfg(feature = "test-support")]
    pub fn member_invites(&mut self, n: usize) -> io::Result<Vec<Token>> {
        self.change_book(|book| (0..n).map(|_| book.member_invite()).collect())
    }

    /// Registers the key `id` as the extension `name` and grants it
    /// `scopes`, once kept on the disk, for an operator who runs the
    /// extension themselves, as `howl-bot dev` does. Its link then needs
    /// no extension link, and gets `scopes` within what it wants. Members
    /// see it as never approved by an admin.
    pub fn grant_extension(&mut self, id: PublicKey, name: &str, scopes: Scopes) -> io::Result<()> {
        if !valid_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("bad extension name {name:?}"),
            ));
        }
        let id = howl_proto::UserId(id);
        if self.kept.book.members.contains_key(&id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the key is a member's",
            ));
        }
        self.change_book(|book| book.grant_extension(id, name, scopes, now_ms()))
    }

    /// An extension link from the operator, once kept on the disk, for
    /// tests that register an extension without an admin to ask for one.
    #[cfg(feature = "test-support")]
    pub fn extension_link(&mut self) -> io::Result<Token> {
        let made = self.change_book(|book| book.extension_link(None, now_ms()));
        made?
            .map(|(token, _)| token)
            .map_err(|denied| io::Error::other(format!("no extension link: {denied:?}")))
    }

    /// Lets the database grow by `bytes` and no more, for tests of a disk
    /// that is nearly full: past them SQLite answers `SQLITE_FULL`.
    #[cfg(feature = "test-support")]
    pub fn leave_room(&mut self, bytes: u32) -> io::Result<()> {
        store::leave_room(&self.db, bytes).map_err(io::Error::other)
    }

    /// Applies `change` to the book and keeps the book on the disk. When
    /// the disk refuses, the book stays as it was, so no later call returns
    /// a token the disk does not have.
    fn change_book<T>(&mut self, change: impl FnOnce(&mut members::Book) -> T) -> io::Result<T> {
        let before = self.kept.book.clone();
        let made = change(&mut self.kept.book);
        if self.kept.book.take_changed()
            && let Err(e) = store::keep(&mut self.db, &self.kept.book)
        {
            self.kept.book = before;
            return Err(io::Error::other(e));
        }
        Ok(made)
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    pub fn public_key(&self) -> PublicKey {
        *self.key.public()
    }

    /// Serves until `stop` completes. Then it ends every link, writes the
    /// chat and the membership changes still waiting for the disk, and
    /// returns. It fails when the hub, the relay or the writer ended before
    /// the stop or panicked, when the disk refused membership changes, and
    /// when the tasks took longer than `STOP_WAIT` to stop. The writer is a
    /// thread, which no abort reaches: after such a stop, or when `run` is
    /// dropped, it still writes what it holds, unless the process ends
    /// first, and keeps the database locked until then.
    pub async fn run(self, stop: impl Future<Output = ()>) -> io::Result<()> {
        let (hub_tx, hub_rx) = mpsc::channel(hub::INBOX);
        let (voice_tx, voice_rx) = mpsc::unbounded_channel();
        let bounds = Bounds {
            relay_bitrates: howl_proto::relay_bitrates(hub::relay_ceiling(self.relay_mbps)),
        };
        let (writes, writer) = store::writer(self.db, self.lock);
        let shared = Arc::new(Shared::new(writes.disk(), self.blob_kbps, self.incoming));
        let (ip_bans, bans) = watch::channel(self.kept.book.ip_bans());
        let mut tasks = Tasks::default();
        let hub = hub::run(
            hub_rx,
            voice_tx,
            writes,
            self.kept,
            (self.address, self.relay_mbps),
            ip_bans,
        );
        tasks.spawn("hub", async move {
            hub.await;
            Ok(())
        });
        let voice = voice::run(self.udp, voice_rx);
        tasks.spawn("voice relay", async move {
            voice.await;
            Ok(())
        });
        tasks.spawn(WRITER, joined(writer));
        let (key, hub) = (self.key, hub_tx.clone());
        let paces = extension::Paces::default();
        let link = move |stream, ip, conn, handshake| {
            let shared = Arc::clone(&shared);
            conn::serve(
                stream,
                ip,
                key.clone(),
                hub.clone(),
                conn,
                bounds.clone(),
                shared,
                bans.clone(),
                paces.clone(),
                Some(handshake),
            )
        };
        serve(tasks, self.listener, link, hub_tx, stop).await
    }
}

/// The tasks that run as long as the server, each with its name. Dropping
/// the set aborts them, so none outlives `Server::run`. A task's error says
/// that it failed at its work, as the writer does when the disk refused
/// membership changes.
#[derive(Default)]
struct Tasks {
    set: JoinSet<io::Result<()>>,
    running: Vec<(task::Id, &'static str)>,
}

impl Tasks {
    fn spawn(
        &mut self,
        name: &'static str,
        task: impl Future<Output = io::Result<()>> + Send + 'static,
    ) -> AbortHandle {
        let handle = self.set.spawn(task);
        self.running.push((handle.id(), name));
        handle
    }

    /// Waits for a task to end; `None` once none is left.
    async fn next(&mut self) -> Option<(&'static str, Result<io::Result<()>, JoinError>)> {
        let end = self.set.join_next_with_id().await?;
        let id = end.as_ref().map_or_else(JoinError::id, |(id, _)| *id);
        let at = self.running.iter().position(|(i, _)| *i == id)?;
        Some((self.running.swap_remove(at).1, end.map(|(_, done)| done)))
    }
}

/// What a task's end says went wrong; `None` when it did its work.
fn failed(name: &str, end: Result<io::Result<()>, JoinError>) -> Option<String> {
    match end {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(format!("the {name} failed: {e}")),
        Err(e) => Some(format!("the {name} failed: {e}")),
    }
}

/// Ends with what `thread` returns, and panics when it did. A thread of
/// its own waits for it: the runtime would wait for a blocking task
/// without a bound when it shuts down.
fn joined(
    thread: thread::JoinHandle<io::Result<()>>,
) -> impl Future<Output = io::Result<()>> + Send + 'static {
    let (tx, rx) = oneshot::channel();
    thread::spawn(move || {
        let _ = tx.send(thread.join());
    });
    async move {
        match rx.await {
            Ok(Ok(done)) => done,
            Ok(Err(panic)) => std::panic::resume_unwind(panic),
            Err(_) => Ok(()),
        }
    }
}

/// Tracks concurrent unauthenticated connections globally and per peer IP.
#[derive(Clone, Default)]
struct Handshakes {
    counts: Arc<Mutex<HandshakeCounts>>,
}

#[derive(Default)]
struct HandshakeCounts {
    total: usize,
    by_ip: HashMap<IpAddr, usize>,
}

/// Held while a link has not yet been admitted by the hub. Dropping it
/// returns its slot to `Handshakes`.
pub struct HandshakePermit {
    ip: IpAddr,
    counts: Arc<Mutex<HandshakeCounts>>,
}

impl Handshakes {
    fn try_acquire(&self, ip: IpAddr) -> Option<HandshakePermit> {
        let ip = ip.to_canonical();
        let mut guard = self.counts.lock().unwrap();
        if guard.total >= MAX_HANDSHAKES {
            return None;
        }
        let per_ip = guard.by_ip.get(&ip).copied().unwrap_or(0);
        if per_ip >= MAX_IP_HANDSHAKES {
            return None;
        }
        guard.total += 1;
        *guard.by_ip.entry(ip).or_default() += 1;
        Some(HandshakePermit {
            ip,
            counts: Arc::clone(&self.counts),
        })
    }
}

impl Drop for HandshakePermit {
    fn drop(&mut self) {
        let mut guard = self.counts.lock().unwrap();
        guard.total = guard.total.saturating_sub(1);
        if let Some(n) = guard.by_ip.get_mut(&self.ip) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                guard.by_ip.remove(&self.ip);
            }
        }
    }
}

/// Serves until `stop` completes or one of `tasks` ends, then stops the
/// rest, so the server never runs on with a part missing.
async fn serve<L: Future<Output = Ending> + Send + 'static>(
    mut tasks: Tasks,
    listener: TcpListener,
    link: impl Fn(TcpStream, IpAddr, u64, HandshakePermit) -> L,
    hub: mpsc::Sender<ToHub>,
    stop: impl Future<Output = ()>,
) -> io::Result<()> {
    let mut links = JoinSet::new();
    let mut failures = Vec::new();
    tokio::select! {
        // First, so a task that ended before the stop is a failure,
        // whatever else is ready.
        biased;
        Some((name, end)) = tasks.next() => {
            failures.push(failed(name, end).unwrap_or_else(|| format!("the {name} stopped")));
        }
        () = stop => {}
        never = accept(listener, link, &hub, &mut links) => match never {},
    }
    let stopping = async {
        // The hub ends, and with it its senders to the relay and the
        // writer, which end them in turn.
        let _ = hub.send(ToHub::Stop).await;
        // Every link ends, the ones still logging in among them, which the
        // hub never had.
        links.shutdown().await;
        while let Some((name, end)) = tasks.next().await {
            failures.extend(failed(name, end));
        }
    };
    if timeout(STOP_WAIT, stopping).await.is_err() {
        let late: Vec<_> = tasks.running.iter().map(|(_, name)| *name).collect();
        let mut e = format!(
            "the {} did not stop within {STOP_WAIT:?}",
            late.join(" and the ")
        );
        if late.contains(&WRITER) {
            e.push_str(", so chat and membership changes it held may be unsaved");
        }
        failures.push(e);
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(failures.join("; ")))
    }
}

/// Accepts links, and tells the hub of each one that ends, one that
/// panicked among them, as the hub keeps a session until then.
async fn accept<L: Future<Output = Ending> + Send + 'static>(
    listener: TcpListener,
    link: impl Fn(TcpStream, IpAddr, u64, HandshakePermit) -> L,
    hub: &mpsc::Sender<ToHub>,
    links: &mut JoinSet<Ending>,
) -> Infallible {
    let mut conns = HashMap::new();
    let mut conn = 0u64;
    let handshakes = Handshakes::default();
    loop {
        tokio::select! {
            got = listener.accept() => match got {
                Ok((stream, peer)) => {
                    if conns.len() >= MAX_CONNS {
                        drop(stream);
                        continue;
                    }
                    let Some(permit) = handshakes.try_acquire(peer.ip()) else {
                        drop(stream);
                        continue;
                    };
                    // Without it the link still works, only later.
                    let _ = stream.set_nodelay(true);
                    conn += 1;
                    let task = links.spawn(link(stream, peer.ip(), conn, permit)).id();
                    conns.insert(task, conn);
                }
                // Such errors, like running out of file descriptors, pass;
                // the listener stays usable.
                Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
            },
            Some(end) = links.join_next_with_id() => {
                let (task, ending) = end.unwrap_or_else(|e| (e.id(), Ending::Lost));
                if let Some(conn) = conns.remove(&task) {
                    let _ = hub.send(ToHub::Leave { conn, ending }).await;
                }
            }
        }
    }
}

/// Calls `bind` on each address `addr` gives until one succeeds. With port
/// 0 the system picks a free TCP port, whose UDP twin may be in use, so a
/// pick that meets one in use is tried again.
async fn bind_port_pair<T, F: Future<Output = io::Result<T>>>(
    addr: impl ToSocketAddrs,
    mut bind: impl FnMut(SocketAddr) -> F,
) -> io::Result<T> {
    let mut last = io::Error::new(io::ErrorKind::InvalidInput, "no address to bind");
    for addr in tokio::net::lookup_host(addr).await? {
        let tries = if addr.port() == 0 { BIND_TRIES } else { 1 };
        for _ in 0..tries {
            match bind(addr).await {
                Ok(bound) => return Ok(bound),
                Err(e) => {
                    let again = e.kind() == io::ErrorKind::AddrInUse;
                    last = e;
                    if !again {
                        break;
                    }
                }
            }
        }
    }
    Err(last)
}

fn check_channels(names: &[String]) -> io::Result<()> {
    let bad = |why: String| Err(io::Error::new(io::ErrorKind::InvalidInput, why));
    if !(1..=MAX_CHANNELS).contains(&names.len()) {
        return bad(format!("expected 1 to {MAX_CHANNELS} channels"));
    }
    for (i, name) in names.iter().enumerate() {
        if !valid_name(name) {
            return bad(format!("bad channel name {name:?}"));
        }
        if names[..i].contains(name) {
            return bad(format!("channel {name:?} given twice"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::future::{pending, ready};

    use tokio::time::Instant;

    use super::*;

    /// Serves `tasks` and a hub that ends at the stop, as the real one does,
    /// and drops `held` then, as the real one drops its sender to the
    /// writer.
    async fn serve_with(
        mut tasks: Tasks,
        held: impl Send + 'static,
        stop: impl Future<Output = ()>,
    ) -> io::Result<()> {
        let (hub, mut inbox) = mpsc::channel(hub::INBOX);
        tasks.spawn("hub", async move {
            let _held = held;
            while let Some(msg) = inbox.recv().await {
                if matches!(msg, ToHub::Stop) {
                    break;
                }
            }
            Ok(())
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let link = |_: TcpStream, _: IpAddr, _: u64, _: HandshakePermit| async { Ending::HungUp };
        let serving = serve(tasks, listener, link, hub, stop);
        timeout(2 * STOP_WAIT, serving)
            .await
            .expect("the server hung")
    }

    /// A writer thread that does `end` once `release` is dropped.
    fn writer(
        end: impl FnOnce() -> io::Result<()> + Send + 'static,
    ) -> (
        std::sync::mpsc::Sender<()>,
        thread::JoinHandle<io::Result<()>>,
    ) {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let thread = thread::spawn(move || {
            while held.recv().is_ok() {}
            end()
        });
        (release, thread)
    }

    #[tokio::test]
    async fn a_stop_ends_every_task_and_returns_ok() {
        let (release, thread) = writer(|| Ok(()));
        let mut tasks = Tasks::default();
        tasks.spawn(WRITER, joined(thread));
        serve_with(tasks, release, ready(())).await.unwrap();
    }

    #[tokio::test]
    async fn a_task_that_ends_or_panics_first_ends_the_server_with_an_error() {
        let mut tasks = Tasks::default();
        tasks.spawn("voice relay", async { Ok(()) });
        let e = serve_with(tasks, (), pending()).await.unwrap_err();
        assert_eq!(e.to_string(), "the voice relay stopped");

        let mut tasks = Tasks::default();
        tasks.spawn("voice relay", async { panic!("a bug") });
        let e = serve_with(tasks, (), pending()).await.unwrap_err();
        assert!(e.to_string().starts_with("the voice relay failed"), "{e}");

        let mut tasks = Tasks::default();
        tasks.spawn(WRITER, joined(thread::spawn(|| panic!("a bug"))));
        let e = serve_with(tasks, (), pending()).await.unwrap_err();
        assert!(
            e.to_string().starts_with("the database writer failed"),
            "{e}"
        );
    }

    /// The stop is ready as soon as the task has ended, so both are ready
    /// when the server looks; without an order it would take either.
    #[tokio::test]
    async fn a_task_that_ended_before_the_stop_fails_it() {
        for _ in 0..64 {
            let mut tasks = Tasks::default();
            let relay = tasks.spawn("voice relay", async { Ok(()) });
            let stop = async move {
                while !relay.is_finished() {
                    task::yield_now().await;
                }
            };
            let e = serve_with(tasks, (), stop).await.unwrap_err();
            assert_eq!(e.to_string(), "the voice relay stopped");
        }
    }

    #[tokio::test]
    async fn after_a_task_ends_first_the_rest_stop_in_order() {
        let (written, all) = std::sync::mpsc::channel();
        let (release, thread) = writer(move || {
            written.send(()).unwrap();
            Ok(())
        });
        let mut tasks = Tasks::default();
        tasks.spawn("voice relay", async { Ok(()) });
        tasks.spawn(WRITER, joined(thread));
        let e = serve_with(tasks, release, pending()).await.unwrap_err();
        assert_eq!(e.to_string(), "the voice relay stopped");
        assert!(all.try_recv().is_ok(), "the writer did not finish");
    }

    #[tokio::test]
    async fn a_failed_stop_names_every_failure() {
        let (release, thread) = writer(|| panic!("a bug"));
        let mut tasks = Tasks::default();
        tasks.spawn("voice relay", async { Ok(()) });
        tasks.spawn(WRITER, joined(thread));
        let e = serve_with(tasks, release, pending()).await.unwrap_err();
        let e = e.to_string();
        assert!(
            e.starts_with("the voice relay stopped; the database writer failed"),
            "{e}"
        );
    }

    /// The disk refused membership changes, which the writer kept until
    /// the stop: the stop fails with them, in the one list of failures.
    #[tokio::test]
    async fn a_writer_whose_changes_the_disk_refused_fails_the_stop() {
        let (release, thread) = writer(|| Err(io::Error::other("1 change was not saved")));
        let mut tasks = Tasks::default();
        tasks.spawn("voice relay", async { Ok(()) });
        tasks.spawn(WRITER, joined(thread));
        let e = serve_with(tasks, release, pending()).await.unwrap_err();
        assert_eq!(
            e.to_string(),
            "the voice relay stopped; the database writer failed: 1 change was not saved"
        );
    }

    #[tokio::test]
    async fn a_writer_that_panics_during_the_stop_fails_it() {
        let (release, thread) = writer(|| panic!("a bug"));
        let mut tasks = Tasks::default();
        tasks.spawn(WRITER, joined(thread));
        let e = serve_with(tasks, release, ready(())).await.unwrap_err();
        assert!(
            e.to_string().starts_with("the database writer failed"),
            "{e}"
        );
    }

    /// Neither the stop nor the runtime's shutdown after it waits for a
    /// writer that hangs, so the process can end.
    #[test]
    fn a_stop_waits_for_a_stuck_writer_only_so_long() {
        let (release, thread) = writer(|| Ok(()));
        let (done, ended) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .start_paused(true)
                .build()
                .unwrap();
            let stopped = runtime.block_on(async {
                let mut tasks = Tasks::default();
                tasks.spawn(WRITER, joined(thread));
                let start = Instant::now();
                let served = serve_with(tasks, (), ready(())).await;
                (served, start.elapsed())
            });
            drop(runtime);
            let _ = done.send(stopped);
        });
        let (served, took) = ended
            .recv_timeout(Duration::from_secs(10))
            .expect("the shutdown hung");
        let e = served.unwrap_err();
        assert_eq!(
            e.to_string(),
            "the database writer did not stop within 20s, so chat and membership changes it held may be \
             unsaved"
        );
        assert!((STOP_WAIT..STOP_WAIT + Duration::from_secs(1)).contains(&took));
        drop(release);
    }

    #[tokio::test]
    async fn no_task_outlives_the_server() {
        let (started, running) = oneshot::channel();
        let (held, gone) = oneshot::channel::<()>();
        let mut tasks = Tasks::default();
        tasks.spawn("voice relay", async move {
            let _held = held;
            let _ = started.send(());
            pending().await
        });
        let serving = serve_with(tasks, (), pending());
        tokio::select! {
            _ = serving => panic!("the server ended"),
            started = running => started.expect("the task never ran"),
        }
        let ended = timeout(Duration::from_secs(5), gone).await;
        assert!(matches!(ended, Ok(Err(_))), "the task runs on");
    }

    #[tokio::test]
    async fn the_hub_hears_of_every_link_that_ends_one_that_panicked_too() {
        let (hub, mut inbox) = mpsc::channel(hub::INBOX);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let link = |_: TcpStream, _: IpAddr, conn: u64, _permit: HandshakePermit| async move {
            assert_ne!(conn, 2, "a bug");
            Ending::HungUp
        };
        let serving = tokio::spawn(serve(Tasks::default(), listener, link, hub, pending()));
        for conn in 1..=3 {
            let _client = TcpStream::connect(addr).await.unwrap();
            let left = timeout(Duration::from_secs(5), inbox.recv()).await;
            // A panic is no hang-up: the client may log in again.
            let ending = if conn == 2 {
                Ending::Lost
            } else {
                Ending::HungUp
            };
            assert!(
                matches!(left, Ok(Some(ToHub::Leave { conn: c, ending: e })) if c == conn && e == ending),
                "no Leave for link {conn}"
            );
        }
        serving.abort();
    }

    /// The calls `bind_port_pair` makes, when the first `fails` fail with
    /// `kind`, and what it returns.
    async fn binds(addr: &str, fails: usize, kind: io::ErrorKind) -> (usize, io::Result<()>) {
        let mut calls = 0;
        let bound = bind_port_pair(addr, |_| {
            calls += 1;
            let fail = calls <= fails;
            async move { if fail { Err(kind.into()) } else { Ok(()) } }
        })
        .await;
        (calls, bound)
    }

    #[tokio::test]
    async fn port_0_tries_again_while_its_pick_is_in_use_and_a_fixed_port_does_not() {
        use io::ErrorKind::{AddrInUse, PermissionDenied};
        let (calls, bound) = binds("127.0.0.1:0", 2, AddrInUse).await;
        assert!(bound.is_ok());
        assert_eq!(calls, 3);
        let (calls, bound) = binds("127.0.0.1:0", BIND_TRIES + 1, AddrInUse).await;
        assert_eq!(bound.unwrap_err().kind(), AddrInUse);
        assert_eq!(calls, BIND_TRIES, "port 0 tries past its bound");
        let (calls, bound) = binds("127.0.0.1:0", 1, PermissionDenied).await;
        assert_eq!(bound.unwrap_err().kind(), PermissionDenied);
        assert_eq!(calls, 1, "only a port in use is tried again");
        let (calls, bound) = binds("127.0.0.1:7878", 1, AddrInUse).await;
        assert_eq!(bound.unwrap_err().kind(), AddrInUse);
        assert_eq!(calls, 1, "a fixed port is tried again");
    }

    #[tokio::test]
    async fn a_fixed_port_whose_udp_twin_is_in_use_fails() {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = udp.local_addr().unwrap();
        let bound = Server::bind(
            addr,
            Keypair::generate(),
            vec!["Lobby".into()],
            Path::new(":memory:"),
        )
        .await;
        assert_eq!(
            bound.err().map(|e| e.kind()),
            Some(io::ErrorKind::AddrInUse)
        );
    }

    #[tokio::test]
    async fn admin_invite_is_stored_before_returning_and_fails_when_db_unwritable() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("server.db");
        let mut server = Server::bind(
            "127.0.0.1:0",
            Keypair::generate(),
            vec!["Lobby".into()],
            &db,
        )
        .await
        .unwrap();
        let token = server.admin_invite(false).unwrap().unwrap();
        // Visible on disk immediately, before `run` or printing.
        let reader = Connection::open(&db).unwrap();
        let stored = |token: Token| {
            let found = "SELECT count(*) FROM invite WHERE token = ?1";
            reader.query_row(found, [token.0], |row| row.get::<_, i64>(0))
        };
        assert_eq!(stored(token).unwrap(), 1);
        // If writing fails, admin_invite returns Err rather than an unstored token.
        reader
            .execute_batch(
                "CREATE TRIGGER fail_invite BEFORE INSERT ON invite
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
            .unwrap();
        assert!(server.admin_invite(true).is_err());
        // Nor does a later call, once the disk takes writes again.
        reader.execute_batch("DROP TRIGGER fail_invite").unwrap();
        let again = server.admin_invite(false).unwrap().unwrap();
        assert_eq!(stored(again).unwrap(), 1);
    }

    #[tokio::test]
    async fn a_second_server_on_the_same_database_fails_clearly() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("server.db");
        let first = Server::bind(
            "127.0.0.1:0",
            Keypair::generate(),
            vec!["Lobby".into()],
            &db,
        )
        .await
        .unwrap();
        let second = Server::bind(
            "127.0.0.1:0",
            Keypair::generate(),
            vec!["Lobby".into()],
            &db,
        )
        .await;
        let err = second.err().expect("second server must fail");
        assert_eq!(err.kind(), io::ErrorKind::ResourceBusy);
        assert!(
            err.to_string().contains("another Howl server uses"),
            "{err}"
        );
        drop(first);
        assert!(
            Server::bind(
                "127.0.0.1:0",
                Keypair::generate(),
                vec!["Lobby".into()],
                &db
            )
            .await
            .is_ok()
        );
    }

    /// The writer may still write after `run` ends or is dropped; until it
    /// is done, a second server finds the database in use.
    #[tokio::test]
    async fn the_database_stays_locked_while_the_writer_still_writes() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("server.db");
        let bind = || {
            Server::bind(
                "127.0.0.1:0",
                Keypair::generate(),
                vec!["Lobby".into()],
                &db,
            )
        };
        let first = bind().await.unwrap();
        // A reader that holds the log keeps the writer's last checkpoint
        // waiting.
        let reader = Connection::open(&db).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let count = "SELECT count(*) FROM sqlite_schema";
        reader
            .query_row(count, [], |row| row.get::<_, i64>(0))
            .unwrap();
        let running = timeout(Duration::from_millis(100), first.run(pending())).await;
        assert!(running.is_err(), "the server stopped by itself");

        let second = bind().await;
        assert_eq!(
            second.err().map(|e| e.kind()),
            Some(io::ErrorKind::ResourceBusy)
        );
        reader.execute_batch("COMMIT").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match bind().await {
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::ResourceBusy && Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(e) => panic!("{e}"),
            }
        }
    }

    #[test]
    fn handshake_permits_enforce_per_ip_and_global_limits() {
        let handshakes = Handshakes::default();
        let ip_a: IpAddr = "198.51.100.1".parse().unwrap();
        let ip_b: IpAddr = "::ffff:198.51.100.1".parse().unwrap();
        let mut held = Vec::new();
        for _ in 0..MAX_IP_HANDSHAKES {
            held.push(handshakes.try_acquire(ip_a).unwrap());
        }
        assert!(handshakes.try_acquire(ip_a).is_none());
        assert!(
            handshakes.try_acquire(ip_b).is_none(),
            "IPv4-mapped IPv6 shares the IPv4 bucket"
        );
        held.pop();
        assert!(handshakes.try_acquire(ip_a).is_some());

        held.clear();
        for n in 0..MAX_HANDSHAKES {
            let ip = IpAddr::from([(n / 250 + 10) as u8, 0, 0, (n % 250 + 1) as u8]);
            held.push(handshakes.try_acquire(ip).unwrap());
        }
        assert!(
            handshakes
                .try_acquire("203.0.113.9".parse().unwrap())
                .is_none(),
            "global cap reached"
        );
        held.pop();
        assert!(
            handshakes
                .try_acquire("203.0.113.9".parse().unwrap())
                .is_some()
        );
    }
}
