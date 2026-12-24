//! Whether voice can reach the server, judged on the voice socket itself:
//! the media sockets may take another route. It owns no socket: the link
//! sends the probes it asks for and tells it when the server was heard.

use std::time::Duration;

use howl_proto::KEEPALIVE_INTERVAL;
use tokio::time::Instant;

use super::gather::QUICK;

/// The probes in a row, each `QUICK` after the last, that must all stay
/// unanswered before voice counts as blocked.
const QUICK_PROBES: u32 = 8;
/// How often it probes while blocked, so a repaired network shows soon.
const BLOCKED_PROBE: Duration = Duration::from_secs(2);

/// It probes `KEEPALIVE_INTERVAL` after it last heard the server, so UDP
/// that dies shows within that and `QUICK * QUICK_PROBES`: 7 s.
pub struct Reach {
    next: Instant,
    /// The quick probes sent since the server was last heard.
    unanswered: u32,
    blocked: bool,
}

impl Reach {
    /// Probes at once.
    pub fn new(now: Instant) -> Self {
        Self {
            next: now,
            unanswered: 0,
            blocked: false,
        }
    }

    pub fn deadline(&self) -> Instant {
        self.next
    }

    /// The network changed, so what was heard before proves nothing.
    pub fn afresh(&mut self, now: Instant) {
        self.next = now;
        self.unanswered = 0;
    }

    /// The deadline came and a probe goes. Whether voice is blocked from
    /// now on: the quick probes ended with no answer.
    pub fn probed(&mut self, now: Instant) -> bool {
        if self.unanswered < QUICK_PROBES {
            self.unanswered += 1;
            self.next = now + QUICK;
            return false;
        }
        self.next = now + BLOCKED_PROBE;
        !std::mem::replace(&mut self.blocked, true)
    }

    /// The server's answer or voice came. Whether that ends a block.
    pub fn heard(&mut self, now: Instant) -> bool {
        self.next = now + KEEPALIVE_INTERVAL;
        self.unanswered = 0;
        std::mem::take(&mut self.blocked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Probes at each deadline from now on, unanswered, and says how long
    /// until voice counts as blocked.
    fn blocked_after(r: &mut Reach, from: Instant) -> Duration {
        loop {
            let at = r.deadline();
            if r.probed(at) {
                return at - from;
            }
            assert!(at < from + Duration::from_secs(60), "never blocked");
        }
    }

    #[test]
    fn it_says_once_that_voice_is_blocked_and_once_that_it_is_not() {
        let t = Instant::now();
        let mut r = Reach::new(t);
        assert_eq!(blocked_after(&mut r, t), Duration::from_secs(2));
        for _ in 0..20 {
            let at = r.deadline();
            assert!(!r.probed(at), "said already");
            assert_eq!(r.deadline(), at + BLOCKED_PROBE);
        }
        let back = r.deadline();
        assert!(r.heard(back));
        assert!(!r.heard(back), "said already");
        assert_eq!(blocked_after(&mut r, back), Duration::from_secs(7));
    }

    /// Any one answer among the quick probes keeps voice unblocked.
    #[test]
    fn lost_probes_with_one_answer_among_them_block_nothing() {
        let mut r = Reach::new(Instant::now());
        for _ in 0..5 {
            for _ in 0..QUICK_PROBES {
                let at = r.deadline();
                assert!(!r.probed(at));
            }
            assert!(!r.heard(r.deadline()));
        }
    }

    /// A network change probes at once and often, and says nothing that
    /// was said already.
    #[test]
    fn a_network_change_probes_at_once() {
        let t = Instant::now();
        let mut r = Reach::new(t);
        r.heard(t);
        r.afresh(t);
        assert_eq!(blocked_after(&mut r, t), Duration::from_secs(2));
        let later = r.deadline();
        r.afresh(later);
        for i in 1..=QUICK_PROBES {
            assert!(!r.probed(r.deadline()));
            assert_eq!(r.deadline(), later + QUICK * i);
        }
        assert!(!r.probed(r.deadline()), "blocked before the change too");
        assert!(r.heard(r.deadline()));
    }
}
