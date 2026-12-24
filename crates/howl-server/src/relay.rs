//! The relay of the lanes whose straight path never opened or is too slow.
//! It passes each datagram on as it came: it opens one only to learn where
//! an end is.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use howl_proto::{
    Codecs, DEFAULT_RELAY_BITRATE, LaneId, LaneSetup, Opener, RELAY_BURST, Role, lane_id,
};
use tokio::time::Instant;

use crate::pace::Bucket;

/// How long a lane's datagrams go to an end's address after the last one
/// from it. Each end sends along its path every 2 s; past this its NAT
/// may have given the port to another host.
const ADDRESS_LIFE: Duration = Duration::from_secs(10);

struct End {
    /// The IP of the end's link. Only an end's own datagrams may move its
    /// address: else anyone could make the server send a share to a third
    /// party, or cut it off.
    ip: IpAddr,
    /// Opens what this end seals.
    open: Opener,
    /// Where its newest datagram that opened came from, and until when the
    /// other end's datagrams go there.
    addr: Option<(SocketAddr, Instant)>,
}

struct Lane {
    /// The sharer, then the watcher.
    ends: [End; 2],
    budget: Bucket,
}

pub struct Lanes {
    lanes: HashMap<LaneId, Lane>,
    /// Each lane's bound, in bits per second, as an admin set it.
    pub bitrate: u32,
    /// Where a datagram is opened, as the original goes on unchanged.
    scratch: Vec<u8>,
}

impl Default for Lanes {
    fn default() -> Self {
        Self {
            lanes: HashMap::new(),
            bitrate: DEFAULT_RELAY_BITRATE,
            scratch: Vec::new(),
        }
    }
}

/// What a datagram of `bytes` costs of a lane's `bitrate`.
fn cost(bytes: usize, bitrate: u32) -> Duration {
    Duration::from_nanos(bytes as u64 * 8 * 1_000_000_000 / u64::from(bitrate))
}

impl Lanes {
    /// Relays the lane of `setup` between its sharer, whose link comes
    /// from `ips[0]`, and its watcher at `ips[1]`.
    pub fn open(&mut self, setup: &LaneSetup, ips: [IpAddr; 2]) {
        // Each end opens what the other seals.
        let sharer = Role::Sharer {
            decodes: Codecs::default(),
        };
        let (_, from_watcher) = setup.ends(&sharer);
        let (_, from_sharer) = setup.ends(&Role::Watcher);
        let end = |ip: IpAddr, open| End {
            ip: ip.to_canonical(),
            open,
            addr: None,
        };
        let lane = Lane {
            ends: [end(ips[0], from_sharer), end(ips[1], from_watcher)],
            budget: Bucket::new(RELAY_BURST),
        };
        self.lanes.insert(setup.id, lane);
    }

    pub fn close(&mut self, id: LaneId) {
        self.lanes.remove(&id);
    }

    /// Passes `datagram`, which came at `now`, to the lane's other end
    /// through `send`. False when it names no relayed lane, so it may be
    /// voice.
    pub fn receive(
        &mut self,
        now: Instant,
        from: SocketAddr,
        datagram: &[u8],
        mut send: impl FnMut(SocketAddr, &[u8]),
    ) -> bool {
        let Some(lane) = lane_id(datagram).and_then(|id| self.lanes.get_mut(&id)) else {
            return false;
        };
        let live = |e: &End| e.addr.is_some_and(|(at, until)| at == from && now < until);
        let end = match lane.ends.iter().position(live) {
            Some(end) => end,
            None => {
                let ip = from.ip().to_canonical();
                let scratch = &mut self.scratch;
                let opens = |e: &mut End| {
                    scratch.clear();
                    scratch.extend_from_slice(datagram);
                    // Only the newest moves it: an old one may come late
                    // from a port the end has left.
                    e.ip == ip && matches!(e.open.open_in_place(scratch), Some((_, true)))
                };
                let Some(end) = lane.ends.iter_mut().position(opens) else {
                    return true;
                };
                end
            }
        };
        lane.ends[end].addr = Some((from, now + ADDRESS_LIFE));
        // After the address, so a forger spends no one's budget.
        if !lane
            .budget
            .try_take(cost(datagram.len(), self.bitrate), now)
        {
            return true;
        }
        if let Some((to, until)) = lane.ends[1 - end].addr
            && now < until
        {
            send(to, datagram);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use howl_proto::{MAX_DATAGRAM, Sealer};

    use super::*;

    const LANE: LaneId = LaneId(7);

    struct Ends {
        lanes: Lanes,
        now: Instant,
        /// The sharer's, then the watcher's.
        seals: [Sealer; 2],
        addrs: [SocketAddr; 2],
    }

    impl Ends {
        fn new() -> Self {
            let setup = LaneSetup::generate(LANE, howl_proto::WIRE_REV);
            let addrs: [SocketAddr; 2] =
                ["10.0.0.1:5000", "10.0.0.2:6000"].map(|a| a.parse().unwrap());
            let mut lanes = Lanes::default();
            lanes.open(&setup, addrs.map(|a| a.ip()));
            let sharer = Role::Sharer {
                decodes: Codecs::default(),
            };
            let seals = [setup.ends(&sharer).0, setup.ends(&Role::Watcher).0];
            Self {
                lanes,
                now: Instant::now(),
                seals,
                addrs,
            }
        }

        /// What the relay sends for a datagram `end` seals, from `from`.
        fn send_from(&mut self, end: usize, from: SocketAddr, len: usize) -> Vec<SocketAddr> {
            let datagram = self.seals[end].seal(&vec![1; len]);
            self.route(from, &datagram)
        }

        fn send(&mut self, end: usize) -> Vec<SocketAddr> {
            self.send_from(end, self.addrs[end], 1)
        }

        fn route(&mut self, from: SocketAddr, datagram: &[u8]) -> Vec<SocketAddr> {
            let mut out = Vec::new();
            let handled = (self.lanes).receive(self.now, from, datagram, |to, d| {
                assert_eq!(d, datagram, "passed on as it came");
                out.push(to);
            });
            assert!(handled);
            out
        }
    }

    #[test]
    fn a_datagram_goes_to_the_other_end_once_both_are_known() {
        let mut e = Ends::new();
        assert_eq!(e.send(0), [], "the watcher is not known yet");
        assert_eq!(e.send(1), [e.addrs[0]]);
        assert_eq!(e.send(0), [e.addrs[1]]);
        let mut voice = Vec::from(99u32.to_be_bytes());
        voice.extend([0; 30]);
        let ignored = e.lanes.receive(e.now, e.addrs[0], &voice, |_, _| {});
        assert!(!ignored, "no lane: maybe voice");
        e.lanes.close(LANE);
        let closed = e.seals[0].seal(b"x");
        assert!(!e.lanes.receive(e.now, e.addrs[0], &closed, |_, _| {}));
    }

    /// Mutation proof of the source check: each condition below lets a
    /// datagram through if it is removed.
    #[test]
    fn only_an_ends_own_datagram_from_its_links_ip_moves_its_address() {
        let mut e = Ends::new();
        e.send(0);
        e.send(1);
        let elsewhere: SocketAddr = "10.6.6.6:5000".parse().unwrap();
        assert_eq!(e.send_from(0, elsewhere, 1), [], "another IP");
        assert_eq!(e.send(1), [e.addrs[0]], "and it moved nothing");

        let same_ip: SocketAddr = "10.0.0.1:7000".parse().unwrap();
        let mut forged = e.seals[0].seal(b"x");
        *forged.last_mut().unwrap() ^= 1;
        assert_eq!(e.route(same_ip, &forged), [], "a forgery");
        let watchers = e.seals[1].seal(b"x");
        assert_eq!(e.route(same_ip, &watchers), [], "the other end's key");
        assert_eq!(e.send(1), [e.addrs[0]], "neither moved it");

        let late = e.seals[0].seal(b"x");
        e.addrs[0] = same_ip;
        assert_eq!(e.send(0), [e.addrs[1]], "a new port of the sharer");
        assert_eq!(e.route("10.0.0.1:5000".parse().unwrap(), &late), []);
        assert_eq!(e.send(1), [same_ip], "a late datagram moves nothing");
    }

    /// A lapsed address passes nothing on until a new datagram from the
    /// end proves it again, as a NAT may have given the port to another.
    #[test]
    fn an_address_lapses_10_s_after_its_last_datagram() {
        let mut e = Ends::new();
        let old = e.seals[0].seal(b"old");
        e.route(e.addrs[0], &old);
        e.now += Duration::from_secs(9);
        assert_eq!(e.send(1), [e.addrs[0]]);
        e.now += Duration::from_secs(1);
        assert_eq!(e.send(1), [], "lapsed");
        assert_eq!(e.route(e.addrs[0], &old), [], "a replay proves nothing");
        assert_eq!(e.send(0), [e.addrs[1]], "found again");
    }

    /// Mutation proof of the lane's budget: past its burst, a lane passes
    /// on the bitrate an admin set and no more, at the default and at the
    /// bounds.
    #[test]
    fn a_lane_passes_on_at_most_its_bitrate() {
        let bounds = howl_proto::RELAY_BITRATES;
        for bitrate in [DEFAULT_RELAY_BITRATE, *bounds.start(), *bounds.end()] {
            let mut e = Ends::new();
            e.lanes.bitrate = bitrate;
            e.send(1);
            let full = MAX_DATAGRAM - 28;
            let mut passed = 0;
            // Four datagrams a millisecond for 2 s: 38.4 Mbit/s offered.
            for _ in 0..8000 {
                e.now += Duration::from_micros(250);
                if !e.send_from(0, e.addrs[0], full).is_empty() {
                    passed += MAX_DATAGRAM;
                }
            }
            // Two seconds at the rate, and the burst, to a datagram or two.
            let bits = passed as u64 * 8;
            let most = u64::from(bitrate) * 5 / 2;
            let datagram = MAX_DATAGRAM as u64 * 8;
            let fits = (most - 2 * datagram..=most).contains(&bits);
            assert!(fits, "{bitrate}: {bits} bits");
        }
    }
}
