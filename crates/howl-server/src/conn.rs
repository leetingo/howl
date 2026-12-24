//! One task per client link.

use std::collections::{HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

use howl_proto::{
    Availability, BanTarget, Candidate, ChannelId, ClientMsg, CloseReason, Game, Hash,
    IDLE_TIMEOUT, INVITE_DAYS, Keypair, Link, LinkError, MANAGE_BURST, MANAGE_REFILL,
    MAX_CANDIDATES, MIN_PEER_REV, MOVE_BURST, MOVE_REFILL, Open, OutOfWindow, PAGE_BURST,
    PAGE_WINDOW, PLAYING_BURST, PLAYING_REFILL, RATE_BURST, RATE_WINDOW, RENAME_BURST,
    RENAME_REFILL, Reach, STATUS_BURST, STATUS_REFILL, STILL_BURST, STILL_REFILL, ServerMsg,
    ShareId, UserId, VERSION, WATCH_BURST, WATCH_REFILL, benchmarking_v4, global_v6, log,
    private_ip, valid_mentions, valid_name, valid_say, valid_still,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout};

use crate::WRITE_TIMEOUT;
use crate::blobs::{self, Shared};
use crate::extension;
use crate::hub::{Act, Ending, Login, OUTBOX, Outbox, ToHub};
use crate::pace::{Bucket, Window};
use crate::stills::Stills;
use crate::store::{Lines, PageRead};

/// The requests of one link that wait, at most: it reads no more until one
/// goes, so a client cannot make the server hold what it sends.
const MAX_WAITING: usize = 16;

/// What a link reads: most requests go to the hub, and a page goes to the
/// disk.
#[expect(
    clippy::large_enum_variant,
    reason = "a link holds `MAX_WAITING` at most, so a page's request may take a message's room"
)]
enum Request {
    Hub(Act),
    Page {
        channel: ChannelId,
        before: u64,
    },
    /// The client's last word, or the link's end.
    End(Ending),
}

/// What a request changes or asks for. Requests of one topic reach the hub
/// in the order the client sent them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Topic {
    /// Where the user is, by their own move or theirs as an admin.
    Move,
    State,
    Share,
    Watch,
    Say,
    /// The name and the avatar.
    Profile,
    Availability,
    Playing,
    Manage,
    Page,
}

/// Which budget a request spends.
#[derive(Clone, Copy)]
enum Pot {
    Moves,
    Renames,
    Statuses,
    Games,
    Manage,
    Watches,
}

/// How a request waits its turn. `Budgets::rule` names every one.
struct Rule {
    /// `None` for one that no other must wait for.
    topic: Option<Topic>,
    /// The budget it takes one from, unless it changes nothing.
    spends: Option<Pot>,
    /// A newer one makes it void while it waits.
    newest: bool,
    /// It acts in the channel the user is in when the hub takes it, so it
    /// passes no move. Back into voice is into that channel's voice: before
    /// a move out of it, those in it would hear the user. A mute, or leaving
    /// voice, is the same in each.
    here: bool,
}

/// The rule of one that spends nothing and that no other must wait for.
const FREE: Rule = Rule {
    topic: None,
    spends: None,
    newest: false,
    here: false,
};

/// A page asked of the disk, which the link sends once it hears.
type Paging = (ChannelId, u64, oneshot::Receiver<rusqlite::Result<Lines>>);

/// Covers the handshake and the `Open` that follows it.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(5);

/// What the server takes in a request, fixed while it runs.
#[derive(Clone)]
pub struct Bounds {
    /// `ServerInfo::relay_bitrates`.
    pub relay_bitrates: RangeInclusive<u32>,
}

/// Serves one link until it ends, and says how. Whoever runs it tells the
/// hub of the end, so the session ends with the task, a panic included. A
/// session from an address in `bans` gets only the word that it is
/// banned, and a blobs link from one ends at once.
#[allow(clippy::too_many_arguments)]
pub async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    ip: IpAddr,
    key: Arc<Keypair>,
    hub: mpsc::Sender<ToHub>,
    conn: u64,
    bounds: Bounds,
    shared: Arc<Shared>,
    bans: watch::Receiver<HashSet<BanTarget>>,
    paces: extension::Paces,
    mut handshake: Option<crate::HandshakePermit>,
) -> Ending {
    let login = async {
        let (mut link, peer) = howl_proto::accept(stream, &key).await?;
        let msg = link.recv::<Open>().await;
        Ok::<_, LinkError>((link, peer, msg))
    };
    let (mut link, peer, first) = match timeout(LOGIN_TIMEOUT, login).await {
        Ok(Ok(login)) => login,
        Ok(Err(LinkError::Window(out))) => {
            log_window(out);
            return Ending::Lost;
        }
        _ => return Ending::Lost,
    };
    // Read once the handshake is done, so a ban made during it holds too.
    let banned = bans.borrow().contains(&BanTarget::ip(ip));
    let (name, avatar, invite, off, channel, recalled) = match first {
        // A blobs link reads no `ServerMsg`.
        Ok(Open::Blobs) if banned => return Ending::Lost,
        Ok(Open::Extension { .. }) if banned => {
            return extension::closed(&mut link, CloseReason::Banned).await;
        }
        // After the client's first message, as a close before it may reach
        // the client as a reset that drops the reason unread.
        _ if banned => return send_closed(&mut link, CloseReason::Banned).await,
        Ok(Open::Session {
            name,
            avatar,
            invite,
            off,
            channel,
            recalled,
        }) => (name, avatar, invite, off, channel, recalled),
        Ok(Open::Blobs) => {
            blobs::serve(link, UserId(peer), hub, shared, handshake).await;
            return Ending::Lost;
        }
        Ok(Open::Extension {
            name,
            avatar,
            link: token,
            wants,
        }) => {
            let opened = extension::Opened {
                name,
                avatar,
                link: token,
                wants,
            };
            let at = (UserId(peer), ip, conn);
            return extension::serve(link, at, opened, hub, paces, handshake).await;
        }
        // Such as a request before the `Open`.
        Err(LinkError::Decode(_) | LinkError::Unknown(_)) => {
            return send_closed(&mut link, CloseReason::BadMessage).await;
        }
        Err(_) => return Ending::Lost,
    };
    if !valid_name(&name) {
        return send_closed(&mut link, CloseReason::BadName).await;
    }
    let id = UserId(peer);
    let (tx, mut rx) = mpsc::channel(OUTBOX);
    let (close, mut closed) = oneshot::channel();
    let out = Outbox { tx, close };
    let stills = Stills::default();
    let (saved, unsaved) = oneshot::channel();
    // Until it hears, the queue holds the Welcome: a user is told they are
    // in only once the disk keeps them in.
    let mut unsaved = Some(unsaved);
    let join = ToHub::Join(Login {
        id,
        name: name.clone(),
        avatar,
        invite,
        off,
        channel,
        recalled,
        ip,
        conn,
        rev: link.rev(),
        out,
        stills: stills.clone(),
        saved,
    });
    if hub.send(join).await.is_err() {
        return Ending::Lost;
    }
    let mut idle = Instant::now() + IDLE_TIMEOUT;
    let mut reads = Window::new(RATE_BURST, RATE_WINDOW);
    let mut budgets = Budgets::new(id, name, avatar, off);
    // Requests read but not passed on, oldest first: each waits for its own
    // budget or behind one it follows, and holds back no other.
    let mut waiting: VecDeque<Request> = VecDeque::new();
    // Oldest first; each waits for the disk, and for the Welcome to go.
    let mut pages: VecDeque<Paging> = VecDeque::new();
    'link: loop {
        let now = Instant::now();
        // Only once the hub let the user in: the disk reads a page only for
        // a member, and the hub may take the login after a request sent
        // with it. An end waits for no login.
        let let_in = unsaved.is_none() || matches!(waiting.front(), Some(Request::End(_)));
        let wake = loop {
            if !let_in {
                break None;
            }
            // A client asks for one page at a time; the pages of one that
            // asks for more while the disk is slow wait, so the reads it
            // queues stay few.
            match budgets.next(&mut waiting, now, pages.len() < PAGE_BURST) {
                Ok(Request::Hub(act)) => {
                    if hub.send(ToHub::Act { id, conn, act }).await.is_err() {
                        break 'link Ending::Lost;
                    }
                }
                Ok(Request::Page { channel, before }) => {
                    let (found, read) = oneshot::channel();
                    (shared.disk()).page(PageRead {
                        channel,
                        before,
                        rev: link.rev(),
                        found,
                    });
                    pages.push_back((channel, before, read));
                }
                Ok(Request::End(ending)) => break 'link ending,
                Err(at) => break at,
            }
        };
        let paused = reads.wait(1, now);
        let wake = [paused, wake].into_iter().flatten().min();
        // One request may wait for the login, and none follows an end.
        let room = if unsaved.is_some() { 1 } else { MAX_WAITING };
        let reading = paused.is_none()
            && waiting.len() < room
            && !matches!(waiting.back(), Some(Request::End(_)));
        tokio::select! {
            // First, so a dropped link sends nothing more from its queue.
            biased;
            reason = &mut closed => {
                let Ok(reason) = reason else { break Ending::Lost };
                break send_closed(&mut link, reason).await;
            }
            heard = async { unsaved.as_mut().unwrap().await }, if unsaved.is_some() => {
                if heard.is_err() {
                    break Ending::Lost;
                }
                unsaved = None;
                drop(handshake.take());
            }
            // Before reads, so a client's requests cannot keep its queue from
            // draining.
            Some(out) = rx.recv(), if unsaved.is_none() => {
                budgets.heard(&out);
                if !send(&mut link, &out).await {
                    break Ending::Lost;
                }
            }
            read = async { (&mut pages.front_mut().unwrap().2).await },
                if unsaved.is_none() && !pages.is_empty() =>
            {
                let (channel, before, _) = pages.pop_front().unwrap();
                // A read the disk failed is a page of nothing more, so the
                // client may ask again.
                let lines = read.ok().and_then(Result::ok).unwrap_or_default();
                let page = ServerMsg::Page {
                    channel,
                    before,
                    chats: lines.chats.into(),
                    start: lines.start,
                    events: lines.events.into(),
                };
                if !send(&mut link, &page).await {
                    break Ending::Lost;
                }
            }
            () = stills.ready(), if unsaved.is_none() => {
                if let Some((share, jpeg)) = stills.take(|| rx.is_empty()) {
                    let jpeg = jpeg.map(|j| j.to_vec());
                    if !send(&mut link, &ServerMsg::Still { share, jpeg }).await {
                        break Ending::Lost;
                    }
                }
            }
            msg = link.recv::<ClientMsg>(), if reading => {
                let now = Instant::now();
                reads.spend(1, now);
                idle = now + IDLE_TIMEOUT;
                let request = match msg {
                    Ok(ClientMsg::Page { channel, before }) => Request::Page { channel, before },
                    Ok(ClientMsg::Bye) => Request::End(Ending::HungUp),
                    // Through the hub like every answer, so it keeps its place
                    // after the Welcome and the news queued before it.
                    Ok(ClientMsg::Candidates(claims)) if claims.len() <= MAX_CANDIDATES => {
                        Request::Hub(Act::Candidates(checked(claims, ip)))
                    }
                    Ok(msg) => {
                        if let Err(reason) = validate(&msg, &bounds) {
                            break send_closed(&mut link, reason).await;
                        }
                        if !budgets.shows(&msg, now) {
                            continue;
                        }
                        Request::Hub(Act::Msg(msg))
                    }
                    // A later revision's message, from a client that skipped
                    // its own check: it costs the read budget and nothing more.
                    Err(LinkError::Unknown(e)) => {
                        log(format_args!("dropped a message from {id}: {e}"));
                        continue;
                    }
                    Err(LinkError::Decode(_)) => {
                        break send_closed(&mut link, CloseReason::BadMessage).await;
                    }
                    // A proxy or a NAT that drops the path closes or resets
                    // the link too, so only a `Bye` is a hang-up.
                    Err(_) => Request::End(Ending::Lost),
                };
                if let Some(old) = budgets.replaced(&request, &waiting) {
                    let old = waiting.remove(old).unwrap();
                    // A client counts the answers to its moves.
                    if matches!(old, Request::Hub(Act::Msg(ClientMsg::Move(_)))) {
                        budgets.unanswered += 1;
                        let act = Act::Stay;
                        if hub.send(ToHub::Act { id, conn, act }).await.is_err() {
                            break Ending::Lost;
                        }
                    }
                }
                waiting.push_back(request);
            }
            () = sleep_until(wake.unwrap_or(idle)), if wake.is_some() => {}
            () = sleep_until(idle) => break Ending::Lost,
        }
    }
}

/// Checks a post-login client message against the protocol's bounds.
fn validate(msg: &ClientMsg, bounds: &Bounds) -> Result<(), CloseReason> {
    match msg {
        ClientMsg::Rename(name) if !valid_name(name) => Err(CloseReason::BadName),
        ClientMsg::Say {
            text,
            mentions,
            image,
            file,
            sticker,
            ..
        } if !valid_say(text, image.is_some(), file.as_ref(), sticker.as_ref())
            || !valid_mentions(text, mentions) =>
        {
            Err(CloseReason::BadMessage)
        }
        ClientMsg::Invite { days, .. } if !INVITE_DAYS.contains(days) => {
            Err(CloseReason::BadMessage)
        }
        ClientMsg::SetServerName(name)
        | ClientMsg::CreateChannel(name)
        | ClientMsg::RenameChannel { name, .. }
        | ClientMsg::SetAvailability {
            note: Some(name), ..
        } if !valid_name(name) => Err(CloseReason::BadMessage),
        ClientMsg::SetPlaying(Some(game)) if !game.valid() => Err(CloseReason::BadMessage),
        ClientMsg::Still {
            jpeg: Some(jpeg), ..
        } if !valid_still(jpeg) => Err(CloseReason::BadMessage),
        ClientMsg::SetRelayBitrate(bitrate) if !bounds.relay_bitrates.contains(bitrate) => {
            Err(CloseReason::BadMessage)
        }
        ClientMsg::Candidates(_) | ClientMsg::Bye | ClientMsg::Page { .. } => {
            Err(CloseReason::BadMessage)
        }
        _ => Ok(()),
    }
}

/// The candidates that `claims`, from a link that comes from `link`, let
/// the other end of a lane punch, each address once, in plain IPv4 form
/// when it came in IPv6 form. A client states its own addresses, and the
/// server checks only that each is one a peer can punch, as `reach` says.
fn checked(claims: Vec<SocketAddr>, link: IpAddr) -> Vec<Candidate> {
    let mut kept: Vec<Candidate> = Vec::new();
    for at in claims {
        let at = SocketAddr::new(at.ip().to_canonical(), at.port());
        if let Some(reach) = reach(at, link)
            && !kept.iter().any(|c| c.at == at)
        {
            kept.push(Candidate { at, reach });
        }
    }
    kept
}

/// The class of the address `at` from a link that comes from `link`: a
/// `private_ip` address is `Lan`, and any other is `V4` or `V6` by its
/// family. None for an address no peer can punch: port 0, unspecified,
/// multicast, broadcast, a documentation range, IPv6 outside global
/// unicast, and loopback on a link from elsewhere.
fn reach(at: SocketAddr, link: IpAddr) -> Option<Reach> {
    let family = if at.is_ipv4() { Reach::V4 } else { Reach::V6 };
    if at.port() == 0 {
        return None;
    }
    if at.ip().is_loopback() {
        return link.to_canonical().is_loopback().then_some(family);
    }
    if private_ip(at.ip()) {
        return Some(Reach::Lan);
    }
    let punchable = match at.ip() {
        IpAddr::V4(ip) => {
            !(ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_broadcast()
                || ip.is_documentation()
                || benchmarking_v4(at.ip()))
        }
        IpAddr::V6(_) => global_v6(at.ip()),
    };
    punchable.then_some(family)
}

/// The client hears the reason in the handshake; the operator reads it
/// here.
fn log_window(out: OutOfWindow) {
    match out {
        OutOfWindow::PeerTooOld { peer } => log(format_args!(
            "refused a client of Howl {}: it speaks wire revision {}, and this server needs {MIN_PEER_REV} or later",
            peer.version, peer.rev
        )),
        OutOfWindow::WeAreTooOld { peer } => log(format_args!(
            "refused a client of Howl {}: it needs a server of Howl {} or later, and this one is {VERSION}",
            peer.version, peer.min_version
        )),
    }
}

async fn send_closed<S: AsyncRead + AsyncWrite + Unpin>(
    link: &mut Link<S>,
    reason: CloseReason,
) -> Ending {
    let _ = timeout(WRITE_TIMEOUT, link.send(&ServerMsg::Closed(reason))).await;
    Ending::Closed(reason)
}

/// Sends `msg` as the link's revision reads it, which may leave it out;
/// false once the link failed or the write timed out. Every message of a
/// session goes through here, so no path sends an older client what it
/// would drop its link on.
async fn send<S: AsyncRead + AsyncWrite + Unpin>(link: &mut Link<S>, msg: &ServerMsg) -> bool {
    let Some(msg) = msg.readable_at(link.rev()) else {
        return true;
    };
    matches!(timeout(WRITE_TIMEOUT, link.send(&*msg)).await, Ok(Ok(())))
}

/// The requests that cost the server more than a read, each with a budget
/// of its own on top of the reads', and the order in which requests that
/// wait go. A move, rename or avatar that changes nothing spends none, as
/// it costs no more than a read. The link cannot tell whether a request
/// about the server changes anything, so each one spends. An avatar goes to
/// everyone, as a name does, so the two share a budget; an availability has
/// its own, as the device's idleness changes it too, and so has the game
/// played. A still beyond its budget does not wait: it is dropped.
struct Budgets {
    moves: Bucket,
    renames: Bucket,
    statuses: Bucket,
    games: Bucket,
    manage: Bucket,
    watches: Bucket,
    stills: Bucket,
    pages: Window,
    me: UserId,
    /// Whether the session is out of voice, as the hub has it: only this
    /// link's requests change that.
    off: bool,
    /// The session's channel, name, avatar, availability and game as the hub
    /// has them, but for an avatar it refused. This link's requests change
    /// them, and the channel follows the hub's word too, as an admin may
    /// move the user.
    channel: Option<ChannelId>,
    /// The moves the hub has and has not answered: until it has, its word
    /// on the channel is older than the last of them.
    unanswered: usize,
    name: String,
    avatar: Option<Hash>,
    availability: (Availability, Option<String>),
    playing: Option<Game>,
    /// The share this link last asked to watch. The hub can refuse a watch,
    /// or end it when the sharer stops or either end moves. A watch of the
    /// same share after that goes free, but each one needs such an event
    /// first, so a link cannot repeat it at will.
    watching: Option<ShareId>,
}

impl Budgets {
    /// For a session the hub starts as `Open` asked, `Online` with no note
    /// and no game.
    fn new(me: UserId, name: String, avatar: Option<Hash>, off: bool) -> Self {
        Self {
            moves: Bucket::new(MOVE_REFILL * MOVE_BURST as u32),
            renames: Bucket::new(RENAME_REFILL * RENAME_BURST as u32),
            statuses: Bucket::new(STATUS_REFILL * STATUS_BURST as u32),
            games: Bucket::new(PLAYING_REFILL * PLAYING_BURST as u32),
            manage: Bucket::new(MANAGE_REFILL * MANAGE_BURST as u32),
            watches: Bucket::new(WATCH_REFILL * WATCH_BURST as u32),
            stills: Bucket::new(STILL_REFILL * STILL_BURST as u32),
            pages: Window::new(PAGE_BURST, PAGE_WINDOW),
            me,
            off,
            channel: None,
            unanswered: 0,
            name,
            avatar,
            availability: (Availability::Online, None),
            playing: None,
            watching: None,
        }
    }

    /// Whether `msg`, just read, goes on: anything but a still beyond the
    /// budget, which it spends. One that takes a still away always does, or
    /// members would keep a picture of what the share no longer shows.
    fn shows(&mut self, msg: &ClientMsg, now: Instant) -> bool {
        !matches!(msg, ClientMsg::Still { jpeg: Some(_), .. })
            || self.stills.try_take(STILL_REFILL, now)
    }

    /// Takes from `waiting` the oldest request that may go now, and spends
    /// its budget; else says when the next one's budget lets it go. A page
    /// waits unless the disk `takes_pages`.
    fn next(
        &mut self,
        waiting: &mut VecDeque<Request>,
        now: Instant,
        takes_pages: bool,
    ) -> Result<Request, Option<Instant>> {
        let mut next: Option<Instant> = None;
        for i in 0..waiting.len() {
            let request = &waiting[i];
            if waiting.range(..i).any(|r| self.follows(request, r))
                || (!takes_pages && self.topic(request) == Some(Topic::Page))
            {
                continue;
            }
            let Some(at) = self.wait(request, now) else {
                let request = waiting.remove(i).unwrap();
                self.spend(&request, now);
                return Ok(request);
            };
            next = Some(next.map_or(at, |next| next.min(at)));
        }
        Err(next)
    }

    fn topic(&self, request: &Request) -> Option<Topic> {
        self.rule(request).topic
    }

    /// Names every request, so that a new one has to say here what it costs
    /// and what it waits for.
    fn rule(&self, request: &Request) -> Rule {
        let msg = match request {
            Request::Page { .. } => {
                return Rule {
                    topic: Some(Topic::Page),
                    ..FREE
                };
            }
            Request::Hub(Act::Msg(msg)) => msg,
            Request::Hub(_) | Request::End(_) => return FREE,
        };
        let on = |topic| Rule {
            topic: Some(topic),
            ..FREE
        };
        let spends = |changes: bool, topic, pot| Rule {
            spends: changes.then_some(pot),
            ..on(topic)
        };
        match msg {
            ClientMsg::Ping
            | ClientMsg::Relay(_)
            | ClientMsg::Unrelay(_)
            | ClientMsg::Read { .. }
            // No `Act::Msg` holds these.
            | ClientMsg::Candidates(_)
            | ClientMsg::Page { .. }
            | ClientMsg::Bye => FREE,
            ClientMsg::Move(channel) => Rule {
                newest: true,
                ..spends(Some(*channel) != self.channel, Topic::Move, Pot::Moves)
            },
            ClientMsg::MoveUser { id, .. } if *id == self.me => {
                spends(true, Topic::Move, Pot::Manage)
            }
            ClientMsg::SetState(state) => Rule {
                here: self.off && !state.off,
                ..on(Topic::State)
            },
            ClientMsg::Share { .. } => Rule {
                here: true,
                ..on(Topic::Share)
            },
            ClientMsg::StopShare => on(Topic::Share),
            // It counts only after the `Share` it belongs to.
            ClientMsg::Still { .. } => Rule {
                newest: true,
                ..on(Topic::Share)
            },
            ClientMsg::Watch { share, .. } => Rule {
                here: true,
                ..spends(self.watching != Some(*share), Topic::Watch, Pot::Watches)
            },
            ClientMsg::Unwatch => on(Topic::Watch),
            // What a link said before it ended still counts, and so does
            // what it took back.
            ClientMsg::Say { channel, .. } => Rule {
                here: channel.is_none(),
                ..on(Topic::Say)
            },
            ClientMsg::Recall { .. } => on(Topic::Say),
            ClientMsg::Rename(name) => spends(*name != self.name, Topic::Profile, Pot::Renames),
            ClientMsg::SetAvatar(avatar) => {
                spends(*avatar != self.avatar, Topic::Profile, Pot::Renames)
            }
            ClientMsg::SetAvailability { availability, note } => Rule {
                newest: true,
                ..spends(
                    (*availability, note) != (self.availability.0, &self.availability.1),
                    Topic::Availability,
                    Pot::Statuses,
                )
            },
            ClientMsg::SetPlaying(playing) => Rule {
                newest: true,
                ..spends(*playing != self.playing, Topic::Playing, Pot::Games)
            },
            ClientMsg::Members
            | ClientMsg::Invite { .. }
            | ClientMsg::Redeem(_)
            | ClientMsg::SetAdmin { .. }
            | ClientMsg::Remove(_)
            | ClientMsg::SetServerName(_)
            | ClientMsg::SetServerIcon(_)
            | ClientMsg::SetChannelIcon { .. }
            | ClientMsg::SetChannelQuality { .. }
            | ClientMsg::SetRelayBitrate(_)
            | ClientMsg::SetOpen(_)
            | ClientMsg::Ban { .. }
            | ClientMsg::Unban(_)
            | ClientMsg::Bans
            | ClientMsg::Invites
            | ClientMsg::Revoke(_)
            | ClientMsg::CreateChannel(_)
            | ClientMsg::DeleteChannel(_)
            | ClientMsg::RenameChannel { .. }
            | ClientMsg::PlaceChannel { .. }
            | ClientMsg::MoveUser { .. }
            | ClientMsg::Silence { .. }
            | ClientMsg::Kick(_)
            | ClientMsg::Extensions
            | ClientMsg::ExtensionLink
            | ClientMsg::SetExtension { .. }
            | ClientMsg::RemoveExtension(_)
            | ClientMsg::AddSticker(_)
            | ClientMsg::RemoveSticker(_) => spends(true, Topic::Manage, Pot::Manage),
        }
    }

    /// Whether `later` means something else before `earlier` than after it,
    /// so it must not pass it.
    fn follows(&self, later: &Request, earlier: &Request) -> bool {
        let topic = self.topic(earlier);
        // A session's end voids the rest of what it asked, but not what it
        // said or asked of the server.
        if let Request::End(_) = later {
            return matches!(topic, Some(Topic::Say | Topic::Manage));
        }
        (topic.is_some() && topic == self.topic(later))
            || (topic == Some(Topic::Move) && self.rule(later).here)
    }

    /// Which of `waiting` the `newer` request makes void: the one before it
    /// of its topic, where only the newest matters, unless another request
    /// waits behind that one.
    fn replaced(&self, newer: &Request, waiting: &VecDeque<Request>) -> Option<usize> {
        let rule = self.rule(newer);
        let topic = rule.topic.filter(|_| rule.newest)?;
        let old = waiting.iter().rposition(|r| self.topic(r) == Some(topic))?;
        let mut behind = waiting.range(old + 1..);
        (self.rule(&waiting[old]).newest && !behind.any(|r| self.follows(r, &waiting[old])))
            .then_some(old)
    }

    /// The bucket that `request` spends, and what it takes of it.
    fn of(&mut self, request: &Request) -> Option<(&mut Bucket, Duration)> {
        Some(match self.rule(request).spends? {
            Pot::Moves => (&mut self.moves, MOVE_REFILL),
            Pot::Renames => (&mut self.renames, RENAME_REFILL),
            Pot::Statuses => (&mut self.statuses, STATUS_REFILL),
            Pot::Games => (&mut self.games, PLAYING_REFILL),
            Pot::Manage => (&mut self.manage, MANAGE_REFILL),
            Pot::Watches => (&mut self.watches, WATCH_REFILL),
        })
    }

    /// Until when `request` must wait; `None` means it may go now.
    fn wait(&mut self, request: &Request, now: Instant) -> Option<Instant> {
        if let Request::Page { .. } = request {
            return self.pages.wait(1, now);
        }
        let (budget, cost) = self.of(request)?;
        budget.wait(cost, now)
    }

    fn spend(&mut self, request: &Request, now: Instant) {
        if let Some((budget, cost)) = self.of(request) {
            budget.take(cost, now);
        }
        let msg = match request {
            Request::Page { .. } => return self.pages.spend(1, now),
            Request::Hub(Act::Msg(msg)) => msg,
            _ => return,
        };
        match msg {
            ClientMsg::Move(channel) => {
                self.channel = Some(*channel);
                self.unanswered += 1;
            }
            ClientMsg::SetState(state) => self.off = state.off,
            ClientMsg::Rename(name) => self.name.clone_from(name),
            ClientMsg::SetAvatar(avatar) => self.avatar = *avatar,
            ClientMsg::SetAvailability { availability, note } => {
                self.availability = (*availability, note.clone());
            }
            ClientMsg::SetPlaying(playing) => self.playing.clone_from(playing),
            ClientMsg::Watch { share, .. } => self.watching = Some(*share),
            ClientMsg::Unwatch => self.watching = None,
            _ => {}
        }
    }

    /// Follows where the hub puts this user, as it tells the link.
    fn heard(&mut self, msg: &ServerMsg) {
        let me = self.me;
        let at = match msg {
            // A split Welcome may carry the user in an `Online` after it.
            ServerMsg::Welcome { users, .. } | ServerMsg::Online(users) => {
                users.iter().find(|u| u.id == me).map(|u| u.channel)
            }
            ServerMsg::Moved { id, channel, by } if *id == me => {
                if by.is_none() {
                    self.unanswered = self.unanswered.saturating_sub(1);
                }
                Some(*channel)
            }
            _ => None,
        };
        if at.is_some() && self.unanswered == 0 {
            self.channel = at;
        }
    }
}

#[cfg(test)]
mod tests {
    use howl_proto::SayId;
    use tokio::io::DuplexStream;

    use super::*;

    /// A link that `serve` runs, with two channels and the test in the
    /// hub's place, which takes one message at a time and gets `None` once
    /// the link has ended.
    async fn served(buffer: usize) -> (Link<DuplexStream>, mpsc::Receiver<ToHub>) {
        let disk = crate::store::Writes::discard();
        served_with(buffer, &disk, watch::channel(HashSet::new()).1).await
    }

    /// As `served`, with the disk `writes` and the address bans `bans`.
    async fn served_with(
        buffer: usize,
        writes: &crate::store::Writes,
        bans: watch::Receiver<HashSet<BanTarget>>,
    ) -> (Link<DuplexStream>, mpsc::Receiver<ToHub>) {
        let (client, server) = tokio::io::duplex(buffer);
        let key = Arc::new(Keypair::generate());
        let (hub, from_link) = mpsc::channel(1);
        let shared = Arc::new(Shared::new(writes.disk(), None, std::env::temp_dir()));
        tokio::spawn(serve(
            server,
            [127, 0, 0, 1].into(),
            key.clone(),
            hub,
            1,
            Bounds {
                relay_bitrates: howl_proto::RELAY_BITRATES,
            },
            shared,
            bans,
            extension::Paces::default(),
            None,
        ));
        let link = howl_proto::connect(client, &Keypair::generate(), key.public())
            .await
            .unwrap();
        (link, from_link)
    }

    fn hello() -> Open {
        Open::Session {
            name: "Ann".into(),
            avatar: None,
            invite: None,
            off: false,
            channel: None,
            recalled: 0,
        }
    }

    /// A link that `serve` has logged in as Ann.
    async fn logged_in(buffer: usize) -> (Link<DuplexStream>, Outbox, mpsc::Receiver<ToHub>) {
        let (mut link, mut from_link) = served(buffer).await;
        link.send(&hello()).await.unwrap();
        let Some(ToHub::Join(login)) = from_link.recv().await else {
            panic!("no Join")
        };
        login.saved.send(()).unwrap();
        (link, login.out, from_link)
    }

    /// Holds about one message, so a peer that stops reading soon stalls
    /// the writes.
    const SMALL: usize = 64;
    const NEWS: ServerMsg = ServerMsg::Left(UserId([1; 32]));

    /// The hub queues the Welcome at once; the link passes it on only
    /// once the login is on the disk, and never if it is not.
    #[tokio::test(start_paused = true)]
    async fn the_welcome_waits_until_the_login_is_saved() {
        for saves in [true, false] {
            let (mut link, mut from_link) = served(SMALL).await;
            link.send(&hello()).await.unwrap();
            let Some(ToHub::Join(login)) = from_link.recv().await else {
                panic!("no Join")
            };
            login.out.tx.try_send(NEWS).unwrap();
            let early = timeout(Duration::from_secs(1), link.recv::<ServerMsg>()).await;
            assert!(early.is_err(), "{early:?}");
            if saves {
                login.saved.send(()).unwrap();
                assert_eq!(link.recv::<ServerMsg>().await.unwrap(), NEWS);
            } else {
                drop(login.saved);
                assert!(matches!(
                    link.recv::<ServerMsg>().await,
                    Err(LinkError::Closed)
                ));
            }
        }
    }

    /// A ban of the address made while the handshake runs holds: a
    /// session hears that it is banned, and a blobs link just ends.
    #[tokio::test(start_paused = true)]
    async fn a_ban_made_during_the_handshake_holds() {
        for open in [hello(), Open::Blobs] {
            let disk = crate::store::Writes::discard();
            let (bans, banned) = watch::channel(HashSet::new());
            let (mut link, mut from_link) = served_with(SMALL, &disk, banned).await;
            bans.send_replace(HashSet::from([BanTarget::ip([127, 0, 0, 1].into())]));
            let blobs = open == Open::Blobs;
            link.send(&open).await.unwrap();
            let heard = link.recv::<ServerMsg>().await;
            if blobs {
                assert!(matches!(heard, Err(LinkError::Closed)), "{heard:?}");
            } else {
                assert_eq!(heard.unwrap(), ServerMsg::Closed(CloseReason::Banned));
            }
            assert!(from_link.recv().await.is_none(), "the hub hears nothing");
        }
    }

    /// The disk reads no page for a link the hub has not let in yet; the
    /// read goes once it has.
    #[tokio::test(start_paused = true)]
    async fn a_page_waits_for_the_login_to_be_kept() {
        let disk = crate::store::Writes::discard();
        let bans = watch::channel(HashSet::new()).1;
        let (mut link, mut from_link) = served_with(SMALL, &disk, bans).await;
        link.send(&hello()).await.unwrap();
        let Some(ToHub::Join(login)) = from_link.recv().await else {
            panic!("no Join")
        };
        let page = ClientMsg::Page {
            channel: ChannelId(1),
            before: u64::MAX,
        };
        link.send(&page).await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(disk.pages_waiting(), 0);
        login.saved.send(()).unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(disk.pages_waiting(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_link_that_sends_too_fast_is_read_later() {
        let (mut link, _out, mut hub) = logged_in(SMALL).await;
        // From a task, as the reads wait for the test to take each request.
        let sending = tokio::spawn(async move {
            for _ in 0..=RATE_BURST {
                let state = ClientMsg::SetState(Default::default());
                link.send(&state).await.unwrap();
            }
            link
        });
        let start = Instant::now();
        for _ in 0..RATE_BURST {
            assert!(matches!(hub.recv().await, Some(ToHub::Act { .. })));
        }
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert!(matches!(hub.recv().await, Some(ToHub::Act { .. })));
        assert_eq!(start.elapsed(), RATE_WINDOW);
        drop(sending.await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_link_sends_why_and_nothing_still_queued() {
        // A wrong order shows only at random, so look many times.
        for _ in 0..16 {
            let (mut link, out, mut hub) = logged_in(SMALL).await;
            while out.tx.try_send(NEWS).is_ok() {}
            out.close.send(CloseReason::TooSlow).unwrap();
            assert_eq!(
                link.recv::<ServerMsg>().await.unwrap(),
                ServerMsg::Closed(CloseReason::TooSlow)
            );
            assert!(matches!(
                link.recv::<ServerMsg>().await,
                Err(LinkError::Closed)
            ));
            assert!(hub.recv().await.is_none(), "the link runs on");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_peer_that_stops_reading_is_dropped_after_the_write_timeout() {
        let (_link, out, mut hub) = logged_in(SMALL).await;
        let start = Instant::now();
        while out.tx.try_send(NEWS).is_ok() {}
        // The paused clock jumps to the next timer. Without a write timeout,
        // this guard is the only one.
        let ended = timeout(2 * IDLE_TIMEOUT, hub.recv()).await;
        assert!(matches!(ended, Ok(None)), "the link runs on");
        assert_eq!(start.elapsed(), WRITE_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn queued_messages_go_out_before_more_requests_are_read() {
        let (mut link, out, mut hub) = logged_in(1 << 20).await;
        for _ in 1..OUTBOX {
            out.tx.try_send(NEWS).unwrap();
        }
        for _ in 0..RATE_BURST {
            let state = ClientMsg::SetState(Default::default());
            link.send(&state).await.unwrap();
        }
        // The hub answers each request; the queue must have room each time.
        for n in 0..RATE_BURST {
            assert!(matches!(hub.recv().await, Some(ToHub::Act { .. })));
            assert!(out.tx.try_send(NEWS).is_ok(), "full at request {n}");
        }
    }

    /// Of each of the protocol's budgets, written out, as clients count on
    /// them: how many requests a second apart, no more at once than a link
    /// reads, leave it empty, and how long after that the next one goes.
    const MOVES: &[usize] = &[20, 2];
    const NEXT_MOVE: Duration = Duration::from_millis(500);
    const WATCHES: &[usize] = &[15];
    const NEXT_WATCH: Duration = Duration::from_secs(1);
    const RENAMES: &[usize] = &[10];
    const NEXT_RENAME: Duration = Duration::from_secs(1);
    const MANAGES: &[usize] = &[20, 20, 8];
    const NEXT_MANAGE: Duration = Duration::from_millis(250);
    const NEXT_STATUS: Duration = Duration::from_secs(1);

    /// Sends the requests `nth` gives in `batches` a second apart, the
    /// first after a second too, and checks each goes at once. Returns how
    /// many it sent.
    async fn drained(
        link: &mut Link<DuplexStream>,
        hub: &mut mpsc::Receiver<ToHub>,
        batches: &[usize],
        nth: impl Fn(usize) -> ClientMsg,
    ) -> usize {
        let mut n = 0;
        for &batch in batches {
            tokio::time::sleep(RATE_WINDOW).await;
            let sent: Vec<_> = (n..n + batch).map(&nth).collect();
            let at = arrivals(link, hub, &sent).await;
            assert_eq!(at, vec![Duration::ZERO; batch], "after {n}");
            n += batch;
        }
        n
    }

    fn rename(n: usize) -> ClientMsg {
        ClientMsg::Rename(format!("Ann {n}"))
    }

    /// A move to the other of the two channels, from where `n` moves led.
    fn move_away(n: usize) -> ClientMsg {
        ClientMsg::Move(ChannelId(2 - n as u32 % 2))
    }

    /// Sends all of `sent` at once. Returns the requests in the order the
    /// hub got them, each with how long after that.
    async fn passed(
        link: &mut Link<DuplexStream>,
        hub: &mut mpsc::Receiver<ToHub>,
        sent: &[ClientMsg],
    ) -> Vec<(ClientMsg, Duration)> {
        for msg in sent {
            link.send(msg).await.unwrap();
        }
        let start = Instant::now();
        let mut got = Vec::new();
        for _ in sent {
            let Some(ToHub::Act {
                act: Act::Msg(msg), ..
            }) = hub.recv().await
            else {
                panic!("no Act")
            };
            got.push((msg, start.elapsed()));
        }
        got
    }

    /// As `passed`, of requests the hub gets in the order sent.
    async fn arrivals(
        link: &mut Link<DuplexStream>,
        hub: &mut mpsc::Receiver<ToHub>,
        sent: &[ClientMsg],
    ) -> Vec<Duration> {
        let (got, at): (Vec<_>, Vec<_>) = passed(link, hub, sent).await.into_iter().unzip();
        assert_eq!(got, sent);
        at
    }

    /// `msgs`, each as the hub got it `after` they were sent.
    fn all_at(after: Duration, msgs: &[ClientMsg]) -> Vec<(ClientMsg, Duration)> {
        msgs.iter().map(|msg| (msg.clone(), after)).collect()
    }

    fn say(channel: Option<ChannelId>) -> ClientMsg {
        ClientMsg::Say {
            channel,
            say_id: SayId::generate(),
            text: "hi".into(),
            mentions: Vec::new(),
            image: None,
            file: None,
            command: None,
            reply: None,
            sticker: None,
        }
    }

    fn state(off: bool, muted: bool) -> ClientMsg {
        ClientMsg::SetState(howl_proto::VoiceState {
            off,
            muted,
            ..Default::default()
        })
    }

    /// The `n`th still of a share, `width` pixels wide: the headers of a
    /// JPEG, which is all a server reads.
    fn still(n: u8, width: u16) -> ClientMsg {
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xDB, 0, 3, n, 0xFF, 0xC0, 0, 11, 8, 0, 9];
        jpeg.extend(width.to_be_bytes());
        jpeg.extend([1, 1, 0x11, 0, 0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0, 0]);
        let share = ShareId(1);
        let jpeg = Some(jpeg);
        ClientMsg::Still { share, jpeg }
    }

    /// Those beyond the budget are gone, and the link reads on.
    #[tokio::test(start_paused = true)]
    async fn a_still_beyond_the_budget_is_dropped() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let mut sent: Vec<_> = (0..STILL_BURST as u8 + 5).map(|n| still(n, 480)).collect();
        let share = ShareId(1);
        sent.push(ClientMsg::Still { share, jpeg: None });
        sent.push(ClientMsg::Ping);
        for msg in &sent {
            link.send(msg).await.unwrap();
        }
        sent.drain(STILL_BURST..STILL_BURST + 5);
        for want in sent {
            let got = hub.recv().await;
            let Some(ToHub::Act {
                act: Act::Msg(got), ..
            }) = got
            else {
                panic!("no Act")
            };
            assert_eq!(got, want);
        }
        tokio::time::sleep(STILL_REFILL).await;
        let next = [still(99, 480)];
        assert_eq!(
            arrivals(&mut link, &mut hub, &next).await,
            [Duration::ZERO],
            "one refilled"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_still_out_of_bounds_closes_the_link() {
        let too_large = ClientMsg::Still {
            share: ShareId(1),
            jpeg: Some(vec![0; howl_proto::MAX_STILL + 1]),
        };
        for bad in [still(0, 481), too_large] {
            let (mut link, _out, _hub) = logged_in(1 << 20).await;
            link.send(&bad).await.unwrap();
            assert_eq!(
                link.recv::<ServerMsg>().await.unwrap(),
                ServerMsg::Closed(CloseReason::BadMessage)
            );
        }
    }

    /// A viewer hears of a share before it sees its still, though the still
    /// waits apart from the queue.
    #[tokio::test(start_paused = true)]
    async fn a_still_goes_once_the_queue_is_empty() {
        let (mut link, mut from_link) = served(1 << 20).await;
        link.send(&hello()).await.unwrap();
        let Some(ToHub::Join(login)) = from_link.recv().await else {
            panic!("no Join")
        };
        let share = ShareId(1);
        login.stills.put(share, Some([1].into()));
        for _ in 0..OUTBOX {
            login.out.tx.try_send(NEWS).unwrap();
        }
        login.saved.send(()).unwrap();
        for _ in 0..OUTBOX {
            assert_eq!(link.recv::<ServerMsg>().await.unwrap(), NEWS);
        }
        let jpeg = Some(vec![1]);
        let still = ServerMsg::Still { share, jpeg };
        assert_eq!(link.recv::<ServerMsg>().await.unwrap(), still);
        assert!(login.stills.take(|| true).is_none(), "once");
    }

    /// The answer to a move is older than the moves sent after it, so it
    /// does not say where the user is, and no move back there goes free.
    #[test]
    fn an_answer_that_newer_moves_follow_leaves_the_channel() {
        let me = UserId([2; 32]);
        let now = Instant::now();
        let mut budgets = Budgets::new(me, "Ann".into(), None, false);
        let asks = |n| Request::Hub(Act::Msg(ClientMsg::Move(ChannelId(n))));
        let moved = |n, by| ServerMsg::Moved {
            id: me,
            channel: ChannelId(n),
            by,
        };
        budgets.spend(&asks(3), now);
        budgets.spend(&asks(1), now);
        budgets.heard(&moved(3, None));
        assert_eq!(budgets.channel, Some(ChannelId(1)));
        // An admin moves the user before the hub takes the second.
        budgets.heard(&moved(2, Some(UserId([1; 32]))));
        assert_eq!(budgets.channel, Some(ChannelId(1)));
        // Channel 1 is gone, so the user stays where the admin put them.
        budgets.heard(&moved(2, None));
        assert_eq!(budgets.channel, Some(ChannelId(2)));
        budgets.heard(&moved(3, Some(UserId([1; 32]))));
        assert_eq!(budgets.channel, Some(ChannelId(3)));
    }

    /// The user's channel comes from whichever part of a split Welcome
    /// holds them, so a move there is free and a move away is not.
    #[test]
    fn the_channel_follows_the_user_through_a_split_welcome() {
        let me = UserId([2; 32]);
        let mut budgets = Budgets::new(me, "Ann".into(), None, false);
        let user = |n: u8, channel: u32| howl_proto::User {
            availability: Default::default(),
            note: None,
            playing: None,
            id: UserId([n; 32]),
            name: format!("u{n}"),
            voice: howl_proto::VoiceId(n.into()),
            channel: ChannelId(channel),
            state: Default::default(),
            avatar: None,
            admin: false,
            color: Default::default(),
            silenced: false,
            bot: false,
        };
        budgets.heard(&ServerMsg::Welcome {
            users: vec![user(1, 1)],
            server: Default::default(),
            voice: howl_proto::VoiceSetup::generate(howl_proto::VoiceId(2)),
            more: 1,
        });
        budgets.heard(&ServerMsg::Online(vec![user(2, 7)]));
        assert_eq!(budgets.channel, Some(ChannelId(7)));
    }

    /// The requests that mean the same wherever the user is go at once.
    #[tokio::test(start_paused = true)]
    async fn a_move_beyond_the_budget_waits_alone() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let n = drained(&mut link, &mut hub, MOVES, move_away).await;
        let waits = move_away(n);
        let others = [
            ClientMsg::DeleteChannel(ChannelId(2)),
            state(false, true),
            say(Some(ChannelId(2))),
            ClientMsg::Rename("Bob".into()),
            ClientMsg::Ping,
        ];
        let mut sent = vec![waits.clone()];
        sent.extend(others.clone());
        let mut want = all_at(Duration::ZERO, &others);
        want.push((waits, NEXT_MOVE));
        assert_eq!(passed(&mut link, &mut hub, &sent).await, want);
    }

    /// Ten clicks a second, each on another channel: every one of the
    /// first twenty goes at once, and after them the user is never further
    /// behind than one refill.
    #[tokio::test(start_paused = true)]
    async fn a_user_who_clicks_through_channels_waits_for_one_refill_at_most() {
        const CLICKS: usize = 40;
        const APART: Duration = Duration::from_millis(100);
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let start = Instant::now();
        let mut went = Vec::new();
        for n in 0..CLICKS {
            let to = ClientMsg::Move(ChannelId(n as u32));
            link.send(&to).await.unwrap();
            let last = n + 1 == CLICKS;
            let until = Instant::now() + if last { 2 * NEXT_MOVE } else { APART };
            while let Ok(got) = tokio::time::timeout_at(until, hub.recv()).await {
                let Some(ToHub::Act { act, .. }) = got else {
                    panic!("the link ended")
                };
                if let Act::Msg(ClientMsg::Move(ChannelId(to))) = act {
                    went.push((to as usize, start.elapsed() - APART * to));
                }
            }
        }
        let at_once: Vec<_> = (0..20).map(|n| (n, Duration::ZERO)).collect();
        assert_eq!(went[..20], at_once);
        assert!(went.iter().all(|(_, waited)| *waited <= NEXT_MOVE));
        assert!(went.iter().any(|(_, waited)| !waited.is_zero()));
        assert_eq!(went.last().unwrap().0, CLICKS - 1, "the last click wins");
    }

    /// The user shares, watches, speaks and says in the channel they asked
    /// for, never in the one they leave. A second move waits for a refill
    /// of its own.
    #[tokio::test(start_paused = true)]
    async fn what_acts_in_the_users_channel_waits_behind_a_move() {
        let share = ClientMsg::Share {
            id: ShareId(9),
            kind: howl_proto::ShareKind::Window,
            paused: false,
            encodes: Default::default(),
        };
        let ping = ClientMsg::Ping;
        for (first, behind, refills) in [
            (
                ping.clone(),
                vec![say(None), say(Some(ChannelId(1)))],
                vec![1, 1],
            ),
            (ping.clone(), vec![share, ClientMsg::StopShare], vec![1, 1]),
            (ping.clone(), vec![watch(2), ClientMsg::Unwatch], vec![1, 1]),
            (ping, vec![say(None), move_away(1)], vec![1, 2]),
            (
                state(true, false),
                vec![state(false, false), state(false, true), state(true, true)],
                vec![1, 1, 1],
            ),
        ] {
            let (mut link, _out, mut hub) = logged_in(1 << 20).await;
            let n = drained(&mut link, &mut hub, MOVES, move_away).await;
            assert_eq!(n % 2, 0, "so a move to channel 2 and then 1 are moves");
            let mut sent = vec![first, move_away(0)];
            sent.extend(behind);
            let at = arrivals(&mut link, &mut hub, &sent).await;
            let mut want = vec![Duration::ZERO, NEXT_MOVE];
            want.extend(refills.iter().map(|n| NEXT_MOVE * *n));
            assert_eq!(at, want, "{:?}", &sent[2..]);
        }
    }

    /// An admin may move themselves, and the last move sent wins; their
    /// other requests, a move of someone else too, wait for none.
    #[tokio::test(start_paused = true)]
    async fn an_admins_move_of_themselves_keeps_its_place_among_their_moves() {
        let (mut link, mut hub) = served(1 << 20).await;
        link.send(&hello()).await.unwrap();
        let Some(ToHub::Join(login)) = hub.recv().await else {
            panic!("no Join")
        };
        login.saved.send(()).unwrap();
        let _out = login.out;
        let move_user = |id| ClientMsg::MoveUser {
            id,
            channel: ChannelId(3),
        };
        let n = drained(&mut link, &mut hub, MOVES, move_away).await;
        let other = move_user(UserId([1; 32]));
        let sent = [
            move_away(n),
            move_user(login.id),
            move_away(n + 1),
            other.clone(),
        ];
        let mut want = all_at(Duration::ZERO, &[other]);
        want.extend(all_at(NEXT_MOVE, &sent[..2]));
        want.extend(all_at(2 * NEXT_MOVE, &sent[2..3]));
        assert_eq!(passed(&mut link, &mut hub, &sent).await, want);
    }

    /// Only the newest of the moves that wait goes, and each of the others
    /// is answered at once. One back to where the user is changes nothing,
    /// so it does not wait at all.
    #[tokio::test(start_paused = true)]
    async fn a_newer_move_replaces_one_that_waits() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let n = drained(&mut link, &mut hub, MOVES, move_away).await;
        assert_eq!(move_away(n - 1), ClientMsg::Move(ChannelId(1)));
        for to in [2, 3, 1, 4] {
            link.send(&ClientMsg::Move(ChannelId(to))).await.unwrap();
        }
        let start = Instant::now();
        let mut got = Vec::new();
        for _ in 0..4 {
            let Some(ToHub::Act { act, .. }) = hub.recv().await else {
                panic!("no Act")
            };
            let to = match act {
                Act::Msg(ClientMsg::Move(channel)) => Some(channel.0),
                Act::Stay => None,
                _ => panic!("neither a move nor its answer"),
            };
            got.push((to, start.elapsed()));
        }
        let now = Duration::ZERO;
        let want = [
            (None, now),
            (None, now),
            (Some(1), now),
            (Some(4), NEXT_MOVE),
        ];
        assert_eq!(got, want);
    }

    /// However a client mixes its moves, in any time it gets no more than
    /// the budget holds and one for each refill, and each move goes or is
    /// answered.
    #[tokio::test(start_paused = true)]
    async fn a_flood_of_moves_gets_no_more_than_the_budget() {
        const SENT: usize = 100;
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        for n in 0..SENT {
            link.send(&ClientMsg::Move(ChannelId(n as u32)))
                .await
                .unwrap();
            if n % 3 == 0 {
                link.send(&say(None)).await.unwrap();
            }
        }
        let (mut went, mut stayed) = (Vec::new(), 0);
        while went.len() + stayed < SENT {
            match hub.recv().await {
                Some(ToHub::Act { act: Act::Stay, .. }) => stayed += 1,
                Some(ToHub::Act {
                    act: Act::Msg(ClientMsg::Move(_)),
                    ..
                }) => went.push(Instant::now()),
                Some(ToHub::Act { .. }) => {}
                _ => panic!("the link ended"),
            }
        }
        let burst = MOVES[0];
        assert!(went.len() > burst);
        for (i, first) in went.iter().enumerate() {
            for (n, last) in (1..).zip(&went[i..]) {
                let refills = (n as usize).saturating_sub(burst) as u32;
                assert!(*last - *first >= NEXT_MOVE * refills, "{n} from {i}");
            }
        }
    }

    /// The link reads on while requests wait, up to its bound; then the
    /// next one stays unread until one goes. The disk answers no page, so
    /// all but the first `PAGE_BURST` wait for good.
    #[tokio::test(start_paused = true)]
    async fn a_link_holds_only_so_many_requests_that_wait() {
        for (waits, full) in [(MAX_WAITING - 1, false), (MAX_WAITING, true)] {
            let (mut link, _out, mut hub) = logged_in(1 << 20).await;
            let page = ClientMsg::Page {
                channel: ChannelId(1),
                before: u64::MAX,
            };
            let pages = PAGE_BURST + waits - 1;
            for _ in 0..pages {
                link.send(&page).await.unwrap();
            }
            let reads = pages.div_ceil(RATE_BURST) as u32;
            tokio::time::sleep(RATE_WINDOW * reads).await;
            let n = drained(&mut link, &mut hub, RENAMES, rename).await;
            let sent = [rename(n), ClientMsg::Ping];
            let got = passed(&mut link, &mut hub, &sent).await;
            let [renamed, ping] = sent.map(|msg| (msg, NEXT_RENAME));
            let want = if full {
                [renamed, ping]
            } else {
                [(ping.0, Duration::ZERO), renamed]
            };
            assert_eq!(got, want, "{waits} wait");
        }
    }

    /// What the user asked of the server or said still goes after their
    /// `Bye`; a move that waits does not keep them online.
    #[tokio::test(start_paused = true)]
    async fn a_bye_waits_for_what_outlasts_the_session_alone() {
        let kick = |_| ClientMsg::Kick(UserId([1; 32]));
        type Nth = fn(usize) -> ClientMsg;
        for (batches, nth, waits) in [
            (MOVES, move_away as Nth, None),
            (MANAGES, kick as Nth, Some(NEXT_MANAGE)),
        ] {
            let (mut link, _out, mut hub) = logged_in(1 << 20).await;
            let n = drained(&mut link, &mut hub, batches, nth).await;
            for msg in [nth(n), ClientMsg::Bye] {
                link.send(&msg).await.unwrap();
            }
            let start = Instant::now();
            let mut got = 0;
            while hub.recv().await.is_some() {
                got += 1;
            }
            assert_eq!(got, usize::from(waits.is_some()));
            assert_eq!(start.elapsed(), waits.unwrap_or_default());
        }
    }

    /// The moves show that renames spend none of the moves' budget.
    #[tokio::test(start_paused = true)]
    async fn a_rename_beyond_the_budget_waits_alone() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        // Two of the moves' budget are back by the time the renames go.
        let moved = drained(&mut link, &mut hub, &MOVES[..1], move_away).await;
        let n = drained(&mut link, &mut hub, RENAMES, rename).await;
        let moves = [move_away(moved), move_away(moved + 1)];
        let mut sent = vec![rename(n)];
        sent.extend(moves.clone());
        let mut want = all_at(Duration::ZERO, &moves);
        want.push((rename(n), NEXT_RENAME));
        assert_eq!(passed(&mut link, &mut hub, &sent).await, want);
    }

    /// An avatar goes to everyone, as a name does, so the two share a
    /// budget; one the session has already spends none.
    #[tokio::test(start_paused = true)]
    async fn avatars_spend_the_renames_budget() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let avatar = |n: u8| ClientMsg::SetAvatar(Some(Hash([n; 32])));
        let mut sent = vec![avatar(1), avatar(1), ClientMsg::Rename("Bob".into())];
        sent.extend((2..=10).map(avatar));
        let at = arrivals(&mut link, &mut hub, &sent).await;
        let mut want = vec![Duration::ZERO; 11];
        want.push(NEXT_RENAME);
        assert_eq!(at, want);
    }

    /// An availability has a budget of its own; one the session has
    /// already spends none, the first `Online` with no note included. Of
    /// those that wait only the newest goes, once one is back.
    #[tokio::test(start_paused = true)]
    async fn of_the_availabilities_beyond_their_budget_only_the_newest_goes() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let set = |availability, note: Option<&str>| ClientMsg::SetAvailability {
            availability,
            note: note.map(Into::into),
        };
        let mut sent = vec![
            set(Availability::Online, None),
            set(Availability::Away, None),
            set(Availability::Away, None),
        ];
        let notes: Vec<_> = (1..10).map(|n| format!("back at {n}")).collect();
        sent.extend((notes.iter()).map(|note| set(Availability::Away, Some(note))));
        let at = arrivals(&mut link, &mut hub, &sent).await;
        assert_eq!(at, vec![Duration::ZERO; sent.len()]);

        let others = [
            ClientMsg::Rename("Bob".into()),
            ClientMsg::Move(ChannelId(2)),
        ];
        let newest = set(Availability::Online, None);
        for msg in [
            &set(Availability::Busy, None),
            &others[0],
            &newest,
            &others[1],
        ] {
            link.send(msg).await.unwrap();
        }
        let start = Instant::now();
        let mut got = Vec::new();
        while let Ok(Some(ToHub::Act { act, .. })) = timeout(2 * NEXT_STATUS, hub.recv()).await {
            let Act::Msg(msg) = act else {
                panic!("not a message")
            };
            got.push((msg, start.elapsed()));
        }
        let mut want = all_at(Duration::ZERO, &others);
        want.push((newest, NEXT_STATUS));
        assert_eq!(got, want);
    }

    /// The game played has a budget of its own, apart from the
    /// availability's, and of those that wait only the newest goes.
    #[tokio::test(start_paused = true)]
    async fn of_the_games_beyond_their_budget_only_the_newest_goes() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let set = |app| ClientMsg::SetPlaying(Game::new(app, "Dota 2", None));
        // App 0 is none, as a session starts, and spends nothing.
        let mut sent = vec![set(0)];
        sent.extend((1..=PLAYING_BURST as u32).map(set));
        let at = arrivals(&mut link, &mut hub, &sent).await;
        assert_eq!(at, vec![Duration::ZERO; sent.len()]);

        let away = ClientMsg::SetAvailability {
            availability: Availability::Away,
            note: None,
        };
        for msg in [&set(570), &away, &set(0)] {
            link.send(msg).await.unwrap();
        }
        let start = Instant::now();
        let mut got = Vec::new();
        while let Ok(Some(ToHub::Act { act, .. })) = timeout(2 * PLAYING_REFILL, hub.recv()).await {
            let Act::Msg(msg) = act else {
                panic!("not a message")
            };
            got.push((msg, start.elapsed()));
        }
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0], (away, Duration::ZERO));
        assert_eq!(got[1].0, set(0));
        assert!(got[1].1 >= PLAYING_REFILL, "{got:?}");
    }

    /// Only a game of Steam's with names that show passes.
    #[tokio::test(start_paused = true)]
    async fn a_game_that_does_not_hold_closes_with_bad_message() {
        let long = "x".repeat(howl_proto::MAX_GAME_NAME_CHARS + 1);
        let game = |app, name: &str, zh: Option<&str>| Game {
            app,
            name: name.into(),
            name_zh: zh.map(Into::into),
        };
        for bad in [
            game(0, "Dota 2", None),
            game(1 << 31, "Dota 2", None),
            game(570, "", None),
            game(570, &long, None),
            game(570, "Dota 2", Some("刀\n塔")),
            game(570, "Dota 2", Some(&long)),
        ] {
            let (mut link, _out, _hub) = logged_in(1 << 20).await;
            link.send(&ClientMsg::SetPlaying(Some(bad.clone())))
                .await
                .unwrap();
            assert_eq!(
                link.recv::<ServerMsg>().await.unwrap(),
                ServerMsg::Closed(CloseReason::BadMessage),
                "{bad:?}"
            );
        }
    }

    /// A note holds as a name does.
    #[tokio::test(start_paused = true)]
    async fn an_availability_with_a_bad_note_closes_with_bad_message() {
        let long = "x".repeat(howl_proto::MAX_NAME_CHARS + 1);
        for bad in [" lunch", "two\nlines", "", long.as_str()] {
            let (mut link, _out, _hub) = logged_in(1 << 20).await;
            let set = ClientMsg::SetAvailability {
                availability: Availability::Away,
                note: Some(bad.into()),
            };
            link.send(&set).await.unwrap();
            assert_eq!(
                link.recv::<ServerMsg>().await.unwrap(),
                ServerMsg::Closed(CloseReason::BadMessage),
                "{bad:?}"
            );
        }
    }

    /// Requests about the server spend their own budget, even one that
    /// changes nothing.
    #[tokio::test(start_paused = true)]
    async fn requests_about_the_server_beyond_their_budget_wait() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let nth = |n: usize| match n % 4 {
            0 => ClientMsg::Members,
            1 => ClientMsg::SetServerName("x".into()),
            n => ClientMsg::Invite {
                days: 1,
                admin: n % 2 == 0,
            },
        };
        drained(&mut link, &mut hub, MANAGES, nth).await;
        let sent = [ClientMsg::Members, ClientMsg::Bans];
        let at = arrivals(&mut link, &mut hub, &sent).await;
        assert_eq!(at, [NEXT_MANAGE, 2 * NEXT_MANAGE]);
    }

    fn watch(n: u8) -> ClientMsg {
        ClientMsg::Watch {
            share: ShareId(n.into()),
            decodes: Default::default(),
        }
    }

    /// Only watches spend the watch budget; an unwatch spends none and waits
    /// only behind a watch that waits, which it must end. The moves show
    /// that watches spend none of the moves' budget.
    #[tokio::test(start_paused = true)]
    async fn a_watch_beyond_the_budget_waits_and_only_an_unwatch_waits_behind() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        // Two of the moves' budget are back by the time the watches go.
        let moved = drained(&mut link, &mut hub, &MOVES[..1], move_away).await;
        let nth = |n: usize| watch(2 + n as u8 % 2);
        let n = drained(&mut link, &mut hub, WATCHES, nth).await;
        let behind = [nth(n), ClientMsg::Unwatch];
        let after = [move_away(moved), move_away(moved + 1)];
        let mut sent = vec![ClientMsg::Unwatch];
        let mut want = all_at(Duration::ZERO, &sent);
        want.extend(all_at(Duration::ZERO, &after));
        want.extend(all_at(NEXT_WATCH, &behind));
        sent.extend(behind);
        sent.extend(after);
        assert_eq!(passed(&mut link, &mut hub, &sent).await, want);
    }

    /// An unwatch clears the remembered share, so watching the same share
    /// again counts against the budget.
    #[tokio::test(start_paused = true)]
    async fn unwatching_then_watching_the_same_share_counts() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let nth = |n: usize| [watch(2), ClientMsg::Unwatch][n % 2].clone();
        // Ten watches, and then the five left with the one that came back.
        let n = drained(&mut link, &mut hub, &[20, 12], nth).await;
        let at = arrivals(&mut link, &mut hub, &[nth(n)]).await;
        assert_eq!(at, [NEXT_WATCH]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_watch_or_unwatch_that_changes_nothing_never_waits() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let nothing = vec![ClientMsg::Unwatch; 2];
        let at = arrivals(&mut link, &mut hub, &nothing).await;
        assert_eq!(at, [Duration::ZERO; 2]);
        let nth = |n: usize| watch(2 + n as u8 % 2);
        let n = drained(&mut link, &mut hub, WATCHES, nth).await;
        let mut sent = vec![nth(n - 1); 2];
        sent.extend([ClientMsg::Unwatch, ClientMsg::Unwatch, ClientMsg::Ping]);
        let at = arrivals(&mut link, &mut hub, &sent).await;
        assert_eq!(at, vec![Duration::ZERO; sent.len()]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_move_or_rename_that_changes_nothing_never_waits() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        for (batches, nth) in [
            (MOVES, move_away as fn(usize) -> ClientMsg),
            (RENAMES, rename),
        ] {
            let n = drained(&mut link, &mut hub, batches, nth).await;
            let mut sent = vec![nth(n - 1); 3];
            sent.push(ClientMsg::Ping);
            let at = arrivals(&mut link, &mut hub, &sent).await;
            assert_eq!(at, vec![Duration::ZERO; sent.len()]);
        }
    }

    /// Too many claims close the link; a claim no peer can punch drops
    /// alone, and the link stays.
    #[tokio::test(start_paused = true)]
    async fn too_many_claims_close_the_link_and_a_bad_one_drops_alone() {
        let lan = |n: u16| SocketAddr::from(([10, 0, 0, 1], n + 1));
        let most: Vec<_> = (0..MAX_CANDIDATES as u16).map(lan).collect();
        let more: Vec<_> = (0..=MAX_CANDIDATES as u16).map(lan).collect();
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        link.send(&ClientMsg::Candidates(most)).await.unwrap();
        let Some(ToHub::Act { act, .. }) = hub.recv().await else {
            panic!("no act")
        };
        assert!(matches!(act, Act::Candidates(c) if c.len() == MAX_CANDIDATES));
        let multicast = SocketAddr::from(([224, 0, 0, 1], 5000));
        link.send(&ClientMsg::Candidates(vec![multicast, lan(0)]))
            .await
            .unwrap();
        let Some(ToHub::Act { act, .. }) = hub.recv().await else {
            panic!("no act")
        };
        let only = [Candidate {
            at: lan(0),
            reach: Reach::Lan,
        }];
        assert!(
            matches!(act, Act::Candidates(c) if c == only),
            "the multicast one drops"
        );
        link.send(&ClientMsg::Candidates(more)).await.unwrap();
        let closed = link.recv::<ServerMsg>().await.unwrap();
        assert_eq!(closed, ServerMsg::Closed(CloseReason::BadMessage));
    }

    /// A client states its own addresses and the server takes each that a
    /// peer can punch, of the class its range has, with no proof: a global
    /// IPv6 address is `V6` though the link and the server are on IPv4.
    #[test]
    fn a_claim_passes_by_its_range_alone() {
        let reach = |at: &str, link: &str| {
            let at: SocketAddr = at.parse().unwrap();
            match checked(vec![at], link.parse().unwrap())[..] {
                [] => None,
                [c] if c.at == at => Some(c.reach),
                ref other => panic!("{at}: {other:?}"),
            }
        };
        let public = "198.51.7.7";
        for (at, want) in [
            ("10.1.2.3:5000", Reach::Lan),
            ("172.16.0.1:5000", Reach::Lan),
            ("172.31.255.254:5000", Reach::Lan),
            ("192.168.1.2:5000", Reach::Lan),
            ("169.254.0.1:5000", Reach::Lan),
            ("100.64.0.1:5000", Reach::Lan),
            ("100.127.255.254:5000", Reach::Lan),
            ("[fd12::1]:5000", Reach::Lan),
            ("[fe80::1]:5000", Reach::Lan),
            ("8.8.8.8:5000", Reach::V4),
            ("198.51.7.7:6000", Reach::V4),
            ("172.32.0.1:5000", Reach::V4),
            ("100.128.0.1:5000", Reach::V4),
            ("[2408:8000::1]:5000", Reach::V6),
            ("[3fff::1]:5000", Reach::V6),
        ] {
            assert_eq!(reach(at, public), Some(want), "{at}");
        }
        for (at, why) in [
            ("10.1.2.3:0", "port 0"),
            ("[2408:8000::1]:0", "port 0"),
            ("0.0.0.0:5000", "unspecified"),
            ("[::]:5000", "unspecified"),
            ("127.0.0.1:5000", "loopback"),
            ("[::1]:5000", "loopback"),
            ("224.0.0.1:5000", "multicast"),
            ("[ff02::1]:5000", "multicast"),
            ("[ff0e::1]:5000", "multicast"),
            ("255.255.255.255:5000", "broadcast"),
            ("192.0.2.1:5000", "documentation"),
            ("198.51.100.1:5000", "documentation"),
            ("203.0.113.1:5000", "documentation"),
            ("198.18.0.1:5000", "benchmarking"),
            ("198.19.255.254:5000", "benchmarking"),
            ("[2001:db8::1]:5000", "documentation"),
            ("[64:ff9b::1]:5000", "outside global unicast"),
        ] {
            assert_eq!(reach(at, public), None, "{at}: {why}");
        }
        for (at, want) in [
            ("127.0.0.1:5000", Reach::V4),
            ("127.0.0.2:5000", Reach::V4),
            ("[::1]:5000", Reach::V6),
        ] {
            assert_eq!(reach(at, "127.0.0.1"), Some(want), "{at} from loopback");
        }

        let link = "::ffff:192.168.1.2".parse().unwrap();
        let claims = [
            "[::ffff:192.168.1.2]:5000",
            "192.168.1.2:5000",
            "[::ffff:8.8.8.8]:6000",
        ]
        .map(|a| a.parse().unwrap())
        .to_vec();
        let want = [
            ("192.168.1.2:5000", Reach::Lan),
            ("8.8.8.8:6000", Reach::V4),
        ]
        .map(|(at, reach)| Candidate {
            at: at.parse().unwrap(),
            reach,
        });
        assert_eq!(checked(claims, link), want, "IPv4 in IPv6 form, once each");
    }

    /// The hub takes a login whose queue is dropped as one whose link ended,
    /// so a link that ends while its Join waits in the inbox must not hold
    /// its queue.
    #[tokio::test(start_paused = true)]
    async fn a_link_that_ends_drops_its_queue_before_the_hub_takes_its_join() {
        let (mut link, mut hub) = served(1 << 20).await;
        link.send(&hello()).await.unwrap();
        let empty = ClientMsg::Say {
            channel: None,
            say_id: SayId::generate(),
            text: String::new(),
            mentions: Vec::new(),
            image: None,
            file: None,
            command: None,
            reply: None,
            sticker: None,
        };
        link.send(&empty).await.unwrap();
        let closed = link.recv::<ServerMsg>().await.unwrap();
        assert_eq!(closed, ServerMsg::Closed(CloseReason::BadMessage));
        let Some(ToHub::Join(login)) = hub.recv().await else {
            panic!("no Join")
        };
        assert!(login.out.tx.is_closed());
    }

    /// A mention must span an `@` and a name of the text it comes with.
    #[tokio::test(start_paused = true)]
    async fn a_say_whose_mention_misses_its_text_closes_with_bad_message() {
        let (mut link, _out, _hub) = logged_in(1 << 20).await;
        let say = ClientMsg::Say {
            channel: None,
            say_id: SayId::generate(),
            text: "hi Ann".into(),
            mentions: vec![howl_proto::Mention {
                user: UserId([2; 32]),
                start: 3,
                end: 6,
            }],
            image: None,
            file: None,
            command: None,
            reply: None,
            sticker: None,
        };
        link.send(&say).await.unwrap();
        assert_eq!(
            link.recv::<ServerMsg>().await.unwrap(),
            ServerMsg::Closed(CloseReason::BadMessage)
        );
    }

    /// A repeated Open::Session after login fails decode (trailing bytes) and
    /// closes the link with BadMessage, matching the login phase.
    #[tokio::test(start_paused = true)]
    async fn a_repeated_open_after_login_closes_with_bad_message() {
        let (mut link, _out, _hub) = logged_in(1 << 20).await;
        link.send(&hello()).await.unwrap();
        assert_eq!(
            link.recv::<ServerMsg>().await.unwrap(),
            ServerMsg::Closed(CloseReason::BadMessage)
        );
        assert!(matches!(
            link.recv::<ServerMsg>().await,
            Err(LinkError::Closed)
        ));
    }
}
