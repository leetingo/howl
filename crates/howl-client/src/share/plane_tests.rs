//! The plane against the other end of a lane, on sockets of its own.

use std::ops::{Deref, DerefMut};
use std::sync::Mutex;

use howl_proto::{Codec, MAX_FRAGMENT, ShareKind, WIRE_REV};
use tokio::time::timeout;

use super::*;
use crate::video::Failed;

/// Users 2 and 3 of `keypair`.
pub(super) const PEER: UserId = UserId([
    206, 141, 58, 209, 204, 182, 51, 236, 123, 112, 193, 120, 20, 165, 199, 110, 205, 2, 150, 133,
    5, 13, 52, 71, 69, 186, 5, 135, 14, 88, 125, 89,
]);
const OTHER: UserId = UserId([
    93, 254, 221, 59, 107, 212, 127, 111, 162, 142, 225, 93, 150, 157, 91, 176, 234, 83, 119, 77,
    72, 139, 218, 249, 223, 28, 110, 1, 36, 179, 239, 34,
]);
const PEER_SHARE: ShareId = ShareId(2);
const OTHER_SHARE: ShareId = ShareId(3);
/// This user's own.
const MY_SHARE: ShareId = ShareId(1);
const KEY: ServerKey = ServerKey([9; 32]);
const WINDOW: ShareSource = ShareSource::Window(7);
const MS: Duration = Duration::from_millis(1);
const S: Duration = Duration::from_secs(1);

/// The key of the tests' user `n`. This device's is user 1.
pub(super) fn keypair(n: u8) -> Keypair {
    Keypair::from_private([n; 32])
}

pub(super) fn user(n: u8) -> UserId {
    UserId(*keypair(n).public())
}

/// The plane of user `n`.
pub(super) fn plane_of(n: u8, server: SocketAddr, video: Arc<dyn Video>) -> Plane {
    Plane::new(keypair(n), KEY, server, video)
}

/// Decodes every frame, and encodes none. A frame that says "bad" fails
/// as `decode` takes it, one that says "late" after, on a thread of its
/// own.
pub(super) struct Accepting;

impl Video for Accepting {
    fn decodes(&self) -> Codecs {
        [Codec::H264].into_iter().collect()
    }

    fn rewinds(&self) -> Option<usize> {
        Some(16 << 20)
    }

    fn watch(&self, _: UserId, failed: Failed) -> Box<dyn Decoding> {
        struct Takes(Arc<Failed>);
        impl Decoding for Takes {
            fn decode(&mut self, frame: VideoFrame) {
                let failed = self.0.clone();
                match &frame.data[..] {
                    b"bad" => failed(),
                    b"late" => {
                        std::thread::spawn(move || failed());
                    }
                    _ => {}
                }
            }

            fn skim(&mut self, frame: VideoFrame) -> bool {
                self.decode(frame);
                true
            }
        }
        Box::new(Takes(Arc::new(failed)))
    }
}

/// A plane and its media socket, which sends what each step puts out, as
/// the link's loop does.
pub(super) struct Bound {
    plane: Plane,
    pub socket: UdpSocket,
    /// The handshake message of the plane's newest `Watch`.
    hello: Option<LaneHello>,
}

impl Deref for Bound {
    type Target = Plane;
    fn deref(&self) -> &Plane {
        &self.plane
    }
}

impl DerefMut for Bound {
    fn deref_mut(&mut self) -> &mut Plane {
        &mut self.plane
    }
}

impl Bound {
    async fn new(video: Arc<dyn Video>) -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        // A socket takes no `try_send` before the reactor first finds it
        // writable, as the link's loop does at once.
        socket.writable().await.unwrap();
        Self {
            plane: plane_of(1, SERVER, video),
            socket,
            hello: None,
        }
    }

    /// The messages to the server since the last call.
    fn take_msgs(&mut self) -> Vec<ClientMsg> {
        let msgs = std::mem::take(&mut self.plane.msgs);
        for msg in &msgs {
            if let ClientMsg::Watch { hello, .. } = msg {
                self.hello = *hello;
            }
        }
        msgs
    }

    /// Opens a lane and plays its other end through the handshake; that
    /// end's keys, unless the plane takes no such lane.
    fn open(
        &mut self,
        setup: &LaneSetup,
        peer: UserId,
        role: Role,
        candidates: Vec<SocketAddr>,
        now: Instant,
    ) -> Option<LaneKeys> {
        let (mut keys, answer) = self.open_unanswered(setup, peer, role, candidates, now)?;
        if let Some(answer) = answer {
            self.plane.answered(setup.id, &answer);
            self.flush();
            // The other end sends the share to one who can open it.
            let mut shown = Vec::new();
            let lane = self.plane.lanes.get_mut(&setup.id)?;
            let want = written(Packet::Want(Want::Auto));
            assert!(lane.keys.seal(&want, &mut shown));
            assert!(keys.open(&mut shown).is_some());
        }
        Some(keys)
    }

    /// As `open`, with the answer the plane waits for on a watcher's lane.
    fn open_unanswered(
        &mut self,
        setup: &LaneSetup,
        peer: UserId,
        role: Role,
        candidates: Vec<SocketAddr>,
        now: Instant,
    ) -> Option<(LaneKeys, Option<LaneHello>)> {
        let theirs = (1..=u8::MAX).map(keypair);
        let theirs = theirs.into_iter().find(|k| *k.public() == peer.0);
        let theirs = theirs.expect("a user of `keypair`");
        let ends = |share| LaneEnds {
            me: &theirs,
            peer: user(1),
            server: KEY,
            share,
        };
        let msgs = self.take_msgs();
        self.plane.msgs = msgs;
        let candidates = candidates.into_iter().map(lan).collect();
        let Role::Sharer { decodes, .. } = role else {
            self.plane.open(setup, peer, role, candidates, now);
            self.flush();
            let hello = self.hello?;
            return LaneKeys::sharer(setup, &ends(target(peer).share), Some(&hello));
        };
        let (ask, hello) = LaneAsk::new(&ends(MY_SHARE));
        let role = Role::Sharer {
            decodes,
            hello: Some(hello),
        };
        self.plane.open(setup, peer, role, candidates, now);
        let mut keys = LaneKeys::watcher(setup, ask);
        if keys.asked() {
            let Some(ClientMsg::AnswerLane { hello, .. }) =
                (self.plane.msgs).pop_if(|m| matches!(m, ClientMsg::AnswerLane { .. }))
            else {
                return None;
            };
            assert!(keys.answered(&hello));
            // The plane sends the share to one who can open it.
            let mut shown = Vec::new();
            assert!(keys.seal(&written(Packet::Want(Want::Auto)), &mut shown));
            self.plane.datagram(&mut shown, SERVER, now);
        }
        self.flush();
        Some((keys, None))
    }

    fn flush(&mut self) {
        for (to, datagram) in self.plane.sent() {
            self.socket.try_send_to(&datagram, to).unwrap();
        }
    }

    pub fn command(&mut self, cmd: ToPlane) {
        self.plane.command(cmd);
        self.flush();
    }

    pub fn tick(&mut self, now: Instant) {
        self.plane.tick(now);
        self.flush();
    }

    pub fn captured(&mut self, item: Captured, now: Instant) {
        self.plane.captured(item, now);
        self.flush();
    }

    pub fn datagram(
        &mut self,
        datagram: &mut [u8],
        from: SocketAddr,
        now: Instant,
    ) -> Option<SoundPacket> {
        self.plane.datagram(datagram, from, now);
        self.flush();
        let mut heard = std::mem::take(&mut self.plane.heard);
        assert!(heard.len() <= 1, "one packet live");
        heard.pop()
    }

    pub fn relayed(&mut self, id: LaneId, now: Instant) {
        self.plane.relayed(id, now);
        self.flush();
    }
}

/// The tests' peers are on loopback, which the server passes on as LAN.
pub(super) fn lan(at: SocketAddr) -> Candidate {
    Candidate {
        at,
        reach: howl_proto::Reach::Lan,
    }
}

/// The path to a loopback peer, which the server passes on as LAN.
const LAN: Via = Via::Direct(howl_proto::Reach::Lan);

/// The server's UDP port, as the plane knows it.
pub(super) const SERVER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 7);

async fn plane() -> Bound {
    Bound::new(Arc::new(Accepting)).await
}

/// The share `sharer` runs.
fn target(sharer: UserId) -> Target {
    let share = match sharer {
        PEER => PEER_SHARE,
        OTHER => OTHER_SHARE,
        _ => unreachable!("only these two are watched"),
    };
    Target { share, sharer }
}

/// The core's watch request, numbered 0 where the number is no matter.
fn watch(p: &mut Bound, sharer: Option<UserId>) {
    let watch = sharer.map(target);
    p.command(ToPlane::Watch { watch, request: 0 });
}

fn share(p: &mut Bound, source: Option<ShareSource>) {
    p.command(ToPlane::Share {
        share: source.map(|s| (MY_SHARE, s)),
        shape: Shape::default(),
        paused: false,
        request: 0,
    });
}

/// `frame` as the encoder's top layer makes it, at 1080p.
pub(super) fn top(frame: VideoFrame) -> LayerFrame {
    LayerFrame {
        layer: 0,
        size: (1920, 1080),
        frame,
    }
}

/// The top layer of the running encoder.
pub(super) fn top_layer(p: &Plane) -> Option<&Run> {
    p.encoder.as_ref().and_then(|e| e.layers.first())
}

fn sharer() -> Role {
    Role::Sharer {
        decodes: [Codec::H264].into_iter().collect(),
        hello: None,
    }
}

/// The other end of a lane, at two addresses.
struct Peer {
    sockets: [UdpSocket; 2],
    keys: LaneKeys,
}

async fn sockets() -> [UdpSocket; 2] {
    let bind = || UdpSocket::bind("127.0.0.1:0");
    [bind().await.unwrap(), bind().await.unwrap()]
}

fn addrs(sockets: &[UdpSocket; 2]) -> Vec<SocketAddr> {
    let addrs = sockets.iter().map(|s| s.local_addr().unwrap());
    addrs.collect()
}

impl Peer {
    /// With the keys that `Bound::open` gave.
    async fn new(keys: Option<LaneKeys>) -> Self {
        Self::at(sockets().await, keys)
    }

    fn at(sockets: [UdpSocket; 2], keys: Option<LaneKeys>) -> Self {
        let keys = keys.expect("the plane takes the lane");
        Self { sockets, keys }
    }

    fn addr(&self, n: usize) -> SocketAddr {
        self.sockets[n].local_addr().unwrap()
    }

    /// Sends `packet` to the plane from address `n`.
    async fn send(&mut self, n: usize, to: &Bound, packet: Packet<'_>) {
        let sealed = self.seal(packet);
        self.send_sealed(n, to, &sealed).await;
    }

    /// `packet` as the next datagram, to send in another order.
    fn seal(&mut self, packet: Packet<'_>) -> Vec<u8> {
        let mut sealed = Vec::new();
        assert!(self.keys.seal(&written(packet), &mut sealed));
        sealed
    }

    async fn send_sealed(&mut self, n: usize, to: &Bound, sealed: &[u8]) {
        let to = to.socket.local_addr().unwrap();
        self.sockets[n].send_to(sealed, to).await.unwrap();
    }

    /// The plaintext of the next packet at address `n`, if one comes soon.
    async fn recv(&mut self, n: usize) -> Option<Vec<u8>> {
        let mut buf = vec![0; 2048];
        let got = timeout(100 * MS, self.sockets[n].recv(&mut buf));
        let n = got.await.ok()?.ok()?;
        self.keys.open(&mut buf[..n]).map(written)
    }

    /// Every packet at address `n` until none comes, but a watcher's
    /// reports, NACKs and choice, and a sharer's offer.
    async fn drain(&mut self, n: usize) -> Vec<Vec<u8>> {
        let chatter = |p: &[u8]| {
            matches!(
                Packet::parse(p),
                Some(Packet::Feedback(_) | Packet::Nack(_) | Packet::Offer(_) | Packet::Want(_))
            )
        };
        let all = self.drain_all(n).await;
        all.into_iter().filter(|p| !chatter(p)).collect()
    }

    async fn drain_all(&mut self, n: usize) -> Vec<Vec<u8>> {
        let mut got = Vec::new();
        while let Some(plain) = self.recv(n).await {
            got.push(plain);
        }
        got
    }
}

fn written(packet: Packet) -> Vec<u8> {
    let mut plain = Vec::new();
    packet.write(&mut plain);
    plain
}

/// Gives the plane the next datagram on its socket, as of `now`, and
/// returns the sound it hands on.
async fn take(plane: &mut Bound, now: Instant) -> Option<SoundPacket> {
    let mut buf = vec![0; 2048];
    let got = timeout(Duration::from_secs(1), plane.socket.recv_from(&mut buf));
    let (n, from) = got.await.unwrap().unwrap();
    plane.datagram(&mut buf[..n], from, now)
}

fn open(plane: &mut Bound, id: u32, peer: UserId, role: Role) -> Option<LaneKeys> {
    open_at(plane, id, peer, role, Vec::new(), Instant::now())
}

fn open_at(
    plane: &mut Bound,
    id: u32,
    peer: UserId,
    role: Role,
    candidates: Vec<SocketAddr>,
    now: Instant,
) -> Option<LaneKeys> {
    let setup = LaneSetup::generate(LaneId(id), WIRE_REV);
    plane.open(&setup, peer, role, candidates, now)
}

/// This user watches `PEER` on a lane whose path the peer chose, at its
/// first address, at `t`.
async fn watching(t: Instant) -> (Bound, Peer) {
    let mut p = plane().await;
    watch(&mut p, Some(PEER));
    let keys = open_at(&mut p, 1, PEER, Role::Watcher, Vec::new(), t);
    let mut peer = Peer::new(keys).await;
    peer.send(0, &p, Packet::Path(LAN)).await;
    take(&mut p, t).await;
    assert_eq!(p.lanes[&LaneId(1)].at(), Some(peer.addr(0)));
    peer.drain(0).await;
    (p, peer)
}

/// This user shares with a watcher at `peer`'s candidates, from `t`.
async fn sharing(t: Instant) -> (Bound, Peer) {
    let mut p = plane().await;
    share(&mut p, Some(WINDOW));
    let sockets = sockets().await;
    let keys = open_at(&mut p, 1, PEER, sharer(), addrs(&sockets), t);
    (p, Peer::at(sockets, keys))
}

/// One encoding goes to every watcher: the encoder gets the lowest
/// estimate of those with a path, but not below the floor.
#[tokio::test]
async fn the_encoder_gets_the_lowest_estimate_but_not_below_the_floor() {
    let t = Instant::now();
    let (mut p, mut peer) = sharing(t).await;
    p.tick(t);
    peer.drain_all(0).await;
    peer.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t + MS).await;
    assert!(p.encoder.is_some());
    open_at(&mut p, 2, OTHER, sharer(), Vec::new(), t);
    let cap = |p: &mut Bound, id: u32, bps: u32| {
        let lane = p.lanes.get_mut(&LaneId(id)).unwrap();
        lane.path = Some(Path {
            at: SERVER,
            via: LAN,
        });
        let End::Sharer(s) = &mut lane.end else {
            panic!("a sharer's lane")
        };
        s.send = Sending::new(s.decodes, None, t);
        s.cap(bps);
    };
    cap(&mut p, 1, 3_000_000);
    cap(&mut p, 2, 2_000_000);
    let key = top(VideoFrame {
        codec: Codec::H264,
        keyframe: true,
        data: vec![1; 10],
    });
    p.captured(Ok(Item::Frame(0, key)), t);
    p.weigh(t);
    let bitrate = |p: &Bound| top_layer(p).and_then(|l| l.bitrate);
    assert_eq!(bitrate(&p), Some(2_000_000), "the lowest");
    cap(&mut p, 2, 1_000_000);
    // Paid back, so the floor shows.
    p.encoder.as_mut().unwrap().layers[0].owed = 0.0;
    p.weigh(t);
    assert_eq!(bitrate(&p), Some(FLOOR), "not below the floor");
}

#[tokio::test]
async fn a_lane_comes_only_for_what_this_client_asked() {
    let mut p = plane().await;
    open(&mut p, 1, PEER, sharer());
    open(&mut p, 2, PEER, Role::Watcher);
    assert!(p.lanes.is_empty(), "neither sharing nor watching");

    watch(&mut p, Some(PEER));
    open(&mut p, 3, OTHER, Role::Watcher);
    assert!(p.lanes.is_empty(), "another sharer");
    open(&mut p, 4, PEER, Role::Watcher);
    open(&mut p, 5, PEER, Role::Watcher);
    assert_eq!(p.lanes.keys().collect::<Vec<_>>(), [&LaneId(4)], "one");
    assert_eq!(p.events, [PlaneEvent::Watching(Some((PEER, false)))]);

    share(&mut p, Some(WINDOW));
    for id in 10..10 + MAX_WATCHERS as u32 + 2 {
        open(&mut p, id, user(id as u8), sharer());
    }
    assert_eq!(
        p.lanes.len(),
        MAX_LANES,
        "a watcher lane and MAX_WATCHERS watchers"
    );

    p.close(LaneId(10));
    watch(&mut p, Some(OTHER));
    assert!(
        p.lanes.contains_key(&LaneId(4)),
        "until the server closes it"
    );
    open(&mut p, 6, OTHER, Role::Watcher);
    assert!(
        !p.lanes.contains_key(&LaneId(6)),
        "only one watcher lane at a time"
    );
    watch(&mut p, None);
    assert_eq!(p.events.last(), Some(&PlaneEvent::Watching(None)));
    assert!(
        !p.lanes.contains_key(&LaneId(4)),
        "its frames are not wanted"
    );
}

/// A lane that came again would seal from its first nonce with the same
/// key; the one already open stays as it is.
#[tokio::test]
async fn a_lane_id_open_already_is_never_rebuilt() {
    let mut p = plane().await;
    share(&mut p, Some(WINDOW));
    let keys = open(&mut p, 1, PEER, sharer());
    let mut peer = Peer::new(keys).await;
    peer.send(0, &p, Packet::Punch(LAN)).await;
    take(&mut p, Instant::now()).await;
    assert!(!peer.drain(0).await.is_empty(), "an answer");

    open(&mut p, 1, PEER, sharer());
    peer.send(0, &p, Packet::Punch(LAN)).await;
    take(&mut p, Instant::now()).await;
    assert!(!peer.drain(0).await.is_empty(), "the first keys still hold");
}

/// The answer goes where the punch came from, which may be no candidate,
/// and for the lane's whole life: the other end may still be looking.
#[tokio::test]
async fn a_punch_is_answered_at_its_source_for_the_lanes_whole_life() {
    let t = Instant::now();
    let (mut p, mut peer) = watching(t).await;
    for n in [1, 0, 1] {
        peer.send(n, &p, Packet::Punch(LAN)).await;
        take(&mut p, t).await;
        assert_eq!(
            peer.drain(n).await,
            [written(Packet::Answer(LAN))],
            "at {n}"
        );
    }
}

/// Both ends punch every 20 ms; the sharer takes the path of the first
/// answer, tells the watcher, and keeps it whatever else comes.
#[tokio::test]
async fn the_sharer_takes_the_first_answers_path_and_tells_the_watcher() {
    let t = Instant::now();
    let (mut p, mut peer) = sharing(t).await;
    p.tick(t);
    assert_eq!(p.deadline(), Some(t + 20 * MS));
    p.tick(t + 20 * MS);
    for n in [0, 1] {
        assert_eq!(peer.drain(n).await, vec![written(Packet::Punch(LAN)); 2]);
    }
    peer.send(1, &p, Packet::Answer(LAN)).await;
    take(&mut p, t + 30 * MS).await;
    assert_eq!(peer.drain(1).await, [written(Packet::Path(LAN))]);
    peer.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t + 40 * MS).await;
    peer.send(0, &p, Packet::Punch(LAN)).await;
    take(&mut p, t + 50 * MS).await;
    assert_eq!(p.lanes[&LaneId(1)].at(), Some(peer.addr(1)), "the first");
    p.tick(t + 60 * MS);
    assert!(
        peer.drain(0).await.is_empty(),
        "no punch, and no Path off the chosen path"
    );
    assert_eq!(
        peer.drain(1).await,
        [written(Packet::Path(LAN))],
        "Path goes only along the chosen path"
    );
}

/// The first `Path` may be lost: each punch that follows gets one.
#[tokio::test]
async fn a_sharer_with_a_path_answers_each_punch_with_it() {
    let t = Instant::now();
    let (mut p, mut peer) = sharing(t).await;
    peer.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t).await;
    assert_eq!(peer.drain(0).await, [written(Packet::Path(LAN))], "lost");
    peer.send(0, &p, Packet::Punch(LAN)).await;
    take(&mut p, t + 20 * MS).await;
    assert_eq!(peer.drain(0).await, [written(Packet::Path(LAN))]);
}

/// A watcher whose own address is stale still reaches the sharer: the
/// sharer tries the source of its punches and takes it once answered.
#[tokio::test]
async fn a_sharer_tries_the_source_of_a_punch_from_no_candidate() {
    let t = Instant::now();
    let mut p = plane().await;
    share(&mut p, Some(WINDOW));
    let stale = vec!["127.0.0.1:9".parse().unwrap()];
    let keys = open_at(&mut p, 1, PEER, sharer(), stale, t);
    let mut peer = Peer::new(keys).await;
    peer.send(0, &p, Packet::Punch(LAN)).await;
    take(&mut p, t).await;
    let tried = [written(Packet::Answer(LAN)), written(Packet::Punch(LAN))];
    assert_eq!(peer.drain(0).await, tried);
    assert_eq!(p.lanes[&LaneId(1)].path, None, "must verify round trip");
    peer.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t + MS).await;
    assert_eq!(p.lanes[&LaneId(1)].at(), Some(peer.addr(0)));
    assert_eq!(peer.drain(0).await, [written(Packet::Path(LAN))]);
}

/// The watcher sends along the path of the sharer's newest `Path`, and
/// no other packet moves it.
#[tokio::test]
async fn a_watcher_follows_only_the_sharers_path() {
    let t = Instant::now();
    let mut p = plane().await;
    watch(&mut p, Some(PEER));
    let keys = open_at(&mut p, 1, PEER, Role::Watcher, Vec::new(), t);
    let mut peer = Peer::new(keys).await;
    for packet in [Packet::Punch(LAN), Packet::Answer(LAN)] {
        peer.send(0, &p, packet).await;
        take(&mut p, t).await;
    }
    assert_eq!(p.lanes[&LaneId(1)].path, None);
    peer.send(1, &p, Packet::Path(LAN)).await;
    take(&mut p, t).await;
    assert_eq!(peer.drain(1).await, [written(Packet::Answer(LAN))]);
    peer.send(0, &p, Packet::Punch(LAN)).await;
    take(&mut p, t).await;
    assert_eq!(p.lanes[&LaneId(1)].at(), Some(peer.addr(1)));
    peer.send(0, &p, Packet::Path(LAN)).await;
    take(&mut p, t).await;
    assert_eq!(p.lanes[&LaneId(1)].at(), Some(peer.addr(0)), "a newer path");
}

/// Only `Path` packets count for which is newest: a fragment sent after
/// a `Path` may come first.
#[tokio::test]
async fn a_watcher_takes_the_newest_path_by_its_number_alone() {
    let t = Instant::now();
    let mut p = plane().await;
    watch(&mut p, Some(PEER));
    let keys = open_at(&mut p, 1, PEER, Role::Watcher, Vec::new(), t);
    let mut peer = Peer::new(keys).await;
    let path = peer.seal(Packet::Path(LAN));
    let piece = fragments(0, Codec::H264, true, &[1; 10])
        .unwrap()
        .next()
        .unwrap();
    let frame = peer.seal(Packet::Fragment(piece));
    peer.send_sealed(0, &p, &frame).await;
    take(&mut p, t).await;
    peer.send_sealed(0, &p, &path).await;
    take(&mut p, t).await;
    assert_eq!(p.lanes[&LaneId(1)].at(), Some(peer.addr(0)), "overtaken");

    let older = peer.seal(Packet::Path(LAN));
    let newer = peer.seal(Packet::Path(LAN));
    peer.send_sealed(1, &p, &newer).await;
    take(&mut p, t).await;
    peer.send_sealed(0, &p, &older).await;
    take(&mut p, t).await;
    assert_eq!(p.lanes[&LaneId(1)].at(), Some(peer.addr(1)), "the newer");
}

fn ended(sharer: UserId, problem: ShareProblem) -> PlaneEvent {
    PlaneEvent::WatchEnded { sharer, problem }
}

/// A lane punches for 1.5 s. Then the sharer asks the server to relay
/// it, and its lane goes quiet, so its watcher no longer counts; a
/// watcher waits 5 s for the relay, then tells the core and closes the
/// lane.
#[tokio::test]
async fn a_lane_punches_for_1_5_s_and_then_asks_for_the_relay() {
    let t = Instant::now();
    let nowhere = vec!["127.0.0.1:9".parse().unwrap()];
    let mut p = plane().await;
    watch(&mut p, Some(PEER));
    share(&mut p, Some(WINDOW));
    open_at(&mut p, 1, PEER, Role::Watcher, nowhere.clone(), t);
    open_at(&mut p, 2, OTHER, sharer(), nowhere, t);
    p.events.clear();
    p.take_msgs();
    p.tick(t + 1480 * MS);
    assert_eq!(p.deadline(), Some(t + 1500 * MS), "still punching");
    p.tick(t + 1500 * MS);
    assert_eq!(
        p.msgs,
        [ClientMsg::Relay(LaneId(2))],
        "only the sharer asks"
    );
    assert_eq!(
        p.events,
        [PlaneEvent::Watchers(Vec::new())],
        "the quiet lane's watcher no longer counts"
    );
    p.events.clear();
    assert!(p.linger.is_some(), "no lane keeps the encoder running");
    p.tick(t + 6499 * MS);
    assert!(p.events.is_empty(), "the watcher waits for the relay");
    p.tick(t + 6500 * MS);
    assert_eq!(
        p.events,
        [
            ended(PEER, ShareProblem::Unreachable),
            PlaneEvent::Watching(None)
        ]
    );
    assert_eq!(p.lanes.keys().collect::<Vec<_>>(), [&LaneId(2)]);
    assert_eq!(p.deadline(), None, "the sharer's lane is quiet");
    assert_eq!(p.msgs.len(), 1, "asked once");
}

/// Once the server relays a lane, both ends punch the server too; the path
/// that opens through it carries the lane, and the sharer's estimate stays
/// under the relay's bound.
#[tokio::test]
async fn a_relayed_lane_punches_the_server_and_holds_its_rate_under_the_bound() {
    let t = Instant::now();
    let nowhere = vec!["127.0.0.1:9".parse().unwrap()];
    let mut p = plane().await;
    share(&mut p, Some(WINDOW));
    let keys = open_at(&mut p, 1, PEER, sharer(), nowhere, t);
    p.tick(t + 1500 * MS);
    p.relayed(LaneId(1), t + 1600 * MS);
    assert_eq!(p.lanes[&LaneId(1)].relay, Relay::Relayed);
    // The relay, which passes on what the watcher sends, stands in for it.
    let mut relay = Peer::new(keys).await;
    p.server = relay.addr(0);
    p.tick(t + 1600 * MS);
    assert_eq!(relay.drain(0).await, [written(Packet::Punch(Via::Relay))]);
    relay.send(0, &p, Packet::Answer(Via::Relay)).await;
    take(&mut p, t + 1610 * MS).await;
    assert_eq!(p.lanes[&LaneId(1)].at(), Some(relay.addr(0)));
    let End::Sharer(s) = &p.lanes[&LaneId(1)].end else {
        panic!("a sharer's lane")
    };
    assert_eq!(s.target(), relay_target(DEFAULT_RELAY_BITRATE));
    assert!(p.encoder.is_some(), "the share goes through the relay");

    let mut w = plane().await;
    watch(&mut w, Some(PEER));
    open_at(&mut w, 2, PEER, Role::Watcher, Vec::new(), t);
    w.tick(t + 1500 * MS);
    w.relayed(LaneId(2), t + 2000 * MS);
    assert_eq!(w.lanes[&LaneId(2)].relay, Relay::Relayed);
    assert_eq!(w.deadline(), Some(t + 2000 * MS), "it punches at once");
    w.tick(t + 3480 * MS);
    let ends = |e: &PlaneEvent| matches!(e, PlaneEvent::WatchEnded { .. });
    assert!(!w.events.iter().any(ends), "punching the relay");
}

/// The server relays no more lanes: the watcher ends its watch and says
/// why; a sharer's lane waits for the watcher to leave.
#[tokio::test]
async fn a_full_relay_ends_the_watch() {
    let t = Instant::now();
    let mut p = plane().await;
    watch(&mut p, Some(PEER));
    share(&mut p, Some(WINDOW));
    open_at(&mut p, 1, PEER, Role::Watcher, Vec::new(), t);
    open_at(&mut p, 2, OTHER, sharer(), Vec::new(), t);
    p.events.clear();
    p.relay_full(LaneId(2));
    p.relay_full(LaneId(1));
    assert_eq!(
        p.events,
        [
            ended(PEER, ShareProblem::RelayFull),
            PlaneEvent::Watching(None)
        ]
    );
    assert_eq!(p.lanes.keys().collect::<Vec<_>>(), [&LaneId(2)]);
}

/// Each end sends along its path every 2 s; a path silent for 6 s is
/// looked for again.
#[tokio::test]
async fn a_path_is_kept_every_2_s_and_looked_for_again_after_6_s_of_silence() {
    let t = Instant::now();
    let (mut p, mut peer) = sharing(t).await;
    peer.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t).await;
    peer.drain(0).await;
    p.tick(t + 1999 * MS);
    assert!(peer.drain(0).await.is_empty());
    p.tick(t + 2000 * MS);
    assert_eq!(peer.drain(0).await, [written(Packet::Path(LAN))]);

    let (mut w, mut sharer) = watching(t).await;
    w.tick(t + 2000 * MS);
    let sent = sharer.drain(0).await;
    assert!(sent.contains(&written(Packet::Punch(LAN))), "the watcher's");

    p.tick(t + 5999 * MS);
    assert_eq!(p.lanes[&LaneId(1)].at(), Some(peer.addr(0)));
    peer.drain(0).await;
    p.tick(t + 6000 * MS);
    assert_eq!(p.lanes[&LaneId(1)].path, None);
    for n in [0, 1] {
        assert_eq!(peer.drain(n).await, [written(Packet::Punch(LAN))], "at {n}");
    }
}

/// Packets one way prove nothing of the way back: only the other end's
/// answer along the path, or the watcher's report, keeps it.
#[tokio::test]
async fn only_an_answer_along_the_path_keeps_it() {
    let t = Instant::now();
    let (mut p, mut peer) = sharing(t).await;
    peer.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t).await;
    for at in [2000, 4000] {
        peer.send(0, &p, Packet::Punch(LAN)).await;
        take(&mut p, t + at * MS).await;
        peer.send(1, &p, Packet::Answer(LAN)).await;
        take(&mut p, t + at * MS).await;
    }
    p.tick(t + 6000 * MS);
    assert_eq!(p.lanes[&LaneId(1)].path, None, "the sharer's");

    let (mut w, mut sharer) = watching(t).await;
    let piece = fragments(0, Codec::H264, true, &[1; 10])
        .unwrap()
        .next()
        .unwrap();
    sharer.send(0, &w, Packet::Fragment(piece)).await;
    take(&mut w, t + 5000 * MS).await;
    w.tick(t + 6000 * MS);
    assert_eq!(w.lanes[&LaneId(1)].path, None, "the watcher's");

    // Answers along the chosen path do refresh liveness for another 6 s.
    let (mut p, mut peer) = sharing(t).await;
    peer.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t).await;
    peer.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t + 4000 * MS).await;
    p.tick(t + 9999 * MS);
    assert_eq!(p.lanes[&LaneId(1)].at(), Some(peer.addr(0)), "sharer kept");
    p.tick(t + 10_000 * MS);
    assert_eq!(p.lanes[&LaneId(1)].path, None, "sharer timed out");

    // A report says what came of the sharer's datagrams: a way there and
    // back, as an answer is.
    let (mut p, mut peer) = sharing(t).await;
    peer.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t).await;
    let ago = howl_proto::feedback_entry(None);
    let report = Packet::Feedback(howl_proto::Feedback::new(0, 0, &ago));
    peer.send(0, &p, report).await;
    take(&mut p, t + 4000 * MS).await;
    p.tick(t + 9999 * MS);
    assert_eq!(p.lanes[&LaneId(1)].at(), Some(peer.addr(0)), "a report");

    let (mut w, mut sharer) = watching(t).await;
    sharer.send(0, &w, Packet::Path(LAN)).await;
    take(&mut w, t + 4000 * MS).await;
    w.tick(t + 9999 * MS);
    assert_eq!(
        w.lanes[&LaneId(1)].at(),
        Some(sharer.addr(0)),
        "watcher kept"
    );
    w.tick(t + 10_000 * MS);
    assert_eq!(w.lanes[&LaneId(1)].path, None, "watcher timed out");
}

/// An answer to the punching that a silent path starts gives a path for
/// another 6 s, and that punching ends 1.5 s after it starts.
#[tokio::test]
async fn a_path_looked_for_again_is_found_anew_or_given_up_in_1_5_s() {
    let t = Instant::now();
    let (mut p, mut peer) = sharing(t).await;
    peer.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t).await;
    p.tick(t + 6000 * MS);
    peer.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t + 6100 * MS).await;
    p.tick(t + 6101 * MS);
    assert_eq!(p.lanes[&LaneId(1)].at(), Some(peer.addr(0)), "anew");

    let (mut w, _sharer) = watching(t).await;
    w.tick(t + 6000 * MS);
    w.events.clear();
    w.tick(t + 7480 * MS);
    assert!(w.events.is_empty(), "still punching");
    assert_eq!(w.deadline(), Some(t + 7500 * MS));
    w.tick(t + 7500 * MS);
    w.tick(t + 12_500 * MS);
    assert_eq!(w.events[0], ended(PEER, ShareProblem::Unreachable));
}

/// The core asks again for a watch whose lane found no path, while it
/// waits for the sharer: the server closes the lane it holds and opens a
/// new one, which the plane takes.
#[tokio::test]
async fn a_watch_asked_again_after_its_lane_ended_gets_a_new_lane() {
    let t = Instant::now();
    let (mut w, _sharer) = watching(t).await;
    w.tick(t + 6000 * MS);
    w.tick(t + 7500 * MS);
    w.tick(t + 12_500 * MS);
    assert!(w.events.contains(&ended(PEER, ShareProblem::Unreachable)));
    assert!(w.lanes.is_empty());
    w.take_msgs();
    let watch = Some(target(PEER));
    w.command(ToPlane::Watch { watch, request: 1 });
    let [ClientMsg::Unwatch, ClientMsg::Watch { share, hello, .. }] = w.msgs[..] else {
        panic!("{:?}", w.msgs)
    };
    assert_eq!(share, PEER_SHARE);
    assert!(hello.is_some(), "a handshake of its own");
    open_at(&mut w, 2, PEER, Role::Watcher, Vec::new(), t + 12_500 * MS);
    assert!(w.lanes.contains_key(&LaneId(2)), "the new lane");
}

/// A watcher no path reaches does not keep the capture running, and starts
/// it again if a path is found later.
#[tokio::test]
async fn the_encoder_stops_when_no_watcher_is_reached() {
    let t = Instant::now();
    let nowhere = vec!["127.0.0.1:9".parse().unwrap()];
    let mut p = plane().await;
    share(&mut p, Some(WINDOW));
    let keys = open_at(&mut p, 1, PEER, sharer(), nowhere, t);
    let mut peer = Peer::new(keys).await;
    assert!(p.encoder.is_some());
    p.tick(t + 1500 * MS);
    let linger = p.deadline().expect("it lingers");
    p.tick(linger - MS);
    assert!(p.encoder.is_some());
    p.tick(linger);
    assert!(p.encoder.is_none());

    peer.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, linger + MS).await;
    assert!(p.encoder.is_some(), "restarts when a path is found");
}

/// The core hears who sees this user's share: each watcher whose lane
/// has a path or looks for one, until the lane closes or gives up.
#[tokio::test]
async fn the_core_hears_who_sees_the_share() {
    let t = Instant::now();
    let nowhere = vec!["127.0.0.1:9".parse().unwrap()];
    let mut p = plane().await;
    share(&mut p, Some(WINDOW));
    open_at(&mut p, 1, PEER, sharer(), nowhere, t);
    open_at(&mut p, 2, OTHER, sharer(), Vec::new(), t + 100 * MS);
    let last = |p: &mut Plane| {
        let mut told = p.events.drain(..).filter_map(|e| match e {
            PlaneEvent::Watchers(w) => Some(w),
            _ => None,
        });
        told.next_back()
    };
    assert_eq!(last(&mut p), Some(vec![OTHER, PEER]), "by their ids");
    p.close(LaneId(2));
    assert_eq!(last(&mut p), Some(vec![PEER]));
    p.tick(t + 1500 * MS);
    assert_eq!(last(&mut p), Some(vec![]), "no path reached it");
    p.tick(t + 1600 * MS);
    assert_eq!(last(&mut p), None, "told once");
}

/// A camera paused in the background runs no encoder and keeps its
/// watcher's lane; back in front it starts again, and tells the server
/// each time.
#[tokio::test]
async fn a_paused_share_stops_the_encoder_and_keeps_its_watchers() {
    let t = Instant::now();
    let (mut p, mut watcher) = sharing(t).await;
    watcher.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t).await;
    p.take_msgs();
    let camera = ShareSource::Camera(crate::view::Lens::Front);
    let pause = |p: &mut Bound, paused| {
        let share = Some((MY_SHARE, camera.clone()));
        p.command(ToPlane::Share {
            share,
            shape: Shape::default(),
            paused,
            request: 1,
        });
    };
    pause(&mut p, true);
    assert!(p.encoder.is_none());
    assert!(p.lanes.contains_key(&LaneId(1)));
    let told = |p: &mut Bound| match p.take_msgs()[..] {
        [
            ClientMsg::Share {
                id, kind, paused, ..
            },
        ] => {
            assert_eq!(id, MY_SHARE, "the core's");
            (kind, paused)
        }
        ref other => panic!("{other:?}"),
    };
    assert_eq!(told(&mut p), (ShareKind::Camera, true));
    pause(&mut p, false);
    assert!(p.encoder.is_some(), "back in front");
    assert_eq!(told(&mut p), (ShareKind::Camera, false));
}

/// A frame of this user's share goes to its watchers, never to the
/// sharer this user watches.
#[tokio::test]
async fn frames_go_only_to_watchers() {
    let t = Instant::now();
    let (mut p, mut watcher) = sharing(t).await;
    watcher.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t).await;
    watch(&mut p, Some(OTHER));
    let keys = open_at(&mut p, 2, OTHER, Role::Watcher, Vec::new(), t);
    let mut sharer = Peer::new(keys).await;
    sharer.send(0, &p, Packet::Path(LAN)).await;
    take(&mut p, t).await;
    watcher.drain(0).await;
    sharer.drain(0).await;

    let frame = VideoFrame {
        codec: Codec::H264,
        keyframe: true,
        data: vec![7; 10],
    };
    p.captured(Ok(Item::Frame(0, top(frame))), t);
    assert_eq!(watcher.drain(0).await.len(), 1, "one fragment");
    assert!(sharer.drain(0).await.is_empty());

    p.captured(Ok(Item::Sound(9, b"opus".to_vec())), t);
    let sound = Packet::Sound(Sound {
        frame: 9,
        data: b"opus",
    });
    assert_eq!(watcher.drain(0).await, [written(sound)], "the sound too");
    assert!(sharer.drain(0).await.is_empty());
}

/// Once the user turns the share's sound off, no sound goes out, even
/// what the capture still hands on.
#[tokio::test]
async fn no_sound_goes_once_it_is_off() {
    let t = Instant::now();
    let (mut p, mut watcher) = sharing(t).await;
    watcher.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t).await;
    watcher.drain(0).await;
    p.command(ToPlane::Sound(false));
    p.captured(Ok(Item::Sound(9, b"opus".to_vec())), t);
    assert!(watcher.drain(0).await.is_empty());
    p.command(ToPlane::Sound(true));
    p.captured(Ok(Item::Sound(10, b"opus".to_vec())), t);
    assert_eq!(watcher.drain(0).await.len(), 1, "on again");
}

/// The watcher hands each packet of the share's sound on with how late
/// the picture comes, which the sound waits for.
#[tokio::test]
async fn a_watcher_hands_on_the_sound_with_the_pictures_lag() {
    let t = Instant::now();
    let (mut p, mut peer) = watching(t).await;
    let sound = |frame| {
        Packet::Sound(Sound {
            frame,
            data: b"opus",
        })
    };
    peer.send(0, &p, sound(1)).await;
    let heard = take(&mut p, t).await.expect("the sound");
    assert_eq!((heard.frame, &heard.packet[..]), (1, &b"opus"[..]));
    assert_eq!(heard.picture, Duration::ZERO, "no picture yet");

    let data = vec![1; 2 * MAX_FRAGMENT];
    for (part, at) in fragments(0, Codec::H264, true, &data).unwrap().zip([0, 40]) {
        peer.send(0, &p, Packet::Fragment(part)).await;
        assert_eq!(take(&mut p, t + at * MS).await, None);
    }
    peer.send(0, &p, sound(2)).await;
    let heard = take(&mut p, t + 50 * MS).await.expect("the sound");
    assert_eq!(heard.picture, 40 * MS);
}

/// Only a watcher of this user's share may ask it for a keyframe.
#[tokio::test]
async fn a_keyframe_request_from_the_watched_sharer_is_ignored() {
    let t = Instant::now();
    let (mut p, mut peer) = watching(t).await;
    share(&mut p, Some(WINDOW));
    peer.send(0, &p, Packet::Keyframe).await;
    take(&mut p, t + 10 * MS).await;
    assert!(p.encoder.is_none(), "no watcher of this share");
}

/// A frame still not whole 200 ms after its newest fragment is lost, and
/// the watcher asks for a keyframe.
#[tokio::test]
async fn a_frame_not_whole_in_time_makes_the_watcher_ask() {
    let t = Instant::now();
    let (mut p, mut peer) = watching(t).await;
    p.tick(t);
    assert_eq!(
        peer.drain(0).await,
        [written(Packet::Keyframe)],
        "the first"
    );
    let key = [1u8; 10];
    let frame = fragments(0, Codec::H264, true, &key)
        .unwrap()
        .next()
        .unwrap();
    peer.send(0, &p, Packet::Fragment(frame)).await;
    take(&mut p, t + 10 * MS).await;
    let half = vec![2u8; 2 * MAX_FRAGMENT];
    let first = fragments(1, Codec::H264, false, &half)
        .unwrap()
        .next()
        .unwrap();
    peer.send(0, &p, Packet::Fragment(first)).await;
    take(&mut p, t + 300 * MS).await;
    assert_eq!(p.deadline(), Some(t + 500 * MS));
    p.tick(t + 499 * MS);
    assert!(peer.drain(0).await.is_empty());
    p.tick(t + 500 * MS);
    assert_eq!(peer.drain(0).await, [written(Packet::Keyframe)]);
}

/// A watcher keeps the share to go back in, and asks for a keyframe as a
/// frame comes 12 s into the frames since its newest, so a seek decodes
/// at most about that much.
#[tokio::test]
async fn a_watcher_asks_for_the_keyframe_a_sharer_is_late_with() {
    let t = Instant::now();
    let (mut p, mut peer) = watching(t).await;
    let asked = |got: Vec<Vec<u8>>| got.contains(&written(Packet::Keyframe));
    let frames = [0, 100, 5_000, 10_000, 12_099, 12_100].map(|ms| t + ms * MS);
    for (number, at) in (0..).zip(frames) {
        // The sharer's path stays.
        peer.send(0, &p, Packet::Path(LAN)).await;
        take(&mut p, at).await;
        let data = [number as u8; 4];
        let part = fragments(number, Codec::H264, number == 0, &data)
            .unwrap()
            .next()
            .unwrap();
        peer.send(0, &p, Packet::Fragment(part)).await;
        take(&mut p, at).await;
        assert_eq!(asked(peer.drain(0).await), at == frames[5], "{number}");
    }
}

/// A layer makes no keyframe unasked, however long since its newest: a
/// watcher that keeps the share to go back in asks for one.
#[tokio::test]
async fn a_layer_makes_no_keyframe_unasked() {
    let t = Instant::now();
    let video = LayeredPreviews::default();
    let keys = video.1.clone();
    let (mut p, _peers) = layered_on(Arc::new(video), t, Shape::default()).await;
    each_layer(&mut p, 0, true, t);
    for s in [1, 11, 30] {
        each_layer(&mut p, s, false, t + s * S);
        p.tick(t + s * S);
    }
    assert!(top_layer(&p).is_some_and(|l| l.running), "still shares");
    assert!(!asks(&p, &keys).await.contains(&0));
}

/// Two watchers that ask for a keyframe at once get one: the second ask
/// went before the first's keyframe could reach its watcher. An ask
/// that comes later gets the next keyframe.
#[tokio::test]
async fn watchers_that_ask_at_once_get_one_keyframe() {
    let t = Instant::now();
    let video = LayeredPreviews::default();
    let keys = video.1.clone();
    let (mut p, [mut one, mut two]) = layered_on(Arc::new(video), t, Shape::default()).await;
    each_layer(&mut p, 0, true, t);
    let on = |p: &Bound, id| match &p.lanes[&LaneId(id)].end {
        End::Sharer(s) => s.choice.target(),
        End::Watcher(_) => None,
    };
    assert_eq!([on(&p, 1), on(&p, 2)], [Some(0); 2]);
    let asked = async |p: &mut Bound, now| {
        p.tick(now);
        asks(p, &keys).await.iter().filter(|&&l| l == 0).count()
    };
    let at = t + 5 * S;
    one.send(0, &p, Packet::Keyframe).await;
    take(&mut p, at).await;
    two.send(0, &p, Packet::Keyframe).await;
    take(&mut p, at + 10 * MS).await;
    assert_eq!(asked(&mut p, at + S).await, 1);

    two.send(0, &p, Packet::Keyframe).await;
    take(&mut p, at + 2 * S).await;
    assert_eq!(asked(&mut p, at + 3 * S).await, 1, "asks again");
}

/// The core hears where the watch plays as the user moves it.
#[tokio::test]
async fn a_watcher_tells_where_it_plays() {
    let t = Instant::now();
    let (mut p, mut peer) = watching(t).await;
    let key = fragments(0, Codec::H264, true, b"i")
        .unwrap()
        .next()
        .unwrap();
    peer.send(0, &p, Packet::Fragment(key)).await;
    take(&mut p, t).await;
    p.events.clear();
    p.command(ToPlane::Transport(Transport::Pause));
    let paused = Playback::Behind {
        seconds: 0,
        paused: true,
    };
    assert_eq!(p.events, [PlaneEvent::Playback(paused)]);
    p.events.clear();
    p.command(ToPlane::Transport(Transport::Live));
    assert_eq!(p.events, [PlaneEvent::Playback(Playback::Live)]);
    p.events.clear();
    p.command(ToPlane::Transport(Transport::Live));
    assert_eq!(p.events, [], "no change");
}

/// The core hears the size of the picture that shows: another layer of it
/// changes nothing, though a nearly square one is square there, and a
/// sharer whose phone turns changes it as the turned picture shows, not
/// as it comes, for a watch behind live.
#[tokio::test]
async fn a_watcher_tells_the_size_of_the_picture_that_shows() {
    let t = Instant::now();
    let (mut p, mut peer) = watching(t).await;
    let mut show = async |p: &mut Bound, frame: u32, size: (u32, u32), at: Instant| {
        let data = crate::harness::keyframe_of(size, 0);
        let key = fragments(frame, Codec::H264, true, &data).unwrap().next();
        peer.send(0, p, Packet::Fragment(key.unwrap())).await;
        take(p, at).await;
        p.tick(at);
    };
    let told = |p: &mut Bound| -> Vec<(u32, u32)> {
        let events = p.events.drain(..);
        events
            .filter_map(|e| match e {
                PlaneEvent::Size(w, h) => Some((w, h)),
                _ => None,
            })
            .collect()
    };
    show(&mut p, 0, (1002, 1000), t).await;
    assert_eq!(told(&mut p), [(1002, 1000)]);
    show(&mut p, 1, (720, 720), t).await;
    assert_eq!(told(&mut p), [], "another layer");
    show(&mut p, 2, (1080, 1920), t).await;
    assert_eq!(told(&mut p), [(1080, 1920)], "turned");

    p.command(ToPlane::Transport(Transport::Pause));
    show(&mut p, 3, (1920, 1080), t + S).await;
    assert_eq!(told(&mut p), [], "not shown yet");
    p.command(ToPlane::Transport(Transport::Live));
    assert_eq!(told(&mut p), [(1920, 1080)]);
}

/// The core hears how far back the watch can go once each whole second,
/// also of a still picture: up as it is kept, and 0 once a trim lets go
/// of it all.
#[tokio::test]
async fn a_watcher_tells_how_far_back_it_can_go() {
    let t = Instant::now();
    let (mut p, mut peer) = watching(t).await;
    let told = |p: &mut Bound| -> Vec<u32> {
        let events = p.events.drain(..);
        events
            .filter_map(|e| match e {
                PlaneEvent::Reach(seconds) => Some(seconds),
                _ => None,
            })
            .collect()
    };
    let key = fragments(0, Codec::H264, true, b"i")
        .unwrap()
        .next()
        .unwrap();
    peer.send(0, &p, Packet::Fragment(key)).await;
    take(&mut p, t).await;
    p.tick(t);
    assert_eq!(told(&mut p), [0; 0], "nothing to go back to yet");
    let mut now = t;
    while now < t + 5_500 * MS {
        // The sharer's path stays.
        if now >= t + 3 * S {
            peer.send(0, &p, Packet::Path(LAN)).await;
            take(&mut p, now).await;
        }
        now = p.deadline().expect("a watch").max(now + MS);
        p.tick(now);
    }
    assert_eq!(told(&mut p), [1, 2, 3, 4, 5]);
    let End::Watcher(watch) = &mut p.lanes.get_mut(&LaneId(1)).unwrap().end else {
        panic!("the watcher's lane")
    };
    let large = VideoFrame {
        codec: Codec::H264,
        keyframe: false,
        data: vec![0; 17 << 20],
    };
    watch.rewind.push(large, false, now);
    p.tick(now);
    p.tick(now + MS);
    assert_eq!(told(&mut p), [0]);
}

/// A frame may fail in the decoder after `decode` returned, and a still
/// window sends no next frame. So the failure itself wakes the link's
/// task, whose tick asks for a keyframe.
#[tokio::test]
async fn a_frame_that_fails_later_wakes_the_watcher_to_ask() {
    let t = Instant::now();
    let (mut p, mut peer) = watching(t).await;
    p.tick(t);
    assert_eq!(
        peer.drain(0).await,
        [written(Packet::Keyframe)],
        "the first"
    );
    let key = fragments(0, Codec::H264, true, b"late")
        .unwrap()
        .next()
        .unwrap();
    peer.send(0, &p, Packet::Fragment(key)).await;
    take(&mut p, t + 10 * MS).await;
    let woken = timeout(Duration::from_secs(1), p.wake.notified());
    woken.await.expect("the failure wakes the link's task");
    p.tick(t + 250 * MS);
    assert_eq!(peer.drain(0).await, [written(Packet::Keyframe)]);
}

/// The core hears of a watcher lane as it opens, not ready while it
/// looks for a path, and ready once the sharer's `Path` comes, so the
/// app tells a share that loads from one that plays.
#[tokio::test]
async fn a_watcher_lane_is_ready_once_the_sharers_path_comes() {
    let t = Instant::now();
    let mut p = plane().await;
    watch(&mut p, Some(PEER));
    let keys = open_at(&mut p, 1, PEER, Role::Watcher, Vec::new(), t);
    assert_eq!(p.events, [PlaneEvent::Watching(Some((PEER, false)))]);
    p.events.clear();
    let mut peer = Peer::new(keys).await;
    let told = |p: &mut Bound| {
        let events = p.events.drain(..);
        let told = events.filter(|e| matches!(e, PlaneEvent::Watching(_)));
        told.collect::<Vec<_>>()
    };
    peer.send(0, &p, Packet::Punch(LAN)).await;
    take(&mut p, t).await;
    assert_eq!(told(&mut p), [], "a punch is no path");
    peer.send(0, &p, Packet::Path(LAN)).await;
    take(&mut p, t).await;
    assert_eq!(told(&mut p), [PlaneEvent::Watching(Some((PEER, true)))]);
}

/// The send stats name the watchers the core hears of: one whose lane
/// still looks for a path is among them.
#[tokio::test]
async fn the_send_stats_name_a_watcher_whose_lane_still_looks_for_a_path() {
    let t = Instant::now();
    let nowhere = vec!["127.0.0.1:9".parse().unwrap()];
    let mut p = plane().await;
    share(&mut p, Some(WINDOW));
    p.command(ToPlane::Stats(true));
    open_at(&mut p, 1, PEER, sharer(), nowhere, t);
    p.tick(t + 1100 * MS);
    assert!(p.lanes[&LaneId(1)].path.is_none(), "it still looks");
    let watchers = (p.events.iter()).rev().find_map(|e| match e {
        PlaneEvent::Watchers(w) => Some(w.clone()),
        _ => None,
    });
    assert_eq!(watchers, Some(vec![PEER]));
    let send = (p.events.iter()).rev().find_map(|e| match e {
        PlaneEvent::Stats(s) => s.send.clone(),
        _ => None,
    });
    let named: Vec<_> = send
        .expect("send stats")
        .watchers
        .iter()
        .map(|w| w.user)
        .collect();
    assert_eq!(named, [PEER]);
}

/// What the plane put to the server about watching: the share of each
/// `Watch`, `None` for an `Unwatch`.
fn asked(p: &mut Bound) -> Vec<Option<ShareId>> {
    let msgs = p.take_msgs();
    (msgs.into_iter())
        .filter_map(|m| match m {
            ClientMsg::Watch { share, .. } => Some(Some(share)),
            ClientMsg::Unwatch => Some(None),
            _ => None,
        })
        .collect()
}

fn ask(p: &mut Bound, sharer: Option<UserId>, request: u64) {
    let watch = sharer.map(target);
    p.command(ToPlane::Watch { watch, request });
}

/// The server answers a `Watch` with a lane, a refusal, or nothing when
/// it holds that lane already. So the plane has one on its way at a time,
/// then asks for the newest, and the core hears only of a refusal of the
/// sharer it still wants.
#[tokio::test]
async fn one_watch_is_asked_at_a_time_and_the_newest_wins() {
    let mut p = plane().await;
    p.refused(ShareRefusal::NotSharing(PEER_SHARE));
    ask(&mut p, Some(PEER), 1);
    ask(&mut p, Some(OTHER), 2);
    assert_eq!(asked(&mut p), [Some(PEER_SHARE)]);
    p.refused(ShareRefusal::TooManyWatchers(PEER_SHARE));
    assert_eq!(asked(&mut p), [Some(OTHER_SHARE)]);
    ask(&mut p, Some(PEER), 3);
    p.refused(ShareRefusal::NotSharing(OTHER_SHARE));
    assert_eq!(asked(&mut p), [Some(PEER_SHARE)]);
    assert!(p.events.is_empty(), "{:?}", p.events);
    let why = ShareRefusal::TooManyWatchers(PEER_SHARE);
    p.refused(why);
    assert_eq!(p.events, [PlaneEvent::WatchRefused { why, request: 3 }]);
    assert_eq!(asked(&mut p), [], "it holds no lane");
}

/// The lane of an older request is the watch until the server answers
/// the newer one; after a refusal it stays, and a stop closes it.
#[tokio::test]
async fn a_lane_that_comes_late_stays_if_the_newer_watch_is_refused() {
    let mut p = plane().await;
    ask(&mut p, Some(PEER), 1);
    ask(&mut p, Some(OTHER), 2);
    assert_eq!(asked(&mut p), [Some(PEER_SHARE)]);
    open(&mut p, 1, PEER, Role::Watcher);
    assert_eq!(p.events, [PlaneEvent::Watching(Some((PEER, false)))]);
    assert_eq!(asked(&mut p), [Some(OTHER_SHARE)]);
    p.events.clear();
    let why = ShareRefusal::NotSharing(OTHER_SHARE);
    p.refused(why);
    assert_eq!(p.events, [PlaneEvent::WatchRefused { why, request: 2 }]);
    p.refused(ShareRefusal::TooManyWatchers(PEER_SHARE));
    assert_eq!(p.events.len(), 1, "no refusal of a watch not asked");
    assert_eq!(asked(&mut p), []);
    ask(&mut p, None, 3);
    assert_eq!(asked(&mut p), [None]);
}

#[tokio::test]
async fn a_stop_while_a_watch_is_on_its_way_closes_the_lane_it_opens() {
    let mut p = plane().await;
    ask(&mut p, Some(PEER), 1);
    ask(&mut p, None, 2);
    assert_eq!(asked(&mut p), [Some(PEER_SHARE)]);
    open(&mut p, 1, PEER, Role::Watcher);
    assert!(p.lanes.is_empty() && p.events.is_empty());
    assert_eq!(asked(&mut p), [None]);

    // Stopping while switching to another sharer still closes the kept lane
    // if the switch is refused.
    ask(&mut p, Some(PEER), 3);
    open(&mut p, 2, PEER, Role::Watcher);
    asked(&mut p);
    ask(&mut p, Some(OTHER), 4);
    assert_eq!(asked(&mut p), [Some(OTHER_SHARE)]);
    ask(&mut p, None, 5);
    assert_eq!(asked(&mut p), [], "waits for the switch answer");
    p.refused(ShareRefusal::NotSharing(OTHER_SHARE));
    assert_eq!(asked(&mut p), [None], "closes the lane the server kept");
}

/// A lane this end gave up the server still holds; one the server closed
/// it does not.
#[tokio::test]
async fn a_lane_given_up_is_closed_at_the_server_before_it_is_asked_again() {
    let t = Instant::now();
    let nowhere = vec!["127.0.0.1:9".parse().unwrap()];
    let mut p = plane().await;
    ask(&mut p, Some(PEER), 1);
    open_at(&mut p, 1, PEER, Role::Watcher, nowhere, t);
    p.tick(t + 1500 * MS);
    p.tick(t + 6500 * MS);
    assert_eq!(p.events[1], ended(PEER, ShareProblem::Unreachable));
    asked(&mut p);
    ask(&mut p, Some(PEER), 2);
    assert_eq!(asked(&mut p), [None, Some(PEER_SHARE)]);

    open(&mut p, 2, PEER, Role::Watcher);
    p.close(LaneId(2));
    ask(&mut p, None, 3);
    assert_eq!(asked(&mut p), [], "the server closed it");
}

/// Shows what it decodes of this user's own share: each frame's data. A
/// frame that says "bad" fails as `decode` takes it.
#[derive(Default)]
struct Previews(Arc<Mutex<Vec<Vec<u8>>>>);

impl Video for Previews {
    fn decodes(&self) -> Codecs {
        [Codec::H264].into_iter().collect()
    }

    fn preview(&self, failed: Failed) -> Box<dyn Decoding> {
        struct Shows(Arc<Mutex<Vec<Vec<u8>>>>, Failed);
        impl Decoding for Shows {
            fn decode(&mut self, frame: VideoFrame) {
                match &frame.data[..] {
                    b"bad" => (self.1)(),
                    _ => self.0.lock().unwrap().push(frame.data),
                }
            }

            fn skim(&mut self, _: VideoFrame) -> bool {
                unreachable!("a preview shows each frame")
            }
        }
        Box::new(Shows(self.0.clone(), failed))
    }
}

/// A plane whose device previews into what it returns.
async fn previewing() -> (Bound, Arc<Mutex<Vec<Vec<u8>>>>) {
    let video = Previews::default();
    let shown = video.0.clone();
    (Bound::new(Arc::new(video)).await, shown)
}

fn frame(keyframe: bool, data: &[u8]) -> Captured {
    let frame = VideoFrame {
        codec: Codec::H264,
        keyframe,
        data: data.to_vec(),
    };
    Ok(Item::Frame(
        0,
        LayerFrame {
            layer: 0,
            size: (1920, 1080),
            frame,
        },
    ))
}

fn previews(p: &mut Plane) -> Vec<bool> {
    (p.events.drain(..))
        .filter_map(|e| match e {
            PlaneEvent::Previewing(on) => Some(on),
            _ => None,
        })
        .collect()
}

/// The user sees their own share with no one watching: the preview keeps
/// the encoder running, and its frames decode on this device. Off again,
/// the encoder stops as when the last watcher leaves.
#[tokio::test]
async fn a_preview_runs_the_encoder_with_no_watcher_and_shows_its_frames() {
    let t = Instant::now();
    let (mut p, shown) = previewing().await;
    p.command(ToPlane::Preview(true));
    assert!(p.encoder.is_none(), "nothing shared yet");
    assert!(previews(&mut p).is_empty());
    share(&mut p, Some(WINDOW));
    assert!(p.encoder.is_some());
    assert_eq!(previews(&mut p), [true]);
    p.captured(frame(true, b"i"), t);
    p.captured(frame(false, b"p"), t);
    assert_eq!(*shown.lock().unwrap(), [b"i".to_vec(), b"p".to_vec()]);

    p.command(ToPlane::Preview(false));
    assert_eq!(previews(&mut p), [false]);
    p.captured(frame(false, b"late"), t);
    assert_eq!(shown.lock().unwrap().len(), 2, "no longer shown");
    let linger = p.deadline().expect("it lingers");
    p.tick(linger);
    assert!(p.encoder.is_none());
}

/// A preview whose frame fails shows nothing until a keyframe, and asks
/// the encoder for one; a new encoder needs no asking.
#[tokio::test]
async fn a_preview_waits_for_a_keyframe_and_asks_for_one() {
    let t = Instant::now();
    let (mut p, shown) = previewing().await;
    share(&mut p, Some(WINDOW));
    p.command(ToPlane::Preview(true));
    p.captured(frame(true, b"i"), t);
    p.captured(frame(false, b"p"), t);
    assert!(
        !top_layer(&p).unwrap().keys.wanted,
        "a new encoder starts with a keyframe"
    );

    p.captured(frame(false, b"bad"), t);
    p.captured(frame(false, b"p"), t + MS);
    assert!(top_layer(&p).unwrap().keys.wanted, "asks");
    p.tick(t + KEY_GAP);
    assert!(!top_layer(&p).unwrap().keys.wanted, "asked");
    p.captured(frame(true, b"i2"), t + KEY_GAP + MS);
    assert_eq!(
        *shown.lock().unwrap(),
        [b"i".to_vec(), b"p".to_vec(), b"i2".to_vec()],
        "nothing between the failure and the keyframe"
    );
}

/// A paused camera runs no encoder, so the preview shows nothing until
/// the share goes on.
#[tokio::test]
async fn a_paused_share_has_no_preview() {
    let (mut p, _) = previewing().await;
    share(&mut p, Some(WINDOW));
    p.command(ToPlane::Preview(true));
    assert_eq!(previews(&mut p), [true]);
    p.command(ToPlane::Share {
        share: Some((MY_SHARE, WINDOW)),
        shape: Shape::default(),
        paused: true,
        request: 1,
    });
    assert_eq!(previews(&mut p), [false]);
    p.command(ToPlane::Share {
        share: Some((MY_SHARE, WINDOW)),
        shape: Shape::default(),
        paused: false,
        request: 2,
    });
    assert_eq!(previews(&mut p), [true], "on again");
}

/// Encodes three layers, as a Mac does, and decodes as `Accepting`.
struct Layered;

impl Video for Layered {
    fn decodes(&self) -> Codecs {
        Accepting.decodes()
    }

    fn layers(&self) -> usize {
        3
    }
}

const SIZES: [(u32, u32); 3] = [(3840, 2160), (1920, 1080), (1280, 720)];

fn original() -> Shape {
    Shape {
        quality: ShareQuality::Original,
        ..Shape::default()
    }
}

/// This user shares in three layers with `PEER` and `OTHER`, each lane
/// with a path, at `t`.
async fn layered(t: Instant, shape: Shape) -> (Bound, [Peer; 2]) {
    layered_on(Arc::new(Layered), t, shape).await
}

/// As `layered`, on `video`.
async fn layered_on(video: Arc<dyn Video>, t: Instant, shape: Shape) -> (Bound, [Peer; 2]) {
    let mut p = Bound::new(video).await;
    p.command(ToPlane::Share {
        share: Some((MY_SHARE, WINDOW)),
        shape,
        paused: false,
        request: 0,
    });
    let mut peers = Vec::new();
    for (id, user) in [(1, PEER), (2, OTHER)] {
        let keys = open_at(&mut p, id, user, sharer(), Vec::new(), t);
        let mut peer = Peer::new(keys).await;
        peer.send(0, &p, Packet::Answer(LAN)).await;
        take(&mut p, t).await;
        peer.drain_all(0).await;
        peers.push(peer);
    }
    let Ok(peers) = peers.try_into() else {
        unreachable!()
    };
    (p, peers)
}

/// One frame of each layer, each marked with its layer.
fn each_layer(p: &mut Bound, number: u32, keyframe: bool, now: Instant) {
    for (layer, size) in SIZES.into_iter().enumerate() {
        let frame = VideoFrame {
            codec: Codec::H264,
            keyframe,
            data: vec![layer as u8; 10],
        };
        let layer = layer as u8;
        p.captured(
            Ok(Item::Frame(number, LayerFrame { layer, size, frame })),
            now,
        );
    }
}

/// The marks of the frames that came, and the newest offer.
async fn got(peer: &mut Peer) -> (Vec<u8>, Option<Offer>) {
    let (mut marks, mut offer) = (Vec::new(), None);
    for plain in peer.drain_all(0).await {
        match Packet::parse(&plain) {
            Some(Packet::Fragment(f)) => marks.push(f.data[0]),
            Some(Packet::Offer(o)) => offer = Some(o),
            _ => {}
        }
    }
    (marks, offer)
}

fn cap_lane(p: &mut Bound, id: u32, bps: u32, t: Instant) {
    let End::Sharer(s) = &mut p.lanes.get_mut(&LaneId(id)).unwrap().end else {
        panic!("a sharer's lane")
    };
    s.send = Sending::new(s.decodes, None, t);
    s.cap(bps);
}

/// A slow watcher who keeps up with the smallest layer keeps watching
/// while the share runs, and while it pauses: with no layer to measure
/// it by, no one is too slow.
#[tokio::test]
async fn a_pause_drops_no_watcher_as_too_slow() {
    let t = Instant::now();
    let (mut p, [mut slow, _]) = layered(t, original()).await;
    each_layer(&mut p, 0, true, t);
    cap_lane(&mut p, 1, 1_000_000, t);
    // Its answers keep the path.
    async fn keep(p: &mut Bound, slow: &mut Peer, now: Instant) {
        slow.send(0, p, Packet::Answer(LAN)).await;
        take(p, now).await;
        p.tick(now);
    }
    for s in 0..=6 {
        keep(&mut p, &mut slow, t + Duration::from_secs(s)).await;
    }
    let dropped = |p: &Bound| match &p.lanes[&LaneId(1)].end {
        End::Sharer(s) => s.dropped,
        End::Watcher(_) => panic!("a sharer's lane"),
    };
    assert!(!dropped(&p), "the 720p layer carries it");
    p.command(ToPlane::Share {
        share: Some((MY_SHARE, WINDOW)),
        shape: original(),
        paused: true,
        request: 1,
    });
    assert!(p.encoder.is_none());
    for s in 7..=14 {
        keep(&mut p, &mut slow, t + Duration::from_secs(s)).await;
    }
    assert!(!dropped(&p), "still a watcher");
    let too_slow = written(Packet::TooSlow);
    assert!(!slow.drain_all(0).await.contains(&too_slow));
}

/// A watcher whose path carries less than an encoder's lowest bitrate is
/// too slow, however small the share: the encoder would send more than
/// the path takes, and the lane would drop frame after frame.
#[tokio::test]
async fn a_watcher_under_the_encoders_lowest_bitrate_is_too_slow() {
    let t = Instant::now();
    let shape = Shape {
        quality: ShareQuality::P720,
        fps: ShareFps::F15,
        ..Shape::default()
    };
    for (bps, slow) in [(400_000, true), (600_000, false)] {
        let (mut p, [mut one, _]) = layered(t, shape).await;
        p.plane.set_relay(DEFAULT_RELAY_BITRATE, 0);
        layers_of(&mut p, &SIZES[2..], 0, true, t);
        cap_lane(&mut p, 1, bps, t);
        for s in 0..=11 {
            // Its answers keep the path.
            one.send(0, &p, Packet::Answer(LAN)).await;
            take(&mut p, t + s * S).await;
            p.tick(t + s * S);
        }
        let too_slow = written(Packet::TooSlow);
        assert_eq!(one.drain_all(0).await.contains(&too_slow), slow, "{bps}");
    }
}

/// Under 自动 each lane gets the largest layer its estimate carries, at
/// that layer's keyframe; a layer no lane gets pauses, and each watcher
/// hears which layer it gets.
#[tokio::test]
async fn auto_gives_each_lane_the_layer_its_estimate_carries() {
    let t = Instant::now();
    let shape = Shape {
        bitrate: ShareBitrate::M8,
        ..original()
    };
    let (mut p, [mut fast, mut slow]) = layered(t, shape).await;
    cap_lane(&mut p, 2, 400_000, t);
    each_layer(&mut p, 0, true, t);
    let (marks, offer) = got(&mut fast).await;
    assert_eq!(marks, [0], "the top layer's keyframe");
    let offer = offer.expect("an offer");
    let sizes: Vec<_> = SIZES.map(|(w, h)| (w as u16, h as u16)).into();
    assert_eq!((offer.layers(), offer.on), (&sizes[..], Some(0)));
    got(&mut slow).await;

    let later = t + Duration::from_secs(2);
    p.weigh(later);
    each_layer(&mut p, 1, true, later);
    each_layer(&mut p, 2, false, later);
    assert_eq!(got(&mut fast).await.0, [0, 0]);
    let (marks, offer) = got(&mut slow).await;
    // Its pacer may still hold a frame of the top layer.
    assert!(marks.ends_with(&[2, 2]) && !marks.contains(&1), "{marks:?}");
    assert_eq!(offer.and_then(|o| o.on), Some(2));
    let running: Vec<bool> = (p.encoder.as_ref().unwrap().layers.iter())
        .map(|l| l.running)
        .collect();
    assert_eq!(running, [true, false, true], "no lane gets 1080p");
}

/// A watcher's choice holds whatever its estimate, from the keyframe of
/// the layer it chose.
#[tokio::test]
async fn a_watchers_choice_holds_whatever_its_estimate() {
    let t = Instant::now();
    let (mut p, [mut one, _]) = layered(t, original()).await;
    each_layer(&mut p, 0, true, t);
    got(&mut one).await;
    one.send(0, &p, Packet::Want(Want::Layer(1))).await;
    take(&mut p, t).await;
    each_layer(&mut p, 1, false, t + 16 * MS);
    assert_eq!(got(&mut one).await.0, [0], "until the keyframe");
    each_layer(&mut p, 2, true, t + 32 * MS);
    let (marks, offer) = got(&mut one).await;
    let last_of_the_old = vec![0, 1];
    assert_eq!(
        (marks, offer.and_then(|o| o.on)),
        (last_of_the_old, Some(1))
    );
    let End::Sharer(s) = &p.lanes[&LaneId(1)].end else {
        panic!("a sharer's lane")
    };
    assert_eq!(s.choice.want, Want::Layer(1));
}

/// The packets a watcher's end sent, but its reports and answers.
async fn wanted(peer: &mut Peer) -> Vec<Vec<u8>> {
    let mut all = peer.drain_all(0).await;
    all.retain(|p| matches!(Packet::parse(p), Some(Packet::Want(_) | Packet::Keyframe)));
    all
}

/// With its picture shown nowhere, a watch wants none of a sharer that can
/// send none, and the smallest layer of an older one. It asks neither for
/// a keyframe. Its sound plays on. Shown again, it wants the layer the
/// user chose and a keyframe, at once.
#[tokio::test]
async fn a_watch_with_no_picture_shown_wants_only_the_sound() {
    let t = Instant::now();
    for (rev, off) in [
        (howl_proto::NO_PICTURE_REV, Want::Nothing),
        (howl_proto::NO_PICTURE_REV - 1, Want::Layer(2)),
    ] {
        let mut p = plane().await;
        watch(&mut p, Some(PEER));
        let setup = LaneSetup::generate(LaneId(1), rev);
        let keys = p.open(&setup, PEER, Role::Watcher, Vec::new(), t);
        let mut peer = Peer::new(keys).await;
        peer.send(0, &p, Packet::Path(LAN)).await;
        take(&mut p, t).await;
        p.command(ToPlane::Layer(Some(1)));
        peer.drain_all(0).await;

        p.command(ToPlane::Picture(false));
        p.command(ToPlane::Picture(false));
        assert_eq!(wanted(&mut peer).await, [written(Packet::Want(off))]);
        let small = fragments(0, Codec::H264, false, b"p").unwrap().next();
        peer.send(0, &p, Packet::Fragment(small.unwrap())).await;
        take(&mut p, t + S).await;
        p.tick(t + S);
        assert_eq!(wanted(&mut peer).await, [[0u8; 0]; 0], "no keyframe");
        let sound = Sound {
            frame: 1,
            data: b"opus",
        };
        peer.send(0, &p, Packet::Sound(sound)).await;
        assert!(take(&mut p, t + S).await.is_some(), "its sound");

        p.command(ToPlane::Picture(true));
        p.tick(Instant::now());
        let want = written(Packet::Want(Want::Layer(1)));
        let key = written(Packet::Keyframe);
        assert_eq!(wanted(&mut peer).await, [want.clone(), want, key]);
    }
}

/// A watcher who wants no picture gets the sound alone and stays one of
/// the share's watchers, however slow its path. A layer only it got stops.
/// The picture comes back with a keyframe of the layer it chose.
#[tokio::test]
async fn a_watcher_who_wants_no_picture_gets_the_sound_alone() {
    let t = Instant::now();
    let video = LayeredPreviews::default();
    let keys = video.1.clone();
    let (mut p, [mut one, mut two]) = layered_on(Arc::new(video), t, original()).await;
    one.send(0, &p, Packet::Want(Want::Layer(1))).await;
    take(&mut p, t).await;
    two.send(0, &p, Packet::Want(Want::Layer(0))).await;
    take(&mut p, t).await;
    each_layer(&mut p, 0, true, t);
    let running = |p: &Bound| -> Vec<bool> {
        let layers = &p.encoder.as_ref().unwrap().layers;
        layers.iter().map(|l| l.running).collect()
    };
    assert_eq!(running(&p), [true, true, false]);
    got(&mut one).await;
    got(&mut two).await;
    asks(&p, &keys).await;
    p.events.clear();

    one.send(0, &p, Packet::Want(Want::Nothing)).await;
    take(&mut p, t).await;
    assert_eq!(running(&p), [true, false, false], "only the other's");
    two.send(0, &p, Packet::Want(Want::Nothing)).await;
    take(&mut p, t).await;
    assert_eq!(running(&p), [false; 3], "no one's");
    // An estimate under any layer's floor.
    cap_lane(&mut p, 1, 50_000, t);
    let mut heard = 0;
    for s in 1..=30 {
        let now = t + s * S;
        for peer in [&mut one, &mut two] {
            peer.send(0, &p, Packet::Answer(LAN)).await;
            take(&mut p, now).await;
        }
        one.send(0, &p, Packet::Keyframe).await;
        take(&mut p, now).await;
        p.captured(Ok(Item::Sound(s, b"opus".to_vec())), now);
        p.tick(now);
        while let Ok(Ok(n)) = timeout(5 * MS, one.sockets[0].recv(&mut [0; 2048])).await {
            assert!(n > 0);
            heard += 1;
        }
    }
    assert!(heard >= 30, "{heard}");
    assert_eq!(p.events, [], "both still watch");
    assert!(p.msgs.iter().all(|m| !matches!(m, ClientMsg::Relay(_))));
    assert_eq!(running(&p), [false; 3]);
    assert_eq!(asks(&p, &keys).await, [0; 0], "no keyframe for no picture");

    let now = t + 31 * S;
    one.send(0, &p, Packet::Want(Want::Layer(1))).await;
    take(&mut p, now).await;
    assert_eq!(running(&p), [false, true, false]);
    assert_eq!(asks(&p, &keys).await, [1], "at once");
    got(&mut one).await;
    each_layer(&mut p, 1, false, now + 16 * MS);
    each_layer(&mut p, 2, true, now + 32 * MS);
    let (marks, offer) = got(&mut one).await;
    assert_eq!((marks, offer.and_then(|o| o.on)), (vec![1], Some(1)));
}

/// The rest of a picture on its way out is not sent to a watcher who wants
/// no picture any more.
#[tokio::test]
async fn a_picture_on_its_way_out_stops_with_the_want() {
    let t = Instant::now();
    let (mut p, [mut one, _]) = layered(t, original()).await;
    cap_lane(&mut p, 1, 1_000_000, t);
    let frame = VideoFrame {
        codec: Codec::H264,
        keyframe: true,
        data: vec![0; 60_000],
    };
    for (n, size) in SIZES.into_iter().enumerate() {
        let (layer, frame) = (n as u8, frame.clone());
        let frame = LayerFrame { layer, size, frame };
        p.captured(Ok(Item::Frame(0, frame)), t);
    }
    p.tick(t + MS);
    assert!(!got(&mut one).await.0.is_empty(), "it started");
    one.send(0, &p, Packet::Want(Want::Nothing)).await;
    take(&mut p, t + MS).await;
    got(&mut one).await;
    for n in 1..100 {
        p.tick(t + n * 20 * MS);
    }
    assert_eq!(got(&mut one).await.0, [0; 0]);
}

/// A chosen bitrate is the top layer's ceiling, and each layer below gets
/// its share by its pixels, however fast the paths.
#[tokio::test]
async fn a_chosen_bitrate_caps_each_layer() {
    let t = Instant::now();
    let shape = Shape {
        bitrate: ShareBitrate::M2,
        ..original()
    };
    let (mut p, _) = layered(t, shape).await;
    for id in [1, 2] {
        cap_lane(&mut p, id, 30_000_000, t);
    }
    each_layer(&mut p, 0, true, t);
    p.encoder.as_mut().unwrap().layers[0].owed = 0.0;
    p.weigh(t + Duration::from_secs(2));
    let top = top_layer(&p).and_then(|l| l.bitrate);
    assert_eq!(top, Some(2_000_000));
    for (layer, w) in p.encoder.as_ref().unwrap().layers.iter().zip(p.weighed()) {
        let ceiling = w.unwrap().ceiling;
        assert!(layer.bitrate.is_none_or(|b| b <= ceiling), "{ceiling}");
    }
}

/// While shown, the stats come once a second: what each layer made, and
/// who gets which.
#[tokio::test]
async fn the_stats_count_each_layer_and_each_watcher() {
    let t = Instant::now();
    let (mut p, _) = layered(t, original()).await;
    p.command(ToPlane::Stats(true));
    p.events.clear();
    let t = Instant::now();
    for n in 0..60 {
        each_layer(&mut p, n, n == 0, t + n * 16 * MS);
    }
    p.tick(t + 1100 * MS);
    let stats = (p.events.iter()).find_map(|e| match e {
        PlaneEvent::Stats(s) => s.send.clone(),
        _ => None,
    });
    let send = stats.expect("the sent share's stats");
    assert_eq!(send.layers.len(), 3);
    let second = ShareLayer {
        width: 1920,
        height: 1080,
    };
    assert_eq!(send.layers[1].size, second);
    assert!((45..=70).contains(&send.fps), "{}", send.fps);
    assert!(send.bitrate > 0 && send.history.len() == 1);
    assert_eq!(send.watchers.len(), 2);
    assert!(send.watchers.iter().all(|w| w.layer == Some(0)));
    p.command(ToPlane::Stats(false));
    p.events.clear();
    p.tick(t + 3000 * MS);
    assert!(!p.events.iter().any(|e| matches!(e, PlaneEvent::Stats(_))));
}

/// Encodes three layers as `Layered` does, and previews as `Previews`.
/// Its encoder makes no frames of its own, and notes each layer asked
/// for a keyframe.
#[derive(Default)]
struct LayeredPreviews(Previews, Arc<Mutex<Vec<u8>>>);

impl Video for LayeredPreviews {
    fn decodes(&self) -> Codecs {
        Accepting.decodes()
    }

    fn layers(&self) -> usize {
        3
    }

    fn share(
        &self,
        _: &ShareSource,
        _: &Layout,
        _: Codec,
        _: crate::video::Captured,
    ) -> Result<Box<dyn crate::video::Encoding>, ShareProblem> {
        struct Keys(Arc<Mutex<Vec<u8>>>);
        impl crate::video::Encoding for Keys {
            fn keyframe(&self, layer: u8) {
                self.0.lock().unwrap().push(layer);
            }
        }
        Ok(Box::new(Keys(self.1.clone())))
    }

    fn preview(&self, failed: Failed) -> Box<dyn Decoding> {
        self.0.preview(failed)
    }
}

/// Waits for the encoder, on the worker's thread, to be asked for a
/// keyframe of `layer`.
async fn asked_key(keys: &Mutex<Vec<u8>>, layer: u8) -> bool {
    for _ in 0..50 {
        if keys.lock().unwrap().contains(&layer) {
            return true;
        }
        tokio::time::sleep(10 * MS).await;
    }
    false
}

/// The layers the encoder was asked for a keyframe of, oldest first, since
/// this last read them.
async fn asks(p: &Bound, keys: &Mutex<Vec<u8>>) -> Vec<u8> {
    // The worker takes its jobs in order: once it took this one, it took
    // every one before.
    const LAST: u8 = u8::MAX;
    p.worker.keyframe(LAST);
    assert!(asked_key(keys, LAST).await);
    let mut asked = std::mem::take(&mut *keys.lock().unwrap());
    asked.pop();
    asked
}

/// A layer's first frame is a keyframe, so a watch and a preview that
/// start with it ask for none, also as a new quality starts the encoder
/// again. A watcher who moves to another layer gets one keyframe of it.
#[tokio::test]
async fn a_start_asks_for_no_keyframe_and_a_move_for_one() {
    let t = Instant::now();
    let video = LayeredPreviews::default();
    let keys = video.1.clone();
    let (mut p, [mut one, mut two]) = layered_on(Arc::new(video), t, original()).await;
    // With no report its estimate falls, which must not move it.
    two.send(0, &p, Packet::Want(Want::Layer(0))).await;
    take(&mut p, t).await;
    p.command(ToPlane::Preview(true));
    each_layer(&mut p, 0, true, t);
    p.tick(t + S);
    assert_eq!(asks(&p, &keys).await, [0; 0], "a start");

    one.send(0, &p, Packet::Want(Want::Layer(1))).await;
    take(&mut p, t + S).await;
    p.tick(t + S + 10 * MS);
    each_layer(&mut p, 1, true, t + S + 30 * MS);
    p.tick(t + 2 * S);
    assert_eq!(asks(&p, &keys).await, [1], "a move");

    share(&mut p, Some(WINDOW));
    layers_of(&mut p, &SIZES[1..], 2, true, t + 2 * S);
    p.tick(t + 3 * S);
    assert_eq!(asks(&p, &keys).await, [0; 0], "a new quality");
}

/// The preview shows the top layer, and keeps it running while every
/// lane gets a smaller one.
#[tokio::test]
async fn a_preview_shows_the_top_layer_while_the_lanes_get_smaller_ones() {
    let t = Instant::now();
    let video = LayeredPreviews::default();
    let shown = (video.0).0.clone();
    let (mut p, _peers) = layered_on(Arc::new(video), t, original()).await;
    p.command(ToPlane::Preview(true));
    for id in [1, 2] {
        cap_lane(&mut p, id, 1_000_000, t);
    }
    each_layer(&mut p, 0, true, t);
    let later = t + Duration::from_secs(2);
    p.weigh(later);
    each_layer(&mut p, 1, true, later);
    let running: Vec<bool> = (p.encoder.as_ref().unwrap().layers.iter())
        .map(|l| l.running)
        .collect();
    assert_eq!(running, [true, false, true], "no lane gets 1080p or 720p");
    assert_eq!(*shown.lock().unwrap(), [vec![0; 10], vec![0; 10]]);
}

/// A preview turned on while the encoder runs for its watchers asks for
/// a keyframe at once: a still window may make no next frame for long.
#[tokio::test]
async fn a_preview_of_a_running_share_asks_for_a_keyframe() {
    let t = Instant::now();
    let video = LayeredPreviews::default();
    let (shown, keys) = ((video.0).0.clone(), video.1.clone());
    let (mut p, _peers) = layered_on(Arc::new(video), t, Shape::default()).await;
    each_layer(&mut p, 0, true, t);
    p.command(ToPlane::Preview(true));
    p.tick(t + Duration::from_secs(2));
    assert!(asked_key(&keys, 0).await, "asks");
    each_layer(&mut p, 1, true, t + Duration::from_secs(2));
    assert_eq!(*shown.lock().unwrap(), [vec![0; 10]], "the keyframe shows");
}

/// The preview has no path to hold it down: once the slow watchers of
/// the top layer leave, the preview gets that layer at its ceiling again.
#[tokio::test]
async fn a_preview_alone_gets_the_top_layer_at_its_ceiling() {
    let t = Instant::now();
    let (mut p, [mut one, _]) =
        layered_on(Arc::new(LayeredPreviews::default()), t, Shape::default()).await;
    p.command(ToPlane::Preview(true));
    one.send(0, &p, Packet::Want(Want::Layer(0))).await;
    take(&mut p, t).await;
    for id in [1, 2] {
        cap_lane(&mut p, id, 500_000, t);
    }
    each_layer(&mut p, 0, true, t);
    p.encoder.as_mut().unwrap().layers[0].owed = 0.0;
    p.weigh(t);
    let ceiling = p.weighed()[0].unwrap().ceiling;
    let bitrate = |p: &Bound| top_layer(p).and_then(|l| l.bitrate);
    assert_eq!(bitrate(&p), Some(floor(ceiling)), "the slow watcher's");

    p.close(LaneId(1));
    p.close(LaneId(2));
    assert!(p.encoder.is_some(), "runs for the preview");
    assert_eq!(bitrate(&p), Some(ceiling), "the preview's alone");
}

/// A watcher names a layer by its place in the offer, so no lane gets a
/// layer below one whose size is not known yet: each offer it hears names
/// a layer it offers.
#[tokio::test]
async fn a_lane_gets_only_a_layer_the_offer_names() {
    let t = Instant::now();
    let (mut p, [_, mut slow]) = layered(t, original()).await;
    cap_lane(&mut p, 2, 300_000, t);
    let later = t + Duration::from_secs(3);
    // The smallest layer's encoder may be the first to make a frame.
    for (layer, size) in [(2, SIZES[2]), (0, SIZES[0])] {
        let frame = VideoFrame {
            codec: Codec::H264,
            keyframe: true,
            data: vec![layer; 10],
        };
        let item = LayerFrame { layer, size, frame };
        p.captured(Ok(Item::Frame(0, item)), later);
    }
    p.tick(later);
    for plain in slow.drain_all(0).await {
        assert!(Packet::parse(&plain).is_some(), "{plain:?}");
    }
    let End::Sharer(s) = &p.lanes[&LaneId(2)].end else {
        panic!("a sharer's lane")
    };
    assert_eq!(s.choice.target(), Some(0), "the one offered");
}

/// One frame of each of `sizes`, layer by layer, each marked with its
/// layer.
fn layers_of(p: &mut Bound, sizes: &[(u32, u32)], number: u32, keyframe: bool, now: Instant) {
    for (layer, &size) in sizes.iter().enumerate() {
        let frame = VideoFrame {
            codec: Codec::H264,
            keyframe,
            data: vec![layer as u8; 10],
        };
        let layer = layer as u8;
        p.captured(
            Ok(Item::Frame(number, LayerFrame { layer, size, frame })),
            now,
        );
    }
}

/// A screen made smaller starts the encoder again in two layers: the
/// watcher of the third goes on with one of those left, as at a start,
/// and each watcher hears the new sizes.
#[tokio::test]
async fn an_encoder_started_again_in_fewer_layers_moves_its_watchers() {
    let t = Instant::now();
    let (mut p, [mut fast, mut slow]) = layered(t, original()).await;
    cap_lane(&mut p, 2, 1_000_000, t);
    each_layer(&mut p, 0, true, t);
    let later = t + Duration::from_secs(2);
    p.weigh(later);
    each_layer(&mut p, 1, true, later);
    assert_eq!(got(&mut slow).await.1.and_then(|o| o.on), Some(2));
    got(&mut fast).await;

    let smaller = [(1920, 1080), (1280, 720)];
    p.captured(Ok(Item::Again), later);
    layers_of(&mut p, &smaller, 2, true, later);
    p.captured(Ok(Item::Layers(2)), later);
    layers_of(&mut p, &smaller, 3, false, later + 16 * MS);
    let sizes: Vec<_> = smaller.map(|(w, h)| (w as u16, h as u16)).into();
    let (marks, offer) = got(&mut fast).await;
    let offer = offer.expect("an offer");
    assert_eq!((offer.layers(), offer.on), (&sizes[..], Some(0)));
    assert_eq!(marks, [0, 0]);
    let (marks, offer) = got(&mut slow).await;
    assert_eq!(offer.map(|o| o.layers().to_vec()), Some(sizes.clone()));
    assert!(!marks.is_empty(), "not stuck on the third");

    let after = later + Duration::from_secs(3);
    p.weigh(after);
    layers_of(&mut p, &smaller, 4, true, after);
    let (marks, offer) = got(&mut slow).await;
    assert_eq!(offer.and_then(|o| o.on), Some(1), "the smallest left");
    assert!(marks.ends_with(&[1]), "{marks:?}");
}

/// Encodes three layers at most, as `Layered` does, and notes the
/// layout of each start.
#[derive(Default)]
struct Starts(Arc<Mutex<Vec<Layout>>>);

impl Video for Starts {
    fn decodes(&self) -> Codecs {
        Accepting.decodes()
    }

    fn layers(&self) -> usize {
        3
    }

    fn share(
        &self,
        _: &ShareSource,
        layout: &Layout,
        _: Codec,
        _: crate::video::Captured,
    ) -> Result<Box<dyn crate::video::Encoding>, ShareProblem> {
        struct Runs;
        impl crate::video::Encoding for Runs {
            fn keyframe(&self, _: u8) {}
        }
        self.0.lock().unwrap().push(layout.clone());
        Ok(Box::new(Runs))
    }
}

/// A device whose lower layers do not start sends one layer: through a
/// relay smaller than the share, that one shrinks to fit, as on a device
/// of one layer.
#[tokio::test]
async fn a_share_whose_lower_layers_do_not_start_fits_its_top_layer_to_the_relay() {
    let bitrate = 2_500_000;
    let relay = relay_quality(bitrate);
    assert_eq!(relay.at_most(ShareQuality::P1080), relay);
    assert_ne!(relay, ShareQuality::P1080, "a relay smaller than the share");
    let t = Instant::now();
    let video = Starts::default();
    let starts = video.0.clone();
    let mut p = Bound::new(Arc::new(video)).await;
    p.plane
        .set_relay(bitrate, *howl_proto::RELAY_BITRATES.end());
    let nowhere = vec!["127.0.0.1:9".parse().unwrap()];
    share(&mut p, Some(WINDOW));
    open_at(&mut p, 1, PEER, sharer(), nowhere, t);
    p.tick(t + 1500 * MS);
    p.relayed(LaneId(1), t + 1600 * MS);
    let full = ShareQuality::P1080.largest();
    assert_eq!(tops(&starts).await, [(full, 2)], "two layers, one fits");

    p.captured(Ok(Item::Layers(1)), t + 1700 * MS);
    layers_of(&mut p, &SIZES[1..2], 0, true, t + 1700 * MS);
    let small = relay.largest();
    assert_eq!(tops(&starts).await, [(full, 2), (small, 1)]);
    p.captured(Ok(Item::Layers(2)), t + 1800 * MS);
    assert_eq!(tops(&starts).await.len(), 2, "never back up");
}

/// This user shares at the source's own size through a relay that takes a
/// 720p picture at most, on a device that encodes three layers. `PEER`
/// watches, still looking for a path.
async fn shared_to_a_small_relay(t: Instant) -> (Bound, Arc<Mutex<Vec<Layout>>>) {
    let video = Starts::default();
    let starts = video.0.clone();
    let mut p = Bound::new(Arc::new(video)).await;
    p.plane
        .set_relay(2_500_000, *howl_proto::RELAY_BITRATES.end());
    p.command(ToPlane::Share {
        share: Some((MY_SHARE, WINDOW)),
        shape: original(),
        paused: false,
        request: 0,
    });
    let nowhere = vec!["127.0.0.1:9".parse().unwrap()];
    open_at(&mut p, 1, PEER, sharer(), nowhere, t);
    (p, starts)
}

/// `PEER`'s lane finds no path, and the server relays it.
fn relay_opens(p: &mut Bound, t: Instant) {
    p.tick(t);
    p.relayed(LaneId(1), t);
}

/// A device that starts two of three layers, neither small enough for the
/// relay, shrinks its top layer to fit, as one that starts only the top.
#[tokio::test]
async fn a_share_none_of_whose_layers_fits_the_relay_shrinks_its_top_layer() {
    let t = Instant::now();
    let (mut p, starts) = shared_to_a_small_relay(t).await;
    layers_of(&mut p, &SIZES[..2], 0, true, t);
    p.captured(Ok(Item::Layers(2)), t);
    relay_opens(&mut p, t + PROBE);
    let small = ShareQuality::P720.largest();
    assert_eq!(tops(&starts).await, [(None, 3), (small, 1)]);
    layers_of(&mut p, &SIZES[2..], 1, true, t + PROBE);
    assert_eq!(tops(&starts).await.len(), 2, "it stays there");
}

/// A window small enough for the relay runs one layer, as the others
/// would shrink nothing: a watcher through the relay restarts no encoder.
/// Once the window grows, its lower layers fit the relay, so the top one
/// keeps its size.
#[tokio::test]
async fn a_small_window_that_grows_keeps_its_size_with_a_watcher_through_the_relay() {
    for grows in [false, true] {
        let t = Instant::now();
        let (mut p, starts) = shared_to_a_small_relay(t).await;
        p.captured(Ok(Item::Layers(1)), t);
        layers_of(&mut p, &SIZES[2..], 0, true, t);
        if grows {
            p.captured(Ok(Item::Again), t + S);
            p.captured(Ok(Item::Layers(3)), t + S);
            layers_of(&mut p, &SIZES, 1, true, t + S);
        }
        relay_opens(&mut p, t + PROBE);
        assert_eq!(tops(&starts).await, [(None, 3)], "{grows}");
    }
}

/// The top box and the number of boxes of each start, once the worker
/// took them.
async fn tops(starts: &Mutex<Vec<Layout>>) -> Vec<(Option<(u32, u32)>, usize)> {
    tokio::time::sleep(50 * MS).await;
    let starts = starts.lock().unwrap();
    (starts.iter())
        .map(|l| (l.boxes[0], l.boxes.len()))
        .collect()
}

/// Encodes three layers and makes a still of any keyframe; counts what it
/// started.
#[derive(Clone, Default)]
struct Filmed {
    starts: Arc<Mutex<Vec<ShareSource>>>,
    /// How often it captured the share's sound.
    heard: Arc<Mutex<usize>>,
    /// The data of each frame it made a still of.
    stills: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Video for Filmed {
    fn decodes(&self) -> Codecs {
        Accepting.decodes()
    }

    fn layers(&self) -> usize {
        3
    }

    fn share(
        &self,
        source: &ShareSource,
        _: &Layout,
        _: Codec,
        _: crate::video::Captured,
    ) -> Result<Box<dyn crate::video::Encoding>, ShareProblem> {
        struct Runs;
        impl crate::video::Encoding for Runs {
            fn keyframe(&self, _: u8) {}
        }
        self.starts.lock().unwrap().push(source.clone());
        Ok(Box::new(Runs))
    }

    fn hear(&self, _: &ShareSource, _: crate::video::Heard) -> Option<Box<dyn Send>> {
        *self.heard.lock().unwrap() += 1;
        Some(Box::new(()))
    }

    fn preview(&self, failed: Failed) -> Box<dyn Decoding> {
        Previews::default().preview(failed)
    }

    fn still_of(&self, frame: &VideoFrame, largest: (u32, u32)) -> Option<crate::view::Still> {
        assert!(frame.keyframe);
        assert_eq!(largest, (480, 480));
        self.stills.lock().unwrap().push(frame.data.clone());
        Some(crate::view::Still {
            width: 2,
            height: 2,
            rgba: vec![255; 16].into(),
        })
    }
}

const MINUTE: Duration = Duration::from_secs(60);

async fn filmed() -> (Bound, Filmed) {
    let video = Filmed::default();
    (Bound::new(Arc::new(video.clone())).await, video)
}

/// This user shares `source` in three layers.
fn film(p: &mut Bound, source: Option<ShareSource>, paused: bool) {
    p.command(ToPlane::Share {
        share: source.map(|s| (MY_SHARE, s)),
        shape: original(),
        paused,
        request: 0,
    });
}

fn viewers(p: &mut Bound, ids: &[UserId]) {
    p.command(ToPlane::Viewers(ids.to_vec()));
}

/// A keyframe of `layer`, whose data is the layer's number.
fn key_of(p: &mut Bound, layer: u8, now: Instant) {
    let size = [(2560, 1440), (1920, 1080), (1280, 720)][usize::from(layer)];
    let frame = VideoFrame {
        codec: Codec::H264,
        keyframe: true,
        data: vec![layer],
    };
    let frame = LayerFrame { layer, size, frame };
    p.captured(Ok(Item::Frame(0, frame)), now);
    p.tick(now);
}

/// The shares whose pictures the server got, once the one being made is
/// done.
async fn shown(p: &mut Bound, now: Instant) -> Vec<ShareId> {
    let made = timeout(Duration::from_secs(5), p.wake.notified());
    made.await.expect("a picture made");
    p.tick(now);
    stills(p)
}

fn stills(p: &mut Bound) -> Vec<ShareId> {
    (p.take_msgs().into_iter())
        .filter_map(|m| match m {
            ClientMsg::Still {
                share,
                jpeg: Some(jpeg),
            } => {
                assert!(howl_proto::valid_still(&jpeg));
                Some(share)
            }
            _ => None,
        })
        .collect()
}

/// While no one watches, the encoder runs for one keyframe of its smallest
/// layer, at the start and every five minutes.
#[tokio::test]
async fn a_share_no_one_watches_runs_for_one_keyframe() {
    let (mut p, video) = filmed().await;
    film(&mut p, Some(WINDOW), false);
    let t = Instant::now();
    p.tick(t);
    assert!(p.encoder.is_none(), "no one could see it");
    assert_eq!(p.deadline(), None);
    viewers(&mut p, &[OTHER]);
    let t = Instant::now();
    p.tick(t);
    assert!(p.encoder.is_some());
    key_of(&mut p, 0, t);
    key_of(&mut p, 1, t);
    assert!(p.encoder.is_some(), "the smallest is still to come");
    key_of(&mut p, 2, t);
    assert!(p.encoder.is_none());
    assert_eq!(shown(&mut p, t).await, [MY_SHARE]);
    assert_eq!(*video.stills.lock().unwrap(), [vec![2]]);

    let next = p.deadline().expect("the next one");
    assert_eq!(next, t + 5 * MINUTE);
    p.tick(next - MS);
    assert!(p.encoder.is_none());
    p.tick(next);
    assert!(p.encoder.is_some());
    // The lower layers do not start.
    key_of(&mut p, 0, next);
    p.captured(Ok(Item::Layers(1)), next);
    let settled = p.deadline().expect("it settles");
    assert_eq!(settled, next + 500 * MS);
    p.tick(settled);
    assert!(p.encoder.is_none());
    assert_eq!(shown(&mut p, settled).await, [MY_SHARE]);
    assert_eq!(video.stills.lock().unwrap().last(), Some(&vec![0]));
}

/// A window that gives no frame, or a device that cannot start, ends the
/// run and not the share.
#[tokio::test]
async fn a_run_for_a_picture_that_makes_none_ends_and_the_share_stays() {
    for fails in [false, true] {
        let (mut p, _) = filmed().await;
        film(&mut p, Some(WINDOW), false);
        viewers(&mut p, &[OTHER]);
        let t = Instant::now();
        p.tick(t);
        assert!(p.encoder.is_some());
        if fails {
            p.captured(Err(ShareProblem::Failed), t);
        } else {
            assert_eq!(p.deadline(), Some(t + GLIMPSE));
            p.tick(t + GLIMPSE);
        }
        assert!(p.encoder.is_none());
        assert_eq!(p.events, []);
        assert_eq!(p.deadline(), Some(t + 5 * MINUTE), "tries again later");
        open(&mut p, 1, PEER, sharer());
        assert!(p.encoder.is_some(), "a watcher starts it");
    }
}

/// A source found gone by the run for a picture ends the share, though no
/// one watches: the channel's members see it as live no longer.
#[tokio::test]
async fn a_run_for_a_picture_of_a_source_that_is_gone_ends_the_share() {
    use ShareProblem::{NoScreen, NoWindow, Stopped};
    for problem in [NoWindow, NoScreen, Stopped] {
        let (mut p, _) = filmed().await;
        film(&mut p, Some(WINDOW), false);
        viewers(&mut p, &[OTHER]);
        let t = Instant::now();
        p.tick(t);
        assert!(p.encoder.is_some());
        p.captured(Err(problem), t);
        let request = 0;
        assert_eq!(p.events, [PlaneEvent::ShareEnded { problem, request }]);
        p.tick(t + 5 * MINUTE);
        assert!(p.encoder.is_none(), "nothing left to show");
    }
}

#[tokio::test]
async fn a_camera_and_a_paused_share_never_start_for_a_picture() {
    let camera = ShareSource::Camera(crate::view::Lens::Front);
    for (source, paused) in [(camera, false), (WINDOW, true)] {
        let (mut p, _) = filmed().await;
        viewers(&mut p, &[OTHER]);
        film(&mut p, Some(source), paused);
        p.tick(Instant::now());
        assert!(p.encoder.is_none());
        assert_eq!(p.deadline(), None);
    }
}

/// Someone who enters gets a new picture unless the newest is of the last
/// minute.
#[tokio::test(start_paused = true)]
async fn a_member_who_enters_brings_a_new_picture_once_the_last_is_a_minute_old() {
    let (mut p, _) = filmed().await;
    film(&mut p, Some(WINDOW), false);
    viewers(&mut p, &[OTHER]);
    let t = Instant::now();
    p.tick(t);
    key_of(&mut p, 2, t);
    shown(&mut p, t).await;
    let after = |p: &mut Bound| {
        p.tick(Instant::now());
        p.encoder.is_some()
    };
    tokio::time::advance(MINUTE - MS - t.elapsed()).await;
    viewers(&mut p, &[OTHER, PEER]);
    assert!(!after(&mut p));
    tokio::time::advance(MS).await;
    viewers(&mut p, &[PEER]);
    assert!(!after(&mut p), "one who leaves brings none");
    viewers(&mut p, &[OTHER, PEER]);
    assert!(after(&mut p));
}

/// While someone watches, a keyframe that the encoder makes anyway becomes
/// a picture, once a minute at most, and the encoder is asked for none.
#[tokio::test]
async fn a_watched_share_shows_a_keyframe_at_most_once_a_minute() {
    let t = Instant::now();
    let (mut p, video) = filmed().await;
    film(&mut p, Some(WINDOW), false);
    let nowhere = vec!["127.0.0.1:9".parse().unwrap()];
    open_at(&mut p, 1, PEER, sharer(), nowhere, t);
    key_of(&mut p, 2, t);
    assert!(video.stills.lock().unwrap().is_empty(), "no one sees it");
    viewers(&mut p, &[PEER]);
    key_of(&mut p, 2, t);
    assert_eq!(shown(&mut p, t).await, [MY_SHARE]);
    let lane = |p: &mut Bound, now| {
        let lane = p.lanes.get_mut(&LaneId(1)).unwrap();
        lane.heard = now;
        lane.probe_until = Some(now + PROBE);
    };
    for (after, takes) in [(30 * S, false), (MINUTE, true), (90 * S, false)] {
        let now = t + after;
        lane(&mut p, now);
        p.tick(now);
        let wanted = |p: &Bound| {
            let e = p.encoder.as_ref().unwrap();
            e.layers.iter().any(|l| l.keys.wanted || l.keys.pending)
        };
        assert!(!wanted(&p), "asks for none");
        key_of(&mut p, 0, now);
        lane(&mut p, now + S);
        p.tick(now + S);
        if takes {
            assert_eq!(shown(&mut p, now + S).await, [MY_SHARE]);
        }
    }
    assert_eq!(*video.stills.lock().unwrap(), [vec![2], vec![0]]);
}

/// A watcher who comes while the encoder runs for a picture finds it
/// running, and hears the share's sound, which a picture needs not.
#[tokio::test]
async fn a_watcher_keeps_the_encoder_that_runs_for_a_picture() {
    let (mut p, video) = filmed().await;
    film(&mut p, Some(WINDOW), false);
    viewers(&mut p, &[PEER]);
    let t = Instant::now();
    p.tick(t);
    p.command(ToPlane::Sound(false));
    p.command(ToPlane::Sound(true));
    open_at(&mut p, 1, PEER, sharer(), Vec::new(), t);
    key_of(&mut p, 2, t);
    assert!(p.encoder.is_some());
    assert_eq!(shown(&mut p, t).await, [MY_SHARE], "its picture too");
    // The worker takes its jobs in order, so the drop waits for them all.
    let (starts, heard) = (video.starts.clone(), video.heard.clone());
    drop((p, video));
    for _ in 0..500 {
        if Arc::strong_count(&heard) == 1 {
            break;
        }
        tokio::time::sleep(10 * MS).await;
    }
    assert_eq!(*starts.lock().unwrap(), [WINDOW]);
    assert_eq!(*heard.lock().unwrap(), 1);
}

/// A picture of what the share showed before never goes out, and the new
/// source gets its own.
#[tokio::test]
async fn a_picture_made_as_the_share_ends_or_changes_is_dropped() {
    for next in [None, Some(ShareSource::Window(8))] {
        let (mut p, _) = filmed().await;
        film(&mut p, Some(WINDOW), false);
        viewers(&mut p, &[OTHER]);
        let t = Instant::now();
        p.tick(t);
        key_of(&mut p, 2, t);
        film(&mut p, next.clone(), false);
        assert_eq!(shown(&mut p, t).await, [], "{next:?}");
        p.tick(Instant::now());
        assert_eq!(p.encoder.is_some(), next.is_some());
    }
}

/// The server drops the picture of the source before as it hears of the
/// new one, which may give no picture for long.
#[tokio::test]
async fn a_new_source_takes_the_picture_of_the_one_before_back() {
    let (mut p, _) = filmed().await;
    let taken_back = |p: &mut Bound| {
        (p.take_msgs().into_iter())
            .filter(|m| matches!(m, ClientMsg::Still { jpeg: None, .. }))
            .count()
    };
    film(&mut p, Some(WINDOW), false);
    viewers(&mut p, &[OTHER]);
    let t = Instant::now();
    p.tick(t);
    key_of(&mut p, 2, t);
    assert_eq!(shown(&mut p, t).await, [MY_SHARE]);
    film(&mut p, Some(WINDOW), true);
    assert_eq!(taken_back(&mut p), 0, "a pause");
    film(&mut p, Some(ShareSource::Window(8)), true);
    assert!(matches!(
        p.msgs[..],
        [ClientMsg::Share { .. }, ClientMsg::Still { jpeg: None, .. }]
    ));
    p.take_msgs();
    film(&mut p, Some(WINDOW), true);
    assert_eq!(taken_back(&mut p), 0, "the server has none");
}

/// Members who do not watch still see new pictures of a share whose one
/// watcher only hears it: its encoder makes a keyframe for each.
#[tokio::test]
async fn a_share_one_only_hears_still_shows_pictures_to_the_rest() {
    let (mut p, _) = filmed().await;
    film(&mut p, Some(WINDOW), false);
    let t = Instant::now();
    let keys = open_at(&mut p, 1, PEER, sharer(), Vec::new(), t);
    let mut peer = Peer::new(keys).await;
    peer.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t).await;
    for layer in 0..3 {
        key_of(&mut p, layer, t);
    }
    peer.send(0, &p, Packet::Want(Want::Nothing)).await;
    take(&mut p, t).await;
    viewers(&mut p, &[OTHER]);
    let t = t + S;
    p.tick(t);
    let top = top_layer(&p).unwrap();
    assert!(top.keys.pending && !top.running, "one keyframe");
    key_of(&mut p, 0, t);
    assert_eq!(shown(&mut p, t).await, [MY_SHARE]);
    let next = t + 5 * MINUTE;
    peer.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, next).await;
    p.tick(next - MS);
    assert!(!top_layer(&p).unwrap().keys.pending);
    p.tick(next);
    assert!(top_layer(&p).unwrap().keys.pending, "and the next");
}

/// A preview keeps the encoder running for this user alone, so a picture
/// may ask it for a keyframe.
#[tokio::test]
async fn a_previewed_share_no_one_watches_asks_for_a_keyframe() {
    let (mut p, _) = filmed().await;
    p.command(ToPlane::Preview(true));
    film(&mut p, Some(WINDOW), false);
    let t = Instant::now();
    for layer in 0..3 {
        key_of(&mut p, layer, t);
    }
    viewers(&mut p, &[OTHER]);
    let t = t + S;
    p.tick(t);
    assert!(top_layer(&p).unwrap().keys.pending);
    key_of(&mut p, 0, t);
    // No smaller layer's keyframe follows it.
    p.tick(t + 500 * MS);
    assert_eq!(shown(&mut p, t + 500 * MS).await, [MY_SHARE]);
    assert!(p.encoder.is_some(), "the preview goes on");
}

/// The keys the server has for `setup`'s lane, which are all of an older
/// lane's.
fn server_keys(setup: &LaneSetup) -> (LaneKeys, LaneKeys) {
    let old = LaneSetup {
        rev: E2E_REV - 1,
        ..setup.clone()
    };
    let [me, peer] = [1, 2].map(keypair);
    let ends = LaneEnds {
        me: &me,
        peer: PEER,
        server: KEY,
        share: MY_SHARE,
    };
    let (sharer, _) = LaneKeys::sharer(&old, &ends, None).unwrap();
    let ends = LaneEnds {
        me: &peer,
        peer: user(1),
        ..ends
    };
    let watcher = LaneKeys::watcher(&old, LaneAsk::new(&ends).0);
    (sharer, watcher)
}

fn sealed(keys: &mut LaneKeys, packet: Packet) -> Vec<u8> {
    let mut datagram = Vec::new();
    assert!(keys.seal(&written(packet), &mut datagram));
    datagram
}

/// The server holds the path keys. A share's packet that it seals with
/// them, as if it came from the other end, changes nothing at either end.
#[tokio::test]
async fn a_packet_of_the_share_sealed_with_the_path_key_is_dropped() {
    let t = Instant::now();
    let setup = LaneSetup::generate(LaneId(1), WIRE_REV);
    let (mut forger, _) = server_keys(&setup);
    let mut p = plane().await;
    watch(&mut p, Some(PEER));
    let keys = p.open(&setup, PEER, Role::Watcher, Vec::new(), t);
    let mut peer = Peer::new(keys).await;
    // Past the numbers the true end uses here, so that none is a repeat.
    for _ in 0..50 {
        sealed(&mut forger, Packet::Punch(LAN));
    }
    let mut path = sealed(&mut forger, Packet::Path(LAN));
    p.datagram(&mut path, peer.addr(0), t);
    assert!(p.lanes[&LaneId(1)].path.is_some(), "the server's to say");
    p.events.clear();
    let piece = fragments(0, Codec::H264, true, b"false").unwrap().next();
    let sound = Sound {
        frame: 0,
        data: b"opus",
    };
    for packet in [
        Packet::Fragment(piece.unwrap()),
        Packet::Sound(sound),
        Packet::Offer(Offer::new(Some(0), None, &[(640, 480)])),
        Packet::TooSlow,
    ] {
        let mut forged = sealed(&mut forger, packet);
        assert_eq!(p.datagram(&mut forged, peer.addr(0), t), None);
        let lane = p.lanes.get_mut(&LaneId(1)).expect("the watch goes on");
        let End::Watcher(watch) = &mut lane.end else {
            panic!("a watcher's lane")
        };
        assert_eq!((watch.meter.take(S).bitrate, watch.offer), (0, None));
        assert_eq!(p.events, []);
    }
    for _ in 0..60 {
        peer.seal(Packet::Punch(LAN));
    }
    let mut true_end = peer.seal(Packet::TooSlow);
    p.datagram(&mut true_end, peer.addr(0), t);
    assert_eq!(p.events[0], ended(PEER, ShareProblem::TooSlow));

    let setup = LaneSetup::generate(LaneId(1), WIRE_REV);
    let (_, mut forger) = server_keys(&setup);
    let mut p = plane().await;
    share(&mut p, Some(WINDOW));
    p.open(&setup, PEER, sharer(), Vec::new(), t);
    let want = |p: &Bound| match &p.lanes[&LaneId(1)].end {
        End::Sharer(s) => s.choice.want,
        End::Watcher(_) => panic!("a sharer's lane"),
    };
    for _ in 0..50 {
        sealed(&mut forger, Packet::Punch(LAN));
    }
    let mut forged = sealed(&mut forger, Packet::Want(Want::Nothing));
    p.datagram(&mut forged, SERVER, t);
    assert_eq!(want(&p), Want::Auto, "not the watcher's word");
}

/// A sharer sends nothing of its share, only what finds the path, until
/// the watcher showed that it can open it. The first handshake message
/// shows nothing: the server may send one again that it saw before.
#[tokio::test]
async fn the_share_goes_only_to_a_watcher_that_showed_its_keys() {
    let t = Instant::now();
    let mut p = plane().await;
    share(&mut p, Some(WINDOW));
    let setup = LaneSetup::generate(LaneId(1), WIRE_REV);
    let watcher = keypair(2);
    let ends = LaneEnds {
        me: &watcher,
        peer: user(1),
        server: KEY,
        share: MY_SHARE,
    };
    let (ask, hello) = LaneAsk::new(&ends);
    let decodes = [Codec::H264].into_iter().collect();
    let hello = Some(hello);
    let role = Role::Sharer { decodes, hello };
    p.plane.open(&setup, PEER, role, Vec::new(), t);
    let Some(ClientMsg::AnswerLane { lane, hello }) = p.take_msgs().pop() else {
        panic!("no answer")
    };
    assert_eq!(lane, LaneId(1));
    let mut peer = Peer::new(Some(LaneKeys::watcher(&setup, ask))).await;
    peer.send(0, &p, Packet::Answer(LAN)).await;
    take(&mut p, t).await;
    assert_eq!(p.lanes[&LaneId(1)].at(), Some(peer.addr(0)), "a path");
    assert!(peer.keys.answered(&hello));
    let show = |p: &mut Bound, at| {
        p.captured(frame(true, &[7; 10]), at);
        p.captured(Ok(Item::Sound(9, b"opus".to_vec())), at);
        p.tick(at);
    };
    show(&mut p, t);
    assert_eq!(peer.drain_all(0).await, [written(Packet::Path(LAN))]);

    peer.send(0, &p, Packet::Want(Want::Auto)).await;
    take(&mut p, t).await;
    show(&mut p, t + 20 * MS);
    let got = peer.drain_all(0).await;
    let kinds = |p: &[u8]| match Packet::parse(p) {
        Some(Packet::Fragment(_)) => 1,
        Some(Packet::Sound(_)) => 2,
        _ => 0,
    };
    let mut kinds: Vec<_> = got.iter().map(|p| kinds(p)).filter(|k| *k > 0).collect();
    kinds.sort_unstable();
    assert_eq!(kinds, [1, 2], "the picture and the sound");
}

/// A watcher without its first message, or with one that is not from it,
/// gets no lane: no answer, no punch and no share.
#[tokio::test]
async fn a_sharer_opens_no_lane_on_a_false_handshake() {
    let t = Instant::now();
    let mut p = plane().await;
    share(&mut p, Some(WINDOW));
    p.take_msgs();
    let other = keypair(3);
    let ends = LaneEnds {
        me: &other,
        peer: user(1),
        server: KEY,
        share: MY_SHARE,
    };
    let decodes = [Codec::H264].into_iter().collect();
    for hello in [None, Some(LaneAsk::new(&ends).1)] {
        let setup = LaneSetup::generate(LaneId(1), WIRE_REV);
        let at = vec![lan("127.0.0.1:9".parse().unwrap())];
        let role = Role::Sharer { decodes, hello };
        p.plane.open(&setup, PEER, role, at, t);
        p.plane.tick(t + 20 * MS);
        assert!(p.lanes.is_empty() && p.msgs.is_empty());
        assert_eq!(p.plane.sent().count(), 0);
    }
}

/// The watch whose answer is false ends as failed, with or without a path,
/// and shows nothing before: the server's keys do not stand in. Nor does it
/// count as open, or the core would ask for the share again and again.
#[tokio::test]
async fn a_watch_with_a_false_answer_ends_as_failed() {
    let t = Instant::now();
    for path in [false, true] {
        let mut p = plane().await;
        watch(&mut p, Some(PEER));
        let setup = LaneSetup::generate(LaneId(1), WIRE_REV);
        let opened = p.open_unanswered(&setup, PEER, Role::Watcher, Vec::new(), t);
        let (keys, _true_answer) = opened.unwrap();
        let mut peer = Peer::new(Some(keys)).await;
        if path {
            peer.send(0, &p, Packet::Path(LAN)).await;
            take(&mut p, t).await;
            assert!(p.lanes[&LaneId(1)].path.is_some());
            let sent = peer.drain_all(0).await;
            assert_eq!(sent, [written(Packet::Answer(LAN))], "no content yet");
        }
        assert_eq!(p.events, [PlaneEvent::Watching(Some((PEER, false)))]);
        let other = keypair(3);
        let ends = LaneEnds {
            me: &other,
            peer: user(1),
            server: KEY,
            share: PEER_SHARE,
        };
        p.events.clear();
        p.plane.answered(LaneId(1), &LaneAsk::new(&ends).1);
        assert_eq!(p.events[0], ended(PEER, ShareProblem::Unreachable));
        assert!(p.lanes.is_empty());
    }
}

/// The first answer counts. One more, or one for a lane this user does not
/// watch, changes nothing.
#[tokio::test]
async fn an_answer_no_lane_waits_for_changes_nothing() {
    let t = Instant::now();
    let (mut p, mut peer) = watching(t).await;
    let me = keypair(2);
    let ends = LaneEnds {
        me: &me,
        peer: user(1),
        server: KEY,
        share: PEER_SHARE,
    };
    let again = LaneAsk::new(&ends).1;
    for lane in [1, 2] {
        p.plane.answered(LaneId(lane), &again);
    }
    assert!(p.lanes.contains_key(&LaneId(1)));
    let sound = Sound {
        frame: 0,
        data: b"opus",
    };
    peer.send(0, &p, Packet::Sound(sound)).await;
    take(&mut p, t).await;
    let (mut s, _watcher) = sharing(t).await;
    s.plane.answered(LaneId(1), &again);
    assert!(s.lanes.contains_key(&LaneId(1)));
}

/// The watcher shows its keys as soon as it can: with its first answer to
/// a punch, and else as the sharer's answer comes on a lane with a path.
#[tokio::test]
async fn a_watcher_shows_its_keys_at_once() {
    let t = Instant::now();
    let mut p = plane().await;
    watch(&mut p, Some(PEER));
    let keys = open_at(&mut p, 1, PEER, Role::Watcher, Vec::new(), t);
    let mut peer = Peer::new(keys).await;
    peer.send(0, &p, Packet::Punch(LAN)).await;
    take(&mut p, t).await;
    let want = written(Packet::Want(Want::Auto));
    let first = [written(Packet::Answer(LAN)), want.clone()];
    assert_eq!(peer.drain_all(0).await, first);

    let mut p = plane().await;
    watch(&mut p, Some(PEER));
    let setup = LaneSetup::generate(LaneId(1), WIRE_REV);
    let opened = p.open_unanswered(&setup, PEER, Role::Watcher, Vec::new(), t);
    let (keys, answer) = opened.unwrap();
    let mut peer = Peer::new(Some(keys)).await;
    peer.send(0, &p, Packet::Path(LAN)).await;
    take(&mut p, t).await;
    assert_eq!(peer.drain_all(0).await, [written(Packet::Answer(LAN))]);
    p.events.clear();
    p.plane.answered(LaneId(1), &answer.unwrap());
    assert_eq!(p.events, [PlaneEvent::Watching(Some((PEER, true)))]);
    p.flush();
    assert_eq!(peer.drain_all(0).await, [want]);
}
