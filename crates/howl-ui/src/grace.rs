//! A drop the core repairs at once never shows. A server whose link drops
//! after it was online, other than by a protocol break, is held for up to
//! `GRACE`: the apps show it online, so a link back within it shows no
//! 正在重连, no dimming and no signal cross. Only what the user sees reads
//! the hold: the status words, the signal, the dimming, and which open
//! windows and sheets stay (`Live::kept_open`), so a drop closes none and
//! keeps what the user typed. Sending, joins, menu entries and every other
//! action read the link as the core sent it, so nothing acts on a link
//! that is down.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use howl_client::{Failure, Server, ServerKey, Status, Update};
use tokio::sync::mpsc::UnboundedSender;

/// About the core's first retry after a drop, and a dial on a good link.
pub const GRACE: Duration = Duration::from_secs(1);

/// The servers held: each link dropped less than `GRACE` ago, after it
/// was online, with a room on screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Held(pub(crate) HashSet<ServerKey>);

impl Held {
    /// `server` as the window shows it: online while it is held.
    pub fn shown(&self, mut server: Server) -> Server {
        if self.0.contains(&server.key) {
            server.status = Status::Online;
        }
        server
    }
}

/// Which servers the core last listed online, and since when each
/// dropped link has been down. Only the core's lists change it, and time.
#[derive(Default)]
pub struct Grace {
    online: HashSet<ServerKey>,
    dropped: HashMap<ServerKey, Instant>,
}

impl Grace {
    pub fn note(&mut self, blocks: &[Update], now: Instant) {
        for block in blocks {
            if let Update::Servers(servers) = block {
                self.servers(servers, now);
            }
        }
    }

    pub fn held(&mut self, now: Instant) -> Held {
        self.dropped.retain(|_, at| now < *at + GRACE);
        Held(self.dropped.keys().copied().collect())
    }

    /// When the next hold ends.
    pub fn deadline(&self) -> Option<Instant> {
        self.dropped.values().min().map(|at| *at + GRACE)
    }

    fn servers(&mut self, servers: &[Server], now: Instant) {
        for s in servers {
            // Only a room seen before can stay on screen through a drop.
            // A protocol break is no blip: the next link breaks the same
            // way, so a hold would hide a link that never stays up.
            let down = matches!(
                s.status,
                Status::Retrying { .. } | Status::Connecting { attempt: 1.. }
            ) && !matches!(
                s.status,
                Status::Retrying {
                    error: Failure::Protocol,
                    ..
                }
            ) && s.room.is_some();
            if !down {
                self.dropped.remove(&s.key);
            } else if self.online.contains(&s.key) {
                self.dropped.entry(s.key).or_insert(now);
            }
        }
        self.dropped
            .retain(|k, _| servers.iter().any(|s| s.key == *k));
        self.online = (servers.iter())
            .filter(|s| s.status == Status::Online)
            .map(|s| s.key)
            .collect();
    }
}

/// Passes the core's blocks from `from` to `to` in order, each with the
/// servers held when that set changed, and the set alone as a hold ends.
/// It ends once the core's side closes, or at its next send once the
/// app's side has.
pub fn run(from: &Receiver<Vec<Update>>, to: &UnboundedSender<(Vec<Update>, Option<Held>)>) {
    let mut grace = Grace::default();
    let mut sent = Held::default();
    loop {
        let blocks = match grace.deadline() {
            Some(at) => match from.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(blocks) => blocks,
                Err(RecvTimeoutError::Timeout) => Vec::new(),
                Err(RecvTimeoutError::Disconnected) => return,
            },
            None => match from.recv() {
                Ok(blocks) => blocks,
                Err(_) => return,
            },
        };
        let now = Instant::now();
        grace.note(&blocks, now);
        let held = grace.held(now);
        let changed = (held != sent).then(|| held.clone());
        if blocks.is_empty() && changed.is_none() {
            continue;
        }
        sent = held;
        if to.send((blocks, changed)).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::fixture;

    const A: ServerKey = ServerKey([1; 32]);
    const B: ServerKey = ServerKey([2; 32]);

    fn server(key: ServerKey, status: Status) -> Server {
        fixture::server(key, status, Some(fixture::room(Vec::new())))
    }

    fn retrying() -> Status {
        Status::Retrying {
            attempt: 1,
            retry_at_ms: 0,
            error: Failure::Dropped,
        }
    }

    fn list(servers: &[(ServerKey, Status)]) -> Vec<Update> {
        let all = servers.iter().map(|(k, s)| server(*k, s.clone()));
        vec![Update::Servers(all.collect())]
    }

    fn held(keys: &[ServerKey]) -> Held {
        Held(keys.iter().copied().collect())
    }

    #[test]
    fn a_link_back_within_the_grace_is_held_until_it_is_back() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut g = Grace::default();
        g.note(&list(&[(A, Status::Online)]), t0);
        assert_eq!(g.held(t0), held(&[]));
        g.note(&list(&[(A, retrying())]), ms(10));
        g.note(&list(&[(A, Status::Connecting { attempt: 1 })]), ms(600));
        assert_eq!(g.held(ms(600)), held(&[A]));
        assert_eq!(g.deadline(), Some(ms(1010)), "the first drop counts");
        assert_eq!(g.held(ms(1009)), held(&[A]));
        g.note(&list(&[(A, Status::Online)]), ms(700));
        assert_eq!(g.held(ms(700)), held(&[]));
        assert_eq!(g.deadline(), None, "nothing left to end later");
    }

    #[test]
    fn a_hold_ends_with_its_grace_and_no_new_one_starts_while_still_down() {
        let t0 = Instant::now();
        let mut g = Grace::default();
        g.note(&list(&[(A, Status::Online)]), t0);
        g.note(&list(&[(A, retrying())]), t0);
        assert_eq!(g.held(t0 + GRACE), held(&[]));
        assert_eq!(g.deadline(), None);
        g.note(
            &list(&[(A, Status::Connecting { attempt: 1 })]),
            t0 + GRACE * 2,
        );
        assert_eq!(g.held(t0 + GRACE * 2), held(&[]));
    }

    #[test]
    fn only_a_drop_from_online_is_held_and_the_user_s_own_moves_show_at_once() {
        let t0 = Instant::now();
        let mut g = Grace::default();
        // The first connection fails: nothing was online to keep.
        g.note(&list(&[(A, Status::Connecting { attempt: 0 })]), t0);
        g.note(&list(&[(A, retrying())]), t0);
        assert_eq!(g.held(t0), held(&[]));
        // 离开 during a drop's grace shows at once.
        g.note(&list(&[(B, Status::Online)]), t0);
        g.note(&list(&[(B, retrying())]), t0);
        assert_eq!(g.held(t0), held(&[B]));
        g.note(&list(&[(B, Status::Off)]), t0);
        assert_eq!(g.held(t0), held(&[]));
        // A drop with no room to keep on screen shows at once.
        g.note(&list(&[(B, Status::Online)]), t0);
        let mut bare = server(B, retrying());
        bare.room = None;
        g.note(&[Update::Servers(vec![bare])], t0);
        assert_eq!(g.held(t0), held(&[]));
    }

    #[test]
    fn a_protocol_break_shows_at_once() {
        let t0 = Instant::now();
        let mut g = Grace::default();
        g.note(&list(&[(A, Status::Online)]), t0);
        let broken = Status::Retrying {
            attempt: 1,
            retry_at_ms: 0,
            error: Failure::Protocol,
        };
        g.note(&list(&[(A, broken)]), t0);
        assert_eq!(g.held(t0), held(&[]));
        assert_eq!(g.deadline(), None);
    }

    #[test]
    fn a_held_server_shows_online_and_the_others_as_the_core_sent_them() {
        let h = held(&[A]);
        assert_eq!(h.shown(server(A, retrying())).status, Status::Online);
        assert_eq!(h.shown(server(B, retrying())).status, retrying());
        let connecting = Status::Connecting { attempt: 0 };
        assert_eq!(h.shown(server(B, connecting.clone())).status, connecting);
    }

    /// Runs `run` on its own thread with the core's lists in `steps`, each
    /// sent after its pause, and gives what it passed on in the 2.5 s after
    /// the last list, with when, counted from that list.
    fn run_through(steps: &[(u64, Vec<Update>)]) -> Vec<(Duration, Vec<Update>, Option<Held>)> {
        let (core, from) = mpsc::channel();
        let (to, mut app) = tokio::sync::mpsc::unbounded_channel();
        let thread = std::thread::spawn(move || run(&from, &to));
        let mut last = Instant::now();
        for (pause, blocks) in steps {
            std::thread::sleep(Duration::from_millis(*pause));
            last = Instant::now();
            core.send(blocks.clone()).unwrap();
        }
        let mut passed = Vec::new();
        while last.elapsed() < Duration::from_millis(2500) {
            while let Ok((blocks, held)) = app.try_recv() {
                passed.push((last.elapsed(), blocks, held));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(core);
        thread.join().unwrap();
        passed
    }

    #[test]
    fn two_links_down_250_ms_apart_each_hold_their_full_grace() {
        let passed = run_through(&[
            (0, list(&[(A, Status::Online), (B, Status::Online)])),
            (0, list(&[(A, retrying()), (B, Status::Online)])),
            (250, list(&[(A, retrying()), (B, retrying())])),
        ]);
        // Each list as the core sent it, in order; then the set alone as
        // A's hold ends and as B's does.
        let lists: Vec<_> = passed.iter().filter(|(_, b, _)| !b.is_empty()).collect();
        assert_eq!(lists.len(), 3, "{passed:?}");
        assert_eq!(lists[2].1, list(&[(A, retrying()), (B, retrying())]));
        assert_eq!(lists[2].2, Some(held(&[A, B])), "held with the list");
        let ends: Vec<_> = (passed.iter())
            .filter(|(_, b, _)| b.is_empty())
            .map(|(at, _, h)| (*at, h.clone()))
            .collect();
        let [(_, after_a), (b_ends, after_b)] = &ends[..] else {
            panic!("two holds end, one at a time: {passed:?}");
        };
        assert_eq!(*after_a, Some(held(&[B])), "A's end keeps B held");
        assert_eq!(*after_b, Some(held(&[])));
        assert!(
            *b_ends >= GRACE,
            "B's hold ended {b_ends:?} after it dropped"
        );
    }
}
