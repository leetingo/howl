//! Where the other end of a lane may reach this link's media sockets: the
//! sockets' own addresses, found again each round so that a new network
//! or IPv6 prefix reaches the lanes, and the address the server's UDP port
//! saw a probe come from, which is the NAT's mapping behind a NAT. It owns
//! no socket: the link finds the addresses, sends the probes it asks for
//! and hands it the answers.

use std::net::SocketAddr;
use std::time::Duration;

use howl_proto::probe;
use tokio::time::Instant;

/// How often it probes at first, while an answer is missing.
pub const QUICK: Duration = Duration::from_millis(250);
/// How long it probes that often.
pub const QUICK_FOR: Duration = Duration::from_secs(2);
/// How often it probes and finds its addresses after that. Many NATs drop
/// a UDP mapping after 30 s, so a probe this often keeps the address the
/// server saw.
const REPROBE: Duration = Duration::from_secs(25);

pub struct Gather {
    /// The server's UDP port, which answers probes.
    server: SocketAddr,
    /// The media sockets' own addresses, as last found.
    own: Vec<SocketAddr>,
    /// The server's latest answer.
    seen: Option<SocketAddr>,
    /// The addresses the server last heard.
    sent: Option<Vec<SocketAddr>>,
    /// Until when it probes often; `None` once the server answered.
    quick_until: Option<Instant>,
    next: Instant,
}

impl Gather {
    /// Probes `server` at once, and states the media sockets' `own`
    /// addresses.
    pub fn new(server: SocketAddr, own: Vec<SocketAddr>, now: Instant) -> Self {
        Self {
            server,
            own,
            seen: None,
            sent: None,
            quick_until: Some(now + QUICK_FOR),
            next: now,
        }
    }

    /// The network changed: the server may see another address from now on.
    pub fn afresh(&mut self, now: Instant) {
        self.quick_until = Some(now + QUICK_FOR);
        self.next = now;
    }

    pub fn deadline(&self) -> Instant {
        self.next
    }

    /// Takes the media sockets' `own` addresses as found now, and the
    /// server to probe, if it is time.
    pub fn due(&mut self, now: Instant, own: Vec<SocketAddr>) -> Option<SocketAddr> {
        self.own = own;
        if now < self.next {
            return None;
        }
        let quick = self.quick_until.is_some_and(|until| now < until);
        self.next = now + if quick { QUICK } else { REPROBE };
        Some(self.server)
    }

    /// Takes `datagram` if it is the server's answer to a probe.
    pub fn answer(&mut self, from: SocketAddr, datagram: &[u8]) -> bool {
        if from != self.server {
            return false;
        }
        let Some(seen) = probe::parse_answer(datagram) else {
            return false;
        };
        self.seen = Some(seen);
        self.quick_until = None;
        true
    }

    /// What the server should hear, when it changed since it last did.
    pub fn claims(&mut self) -> Option<Vec<SocketAddr>> {
        let mut claims = self.own.clone();
        claims.extend(self.seen.filter(|at| !self.own.contains(at)));
        if self.sent.as_ref() == Some(&claims) {
            return None;
        }
        self.sent = Some(claims.clone());
        Some(claims)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn addr(a: &str) -> SocketAddr {
        a.parse().unwrap()
    }

    /// The server's answer to a probe from `at`.
    fn answer(at: &str) -> Vec<u8> {
        probe::answer(&probe::probe(), addr(at)).unwrap()
    }

    /// It probes at once, every 250 ms while the answer is missing for
    /// 2 s, and every 25 s after that or once the server answered.
    #[test]
    fn it_probes_often_until_answered_or_2_s_then_every_25_s() {
        let t = Instant::now();
        let server = addr("192.0.2.1:7878");
        let mut g = Gather::new(server, Vec::new(), t);
        assert_eq!(g.due(t, Vec::new()), Some(server));
        assert_eq!(g.due(t + 249 * MS, Vec::new()), None, "not yet");
        assert_eq!(g.deadline(), t + QUICK);
        assert_eq!(g.due(t + QUICK, Vec::new()), Some(server));
        assert!(g.answer(server, &answer("203.0.113.7:40000")));
        let at = g.deadline();
        g.due(at, Vec::new());
        assert_eq!(g.deadline(), at + REPROBE, "answered");

        let mut lone = Gather::new(server, Vec::new(), t);
        let mut at = t;
        while at < t + QUICK_FOR {
            lone.due(at, Vec::new());
            at = lone.deadline();
        }
        assert_eq!(at, t + QUICK_FOR, "eight probes at first");
        lone.due(at, Vec::new());
        assert_eq!(lone.deadline(), at + REPROBE, "no answer in 2 s");
    }

    /// After a network change it probes as at first. The address seen before
    /// stands until an answer names another.
    #[test]
    fn a_network_change_probes_afresh() {
        let t = Instant::now();
        let server = addr("192.0.2.1:7878");
        let mut g = Gather::new(server, Vec::new(), t);
        g.due(t, Vec::new());
        g.answer(server, &answer("203.0.113.7:40000"));
        g.claims();
        let t = t + QUICK;
        g.due(t, Vec::new());
        assert_eq!(g.deadline(), t + REPROBE);
        g.afresh(t);
        assert_eq!(g.due(t, Vec::new()), Some(server));
        assert_eq!(g.deadline(), t + QUICK, "until an answer");
        assert_eq!(g.claims(), None);
        g.answer(server, &answer("203.0.113.7:40001"));
        assert_eq!(g.claims(), Some(vec![addr("203.0.113.7:40001")]));
    }

    /// The server hears the own addresses at once, and all of them again
    /// only when one changes: a new IPv6 address, or a new NAT port.
    #[test]
    fn the_server_hears_the_addresses_only_when_they_change() {
        let t = Instant::now();
        let server = addr("192.0.2.1:7878");
        let (lan, v6) = (addr("192.168.1.2:5000"), addr("[2001:db8::2]:5001"));
        let mut g = Gather::new(server, vec![lan, v6], t);
        assert_eq!(g.claims(), Some(vec![lan, v6]));
        assert_eq!(g.claims(), None);
        g.answer(server, &answer("203.0.113.7:40000"));
        let seen = addr("203.0.113.7:40000");
        assert_eq!(g.claims(), Some(vec![lan, v6, seen]));
        g.answer(server, &answer("203.0.113.7:40000"));
        g.due(g.deadline(), vec![lan, v6]);
        assert_eq!(g.claims(), None, "the same addresses");
        let moved = addr("[2001:db8::3]:5001");
        g.due(g.deadline(), vec![lan, moved]);
        assert_eq!(g.claims(), Some(vec![lan, moved, seen]), "a new prefix");
        g.answer(server, &answer("203.0.113.7:40001"));
        assert!(g.claims().is_some(), "the NAT moved the port");
    }

    /// With no NAT, the address the server saw is an own one: it goes once.
    #[test]
    fn an_address_seen_that_is_an_own_one_goes_once() {
        let t = Instant::now();
        let server = addr("192.0.2.1:7878");
        let own = addr("198.51.100.7:5000");
        let mut g = Gather::new(server, vec![own], t);
        g.answer(server, &answer("198.51.100.7:5000"));
        assert_eq!(g.claims(), Some(vec![own]));
    }

    /// Only the server's answer counts; anything else from anywhere is the
    /// lanes'.
    #[test]
    fn only_the_servers_answer_counts() {
        let t = Instant::now();
        let server = addr("192.0.2.1:7878");
        let mut g = Gather::new(server, Vec::new(), t);
        g.claims();
        assert!(!g.answer(addr("192.0.2.2:7878"), &answer("203.0.113.7:4")));
        assert!(!g.answer(server, &[0, 0, 0, 1, 9, 9]), "a lane's datagram");
        assert_eq!(g.claims(), None);
    }
}
