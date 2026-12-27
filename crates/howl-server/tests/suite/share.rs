//! Shares and their lanes, seen from real sessions.

use std::net::SocketAddr;

use crate::common::{Session, held, id, open, start};
use howl_proto::{
    Candidate, ClientMsg, CloseReason, Codec, IDLE_TIMEOUT, Keypair, LaneAsk, LaneEnds, LaneId,
    LaneKeys, MAX_DATAGRAM, Packet, Reach, Role, SHARE_GRACE, ServerKey, ServerMsg, ShareEnd,
    ShareId, ShareKind, Sound, Via, WIRE_REV, wire,
};
use tokio::net::UdpSocket;
use tokio::time::{Duration, advance};

/// The id Ann's client gave her share.
const ANNS: ShareId = ShareId(7);

fn share() -> ClientMsg {
    ClientMsg::Share {
        id: ANNS,
        kind: ShareKind::Screen,
        paused: false,
        encodes: [Codec::H264].into_iter().collect(),
    }
}

fn watch(share: ShareId) -> ClientMsg {
    ClientMsg::Watch {
        share,
        decodes: [Codec::H264].into_iter().collect(),
        hello: None,
    }
}

/// Media sockets at each of `at`.
fn claims(at: &[&str]) -> ClientMsg {
    ClientMsg::Candidates(addrs(at))
}

fn addrs(all: &[&str]) -> Vec<SocketAddr> {
    all.iter().map(|a| a.parse().unwrap()).collect()
}

/// The lane's id and the peer's candidates, from the next message.
async fn lane(member: &mut Session) -> (LaneId, Vec<SocketAddr>) {
    match member.next().await {
        ServerMsg::Lane {
            lane, candidates, ..
        } => (lane.id, candidates.iter().map(|c| c.at).collect()),
        other => panic!("no Lane: {other:?}"),
    }
}

/// Reads up to the end of `share`, and says how it ended.
async fn end_of(watcher: &mut Session, share: ShareId) -> ShareEnd {
    loop {
        if let ServerMsg::ShareEnded { id, end } = watcher.next().await
            && id == share
        {
            return end;
        }
    }
}

/// The ends of shares `member` hears of before the answer to a ping,
/// which the hub sends after all it did so far.
async fn ended_by_pong(member: &mut Session) -> Vec<(ShareId, ShareEnd)> {
    member.send(ClientMsg::Ping).await;
    let mut ended = Vec::new();
    loop {
        match member.next().await {
            ServerMsg::Pong => return ended,
            ServerMsg::ShareEnded { id, end } => ended.push((id, end)),
            _ => {}
        }
    }
}

/// Ann shares at `a` and Bob watches her share from `b`: Bob's lane, the
/// candidates he got, and the share.
async fn watching(
    ann: &mut Session,
    bob: &mut Session,
    a: &[&str],
    b: &[&str],
) -> (LaneId, Vec<SocketAddr>, ShareId) {
    ann.send(claims(a)).await;
    ann.send(share()).await;
    let started = ann.started(ann.id).await;
    assert_eq!(bob.started(ann.id).await, started);
    bob.send(claims(b)).await;
    bob.send(watch(started.id)).await;
    let (lane, candidates) = lane(bob).await;
    (lane, candidates, started.id)
}

/// The test's links come from loopback, so loopback candidates pass, and
/// a global IPv6 address passes from a server on IPv4.
#[tokio::test(start_paused = true)]
async fn a_lane_carries_only_the_candidates_a_peer_may_punch() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let invite = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", invite).await;
        let bad = ["192.0.2.9:5000", "10.0.0.1:0", "224.0.0.1:5000"];
        let anns = [&bad[..], &["10.0.0.1:5000", "127.0.0.1:5001"]].concat();
        let bobs = [&["192.168.1.2:6000", "[2408:8000::2]:6000"], &bad[..]].concat();
        let (id, to_bob, _) = watching(&mut ann, &mut bob, &anns, &bobs).await;
        assert_eq!(to_bob, addrs(&["10.0.0.1:5000", "127.0.0.1:5001"]));
        let (same, to_ann) = lane(&mut ann).await;
        let want = addrs(&["192.168.1.2:6000", "[2408:8000::2]:6000"]);
        assert_eq!((same, to_ann), (id, want));
    })
    .await;
}

/// A session's new candidates go to the other end of each of its open
/// lanes, and to no one else.
#[tokio::test(start_paused = true)]
async fn new_candidates_reach_only_the_other_end_of_each_open_lane() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let invite = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", invite).await;
        let invite = ann.invite(false).await;
        let mut cy = Session::join(addr, &key, "Cy", invite).await;
        let (id, _, _) = watching(&mut ann, &mut bob, &[], &[]).await;
        lane(&mut ann).await;
        ann.send(claims(&["10.0.0.2:5000"])).await;
        let at = |a: &str| Candidate {
            at: a.parse().unwrap(),
            reach: Reach::Lan,
        };
        let to_bob = ServerMsg::Candidates {
            lane: id,
            candidates: vec![at("10.0.0.2:5000")],
        };
        assert_eq!(bob.next().await, to_bob);
        bob.send(claims(&["10.0.0.3:5000"])).await;
        let to_ann = ServerMsg::Candidates {
            lane: id,
            candidates: vec![at("10.0.0.3:5000")],
        };
        assert_eq!(ann.next().await, to_ann);
        cy.send(ClientMsg::Ping).await;
        let mut got = Vec::new();
        loop {
            match cy.next().await {
                ServerMsg::Pong => break,
                msg => got.push(msg),
            }
        }
        let candidates = |m: &ServerMsg| matches!(m, ServerMsg::Candidates { .. });
        assert!(!got.iter().any(candidates), "{got:?}");
    })
    .await;
}

/// The hub delivers the news of a removed session's share at the end of the
/// step that removed it, so only its own loop shows that the news goes out.
///
/// A sharer whose link closes without a `Bye` may be back soon, as a
/// proxy or a NAT on the path closes or resets the link just as a client
/// that quits does: the share is lost. One who says `Bye` first is not
/// coming back: the share stops. Either way its lane closes. A close with
/// messages unread resets the link.
#[tokio::test(start_paused = true)]
async fn only_a_sharer_who_says_bye_stops_its_share_as_its_link_closes() {
    for read_all in [false, true] {
        held(leave(read_all, false)).await;
        held(leave(read_all, true)).await;
    }
}

/// Ann's link closes while Bob watches her share, with or without
/// messages unread, and with or without her `Bye` first.
async fn leave(read_all: bool, bye: bool) {
    let (addr, key, admin) = start().await;
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let invite = ann.invite(false).await;
    let mut bob = Session::join(addr, &key, "Bob", invite).await;
    let (lane, _, share) = watching(&mut ann, &mut bob, &[], &[]).await;
    if read_all {
        // The last message for Ann: her end of the lane.
        self::lane(&mut ann).await;
    }
    if bye {
        ann.send(ClientMsg::Bye).await;
    }
    let ann_id = ann.id;
    drop(ann);
    bob.until(&ServerMsg::Left(ann_id)).await;
    // The hub answers the Ping only after it has done with the leave.
    bob.send(ClientMsg::Ping).await;
    let mut got = Vec::new();
    loop {
        match bob.next().await {
            ServerMsg::Pong => break,
            msg => got.push(msg),
        }
    }
    assert!(got.contains(&ServerMsg::LaneClosed(lane)), "{got:?}");
    let ended = ServerMsg::ShareEnded {
        id: share,
        end: if bye {
            ShareEnd::Stopped
        } else {
            ShareEnd::Lost
        },
    };
    assert!(
        got.contains(&ended),
        "read all {read_all}, bye {bye}: {got:?}"
    );
}

/// An admin's kick is final: the kicked sharer's share stops.
#[tokio::test(start_paused = true)]
async fn a_kicked_sharers_share_stops() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let invite = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", invite).await;
        let (_, _, share) = watching(&mut bob, &mut ann, &[], &[]).await;
        ann.send(ClientMsg::Kick(bob.id)).await;
        assert_eq!(end_of(&mut ann, share).await, ShareEnd::Stopped);
    })
    .await;
}

/// A sharer whose link goes silent, as when their network drops, may be
/// back soon: the share is lost, not stopped.
#[tokio::test(start_paused = true)]
async fn a_silent_sharers_share_is_lost() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let invite = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", invite).await;
        let (_, _, share) = watching(&mut ann, &mut bob, &[], &[]).await;
        // Bob pings halfway, so only Ann's link times out.
        advance(IDLE_TIMEOUT / 2).await;
        bob.send(ClientMsg::Ping).await;
        bob.until(&ServerMsg::Pong).await;
        advance(IDLE_TIMEOUT / 2 + Duration::from_secs(1)).await;
        assert_eq!(end_of(&mut bob, share).await, ShareEnd::Lost);
    })
    .await;
}

/// A sharer whose link drops logs in again and shares again: its watcher
/// hears that the share is lost, so it may wait for it, and the share
/// comes back under the id the sharer named, which the watcher watches
/// again.
#[tokio::test(start_paused = true)]
async fn a_sharer_back_from_a_drop_shares_the_same_share_again() {
    held(async {
        let (addr, key, admin) = start().await;
        let me = Keypair::generate();
        let mut ann = Session::log_in(addr, &key, &me, &open("Ann", Some(admin)))
            .await
            .unwrap();
        let invite = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", invite).await;
        let (_, _, share_id) = watching(&mut ann, &mut bob, &[], &[]).await;
        assert_eq!(share_id, ANNS);

        let back = Session::log_in(addr, &key, &me, &open("Ann", None)).await;
        let mut back = back.unwrap();
        let left = bob.next().await;
        assert_eq!(left, ServerMsg::Left(id(&me)));
        assert_eq!(end_of(&mut bob, ANNS).await, ShareEnd::Lost);
        back.send(share()).await;
        assert_eq!(bob.started(id(&me)).await.id, ANNS);
        bob.send(watch(ANNS)).await;
        lane(&mut bob).await;

        advance(SHARE_GRACE).await;
        assert_eq!(ended_by_pong(&mut bob).await, [], "the share runs again");
    })
    .await;
}

/// A sharer whose link closed without a `Bye` and who has not shared
/// again within `SHARE_GRACE`, as when the system killed their app, is
/// gone: the share stops then, so its watchers wait no longer.
#[tokio::test(start_paused = true)]
async fn a_lost_share_stops_once_its_sharer_is_not_back_in_time() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let invite = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", invite).await;
        let (_, _, share) = watching(&mut ann, &mut bob, &[], &[]).await;
        drop(ann);
        assert_eq!(end_of(&mut bob, share).await, ShareEnd::Lost);
        advance(SHARE_GRACE - Duration::from_millis(1)).await;
        assert_eq!(ended_by_pong(&mut bob).await, [], "still waiting");
        advance(Duration::from_millis(1)).await;
        assert_eq!(end_of(&mut bob, share).await, ShareEnd::Stopped);
    })
    .await;
}

/// The two ends of a lane make their own keys with the messages the
/// server passes on, and the share passes its relay sealed with them.
#[tokio::test(start_paused = true)]
async fn a_share_through_the_relay_opens_with_the_ends_own_keys_alone() {
    held(async {
        let (addr, key, admin) = start().await;
        let users = [Keypair::generate(), Keypair::generate()];
        let ends = |n: usize| LaneEnds {
            me: &users[n],
            peer: id(&users[1 - n]),
            server: ServerKey(key),
            share: ANNS,
        };
        let log_in = async |n: usize, name, invite| {
            let session = Session::log_in(addr, &key, &users[n], &open(name, Some(invite))).await;
            session.unwrap()
        };
        let mut ann = log_in(0, "Ann", admin).await;
        let invite = ann.invite(false).await;
        let mut bob = log_in(1, "Bob", invite).await;
        ann.send(share()).await;
        ann.started(ann.id).await;
        bob.started(ann.id).await;
        let (ask, hello) = LaneAsk::new(&ends(1));
        bob.send(ClientMsg::Watch {
            share: ANNS,
            decodes: [Codec::H264].into_iter().collect(),
            hello: Some(hello),
        })
        .await;
        let ServerMsg::Lane { lane: setup, .. } = bob.next().await else {
            panic!("no lane for Bob")
        };
        let ServerMsg::Lane { role, .. } = ann.next().await else {
            panic!("no lane for Ann")
        };
        let Role::Sharer { hello, .. } = role else {
            panic!("{role:?}")
        };
        let (mut sharer, answer) = LaneKeys::sharer(&setup, &ends(0), hello.as_ref()).unwrap();
        ann.send(ClientMsg::AnswerLane {
            lane: setup.id,
            hello: answer.unwrap(),
        })
        .await;
        let ServerMsg::LaneAnswered { lane, hello } = bob.next().await else {
            panic!("no answer")
        };
        assert_eq!(lane, setup.id);
        let mut watcher = LaneKeys::watcher(&setup, ask);
        assert!(watcher.answered(&hello));

        ann.send(ClientMsg::Relay(lane)).await;
        for member in [&mut ann, &mut bob] {
            assert_eq!(member.next().await, ServerMsg::Relayed(lane));
        }
        let sockets = [udp_to(addr).await, udp_to(addr).await];
        let mut buf = [0; MAX_DATAGRAM];
        // Bob's place is not known yet, so this one only shows Ann's.
        send(&sockets[0], &mut sharer, Packet::Punch(Via::Relay)).await;
        send(&sockets[1], &mut watcher, Packet::Punch(Via::Relay)).await;
        let n = sockets[0].recv(&mut buf).await.unwrap();
        let punch = Some(Packet::Punch(Via::Relay));
        assert_eq!(sharer.open(&mut buf[..n]), punch);
        send(&sockets[1], &mut watcher, Packet::Keyframe).await;
        let n = sockets[0].recv(&mut buf).await.unwrap();
        assert_eq!(sharer.open(&mut buf[..n]), Some(Packet::Keyframe));
        let sound = Packet::Sound(Sound {
            frame: 0,
            data: b"opus",
        });
        send(&sockets[0], &mut sharer, sound).await;
        let n = sockets[1].recv(&mut buf).await.unwrap();
        let [mut servers, _] = setup.path_openers();
        assert_eq!(servers.open(&buf[..n]), None, "the server cannot");
        assert_eq!(watcher.open(&mut buf[..n]), Some(sound));
    })
    .await;
}

async fn udp_to(server: SocketAddr) -> UdpSocket {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    udp.connect(server).await.unwrap();
    udp
}

async fn send(udp: &UdpSocket, keys: &mut LaneKeys, packet: Packet<'_>) {
    let (mut plain, mut datagram) = (Vec::new(), Vec::new());
    packet.write(&mut plain);
    assert!(keys.seal(&plain, &mut datagram));
    udp.send(&datagram).await.unwrap();
}

/// The two messages have one size. Another is a bad message like any
/// other, and ends the link of who sent it.
#[tokio::test(start_paused = true)]
async fn a_handshake_message_of_another_size_ends_the_link() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let me = Keypair::generate();
        let ends = LaneEnds {
            me: &me,
            peer: ann.id,
            server: ServerKey(key),
            share: ANNS,
        };
        let msg = ClientMsg::AnswerLane {
            lane: LaneId(1),
            hello: LaneAsk::new(&ends).1,
        };
        // Bytes in an array go as they are.
        let whole: [u8; 50] = wire::to_vec(&msg, WIRE_REV).unwrap().try_into().unwrap();
        ann.link.send(&whole).await.unwrap();
        ann.send(ClientMsg::Ping).await;
        assert_eq!(ann.next().await, ServerMsg::Pong, "no lane of hers");
        let invites = [ann.invite(false).await, ann.invite(false).await];
        let mut bob = Session::join(addr, &key, "Bob", invites[0]).await;
        let short: [u8; 49] = *whole.first_chunk().unwrap();
        bob.link.send(&short).await.unwrap();
        let mut cy = Session::join(addr, &key, "Cy", invites[1]).await;
        let mut long = [0; 51];
        long[..50].copy_from_slice(&whole);
        cy.link.send(&long).await.unwrap();
        for member in [&mut bob, &mut cy] {
            member
                .until(&ServerMsg::Closed(CloseReason::BadMessage))
                .await;
        }
    })
    .await;
}
