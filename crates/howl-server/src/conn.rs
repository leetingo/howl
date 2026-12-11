//! One task per client link.

use std::collections::{HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

use howl_proto::{
    BanTarget, Candidate, ChannelId, Chat, ClientMsg, CloseReason, Hash, IDLE_TIMEOUT, INVITE_DAYS,
    Keypair, Link, LinkError, MANAGE_BURST, MANAGE_WINDOW, MAX_CANDIDATES, MIN_PEER_REV,
    MOVE_BURST, MOVE_WINDOW, Open, OutOfWindow, PAGE_BURST, PAGE_WINDOW, RATE_BURST, RATE_WINDOW,
    RENAME_BURST, RENAME_WINDOW, Reach, ServerMsg, ShareId, UserId, VERSION, WATCH_BURST,
    WATCH_WINDOW, benchmarking_v4, global_v6, private_ip, valid_mentions, valid_name, valid_say,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout};

use crate::WRITE_TIMEOUT;
use crate::blobs::{self, Shared};
use crate::hub::{Act, Ending, Login, OUTBOX, Outbox, ToHub};
use crate::pace::Window;
use crate::store::PageRead;

/// A request read from the link: most go to the hub, and a page goes to
/// the disk.
enum Request {
    Hub(Act),
    Page { channel: ChannelId, before: u64 },
}

/// A page asked of the disk, which the link sends once it hears.
type Paging = (
    ChannelId,
    u64,
    oneshot::Receiver<rusqlite::Result<(VecDeque<Chat>, bool)>>,
);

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
    let (name, avatar, invite) = match first {
        // A blobs link reads no `ServerMsg`.
        Ok(Open::Blobs) if banned => return Ending::Lost,
        // After the client's first message, as a close before it may reach
        // the client as a reset that drops the reason unread.
        _ if banned => return send_closed(&mut link, CloseReason::Banned).await,
        Ok(Open::Session {
            name,
            avatar,
            invite,
        }) => (name, avatar, invite),
        Ok(Open::Blobs) => {
            blobs::serve(link, UserId(peer), hub, shared, handshake).await;
            return Ending::Lost;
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
    let (saved, unsaved) = oneshot::channel();
    // Until it hears, the queue holds the Welcome: a user is told they are
    // in only once the disk keeps them in.
    let mut unsaved = Some(unsaved);
    let join = ToHub::Join(Login {
        id,
        name: name.clone(),
        avatar,
        invite,
        ip,
        conn,
        rev: link.rev(),
        out,
        saved,
    });
    if hub.send(join).await.is_err() {
        return Ending::Lost;
    }
    let mut idle = Instant::now() + IDLE_TIMEOUT;
    let mut reads = Window::new(RATE_BURST, RATE_WINDOW);
    let mut budgets = Budgets {
        moves: Window::new(MOVE_BURST, MOVE_WINDOW),
        renames: Window::new(RENAME_BURST, RENAME_WINDOW),
        manage: Window::new(MANAGE_BURST, MANAGE_WINDOW),
        watches: Window::new(WATCH_BURST, WATCH_WINDOW),
        pages: Window::new(PAGE_BURST, PAGE_WINDOW),
        channel: None,
        name,
        avatar,
        watching: None,
    };
    // A request read but not passed on, as its own budget is spent. Reads
    // wait behind it, so the hub gets the requests in order.
    let mut held: Option<Request> = None;
    // Oldest first; each waits for the disk, and for the Welcome to go.
    let mut pages: VecDeque<Paging> = VecDeque::new();
    loop {
        let now = Instant::now();
        let mut paused = reads.wait(1, now);
        if let Some(request) = held.take() {
            // The disk reads a page only for a member, so only once the
            // hub let the user in.
            if matches!(request, Request::Page { .. }) && unsaved.is_some() {
                held = Some(request);
            } else if let Some(at) = budgets.wait(&request, now) {
                paused = Some(at);
                held = Some(request);
            } else {
                budgets.spend(&request, now);
                match request {
                    Request::Hub(act) => {
                        if hub.send(ToHub::Act { id, conn, act }).await.is_err() {
                            break Ending::Lost;
                        }
                    }
                    Request::Page { channel, before } => {
                        let (found, read) = oneshot::channel();
                        (shared.disk()).page(PageRead {
                            channel,
                            before,
                            found,
                        });
                        pages.push_back((channel, before, read));
                    }
                }
            }
        }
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
                budgets.heard(id, &out);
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
                let (chats, start) = read.ok().and_then(Result::ok).unwrap_or_default();
                let page = ServerMsg::Page {
                    channel,
                    before,
                    chats: chats.into(),
                    start,
                };
                if !send(&mut link, &page).await {
                    break Ending::Lost;
                }
            }
            // A client asks for one page at a time; one that asks for more
            // while the disk is slow waits, so the reads it queues stay few.
            msg = link.recv::<ClientMsg>(),
                if held.is_none() && paused.is_none() && pages.len() < PAGE_BURST =>
            {
                let now = Instant::now();
                reads.spend(1, now);
                idle = now + IDLE_TIMEOUT;
                match msg {
                    Ok(ClientMsg::Page { channel, before }) => {
                        held = Some(Request::Page { channel, before });
                        continue;
                    }
                    Ok(ClientMsg::Bye) => break Ending::HungUp,
                    // A later revision's message, from a client that skipped
                    // its own check: it costs the read budget and nothing more.
                    Err(LinkError::Unknown(e)) => {
                        eprintln!("dropped a message from {id}: {e}");
                        continue;
                    }
                    _ => {}
                }
                held = Some(Request::Hub(match msg {
                    // Through the hub like every answer, so it keeps its place
                    // after the Welcome and the news queued before it.
                    Ok(ClientMsg::Candidates(claims)) if claims.len() <= MAX_CANDIDATES => {
                        Act::Candidates(checked(claims, ip))
                    }
                    Ok(msg) => match validate(&msg, &bounds) {
                        Ok(()) => Act::Msg(msg),
                        Err(reason) => break send_closed(&mut link, reason).await,
                    },
                    Err(LinkError::Decode(_)) => {
                        break send_closed(&mut link, CloseReason::BadMessage).await;
                    }
                    // A proxy or a NAT that drops the path closes or resets
                    // the link too, so only a `Bye` is a hang-up.
                    Err(_) => break Ending::Lost,
                }));
            }
            () = sleep_until(paused.unwrap_or(idle)), if paused.is_some() => {}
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
            ..
        } if !valid_say(text, image.is_some(), file.as_ref())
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
            if !valid_name(name) =>
        {
            Err(CloseReason::BadMessage)
        }
        ClientMsg::SetRelayBitrate(bitrate) if !bounds.relay_bitrates.contains(bitrate) => {
            Err(CloseReason::BadMessage)
        }
        ClientMsg::Candidates(_) | ClientMsg::Bye | ClientMsg::Page { .. } => {
            Err(CloseReason::BadMessage)
        }
        _ => Ok(()),
    }
}

fn is_manage(msg: &ClientMsg) -> bool {
    matches!(
        msg,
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
    )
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
        OutOfWindow::PeerTooOld { peer } => eprintln!(
            "refused a client of Howl {}: it speaks wire revision {}, and this server needs {MIN_PEER_REV} or later",
            peer.version, peer.rev
        ),
        OutOfWindow::WeAreTooOld { peer } => eprintln!(
            "refused a client of Howl {}: it needs a server of Howl {} or later, and this one is {VERSION}",
            peer.version, peer.min_version
        ),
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
/// of its own on top of the reads'. A move, rename or avatar that changes
/// nothing spends none: the hub answers it with nothing, so a held one
/// would keep the link silent for a window. The link cannot tell whether a
/// request about the server changes anything, so each one spends. An
/// avatar goes to everyone, as a name does, so the two share a budget.
struct Budgets {
    moves: Window,
    renames: Window,
    manage: Window,
    watches: Window,
    pages: Window,
    /// The session's channel, name and avatar as the hub has them, but
    /// for an avatar it refused. This link's requests change them, and the
    /// channel follows the hub's word too, as an admin may move the user.
    channel: Option<ChannelId>,
    name: String,
    avatar: Option<Hash>,
    /// The share this link last asked to watch. The hub can refuse a watch,
    /// or end it when the sharer stops or either end moves. A watch of the
    /// same share after that goes free, but each one needs such an event
    /// first, so a link cannot repeat it at will.
    watching: Option<ShareId>,
}

impl Budgets {
    fn of(&mut self, request: &Request) -> Option<&mut Window> {
        let Act::Msg(msg) = (match request {
            Request::Page { .. } => return Some(&mut self.pages),
            Request::Hub(act) => act,
        }) else {
            return None;
        };
        match msg {
            ClientMsg::Move(channel) if Some(*channel) != self.channel => Some(&mut self.moves),
            ClientMsg::Rename(name) if *name != self.name => Some(&mut self.renames),
            ClientMsg::SetAvatar(avatar) if *avatar != self.avatar => Some(&mut self.renames),
            msg if is_manage(msg) => Some(&mut self.manage),
            ClientMsg::Watch { share, .. } if self.watching != Some(*share) => {
                Some(&mut self.watches)
            }
            _ => None,
        }
    }

    /// Until when `request` must wait; `None` means it may go now.
    fn wait(&mut self, request: &Request, now: Instant) -> Option<Instant> {
        self.of(request)?.wait(1, now)
    }

    fn spend(&mut self, request: &Request, now: Instant) {
        if let Some(budget) = self.of(request) {
            budget.spend(1, now);
        }
        let Request::Hub(Act::Msg(msg)) = request else {
            return;
        };
        match msg {
            ClientMsg::Move(channel) => self.channel = Some(*channel),
            ClientMsg::Rename(name) => self.name.clone_from(name),
            ClientMsg::SetAvatar(avatar) => self.avatar = *avatar,
            ClientMsg::Watch { share, .. } => self.watching = Some(*share),
            ClientMsg::Unwatch => self.watching = None,
            _ => {}
        }
    }

    /// Follows where the hub puts the user `me`, as it tells the link.
    fn heard(&mut self, me: UserId, msg: &ServerMsg) {
        match msg {
            // A split Welcome may carry the user in an `Online` after it.
            ServerMsg::Welcome { users, .. } | ServerMsg::Online(users) => {
                if let Some(mine) = users.iter().find(|u| u.id == me) {
                    self.channel = Some(mine.channel);
                }
            }
            ServerMsg::Moved { id, channel, .. } if *id == me => self.channel = Some(*channel),
            _ => {}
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

    /// The protocol's budgets, written out, as clients count on them.
    const MOVES: usize = 4;
    const RENAMES: usize = 2;
    const MANAGES: usize = 8;
    const WATCHES: usize = 4;
    const WINDOW: Duration = Duration::from_secs(10);

    /// A move to the other of the two channels, from where `n` moves led.
    fn move_away(n: usize) -> ClientMsg {
        ClientMsg::Move(ChannelId(2 - n as u32 % 2))
    }

    /// Sends all of `sent` at once, and says how long after that the hub
    /// got each request.
    async fn arrivals(
        link: &mut Link<DuplexStream>,
        hub: &mut mpsc::Receiver<ToHub>,
        sent: &[ClientMsg],
    ) -> Vec<Duration> {
        for msg in sent {
            link.send(msg).await.unwrap();
        }
        let start = Instant::now();
        let mut at = Vec::new();
        for _ in sent {
            let Some(ToHub::Act { .. }) = hub.recv().await else {
                panic!("no Act")
            };
            at.push(start.elapsed());
        }
        at
    }

    /// The user's channel comes from whichever part of a split Welcome
    /// holds them, so a move there is free and a move away is not.
    #[test]
    fn the_channel_follows_the_user_through_a_split_welcome() {
        let mut budgets = Budgets {
            moves: Window::new(MOVE_BURST, MOVE_WINDOW),
            renames: Window::new(RENAME_BURST, RENAME_WINDOW),
            manage: Window::new(MANAGE_BURST, MANAGE_WINDOW),
            watches: Window::new(WATCH_BURST, WATCH_WINDOW),
            pages: Window::new(PAGE_BURST, PAGE_WINDOW),
            channel: None,
            name: "Ann".into(),
            avatar: None,
            watching: None,
        };
        let user = |n: u8, channel: u32| howl_proto::User {
            id: UserId([n; 32]),
            name: format!("u{n}"),
            voice: howl_proto::VoiceId(n.into()),
            channel: ChannelId(channel),
            state: Default::default(),
            avatar: None,
            admin: false,
            color: Default::default(),
            silenced: false,
        };
        let me = UserId([2; 32]);
        budgets.heard(
            me,
            &ServerMsg::Welcome {
                users: vec![user(1, 1)],
                server: Default::default(),
                voice: howl_proto::VoiceSetup::generate(howl_proto::VoiceId(2)),
                more: 1,
            },
        );
        budgets.heard(me, &ServerMsg::Online(vec![user(2, 7)]));
        assert_eq!(budgets.channel, Some(ChannelId(7)));
    }

    #[tokio::test(start_paused = true)]
    async fn moves_beyond_their_budget_wait_and_what_follows_waits_behind() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let say = || ClientMsg::Say {
            say_id: SayId::generate(),
            text: "hi".into(),
            mentions: Vec::new(),
            image: None,
            file: None,
        };
        let mut sent = vec![ClientMsg::SetState(Default::default())];
        sent.extend((0..MOVES).map(move_away));
        sent.extend([say(), say(), move_away(MOVES), say()]);
        let mut want = vec![Duration::ZERO; sent.len() - 2];
        want.extend([WINDOW, WINDOW]);
        assert_eq!(arrivals(&mut link, &mut hub, &sent).await, want);
    }

    /// The moves after the renames show that renames spend none of the
    /// moves' budget.
    #[tokio::test(start_paused = true)]
    async fn renames_beyond_their_budget_wait_and_what_follows_waits_behind() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let rename = |n: usize| ClientMsg::Rename(format!("Ann {n}"));
        let mut sent: Vec<_> = (0..RENAMES).map(rename).collect();
        sent.extend((0..MOVES).map(move_away));
        sent.extend([rename(RENAMES), ClientMsg::SetState(Default::default())]);
        let at = arrivals(&mut link, &mut hub, &sent).await;
        let mut want = vec![Duration::ZERO; RENAMES + MOVES];
        want.extend([WINDOW, WINDOW]);
        assert_eq!(at, want);
    }

    /// An avatar goes to everyone, as a name does, so the two share a
    /// budget; one the session has already spends none.
    #[tokio::test(start_paused = true)]
    async fn avatars_spend_the_renames_budget() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let avatar = |n: u8| ClientMsg::SetAvatar(Some(Hash([n; 32])));
        let sent = [
            avatar(1),
            avatar(1),
            ClientMsg::Rename("Bob".into()),
            avatar(2),
            ClientMsg::Ping,
        ];
        let at = arrivals(&mut link, &mut hub, &sent).await;
        let now = Duration::ZERO;
        assert_eq!(at, [now, now, now, WINDOW, WINDOW]);
    }

    /// Requests about the server spend their own budget, even one that
    /// changes nothing.
    #[tokio::test(start_paused = true)]
    async fn requests_about_the_server_beyond_their_budget_wait() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let mut sent = vec![ClientMsg::Members, ClientMsg::SetServerName("x".into())];
        sent.extend((2..MANAGES).map(|n| ClientMsg::Invite {
            days: 1,
            admin: n % 2 == 0,
        }));
        sent.extend([ClientMsg::Members, ClientMsg::Ping]);
        let at = arrivals(&mut link, &mut hub, &sent).await;
        let mut want = vec![Duration::ZERO; MANAGES];
        want.extend([WINDOW, WINDOW]);
        assert_eq!(at, want);
    }

    fn watch(n: u8) -> ClientMsg {
        ClientMsg::Watch {
            share: ShareId(n.into()),
            decodes: Default::default(),
        }
    }

    /// Only watches spend the watch budget; unwatches never wait and do not
    /// spend it, so two failed watches do not lock the link. The moves after
    /// them show that watches spend none of the moves' budget.
    #[tokio::test(start_paused = true)]
    async fn watches_beyond_their_budget_wait_and_what_follows_waits_behind() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        // Two failed watches (Watch + Unwatch each), then two more watches:
        // four watches in all, none waiting, within RATE_BURST with the moves.
        let mut sent = vec![
            watch(2),
            ClientMsg::Unwatch,
            watch(2),
            ClientMsg::Unwatch,
            watch(3),
            watch(2),
        ];
        let free = sent.len();
        sent.extend((0..MOVES).map(move_away));
        sent.extend([watch(3), ClientMsg::SetState(Default::default())]);
        let at = arrivals(&mut link, &mut hub, &sent).await;
        let mut want = vec![Duration::ZERO; free + MOVES];
        want.extend([WINDOW, WINDOW]);
        assert_eq!(at, want);
    }

    /// An unwatch clears the remembered share, so watching the same share
    /// again counts against the budget.
    #[tokio::test(start_paused = true)]
    async fn unwatching_then_watching_the_same_share_counts() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let mut sent = Vec::new();
        for _ in 0..WATCHES {
            sent.push(watch(2));
            sent.push(ClientMsg::Unwatch);
        }
        let free = sent.len();
        sent.push(watch(2));
        let at = arrivals(&mut link, &mut hub, &sent).await;
        let mut want = vec![Duration::ZERO; free];
        want.push(WINDOW);
        assert_eq!(at, want);
    }

    #[tokio::test(start_paused = true)]
    async fn a_watch_or_unwatch_that_changes_nothing_never_waits() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let mut sent = vec![ClientMsg::Unwatch; 2];
        sent.extend(vec![watch(2); WATCHES]);
        sent.extend([ClientMsg::Unwatch, ClientMsg::Unwatch, ClientMsg::Ping]);
        let at = arrivals(&mut link, &mut hub, &sent).await;
        assert_eq!(at, vec![Duration::ZERO; sent.len()]);
    }

    /// The hub answers such a request with nothing, so one held back would
    /// hold the Pings behind it and keep the link silent.
    #[tokio::test(start_paused = true)]
    async fn a_move_or_rename_that_changes_nothing_never_waits() {
        let (mut link, _out, mut hub) = logged_in(1 << 20).await;
        let mut sent = vec![ClientMsg::Rename("Bob".into()); RENAMES + 2];
        sent.extend(vec![ClientMsg::Move(ChannelId(1)); MOVES + 1]);
        sent.push(ClientMsg::Ping);
        let at = arrivals(&mut link, &mut hub, &sent).await;
        assert_eq!(at, vec![Duration::ZERO; sent.len()]);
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
            say_id: SayId::generate(),
            text: String::new(),
            mentions: Vec::new(),
            image: None,
            file: None,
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
            say_id: SayId::generate(),
            text: "hi Ann".into(),
            mentions: vec![howl_proto::Mention {
                user: UserId([2; 32]),
                start: 3,
                end: 6,
            }],
            image: None,
            file: None,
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
