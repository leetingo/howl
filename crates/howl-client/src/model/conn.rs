//! Each server's link: the dial, the session a welcome starts, the retry
//! after a drop, and the end, with what each does to the other domains'
//! parts of the entry.

use std::hash::BuildHasher;
use std::time::Duration;

use howl_proto::{
    ClientMsg, CloseReason, OutOfWindow, ServerInfo, Token, User, VoiceState, now_ms, valid_name,
};
use tokio::time::Instant;

use super::fx::Fx;
use super::media::Voices;
use super::names::Names;
use super::room::{Mem, RoomState};
use super::shares::{self, Shares};
use super::{Entry, Later, MIC, Out, Session, admin, messages, outbox, presence};
use crate::store::{Prefs, Write};
use crate::view::{
    ChannelId, Failure, Hash, ImageError, NoticeKind, Refusal, Status, Update, UserId, Version,
};

/// How long a call whose link dropped keeps the devices open: its voice
/// comes back at once if the link does, and a longer outage turns the
/// microphone, and the system's light for it, off.
pub(super) const DEVICE_HOLD: Duration = Duration::from_secs(30);
/// How long what the user asks of a server whose link dropped, or asked
/// before and got no answer to, waits for the next session, from the drop:
/// the apps' 1 s hold of a drop (`howl_ui::grace::GRACE`), then the first
/// retry's wait, at most 0.6 s, and its dial and login on a slow link. A
/// change that lands later could undo what others did meanwhile.
pub(super) const ASKED_HOLD: Duration = Duration::from_secs(3);
/// The wait before each retry, by failures in a row; the last repeats.
const BACKOFF_MS: [u64; 7] = [500, 1_000, 2_000, 4_000, 8_000, 15_000, 30_000];
/// How long a link holds online before its drop starts the count again.
/// As long as the longest wait, so a server that drops each link sooner
/// still gets one try per longest wait at most.
const STABLE: Duration = Duration::from_millis(BACKOFF_MS[BACKOFF_MS.len() - 1]);

/// A server's tries since its link last held: they set the wait before
/// the next one.
#[derive(Clone, Copy, Default)]
pub(super) struct Tries {
    /// Failures in a row.
    failures: u32,
    /// A network change cut a wait short, or restarted a dial, since the
    /// last wait that ran its course. Each such cut waits for that, so a
    /// network that keeps changing does not dial faster than the waits.
    cut: bool,
}

impl Tries {
    fn failed(self) -> Self {
        Self {
            failures: self.failures + 1,
            ..self
        }
    }
}

/// The generations of this device's links: a link's events name it, so
/// those of an older link go nowhere.
#[derive(Default)]
pub(super) struct LinkIds(u64);

impl LinkIds {
    fn take(&mut self) -> u64 {
        self.0 += 1;
        self.0 - 1
    }
}

pub(super) enum Conn {
    Off,
    Dialing {
        link: u64,
        tries: Tries,
        addr: String,
        name: String,
        invite: Option<Token>,
    },
    Online(Box<Session>),
    Waiting {
        tries: Tries,
        until: Instant,
        /// `until` by this device's clock, for the front end.
        until_ms: u64,
        error: Failure,
    },
    Refused(Refusal),
}

impl Conn {
    /// Whether the server connects at the next start with no word of the
    /// user. One refused for its version, or for this build's, does: an
    /// update of either side mends that, and this one's ends with a start.
    fn comes_back(&self) -> bool {
        match self {
            Self::Off => false,
            Self::Refused(why) => matches!(
                why,
                Refusal::ClientTooOld { .. } | Refusal::ServerTooOld { .. }
            ),
            Self::Dialing { .. } | Self::Online(_) | Self::Waiting { .. } => true,
        }
    }

    pub(super) fn session(&self) -> Option<&Session> {
        match self {
            Self::Online(c) => Some(c),
            _ => None,
        }
    }

    pub(super) fn session_mut(&mut self) -> Option<&mut Session> {
        match self {
            Self::Online(c) => Some(c),
            _ => None,
        }
    }

    pub(super) fn link_id(&self) -> Option<u64> {
        match self {
            Self::Dialing { link, .. } => Some(*link),
            Self::Online(c) => Some(c.link),
            _ => None,
        }
    }

    /// When the retry of a dropped link is due.
    pub(super) fn retry_at(&self) -> Option<Instant> {
        match self {
            Self::Waiting { until, .. } => Some(*until),
            _ => None,
        }
    }

    pub(super) fn status(&self) -> Status {
        match self {
            Self::Off => Status::Off,
            Self::Dialing { tries, .. } => Status::Connecting {
                attempt: tries.failures,
            },
            Self::Online(_) => Status::Online,
            Self::Waiting {
                tries,
                until_ms,
                error,
                ..
            } => Status::Retrying {
                attempt: tries.failures,
                retry_at_ms: *until_ms,
                error: *error,
            },
            Self::Refused(r) => Status::Refused(*r),
        }
    }
}

impl Session {
    fn new(
        link: u64,
        tries: Tries,
        landed: (ChannelId, VoiceState),
        name: String,
        avatar: Option<Hash>,
        now: Instant,
    ) -> Self {
        Self {
            link,
            tries,
            since: now,
            since_ms: now_ms(),
            voice_blocked: false,
            presence: presence::Sent::new(landed, name),
            messages: messages::Sent::new(now),
            pending: admin::Pending::default(),
            shares: shares::Sent::default(),
            outbox: outbox::Outbox::new(avatar),
        }
    }
}

/// Why the server closed the link: a refusal ends it, else it retries.
fn closed(reason: CloseReason) -> Result<Refusal, Failure> {
    match reason {
        CloseReason::Replaced => Ok(Refusal::Replaced),
        CloseReason::BadName => Ok(Refusal::BadName),
        CloseReason::Full => Ok(Refusal::Full),
        CloseReason::NotMember => Ok(Refusal::NotMember),
        CloseReason::BadInvite => Ok(Refusal::BadInvite),
        CloseReason::Removed => Ok(Refusal::Removed),
        CloseReason::Banned => Ok(Refusal::Banned),
        CloseReason::Kicked => Ok(Refusal::Kicked),
        CloseReason::TooSlow => Err(Failure::TooSlow),
        // A server closes only an extension's link as disabled or too
        // often linked.
        CloseReason::BadMessage | CloseReason::Disabled | CloseReason::TooOften => {
            Err(Failure::Protocol)
        }
    }
}

pub(super) fn out_of_window(out: OutOfWindow) -> Refusal {
    match out {
        OutOfWindow::WeAreTooOld { peer } => Refusal::ClientTooOld {
            need: peer.min_version,
        },
        OutOfWindow::PeerTooOld { peer } => Refusal::ServerTooOld {
            server: peer.version,
        },
    }
}

impl Entry {
    /// The tries to dial now with, at the user's request, unless a dial
    /// to the address and with the token saved is on its way or the session
    /// is online, whose voice stays unbroken.
    pub(super) fn connect(&self) -> Option<Tries> {
        let saved = &self.saved;
        match &self.conn {
            Conn::Online(_) => None,
            Conn::Dialing { addr, invite, .. }
                if (addr, invite) == (&saved.addr, &saved.invite) =>
            {
                None
            }
            Conn::Off | Conn::Refused(_) => Some(Tries::default()),
            // A try now is still a retry: the count goes on.
            Conn::Waiting { tries, .. } | Conn::Dialing { tries, .. } => Some(*tries),
        }
    }

    /// The tries to dial again with at once, as the network changed, of a
    /// link that waits for its retry or is on its way: the old network
    /// may be why it failed, or where it hangs. Only once per wait that
    /// runs its course.
    pub(super) fn redial(&self) -> Option<Tries> {
        match self.conn {
            Conn::Waiting { tries, .. } | Conn::Dialing { tries, .. } if !tries.cut => {
                Some(Tries { cut: true, ..tries })
            }
            _ => None,
        }
    }

    /// The tries of a link whose retry is due.
    pub(super) fn retry_due(&self, now: Instant) -> Option<Tries> {
        match self.conn {
            Conn::Waiting { tries, until, .. } if until <= now => Some(Tries {
                cut: false,
                ..tries
            }),
            _ => None,
        }
    }

    pub(super) fn dial(
        &mut self,
        tries: Tries,
        prefs: &Prefs,
        links: &mut LinkIds,
        shares: &mut Shares,
        fx: &mut Fx,
    ) {
        let name = self
            .saved
            .name
            .clone()
            .unwrap_or_else(|| prefs.name.clone());
        let avatar = self.saved.avatar.or(prefs.avatar);
        if !valid_name(&name) {
            return self.end(Conn::Refused(Refusal::BadName), shares, fx);
        }
        let link = links.take();
        let addr = self.saved.addr.clone();
        let invite = self.saved.invite;
        let off = !self.saved.voice;
        // The session starts where the user chose, so a login shows in no
        // other channel on its way there.
        let channel = match self.want {
            presence::Want::Channel(c) => Some(c),
            presence::Want::First | presence::Want::Named(_) => None,
        };
        self.conn = Conn::Dialing {
            link,
            tries,
            addr: addr.clone(),
            name: name.clone(),
            invite,
        };
        fx.server_changed();
        fx.out(Out::Dial {
            server: self.saved.key,
            link,
            addr,
            name,
            avatar,
            invite,
            off,
            channel,
            recalled: self.saved.recalled,
        });
    }

    /// The link checked that `users` holds this user once.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn welcome(
        &mut self,
        me: UserId,
        users: Vec<User>,
        server: ServerInfo,
        version: Version,
        rev: u16,
        voices: &mut Voices,
        now: Instant,
        names: &mut Names,
        fx: &mut Fx,
    ) {
        let key = self.saved.key;
        let members: Vec<Mem> = (users.into_iter())
            .map(|user| {
                let speaker = match user.id == me {
                    true => MIC,
                    false => voices.new_speaker(voices.volume(user.id), fx),
                };
                Mem::new(user, speaker)
            })
            .collect();
        let Conn::Dialing {
            link,
            tries,
            name,
            invite: used,
            ..
        } = &self.conn
        else {
            return;
        };
        let used = *used;
        let mine = &members.iter().find(|m| m.user.id == me).unwrap().user;
        self.want.by_id(&server.channels);
        // The server took the avatar sent only if it has the blob.
        let (landed, avatar, color, admin) = (mine.channel, mine.avatar, mine.color, mine.admin);
        let state = mine.state;
        let session = Session::new(*link, *tries, (landed, state), name.clone(), avatar, now);
        self.conn = Conn::Online(Box::new(session));
        self.health.online();
        let title = server.name.clone();
        let set = self.room.take().map(|r| r.set);
        let room = self
            .room
            .insert(RoomState::new(me, version, rev, server, members));
        match room.stickers() {
            true => room.set = set.unwrap_or_default(),
            false => names.set(key, &[], fx),
        }
        fx.stickers_changed();
        // A server that knows no voice apart from being online holds the
        // user in it.
        if !room.presence() {
            self.saved.voice = true;
        }
        // The login used the token this dial carried. One saved after
        // this dial started is used in the session, and stays until the
        // answer or the next login.
        if self.saved.invite == used {
            self.saved.invite = None;
        }
        let later = self.saved.invite;
        self.saved.title = title;
        self.saved.color = Some(color);
        let asks = (self.lists).asks(admin, room.extensions(), room.commands());
        self.messages.welcome();
        self.shelf.welcome();
        fx.write(Write::Server(self.saved.clone()));
        self.messages.forget_gone(key, None, room, names, fx);
        self.drafts.forget_gone(key, room, fx);
        fx.chat_changed(key);
        if let Some(token) = later {
            fx.send(key, ClientMsg::Redeem(token));
        }
        for msg in asks {
            fx.send(key, msg);
        }
    }

    /// The server closed the link.
    pub(super) fn closed(
        &mut self,
        reason: CloseReason,
        now: Instant,
        shares: &mut Shares,
        fx: &mut Fx,
    ) {
        match closed(reason) {
            Ok(refusal) => self.end(Conn::Refused(refusal), shares, fx),
            Err(failure) => self.retry_later(failure, now, fx),
        }
    }

    /// Ends the link at the user's request.
    pub(super) fn hang(&mut self, shares: &mut Shares, fx: &mut Fx) {
        self.end(Conn::Off, shares, fx);
        self.want = presence::Want::First;
    }

    /// Ends the link for good: no room, no retry, and with the room the
    /// user's share and watch there, and the files asked for, which fail.
    /// A link that drops keeps them, and shares and watches again once
    /// back in its channel.
    pub(super) fn end(&mut self, conn: Conn, shares: &mut Shares, fx: &mut Fx) {
        let key = self.saved.key;
        self.leave(conn, fx);
        self.room = None;
        fx.stickers_changed();
        // The next session the user starts starts in voice. One that starts
        // by itself opens no microphone the user closed by leaving it.
        if !self.saved.voice && !self.conn.comes_back() {
            self.saved.voice = true;
            fx.write(Write::Server(self.saved.clone()));
        }
        self.messages.end();
        self.asked.end(key, fx);
        self.later = None;
        self.health = Default::default();
        shares.end(key);
    }

    /// Ends the link. What it had not confirmed may never have arrived.
    fn leave(&mut self, conn: Conn, fx: &mut Fx) {
        let key = self.saved.key;
        // Only the user's own end is off.
        let off = matches!(conn, Conn::Off);
        let mut bye = false;
        if let Conn::Online(c) = std::mem::replace(&mut self.conn, conn) {
            bye = off;
            let not_saved = c.outbox.lost_icons();
            self.messages.fail_sending(key, fx);
            let lost = Update::BadImage(ImageError::NotSaved);
            fx.answers(std::iter::repeat_n(lost, not_saved));
            // The room may stay on screen, but its voice and its lanes
            // have ended.
            let speakers = self.room.iter().flat_map(|r| &r.members).map(|m| m.speaker);
            fx.extend(speakers.filter(|s| *s != MIC).map(Out::Forget));
            if let Some(room) = self.room.as_mut() {
                room.shares.drop_lanes(fx);
            }
        }
        fx.server_changed();
        fx.chat_changed(key);
        fx.out(if bye { Out::Bye(key) } else { Out::Hang(key) });
    }

    pub(super) fn retry_later(&mut self, error: Failure, now: Instant, fx: &mut Fx) {
        // A link that drops before it held counts as one that never came
        // up, or a server that lets the user in and drops them at once
        // would be dialed every half second.
        let tries = match &self.conn {
            Conn::Dialing { tries, .. } => tries.failed(),
            Conn::Online(s) if now < s.since + STABLE => s.tries.failed(),
            _ => Tries::default().failed(),
        };
        if let Some(session) = self.conn.session() {
            let until = now + ASKED_HOLD;
            let asked = session.pending.unanswered(self.saved.key);
            self.later = Some(Later { until, asked });
            self.health.dropped(now_ms());
            self.device_until = Some(now + DEVICE_HOLD);
        }
        // The voice has stopped; the room shows as it was until the retry.
        if let Some(room) = self.room.as_mut() {
            room.clear_speaking();
        }
        let wait = backoff(tries.failures);
        let waiting = Conn::Waiting {
            tries,
            until: now + wait,
            until_ms: now_ms() + wait.as_millis() as u64,
            error,
        };
        self.leave(waiting, fx);
    }

    /// Keeps whether the server connects at the next start.
    pub(super) fn keep_connect(&mut self, fx: &mut Fx) {
        let connect = self.conn.comes_back();
        if self.saved.connect != connect {
            self.saved.connect = connect;
            fx.write(Write::Server(self.saved.clone()));
        }
    }

    /// Lets the devices go once the hold of a dropped call is over.
    pub(super) fn expire_hold(&mut self, now: Instant) {
        if self.device_until.is_some_and(|until| until <= now) {
            self.device_until = None;
        }
    }

    /// Drops what the user asked in the hold of a drop once the hold is
    /// over, and says so in the room's notice `id`; whether it did.
    pub(super) fn expire_later(&mut self, now: Instant, id: u64) -> bool {
        let Some(later) = self.later.take_if(|l| l.until <= now) else {
            return false;
        };
        let Some(room) = self.room.as_mut().filter(|_| !later.asked.is_empty()) else {
            return false;
        };
        let me = room.me().user.clone();
        room.notify(NoticeKind::NotDone, &me, id, now);
        true
    }

    /// Until when the devices stay open for the call this link dropped,
    /// while it comes back.
    pub(super) fn hold_until(&self) -> Option<Instant> {
        match self.conn {
            Conn::Waiting { .. } | Conn::Dialing { .. } => self.device_until,
            _ => None,
        }
    }

    /// Whether the server holds a call: online in voice, or on its way
    /// back.
    pub(super) fn in_call(&self) -> bool {
        if !self.saved.voice {
            return false;
        }
        match self.conn {
            Conn::Online(_) => true,
            Conn::Waiting { .. } | Conn::Dialing { .. } => {
                self.room.is_some() && self.device_until.is_some()
            }
            Conn::Off | Conn::Refused(_) => false,
        }
    }
}

/// The wait after `failures` failures in a row, within 20 % either way, so
/// clients that lost a server together do not all return at once. At the
/// cap the spread is all at or below it, or half the clients would return
/// together at exactly the cap.
pub(super) fn backoff(failures: u32) -> Duration {
    let i = (failures.max(1) - 1).min(BACKOFF_MS.len() as u32 - 1);
    let (base, cap) = (BACKOFF_MS[i as usize], *BACKOFF_MS.last().unwrap());
    let spread = std::collections::hash_map::RandomState::new().hash_one(failures) % 401;
    let ms = match base * (800 + spread) / 1000 {
        over if over > cap => cap * (800 + spread / 2) / 1000,
        ms => ms,
    };
    Duration::from_millis(ms)
}
