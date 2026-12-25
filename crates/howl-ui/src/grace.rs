//! A drop the core repairs at once never shows. A server whose link drops
//! after it was online, other than by a protocol break, is held for up to
//! `GRACE`: the apps show it online, so a link back within it shows no
//! 正在重连, no dimming and no reconnecting bars. The hold is applied here,
//! once, to the lists on their way to the app: every `Server` the app has
//! is the one it shows, so a drop closes no window and keeps what the user
//! typed. What needs the link itself, as a join or a message, takes a
//! `Linked`, which only a link that is up now gives.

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
    /// The held ones of `servers` show online.
    fn show(&self, servers: &mut [Server]) {
        for s in servers.iter_mut().filter(|s| self.0.contains(&s.key)) {
            s.status = Status::Online;
        }
    }

    /// `server`, as the app shows it, if its link is up now.
    pub(crate) fn linked(&self, server: Server) -> Option<Linked> {
        let up = server.status == Status::Online && !self.0.contains(&server.key);
        up.then_some(Linked(server))
    }
}

/// A server whose link was up when `Live::linked` was asked: what goes out
/// to it now takes one of these.
#[derive(Clone, Debug, PartialEq)]
pub struct Linked(Server);

impl std::ops::Deref for Linked {
    type Target = Server;
    fn deref(&self) -> &Server {
        &self.0
    }
}

/// Which servers the core last listed online, and since when each
/// dropped link has been down. Only the core's lists change it, and time.
#[derive(Default)]
pub struct Grace {
    online: HashSet<ServerKey>,
    dropped: HashMap<ServerKey, Instant>,
    /// The core's last list while a link is held: what shows as the hold
    /// ends.
    last: Vec<Server>,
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
        self.last.clear();
        if !self.dropped.is_empty() {
            self.last.extend_from_slice(servers);
        }
    }
}

/// Passes the core's blocks from `from` to `to` in order, the held servers
/// in them online, each with the servers held when that set changed. As a
/// hold ends, the list goes again as the core sent it.
/// It ends once the core's side closes, or at its next send once the
/// app's side has.
pub fn run(from: &Receiver<Vec<Update>>, to: &UnboundedSender<(Vec<Update>, Option<Held>)>) {
    let mut grace = Grace::default();
    let mut sent = Held::default();
    loop {
        let mut blocks = match grace.deadline() {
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
        if changed.is_some() && !blocks.iter().any(|b| matches!(b, Update::Servers(_))) {
            blocks.push(Update::Servers(grace.last.clone()));
        }
        for block in &mut blocks {
            if let Update::Servers(servers) = block {
                held.show(servers);
            }
        }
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
        let shown = |s: Server| {
            let mut all = [s];
            h.show(&mut all);
            all[0].status.clone()
        };
        assert_eq!(shown(server(A, retrying())), Status::Online);
        assert_eq!(shown(server(B, retrying())), retrying());
        let connecting = Status::Connecting { attempt: 0 };
        assert_eq!(shown(server(B, connecting.clone())), connecting);
        assert_eq!(h.linked(server(A, Status::Online)), None, "down in truth");
        assert!(h.linked(server(B, Status::Online)).is_some());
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
        // Each list as the apps show it, in order, each with who is held;
        // then the list again as A's hold ends and as B's does.
        let up = |a: Status, b: Status| list(&[(A, a), (B, b)]);
        let [
            _,
            _,
            (_, both, held_both),
            (_, after_a, held_b),
            (b_ends, after_b, none),
        ] = &passed[..]
        else {
            panic!("three lists, then two holds end one at a time: {passed:?}");
        };
        assert_eq!(*both, up(Status::Online, Status::Online));
        assert_eq!(*held_both, Some(held(&[A, B])), "held with the list");
        assert_eq!(
            *after_a,
            up(retrying(), Status::Online),
            "A's end keeps B held"
        );
        assert_eq!(*held_b, Some(held(&[B])));
        assert_eq!(*after_b, up(retrying(), retrying()));
        assert_eq!(*none, Some(held(&[])));
        assert!(
            *b_ends >= GRACE,
            "B's hold ended {b_ends:?} after it dropped"
        );
    }
}
