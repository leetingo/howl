//! The TCP connection to a server, whose host name may give several
//! addresses, some of which never answer.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::net::{TcpStream, lookup_host};
use tokio::task::JoinSet;
use tokio::time::timeout;

/// How long an address has to answer before the next one is tried beside
/// it, as RFC 8305 recommends.
const HEAD_START: Duration = Duration::from_millis(250);

/// Connects to `addr`, a `host:port`, at whichever address of the host
/// answers first. The system waits over a minute for one that never does,
/// such as an IPv6 address whose router drops what comes in, so none may
/// hold up the next. The caller limits the whole.
pub async fn dial(addr: &str) -> io::Result<TcpStream> {
    first(lookup_host(addr).await?, TcpStream::connect).await
}

/// The first success of `connect` over `addrs`, each started `HEAD_START`
/// after the one before it, or at once when one fails; else the last
/// failure.
async fn first<T, F>(
    mut addrs: impl Iterator<Item = SocketAddr>,
    connect: impl Fn(SocketAddr) -> F,
) -> io::Result<T>
where
    T: Send + 'static,
    F: Future<Output = io::Result<T>> + Send + 'static,
{
    let mut tries = JoinSet::new();
    let mut failure = io::Error::new(io::ErrorKind::NotFound, "the host has no address");
    loop {
        let wait = match addrs.next() {
            Some(addr) => {
                tries.spawn(connect(addr));
                HEAD_START
            }
            None => Duration::MAX,
        };
        match timeout(wait, tries.join_next()).await {
            Err(_) => {}
            Ok(None) => return Err(failure),
            Ok(Some(tried)) => match tried.unwrap_or_else(|e| Err(e.into())) {
                Ok(connected) => return Ok(connected),
                Err(e) => failure = e,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::{Instant, sleep};

    use super::*;

    /// How an address of a test's host answers a connect.
    #[derive(Clone, Copy)]
    enum Answer {
        Never,
        Refuses,
        After(u64),
    }
    use Answer::*;

    /// Which of `answers`, one for each address of the host, `first`
    /// connects to, and after how many milliseconds.
    async fn connected(answers: &'static [Answer]) -> (Result<usize, io::ErrorKind>, u128) {
        let start = Instant::now();
        let addrs = (0..answers.len()).map(|n| SocketAddr::from(([192, 0, 2, 1], n as u16)));
        let connect = |addr: SocketAddr| async move {
            let n = usize::from(addr.port());
            match answers[n] {
                Never => std::future::pending().await,
                Refuses => Err(io::ErrorKind::ConnectionRefused.into()),
                After(ms) => {
                    sleep(Duration::from_millis(ms)).await;
                    Ok(n)
                }
            }
        };
        let whole = timeout(Duration::from_secs(10), first(addrs, connect)).await;
        let got = whole.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()));
        (got.map_err(|e| e.kind()), start.elapsed().as_millis())
    }

    /// An address that never answers holds up the next one for 250 ms, one
    /// that refuses not at all, and a slow one that answers first still
    /// serves.
    #[tokio::test(start_paused = true)]
    async fn a_dead_address_holds_up_no_other() {
        assert_eq!(connected(&[Never, After(20)]).await, (Ok(1), 270));
        assert_eq!(connected(&[Refuses, After(20)]).await, (Ok(1), 20));
        let mixed = &[Never, Refuses, Never, After(20)];
        assert_eq!(connected(mixed).await, (Ok(3), 520));
        assert_eq!(connected(&[After(300), Never]).await, (Ok(0), 300));
        assert_eq!(connected(&[After(300), After(20)]).await, (Ok(1), 270));
    }

    /// With no address left, the last failure is the answer.
    #[tokio::test(start_paused = true)]
    async fn a_host_no_address_of_which_answers_fails() {
        let refused = Err(io::ErrorKind::ConnectionRefused);
        assert_eq!(connected(&[Refuses, Refuses]).await, (refused, 0));
        assert_eq!(connected(&[]).await, (Err(io::ErrorKind::NotFound), 0));
    }
}
