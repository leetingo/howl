use howl_proto::PING_INTERVAL;

use super::*;
use crate::view::{LINK_HISTORY, LinkMark};

fn rtts(t: &mut T) -> Vec<Option<u16>> {
    t.room(A).link.iter().map(|m| m.rtt_ms()).collect()
}

fn pong(t: &mut T, link: u64, ms: u64) {
    t.event(A, link, LinkEvent::Rtt(Duration::from_millis(ms)));
}

/// Each `Pong`'s datagrams due and lost.
fn losses(t: &mut T) -> Vec<(u32, u32)> {
    (t.room(A).link.iter())
        .filter_map(|m| match *m {
            LinkMark::Pong { due, lost, .. } => Some((due, lost)),
            LinkMark::Dropped { .. } => None,
        })
        .collect()
}

/// The server's datagrams `seqs` of this session, all from user 2.
fn hear(t: &mut T, link: u64, seqs: impl IntoIterator<Item = u64>) {
    for seq in seqs {
        t.m.voice_in(A, link, seq, VoiceId(2));
    }
}

/// Each ping that returns adds its round trip at the time it came, and
/// the link keeps the newest `LINK_HISTORY` of them.
#[test]
fn each_ping_adds_its_round_trip_at_its_time() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    assert!(t.room(A).link.is_empty());
    let before = now_ms();
    pong(&mut t, link, 28);
    pong(&mut t, link, 70_000);
    assert_eq!(rtts(&mut t), [Some(28), Some(u16::MAX)]);
    let at: Vec<_> = t.room(A).link.iter().map(|m| m.at_ms()).collect();
    assert!(at[0] >= before && at[0] <= at[1] && at[1] <= now_ms());
    for ms in 0..LINK_HISTORY as u64 {
        pong(&mut t, link, ms);
    }
    let rtts = rtts(&mut t);
    assert_eq!(rtts.len(), LINK_HISTORY);
    assert_eq!((rtts[0], rtts[LINK_HISTORY - 1]), (Some(0), Some(359)));
}

/// A drop is one mark, however long it lasts: time passing while the
/// link is down adds nothing, so the history keeps real time. The next
/// session's pings go on in the same history. Leaving clears it.
#[test]
fn a_drop_is_one_mark_and_leaving_clears_the_history() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let came = t.room(A).online_ms.expect("online");
    assert!(came.abs_diff(now_ms()) < 60_000);
    pong(&mut t, link, 30);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(t.room(A).online_ms, None);
    t.pass(PING_INTERVAL * 3);
    assert_eq!(rtts(&mut t), [Some(30), None]);
    t.act(Action::Connect(A));
    let link = t.link(A);
    t.event(A, link, welcome(vec!["Lobby".into()], vec![]));
    pong(&mut t, link, 40);
    t.pass(PING_INTERVAL * 3);
    assert_eq!(rtts(&mut t), [Some(30), None, Some(40)]);
    let at: Vec<_> = t.room(A).link.iter().map(|m| m.at_ms()).collect();
    assert!(at.is_sorted(), "{at:?}");
    t.act(Action::Disconnect(A));
    let link = t.online(A, vec![]);
    pong(&mut t, link, 50);
    assert_eq!(rtts(&mut t), [Some(50)]);
}

/// Whether voice is blocked belongs to the session: the link says it, a
/// drop ends it, and the next session starts without it.
#[test]
fn blocked_voice_shows_only_for_the_session_that_said_it() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    assert!(!t.room(A).voice_blocked);
    t.event(A, link, LinkEvent::VoiceBlocked(true));
    assert!(t.room(A).voice_blocked);
    t.event(A, link, LinkEvent::VoiceBlocked(false));
    assert!(!t.room(A).voice_blocked);
    t.event(A, link, LinkEvent::VoiceBlocked(true));
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert!(!t.room(A).voice_blocked, "the link is down");
    t.act(Action::Connect(A));
    let link = t.link(A);
    t.event(A, link, welcome(vec!["Lobby".into()], vec![]));
    assert!(!t.room(A).voice_blocked, "a new session");
}

/// A first connection that fails marks nothing: the link never was up.
#[test]
fn a_first_connection_that_fails_marks_nothing() {
    let mut t = T::new();
    t.act(Action::Connect(A));
    let link = t.link(A);
    t.event(A, link, LinkEvent::Lost(Failure::Unreachable));
    t.pass(PING_INTERVAL * 3);
    let link = t.link(A);
    t.event(A, link, welcome(vec!["Lobby".into()], vec![]));
    pong(&mut t, link, 40);
    assert_eq!(rtts(&mut t), [Some(40)]);
}

/// The server numbers each datagram it sends this session, so a pause
/// in a speaker's voice skips no number: no loss, however long the pause.
#[test]
fn a_pause_in_speech_is_no_loss() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    // Per interval 10 frames, a pause of 400, 420 or 440 ms, 10 frames:
    // the server numbers the 20 it sent one after the other.
    for from in [0, 20, 40] {
        hear(&mut t, link, from..from + 20);
        pong(&mut t, link, 20);
    }
    assert_eq!(losses(&mut t), [(20, 0); 3]);
}

/// Every number skipped is a datagram lost, however many in a row: 4 in
/// a row of 50 is 4 of 50, 8 %.
#[test]
fn a_run_of_loss_counts_in_full() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    hear(&mut t, link, (0..50).filter(|s| !(20..24).contains(s)));
    pong(&mut t, link, 20);
    // A session's first datagram heard may come after some lost.
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    t.act(Action::Connect(A));
    let link = t.link(A);
    t.event(A, link, welcome(vec!["Lobby".into()], vec![user(2, 1)]));
    hear(&mut t, link, 5..10);
    pong(&mut t, link, 20);
    assert_eq!(losses(&mut t), [(50, 4), (10, 5)]);
}

/// A datagram that comes late corrects the interval its gap counted in,
/// not the one it came in; one too late stays lost.
#[test]
fn a_late_datagram_corrects_its_own_interval() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1), user(3, 1)]);
    hear(&mut t, link, [0, 2]);
    pong(&mut t, link, 20);
    hear(&mut t, link, [3, 5, 1]);
    pong(&mut t, link, 20);
    assert_eq!(losses(&mut t), [(3, 0), (3, 1)]);
    hear(&mut t, link, [6, 8, 7]);
    pong(&mut t, link, 20);
    assert_eq!(losses(&mut t)[2], (3, 0), "late within its own interval");
    hear(&mut t, link, [300, 9]);
    pong(&mut t, link, 20);
    assert_eq!(losses(&mut t)[3], (292, 291), "9 came over 128 behind");
}

/// Every datagram the server sent counts, whoever spoke, but only on the
/// session's own link.
#[test]
fn every_datagram_of_the_session_counts_and_no_other() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    assert_eq!(t.m.voice_in(A, link, 0, VoiceId(9)), None);
    assert!(t.m.voice_in(A, link, 1, VoiceId(2)).is_some());
    assert_eq!(t.m.voice_in(A, link + 1, 5, VoiceId(2)), None);
    pong(&mut t, link, 20);
    assert_eq!(losses(&mut t), [(2, 0)]);
}

/// A late datagram that corrects a ping already shown reaches the front
/// end, so a grade poor by loss does not stay poor until the next ping.
/// A datagram that corrects nothing shown tells it nothing.
#[test]
fn a_late_correction_reaches_the_front_end() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    hear(&mut t, link, (0..100).filter(|s| !(90..96).contains(s)));
    pong(&mut t, link, 33);
    t.m.updates();
    let shown = |t: &mut T| -> Vec<Vec<(u32, u32)>> {
        (t.m.updates().into_iter())
            .filter_map(|u| match u {
                Update::Servers(s) => Some(s[0].room.as_ref().unwrap().link.clone()),
                _ => None,
            })
            .map(|link| {
                (link.iter())
                    .filter_map(|m| match *m {
                        LinkMark::Pong { due, lost, .. } => Some((due, lost)),
                        LinkMark::Dropped { .. } => None,
                    })
                    .collect()
            })
            .collect()
    };
    hear(&mut t, link, [100, 101]);
    assert_eq!(shown(&mut t), Vec::<Vec<_>>::new(), "news of nothing shown");
    hear(&mut t, link, [93]);
    assert_eq!(shown(&mut t), [[(100, 5)]], "6 of 100 lost, then 5");
}

/// Voice goes twice while the link loses 2 % or more, and until some 30 s
/// after. A few datagrams prove nothing, and a new session starts at none.
#[test]
fn a_link_is_lossy_from_2_percent_lost_until_30_s_after() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    hear(&mut t, link, (0..60).filter(|s| s % 10 != 5));
    assert!(!t.m.lossy(A), "60 datagrams prove nothing");
    hear(&mut t, link, (60..200).filter(|s| s % 10 != 5));
    assert!(t.m.lossy(A), "10 % lost");
    pong(&mut t, link, 30);
    for quiet in 0..2 {
        pong(&mut t, link, 30);
        assert!(t.m.lossy(A), "{quiet} pings later, with no voice");
    }
    pong(&mut t, link, 30);
    assert!(!t.m.lossy(A), "three pings later");
    hear(&mut t, link, (200..1200).filter(|s| s % 100 != 50));
    assert!(!t.m.lossy(A), "1 % lost");
}
