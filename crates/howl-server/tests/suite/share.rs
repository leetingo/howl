//! Shares and their lanes, seen from real sessions.

use std::net::SocketAddr;

use crate::common::{Session, held, id, open, start};
use howl_proto::{
    Candidate, ClientMsg, Codec, IDLE_TIMEOUT, Keypair, LaneId, Reach, SHARE_GRACE, ServerMsg,
    ShareEnd, ShareId, ShareKind,
};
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
