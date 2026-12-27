//! The relay of the lanes whose straight path never opened or is too slow.
//! It passes each datagram on as it came: it opens one only to learn where
//! an end is, and holds only the lane's path keys. From `E2E_REV` on they
//! open an end's path packets, one every 2 s at least, and none of the
//! share.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use howl_proto::{DEFAULT_RELAY_BITRATE, LaneId, LaneSetup, Opener, RELAY_BURST, lane_id};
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
    /// Opens what this end seals with its path key.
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
        let [from_sharer, from_watcher] = setup.path_openers();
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
    use howl_proto::{LaneKeys, MAX_DATAGRAM, Packet, Reach, Sound, Via, sample};

    use super::*;

    const LANE: LaneId = LaneId(7);

    const PUNCH: Packet = Packet::Punch(Via::Direct(Reach::Lan));

    fn written(packet: Packet) -> Vec<u8> {
        let mut plain = Vec::new();
        packet.write(&mut plain);
        plain
    }

    struct Ends {
        lanes: Lanes,
        now: Instant,
        /// The sharer's, then the watcher's.
        keys: [LaneKeys; 2],
        addrs: [SocketAddr; 2],
    }

    impl Ends {
        fn new() -> Self {
            let setup = LaneSetup::generate(LANE, howl_proto::WIRE_REV);
            let addrs: [SocketAddr; 2] =
                ["10.0.0.1:5000", "10.0.0.2:6000"].map(|a| a.parse().unwrap());
            let mut lanes = Lanes::default();
            lanes.open(&setup, addrs.map(|a| a.ip()));
            let mut keys = sample::lane_keys(&setup);
            // The sharer sends content once the watcher did.
            let [sharer, watcher] = &mut keys;
            let mut first = Vec::new();
            assert!(watcher.seal(&written(Packet::Keyframe), &mut first));
            assert!(sharer.open(&mut first).is_some() && sharer.ready());
            Self {
                lanes,
                now: Instant::now(),
                keys,
                addrs,
            }
        }

        fn seal(&mut self, end: usize, packet: Packet) -> Vec<u8> {
            let mut datagram = Vec::new();
            assert!(self.keys[end].seal(&written(packet), &mut datagram));
            datagram
        }

        /// What the relay sends for a `packet` of `end`'s, from `from`.
        fn send_from(&mut self, end: usize, from: SocketAddr, packet: Packet) -> Vec<SocketAddr> {
            let datagram = self.seal(end, packet);
            self.route(from, &datagram)
        }

        /// As `send_from`, for a path packet from where `end` is.
        fn send(&mut self, end: usize) -> Vec<SocketAddr> {
            self.send_from(end, self.addrs[end], PUNCH)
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
        let closed = e.seal(0, PUNCH);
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
        assert_eq!(e.send_from(0, elsewhere, PUNCH), [], "another IP");
        assert_eq!(e.send(1), [e.addrs[0]], "and it moved nothing");

        let same_ip: SocketAddr = "10.0.0.1:7000".parse().unwrap();
        let mut forged = e.seal(0, PUNCH);
        *forged.last_mut().unwrap() ^= 1;
        assert_eq!(e.route(same_ip, &forged), [], "a forgery");
        let watchers = e.seal(1, PUNCH);
        assert_eq!(e.route(same_ip, &watchers), [], "the other end's key");
        assert_eq!(e.send(1), [e.addrs[0]], "neither moved it");

        let late = e.seal(0, PUNCH);
        e.addrs[0] = same_ip;
        assert_eq!(e.send(0), [e.addrs[1]], "a new port of the sharer");
        assert_eq!(e.route("10.0.0.1:5000".parse().unwrap(), &late), []);
        assert_eq!(e.send(1), [same_ip], "a late datagram moves nothing");
    }

    /// The relay cannot open the share, so it passes the share on only
    /// from where a path packet came. An end's port may change while the
    /// share runs, as when its NAT maps it anew: the next packet that keeps
    /// the path, within 2 s, shows the new one.
    #[test]
    fn the_share_passes_from_a_new_port_once_a_path_packet_shows_it() {
        let mut e = Ends::new();
        e.send(0);
        e.send(1);
        let sound = Packet::Sound(Sound {
            frame: 0,
            data: b"opus",
        });
        assert_eq!(e.send_from(0, e.addrs[0], sound), [e.addrs[1]]);
        let new: SocketAddr = "10.0.0.1:7000".parse().unwrap();
        assert_eq!(e.send_from(0, new, sound), [], "not known yet");
        assert_eq!(e.send(1), [e.addrs[0]], "nor did it move the sharer");
        assert_eq!(e.send_from(0, new, PUNCH), [e.addrs[1]]);
        assert_eq!(e.send_from(0, new, sound), [e.addrs[1]]);
        assert_eq!(e.send(1), [new]);
        // The share alone keeps the address, as long as it goes on.
        for _ in 0..3 {
            e.now += ADDRESS_LIFE - Duration::from_secs(1);
            e.send_from(0, new, sound);
        }
        assert_eq!(e.send(1), [new]);
    }

    /// A lapsed address passes nothing on until a new datagram from the
    /// end proves it again, as a NAT may have given the port to another.
    #[test]
    fn an_address_lapses_10_s_after_its_last_datagram() {
        let mut e = Ends::new();
        let old = e.seal(0, PUNCH);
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
            e.send(0);
            let data = vec![1; howl_proto::MAX_SOUND];
            let full = Packet::Sound(Sound {
                frame: 0,
                data: &data,
            });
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
