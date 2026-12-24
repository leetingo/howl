//! The one task that relays voice datagrams, and the datagrams of the
//! lanes the server relays: one UDP port carries both, told apart by id.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use howl_proto::probe;
use howl_proto::{
    ChannelId, KEEPALIVE_INTERVAL, LaneId, LaneSetup, MAX_DATAGRAM, MIN_VOICE_FRAME, Opener,
    Sealer, VoiceId, VoiceQuality, VoiceSetup, VoiceState, datagram_id, downlink, parse_uplink,
};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::pace::Bucket;
use crate::relay::Lanes;

/// How long voice goes to an address after the last datagram from it. A
/// client sends one at least every `KEEPALIVE_INTERVAL` after its last
/// send, so with two in a row lost the third comes after three intervals,
/// plus its timer's lateness and the path's jitter: the fourth interval
/// covers those. Past it, the client's NAT may have given the port to
/// another host.
const ADDRESS_LIFE: Duration = KEEPALIVE_INTERVAL.saturating_mul(4);

/// The most voice the relay passes on for one session, which every
/// listener multiplies: twice the most a client in its channel sends, as on
/// a link that loses voice it sends each frame twice. That most is one
/// datagram per `MIN_VOICE_FRAME`, and in any second at most
/// `peak_bytes_per_sec` of its channel's quality, with the 32 bytes of
/// header, frame number and tag on each datagram.
const DATAGRAMS_PER_SEC: u64 = 2 * (1_000_000_000 / MIN_VOICE_FRAME.as_nanos() as u64);

/// Measured with libopus at the client's settings on tones up to 15 kHz,
/// noise, a sweep and speech; an 8 kHz tone was the largest at each one.
const fn peak_bytes_per_sec(quality: VoiceQuality) -> u64 {
    match quality {
        VoiceQuality::Standard => 6_234,
        VoiceQuality::High => 8_443,
        VoiceQuality::Highest => 10_590,
    }
}
const _: () = assert!(
    VoiceQuality::Standard.bitrate() == 32_000
        && VoiceQuality::High.bitrate() == 48_000
        && VoiceQuality::Highest.bitrate() == 64_000
        && MIN_VOICE_FRAME.as_millis() == 20,
    "peak_bytes_per_sec was measured at these bitrates in 20 ms frames"
);
/// What a session that was quiet may spend at once. After a stall, the
/// client's queues send up to 48 datagrams together, 960 ms of voice,
/// which take at most 0.71 s of it at each quality's largest packet
/// measured: 145, 218 and 273 bytes. A path that holds more than about
/// 1.3 s of voice and then delivers it at once loses the newest datagrams
/// past the burst; the next ones pass again.
const BURST: Duration = Duration::from_secs(1);

pub enum ToVoice {
    /// A session and the IP address of its link.
    Add(VoiceSetup, IpAddr, Place),
    Place(VoiceId, Place),
    Remove(VoiceId),
    /// Relays a lane between the sessions of its sharer and its watcher,
    /// from the IPs of their links.
    Relay(LaneSetup, [VoiceId; 2]),
    Unrelay(LaneId),
    /// Each channel's voice quality and each relayed lane's bound, as the
    /// server starts and after an admin changes either.
    Settings {
        quality: HashMap<ChannelId, VoiceQuality>,
        relay_bitrate: u32,
    },
}

/// What decides where a session's voice goes and what it hears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub channel: ChannelId,
    pub state: VoiceState,
    /// An admin muted the user for everyone.
    pub silenced: bool,
}

impl Place {
    pub fn new(channel: ChannelId, silenced: bool) -> Self {
        Self {
            channel,
            state: VoiceState::default(),
            silenced,
        }
    }

    /// Whether the relay passes on the session's voice.
    fn speaks(self) -> bool {
        !self.state.muted && !self.silenced && !self.state.off
    }

    /// Whether the session gets its channel's voice.
    fn hears(self) -> bool {
        !self.state.deafened && !self.state.off
    }
}

struct Peer {
    open: Opener,
    seal: Sealer,
    /// Voice comes only from the link's address. A client that could send
    /// from any address could make the server send everyone's voice to a
    /// third party.
    ip: IpAddr,
    /// Where the newest authentic datagram came from, and until when voice
    /// goes there. An older one may come late from a port the client has
    /// left.
    addr: Option<(SocketAddr, Instant)>,
    place: Place,
    budget: Bucket,
}

/// What a datagram of `bytes` costs in a channel of `quality`: the larger
/// of its shares of the two rates.
fn cost(bytes: usize, quality: VoiceQuality) -> Duration {
    const NANOS: u64 = 1_000_000_000;
    let per_sec = 2 * peak_bytes_per_sec(quality);
    let nanos = (NANOS / DATAGRAMS_PER_SEC).max(bytes as u64 * NANOS / per_sec);
    Duration::from_nanos(nanos)
}

/// The relay's rules without the socket, so tests can drive them.
pub struct Relay {
    changes: mpsc::UnboundedReceiver<ToVoice>,
    peers: HashMap<VoiceId, Peer>,
    /// For each channel, the sessions in it that hear it, in no order:
    /// the recipients of its voice, kept ready so that a datagram finds
    /// them at once.
    listeners: HashMap<ChannelId, Vec<VoiceId>>,
    /// Each channel's; the default for one it lacks.
    quality: HashMap<ChannelId, VoiceQuality>,
    lanes: Lanes,
    /// Reused by every datagram, so relaying allocates nothing.
    plain: Vec<u8>,
    sealed: Vec<u8>,
}

impl Relay {
    pub fn new(changes: mpsc::UnboundedReceiver<ToVoice>) -> Self {
        Self {
            changes,
            peers: HashMap::new(),
            listeners: HashMap::new(),
            quality: HashMap::new(),
            lanes: Lanes::default(),
            plain: Vec::with_capacity(MAX_DATAGRAM),
            sealed: Vec::with_capacity(MAX_DATAGRAM),
        }
    }

    /// Applies the next change; false once the hub is gone.
    async fn next_change(&mut self) -> bool {
        let Some(change) = self.changes.recv().await else {
            return false;
        };
        self.update(change);
        true
    }

    fn update(&mut self, change: ToVoice) {
        match change {
            ToVoice::Add(s, ip, place) => {
                let peer = Peer {
                    open: Opener::new(&s.c2s),
                    seal: Sealer::new(s.id, &s.s2c),
                    ip: ip.to_canonical(),
                    addr: None,
                    place,
                    budget: Bucket::new(BURST),
                };
                self.peers.insert(s.id, peer);
                self.listen(s.id, place);
            }
            ToVoice::Place(id, place) => {
                if let Some(peer) = self.peers.get_mut(&id) {
                    let old = std::mem::replace(&mut peer.place, place);
                    let hears = |p: Place| (p.channel, p.hears());
                    if hears(old) != hears(place) {
                        self.unlisten(id, old);
                        self.listen(id, place);
                    }
                }
            }
            ToVoice::Remove(id) => {
                if let Some(peer) = self.peers.remove(&id) {
                    self.unlisten(id, peer.place);
                }
            }
            ToVoice::Relay(setup, ends) => {
                let ip = |id| self.peers.get(&id).map(|p: &Peer| p.ip);
                if let [Some(sharer), Some(watcher)] = ends.map(ip) {
                    self.lanes.open(&setup, [sharer, watcher]);
                }
            }
            ToVoice::Unrelay(id) => self.lanes.close(id),
            ToVoice::Settings {
                quality,
                relay_bitrate,
            } => {
                self.quality = quality;
                self.lanes.bitrate = relay_bitrate;
            }
        }
    }

    fn listen(&mut self, id: VoiceId, place: Place) {
        if place.hears() {
            self.listeners.entry(place.channel).or_default().push(id);
        }
    }

    fn unlisten(&mut self, id: VoiceId, place: Place) {
        let Some(listeners) = self.listeners.get_mut(&place.channel) else {
            return;
        };
        if place.hears()
            && let Some(at) = listeners.iter().position(|l| *l == id)
        {
            listeners.swap_remove(at);
        }
        if listeners.is_empty() {
            self.listeners.remove(&place.channel);
        }
    }

    /// Takes one datagram that came at `now`, which it decrypts in place,
    /// and passes each datagram to send for it to `send`.
    pub fn receive(
        &mut self,
        now: Instant,
        from: SocketAddr,
        datagram: &mut [u8],
        mut send: impl FnMut(SocketAddr, &[u8]),
    ) {
        // The hub queues each change before it tells anyone of it, so a
        // datagram sent after the client heard of a move or a new session
        // finds it here, wherever the select stood when the change came.
        while let Ok(change) = self.changes.try_recv() {
            self.update(change);
        }
        // Id 0 is no session's and no lane's, so a probe moves no address.
        if let Some(answer) = probe::answer(datagram, from) {
            send(from, &answer);
            return;
        }
        if self.lanes.receive(now, from, datagram, &mut send) {
            return;
        }
        let Some(speaker) = datagram_id(datagram) else {
            return;
        };
        let Some(peer) = self.peers.get_mut(&speaker) else {
            return;
        };
        if from.ip().to_canonical() != peer.ip {
            return;
        }
        let bytes = datagram.len();
        let Some((plain, newest)) = peer.open.open_in_place(datagram) else {
            return;
        };
        if newest {
            peer.addr = Some((from, now + ADDRESS_LIFE));
        }
        // The server holds a muted user to it, so the state everyone sees is
        // true whatever the client does.
        if !peer.place.speaks() {
            return;
        }
        let channel = peer.place.channel;
        let Some((frame, voice)) = parse_uplink(plain) else {
            return;
        };
        let quality = self.quality.get(&channel).copied().unwrap_or_default();
        // After the check of the key, so a forger spends no one's budget.
        if !peer.budget.try_take(cost(bytes, quality), now) {
            return;
        }
        downlink(&mut self.plain, speaker, frame, voice);
        for id in self.listeners.get(&channel).into_iter().flatten() {
            if *id != speaker
                && let Some(p) = self.peers.get_mut(id)
                && let Some((addr, until)) = p.addr
                && now < until
            {
                p.seal.seal_into(&self.plain, &mut self.sealed);
                send(addr, &self.sealed);
            }
        }
    }
}

pub async fn run(socket: UdpSocket, changes: mpsc::UnboundedReceiver<ToVoice>) {
    let mut relay = Relay::new(changes);
    // One byte more than allowed, so an oversized datagram is seen as such.
    let mut buf = vec![0u8; MAX_DATAGRAM + 1];
    loop {
        tokio::select! {
            more = relay.next_change() => if !more {
                return;
            },
            got = socket.recv_from(&mut buf) => {
                // An error here belongs to one datagram, such as an ICMP
                // report of an earlier send; the socket goes on.
                let Ok((n, from)) = got else { continue };
                relay.receive(Instant::now(), from, &mut buf[..n], |to, datagram| {
                    // Voice that cannot go out now is late anyway.
                    let _ = socket.try_send_to(datagram, to);
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ops::{Deref, DerefMut};

    use howl_proto::{MAX_VOICE, Opener, VoiceState, parse_downlink, uplink};

    use super::*;

    /// A relay and the time at which datagrams reach it.
    struct Net {
        relay: Relay,
        now: Instant,
    }

    impl Net {
        fn new(relay: Relay) -> Self {
            let now = Instant::now();
            Self { relay, now }
        }
    }

    impl Deref for Net {
        type Target = Relay;
        fn deref(&self) -> &Relay {
            &self.relay
        }
    }

    impl DerefMut for Net {
        fn deref_mut(&mut self) -> &mut Relay {
            &mut self.relay
        }
    }

    /// A relay whose hub is gone, so only `update` changes it.
    fn relay() -> Net {
        Net::new(Relay::new(mpsc::unbounded_channel().1))
    }

    /// Where a session starts.
    fn lobby() -> Place {
        Place::new(ChannelId(1), false)
    }

    fn route(net: &mut Net, from: SocketAddr, datagram: &[u8]) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut out = Vec::new();
        let now = net.now;
        net.relay
            .receive(now, from, &mut datagram.to_vec(), |to, d| {
                out.push((to, d.to_vec()))
            });
        out
    }

    struct Client {
        setup: VoiceSetup,
        seal: Sealer,
        open: Opener,
        addr: SocketAddr,
    }

    impl Client {
        fn new(relay: &mut Net, id: u32) -> Self {
            let setup = VoiceSetup::generate(VoiceId(id));
            let addr: SocketAddr = format!("10.0.0.{id}:5000").parse().unwrap();
            relay.update(ToVoice::Add(setup.clone(), addr.ip(), lobby()));
            let seal = Sealer::new(setup.id, &setup.c2s);
            let open = Opener::new(&setup.s2c);
            Self {
                setup,
                seal,
                open,
                addr,
            }
        }

        fn send(&mut self, relay: &mut Net, plain: &[u8]) -> Vec<(SocketAddr, Vec<u8>)> {
            let datagram = self.seal.seal(plain);
            route(relay, self.addr, &datagram)
        }
    }

    #[test]
    fn voice_goes_to_every_other_known_address() {
        let mut relay = relay();
        let mut a = Client::new(&mut relay, 1);
        let mut b = Client::new(&mut relay, 2);
        let mut c = Client::new(&mut relay, 3);
        let _silent = Client::new(&mut relay, 4);
        assert!(
            b.send(&mut relay, &[]).is_empty(),
            "a keepalive goes nowhere"
        );
        c.send(&mut relay, &[]);

        let out = a.send(&mut relay, &uplink(7, b"opus"));
        let mut to: Vec<_> = out.iter().map(|(addr, _)| *addr).collect();
        to.sort();
        assert_eq!(
            to,
            vec![b.addr, c.addr],
            "not back to a, not to one with no address"
        );
        let (_, for_b) = out.iter().find(|(addr, _)| *addr == b.addr).unwrap();
        let (plain, _) = b.open.open(for_b).unwrap();
        assert_eq!(parse_downlink(&plain), Some((a.setup.id, 7, &b"opus"[..])));
    }

    /// A probe from a session's IP, as its media socket sends one, gets
    /// its answer at its source and nothing else: no one hears it, and it
    /// gives the session no address.
    #[test]
    fn a_probe_is_answered_and_moves_no_address() {
        let mut relay = relay();
        let mut a = Client::new(&mut relay, 1);
        let mut b = Client::new(&mut relay, 2);
        b.send(&mut relay, &[]);
        let media = SocketAddr::new(a.addr.ip(), 6000);
        let out = route(&mut relay, media, &probe::probe());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, media);
        assert_eq!(probe::parse_answer(&out[0].1), Some(media));
        let out = b.send(&mut relay, &uplink(1, b"opus"));
        assert!(out.is_empty(), "the probe gave a no address");
        let out = a.send(&mut relay, &uplink(1, b"opus"));
        assert_eq!(out.iter().map(|o| o.0).collect::<Vec<_>>(), [b.addr]);
    }

    #[test]
    fn replays_forgeries_and_removed_sessions_are_dropped() {
        let mut relay = relay();
        let mut a = Client::new(&mut relay, 1);
        let mut b = Client::new(&mut relay, 2);
        b.send(&mut relay, &[]);

        let forged = Sealer::new(a.setup.id, &[9; 32]).seal(&uplink(1, b"x"));
        assert!(route(&mut relay, a.addr, &forged).is_empty(), "wrong key");
        let datagram = a.seal.seal(&uplink(1, b"x"));
        assert_eq!(
            route(&mut relay, a.addr, &datagram).len(),
            1,
            "a forgery spends no sequence number"
        );
        assert!(route(&mut relay, a.addr, &datagram).is_empty(), "replay");

        relay.update(ToVoice::Remove(a.setup.id));
        assert!(a.send(&mut relay, &uplink(3, b"x")).is_empty(), "removed");
        assert!(
            b.send(&mut relay, &uplink(1, b"x")).is_empty(),
            "nothing goes to a removed session"
        );
    }

    #[test]
    fn the_address_follows_the_newest_datagram_from_the_links_ip() {
        let mut relay = relay();
        let mut a = Client::new(&mut relay, 1);
        let mut b = Client::new(&mut relay, 2);
        let late = b.seal.seal(&[]);
        let old = b.addr;
        b.send(&mut relay, &[]);
        b.addr.set_port(6000);
        b.send(&mut relay, &[]);
        route(&mut relay, old, &late);
        let out = a.send(&mut relay, &uplink(1, b"x"));
        assert_eq!(out[0].0, b.addr, "a late datagram moves nothing");

        let elsewhere: SocketAddr = "10.6.6.6:1".parse().unwrap();
        route(&mut relay, elsewhere, &b.seal.seal(&[]));
        let mut forged = b.seal.seal(&[]);
        *forged.last_mut().unwrap() ^= 1;
        route(&mut relay, "10.0.0.2:7000".parse().unwrap(), &forged);
        let out = a.send(&mut relay, &uplink(2, b"x"));
        assert_eq!(out[0].0, b.addr, "another IP or a forgery moves nothing");

        a.addr = elsewhere;
        assert!(
            a.send(&mut relay, &uplink(3, b"x")).is_empty(),
            "voice from another IP"
        );
    }

    #[test]
    fn a_change_of_mute_alone_leaves_the_recipients_as_they_are() {
        let mut relay = relay();
        let a = Client::new(&mut relay, 1);
        for id in 2..=3 {
            Client::new(&mut relay, id);
        }
        let before = relay.listeners.clone();
        let muted = VoiceState {
            off: false,
            muted: true,
            deafened: false,
        };
        relay.update(ToVoice::Place(
            a.setup.id,
            Place {
                state: muted,
                ..lobby()
            },
        ));
        assert_eq!(relay.listeners, before);
    }

    #[test]
    fn relaying_a_datagram_allocates_nothing() {
        let mut relay = relay();
        let mut speaker = Client::new(&mut relay, 1);
        for id in 2..=64 {
            let mut other = Client::new(&mut relay, id);
            other.send(&mut relay, &[]);
        }
        let mut datagrams: Vec<Vec<u8>> = (0..50)
            .map(|frame| speaker.seal.seal(&uplink(frame, &[7; MAX_VOICE])))
            .collect();
        let mut sent = 0;
        let start = relay.now;
        let used = allocation_counter::measure(|| {
            for (k, datagram) in (0..).zip(&mut datagrams) {
                // Far enough apart that the budget lets each through.
                let now = start + Duration::from_millis(100) * k;
                relay.receive(now, speaker.addr, datagram, |_, _| sent += 1);
            }
        });
        assert_eq!(sent, 50 * 63);
        assert_eq!(used.count_total, 0);
    }

    /// Voice sent to the listener's address, out of `n` datagrams.
    fn relayed(net: &mut Net, from: &mut Client, to: SocketAddr, n: u32, voice: &[u8]) -> usize {
        let sent = (0..n).flat_map(|frame| from.send(net, &uplink(frame, voice)));
        sent.filter(|(addr, _)| *addr == to).count()
    }

    #[test]
    fn a_flood_gets_through_only_up_to_its_budget_and_others_talk_on() {
        let mut relay = relay();
        let mut flood = Client::new(&mut relay, 1);
        let mut talker = Client::new(&mut relay, 2);
        let mut listener = Client::new(&mut relay, 3);
        listener.send(&mut relay, &[]);
        let to = listener.addr;
        for _ in 0..200 {
            flood.send(&mut relay, &[]);
        }
        assert_eq!(
            relayed(&mut relay, &mut flood, to, 1000, b"x"),
            100,
            "keepalives spend none of it"
        );
        assert_eq!(
            relayed(&mut relay, &mut talker, to, 50, &[7; 145]),
            50,
            "a flood held back another session"
        );
        relay.now += Duration::from_millis(500);
        assert_eq!(relayed(&mut relay, &mut flood, to, 1000, b"x"), 50);
        relay.now += Duration::from_secs(10);
        listener.send(&mut relay, &[]);
        assert_eq!(
            relayed(&mut relay, &mut flood, to, 1000, b"x"),
            100,
            "a quiet session saves up more than one burst"
        );
        relay.now += Duration::from_secs(1);
        // 600 bytes on the wire each, which 12,468 bytes a second let
        // through 20 times in a burst, and 12,600 bytes 21 times.
        assert_eq!(relayed(&mut relay, &mut flood, to, 100, &[7; 568]), 20);
    }

    /// Mutation proof of the budget by channel: a client that sends the
    /// largest packets measured at 64 kb/s gets through only up to the
    /// budget of a channel of the standard quality, all of it once an
    /// admin sets that channel to the highest, and is held again in
    /// another channel of the standard quality.
    #[test]
    fn a_session_is_held_to_the_budget_of_its_channel() {
        let mut relay = relay();
        let mut talker = Client::new(&mut relay, 1);
        let mut listener = Client::new(&mut relay, 2);
        let ids = [talker.setup.id, listener.setup.id];
        let set = |relay: &mut Net, lobby, side| {
            let quality = HashMap::from([(ChannelId(1), lobby), (ChannelId(2), side)]);
            let relay_bitrate = howl_proto::DEFAULT_RELAY_BITRATE;
            relay.update(ToVoice::Settings {
                quality,
                relay_bitrate,
            });
        };
        // 10 s of a frame each 20 ms, after a pause that fills the budget.
        let mut talk = |relay: &mut Net| {
            relay.now += Duration::from_secs(2);
            let start = relay.now;
            let mut heard = 0;
            for k in 0..500 {
                relay.now = start + MIN_VOICE_FRAME * k;
                listener.send(relay, &[]);
                heard += relayed(relay, &mut talker, listener.addr, 1, &[7; 273]);
            }
            heard
        };
        use VoiceQuality::{Highest, Standard};
        set(&mut relay, Standard, Standard);
        // 305 bytes on the wire each: 9.98 s and the burst of 12,468 bytes
        // a second carry 448 of them.
        assert_eq!(talk(&mut relay), 448);
        set(&mut relay, Highest, Standard);
        assert_eq!(talk(&mut relay), 500);
        let side = Place {
            channel: ChannelId(2),
            ..lobby()
        };
        for id in ids {
            relay.update(ToVoice::Place(id, side));
        }
        assert_eq!(talk(&mut relay), 448);
    }

    #[test]
    fn forgeries_spend_no_budget() {
        let mut relay = relay();
        let mut a = Client::new(&mut relay, 1);
        let mut b = Client::new(&mut relay, 2);
        b.send(&mut relay, &[]);
        let mut forger = Sealer::new(a.setup.id, &[9; 32]);
        for frame in 0..1000 {
            route(&mut relay, a.addr, &forger.seal(&uplink(frame, b"x")));
        }
        assert_eq!(relayed(&mut relay, &mut a, b.addr, 100, b"x"), 100);
    }

    /// At each quality, an audio clock 1 % fast, the largest packet
    /// measured at its bitrate in every frame, and every 5 s a stall of
    /// 960 ms after which the client's queues send all 48 frames they held
    /// at once.
    #[test]
    fn a_talking_client_is_never_held_back() {
        for (quality, largest) in VoiceQuality::ALL.into_iter().zip([145usize, 218, 273]) {
            let mut relay = relay();
            relay.update(ToVoice::Settings {
                quality: HashMap::from([(ChannelId(1), quality)]),
                relay_bitrate: howl_proto::DEFAULT_RELAY_BITRATE,
            });
            let mut talker = Client::new(&mut relay, 1);
            let mut listener = Client::new(&mut relay, 2);
            let (start, frame) = (relay.now, Duration::from_micros(19_800));
            let mut heard = 0;
            for k in 0..3000 {
                let at = match k % 250 {
                    200..248 => k - k % 250 + 247,
                    _ => k,
                };
                relay.now = start + frame * at;
                if k % 250 == 0 {
                    listener.send(&mut relay, &[]);
                }
                let packet = vec![7; largest];
                heard += relayed(&mut relay, &mut talker, listener.addr, 1, &packet);
            }
            assert_eq!(heard, 3000, "{quality:?}");
        }
    }

    /// A client counts each keepalive's interval from its last send, so
    /// with two in a row lost the third comes three intervals after the
    /// last one heard, or later.
    #[test]
    fn an_address_outlasts_two_lost_keepalives_then_gets_no_voice_until_its_session_sends() {
        let mut relay = relay();
        let mut a = Client::new(&mut relay, 1);
        let mut b = Client::new(&mut relay, 2);
        let heard = relay.now;
        b.send(&mut relay, &[]);
        for (frame, at) in [(1, 3), (2, 4)] {
            relay.now = heard + KEEPALIVE_INTERVAL * at - Duration::from_millis(1);
            assert_eq!(
                a.send(&mut relay, &uplink(frame, b"x")).len(),
                1,
                "voice lost before a third keepalive {at} intervals on"
            );
        }
        relay.now = heard + KEEPALIVE_INTERVAL * 4;
        assert!(
            a.send(&mut relay, &uplink(3, b"x")).is_empty(),
            "voice went on to a silent address"
        );
        // From the port a NAT gave the client after its mapping expired.
        b.addr.set_port(6000);
        b.send(&mut relay, &[]);
        let out = a.send(&mut relay, &uplink(4, b"x"));
        let to: Vec<_> = out.iter().map(|(addr, _)| *addr).collect();
        assert_eq!(to, [b.addr]);
    }

    #[test]
    fn a_datagram_follows_every_change_queued_before_it() {
        let (hub, changes) = mpsc::unbounded_channel();
        let mut relay = Net::new(Relay::new(changes));
        let mut a = Client::new(&mut relay, 1);
        let mut b = Client::new(&mut relay, 2);
        let mut c = Client::new(&mut relay, 3);
        b.send(&mut relay, &[]);
        c.send(&mut relay, &[]);
        let side = Place {
            channel: ChannelId(2),
            ..lobby()
        };
        for moved in [&a, &b] {
            hub.send(ToVoice::Place(moved.setup.id, side)).unwrap();
        }
        let out = a.send(&mut relay, &uplink(1, b"x"));
        let to: Vec<_> = out.iter().map(|(addr, _)| *addr).collect();
        assert_eq!(to, [b.addr], "voice missed a move");
    }

    #[test]
    fn the_relay_keeps_nothing_of_a_removed_session() {
        let mut relay = relay();
        for id in 1..=3 {
            Client::new(&mut relay, id);
        }
        let side = Place {
            channel: ChannelId(2),
            ..lobby()
        };
        relay.update(ToVoice::Place(VoiceId(3), side));
        for id in 1..=3 {
            relay.update(ToVoice::Remove(VoiceId(id)));
        }
        assert!(relay.peers.is_empty());
        assert!(relay.listeners.is_empty());
    }

    #[test]
    fn a_muted_session_still_tells_the_relay_where_it_is() {
        let mut relay = relay();
        let mut a = Client::new(&mut relay, 1);
        let mut b = Client::new(&mut relay, 2);
        let muted = VoiceState {
            off: false,
            muted: true,
            deafened: false,
        };
        relay.update(ToVoice::Place(
            b.setup.id,
            Place {
                state: muted,
                ..lobby()
            },
        ));
        b.send(&mut relay, &[]);
        let out = a.send(&mut relay, &uplink(1, b"x"));
        assert_eq!(out.len(), 1, "voice found no address for a muted session");
        assert_eq!(out[0].0, b.addr);
    }

    /// An admin's mute holds whatever state the user reports, and a lift
    /// lets their voice through again.
    #[test]
    fn a_silenced_session_sends_no_voice_whatever_its_state() {
        let mut relay = relay();
        let mut a = Client::new(&mut relay, 1);
        let mut b = Client::new(&mut relay, 2);
        b.send(&mut relay, &[]);
        let place = |silenced| Place {
            silenced,
            ..lobby()
        };
        relay.update(ToVoice::Place(a.setup.id, place(true)));
        assert!(a.send(&mut relay, &uplink(1, b"x")).is_empty());
        relay.update(ToVoice::Place(a.setup.id, place(false)));
        assert_eq!(a.send(&mut relay, &uplink(2, b"x")).len(), 1);
    }

    /// A session out of voice neither sends nor gets voice, whatever its
    /// mute and deafen, and is heard and hears again once back.
    #[test]
    fn a_session_out_of_voice_is_neither_heard_nor_hears() {
        let mut relay = relay();
        let mut a = Client::new(&mut relay, 1);
        let mut b = Client::new(&mut relay, 2);
        a.send(&mut relay, &[]);
        b.send(&mut relay, &[]);
        let place = |off| Place {
            state: VoiceState {
                off,
                muted: false,
                deafened: false,
            },
            ..lobby()
        };
        relay.update(ToVoice::Place(a.setup.id, place(true)));
        assert!(a.send(&mut relay, &uplink(1, b"x")).is_empty(), "heard");
        assert!(b.send(&mut relay, &uplink(1, b"x")).is_empty(), "hears");
        let side = Place {
            channel: ChannelId(2),
            ..place(true)
        };
        relay.update(ToVoice::Place(a.setup.id, side));
        assert!(!relay.listeners.contains_key(&ChannelId(2)));

        relay.update(ToVoice::Place(a.setup.id, place(true)));
        relay.update(ToVoice::Place(a.setup.id, place(false)));
        assert_eq!(a.send(&mut relay, &uplink(2, b"x")).len(), 1);
        let out = b.send(&mut relay, &uplink(2, b"x"));
        assert_eq!(out.iter().map(|o| o.0).collect::<Vec<_>>(), [a.addr]);
    }
}
