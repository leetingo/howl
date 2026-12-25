//! What tests of crates that need a real server use to run one; never for
//! a product build.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::thread;

use howl_proto::log;
use tokio::sync::oneshot;

use crate::{Keypair, PublicKey, Server};

/// Runs `server` until `stop` and ends the process when the server fails:
/// a failure on a task or thread of its own fails no test, and a test may
/// pass on what a server that ended never sent. The test harness keeps
/// `eprintln!` output until a test fails, which an exit skips, but not
/// `log`'s; 101 is the code of a failed test run.
pub async fn run_or_exit(server: Server, stop: impl Future<Output = ()>) {
    if let Err(e) = server.run(stop).await {
        log(format_args!("the test server failed: {e}"));
        std::process::exit(101);
    }
}

/// Whether a datagram from the server answers an address probe, and so
/// is no voice: what a test path between an app and a server tells apart.
pub fn is_probe_answer(datagram: &[u8]) -> bool {
    howl_proto::probe::parse_answer(datagram).is_some()
}

/// A server that `spawn` runs.
pub struct Spawned<T> {
    pub addr: SocketAddr,
    pub key: PublicKey,
    /// What `setup` returned.
    pub setup: T,
    /// Stops the server when sent or dropped.
    pub stop: oneshot::Sender<()>,
    /// Ends once the server has stopped and let go of its database.
    pub thread: thread::JoinHandle<()>,
}

impl<T> Spawned<T> {
    /// Lets the server run until the process ends.
    pub fn forever(self) -> (SocketAddr, PublicKey, T) {
        std::mem::forget(self.stop);
        (self.addr, self.key, self.setup)
    }
}

/// Binds a server as `Server::bind` does, lets `setup` prepare it, and runs
/// it with `run_or_exit` on a thread and runtime of its own, so the caller
/// needs no runtime. Panics when the bind or `setup` fails.
pub fn spawn<T: Send + 'static>(
    addr: SocketAddr,
    key: Keypair,
    channels: &[&str],
    db: &Path,
    setup: impl FnOnce(&mut Server) -> io::Result<T> + Send + 'static,
) -> Spawned<T> {
    let channels = channels.iter().map(|c| c.to_string()).collect();
    let db = db.to_path_buf();
    let (stop, stopped) = oneshot::channel();
    let (started, start) = std::sync::mpsc::channel();
    let thread = thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let bound = async {
                let mut server = Server::bind(addr, key, channels, &db).await?;
                let made = setup(&mut server)?;
                let at = (server.local_addr()?, server.public_key(), made);
                Ok::<_, io::Error>((server, at))
            };
            match bound.await {
                Ok((server, at)) => {
                    let _ = started.send(Ok(at));
                    run_or_exit(server, async {
                        let _ = stopped.await;
                    })
                    .await;
                }
                Err(e) => {
                    let _ = started.send(Err(e));
                }
            }
        });
    });
    let started = start.recv().expect("the test server's thread panicked");
    let (addr, key, setup) = started.unwrap_or_else(|e| panic!("the test server failed: {e}"));
    Spawned {
        addr,
        key,
        setup,
        stop,
        thread,
    }
}

/// The relay of lanes, as the server's UDP port runs it, for tests that
/// carry lanes on a network of their own.
#[derive(Default)]
pub struct LaneRelay(crate::relay::Lanes);

impl LaneRelay {
    /// Relays `setup`'s lane between a sharer whose link comes from
    /// `ips[0]` and a watcher at `ips[1]`.
    pub fn open(&mut self, setup: &howl_proto::LaneSetup, ips: [std::net::IpAddr; 2]) {
        self.0.open(setup, ips);
    }

    /// Relays the lane no more.
    pub fn close(&mut self, id: howl_proto::LaneId) {
        self.0.close(id);
    }

    /// Each lane's bound, as an admin sets it.
    pub fn set_bitrate(&mut self, bitrate: u32) {
        self.0.bitrate = bitrate;
    }

    /// Passes `datagram`, which came from `from` at `now`, on to the
    /// lane's other end through `send`; false if it names no lane.
    pub fn receive(
        &mut self,
        now: tokio::time::Instant,
        from: SocketAddr,
        datagram: &[u8],
        send: impl FnMut(SocketAddr, &[u8]),
    ) -> bool {
        self.0.receive(now, from, datagram, send)
    }
}
