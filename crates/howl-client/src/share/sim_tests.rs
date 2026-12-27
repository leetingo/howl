//! A sharer's plane and a watcher's on a simulated network in simulated
//! time: each host's uplink delays, loses and caps what it sends, a NAT
//! maps and filters as one of the common kinds does, an IPv6 firewall lets
//! in only what answers what went out, and the server's own relay carries
//! a lane that the sharer asks it to.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Mutex;

use howl_proto::Opener;
use howl_server::testing::LaneRelay;

use super::plane_tests::{PEER as WATCHER, lan, plane_of, top_layer, user};
use super::receive::FRAME_DEADLINE;
use super::*;

const MS: Duration = Duration::from_millis(1);
const FRAME: Duration = Duration::from_micros(16_667);
const LANE: LaneId = LaneId(1);
const RELAY_TARGET: u32 = DEFAULT_RELAY_BITRATE / 10 * 9;

/// What one host's uplink does to each datagram.
#[derive(Clone, Copy)]
struct Uplink {
    bps: f64,
    delay: Duration,
    loss: f64,
    /// A datagram that would wait longer in the queue is dropped.
    buffer: Duration,
    /// Each datagram takes up to this much longer, at random, but never
    /// passes the one before it.
    jitter: Duration,
}

const FAST: Uplink = Uplink {
    bps: 1e9,
    delay: Duration::from_millis(20),
    loss: 0.0,
    buffer: Duration::from_millis(300),
    jitter: Duration::ZERO,
};

/// How long a full uplink holds a datagram: what most of these tests use,
/// and the seconds that many home routers and phone networks have. What a
/// share does on a full path holds for each.
const QUEUES: [Duration; 3] = [FAST.buffer, Duration::from_secs(1), Duration::from_secs(2)];

/// Which port a NAT maps a host's socket to for each destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mapping {
    /// One port for every destination, as most home routers do.
    Same,
    /// A port of its own for each destination: a symmetric NAT.
    PerDestination,
}

/// What a NAT lets in on a mapped port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    /// Anything: a full cone.
    Open,
    /// Only from an IP the port sent to.
    Address,
    /// Only from an address and port the port sent to.
    AddressPort,
}

/// An IPv4 NAT, its ports from 40000 on.
struct Nat {
    ip: IpAddr,
    mapping: Mapping,
    filter: Filter,
    /// The destinations each mapped port sent to.
    maps: Vec<Vec<SocketAddr>>,
}

impl Nat {
    fn new(ip: &str, mapping: Mapping, filter: Filter) -> Self {
        Self {
            ip: ip.parse().unwrap(),
            mapping,
            filter,
            maps: Vec::new(),
        }
    }

    fn outbound(&mut self, to: SocketAddr) -> SocketAddr {
        let at = match self.mapping {
            Mapping::Same => 0,
            Mapping::PerDestination => {
                (self.maps.iter().position(|m| m.contains(&to))).unwrap_or(self.maps.len())
            }
        };
        if at == self.maps.len() {
            self.maps.push(Vec::new());
        }
        if !self.maps[at].contains(&to) {
            self.maps[at].push(to);
        }
        SocketAddr::new(self.ip, 40_000 + at as u16)
    }

    fn admits(&self, to: SocketAddr, from: SocketAddr) -> bool {
        let at = usize::from(to.port().wrapping_sub(40_000));
        let Some(sent) = self.maps.get(at).filter(|_| to.ip() == self.ip) else {
            return false;
        };
        match self.filter {
            Filter::Open => true,
            Filter::Address => sent.iter().any(|s| s.ip() == from.ip()),
            Filter::AddressPort => sent.contains(&from),
        }
    }
}

struct Host {
    plane: Plane,
    /// Its IPv4 address on its own network: its LAN candidate.
    local: SocketAddr,
    /// Hosts on one network reach each other's local address.
    net: u8,
    nat: Option<Nat>,
    /// A global IPv6 address, behind a firewall that lets in only what
    /// comes from where it sent; and where it sent.
    v6: Option<(SocketAddr, Vec<SocketAddr>)>,
    /// Whether the server passed on its NAT's address as a candidate.
    reflexive: bool,
    up: Uplink,
    /// When its uplink is free again.
    free_at: Instant,
    /// What the way to the other host does in place of `up`, as a slow
    /// link between their networks that the way to the server skips;
    /// and when it is free again.
    straight: Option<Uplink>,
    straight_free: Instant,
    /// When its last datagram arrives.
    last_at: Instant,
}

impl Host {
    /// Whether a datagram to `to` from `from`, sent on network `net`,
    /// reaches this host.
    fn owns(&self, to: SocketAddr, from: SocketAddr, net: Option<u8>) -> bool {
        if to.is_ipv6() {
            return (self.v6.as_ref()).is_some_and(|(at, sent)| *at == to && sent.contains(&from));
        }
        match &self.nat {
            _ if to == self.local && net == Some(self.net) => true,
            Some(nat) => nat.admits(to, from),
            None => to == self.local,
        }
    }

    fn public_ip(&self) -> IpAddr {
        self.nat.as_ref().map_or(self.local.ip(), |n| n.ip)
    }

    /// What the server passes on of where this host is.
    fn candidates(&mut self, server: SocketAddr) -> Vec<Candidate> {
        let lan = Some(lan(self.local));
        let nat = self.nat.as_mut().filter(|_| self.reflexive);
        let v4 = nat.map(|nat| Candidate {
            at: nat.outbound(server),
            reach: Reach::V4,
        });
        let v6 = (self.v6.as_ref()).map(|(at, _)| Candidate {
            at: *at,
            reach: Reach::V6,
        });
        [lan, v4, v6].into_iter().flatten().collect()
    }
}

/// One host's network.
#[derive(Clone, Copy)]
struct Spec {
    net: u8,
    nat: Option<(&'static str, Mapping, Filter)>,
    v6: Option<&'static str>,
    reflexive: bool,
}

/// On network 1, with no NAT and no IPv6.
const AT_HOME: Spec = Spec {
    net: 1,
    nat: None,
    v6: None,
    reflexive: false,
};

/// Behind a NAT at `ip` on network `net`, its address passed on.
fn behind(ip: &'static str, (mapping, filter): (Mapping, Filter), net: u8) -> Spec {
    Spec {
        net,
        nat: Some((ip, mapping, filter)),
        v6: None,
        reflexive: true,
    }
}

const SERVER: &str = "192.0.2.1:7878";

/// What host `n` asks of its plane: the first shares, the second watches.
fn ask(plane: &mut Plane, n: usize) {
    if n == 0 {
        plane.command(ToPlane::Share {
            share: Some((ShareId(1), ShareSource::Window(7))),
            shape: Shape::default(),
            paused: false,
            request: 1,
        });
    } else {
        plane.command(ToPlane::Watch {
            watch: Some(Target {
                share: ShareId(1),
                sharer: user(1),
            }),
            request: 1,
        });
    }
}

struct Datagram {
    at: Instant,
    /// Datagrams that arrive at once arrive in the order they were sent.
    order: u64,
    /// The host that sent it; none for the server.
    by: Option<usize>,
    from: SocketAddr,
    to: SocketAddr,
    bytes: Vec<u8>,
}

impl PartialEq for Datagram {
    fn eq(&self, other: &Self) -> bool {
        (self.at, self.order) == (other.at, other.order)
    }
}
impl Eq for Datagram {}
impl PartialOrd for Datagram {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Datagram {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.at, self.order).cmp(&(other.at, other.order))
    }
}

/// Decodes a watch into a list of frame numbers; encodes nothing itself,
/// as the simulation makes the frames.
struct Device {
    decoded: Arc<Mutex<Vec<u32>>>,
    layers: usize,
}

struct Takes(Arc<Mutex<Vec<u32>>>);

impl Decoding for Takes {
    fn decode(&mut self, frame: VideoFrame) {
        let number = u32::from_be_bytes(frame.data[..4].try_into().unwrap());
        self.0.lock().unwrap().push(number);
    }

    fn skim(&mut self, frame: VideoFrame) -> bool {
        self.decode(frame);
        true
    }
}

impl Video for Device {
    fn layers(&self) -> usize {
        self.layers
    }

    fn encodes(&self) -> Codecs {
        [Codec::H264].into_iter().collect()
    }

    fn decodes(&self) -> Codecs {
        [Codec::H264].into_iter().collect()
    }

    fn share(
        &self,
        _: &ShareSource,
        _: &Layout,
        _: Codec,
        _: crate::video::Captured,
    ) -> Result<Box<dyn crate::video::Encoding>, ShareProblem> {
        struct Idle;
        impl crate::video::Encoding for Idle {
            fn keyframe(&self, _: u8) {}
        }
        Ok(Box::new(Idle))
    }

    fn watch(&self, _: UserId, _: crate::video::Failed) -> Box<dyn Decoding> {
        Box::new(Takes(self.decoded.clone()))
    }

    fn preview(&self, _: crate::video::Failed) -> Box<dyn Decoding> {
        Box::new(Takes(Default::default()))
    }
}

/// The watcher's lane at the sharer at one moment.
#[derive(Clone, Copy, Debug)]
struct Sample {
    at: Instant,
    estimate: u32,
    on: Option<u8>,
    /// The bitrate of the layer it gets.
    bitrate: u32,
    relayed: bool,
}

/// A xorshift generator, so each run loses the same datagrams.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Someone with all the server knows who hears each datagram.
struct Tap {
    /// Of what the sharer sends, then of what the watcher sends.
    openers: [Opener; 2],
    /// The packets that opened, and how many datagrams did not.
    opened: Vec<Vec<u8>>,
    shut: usize,
}

struct Sim {
    now: Instant,
    hosts: [Host; 2],
    server: SocketAddr,
    relay: LaneRelay,
    /// How many lanes the relay may still take.
    relay_room: usize,
    /// The relay opens no path to a watcher that has a straight one.
    relay_shut: bool,
    setup: LaneSetup,
    /// How long after the lane opens at both ends the sharer's answer
    /// reaches the watcher through the server.
    signal: Duration,
    /// When the watcher hears the answer on its way.
    answer: Option<(Instant, LaneHello)>,
    flight: BinaryHeap<Reverse<Datagram>>,
    /// How many datagrams went.
    sent: u64,
    tap: Option<Tap>,
    dice: Dice,
    decoded: Arc<Mutex<Vec<u32>>>,
    next_frame: Instant,
    /// When the share's next 20 ms of sound goes, if it carries sound.
    next_sound: Option<Instant>,
    number: u32,
    /// The plane's timers wake on the first multiple of this from the
    /// start at or after their deadline, as an OS's coarse timer does.
    timer: Option<Duration>,
    start: Instant,
    /// The size in bytes of the top layer's keyframes. Any other keyframe
    /// is six frames' worth at the bitrate, each other frame one frame's.
    keyframe: Option<usize>,
    /// The picture stands still, so the encoder makes only the keyframes
    /// asked for.
    still: bool,
    /// The hosts no longer reach each other straight, only through the
    /// server.
    cut: bool,
    /// No IPv6 datagram arrives.
    v6_down: bool,
    /// What an IPv6 datagram takes longer than an IPv4 one.
    v6_delay: Duration,
    /// When the sharer asked for the relay, and when it gave it back.
    asked: Vec<Instant>,
    unrelayed: Vec<Instant>,
    /// The frames made, when each keyframe among them was, and when each
    /// frame the watcher decoded was.
    made: u32,
    keys: Vec<Instant>,
    shown: Vec<(Instant, u32)>,
    /// The encoder's bitrate every 100 ms.
    bitrates: Vec<(Instant, u32)>,
    /// The watcher's lane every 100 ms.
    trace: Vec<Sample>,
    /// How long each datagram waited in an uplink queue.
    queued: Vec<(Instant, Duration)>,
    /// The fragments and sound the relay dropped.
    relay_dropped: usize,
}

impl Sim {
    /// A sharer whose uplink is `up` shares with a watcher; with `nat`,
    /// both are behind NATs no punch gets through, else on one network.
    fn new(up: Uplink, nat: bool) -> Self {
        let symmetric = (Mapping::PerDestination, Filter::AddressPort);
        let hosts = if nat {
            [
                behind("203.0.113.1", symmetric, 1),
                behind("198.51.100.2", symmetric, 2),
            ]
        } else {
            [AT_HOME; 2]
        };
        Self::with(up, hosts)
    }

    /// A sharer whose uplink is `up` shares with a watcher, each on the
    /// network its spec names.
    fn with(up: Uplink, specs: [Spec; 2]) -> Self {
        Self::layered(up, specs, 1)
    }

    /// As `with`, from a device that encodes `layers` layers.
    fn layered(up: Uplink, specs: [Spec; 2], layers: usize) -> Self {
        let now = Instant::now();
        let server: SocketAddr = SERVER.parse().unwrap();
        let decoded = Arc::new(Mutex::new(Vec::new()));
        let video: Arc<dyn Video> = Arc::new(Device {
            decoded: decoded.clone(),
            layers,
        });
        let host = |n: u8, spec: Spec, up| {
            let local = SocketAddr::from(([192, 168, spec.net, 10 * n], 5000));
            let v6 = spec
                .v6
                .map(|ip| (SocketAddr::new(ip.parse().unwrap(), 5000), Vec::new()));
            Host {
                plane: plane_of(n, server, video.clone()),
                local,
                net: spec.net,
                nat: spec.nat.map(|(ip, m, f)| Nat::new(ip, m, f)),
                v6,
                reflexive: spec.reflexive,
                up,
                free_at: now,
                straight: None,
                straight_free: now,
                last_at: now,
            }
        };
        let mut sim = Sim {
            now,
            hosts: [host(1, specs[0], up), host(2, specs[1], FAST)],
            server,
            relay: LaneRelay::default(),
            relay_room: 1,
            relay_shut: false,
            setup: LaneSetup::generate(LANE, howl_proto::WIRE_REV),
            signal: Duration::ZERO,
            answer: None,
            flight: BinaryHeap::new(),
            sent: 0,
            tap: None,
            dice: Dice(0x2545_f491_4f6c_dd1d),
            decoded,
            next_frame: now,
            next_sound: None,
            number: 0,
            timer: None,
            start: now,
            keyframe: None,
            still: false,
            cut: false,
            v6_down: false,
            v6_delay: Duration::ZERO,
            asked: Vec::new(),
            unrelayed: Vec::new(),
            made: 0,
            keys: Vec::new(),
            shown: Vec::new(),
            bitrates: Vec::new(),
            trace: Vec::new(),
            queued: Vec::new(),
            relay_dropped: 0,
        };
        for (n, h) in sim.hosts.iter_mut().enumerate() {
            ask(&mut h.plane, n);
        }
        sim.open_lane();
        sim
    }

    /// The server opens the lane at both ends, each with the other's
    /// candidates as they are now.
    fn open_lane(&mut self) {
        let (server, now) = (self.server, self.now);
        let [s, w] = &mut self.hosts;
        let hello = w.plane.msgs.iter().find_map(|m| match m {
            ClientMsg::Watch { hello, .. } => *hello,
            _ => None,
        });
        let decodes = [Codec::H264].into_iter().collect();
        let role = Role::Sharer { decodes, hello };
        let (to_s, to_w) = (w.candidates(server), s.candidates(server));
        s.plane.open(&self.setup, WATCHER, role, to_s, now);
        w.plane.open(&self.setup, user(1), Role::Watcher, to_w, now);
        let hello = s.plane.msgs.iter().find_map(|m| match m {
            ClientMsg::AnswerLane { hello, .. } => Some(*hello),
            _ => None,
        });
        self.answer = hello.map(|hello| (now + self.signal, hello));
        for h in &mut self.hosts {
            h.plane.msgs.clear();
        }
        self.hear_answer();
    }

    fn hear_answer(&mut self) {
        if let Some((_, hello)) = self.answer.take_if(|(at, _)| *at <= self.now) {
            self.hosts[1].plane.answered(LANE, &hello);
        }
    }

    /// Host `n`'s link comes back: it starts a new plane and asks again,
    /// and the server opens a new lane in place of the old one.
    fn reconnect(&mut self, n: usize) {
        let layers = self.hosts[n].plane.video.layers();
        let video: Arc<dyn Video> = Arc::new(Device {
            decoded: self.decoded.clone(),
            layers,
        });
        self.hosts[n].plane = plane_of(n as u8 + 1, self.server, video);
        ask(&mut self.hosts[n].plane, n);
        self.hosts[1 - n].plane.close(LANE);
        self.setup = LaneSetup::generate(LANE, howl_proto::WIRE_REV);
        self.open_lane();
    }

    /// The server passes on each host's NAT address too, to the other end.
    fn reflexive(&mut self) {
        let server = self.server;
        let [s, w] = &mut self.hosts;
        s.reflexive = true;
        w.reflexive = true;
        let (to_s, to_w) = (w.candidates(server), s.candidates(server));
        s.plane.candidates(LANE, to_s, self.now);
        w.plane.candidates(LANE, to_w, self.now);
    }

    /// Sends what each plane put out, and plays the server for what each
    /// asked of it.
    fn flush(&mut self) {
        for n in 0..2 {
            let sent: Vec<_> = self.hosts[n].plane.sent().collect();
            for (to, bytes) in sent {
                self.send(n, to, bytes);
            }
        }
        let msgs = std::mem::take(&mut self.hosts[0].plane.msgs);
        for msg in msgs {
            if msg == ClientMsg::Unrelay(LANE) {
                self.relay.close(LANE);
                self.relay_room += 1;
                self.unrelayed.push(self.now);
            }
            if msg == ClientMsg::Relay(LANE) {
                self.asked.push(self.now);
                if self.relay_room > 0 {
                    self.relay_room -= 1;
                    let ips = self.hosts.each_ref().map(Host::public_ip);
                    self.relay.open(&self.setup, ips);
                    for (n, h) in self.hosts.iter_mut().enumerate() {
                        let has_path = h.plane.lanes.get(&LANE).is_some_and(|l| l.path.is_some());
                        if !(n == 1 && self.relay_shut && has_path) {
                            h.plane.relayed(LANE, self.now);
                        }
                    }
                } else {
                    self.hosts[1].plane.relay_full(LANE);
                }
            }
        }
        self.hosts[1].plane.msgs.clear();
        let shown = std::mem::take(&mut *self.decoded.lock().unwrap());
        self.shown.extend(shown.into_iter().map(|n| (self.now, n)));
    }

    /// Host `n` sends `bytes` to `to` through its uplink and NAT.
    fn send(&mut self, n: usize, to: SocketAddr, bytes: Vec<u8>) {
        if let Some(tap) = &mut self.tap {
            match tap.openers[n].open(&bytes) {
                Some((plain, _)) => tap.opened.push(plain),
                None => tap.shut += 1,
            }
        }
        if self.cut && to != self.server || self.v6_down && to.is_ipv6() {
            return;
        }
        let (now, server) = (self.now, self.server);
        let late = if to.is_ipv6() {
            self.v6_delay
        } else {
            Duration::ZERO
        };
        let h = &mut self.hosts[n];
        let private = match to.ip() {
            IpAddr::V4(ip) => ip.is_private(),
            IpAddr::V6(_) => false,
        };
        let from = match (&mut h.nat, &mut h.v6) {
            (_, Some((at, sent))) if to.is_ipv6() => {
                if !sent.contains(&to) {
                    sent.push(to);
                }
                *at
            }
            _ if to.is_ipv6() => return,
            (Some(nat), _) if !private || to == server => nat.outbound(to),
            _ => h.local,
        };
        let (up, free_at) = match h.straight {
            Some(straight) if to != server => (straight, &mut h.straight_free),
            _ => (h.up, &mut h.free_at),
        };
        let start = (*free_at).max(now);
        let wait = start - now;
        if wait > up.buffer {
            return;
        }
        *free_at = start + Duration::from_secs_f64(bytes.len() as f64 * 8.0 / up.bps);
        let mut at = *free_at + up.delay + late;
        if !up.jitter.is_zero() {
            at = (at + up.jitter.mul_f64(self.dice.roll())).max(h.last_at);
            h.last_at = at;
        }
        self.queued.push((now, wait));
        if self.dice.roll() < up.loss {
            return;
        }
        self.sent += 1;
        let datagram = Datagram {
            at,
            order: self.sent,
            by: Some(n),
            from,
            to,
            bytes,
        };
        self.flight.push(Reverse(datagram));
    }

    fn deliver(&mut self, d: Datagram) {
        if d.to == self.server {
            let mut out = Vec::new();
            (self.relay).receive(self.now, d.from, &d.bytes, |to, bytes| {
                out.push((to, bytes.to_vec()));
            });
            // Fragments and sound go only on a path, so both ends' places
            // are known: the relay drops them only past the lane's budget.
            if out.is_empty() && d.bytes.len() > 200 {
                self.relay_dropped += 1;
            }
            for (to, bytes) in out {
                let at = self.now + 5 * MS;
                let from = self.server;
                self.sent += 1;
                self.flight.push(Reverse(Datagram {
                    at,
                    order: self.sent,
                    by: None,
                    from,
                    to,
                    bytes,
                }));
            }
            return;
        }
        let now = self.now;
        let net = d.by.map(|n| self.hosts[n].net);
        if let Some(h) = self.hosts.iter_mut().find(|h| h.owns(d.to, d.from, net)) {
            let mut bytes = d.bytes;
            h.plane.datagram(&mut bytes, d.from, now);
        }
    }

    /// The sharer's next frame of each layer that runs: a keyframe first and
    /// when its encoder was asked for one, about six frames' worth, else a
    /// frame at the layer's bitrate. A still picture gives only the
    /// keyframes asked for, as the encoders make them of the last picture.
    fn frame(&mut self) {
        let Some(e) = self.hosts[0].plane.encoder.as_ref() else {
            return;
        };
        let runs: Vec<_> = (e.layers.iter())
            .map(|l| (l.running, l.keys.pending || l.size.is_none(), l.bitrate))
            .collect();
        // The picture fits the box the encoder was started with.
        let top = e.look.top.largest().unwrap_or((3840, 2160));
        let sizes = [top]
            .into_iter()
            .chain(LOWER.into_iter().filter(|&(w, h)| w < top.0 && h < top.1));
        let mut made = false;
        for (n, ((running, keyframe, bitrate), size)) in runs.into_iter().zip(sizes).enumerate() {
            if !running || self.still && !keyframe {
                continue;
            }
            made = true;
            if keyframe {
                self.keys.push(self.now);
            }
            let frame = bitrate.unwrap_or(8_000_000) as usize / 8 / 60;
            let size_bytes = match self.keyframe {
                Some(bytes) if keyframe && n == 0 => bytes,
                _ if keyframe => frame * 6,
                _ => frame,
            };
            let mut data = vec![0x55; size_bytes.max(8)];
            data[..4].copy_from_slice(&self.number.to_be_bytes());
            let frame = VideoFrame {
                codec: Codec::H264,
                keyframe,
                data,
            };
            let layer = n as u8;
            let frame = LayerFrame { layer, size, frame };
            let s = &mut self.hosts[0].plane;
            s.captured(Ok(Item::Frame(self.number, frame)), self.now);
        }
        if made {
            self.number += 1;
            self.made += 1;
        }
    }

    /// The encoder of each layer that runs gives a frame of `bytes` now,
    /// out of turn; its number.
    fn frame_of(&mut self, bytes: usize) -> u32 {
        let number = self.number;
        let mut data = vec![0x55; bytes.max(8)];
        data[..4].copy_from_slice(&number.to_be_bytes());
        let frame = VideoFrame {
            codec: Codec::H264,
            keyframe: false,
            data,
        };
        let encoder = self.hosts[0].plane.encoder.as_ref();
        let layers = encoder.map_or(&[][..], |e| &e.layers).iter().zip(0..);
        let running = layers.filter(|(l, _)| l.running);
        let sizes: Vec<_> = running.filter_map(|(l, n)| Some((n, l.size?))).collect();
        for (layer, size) in sizes {
            let frame = frame.clone();
            let frame = LayerFrame { layer, size, frame };
            (self.hosts[0].plane).captured(Ok(Item::Frame(number, frame)), self.now);
        }
        self.number += 1;
        self.made += 1;
        number
    }

    /// Both ends start over on a lane of wire rev `rev`, as a release
    /// that speaks it would.
    fn rev(&mut self, rev: u16) {
        for (n, h) in self.hosts.iter_mut().enumerate() {
            let video: Arc<dyn Video> = Arc::new(Device {
                decoded: self.decoded.clone(),
                layers: h.plane.video.layers(),
            });
            h.plane = plane_of(n as u8 + 1, self.server, video);
            ask(&mut h.plane, n);
        }
        self.setup = LaneSetup::generate(LANE, rev);
        self.open_lane();
    }

    /// The first picture's wait from the lane's start, on a lane of `rev`
    /// whose sharer's answer takes `signal`, and whose encoder gives its
    /// first frame after `encoder`.
    fn first_picture(mut self, rev: u16, signal: Duration, encoder: Duration) -> Duration {
        self.signal = signal;
        self.rev(rev);
        self.next_frame = self.now + encoder;
        self.run(signal.as_secs_f64() + 3.0);
        self.shown.first().expect("a picture").0 - self.start
    }

    /// The watcher keeps the share to go back in, as in an app.
    fn rewinds(&mut self, rewinds: bool) {
        if let Some(l) = self.hosts[1].plane.lanes.get_mut(&LANE)
            && let End::Watcher(watch) = &mut l.end
        {
            watch.rewinds = rewinds;
            watch.rewind = Rewind::new(64 << 20);
        }
    }

    /// Someone types in a still window for `secs`: the encoder makes a
    /// frame of `bytes` each 200 ms.
    fn types(&mut self, secs: f64, bytes: usize) {
        self.still = true;
        for _ in 0..(secs * 5.0) as u32 {
            self.frame_of(bytes);
            self.flush();
            self.run(0.2);
        }
    }

    /// Why the watch ended, if it did.
    fn ended(&self) -> Option<ShareProblem> {
        (self.hosts[1].plane.events.iter()).find_map(|e| match e {
            PlaneEvent::WatchEnded { problem, .. } => Some(*problem),
            _ => None,
        })
    }

    /// The newest frame the watcher showed.
    fn last_shown(&self) -> Option<u32> {
        self.shown.last().map(|(_, n)| *n)
    }

    /// Runs the network and both planes for `secs`.
    fn run(&mut self, secs: f64) {
        let end = self.now + Duration::from_secs_f64(secs);
        let mut sample = self.now;
        while self.now < end {
            let due = [
                Some(self.next_frame),
                self.next_sound,
                self.wakes(0),
                self.wakes(1),
                self.flight.peek().map(|d| d.0.at),
                self.answer.map(|(at, _)| at),
                Some(end),
            ];
            self.now = due.into_iter().flatten().min().unwrap().max(self.now);
            while let Some(d) = self.flight.peek()
                && d.0.at <= self.now
            {
                let Reverse(d) = self.flight.pop().unwrap();
                self.deliver(d);
            }
            self.hear_answer();
            if self.next_frame <= self.now {
                self.frame();
                self.next_frame += FRAME;
            }
            if let Some(at) = self.next_sound.filter(|at| *at <= self.now) {
                // An Opus packet at the share's 128 kbit/s, which says the
                // frame it goes with.
                let mut packet = vec![0x33; 320];
                packet[..4].copy_from_slice(&self.number.to_be_bytes());
                let sound = Item::Sound(self.number, packet);
                self.hosts[0].plane.captured(Ok(sound), self.now);
                self.next_sound = Some(at + 20 * MS);
            }
            for n in 0..2 {
                if self.wakes(n).is_some_and(|at| at <= self.now) {
                    self.hosts[n].plane.tick(self.now);
                }
            }
            self.flush();
            if self.now >= sample {
                let bitrate = top_layer(&self.hosts[0].plane).and_then(|l| l.bitrate);
                let bitrate = bitrate.unwrap_or(0);
                self.bitrates.push((self.now, bitrate));
                self.trace.extend(self.sample());
                sample += 100 * MS;
            }
        }
    }

    /// When host `n`'s timer wakes its plane.
    fn wakes(&self, n: usize) -> Option<Instant> {
        let at = self.hosts[n].plane.deadline()?;
        let Some(timer) = self.timer else {
            return Some(at);
        };
        let ticks = (at.saturating_duration_since(self.start))
            .as_nanos()
            .div_ceil(timer.as_nanos());
        Some(self.start + timer * ticks as u32)
    }

    /// The watcher's lane at the sharer now, once it has a path.
    fn sample(&self) -> Option<Sample> {
        let plane = &self.hosts[0].plane;
        let lane = plane.lanes.get(&LANE)?;
        let End::Sharer(s) = &lane.end else {
            return None;
        };
        let layers = plane.encoder.as_ref().map(|e| &e.layers);
        let on = s.choice.on;
        let bitrate = (layers.zip(on))
            .and_then(|(l, on)| l.get(usize::from(on))?.bitrate)
            .unwrap_or(0);
        Some(Sample {
            at: self.now,
            estimate: s.target(),
            on,
            bitrate,
            relayed: lane.path.is_some_and(|p| p.via == Via::Relay),
        })
    }

    /// An admin sets each relayed lane's bound: the server's relay and
    /// both planes hear it.
    fn set_relay_bitrate(&mut self, bitrate: u32) {
        self.relay.set_bitrate(bitrate);
        for h in &mut self.hosts {
            h.plane
                .set_relay(bitrate, *howl_proto::RELAY_BITRATES.end());
        }
    }

    /// The path each end's stats name, once both showed one.
    fn vias(&mut self) -> [Option<Via>; 2] {
        for h in &mut self.hosts {
            h.plane.command(ToPlane::Stats(true));
        }
        self.run(1.1);
        let [s, w] = &mut self.hosts;
        let stats = |p: &mut Plane| {
            let mut all = p.events.drain(..).filter_map(|e| match e {
                PlaneEvent::Stats(s) => Some(s),
                _ => None,
            });
            all.next_back().expect("stats")
        };
        let send = stats(&mut s.plane).send.expect("send stats");
        let watch = stats(&mut w.plane).watch.expect("watch stats");
        [send.watchers[0].via, watch.via]
    }

    /// The path host `n`'s lane takes now.
    fn via(&self, n: usize) -> Option<Via> {
        self.hosts[n].plane.lanes.get(&LANE)?.path.map(|p| p.via)
    }

    fn path(&self, n: usize) -> Option<SocketAddr> {
        self.hosts[n].plane.lanes.get(&LANE)?.at()
    }

    /// The share of the frames made since `since` that the watcher showed,
    /// and its longest wait between two.
    fn shown_since(&self, since: Instant) -> (f64, Duration) {
        let (shown, longest, _) = self.gaps_since(since);
        (shown, longest)
    }

    /// As `shown_since`, and when the longest wait began.
    fn gaps_since(&self, since: Instant) -> (f64, Duration, Instant) {
        let shown: Vec<_> = self.shown.iter().filter(|(at, _)| *at >= since).collect();
        let made = (self.now - since).as_secs_f64() * 60.0;
        let (mut longest, mut at) = (Duration::ZERO, since);
        for pair in shown.windows(2) {
            if pair[1].0 - pair[0].0 > longest {
                (longest, at) = (pair[1].0 - pair[0].0, pair[0].0);
            }
        }
        (shown.len() as f64 / made, longest, at)
    }

    fn bitrates_since(&self, since: Instant) -> Vec<u32> {
        (self.bitrates.iter())
            .filter(|(at, _)| *at >= since)
            .map(|(_, b)| *b)
            .collect()
    }
}

/// Through an uplink of 5 Mbit/s the estimate falls from its start and
/// stays near the path's rate, a tenth over it at most while it looks
/// for more, the queue stays short, and the picture goes on.
#[test]
fn the_rate_converges_under_a_5_mbit_cap() {
    let up = Uplink { bps: 5e6, ..FAST };
    let mut sim = Sim::new(up, false);
    sim.run(10.0);
    let since = sim.now;
    sim.run(10.0);
    let rates = sim.bitrates_since(since);
    let (low, high) = (*rates.iter().min().unwrap(), *rates.iter().max().unwrap());
    assert!(low >= 3_500_000 && high <= 5_500_000, "{low}..{high}");
    let mean = rates.iter().map(|&r| f64::from(r)).sum::<f64>() / rates.len() as f64;
    assert!(mean >= 4_500_000.0, "{mean}");
    let waits: Vec<_> = (sim.queued.iter()).filter(|(at, _)| *at >= since).collect();
    let long = waits.iter().filter(|(_, w)| *w > 100 * MS).count();
    assert!(
        long * 100 <= waits.len(),
        "{long} of {} waited",
        waits.len()
    );
    let (shown, longest) = sim.shown_since(since);
    assert!(shown >= 0.95, "{shown}");
    assert!(longest <= 250 * MS, "{longest:?}");
}

/// Two hosts on one network watch on the LAN path, and both ends say so.
#[test]
fn two_hosts_on_one_network_watch_on_the_lan_path() {
    let mut sim = Sim::new(FAST, false);
    sim.run(1.0);
    let lan = Some(Via::Direct(Reach::Lan));
    assert_eq!(sim.vias(), [lan, lan]);
}

/// With 1% and 5% of datagrams lost each way, resends save nearly every
/// frame, so the picture rarely stalls.
#[test]
fn the_picture_recovers_from_1_and_5_percent_loss() {
    for (loss, least) in [(0.01, 0.98), (0.05, 0.9)] {
        let up = Uplink { loss, ..FAST };
        let mut sim = Sim::new(up, false);
        sim.hosts[1].up.loss = loss;
        sim.run(2.0);
        let since = sim.now;
        sim.run(10.0);
        let (shown, longest) = sim.shown_since(since);
        assert!(shown >= least, "{loss}: {shown} shown");
        assert!(longest <= 600 * MS, "{loss}: {longest:?}");
        let rates = sim.bitrates_since(since);
        assert!(*rates.iter().min().unwrap() >= FLOOR, "{loss}: {rates:?}");
    }
}

/// Two hosts behind NATs no punch gets through: the sharer asks for the
/// relay, both ends find a path through the server, the share goes on
/// under the relay's bound, and the relay sees each end only at its NAT.
#[test]
fn two_hosts_that_cannot_punch_watch_through_the_relay() {
    let mut sim = Sim::new(FAST, true);
    sim.run(5.0);
    assert_eq!(sim.path(0), Some(sim.server));
    assert_eq!(sim.path(1), Some(sim.server));
    assert_eq!(sim.vias(), [Some(Via::Relay); 2]);
    let since = sim.now;
    sim.run(5.0);
    let (shown, longest) = sim.shown_since(since);
    assert!(shown >= 0.95 && longest <= 250 * MS, "{shown} {longest:?}");
    let rates = sim.bitrates_since(since);
    assert!(rates.iter().all(|&r| r <= RELAY_TARGET), "{rates:?}");
}

const V6: Option<Via> = Some(Via::Direct(Reach::V6));
const LAN: Option<Via> = Some(Via::Direct(Reach::Lan));
const V4: Option<Via> = Some(Via::Direct(Reach::V4));
const RELAY: Option<Via> = Some(Via::Relay);

/// Each NAT kind against another: where both map one port for every
/// destination, a punch to the address the server saw opens the path. A
/// symmetric NAT opens one only toward a NAT that lets in any port of an
/// IP it sent to, by the port its own punch came from; else the relay.
#[test]
fn ipv4_punches_through_each_nat_pair_that_lets_it() {
    use Filter::{Address, AddressPort, Open};
    use Mapping::{PerDestination, Same};
    for (a, b, via) in [
        ((Same, Open), (Same, Open), V4),
        ((Same, Address), (Same, Address), V4),
        ((Same, AddressPort), (Same, AddressPort), V4),
        ((PerDestination, AddressPort), (Same, Address), V4),
        ((Same, Address), (PerDestination, AddressPort), V4),
        ((PerDestination, AddressPort), (Same, AddressPort), RELAY),
        ((Same, AddressPort), (PerDestination, AddressPort), RELAY),
    ] {
        let hosts = [behind("203.0.113.1", a, 1), behind("198.51.100.2", b, 2)];
        let mut sim = Sim::with(FAST, hosts);
        sim.run(5.0);
        assert_eq!(sim.vias(), [via; 2], "{a:?} against {b:?}");
        assert_eq!(sim.unrelayed, [], "{a:?} against {b:?}");
    }
}

/// IPv6 between two ends goes before the LAN and IPv4 punch.
#[test]
fn ipv6_goes_before_the_lan_and_ipv4() {
    let cone = (Mapping::Same, Filter::Address);
    let mut far = [
        behind("203.0.113.1", cone, 1),
        behind("198.51.100.2", cone, 2),
    ];
    far[0].v6 = Some("2001:db8:1::10");
    far[1].v6 = Some("2001:db8:2::20");
    let mut near = [AT_HOME; 2];
    near[0].v6 = far[0].v6;
    near[1].v6 = far[1].v6;
    for hosts in [far, near] {
        let mut sim = Sim::with(FAST, hosts);
        sim.run(3.0);
        assert_eq!(sim.vias(), [V6; 2]);
    }
}

/// Two symmetric NATs let no IPv4 punch through, and the server is on
/// IPv4 alone: each end's firewall lets in IPv6 only from where it sent,
/// so the punches of both ends open IPv6, the one direct path.
#[test]
fn ipv6_opens_through_two_firewalls_with_a_server_on_ipv4_alone() {
    let symmetric = (Mapping::PerDestination, Filter::AddressPort);
    let mut hosts = [
        behind("203.0.113.1", symmetric, 1),
        behind("198.51.100.2", symmetric, 2),
    ];
    let mut sim = Sim::with(FAST, hosts);
    sim.run(3.0);
    assert_eq!(sim.vias(), [RELAY; 2], "no IPv6");
    hosts[0].v6 = Some("2001:db8:1::10");
    hosts[1].v6 = Some("2001:db8:2::20");
    let mut sim = Sim::with(FAST, hosts);
    assert!(sim.server.is_ipv4());
    sim.run(3.0);
    assert_eq!(sim.vias(), [V6; 2]);
    assert_eq!(sim.unrelayed, [], "never relayed");
}

/// The LAN answers first, so the picture starts on it; IPv6 answers
/// 60 ms later, and the lane moves to it with no gap in the picture.
#[test]
fn a_lane_moves_to_ipv6_as_it_answers_after_the_lan_with_no_gap() {
    let mut hosts = [AT_HOME; 2];
    hosts[0].v6 = Some("2001:db8:1::10");
    hosts[1].v6 = Some("2001:db8:1::20");
    let mut sim = Sim::with(FAST, hosts);
    sim.v6_delay = 30 * MS;
    let start = sim.now;
    sim.run(0.07);
    assert_eq!([sim.via(0), sim.via(1)], [LAN; 2], "the LAN first");
    sim.run(3.0);
    assert_eq!(sim.vias(), [V6; 2]);
    let (_, longest) = sim.shown_since(start);
    assert!(longest <= 250 * MS, "{longest:?}");
}

/// Two port-restricted NATs, whose addresses the server had not yet
/// seen: the lane goes through the relay. Once the server passes on the
/// addresses, the sharer punches and has the watcher punch too, which
/// each NAT needs to let the other's punch in: the lane moves to the IPv4
/// punch, and the sharer gives the relay back.
#[test]
fn a_relayed_lane_moves_to_ipv4_once_the_nat_addresses_come() {
    let cone = (Mapping::Same, Filter::AddressPort);
    let mut hosts = [
        behind("203.0.113.1", cone, 1),
        behind("198.51.100.2", cone, 2),
    ];
    for h in &mut hosts {
        h.reflexive = false;
    }
    let mut sim = Sim::with(FAST, hosts);
    sim.run(5.0);
    assert_eq!(sim.vias(), [RELAY; 2]);
    sim.reflexive();
    let since = sim.now;
    sim.run(3.0);
    assert_eq!(sim.vias(), [V4; 2]);
    assert_eq!(sim.unrelayed.len(), 1);
    let (shown, longest) = sim.shown_since(since);
    assert!(shown >= 0.9 && longest <= 250 * MS, "{shown} {longest:?}");
}

/// IPv6 stops: the lane falls to the IPv4 punch within a path's timeout
/// and a probe, and climbs back once IPv6 works again and the sharer
/// tries again; the watch never ends.
#[test]
fn a_lane_falls_to_ipv4_as_ipv6_dies_and_climbs_back() {
    let cone = (Mapping::Same, Filter::AddressPort);
    let mut hosts = [
        behind("203.0.113.1", cone, 1),
        behind("198.51.100.2", cone, 2),
    ];
    hosts[0].v6 = Some("2001:db8:1::10");
    hosts[1].v6 = Some("2001:db8:2::20");
    let mut sim = Sim::with(FAST, hosts);
    sim.run(3.0);
    assert_eq!(sim.vias(), [V6; 2]);
    sim.v6_down = true;
    sim.run((PATH_TIMEOUT + PROBE).as_secs_f64());
    assert_eq!([sim.via(0), sim.via(1)], [V4; 2], "fell to IPv4");
    sim.v6_down = false;
    sim.run((RETRY + PROBE).as_secs_f64());
    assert_eq!([sim.via(0), sim.via(1)], [V6; 2], "climbed back");
    let ended = |e: &PlaneEvent| matches!(e, PlaneEvent::WatchEnded { .. });
    let events = &sim.hosts[1].plane.events;
    assert!(!events.iter().any(ended), "{events:?}");
}

/// IPv6 stops and the lane falls to IPv4, as above. Once IPv6 works again
/// and the watcher's link comes back, the new lane takes IPv6 within a
/// probe, as it would take any class, with no wait for `RETRY`.
#[test]
fn a_lane_takes_ipv6_again_after_a_reconnect() {
    let cone = (Mapping::Same, Filter::AddressPort);
    let mut hosts = [
        behind("203.0.113.1", cone, 1),
        behind("198.51.100.2", cone, 2),
    ];
    hosts[0].v6 = Some("2001:db8:1::10");
    hosts[1].v6 = Some("2001:db8:2::20");
    let mut sim = Sim::with(FAST, hosts);
    sim.run(3.0);
    assert_eq!(sim.vias(), [V6; 2]);
    sim.v6_down = true;
    sim.run((PATH_TIMEOUT + PROBE).as_secs_f64());
    assert_eq!([sim.via(0), sim.via(1)], [V4; 2], "fell to IPv4");
    sim.v6_down = false;
    sim.reconnect(1);
    let since = sim.now;
    sim.run(PROBE.as_secs_f64());
    assert_eq!([sim.via(0), sim.via(1)], [V6; 2], "IPv6 on the new lane");
    let (shown, _) = sim.shown_since(since);
    assert!(shown >= 0.5, "{shown}");
}

/// When the relay is full, the watcher hears so and its watch ends.
#[test]
fn a_watcher_hears_when_the_relay_is_full() {
    let mut sim = Sim::new(FAST, true);
    sim.relay_room = 0;
    sim.run(2.0);
    let ended = PlaneEvent::WatchEnded {
        sharer: user(1),
        problem: ShareProblem::RelayFull,
    };
    assert!(sim.hosts[1].plane.events.contains(&ended));
    assert!(sim.shown.is_empty());
}

/// A watcher whose paths, straight and through the relay, cannot carry
/// the smallest layer's floor stops getting the share, and hears it is
/// too slow.
#[test]
fn a_watcher_too_slow_for_the_floor_is_dropped() {
    for buffer in QUEUES {
        let up = Uplink {
            bps: 800_000.0,
            buffer,
            ..FAST
        };
        let mut sim = Sim::new(up, false);
        // It asks within 14 s, and the punch may wait in the queue.
        sim.run(17.0);
        assert_eq!(sim.path(0), Some(sim.server), "{buffer:?}: the relay first");
        sim.run(20.0);
        assert_eq!(sim.ended(), Some(ShareProblem::TooSlow), "{buffer:?}");
        let End::Sharer(s) = &sim.hosts[0].plane.lanes[&LANE].end else {
            panic!("the sharer's lane")
        };
        assert!(s.dropped);
    }
}

/// An uplink that carries less than a share starts at: the reports take the
/// estimate down to what it carries within seconds, however late its queue
/// makes them, and the picture goes on.
#[test]
fn a_share_fits_a_slow_uplink_however_long_it_queues() {
    for (layers, mbps) in [(3, 1.2), (3, 2.5), (1, 2.5)] {
        for buffer in QUEUES {
            let up = Uplink {
                buffer,
                ..link(mbps, 20, 0.0, 5)
            };
            let mut sim = Sim::layered(up, [AT_HOME; 2], layers);
            sim.relay_room = 0;
            sim.run(10.0);
            let since = sim.now;
            sim.run(20.0);
            let (shown, _) = sim.shown_since(since);
            let estimate = f64::from(sim.sample().expect("a lane").estimate);
            let what = format!("{layers} layers, {mbps} Mbit/s, {buffer:?}: {shown}, {estimate}");
            assert!(shown >= 0.9 && estimate <= mbps * 1.2e6, "{what}");
        }
    }
}

/// A round trip of 600 ms is too long for a resend: what is lost brings a
/// keyframe as soon as the sharer hears of it.
#[test]
fn a_loss_on_a_long_path_brings_a_keyframe_at_once() {
    let far = link(25.0, 300, 0.0, 5);
    let mut sim = Sim::layered(far, [AT_HOME; 2], 3);
    sim.hosts[1].up = far;
    sim.run(10.0);
    let since = sim.now;
    sim.hosts[0].up.loss = 1.0;
    sim.run(0.02);
    sim.hosts[0].up.loss = 0.0;
    sim.run(5.0);
    let (_, longest) = sim.shown_since(since);
    assert!(longest <= 800 * MS, "{longest:?}");
}

/// A keyframe overflows the queue of a slow uplink, and the watcher names
/// what it lost again and again, long after the next went. That brings no
/// third: keyframes alone would fill the path for good.
#[test]
fn a_lost_keyframe_brings_one_more_not_a_stream_of_them() {
    for (mbps, secs, bytes) in [(3.0, 0.3, 150_000), (1.0, 2.0, 100_000)] {
        let up = Uplink {
            buffer: Duration::from_secs_f64(secs),
            ..link(mbps, 20, 0.0, 5)
        };
        let mut sim = Sim::layered(up, [AT_HOME; 2], 3);
        sim.relay_room = 0;
        sim.keyframe = Some(bytes);
        sim.rewinds(true);
        sim.run(30.0);
        let since = sim.now;
        sim.run(30.0);
        let (shown, _) = sim.shown_since(since);
        assert!(shown >= 0.8, "{mbps} Mbit/s: {shown}");
    }
}

/// A path that loses most of what goes ends the watch, also while the share
/// is quiet: a loss says as much of a little as of a lot.
#[test]
fn a_path_that_loses_most_ends_the_watch() {
    for types in [false, true] {
        let mut sim = Sim::layered(FAST, [AT_HOME; 2], 3);
        sim.relay_room = 0;
        sim.rewinds(true);
        sim.keyframe = Some(150_000);
        sim.run(10.0);
        sim.hosts[0].up.loss = 0.6;
        if types {
            sim.types(60.0, 600);
        } else {
            sim.run(30.0);
        }
        assert_eq!(sim.ended(), Some(ShareProblem::TooSlow), "types: {types}");
    }
}

/// Someone types on a fast path that stalls for 2 s once a minute. That
/// says nothing of what the path carries: the estimate holds.
#[test]
fn typing_keeps_the_estimate_over_short_stalls() {
    let mut sim = Sim::new(FAST, false);
    sim.run(10.0);
    let before = sim.sample().expect("a lane").estimate;
    for _ in 0..5 {
        sim.hosts[0].up = Uplink { loss: 1.0, ..FAST };
        sim.types(2.2, 600);
        sim.hosts[0].up = FAST;
        sim.types(58.0, 600);
    }
    assert_eq!(sim.ended(), None);
    let after = sim.sample().expect("a lane").estimate;
    assert!(after >= before / 2, "{before} to {after}");
}

/// A path that carries just the smallest layer drops out for 3 s, or for
/// 1.5 s again and again. Each time the estimate starts again near where it
/// was, in time to keep the watch.
#[test]
fn a_slow_path_outlives_outages_of_seconds() {
    for (mbps, out, every) in [(1.5, 3.0, 30.0), (1.0, 1.5, 8.0)] {
        let mut sim = Sim::layered(link(mbps, 30, 0.0, 0), [AT_HOME; 2], 3);
        sim.relay_room = 0;
        sim.run(every);
        for _ in 0..(60.0 / every) as u32 {
            sim.cut = true;
            sim.run(out);
            sim.cut = false;
            sim.run(every - out);
        }
        assert_eq!(sim.ended(), None, "{mbps} Mbit/s, out for {out} s");
    }
}

/// The relay is full as a slow lane asks for it. The lane's path dies and
/// comes back faster. Later, with room at the relay, it dies for good: the
/// lane asks again, and the watch goes on there.
#[test]
fn a_lane_asks_the_relay_again_after_a_full_one() {
    let mut sim = two_paths(Uplink { bps: 2e6, ..FAST }, FAST, 3);
    sim.relay_room = 0;
    sim.run(8.0);
    sim.cut = true;
    sim.run(6.5);
    sim.cut = false;
    for h in &mut sim.hosts {
        h.straight = None;
    }
    sim.run(30.0);
    assert_eq!((sim.ended(), sim.via(1)), (None, LAN));
    sim.relay_room = 1;
    sim.cut = true;
    sim.run(20.0);
    assert_eq!((sim.ended(), sim.via(1)), (None, RELAY));
}

/// A still window changes at random moments of random trouble: a frame of
/// any size, on a path that loses none, some or all, or is slow and queues,
/// for up to seconds. After it the straight path is back, or gone, and the
/// relay carries on. The last frame shows, and the watch goes on.
#[test]
fn a_still_picture_shows_its_last_update_after_any_trouble() {
    for seed in 1..=20u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut pick = |n: usize| {
            (0..4).for_each(|_| _ = dice.roll());
            (dice.roll() * n as f64) as usize
        };
        let mut sim = Sim::new(FAST, false);
        sim.run(5.0);
        sim.still = true;
        sim.run(1.0);
        for _ in 0..6 {
            let loss = [0.0, 0.1, 0.3, 1.0][pick(4)];
            let up = Uplink {
                loss,
                buffer: QUEUES[pick(3)],
                ..[FAST, link(1.0, 60, 0.0, 0)][pick(2)]
            };
            let (bytes, secs) = (
                [50, 3000, 20_000][pick(3)],
                [0.0, 0.01, 0.5, 2.5, 5.0][pick(5)],
            );
            let cut = pick(2) == 0;
            let what =
                format!("seed {seed}: {bytes} bytes, {loss} lost for {secs} s, then cut: {cut}");
            sim.hosts[0].up = up;
            let last = sim.frame_of(bytes);
            sim.flush();
            sim.run(secs);
            sim.cut = cut;
            sim.hosts[0].up = FAST;
            sim.run(16.0);
            assert_eq!(sim.ended(), None, "{what}");
            assert!(sim.last_shown() >= Some(last), "{what}");
        }
    }
}

/// A keyframe as large as Howl's H.264 encoder makes, with the share's
/// sound, goes under the relay's budget: the relay drops nothing, the
/// encoder pays the keyframe back from the frames after it, and the
/// picture goes on, also when a watcher asks for another keyframe now and
/// then. At 2.5 Mbit/s it is the largest measured at 1080p, one quality
/// above what `relay_quality` allows there: it goes past the relay's
/// burst, and what passes it some 0.3 s more. At 8 Mbit/s it is the
/// largest measured at 1440p, which fits the burst.
#[test]
fn a_large_keyframe_and_sound_through_the_relay_show() {
    for (bitrate, keyframe, longest_gap) in [
        (2_500_000, 220_000, 750 * MS),
        (8_000_000, 358_000, 250 * MS),
    ] {
        let mut sim = Sim::new(FAST, true);
        sim.set_relay_bitrate(bitrate);
        sim.keyframe = Some(keyframe);
        sim.next_sound = Some(sim.now);
        sim.run(4.0);
        assert_eq!(sim.path(1), Some(sim.server));
        let since = sim.now;
        for _ in 0..2 {
            let top = sim.hosts[0].plane.encoder.as_mut().unwrap();
            top.layers[0].keys.wanted = true;
            sim.run(4.0);
        }
        assert_eq!(sim.relay_dropped, 0, "{bitrate}");
        let rates = sim.bitrates_since(since);
        let under = rates.iter().all(|&r| r <= relay_target(bitrate));
        assert!(under, "{bitrate}: {rates:?}");
        let (shown, longest) = sim.shown_since(since);
        let fluent = shown >= 0.95 && longest <= longest_gap;
        assert!(fluent, "{bitrate}: {shown} {longest:?}");
        let events = &sim.hosts[1].plane.events;
        let ended = |e: &PlaneEvent| matches!(e, PlaneEvent::WatchEnded { .. });
        assert!(!events.iter().any(ended), "{bitrate}: {events:?}");
    }
}

/// A 4K share that a watcher must see through the relay goes at the
/// largest quality whose keyframes fit the relay's burst: 720p at
/// 2.5 Mbit/s, as larger frames of detailed text would not come through
/// in time, 1080p at the default bitrate, and more at a higher one. An
/// admin's change of the bitrate during the share restarts it at the
/// quality the new one allows.
#[test]
fn a_share_through_the_relay_goes_at_the_quality_its_bitrate_allows() {
    use crate::view::ShareQuality::{Original, P720, P1080};
    // What the plane started its encoder at: the device starts it on a
    // thread of its own, which runs at no set time in simulated time.
    let quality = |sim: &Sim| sim.hosts[0].plane.encoder.as_ref().map(|e| e.look.top);
    for (bitrate, allowed) in [
        (2_500_000, P720),
        (DEFAULT_RELAY_BITRATE, P1080),
        (8_000_000, P1080),
        (12_000_000, Original),
    ] {
        let mut sim = Sim::new(FAST, true);
        sim.set_relay_bitrate(bitrate);
        sim.hosts[0].plane.command(ToPlane::Share {
            share: Some((ShareId(1), ShareSource::Window(7))),
            shape: Shape {
                quality: Original,
                ..Shape::default()
            },
            paused: false,
            request: 2,
        });
        sim.run(1.0);
        assert_eq!(quality(&sim), Some(Original));
        sim.run(4.0);
        assert_eq!(sim.path(1), Some(sim.server));
        assert_eq!(quality(&sim), Some(allowed), "{bitrate}");
    }
    let mut sim = Sim::new(FAST, true);
    sim.set_relay_bitrate(2_500_000);
    sim.run(5.0);
    assert_eq!(quality(&sim), Some(P720));
    sim.set_relay_bitrate(8_000_000);
    sim.run(1.0);
    assert_eq!(quality(&sim), Some(P1080), "no more than the share asked");
}

/// Congestion while the picture moves cuts the estimate. When the
/// picture then stands still and the path clears, only keepalives go,
/// which measure no delay: the estimate holds, and the watch goes on.
#[test]
fn a_still_picture_after_congestion_keeps_the_watch() {
    let up = Uplink {
        bps: 400_000.0,
        ..FAST
    };
    let mut sim = Sim::new(up, false);
    sim.keyframe = Some(261_023);
    // Until the first cut, while the delay still says the path is full.
    let start = sim.now;
    let bitrate = |sim: &Sim| top_layer(&sim.hosts[0].plane).and_then(|l| l.bitrate);
    while bitrate(&sim).is_none_or(|b| b >= 7_900_000) {
        assert!(sim.now < start + Duration::from_secs(10), "no cut");
        sim.run(0.01);
    }
    sim.still = true;
    sim.hosts[0].up = FAST;
    sim.run(40.0);
    let ended = |e: &PlaneEvent| matches!(e, PlaneEvent::WatchEnded { .. });
    let events = &sim.hosts[1].plane.events;
    assert!(!events.iter().any(ended), "{events:?}");
    let End::Sharer(s) = &sim.hosts[0].plane.lanes[&LANE].end else {
        panic!("the sharer's lane")
    };
    assert!(s.target() >= FLOOR, "{}", s.target());
}

/// The path stalls for some seconds as a still picture's last update
/// goes, too short a time to lose it. That one update says little of the
/// path: the watch goes on, and at no less than half the estimate.
#[test]
fn a_still_picture_keeps_the_watch_and_its_estimate_over_a_stall() {
    let mut sim = Sim::new(FAST, false);
    sim.run(3.0);
    sim.still = true;
    sim.run(0.2);
    let before = sim.sample().expect("a lane").estimate;
    sim.cut = true;
    let last = sim.frame_of(100);
    sim.run(4.5);
    sim.cut = false;
    sim.run(40.0);
    let ended = |e: &PlaneEvent| matches!(e, PlaneEvent::WatchEnded { .. });
    let events = &sim.hosts[1].plane.events;
    assert!(!events.iter().any(ended), "{events:?}");
    let after = sim.sample().expect("a lane").estimate;
    assert!(after >= before / 2, "{before} to {after}");
    assert!(sim.last_shown() >= Some(last));
}

/// A moving picture sends all the time, so each second with no report
/// halves the estimate while the path is dead.
#[test]
fn a_moving_picture_halves_its_estimate_each_second_of_a_stall() {
    let mut sim = Sim::new(FAST, false);
    sim.run(3.0);
    let before = sim.sample().expect("a lane").estimate;
    sim.cut = true;
    sim.run(3.5);
    let after = sim.sample().expect("a lane").estimate;
    assert!(after <= before / 8, "{before} to {after}");
}

/// The path dies as a still picture's last update goes, while the user's
/// own preview keeps the encoder running. The lane that finds a path again
/// shows the update, for one keyframe.
#[test]
fn a_still_picture_shows_its_last_update_on_the_next_path() {
    let mut sim = Sim::new(FAST, false);
    sim.hosts[0].plane.command(ToPlane::Preview(true));
    sim.run(3.0);
    sim.still = true;
    sim.run(0.2);
    sim.cut = true;
    let last = sim.frame_of(100);
    let keys = sim.keys.len();
    sim.run(15.0);
    assert_eq!(sim.via(1), RELAY);
    let shown = sim.last_shown();
    assert!(shown >= Some(last), "{shown:?} of {last}");
    assert_eq!(sim.keys.len() - keys, 1);
}

/// A still picture's last update goes in one datagram, which is lost.
/// Only the next keepalive shows the watcher the gap, after the sharer's
/// resend history would have let the datagram go; the watcher shows the
/// update in the end, on both wire revs, whether it keeps the share or
/// not. The late resend leaves the round trip the sharer shows as it was.
#[test]
fn a_still_picture_shows_its_last_update_though_its_datagram_was_lost() {
    for rev in [howl_proto::WIRE_REV, 1] {
        for rewinds in [false, true] {
            let mut sim = Sim::layered(FAST, [AT_HOME; 2], 1);
            sim.rev(rev);
            sim.rewinds(rewinds);
            sim.run(3.0);
            sim.still = true;
            sim.run(0.2);
            let last = sim.frame_of(100);
            let lost: Vec<_> = sim.hosts[0].plane.sent().collect();
            assert_eq!(lost.len(), 1, "one datagram");
            sim.run(30.0);
            let shown = sim.last_shown();
            assert!(
                shown >= Some(last),
                "rev {rev} rewinds {rewinds}: {shown:?}"
            );
            let End::Sharer(s) = &sim.hosts[0].plane.lanes[&LANE].end else {
                panic!("the sharer's lane")
            };
            assert!(s.rtt() <= Some(50 * MS), "{:?}", s.rtt());
        }
    }
}

/// A still picture's last update comes while the lane's queue is full,
/// so the sharer drops it: the watcher shows the picture in the end.
#[test]
fn a_still_picture_shows_its_last_update_though_the_sharer_dropped_it() {
    let mut sim = Sim::layered(FAST, [AT_HOME; 2], 1);
    sim.run(3.0);
    sim.still = true;
    sim.run(0.2);
    let End::Sharer(s) = &mut sim.hosts[0].plane.lanes.get_mut(&LANE).unwrap().end else {
        panic!("the sharer's lane")
    };
    s.cap(1_000_000);
    sim.frame_of(60_000);
    let last = sim.frame_of(100);
    sim.run(30.0);
    let shown = sim.last_shown();
    assert!(shown >= Some(last), "{shown:?}");
}

/// Over a round trip too long for a resend, a lost packet of the share's
/// sound costs no keyframe: no picture misses it, nor a punch.
#[test]
fn a_lost_sound_packet_on_a_long_round_trip_makes_no_keyframe() {
    let far = Uplink {
        delay: 125 * MS,
        ..FAST
    };
    let mut sim = Sim::new(far, false);
    sim.hosts[1].up = far;
    sim.run(5.0);
    sim.still = true;
    sim.run(1.0);
    let End::Sharer(s) = &sim.hosts[0].plane.lanes[&LANE].end else {
        panic!("the sharer's lane")
    };
    assert!(s.rtt() >= Some(FRAME_DEADLINE), "{:?}", s.rtt());
    let keys = sim.keys.len();
    for n in 0..8 {
        let sound = |n| Ok(Item::Sound(n, vec![0x33; 320]));
        let now = sim.now;
        sim.hosts[0].plane.captured(sound(2 * n), now);
        let lost = sim.hosts[0].plane.sent().count();
        assert_eq!(lost, 1, "one datagram");
        sim.hosts[0].plane.captured(sound(2 * n + 1), now);
        sim.run(1.0);
    }
    assert_eq!(sim.keys.len(), keys);
}

/// The straight path dies while the share runs: the lane finds a path
/// through the relay, starts its estimate over there, and the watch goes
/// on.
#[test]
fn a_watch_goes_on_through_the_relay_when_the_straight_path_dies() {
    let mut sim = Sim::new(FAST, false);
    sim.run(5.0);
    assert_eq!(sim.path(0), Some(sim.hosts[1].local));
    sim.cut = true;
    sim.run(15.0);
    assert_eq!(sim.path(0), Some(sim.server));
    let since = sim.now;
    sim.run(10.0);
    let ended = |e: &PlaneEvent| matches!(e, PlaneEvent::WatchEnded { .. });
    let events = &sim.hosts[1].plane.events;
    assert!(!events.iter().any(ended), "{events:?}");
    let (shown, longest) = sim.shown_since(since);
    assert!(shown >= 0.95 && longest <= 250 * MS, "{shown} {longest:?}");
    let rates = sim.bitrates_since(since);
    assert!(
        rates.iter().all(|&r| (FLOOR..=RELAY_TARGET).contains(&r)),
        "{rates:?}"
    );
}

/// The straight path carries less than the floor of the share's one
/// layer, and loses some; the relay carries the share. The sharer moves
/// the lane to the relay before the share would stop going to the
/// watcher, and the watch goes on there.
#[test]
fn a_watch_too_slow_on_the_straight_path_goes_on_through_the_relay() {
    for buffer in QUEUES {
        let slow = Uplink {
            bps: 1e6,
            loss: 0.02,
            buffer,
            ..FAST
        };
        let mut sim = two_paths(slow, FAST, 1);
        sim.run(30.0);
        assert_eq!(sim.path(0), Some(sim.server));
        assert_eq!(sim.path(1), Some(sim.server));
        let since = sim.now;
        sim.run(10.0);
        assert_eq!(sim.ended(), None);
        let (shown, _) = sim.shown_since(since);
        assert!(shown >= 0.95, "{shown}");
        let rates = sim.bitrates_since(since);
        assert!(
            rates.iter().all(|&r| (FLOOR..=RELAY_TARGET).contains(&r)),
            "{rates:?}"
        );
    }
}

/// As above, but the server relays as many lanes as it may: the sharer
/// stops the share for the watcher after it waited for the relay, and the
/// watcher hears its path is too slow, or that the relay is full where a
/// full queue lost its path's keepalives too.
#[test]
fn a_watch_too_slow_on_the_straight_path_with_the_relay_full_ends() {
    for buffer in QUEUES {
        let slow = Uplink {
            bps: 1e6,
            loss: 0.02,
            buffer,
            ..FAST
        };
        let mut sim = two_paths(slow, FAST, 1);
        sim.relay_room = 0;
        sim.run(30.0);
        let why = sim.ended();
        assert!(
            matches!(why, Some(ShareProblem::TooSlow | ShareProblem::RelayFull)),
            "{buffer:?}: {why:?}"
        );
    }
}

/// A sim of two hosts on one network whose straight path is `straight`,
/// while their way to the server's relay is the sharer's uplink, `up`.
fn two_paths(straight: Uplink, up: Uplink, layers: usize) -> Sim {
    let mut sim = Sim::layered(up, [AT_HOME; 2], layers);
    for h in &mut sim.hosts {
        h.straight = Some(straight);
    }
    sim
}

/// The layer the watcher's lane gets now.
fn layer_on(sim: &Sim) -> Option<u8> {
    let End::Sharer(s) = &sim.hosts[0].plane.lanes.get(&LANE)?.end else {
        return None;
    };
    s.choice.on
}

/// A share of two layers (1080p, 720p) whose straight path carries
/// 1.2 Mbit/s and loses 1%: the watcher gets the 720p layer. The relay
/// carries more, so the lane moves there for good and gets 1080p.
#[test]
fn a_straight_path_slower_than_the_relay_moves_to_it_for_a_larger_layer() {
    let mut sim = two_paths(link(1.2, 20, 0.01, 5), FAST, 3);
    sim.run(8.0);
    assert_eq!(sim.via(0), LAN);
    let straight = layer_on(&sim);
    assert_eq!(straight, Some(1), "720p");
    sim.run(30.0);
    assert_eq!(sim.via(0), RELAY);
    assert_eq!(sim.via(1), RELAY);
    let relayed = layer_on(&sim);
    assert!(relayed < straight, "{relayed:?} against {straight:?}");
    let ended = |e: &PlaneEvent| matches!(e, PlaneEvent::WatchEnded { .. });
    assert!(!sim.hosts[1].plane.events.iter().any(ended));
}

/// The straight path carries less than the relay may, but the way to the
/// relay carries less still: 1.5 against 1 Mbit/s for a share of multiple
/// layers, 2 against 1.2 for one, whose floor is 1.5 Mbit/s. The lane
/// tries the relay once, gives it back, and stays on the straight path.
#[test]
fn a_relay_that_carries_less_is_given_back_and_not_tried_again() {
    for (layers, straight, relay) in [(3, 1.5, 1.0), (1, 2.0, 1.2)] {
        let (straight, relay) = (link(straight, 20, 0.0, 0), link(relay, 20, 0.0, 0));
        let mut sim = two_paths(straight, relay, layers);
        sim.run(120.0);
        assert_eq!(sim.asked.len(), 1, "{layers}: {:?}", sim.asked);
        assert_eq!(sim.unrelayed.len(), 1, "{layers}");
        assert_eq!(sim.via(0), LAN, "{layers}");
        let ended = |e: &PlaneEvent| matches!(e, PlaneEvent::WatchEnded { .. });
        assert!(!sim.hosts[1].plane.events.iter().any(ended), "{layers}");
    }
}

/// The straight path stays slow for 5 min, the relay carries more:
/// each time the lane tries the straight path again, it waits twice as
/// long on the relay before the next, not every 30 s.
#[test]
fn a_straight_path_that_stays_bad_is_tried_again_ever_more_rarely() {
    for (layers, straight_mbps) in [(3, 1.2), (1, 1.0)] {
        let mut sim = two_paths(link(straight_mbps, 20, 0.01, 5), FAST, layers);
        sim.run(300.0);
        let start = sim.start;
        let at = |t: &Instant| (*t - start).as_secs_f64().round();
        let asked: Vec<_> = sim.asked.iter().map(at).collect();
        let back: Vec<_> = sim.unrelayed.iter().map(at).collect();
        let got = format!("{layers}: asked {asked:?} back {back:?}");
        // Each stay on the relay, from the ask to the return.
        let stays: Vec<f64> = (asked.iter().zip(&back)).map(|(a, b)| b - a).collect();
        assert!((2..=3).contains(&back.len()), "{got}");
        for pair in stays.windows(2) {
            assert!(pair[1] >= 1.7 * pair[0], "{got}");
        }
        let relayed = sim.trace.iter().filter(|s| s.relayed).count();
        assert!(relayed * 4 >= sim.trace.len() * 3, "{got}");
        let ended = |e: &PlaneEvent| matches!(e, PlaneEvent::WatchEnded { .. });
        assert!(!sim.hosts[1].plane.events.iter().any(ended), "{got}");
    }
}

/// The server relays nothing, so a slow straight path never tries it.
#[test]
fn a_slow_straight_path_tries_no_relay_the_server_does_not_run() {
    let mut sim = two_paths(link(1.2, 20, 0.01, 5), FAST, 3);
    sim.relay_room = 0;
    for h in &mut sim.hosts {
        h.plane.set_relay(DEFAULT_RELAY_BITRATE, 0);
    }
    sim.run(120.0);
    assert_eq!(sim.asked, []);
    assert_eq!(sim.via(0), LAN);
    let ended = |e: &PlaneEvent| matches!(e, PlaneEvent::WatchEnded { .. });
    assert!(!sim.hosts[1].plane.events.iter().any(ended));
}

/// The relay opens no path to the watcher, so each trial fails: the sharer
/// stays straight, tries ever more rarely, and the watch goes on.
#[test]
fn a_relay_that_never_opens_is_tried_ever_more_rarely() {
    let mut sim = two_paths(link(1.2, 20, 0.01, 5), FAST, 3);
    sim.relay_shut = true;
    sim.run(300.0);
    let start = sim.start;
    let at = |t: &Instant| (*t - start).as_secs_f64().round();
    let asked: Vec<_> = sim.asked.iter().map(at).collect();
    let back: Vec<_> = sim.unrelayed.iter().map(at).collect();
    let got = format!("asked {asked:?} back {back:?}");
    assert!((3..=4).contains(&asked.len()), "{got}");
    assert_eq!(back.len(), asked.len(), "{got}");
    // Each gap holds the 5 s the ask waits as well as the doubled wait.
    let gaps: Vec<f64> = asked.windows(2).map(|p| p[1] - p[0]).collect();
    assert!(gaps[0] >= 35.0, "{got}");
    for pair in gaps.windows(2) {
        assert!(pair[1] >= 1.5 * pair[0], "{got}");
    }
    assert_eq!(sim.via(0), LAN, "{got}");
    assert!(sim.trace.iter().all(|s| !s.relayed), "{got}");
    let ended = |e: &PlaneEvent| matches!(e, PlaneEvent::WatchEnded { .. });
    assert!(!sim.hosts[1].plane.events.iter().any(ended), "{got}");
}

/// A straight path that carries what the relay may, or more, keeps the
/// lane: it never asks for the relay.
#[test]
fn a_straight_path_as_fast_as_the_relay_never_asks_for_it() {
    let relay = f64::from(DEFAULT_RELAY_BITRATE) / 1e6;
    for layers in [3, 1] {
        for mbps in [relay, 2.0 * relay] {
            let mut sim = two_paths(link(mbps, 20, 0.01, 5), FAST, layers);
            sim.run(120.0);
            assert_eq!(sim.asked, [], "{layers} {mbps}");
            assert_eq!(sim.via(0), LAN, "{layers} {mbps}");
        }
    }
}

/// A straight path with room shows no more than the share fills, and a
/// picture that stands still fills none: whatever the relay may carry, no
/// lane asks for it over a good path.
#[test]
fn a_still_share_on_a_good_path_never_asks_for_a_fast_relay() {
    use crate::view::ShareQuality::{Original, P1080};
    for (bitrate, quality) in [(10_000_000, P1080), (15_000_000, Original)] {
        for layers in [3, 1] {
            let mut sim = two_paths(FAST, FAST, layers);
            sim.set_relay_bitrate(bitrate);
            sim.hosts[0].plane.command(ToPlane::Share {
                share: Some((ShareId(1), ShareSource::Window(7))),
                shape: Shape {
                    quality,
                    ..Shape::default()
                },
                paused: false,
                request: 2,
            });
            sim.still = true;
            sim.run(60.0);
            assert_eq!(sim.asked, [], "{bitrate} {layers}");
            assert_eq!(sim.via(0), LAN, "{bitrate} {layers}");
        }
    }
}

/// Windows wakes a timer on its 64 Hz tick: a sleep of 1-3 ms took
/// 12-16 ms on a Windows 11 PC.
const WINDOWS_TIMER: Duration = Duration::from_micros(15_625);

/// The ceiling of the top layer, 1080p at 60 frames a second.
const TOP_CEILING: f64 = 8_000_000.0;

/// What a watcher got from a stretch of a run.
#[derive(Debug)]
struct Got {
    /// The mean bitrate of the layer it got, and the least.
    mean: f64,
    least: u32,
    /// The share of the time it got the top layer.
    top: f64,
    /// The least estimate.
    low: u32,
    /// The share of the frames made that it showed, and the longest gap.
    shown: f64,
    gap: Duration,
    /// The keyframes made, and the frames.
    keys: u32,
    frames: u32,
    /// The longest time with no keyframe made.
    key_gap: Duration,
    /// How soon after the last phase began it got the top layer at 90 %
    /// of its ceiling again.
    back: Option<Duration>,
    ended: Option<ShareProblem>,
}

/// A path of `mbps` whose each way takes `ms`, loses `loss` and jitters
/// by up to `jitter` ms.
fn link(mbps: f64, ms: u64, loss: f64, jitter: u64) -> Uplink {
    Uplink {
        bps: mbps * 1e6,
        delay: Duration::from_millis(ms),
        loss,
        buffer: Duration::from_millis(300),
        jitter: Duration::from_millis(jitter),
    }
}

/// One stretch of a run: how long, the sharer's uplink, and what the
/// watcher's loses.
type Phase = (f64, Uplink, f64);

fn steady(up: Uplink, secs: f64) -> Vec<Phase> {
    vec![(secs, up, up.loss)]
}

/// `up`, then `low` Mbit/s for `secs`, then `up` again.
fn dip(up: Uplink, low: f64, secs: f64) -> Vec<Phase> {
    let low = Uplink {
        bps: low * 1e6,
        ..up
    };
    vec![
        (5.0, up, up.loss),
        (secs, low, up.loss),
        (20.0, up, up.loss),
    ]
}

/// How a run goes besides its phases.
#[derive(Clone, Copy, Default)]
struct Run {
    /// How many layers the sharer's device encodes.
    layers: usize,
    /// The plane's timers wake as late as Windows wakes them.
    windows: bool,
    /// The watcher asks for a keyframe this often.
    asks: Option<Duration>,
    /// As `Sim::keyframe`.
    keyframe: Option<usize>,
    /// The watcher keeps the share to go back in, as in an app.
    rewinds: bool,
}

/// Two hosts on one network run `phases` after 10 s on the first, and
/// say what the watcher got from then on.
fn run(how: Run, phases: &[Phase]) -> Got {
    let mut sim = Sim::layered(phases[0].1, [AT_HOME; 2], how.layers);
    sim.hosts[1].up = Uplink {
        bps: 1e9,
        buffer: Duration::from_secs(1),
        ..phases[0].1
    };
    sim.hosts[1].up.loss = phases[0].2;
    sim.timer = how.windows.then_some(WINDOWS_TIMER);
    sim.keyframe = how.keyframe;
    sim.rewinds(how.rewinds);
    sim.run(10.0);
    let (since, made, keys) = (sim.now, sim.made, sim.keys.len());
    for &(secs, up, loss) in phases {
        (sim.hosts[0].up, sim.hosts[1].up.loss) = (up, loss);
        let end = sim.now + Duration::from_secs_f64(secs);
        while sim.now < end {
            let step = how.asks.unwrap_or(end - sim.now).min(end - sim.now);
            sim.run(step.as_secs_f64());
            if how.asks.is_some()
                && let Some(l) = sim.hosts[1].plane.lanes.get_mut(&LANE)
                && let End::Watcher(watch) = &mut l.end
            {
                watch.need_key = true;
            }
        }
    }
    let last = sim.now - Duration::from_secs_f64(phases[phases.len() - 1].0);
    let trace: Vec<_> = sim.trace.iter().filter(|s| s.at >= since).collect();
    let n = trace.len().max(1) as f64;
    let (shown, gap) = sim.shown_since(since);
    let made_keys = sim.keys[keys..].iter().copied();
    let edges: Vec<_> = [since]
        .into_iter()
        .chain(made_keys)
        .chain([sim.now])
        .collect();
    Got {
        mean: trace.iter().map(|s| f64::from(s.bitrate)).sum::<f64>() / n,
        least: trace.iter().map(|s| s.bitrate).min().unwrap_or(0),
        top: trace.iter().filter(|s| s.on == Some(0)).count() as f64 / n,
        low: trace.iter().map(|s| s.estimate).min().unwrap_or(0),
        shown,
        gap,
        keys: (sim.keys.len() - keys) as u32,
        frames: sim.made - made,
        key_gap: edges
            .windows(2)
            .map(|w| w[1] - w[0])
            .max()
            .unwrap_or_default(),
        back: (trace.iter())
            .find(|s| s.at >= last && s.on == Some(0) && f64::from(s.bitrate) >= 0.9 * TOP_CEILING)
            .map(|s| s.at - last),
        ended: (sim.hosts[1].plane.events.iter()).find_map(|e| match e {
            PlaneEvent::WatchEnded { problem, .. } => Some(*problem),
            _ => None,
        }),
    }
}

/// Through random loss and jitter on a path with room, the watcher gets
/// the top layer at its ceiling, less the keyframes the encoder pays back,
/// and sees every frame.
#[test]
fn a_path_with_room_holds_the_top_layer_at_its_ceiling() {
    for layers in [3, 1] {
        let how = Run {
            layers,
            ..Run::default()
        };
        let got = run(how, &steady(link(20.0, 30, 0.01, 10), 20.0));
        assert!(got.top == 1.0 && got.mean >= 0.95 * TOP_CEILING, "{got:?}");
        assert!(got.shown >= 0.99, "{got:?}");
    }
}

/// A watcher that asks for a keyframe every 10 s gets large keyframes
/// that go past the path's rate for a moment: the estimate takes them as
/// no sign of a full path, and the top layer holds.
#[test]
fn keyframes_asked_every_10_s_do_not_lower_the_rate() {
    for layers in [3, 1] {
        let how = Run {
            layers,
            asks: Some(Duration::from_secs(10)),
            keyframe: Some(300_000),
            ..Run::default()
        };
        let got = run(how, &steady(link(20.0, 30, 0.01, 10), 40.0));
        assert!(got.keys >= 3, "{got:?}");
        assert!(got.ended.is_none() && got.top == 1.0, "{got:?}");
        assert!(got.mean >= 0.9 * TOP_CEILING, "{got:?}");
    }
}

/// A sharer makes only the keyframes its watcher asks for: one that keeps
/// nothing to go back in needs none after its first. One that keeps the
/// share to go back in asks for one `KEY_LATE` after `KEY_EVERY` of frames since its newest.
#[test]
fn a_sharer_makes_only_the_keyframes_its_watcher_asks_for() {
    for rewinds in [false, true] {
        let how = Run {
            layers: 1,
            rewinds,
            ..Run::default()
        };
        let got = run(how, &steady(link(20.0, 30, 0.0, 0), 30.0));
        if rewinds {
            assert!(got.key_gap <= KEY_EVERY + KEY_LATE + 200 * MS, "{got:?}");
        } else {
            assert_eq!(got.keys, 0, "{got:?}");
        }
        assert!(got.shown >= 0.99, "{got:?}");
    }
}

/// A watcher that seeks 20 s back sees each frame and hears each packet
/// 20 s after it came, the two in step, and as they come once live again.
#[test]
fn a_seek_moves_the_picture_and_the_sound_together() {
    let mut sim = Sim::new(FAST, false);
    sim.rewinds(true);
    sim.next_sound = Some(sim.now);
    sim.run(30.0);
    for back in [20, 0] {
        let (now, plane) = (sim.now, &mut sim.hosts[1].plane);
        let Some(End::Watcher(watch)) = plane.lanes.get_mut(&LANE).map(|l| &mut l.end) else {
            panic!("the watcher's lane")
        };
        assert!(watch.reach(now) >= 29, "{}", watch.reach(now));
        watch.transport(Transport::To(back), now, &mut plane.heard);
        sim.run(0.5);
        let (since, heard) = (sim.now, sim.hosts[1].plane.heard.len());
        sim.run(1.0);
        let (shown, _) = sim.shown_since(since);
        assert!((0.97..=1.03).contains(&shown), "{shown}");
        let heard = &sim.hosts[1].plane.heard[heard..];
        assert!((49..=51).contains(&heard.len()), "{}", heard.len());
        let last = u32::from_be_bytes(heard.last().unwrap().packet[..4].try_into().unwrap());
        let behind = |n: u32| f64::from(sim.number - n) / 60.0 - f64::from(back);
        let (picture, sound) = (behind(sim.last_shown().unwrap()), behind(last));
        assert!((0.0..0.1).contains(&picture), "{back} s: {picture}");
        assert!((picture - sound).abs() < 0.05, "{picture} {sound}");
    }
}

/// The app of a watcher closes its window for 30 s. The sound goes on
/// whole and the watch never ends. A sharer that can send no picture stops
/// its encoder's layers, and an older one sends the smallest, which no one
/// decodes. The picture comes back at once, in the layer the user chose.
#[test]
fn a_watch_with_no_window_keeps_its_sound_and_its_picture_comes_back() {
    for rev in [howl_proto::WIRE_REV, howl_proto::NO_PICTURE_REV - 1] {
        let up = Uplink { loss: 0.01, ..FAST };
        let mut sim = Sim::layered(up, [AT_HOME; 2], 3);
        sim.rev(rev);
        sim.rewinds(true);
        sim.hosts[1].plane.command(ToPlane::Layer(Some(0)));
        sim.next_sound = Some(sim.now);
        sim.run(5.0);
        assert_eq!(layer_on(&sim), Some(0));

        sim.hosts[1].plane.command(ToPlane::Picture(false));
        sim.run(0.5);
        let (since, made, keys) = (sim.now, sim.made, sim.keys.len());
        sim.hosts[1].plane.heard.clear();
        for h in &mut sim.hosts {
            h.plane.events.clear();
        }
        sim.run(30.0);
        assert_eq!(sim.shown_since(since).0, 0.0, "rev {rev}: no picture");
        let heard = sim.hosts[1].plane.heard.len();
        assert!(heard >= 1450, "rev {rev}: {heard} of 1500 packets");
        for h in &sim.hosts {
            let kept = |e: &PlaneEvent| matches!(e, PlaneEvent::Offer { .. });
            assert!(h.plane.events.iter().all(kept), "{:?}", h.plane.events);
        }
        if rev >= howl_proto::NO_PICTURE_REV {
            assert_eq!(sim.made, made, "the encoder rests");
            assert_eq!(layer_on(&sim), None);
        } else {
            assert_eq!(layer_on(&sim), Some(1), "720p, the smallest");
        }
        assert_eq!(sim.keys.len(), keys, "rev {rev}: no keyframe");

        let since = sim.now;
        sim.hosts[1].plane.command(ToPlane::Picture(true));
        sim.run(0.3);
        let first = sim.shown.iter().find(|(at, _)| *at >= since);
        let wait = first.expect("the picture").0 - since;
        assert!(wait <= 250 * MS, "rev {rev}: {wait:?}");
        assert_eq!(layer_on(&sim), Some(0));
        let since = sim.now;
        sim.run(5.0);
        let (shown, longest) = sim.shown_since(since);
        assert!(shown >= 0.95 && longest <= 600 * MS, "{shown} {longest:?}");
    }
}

/// A dip to 2 Mbit/s for 1.5 s cuts the estimate; once the dip passes,
/// the top layer comes back within seconds.
#[test]
fn the_top_layer_comes_back_soon_after_a_short_dip() {
    for layers in [3, 1] {
        let how = Run {
            layers,
            ..Run::default()
        };
        let got = run(how, &dip(link(20.0, 30, 0.01, 10), 2.0, 1.5));
        assert!(
            got.back.is_some_and(|b| b <= Duration::from_secs(6)),
            "{got:?}"
        );
    }
}

/// A dip to 0.5 Mbit/s for 4 s takes a share of one layer under its
/// floor for some seconds: the watch goes on, and the top layer comes
/// back.
#[test]
fn a_watch_goes_on_through_a_deep_dip_of_seconds() {
    let how = Run {
        layers: 1,
        ..Run::default()
    };
    let got = run(how, &dip(link(20.0, 30, 0.01, 10), 0.5, 4.0));
    assert_eq!(got.ended, None, "{got:?}");
    assert!(
        got.back.is_some_and(|b| b <= Duration::from_secs(15)),
        "{got:?}"
    );
}

/// The pacer's timer wakes as late as Windows wakes it. The pacer sends
/// what it owes at once, so the share keeps up with the estimate: no
/// frame is dropped, and no keyframe made up for one.
#[test]
fn a_pacer_whose_timer_wakes_late_keeps_up() {
    for layers in [3, 1] {
        let how = Run {
            layers,
            windows: true,
            ..Run::default()
        };
        let got = run(how, &steady(link(5.0, 20, 0.0, 0), 20.0));
        assert!(got.shown >= 0.99 && got.keys <= 2, "{got:?}");
    }
}

/// On a 120 ms round trip with 1 % loss, each resend comes before the
/// watcher gives its frame up, so frames show and no keyframe is needed.
#[test]
fn resends_save_frames_on_a_long_round_trip() {
    let how = Run {
        layers: 3,
        ..Run::default()
    };
    let got = run(how, &steady(link(20.0, 60, 0.01, 10), 20.0));
    assert!(got.shown >= 0.95 && got.keys <= 2, "{got:?}");
}

/// Prints what a watcher gets on each of some common paths, for each kind
/// of device and timer. `RATE_ONLY` picks the rows whose label has it.
#[test]
#[ignore = "prints the rate table"]
fn rate_table() {
    let only = std::env::var("RATE_ONLY").unwrap_or_default();
    let outage = |up: Uplink, secs: f64| {
        let lost = Uplink { loss: 1.0, ..up };
        vec![(5.0, up, up.loss), (secs, lost, 1.0), (20.0, up, up.loss)]
    };
    let bursts = |up: Uplink| {
        let bad = Uplink { loss: 0.2, ..up };
        let mut p = Vec::new();
        for _ in 0..4 {
            p.extend([(10.0, up, up.loss), (2.0, bad, 0.2)]);
        }
        p.push((20.0, up, up.loss));
        p
    };
    let queues = |mbps, secs| Uplink {
        buffer: Duration::from_secs_f64(secs),
        ..link(mbps, 20, 0.0, 5)
    };
    let w = link(20.0, 30, 0.01, 10);
    let rows: Vec<(&str, Vec<Phase>)> = vec![
        ("20M 30ms 1% j10", steady(w, 50.0)),
        ("50M 40ms 2% j20", steady(link(50.0, 40, 0.02, 20), 50.0)),
        ("10M 30ms 1% j10", steady(link(10.0, 30, 0.01, 10), 50.0)),
        ("10M 30ms 0% j0", steady(link(10.0, 30, 0.0, 0), 50.0)),
        ("5M 20ms 0% j0", steady(link(5.0, 20, 0.0, 0), 50.0)),
        ("5M 20ms 1% j5", steady(link(5.0, 20, 0.01, 5), 50.0)),
        ("2.5M 1s queue", steady(queues(2.5, 1.0), 50.0)),
        ("1.2M 2s queue", steady(queues(1.2, 2.0), 50.0)),
        ("20M 60ms 1% j10", steady(link(20.0, 60, 0.01, 10), 50.0)),
        ("20M 90ms 1% j10", steady(link(20.0, 90, 0.01, 10), 50.0)),
        ("dip 2M 1.5s", dip(w, 2.0, 1.5)),
        ("dip 0.5M 4s", dip(w, 0.5, 4.0)),
        ("outage 3s", outage(w, 3.0)),
        ("20% loss 2s x4", bursts(w)),
    ];
    // A straight path and the way to the relay, each 'NM L%': N Mbit/s
    // with L% loss, and how long it runs.
    let two: [(&str, Uplink, Uplink, f64); 4] = [
        ("1M 1% | relay free", link(1.0, 20, 0.01, 5), FAST, 300.0),
        (
            "1.5M | relay 1M",
            link(1.5, 20, 0.0, 0),
            link(1.0, 20, 0.0, 0),
            120.0,
        ),
        (
            "2M | relay 1.2M",
            link(2.0, 20, 0.0, 0),
            link(1.2, 20, 0.0, 0),
            120.0,
        ),
        ("5M 1% | relay free", link(5.0, 20, 0.01, 5), FAST, 120.0),
    ];
    for layers in [3, 1] {
        for (name, straight, up, secs) in two {
            let label = format!("{layers}L {name:20}");
            if !label.contains(&only) {
                continue;
            }
            let mut sim = two_paths(straight, up, layers);
            sim.run(secs);
            let start = sim.start;
            let at = |t: &Instant| (*t - start).as_secs_f64().round();
            let asked: Vec<_> = sim.asked.iter().map(at).collect();
            let back: Vec<_> = sim.unrelayed.iter().map(at).collect();
            let since = start + Duration::from_secs(10);
            let trace: Vec<_> = sim.trace.iter().filter(|s| s.at >= since).collect();
            let n = trace.len().max(1) as f64;
            let mean = trace.iter().map(|s| f64::from(s.bitrate)).sum::<f64>() / n;
            let relayed = trace.iter().filter(|s| s.relayed).count() as f64 / n;
            let layer = |l: u8| trace.iter().filter(|s| s.on == Some(l)).count() as f64 / n;
            let (shown, gap, gap_at) = sim.gaps_since(since);
            let gap_at = (gap_at - start).as_secs_f64();
            let ended = (sim.hosts[1].plane.events.iter()).find_map(|e| match e {
                PlaneEvent::WatchEnded { problem, .. } => Some(*problem),
                _ => None,
            });
            println!(
                "{label} {secs:>3.0}s | mean {:>5.2}M relay {:>4.0}% orig/1080/720 {:>3.0}/{:>3.0}/{:>3.0}% shown {:>4.0}% gap {:>4}ms at {gap_at:.0}s ended {ended:?} | asked {asked:?} back {back:?}",
                mean / 1e6,
                relayed * 100.0,
                layer(0) * 100.0,
                layer(1) * 100.0,
                layer(2) * 100.0,
                shown * 100.0,
                gap.as_millis(),
            );
        }
    }
    for layers in [3, 1] {
        for (name, phases) in &rows {
            for windows in [false, true] {
                let label = format!(
                    "{layers}L {name:16} {}",
                    if windows { "win" } else { "   " }
                );
                if !label.contains(&only) {
                    continue;
                }
                let g = run(
                    Run {
                        layers,
                        windows,
                        ..Run::default()
                    },
                    phases,
                );
                println!(
                    "{label} | mean {:>5.2}M least {:>5.2}M top {:>4.0}% low-est {:>5.2}M shown {:>4.0}% gap {:>4}ms keys {:>3}/{} back {} ended {:?}",
                    g.mean / 1e6,
                    f64::from(g.least) / 1e6,
                    g.top * 100.0,
                    f64::from(g.low) / 1e6,
                    g.shown * 100.0,
                    g.gap.as_millis(),
                    g.keys,
                    g.frames,
                    g.back
                        .map_or("never".into(), |b| format!("{:.1}s", b.as_secs_f64())),
                    g.ended,
                );
            }
        }
    }
}

/// With all that the server knows of a lane, none of the share on the wire
/// opens, straight or through the relay: only the packets that find and
/// keep the path. On a lane with an older end the server's keys open all,
/// and the share shows as before.
#[test]
fn the_servers_keys_open_only_the_path_packets() {
    for (rev, nat) in [
        (E2E_REV, false),
        (E2E_REV, true),
        (E2E_REV - 1, false),
        (E2E_REV - 1, true),
    ] {
        let mut sim = Sim::new(FAST, nat);
        sim.rev(rev);
        sim.next_sound = Some(sim.now);
        sim.tap = Some(Tap {
            openers: sim.setup.path_openers(),
            opened: Vec::new(),
            shut: 0,
        });
        sim.run(4.0);
        assert!(sim.shown.len() > 60, "{rev} {nat}: the picture shows");
        assert_eq!(sim.via(0), if nat { RELAY } else { LAN });
        let tap = sim.tap.unwrap();
        let of_path = |plain: &Vec<u8>| {
            matches!(
                Packet::parse(plain),
                Some(Packet::Punch(_) | Packet::Answer(_) | Packet::Path(_) | Packet::Upgrade)
            )
        };
        let content = tap.opened.iter().filter(|p| !of_path(p)).count();
        assert!(tap.opened.len() > content, "{rev} {nat}: the path's");
        if rev >= E2E_REV {
            assert_eq!(content, 0, "{nat}");
            assert!(tap.shut > 500, "{nat}: {}", tap.shut);
        } else {
            assert!(content > 500, "{nat}: {content}");
            assert_eq!(tap.shut, 0, "{nat}");
        }
    }
}

/// The first picture comes later than on an older lane by no more than the
/// sharer's answer takes, however fast the encoder starts: 200 ms is a
/// far server between two hosts on one network, and a lane whose answer
/// takes seconds stays open for it.
#[test]
fn the_first_picture_waits_for_no_more_than_the_answer() {
    for encoder in [0, 60, 150, 300] {
        let first = |rev, signal| {
            let up = Uplink { delay: MS, ..FAST };
            Sim::new(up, false).first_picture(rev, signal, encoder * MS)
        };
        let old = first(E2E_REV - 1, Duration::ZERO);
        for signal in [0, 20, 50, 100, 200, 10_000] {
            let new = first(E2E_REV, signal * MS);
            let limit = old + signal * MS + FRAME;
            assert!(new <= limit, "{encoder} {signal}: {new:?}, {old:?}");
        }
    }
}
