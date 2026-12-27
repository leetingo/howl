//! Who shares in each channel, the lanes from each sharer to its
//! watchers, and which lanes the server relays. It decides only: the hub
//! delivers the news it returns.

use howl_proto::{
    Candidate, ChannelId, Codec, Codecs, E2E_REV, LaneHello, LaneId, LaneSetup, MAX_WATCHERS, Role,
    SHARE_GRACE, ServerMsg, ShareEnd, ShareId, ShareInfo, ShareKind, ShareRefusal, UserId,
    share_fits,
};
use std::collections::HashMap;
use tokio::time::Instant;

use crate::stills::Jpeg;

/// Who gets a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum To {
    All,
    AllBut(UserId),
    User(UserId),
}

impl To {
    /// Whether the session of `id` gets the message.
    pub fn has(self, id: UserId) -> bool {
        match self {
            To::All => true,
            To::AllBut(other) => id != other,
            To::User(user) => id == user,
        }
    }
}

pub type News = Vec<(To, ServerMsg)>;

/// What a sharer asks for.
pub struct Share {
    /// As the sharer named it.
    pub id: ShareId,
    pub kind: ShareKind,
    pub paused: bool,
    /// What the sharer can send in.
    pub encodes: Codecs,
    pub channel: ChannelId,
    /// The sharer's session revision.
    pub rev: u16,
}

/// A share that runs: when it started, as every client hears of it, and
/// what its sharer asked for last.
struct Running {
    started: u64,
    ask: Share,
    /// The newest picture of it, never written to the disk.
    still: Option<Jpeg>,
}

/// A share lost with its sharer's link.
struct Lost {
    share: ShareId,
    /// Until when it waits for them to share it again.
    until: Instant,
}

struct Lane {
    sharer: UserId,
    watcher: UserId,
    /// Kept for the relay, which checks whose datagram moves an address.
    setup: LaneSetup,
    /// Whether the sharer's answer went to the watcher.
    answered: bool,
    relayed: bool,
}

pub struct Shares {
    shares: HashMap<UserId, Running>,
    /// By sharer.
    lost: HashMap<UserId, Lost>,
    lanes: HashMap<LaneId, Lane>,
    /// What the relayed lanes may carry together, in bits per second.
    relay_total: u64,
}

/// The lane to relay, and its sharer and watcher.
pub type Relay = (LaneSetup, [UserId; 2]);

impl Shares {
    /// Shares whose relayed lanes carry at most `relay_mbps` together.
    pub fn new(relay_mbps: u32) -> Self {
        Self {
            shares: HashMap::new(),
            lost: HashMap::new(),
            lanes: HashMap::new(),
            relay_total: u64::from(relay_mbps) * 1_000_000,
        }
    }

    /// Starts `id`'s share in its channel at `now`, in milliseconds since
    /// the Unix epoch, or changes it. A share of another id or kind is a
    /// new share, which ends the old one and its lanes. The id of another
    /// user's share starts nothing.
    pub fn share(&mut self, id: UserId, share: Share, now: u64) -> News {
        let others = (self.shares.iter()).filter(|(u, _)| **u != id);
        if others.clone().any(|(_, s)| s.ask.id == share.id) {
            return Vec::new();
        }
        let here = others.filter(|(_, s)| s.ask.channel == share.channel);
        if !share_fits(here.count()) {
            return refused(id, ShareRefusal::TooManyShares);
        }
        let mut news = Vec::new();
        if let Some(lost) = self.lost.remove(&id)
            && lost.share != share.id
        {
            news.push(ended(lost.share));
        }
        match self.shares.get_mut(&id) {
            Some(old) if old.ask.id == share.id && old.ask.kind == share.kind => {
                let paused = old.ask.paused != share.paused;
                old.ask = share;
                if paused {
                    news.push(self.changed(id));
                }
                return news;
            }
            Some(_) => news.extend(self.stop(id, ShareEnd::Stopped)),
            None => {}
        }
        let running = Running {
            started: now,
            ask: share,
            still: None,
        };
        self.shares.insert(id, running);
        let info = self.info(id).expect("inserted above");
        news.push((To::All, ServerMsg::ShareStarted(info)));
        news
    }

    pub fn stop(&mut self, id: UserId, end: ShareEnd) -> News {
        let Some(share) = self.shares.remove(&id) else {
            return Vec::new();
        };
        let mut news = self.close(|l| l.sharer == id);
        let ended = ServerMsg::ShareEnded {
            id: share.ask.id,
            end,
        };
        news.push((To::All, ended));
        news
    }

    /// `id`, in `channel` at session revision `rev`, watches `share` on a
    /// new lane `lane`, in place of the share it watched; each end hears
    /// where the other is now, as `at` gives it, and the sharer the
    /// watcher's `hello`. A refused watch leaves the one it watched.
    #[allow(clippy::too_many_arguments)]
    pub fn watch(
        &mut self,
        id: UserId,
        channel: ChannelId,
        share: ShareId,
        decodes: Codecs,
        hello: Option<LaneHello>,
        lane: LaneId,
        rev: u16,
        at: impl Fn(UserId) -> Vec<Candidate>,
    ) -> News {
        let found = (self.shares.iter())
            .find(|(u, s)| s.ask.id == share && s.ask.channel == channel && **u != id);
        let Some((&user, running)) = found else {
            return refused(id, ShareRefusal::NotSharing(share));
        };
        if self.watching(id) == Some(user) {
            return Vec::new();
        }
        let share_id = share;
        let share = &running.ask;
        // H.264 for the next watchers, as a sharer whose watchers have no
        // other codec in common sends that; and a codec this sharer sends.
        let sent = Codec::BEST_FIRST
            .iter()
            .any(|c| share.encodes.has(*c) && decodes.has(*c));
        if !decodes.has(Codec::H264) || !sent {
            return refused(id, ShareRefusal::CannotDecode(share_id));
        }
        if self.full(user) {
            return refused(id, ShareRefusal::TooManyWatchers(share_id));
        }
        let setup = LaneSetup::generate(lane, rev.min(share.rev));
        let to_watcher = ServerMsg::Lane {
            lane: setup.clone(),
            peer: user,
            role: Role::Watcher,
            candidates: at(user),
        };
        let to_sharer = ServerMsg::Lane {
            lane: setup.clone(),
            peer: id,
            role: Role::Sharer { decodes, hello },
            candidates: at(id),
        };
        let mut news = self.unwatch(id);
        let ends = Lane {
            sharer: user,
            watcher: id,
            setup,
            answered: false,
            relayed: false,
        };
        self.lanes.insert(lane, ends);
        news.extend([(To::User(user), to_sharer), (To::User(id), to_watcher)]);
        if self.full(user) {
            news.push(self.changed(user));
        }
        news
    }

    /// `id`, the sharer of `lane`, answers its watcher's `hello`, once.
    pub fn answer(&mut self, id: UserId, lane: LaneId, hello: LaneHello) -> News {
        let found = self.lanes.get_mut(&lane);
        // An older watcher's session has no `LaneAnswered`.
        let due = |l: &&mut Lane| l.sharer == id && l.setup.rev >= E2E_REV && !l.answered;
        let Some(l) = found.filter(due) else {
            return Vec::new();
        };
        l.answered = true;
        vec![(To::User(l.watcher), ServerMsg::LaneAnswered { lane, hello })]
    }

    pub fn unwatch(&mut self, id: UserId) -> News {
        self.close(|l| l.watcher == id)
    }

    /// Whether the relay carries the lanes it relays and `more` lanes
    /// besides, each at `bitrate`.
    pub fn carries(&self, more: u64, bitrate: u32) -> bool {
        let relayed = self.lanes.values().filter(|l| l.relayed).count() as u64;
        (relayed + more) * u64::from(bitrate) <= self.relay_total
    }

    /// `id`, the sharer of `lane`, found no straight path on it, or one too
    /// slow: the relay takes the lane if it has room for one more at
    /// `bitrate`, else the watcher hears that it has none.
    pub fn relay(&mut self, id: UserId, lane: LaneId, bitrate: u32) -> (News, Option<Relay>) {
        let room = self.carries(1, bitrate);
        let Some(l) = (self.lanes.get_mut(&lane)).filter(|l| l.sharer == id && !l.relayed) else {
            return (Vec::new(), None);
        };
        if !room {
            return (
                vec![(To::User(l.watcher), ServerMsg::RelayFull(lane))],
                None,
            );
        }
        l.relayed = true;
        let ends = [l.sharer, l.watcher];
        let news = ends.map(|end| (To::User(end), ServerMsg::Relayed(lane)));
        (news.into(), Some((l.setup.clone(), ends)))
    }

    /// Each open lane of `user`'s, and the user at its other end.
    pub fn lanes_of(&self, user: UserId) -> Vec<(LaneId, UserId)> {
        (self.lanes.iter())
            .filter_map(|(&id, l)| match user {
                u if u == l.sharer => Some((id, l.watcher)),
                u if u == l.watcher => Some((id, l.sharer)),
                _ => None,
            })
            .collect()
    }

    /// `id`, the sharer of `lane`, moved it to a straight path: the relay
    /// frees its room. True when it relayed the lane.
    pub fn unrelay(&mut self, id: UserId, lane: LaneId) -> bool {
        let found = self.lanes.get_mut(&lane);
        let Some(l) = found.filter(|l| l.sharer == id && l.relayed) else {
            return false;
        };
        l.relayed = false;
        true
    }

    /// `id` leaves its channel, or the server, at `now`; its share ends as
    /// `end`.
    pub fn leave(&mut self, id: UserId, end: ShareEnd, now: Instant) -> News {
        if let (ShareEnd::Lost, Some(s)) = (end, self.shares.get(&id)) {
            let lost = Lost {
                share: s.ask.id,
                until: now + SHARE_GRACE,
            };
            self.lost.insert(id, lost);
        }
        let mut news = self.stop(id, end);
        news.extend(self.unwatch(id));
        news
    }

    /// Ends for good each lost share whose sharer has not shared it again
    /// by `now`.
    pub fn expire(&mut self, now: Instant) -> News {
        let mut news = Vec::new();
        self.lost.retain(|_, lost| {
            let over = lost.until <= now;
            if over {
                news.push(ended(lost.share));
            }
            !over
        });
        news
    }

    /// When the next lost share ends for good, if none is shared again.
    pub fn lost_until(&self) -> Option<Instant> {
        self.lost.values().map(|l| l.until).min()
    }

    /// Keeps `jpeg` as the newest picture of `share`, which must be the one
    /// `id` runs, or drops the one kept. The channel whose members this is
    /// news to, if any.
    pub fn show(&mut self, id: UserId, share: ShareId, jpeg: Option<Jpeg>) -> Option<ChannelId> {
        let s = self.shares.get_mut(&id).filter(|s| s.ask.id == share)?;
        let news = s.still.is_some() || jpeg.is_some();
        s.still = jpeg;
        news.then_some(s.ask.channel)
    }

    /// The newest picture of each share that has one, with its sharer and
    /// its channel.
    pub fn stills(&self) -> impl Iterator<Item = (UserId, ChannelId, ShareId, &Jpeg)> {
        (self.shares.iter())
            .filter_map(|(&id, s)| Some((id, s.ask.channel, s.ask.id, s.still.as_ref()?)))
    }

    /// Every share that runs, for a user who joins.
    pub fn all(&self) -> Vec<ShareInfo> {
        (self.shares.keys())
            .filter_map(|&id| self.info(id))
            .collect()
    }

    /// `user`'s share, while it runs.
    pub fn info(&self, user: UserId) -> Option<ShareInfo> {
        let s = self.shares.get(&user)?;
        Some(ShareInfo {
            id: s.ask.id,
            user,
            channel: s.ask.channel,
            kind: s.ask.kind,
            started: s.started,
            paused: s.ask.paused,
            full: self.full(user),
        })
    }

    /// Whether `user`'s share has as many watchers as `MAX_WATCHERS`.
    fn full(&self, user: UserId) -> bool {
        self.lanes.values().filter(|l| l.sharer == user).count() >= MAX_WATCHERS
    }

    /// The news of what `user`'s share is now, which runs.
    fn changed(&self, user: UserId) -> (To, ServerMsg) {
        let info = self.info(user).expect("a share that runs");
        let msg = ServerMsg::ShareChanged {
            id: info.id,
            paused: info.paused,
            full: info.full,
        };
        (To::All, msg)
    }

    pub fn has_lane(&self, id: LaneId) -> bool {
        self.lanes.contains_key(&id)
    }

    fn watching(&self, id: UserId) -> Option<UserId> {
        (self.lanes.values())
            .find(|l| l.watcher == id)
            .map(|l| l.sharer)
    }

    /// Closes the lanes `which` picks; a share that was full and no
    /// longer is is news.
    fn close(&mut self, which: impl Fn(&Lane) -> bool) -> News {
        let was_full: Vec<UserId> = (self.shares.keys())
            .copied()
            .filter(|u| self.full(*u))
            .collect();
        let mut news = Vec::new();
        self.lanes.retain(|&id, l| {
            let close = which(l);
            if close {
                for end in [l.sharer, l.watcher] {
                    news.push((To::User(end), ServerMsg::LaneClosed(id)));
                }
            }
            !close
        });
        for user in was_full {
            if !self.full(user) {
                news.push(self.changed(user));
            }
        }
        news
    }
}

fn ended(id: ShareId) -> (To, ServerMsg) {
    let end = ShareEnd::Stopped;
    (To::All, ServerMsg::ShareEnded { id, end })
}

fn refused(id: UserId, why: ShareRefusal) -> News {
    vec![(To::User(id), ServerMsg::ShareRefused(why))]
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use howl_proto::DEFAULT_RELAY_BITRATE;

    use super::*;

    const RELAY_MBPS: u32 = 50;
    const NOW: u64 = 1_765_000_000_000;
    const LOBBY: ChannelId = ChannelId(0);
    const SIDE: ChannelId = ChannelId(1);

    fn user(n: u8) -> UserId {
        UserId([n; 32])
    }

    /// Where each user is, as the hub keeps it.
    fn at(user: UserId) -> Vec<Candidate> {
        addr(user.0[0])
    }

    fn addr(n: u8) -> Vec<Candidate> {
        let at = std::net::SocketAddr::from(([10, 0, 0, n], 5000));
        vec![Candidate {
            at,
            reach: howl_proto::Reach::Lan,
        }]
    }

    fn share(kind: ShareKind, paused: bool, channel: ChannelId, n: u8) -> Share {
        Share {
            // As a client names them: another for another kind.
            id: ShareId(u64::from(n) * 10 + kind as u64),
            kind,
            paused,
            encodes: [Codec::H264, Codec::H265].into_iter().collect(),
            channel,
            // Each user's own, so a lane shows whose it takes.
            rev: n.into(),
        }
    }

    fn sharing(shares: &mut Shares, n: u8, channel: ChannelId) -> News {
        shares.share(user(n), share(ShareKind::Window, false, channel, n), NOW)
    }

    /// The id of `n`'s share; one that never ran for none.
    fn id_of(shares: &Shares, n: u8) -> ShareId {
        shares.info(user(n)).map_or(ShareId(0), |s| s.id)
    }

    /// Some watcher's first message. The server reads none.
    fn hello() -> LaneHello {
        let me = howl_proto::Keypair::generate();
        let ends = howl_proto::LaneEnds {
            me: &me,
            peer: user(1),
            server: howl_proto::ServerKey([0; 32]),
            share: ShareId(0),
        };
        howl_proto::LaneAsk::new(&ends).1
    }

    fn watch(shares: &mut Shares, n: u8, of: u8, lane: u32) -> News {
        let decodes = [Codec::H264].into_iter().collect();
        shares.watch(
            user(n),
            LOBBY,
            id_of(shares, of),
            decodes,
            Some(hello()),
            LaneId(lane),
            n.into(),
            at,
        )
    }

    #[test]
    fn a_share_is_news_to_everyone_and_a_channel_holds_at_most_three() {
        let mut s = Shares::new(RELAY_MBPS);
        let news = sharing(&mut s, 1, LOBBY);
        let [(To::All, ServerMsg::ShareStarted(started))] = news.as_slice() else {
            panic!("{news:?}")
        };
        let want = ShareInfo {
            id: started.id,
            user: user(1),
            channel: LOBBY,
            kind: ShareKind::Window,
            started: NOW,
            paused: false,
            full: false,
        };
        assert_eq!(*started, want);
        assert_eq!(sharing(&mut s, 1, LOBBY), [], "the same share again");
        for n in 2..=3 {
            sharing(&mut s, n, LOBBY);
        }
        sharing(&mut s, 4, SIDE);
        let refused = ServerMsg::ShareRefused(ShareRefusal::TooManyShares);
        assert_eq!(sharing(&mut s, 5, LOBBY), [(To::User(user(5)), refused)]);
        let mut all = s.all();
        all.sort_by_key(|s| s.user.0);
        let users: Vec<_> = all.iter().map(|s| (s.user, s.channel)).collect();
        let lobby = |n| (user(n), LOBBY);
        assert_eq!(users, [lobby(1), lobby(2), lobby(3), (user(4), SIDE)]);
        assert_eq!(all[0], want);
    }

    /// A share of another kind is another share: the old one ends, with
    /// its lanes, so no notice of the screen leads to the camera.
    #[test]
    fn another_kind_is_a_new_share_that_ends_the_old_one() {
        let mut s = Shares::new(RELAY_MBPS);
        sharing(&mut s, 1, LOBBY);
        let old = id_of(&s, 1);
        watch(&mut s, 2, 1, 7);
        let news = s.share(user(1), share(ShareKind::Camera, false, LOBBY, 1), NOW + 5);
        let new = id_of(&s, 1);
        assert_ne!(new, old);
        let closed = ServerMsg::LaneClosed(LaneId(7));
        assert_eq!(
            news[..3],
            [
                (To::User(user(1)), closed.clone()),
                (To::User(user(2)), closed),
                (
                    To::All,
                    ServerMsg::ShareEnded {
                        id: old,
                        end: ShareEnd::Stopped
                    }
                ),
            ]
        );
        let [(To::All, ServerMsg::ShareStarted(started))] = &news[3..] else {
            panic!("{news:?}")
        };
        assert_eq!(
            (started.id, started.kind, started.started),
            (new, ShareKind::Camera, NOW + 5)
        );
        let not = ServerMsg::ShareRefused(ShareRefusal::NotSharing(old));
        let stale = s.watch(
            user(2),
            LOBBY,
            old,
            [Codec::H264].into_iter().collect(),
            None,
            LaneId(8),
            2,
            at,
        );
        assert_eq!(stale, [(To::User(user(2)), not)], "the old share is gone");
    }

    /// The sharer names its share: as it shares again after its link
    /// dropped, its share starts with the same id, so watchers know it.
    /// Another id is another share, and no one takes another user's id.
    #[test]
    fn a_share_keeps_the_id_its_sharer_names() {
        let mut s = Shares::new(RELAY_MBPS);
        sharing(&mut s, 1, LOBBY);
        let id = id_of(&s, 1);
        assert_eq!(id, share(ShareKind::Window, false, LOBBY, 1).id);
        s.leave(user(1), ShareEnd::Lost, Instant::now());
        let news = sharing(&mut s, 1, LOBBY);
        let [(To::All, ServerMsg::ShareStarted(again))] = news.as_slice() else {
            panic!("{news:?}")
        };
        assert_eq!(again.id, id, "the same share");

        let next = Share {
            id: ShareId(99),
            ..share(ShareKind::Window, false, LOBBY, 1)
        };
        let news = s.share(user(1), next, NOW);
        let end = ShareEnd::Stopped;
        assert_eq!(news[0], (To::All, ServerMsg::ShareEnded { id, end }));
        assert!(
            matches!(news[1], (To::All, ServerMsg::ShareStarted(ref s)) if s.id == ShareId(99))
        );

        let taken = Share {
            id: ShareId(99),
            ..share(ShareKind::Window, false, LOBBY, 2)
        };
        assert_eq!(s.share(user(2), taken, NOW), [], "user 1's id");
        assert_eq!(s.info(user(2)), None);
    }

    /// A share lost with its sharer's link ends for good once its sharer
    /// has not shared it again within `SHARE_GRACE`, so its watchers stop
    /// waiting; one shared again in time ends never, and a sharer back
    /// with another share ends the lost one at once.
    #[test]
    fn a_lost_share_ends_for_good_unless_its_sharer_shares_it_again_in_time() {
        let stopped = |id| {
            let end = ShareEnd::Stopped;
            (To::All, ServerMsg::ShareEnded { id, end })
        };
        let t = Instant::now();
        let mut s = Shares::new(RELAY_MBPS);
        sharing(&mut s, 1, LOBBY);
        let id = id_of(&s, 1);
        s.leave(user(1), ShareEnd::Lost, t);
        assert_eq!(s.lost_until(), Some(t + SHARE_GRACE));
        assert_eq!(s.expire(t + SHARE_GRACE - Duration::from_millis(1)), []);
        assert_eq!(s.expire(t + SHARE_GRACE), [stopped(id)]);
        assert_eq!(s.lost_until(), None);

        s.leave(user(1), ShareEnd::Lost, t);
        sharing(&mut s, 1, LOBBY);
        assert_eq!(s.lost_until(), None);
        assert_eq!(s.expire(t + SHARE_GRACE), []);

        s.leave(user(1), ShareEnd::Lost, t);
        let other = Share {
            id: ShareId(99),
            ..share(ShareKind::Window, false, LOBBY, 1)
        };
        let news = s.share(user(1), other, NOW);
        assert_eq!(news[0], stopped(id));
        let started =
            |m: &ServerMsg| matches!(m, ServerMsg::ShareStarted(s) if s.id == ShareId(99));
        assert!(started(&news[1].1), "{news:?}");
        assert_eq!(s.lost_until(), None);

        s.leave(user(1), ShareEnd::Stopped, t);
        assert_eq!(s.lost_until(), None, "a share stopped waits for nothing");
    }

    /// Every client hears when a share fills and when it has room again,
    /// so none offers a watch the server refuses.
    #[test]
    fn a_full_share_is_news_as_it_fills_and_as_it_empties() {
        let mut s = Shares::new(RELAY_MBPS);
        let s1 = Share {
            rev: howl_proto::WIRE_REV,
            ..share(ShareKind::Window, false, LOBBY, 1)
        };
        s.share(user(1), s1, NOW);
        let id = id_of(&s, 1);
        let full = |full| {
            (
                To::All,
                ServerMsg::ShareChanged {
                    id,
                    paused: false,
                    full,
                },
            )
        };
        for n in 0..MAX_WATCHERS as u8 - 1 {
            let news = watch(&mut s, 10 + n, 1, u32::from(n));
            assert!(!news.contains(&full(true)), "{news:?}");
        }
        let news = watch(&mut s, 30, 1, 30);
        assert_eq!(news.last(), Some(&full(true)));
        assert!(s.info(user(1)).unwrap().full);
        assert!(s.all()[0].full, "as one who joins hears it");
        let news = s.unwatch(user(10));
        assert_eq!(news.last(), Some(&full(false)));
        assert_eq!(
            s.unwatch(user(11))
                .iter()
                .filter(|(to, _)| *to == To::All)
                .count(),
            0
        );
    }

    #[test]
    fn a_watch_gives_both_ends_one_lane_with_the_others_addresses() {
        let mut s = Shares::new(RELAY_MBPS);
        sharing(&mut s, 1, LOBBY);
        let news = watch(&mut s, 2, 1, 7);
        let [
            (
                To::User(a),
                ServerMsg::Lane {
                    lane: la,
                    peer: pa,
                    role: ra,
                    candidates: ca,
                },
            ),
            (
                To::User(b),
                ServerMsg::Lane {
                    lane: lb,
                    peer: pb,
                    role: rb,
                    candidates: cb,
                },
            ),
        ] = news.as_slice()
        else {
            panic!("{news:?}")
        };
        assert_eq!((*a, *pa, ca), (user(1), user(2), &addr(2)));
        assert_eq!((*b, *pb, cb), (user(2), user(1), &addr(1)));
        assert_eq!(la, lb, "one lane, one pair of keys");
        assert_eq!(la.id, LaneId(7));
        assert_eq!(la.rev, 1, "the sharer's revision, the older one");
        let decodes = [Codec::H264].into_iter().collect();
        let Role::Sharer {
            decodes: d,
            hello: Some(_),
        } = ra
        else {
            panic!("{ra:?}")
        };
        assert_eq!((*d, *rb), (decodes, Role::Watcher));
        assert_eq!(watch(&mut s, 2, 1, 8), [], "watching it already");
        sharing(&mut s, 3, LOBBY);
        let revs: Vec<_> = (watch(&mut s, 2, 3, 9).into_iter())
            .filter_map(|(_, m)| match m {
                ServerMsg::Lane { lane, .. } => Some(lane.rev),
                _ => None,
            })
            .collect();
        assert_eq!(revs, [2, 2], "the watcher's revision, the older one");
    }

    /// The two ends of a lane hear each other's handshake message as it
    /// was: the sharer the watcher's, and the watcher the first answer of
    /// this lane's sharer, and of no one else.
    #[test]
    fn a_handshake_passes_between_the_two_ends_of_its_lane_alone() {
        let mut s = Shares::new(RELAY_MBPS);
        for sharer in [11, 12] {
            sharing(&mut s, sharer, LOBBY);
        }
        let (asks, decodes) = (hello(), [Codec::H264].into_iter().collect());
        let (id, lane) = (id_of(&s, 11), LaneId(7));
        let news = s.watch(user(21), LOBBY, id, decodes, Some(asks), lane, 21, at);
        let to = |n| To::User(user(n));
        let heard: Vec<_> = (news.into_iter())
            .map(|(to, m)| match m {
                ServerMsg::Lane { role, .. } => (to, role),
                other => panic!("{other:?}"),
            })
            .collect();
        let hello_to_sharer = Role::Sharer {
            decodes,
            hello: Some(asks),
        };
        assert_eq!(heard, [(to(11), hello_to_sharer), (to(21), Role::Watcher)]);
        watch(&mut s, 22, 12, 8);

        let answer = hello();
        for (n, why) in [
            (12, "the sharer of another lane"),
            (21, "the watcher"),
            (22, "another watcher"),
            (30, "neither"),
        ] {
            assert_eq!(s.answer(user(n), lane, answer), [], "{why}");
        }
        assert_eq!(s.answer(user(11), LaneId(99), answer), [], "no lane");
        let passed = ServerMsg::LaneAnswered {
            lane,
            hello: answer,
        };
        let news = s.answer(user(11), lane, answer);
        assert_eq!(news, [(To::User(user(21)), passed)]);
        assert_eq!(s.answer(user(11), lane, hello()), [], "one answer");
    }

    /// A watcher of an older revision has no word for the answer.
    #[test]
    fn a_lane_with_an_older_end_passes_no_answer() {
        let mut s = Shares::new(RELAY_MBPS);
        sharing(&mut s, 11, LOBBY);
        watch(&mut s, 10, 11, 7);
        assert_eq!(s.answer(user(11), LaneId(7), hello()), []);
    }

    /// A phone's camera share pauses in the background: its watchers keep
    /// their lanes, and everyone, and whoever logs in, hears the pause.
    #[test]
    fn a_pause_is_news_to_the_channel_and_keeps_the_watchers() {
        let mut s = Shares::new(RELAY_MBPS);
        let camera = |s: &mut Shares, paused| {
            s.share(user(1), share(ShareKind::Camera, paused, LOBBY, 1), NOW)
        };
        camera(&mut s, false);
        let id = id_of(&s, 1);
        watch(&mut s, 2, 1, 7);
        let paused = ServerMsg::ShareChanged {
            id,
            paused: true,
            full: false,
        };
        assert_eq!(camera(&mut s, true), [(To::All, paused)]);
        assert_eq!(camera(&mut s, true), [], "paused already");
        assert!(s.has_lane(LaneId(7)));
        assert_eq!(id_of(&s, 1), id, "the same share");
        assert!(s.all()[0].paused);
        assert_eq!(camera(&mut s, false).len(), 1, "and goes on");
    }

    #[test]
    fn a_new_watch_closes_the_old_lane_and_a_refused_one_keeps_it() {
        let mut s = Shares::new(RELAY_MBPS);
        sharing(&mut s, 1, LOBBY);
        sharing(&mut s, 3, LOBBY);
        watch(&mut s, 2, 1, 7);
        let not = ServerMsg::ShareRefused(ShareRefusal::NotSharing(ShareId(0)));
        assert_eq!(watch(&mut s, 2, 4, 8), [(To::User(user(2)), not)]);
        assert!(s.has_lane(LaneId(7)));
        let news = watch(&mut s, 2, 3, 9);
        let closed = ServerMsg::LaneClosed(LaneId(7));
        assert_eq!(
            news[..2],
            [
                (To::User(user(1)), closed.clone()),
                (To::User(user(2)), closed)
            ]
        );
        assert!(!s.has_lane(LaneId(7)) && s.has_lane(LaneId(9)));
    }

    #[test]
    fn no_one_watches_a_share_elsewhere_or_their_own_or_a_full_one() {
        let mut s = Shares::new(RELAY_MBPS);
        sharing(&mut s, 1, LOBBY);
        sharing(&mut s, 9, SIDE);
        let refused = |n, why| vec![(To::User(user(n)), ServerMsg::ShareRefused(why))];
        let not = ShareRefusal::NotSharing;
        assert_eq!(
            watch(&mut s, 2, 9, 1),
            refused(2, not(id_of(&s, 9))),
            "elsewhere"
        );
        assert_eq!(
            watch(&mut s, 1, 1, 1),
            refused(1, not(id_of(&s, 1))),
            "their own"
        );
        for n in 0..MAX_WATCHERS as u8 {
            watch(&mut s, 10 + n, 1, u32::from(n));
        }
        let full = ShareRefusal::TooManyWatchers(id_of(&s, 1));
        assert_eq!(watch(&mut s, 2, 1, 99), refused(2, full));
    }

    /// A sharer held to H.265 takes no watcher that decodes only H.264:
    /// it would have to send H.264.
    #[test]
    fn a_watcher_must_decode_a_codec_the_sharer_sends() {
        let mut s = Shares::new(RELAY_MBPS);
        let mut held = share(ShareKind::Window, false, LOBBY, 1);
        held.encodes = [Codec::H265].into_iter().collect();
        s.share(user(1), held, NOW);
        let cannot = ServerMsg::ShareRefused(ShareRefusal::CannotDecode(id_of(&s, 1)));
        assert_eq!(watch(&mut s, 2, 1, 1), [(To::User(user(2)), cannot)]);
        assert!(!s.has_lane(LaneId(1)));
        let both = [Codec::H264, Codec::H265].into_iter().collect();
        s.watch(user(3), LOBBY, id_of(&s, 1), both, None, LaneId(2), 3, at);
        assert!(s.has_lane(LaneId(2)));
    }

    #[test]
    fn a_watcher_must_decode_h264() {
        let mut s = Shares::new(RELAY_MBPS);
        sharing(&mut s, 1, LOBBY);
        let decodes = [Codec::H265, Codec::Av1].into_iter().collect();
        let id = id_of(&s, 1);
        let news = s.watch(user(2), LOBBY, id, decodes, None, LaneId(1), 2, at);
        let cannot = ServerMsg::ShareRefused(ShareRefusal::CannotDecode(id));
        assert_eq!(news, [(To::User(user(2)), cannot)]);
        assert!(!s.has_lane(LaneId(1)));
    }

    #[test]
    fn leaving_ends_the_share_and_closes_every_lane_of_both_kinds() {
        let mut s = Shares::new(RELAY_MBPS);
        sharing(&mut s, 1, LOBBY);
        sharing(&mut s, 2, LOBBY);
        watch(&mut s, 3, 1, 10);
        watch(&mut s, 1, 2, 11);
        let id = id_of(&s, 1);
        let news = s.leave(user(1), ShareEnd::Lost, Instant::now());
        let closed = |lane| ServerMsg::LaneClosed(LaneId(lane));
        for (to, msg) in [
            (user(1), closed(10)),
            (user(3), closed(10)),
            (user(2), closed(11)),
            (user(1), closed(11)),
        ] {
            assert!(news.contains(&(To::User(to), msg)), "{news:?}");
        }
        let end = ShareEnd::Lost;
        assert!(news.contains(&(To::All, ServerMsg::ShareEnded { id, end })));
        assert_eq!(news.len(), 5);
        assert!(!s.has_lane(LaneId(10)) && !s.has_lane(LaneId(11)));
        assert_eq!(s.all().len(), 1);
    }

    /// Mutation proof of the relay's budget: 50 Mbit/s holds twenty lanes
    /// of 2.5 Mbit/s, a closed lane gives its room back, and a lower
    /// bitrate makes room for more.
    #[test]
    fn the_relay_takes_lanes_up_to_its_budget_and_then_tells_the_watcher() {
        let mut s = Shares::new(RELAY_MBPS);
        for n in 1..=3 {
            let s_n = Share {
                rev: howl_proto::WIRE_REV,
                ..share(ShareKind::Window, false, LOBBY, n)
            };
            s.share(user(n), s_n, NOW);
        }
        let watchers = 10..10 + MAX_WATCHERS as u8;
        let mut lane = 0;
        for of in 1..=3 {
            for n in watchers.clone() {
                lane += 1;
                watch(&mut s, n + MAX_WATCHERS as u8 * (of - 1), of, lane);
            }
        }
        let relayed =
            |s: &mut Shares, of: u8, lane: u32| s.relay(user(of), LaneId(lane), 2_500_000);
        let sharer_of = |lane: u32| (lane - 1) / MAX_WATCHERS as u32 + 1;
        for lane in 1..=20 {
            let (news, relay) = relayed(&mut s, sharer_of(lane) as u8, lane);
            assert_eq!(news.len(), 2, "lane {lane}: {news:?}");
            assert_eq!(relay.map(|(setup, _)| setup.id), Some(LaneId(lane)));
        }
        let (news, relay) = relayed(&mut s, 2, 21);
        let watcher = user(10 + MAX_WATCHERS as u8 + 4);
        assert_eq!(
            news,
            [(To::User(watcher), ServerMsg::RelayFull(LaneId(21)))]
        );
        assert!(relay.is_none());
        s.unwatch(user(10));
        assert!(relayed(&mut s, 2, 21).1.is_some(), "lane 1 gave its room");
        assert!(relayed(&mut s, 2, 22).1.is_none(), "full again");
        let lower = s.relay(user(2), LaneId(22), 2_000_000);
        assert!(lower.1.is_some(), "21 lanes of 2 Mbit/s fit");
    }

    #[test]
    fn at_a_higher_bitrate_the_relay_takes_fewer_lanes() {
        let mut s = Shares::new(RELAY_MBPS);
        sharing(&mut s, 1, LOBBY);
        for lane in 1..=6 {
            watch(&mut s, 10 + lane as u8, 1, lane);
        }
        for lane in 1..=5 {
            let (_, relay) = s.relay(user(1), LaneId(lane), 10_000_000);
            assert!(relay.is_some(), "lane {lane}");
        }
        let (news, relay) = s.relay(user(1), LaneId(6), 10_000_000);
        assert!(relay.is_none());
        assert_eq!(
            news,
            [(To::User(user(16)), ServerMsg::RelayFull(LaneId(6)))]
        );
    }

    #[test]
    fn only_the_sharer_of_a_lane_asks_to_relay_it_and_once() {
        let mut s = Shares::new(RELAY_MBPS);
        sharing(&mut s, 1, LOBBY);
        watch(&mut s, 2, 1, 7);
        assert_eq!(
            s.relay(user(2), LaneId(7), DEFAULT_RELAY_BITRATE),
            (Vec::new(), None),
            "the watcher"
        );
        let relay = |s: &mut Shares, lane| s.relay(user(1), LaneId(lane), DEFAULT_RELAY_BITRATE);
        assert_eq!(relay(&mut s, 8), (Vec::new(), None), "no lane");
        let (news, relayed_to) = relay(&mut s, 7);
        let relayed = ServerMsg::Relayed(LaneId(7));
        assert_eq!(
            news,
            [
                (To::User(user(1)), relayed.clone()),
                (To::User(user(2)), relayed)
            ]
        );
        assert_eq!(relayed_to.unwrap().1, [user(1), user(2)]);
        assert_eq!(relay(&mut s, 7), (Vec::new(), None), "again");
    }
}
