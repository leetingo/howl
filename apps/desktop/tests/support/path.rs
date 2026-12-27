//! A path between the app and a server that the test bends: it holds
//! each of the server's answers for a delay, so the round trip grows,
//! loses a share of the voice it passes, can take no datagram, as a
//! network that blocks UDP, and can cut the link and refuse new ones until
//! it is mended.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::task::AbortHandle;
use tokio::time::Instant;

#[derive(Default)]
struct Bends {
    delay_ms: AtomicU64,
    /// One in this many datagrams to the app is lost, not counting probe
    /// answers; none at 0.
    lose_one_in: AtomicU64,
    /// The server's voice datagrams to the app so far, and of them the
    /// lost, the cut ones included. Probe answers pass uncounted: the
    /// client counts only voice.
    passed: AtomicU64,
    lost: AtomicU64,
    block_udp: AtomicBool,
    cut: AtomicBool,
    links: Mutex<Vec<AbortHandle>>,
}

pub struct Path {
    pub addr: SocketAddr,
    bends: Arc<Bends>,
}

impl Path {
    /// A path to `server`, TCP and UDP on one port, as the server listens.
    pub fn to(server: SocketAddr) -> Path {
        let bends = Arc::new(Bends::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let shared = bends.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async move {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                let udp = UdpSocket::bind(addr).await.unwrap();
                tx.send(addr).unwrap();
                tokio::spawn(datagrams(udp, server, shared.clone()));
                loop {
                    let Ok((app, _)) = listener.accept().await else {
                        continue;
                    };
                    if shared.cut.load(Ordering::SeqCst) {
                        continue;
                    }
                    let Ok(up) = TcpStream::connect(server).await else {
                        continue;
                    };
                    let _ = app.set_nodelay(true);
                    let _ = up.set_nodelay(true);
                    let (app_read, app_write) = app.into_split();
                    let (up_read, mut up_write) = up.into_split();
                    let there = tokio::spawn(async move {
                        let mut app_read = app_read;
                        let _ = tokio::io::copy(&mut app_read, &mut up_write).await;
                    });
                    let back = tokio::spawn(held(up_read, app_write, shared.clone()));
                    let mut links = shared.links.lock().unwrap();
                    links.extend([there.abort_handle(), back.abort_handle()]);
                }
            });
        });
        Path {
            addr: rx.recv().unwrap(),
            bends,
        }
    }

    /// Each answer from now on comes `delay` late.
    pub fn delay(&self, delay: Duration) {
        (self.bends.delay_ms).store(delay.as_millis() as u64, Ordering::SeqCst);
    }

    /// One in `n` datagrams to the app is lost from now on, not counting
    /// probe answers; none at 0.
    pub fn lose_one_in(&self, n: u64) {
        self.bends.lose_one_in.store(n, Ordering::SeqCst);
    }

    /// Whether every datagram to the server is lost from now on.
    pub fn block_udp(&self, block: bool) {
        self.bends.block_udp.store(block, Ordering::SeqCst);
    }

    /// Drops every link and refuses new ones.
    pub fn cut(&self) {
        self.bends.cut.store(true, Ordering::SeqCst);
        for link in self.bends.links.lock().unwrap().drain(..) {
            link.abort();
        }
    }

    pub fn mend(&self) {
        self.bends.cut.store(false, Ordering::SeqCst);
    }

    /// The server's voice datagrams to the app so far, and of them the
    /// lost.
    pub fn counts(&self) -> (u64, u64) {
        let b = &self.bends;
        (
            b.passed.load(Ordering::SeqCst),
            b.lost.load(Ordering::SeqCst),
        )
    }
}

/// The server's bytes to the app, each read sent once its delay passed.
async fn held(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    bends: Arc<Bends>,
) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    let writer = tokio::spawn(async move {
        while let Some((due, bytes)) = rx.recv().await {
            tokio::time::sleep_until(due).await;
            if to.write_all(&bytes).await.is_err() {
                return;
            }
        }
    });
    let mut buf = vec![0; 64 * 1024];
    while let Ok(n) = from.read(&mut buf).await {
        if n == 0 {
            break;
        }
        let delay = Duration::from_millis(bends.delay_ms.load(Ordering::SeqCst));
        if tx
            .send((Instant::now() + delay, buf[..n].to_vec()))
            .is_err()
        {
            break;
        }
    }
    drop(tx);
    let _ = writer.await;
}

/// Datagrams both ways, as they come, while nothing stops them. Each
/// of the app's sockets gets its own socket to the server, as a NAT keeps
/// a mapping per source: the server's answers to one socket never reach
/// another, as when the share plane's probe would take the voice.
async fn datagrams(app_side: UdpSocket, server: SocketAddr, bends: Arc<Bends>) {
    let app_side = Arc::new(app_side);
    let mut ups: HashMap<SocketAddr, Arc<UdpSocket>> = HashMap::new();
    let mut buf = vec![0; 2048];
    loop {
        let Ok((n, from)) = app_side.recv_from(&mut buf).await else {
            continue;
        };
        let up = match ups.get(&from) {
            Some(up) => up.clone(),
            None => {
                let up = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
                tokio::spawn(back(up.clone(), app_side.clone(), from, bends.clone()));
                ups.insert(from, up.clone());
                up
            }
        };
        if !bends.cut.load(Ordering::SeqCst) && !bends.block_udp.load(Ordering::SeqCst) {
            let _ = up.send_to(&buf[..n], server).await;
        }
    }
}

/// The server's datagrams to the app's socket `to`, less the voice lost
/// and all while cut.
async fn back(up: Arc<UdpSocket>, app_side: Arc<UdpSocket>, to: SocketAddr, bends: Arc<Bends>) {
    let mut buf = vec![0; 2048];
    loop {
        let Ok(n) = up.recv(&mut buf).await else {
            continue;
        };
        if howl_server::testing::is_probe_answer(&buf[..n]) {
            if !bends.cut.load(Ordering::SeqCst) {
                let _ = app_side.send_to(&buf[..n], to).await;
            }
            continue;
        }
        let passed = bends.passed.fetch_add(1, Ordering::SeqCst) + 1;
        let one_in = bends.lose_one_in.load(Ordering::SeqCst);
        if (one_in > 0 && passed.is_multiple_of(one_in)) || bends.cut.load(Ordering::SeqCst) {
            bends.lost.fetch_add(1, Ordering::SeqCst);
            continue;
        }
        let _ = app_side.send_to(&buf[..n], to).await;
    }
}
