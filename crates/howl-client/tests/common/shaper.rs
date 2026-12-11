//! A slow uplink between clients and a server: what the clients send
//! shares one rate, waits in a bottleneck buffer of its own connection,
//! and the buffers take turns, as under fair queueing (fq_codel). Each way
//! takes the one-way delay. Nothing is lost.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc};
use tokio::time::{Instant, sleep_until};

/// What a link sends at once, as an Ethernet frame holds.
const MTU: usize = 1460;

/// Bytes, and when they reach the other end.
type Timed = mpsc::UnboundedSender<(Instant, Vec<u8>)>;
type Arriving = mpsc::UnboundedReceiver<(Instant, Vec<u8>)>;

#[derive(Clone, Copy)]
pub struct Shape {
    pub bits_per_sec: u64,
    pub delay: Duration,
    /// The bytes each connection's buffer holds.
    pub buffer: usize,
}

/// Dropping it ends every connection through it.
pub struct Shaper {
    pub addr: SocketAddr,
    _runtime: tokio::runtime::Runtime,
}

#[derive(Default)]
struct Queues {
    flows: Vec<VecDeque<u8>>,
    next: usize,
}

struct Shared {
    queues: Mutex<Queues>,
    work: Notify,
    room: Notify,
    out: Mutex<Vec<Timed>>,
}

impl Shaper {
    pub fn start(server: SocketAddr, shape: Shape) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let addr = listener.local_addr().unwrap();
        let shared = Arc::new(Shared {
            queues: Mutex::default(),
            work: Notify::new(),
            room: Notify::new(),
            out: Mutex::default(),
        });
        runtime.spawn(send_in_turn(shared.clone(), shape));
        runtime.spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let Ok(server) = TcpStream::connect(server).await else {
                    continue;
                };
                tokio::spawn(join(client, server, shared.clone(), shape));
            }
        });
        Self {
            addr,
            _runtime: runtime,
        }
    }
}

/// Takes a frame from each connection's buffer in turn, at the rate.
async fn send_in_turn(shared: Arc<Shared>, shape: Shape) {
    let mut free = Instant::now();
    loop {
        let next = {
            let mut q = shared.queues.lock().unwrap();
            let n = q.flows.len();
            let flow = (0..n)
                .map(|i| (q.next + i) % n)
                .find(|&f| !q.flows[f].is_empty());
            flow.map(|f| {
                q.next = (f + 1) % n;
                let take = q.flows[f].len().min(MTU);
                (f, q.flows[f].drain(..take).collect::<Vec<u8>>())
            })
        };
        let Some((flow, frame)) = next else {
            shared.work.notified().await;
            free = free.max(Instant::now());
            continue;
        };
        shared.room.notify_waiters();
        // A late wake is paid back by the next frames, so the rate holds
        // with the timer's coarse ticks.
        let bits = frame.len() as u64 * 8;
        free += Duration::from_nanos(bits * 1_000_000_000 / shape.bits_per_sec);
        sleep_until(free).await;
        let out = shared.out.lock().unwrap()[flow].clone();
        let _ = out.send((free + shape.delay, frame));
    }
}

async fn join(client: TcpStream, server: TcpStream, shared: Arc<Shared>, shape: Shape) {
    let _ = (client.set_nodelay(true), server.set_nodelay(true));
    let (mut from_client, to_client) = client.into_split();
    let (from_server, to_server) = server.into_split();
    let (up, ups) = mpsc::unbounded_channel();
    let flow = {
        let mut q = shared.queues.lock().unwrap();
        q.flows.push(VecDeque::new());
        shared.out.lock().unwrap().push(up);
        q.flows.len() - 1
    };
    tokio::spawn(deliver(ups, to_server));
    let (down, downs) = mpsc::unbounded_channel();
    tokio::spawn(deliver(downs, to_client));
    tokio::spawn(delay(from_server, down, shape.delay));
    let mut buf = vec![0; 16 * 1024];
    loop {
        let room = loop {
            let freed = shared.room.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            let held = shared.queues.lock().unwrap().flows[flow].len();
            if held < shape.buffer {
                break (shape.buffer - held).min(buf.len());
            }
            freed.await;
        };
        let n = match from_client.read(&mut buf[..room]).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        let mut q = shared.queues.lock().unwrap();
        q.flows[flow].extend(&buf[..n]);
        shared.work.notify_one();
    }
}

/// The server's bytes, each read late by the delay.
async fn delay(mut from: tokio::net::tcp::OwnedReadHalf, to: Timed, delay: Duration) {
    let mut buf = vec![0; 64 * 1024];
    while let Ok(n @ 1..) = from.read(&mut buf).await {
        if to
            .send((Instant::now() + delay, buf[..n].to_vec()))
            .is_err()
        {
            return;
        }
    }
}

async fn deliver(mut bytes: Arriving, mut to: tokio::net::tcp::OwnedWriteHalf) {
    while let Some((at, b)) = bytes.recv().await {
        sleep_until(at).await;
        if to.write_all(&b).await.is_err() {
            return;
        }
    }
}
