//! A link against a server that does only what the test tells it: what
//! the link sends, and how it ends or stays when the core does nothing.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use howl_proto::sample::Say;
use howl_proto::{
    ChannelInfo, ClientMsg, CloseReason, IDLE_TIMEOUT, KEEPALIVE_INTERVAL, Keypair, Link,
    LinkError, MAX_DATAGRAM, MAX_VOICE, Open, Opener, PING_INTERVAL, SayId, ServerInfo, ServerMsg,
    UserId, VoiceId, VoiceSetup, uplink,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio::task::yield_now;
use tokio::time::{advance, timeout};

use super::*;
use crate::harness::held;

/// Tokio's timers count whole milliseconds.
const TICK: Duration = Duration::from_millis(1);

/// Lets the link's task read what the test sent, almost always before the
/// clock moves on. A read one ping late is still in time: loopback delivers
/// in order, so the test gets that ping only after the Pong has arrived, and
/// IDLE_TIMEOUT spans three pings.
/// A reply to a later message would prove the read, but that message would
/// also reset the idle clock and so hide a link that ignores Pongs.
async fn settle() {
    for _ in 0..3 {
        yield_now().await;
    }
}

/// The server's side of the link's voice socket.
struct Voice {
    socket: UdpSocket,
    open: Opener,
    seal: Sealer,
}

impl Voice {
    /// The plaintext of the next datagram from the link: empty for a
    /// keepalive.
    async fn recv(&mut self) -> Vec<u8> {
        let mut buf = [0; MAX_DATAGRAM + 1];
        loop {
            let n = self.socket.recv(&mut buf).await.unwrap();
            if !is_probe(&buf[..n]) {
                return self.open.open(&buf[..n]).expect("the link sealed it").0;
            }
        }
    }

    /// Advances the clock by `wait`, checks that no datagram comes before,
    /// and reads a keepalive at the end. A datagram still in flight may slip
    /// past the check, but the check never fails on one never sent.
    async fn keepalive_after(&mut self, wait: Duration) {
        advance(wait - TICK).await;
        settle().await;
        let mut buf = [0; MAX_DATAGRAM + 1];
        while let Ok(n) = self.socket.try_recv(&mut buf) {
            assert!(is_probe(&buf[..n]), "a datagram {:?} early", TICK);
        }
        advance(TICK).await;
        assert!(self.recv().await.is_empty());
    }

    /// The keepalives of the 2 s after the first one: every 250 ms.
    async fn quick_keepalives(&mut self) {
        for _ in 0..8 {
            self.keepalive_after(Duration::from_millis(250)).await;
        }
    }
}

/// The media socket and the voice socket both probe the server's UDP port;
/// the probes are not voice.
fn is_probe(datagram: &[u8]) -> bool {
    datagram == howl_proto::probe::probe()
}

/// Holds `hold` framed sends and flushes them with the next send in one TCP
/// write, so the client reads `Welcome` and `after_welcome` in the same `read`.
struct Corked {
    inner: TcpStream,
    hold: Arc<AtomicUsize>,
    buf: Vec<u8>,
}

impl AsyncRead for Corked {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Corked {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.hold.load(Ordering::Relaxed) > 0 || !self.buf.is_empty() {
            self.buf.extend_from_slice(buf);
            return Poll::Ready(Ok(buf.len()));
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.hold.load(Ordering::Relaxed) > 0 {
            self.hold.fetch_sub(1, Ordering::Relaxed);
            return Poll::Ready(Ok(()));
        }
        while !self.buf.is_empty() {
            let Self { inner, buf, .. } = &mut *self;
            let n = match Pin::new(inner).poll_write(cx, buf) {
                Poll::Ready(Ok(0)) => return Poll::Ready(Err(io::ErrorKind::WriteZero.into())),
                Poll::Ready(Ok(n)) => n,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => return Poll::Pending,
            };
            buf.drain(..n);
        }
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

type Events = mpsc::UnboundedReceiver<(ServerKey, u64, FromLink)>;

/// The next event from the link; `None` once its task has ended. The test
/// server answers no probe, so `VoiceBlocked` comes in any test that lasts
/// 2 s; `blocked` reads it.
async fn next(events: &mut Events) -> Option<LinkEvent> {
    loop {
        match events.recv().await? {
            (_, _, FromLink::Event(event)) if matches!(*event, LinkEvent::VoiceBlocked(_)) => {}
            (_, _, FromLink::Event(event)) => return Some(*event),
            (_, _, FromLink::Voice { .. } | FromLink::Sound(_)) => {}
        }
    }
}

/// A link logged in to a server that does only what the test tells it,
/// and the server's voice socket, before the link's task reads on.
/// `after_welcome` is flushed in the same TCP write as `Welcome`, so the
/// link's framed reader buffers it before the voice socket is created.
async fn log_in_with(after_welcome: &[ServerMsg]) -> (Handle, Events, Link<Corked>, Voice) {
    let mut logged_in = log_in(&["Lobby"], vec![me_user()], after_welcome).await;
    assert!(matches!(
        next(&mut logged_in.1).await,
        Some(LinkEvent::Welcome { .. })
    ));
    logged_in
}

/// The info of a server with one channel, as it starts.
fn one_channel() -> ServerInfo {
    ServerInfo {
        channels: vec![ChannelInfo::new(ChannelId(1), "Lobby")],
        ..ServerInfo::default()
    }
}

fn pictured(width: u16, height: u16) -> howl_proto::Chat {
    howl_proto::Chat {
        seq: 1,
        from: UserId([1; 32]),
        say_id: SayId([0; 6]),
        name: "Bob".into(),
        color: howl_proto::Color::default(),
        at: 0,
        text: String::new(),
        mentions: Vec::new(),
        image: Some(howl_proto::Picture {
            full: howl_proto::Hash([1; 32]),
            thumb: howl_proto::Hash([2; 32]),
            width,
            height,
        }),
        file: None,
        bot: false,
        command: None,
        reply: None,
        recalled: None,
        sticker: None,
    }
}

/// The identity of the link's user in every test.
fn me() -> Keypair {
    Keypair::from_private([7; 32])
}

/// The link's user as the `Welcome` lists them.
fn me_user() -> howl_proto::User {
    howl_proto::User {
        availability: Default::default(),
        note: None,
        playing: None,
        id: UserId(*me().public()),
        name: "Ann".into(),
        color: howl_proto::Color::default(),
        voice: VoiceId(1),
        channel: ChannelId(1),
        state: Default::default(),
        admin: false,
        avatar: None,
        silenced: false,
        bot: false,
    }
}

/// `log_in_with` before the link has told the core anything. `users` is
/// every user the `Welcome` lists.
async fn log_in(
    channels: &[&str],
    users: Vec<howl_proto::User>,
    after_welcome: &[ServerMsg],
) -> (Handle, Events, Link<Corked>, Voice) {
    log_in_server(channels, users, ServerInfo::default(), after_welcome).await
}

async fn log_in_server(
    channels: &[&str],
    users: Vec<howl_proto::User>,
    server: ServerInfo,
    after_welcome: &[ServerMsg],
) -> (Handle, Events, Link<Corked>, Voice) {
    let (listener, socket) = loop {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        // Another socket may hold this port number for UDP.
        if let Ok(socket) = UdpSocket::bind(listener.local_addr().unwrap()).await {
            break (listener, socket);
        }
    };
    let addr = listener.local_addr().unwrap();
    let key = Keypair::generate();
    let setup = VoiceSetup::generate(VoiceId(1));
    let voice = Voice {
        socket,
        open: Opener::new(&setup.c2s),
        seal: Sealer::new(setup.id, &setup.s2c),
    };
    let dial = Dial {
        channel: None,
        recalled: 0,
        addr: addr.to_string(),
        me: me(),
        server: *key.public(),
        name: "Ann".into(),
        avatar: None,
        invite: None,
        off: false,
    };
    let (tx, events) = mpsc::unbounded_channel();
    let handle = Handle::spawn(dial, ServerKey(*key.public()), 0, tx, Arc::new(()));
    let (stream, _) = listener.accept().await.unwrap();
    let hold = Arc::new(AtomicUsize::new(0));
    let corked = Corked {
        inner: stream,
        hold: Arc::clone(&hold),
        buf: Vec::new(),
    };
    let (mut link, _) = howl_proto::accept(corked, &key).await.unwrap();
    let _: Open = link.recv().await.unwrap();
    hold.store(after_welcome.len(), Ordering::Relaxed);
    let mut server = server;
    if server.channels.is_empty() {
        server.channels = (channels.iter().zip(1..))
            .map(|(c, id)| ChannelInfo::new(ChannelId(id), *c))
            .collect();
    }
    let welcome = ServerMsg::welcome(users, server, setup, howl_proto::WIRE_REV);
    hold.fetch_add(welcome.len() - 1, Ordering::Relaxed);
    for msg in welcome {
        link.send(&msg).await.unwrap();
    }
    for msg in after_welcome {
        link.send(msg).await.unwrap();
    }
    (handle, events, link, voice)
}

/// `log_in_with` nothing more, then the media sockets' addresses, the
/// first ping and keepalive. They go out from the link's loop, which
/// starts after the task has set every clock.
async fn connect_to_test_server() -> (Handle, Events, Link<Corked>, Voice) {
    let (handle, events, mut link, mut voice) = log_in_with(&[]).await;
    let claims = link.recv::<ClientMsg>().await.unwrap();
    let ClientMsg::Candidates(claims) = &claims else {
        panic!("{claims:?}")
    };
    assert!(
        !claims.is_empty() && claims.iter().all(|at| at.ip().is_loopback()),
        "loopback on a link from loopback: {claims:?}"
    );
    assert_eq!(link.recv::<ClientMsg>().await.unwrap(), ClientMsg::Ping);
    assert!(voice.recv().await.is_empty());
    (handle, events, link, voice)
}

#[tokio::test(start_paused = true)]
async fn a_link_whose_server_falls_silent_is_lost() {
    held(async {
        let (_handle, mut events, mut link, _voice) = connect_to_test_server().await;
        // Off the protocol's intervals, so a deadline that adds them up misses.
        advance(Duration::from_secs(3)).await;
        link.send(&ServerMsg::Pong).await.unwrap();
        let Some(LinkEvent::Rtt(rtt)) = next(&mut events).await else {
            panic!("no round trip")
        };
        assert_eq!(rtt, Duration::from_secs(3));
        // The link passes on a Left at once, so it has read the Pong too.
        let stranger = UserId([1; 32]);
        link.send(&ServerMsg::Left(stranger)).await.unwrap();
        let Some(LinkEvent::Msg(ServerMsg::Left(left))) = next(&mut events).await else {
            panic!("no Left")
        };
        assert_eq!(left, stranger);

        advance(IDLE_TIMEOUT - TICK).await;
        // Lets the link's task see its timers before the check.
        yield_now().await;
        assert!(timeout(Duration::ZERO, next(&mut events)).await.is_err());

        advance(TICK).await;
        assert!(matches!(next(&mut events).await, Some(LinkEvent::Lost(_))));
        // The link closed: the server reads its pings, then the end.
        while link.recv::<ClientMsg>().await.is_ok() {}
    })
    .await;
}

/// A network change asks the server for an answer at once: a link that
/// gets none in 3 s is lost, though its idle time is far from over. An
/// answer to a ping from before the change is none.
#[tokio::test(start_paused = true)]
async fn a_link_that_does_not_answer_after_a_network_change_is_lost() {
    held(async {
        let (handle, mut events, mut link, mut voice) = connect_to_test_server().await;
        advance(Duration::from_secs(1)).await;
        handle.check();
        assert_eq!(link.recv::<ClientMsg>().await.unwrap(), ClientMsg::Ping);
        assert!(voice.recv().await.is_empty(), "voice's address goes too");
        advance(Duration::from_secs(1)).await;
        link.send(&ServerMsg::Pong).await.unwrap();
        assert!(matches!(next(&mut events).await, Some(LinkEvent::Rtt(_))));

        advance(CHECK_WAIT - TICK).await;
        yield_now().await;
        assert!(timeout(Duration::ZERO, next(&mut events)).await.is_err());
        advance(TICK).await;
        let end = next(&mut events).await;
        assert!(
            matches!(end, Some(LinkEvent::Lost(Failure::Timeout))),
            "{end:?}"
        );
    })
    .await;
}

/// A link that answers goes on, its voice unbroken, however often the
/// network changes: the changes share one ping, and each gives the answer
/// more time.
#[tokio::test(start_paused = true)]
async fn a_link_that_answers_after_network_changes_goes_on() {
    held(async {
        let (handle, mut events, mut link, mut voice) = connect_to_test_server().await;
        link.send(&ServerMsg::Pong).await.unwrap();
        assert!(matches!(next(&mut events).await, Some(LinkEvent::Rtt(_))));
        for n in 0..5 {
            handle.check();
            handle.check();
            handle.voice(n, b"on");
            // Among the keepalives of the changes.
            while voice.recv().await != uplink(n, b"on") {}
            advance(Duration::from_secs(1)).await;
        }
        assert_eq!(link.recv::<ClientMsg>().await.unwrap(), ClientMsg::Ping);
        link.send(&ServerMsg::Pong).await.unwrap();
        let Some(LinkEvent::Rtt(rtt)) = next(&mut events).await else {
            panic!("no round trip")
        };
        assert_eq!(rtt, Duration::from_secs(5));

        // Past every wait of the changes, and up to the next ping, which is
        // the first since theirs.
        advance(PING_INTERVAL - Duration::from_secs(5)).await;
        assert_eq!(link.recv::<ClientMsg>().await.unwrap(), ClientMsg::Ping);
        let stranger = UserId([1; 32]);
        link.send(&ServerMsg::Left(stranger)).await.unwrap();
        let Some(LinkEvent::Msg(ServerMsg::Left(left))) = next(&mut events).await else {
            panic!("the link ended")
        };
        assert_eq!(left, stranger);
    })
    .await;
}

/// With howl-server's test that a user who pings stays online, this shows
/// that a link left alone stays online.
#[tokio::test(start_paused = true)]
async fn a_link_left_alone_pings_and_lives_on_the_answers() {
    held(async {
        let (_handle, mut events, mut link, _voice) = connect_to_test_server().await;
        link.send(&ServerMsg::Pong).await.unwrap();
        for _ in 0..3 * IDLE_TIMEOUT.as_secs() / PING_INTERVAL.as_secs() {
            advance(PING_INTERVAL).await;
            assert_eq!(link.recv::<ClientMsg>().await.unwrap(), ClientMsg::Ping);
            link.send(&ServerMsg::Pong).await.unwrap();
            settle().await;
        }
        // Only a link still online reads this. Then it must close with no
        // Ping beyond one each interval.
        let closed = ServerMsg::Closed(CloseReason::Replaced);
        link.send(&closed).await.unwrap();
        loop {
            match next(&mut events).await {
                Some(LinkEvent::Rtt(_)) => {}
                end => {
                    assert!(matches!(
                        end,
                        Some(LinkEvent::Closed(CloseReason::Replaced))
                    ));
                    break;
                }
            }
        }
        assert!(matches!(
            link.recv::<ClientMsg>().await,
            Err(LinkError::Closed)
        ));
    })
    .await;
}

/// The server relays 1 to MAX_VOICE bytes of voice, so the link sends
/// nothing else, and goes on after a packet it drops.
#[tokio::test(start_paused = true)]
async fn the_link_sends_only_voice_the_server_relays() {
    held(async {
        let (handle, _events, _link, mut voice) = connect_to_test_server().await;
        let fits = vec![1; MAX_VOICE];
        handle.voice(1, &[]);
        handle.voice(2, &[2; MAX_VOICE + 1]);
        handle.voice(3, &[3]);
        handle.voice(4, &fits);
        handle.voice(5, b"end");
        // No keepalive is due while the clock stands, so all that comes
        // before "end" is the voice.
        let end = uplink(5, b"end");
        let mut sent = Vec::new();
        while sent.last() != Some(&end) {
            sent.push(voice.recv().await);
        }
        assert_eq!(sent, [uplink(3, &[3]), uplink(4, &fits), end]);
    })
    .await;
}

/// Voice queued before `drop_voice` never goes out, and what follows does.
#[tokio::test]
async fn dropped_voice_never_goes_out() {
    let (handle, _events, _link, mut voice) = connect_to_test_server().await;
    // The link's task runs only once this one waits.
    handle.voice(1, b"said in the old channel");
    handle.drop_voice();
    handle.voice(2, b"said in the new one");
    let sent = loop {
        let datagram = voice.recv().await;
        if !datagram.is_empty() {
            break datagram;
        }
    };
    assert_eq!(sent, uplink(2, b"said in the new one"));
}

/// No answer tells the link that a keepalive came, and the server sends a
/// user no voice before one does: they come often at first, so that one lost
/// leaves the user deaf for a moment only. So they do after a change of the
/// network, which may have moved the address.
#[tokio::test(start_paused = true)]
async fn the_first_keepalives_and_those_after_a_network_change_come_often() {
    held(async {
        let (handle, _events, mut link, mut voice) = connect_to_test_server().await;
        link.send(&ServerMsg::Pong).await.unwrap();
        voice.quick_keepalives().await;
        voice.keepalive_after(KEEPALIVE_INTERVAL).await;
        advance(Duration::from_secs(1)).await;
        handle.check();
        assert_eq!(link.recv::<ClientMsg>().await.unwrap(), ClientMsg::Ping);
        link.send(&ServerMsg::Pong).await.unwrap();
        assert!(voice.recv().await.is_empty());
        voice.quick_keepalives().await;
        voice.keepalive_after(KEEPALIVE_INTERVAL).await;
    })
    .await;
}

/// Past the first ones, in silence a keepalive goes out every
/// KEEPALIVE_INTERVAL. Voice tells the server the link's address as a
/// keepalive does, so voice that went out starts the interval again, and
/// voice the link dropped does not.
#[tokio::test(start_paused = true)]
async fn a_keepalive_fills_every_interval_without_voice() {
    held(async {
        let (handle, _events, _link, mut voice) = connect_to_test_server().await;
        voice.quick_keepalives().await;
        voice.keepalive_after(KEEPALIVE_INTERVAL).await;

        let second = Duration::from_secs(1);
        advance(second).await;
        handle.voice(1, b"one");
        assert_eq!(voice.recv().await, uplink(1, b"one"));
        advance(second).await;
        handle.voice(2, &[]);
        handle.voice(3, &[3; MAX_VOICE + 1]);
        settle().await;
        voice.keepalive_after(KEEPALIVE_INTERVAL - second).await;
        // A late keepalive starts the next interval from when it went out, not
        // from the missed deadline.
        advance(KEEPALIVE_INTERVAL + second).await;
        assert!(voice.recv().await.is_empty());
        voice.keepalive_after(KEEPALIVE_INTERVAL).await;
    })
    .await;
}

/// Whether each `VoiceBlocked` so far says blocked.
fn blocked(events: &mut Events) -> Vec<bool> {
    let mut said = Vec::new();
    while let Ok((_, _, from)) = events.try_recv() {
        if let FromLink::Event(event) = from
            && let LinkEvent::VoiceBlocked(blocked) = *event
        {
            said.push(blocked);
        }
    }
    said
}

/// Passes `time` in steps shorter than any wait of the probes, and reads
/// what the link says of voice on the way.
async fn blocked_over(events: &mut Events, time: Duration) -> Vec<bool> {
    let step = Duration::from_millis(125);
    let mut said = Vec::new();
    for _ in 0..time.as_millis() / step.as_millis() {
        advance(step).await;
        settle().await;
        said.extend(blocked(events));
    }
    said
}

/// The voice socket's address, from the next keepalive.
async fn voice_from(voice: &Voice) -> SocketAddr {
    let mut buf = [0; MAX_DATAGRAM + 1];
    loop {
        let (n, from) = voice.socket.recv_from(&mut buf).await.unwrap();
        if !is_probe(&buf[..n]) {
            return from;
        }
    }
}

/// The media sockets probe afresh after a network change, too: a NAT may
/// have moved their address, and the lanes of a share wait for the new one.
#[tokio::test(start_paused = true)]
async fn a_network_change_asks_for_the_media_address_at_once() {
    held(async {
        let (handle, mut events, _link, voice) = log_in_with(&[]).await;
        let at = voice_from(&voice).await;
        let mut probed = async |seconds| {
            blocked_over(&mut events, Duration::from_secs(seconds)).await;
            let mut buf = [0; MAX_DATAGRAM + 1];
            let got = std::iter::from_fn(|| voice.socket.try_recv_from(&mut buf).ok());
            got.fold(false, |any, (_, from)| any | (from != at))
        };
        assert!(probed(3).await);
        assert!(!probed(1).await, "the quick probes ended");
        handle.check();
        assert!(probed(1).await);
    })
    .await;
}

/// The link says once that voice cannot reach a server whose UDP port
/// answers nothing, and once that it can again, at the first answer or at
/// the first voice. A probe goes at least every 2 s meanwhile, so the end
/// shows soon.
#[tokio::test(start_paused = true)]
async fn a_server_deaf_to_udp_blocks_voice_until_it_answers() {
    held(async {
        let (_handle, mut events, mut link, mut voice) = log_in_with(&[]).await;
        let mut server = async |time| {
            // The TCP link stays up throughout.
            link.send(&ServerMsg::Pong).await.unwrap();
            blocked_over(&mut events, time).await
        };
        const NOTHING: [bool; 0] = [];
        let second = Duration::from_secs(1);
        let at = voice_from(&voice).await;
        assert_eq!(server(second).await, NOTHING, "the quick probes go on");
        assert_eq!(server(2 * second).await, [true]);
        assert_eq!(server(10 * second).await, NOTHING, "said already");

        // An answer to a probe from the voice socket itself: the media
        // socket's may take another route.
        let mut buf = [0; MAX_DATAGRAM + 1];
        while voice.socket.try_recv(&mut buf).is_ok() {}
        assert_eq!(server(2 * second).await, NOTHING);
        let mut probed = false;
        while let Ok((n, from)) = voice.socket.try_recv_from(&mut buf) {
            probed |= from == at && is_probe(&buf[..n]);
        }
        assert!(probed, "no probe from the voice socket in 2 s");
        let answer = howl_proto::probe::answer(&howl_proto::probe::probe(), at).unwrap();
        voice.socket.send_to(&answer, at).await.unwrap();
        assert_eq!(server(second).await, [false]);

        // It dies in the call: 5 s of quiet, then 2 s of quick probes.
        assert_eq!(server(5 * second).await, NOTHING);
        assert_eq!(server(2 * second).await, [true]);

        // Voice proves it as an answer does; a forged datagram does not.
        let forged = Sealer::new(VoiceId(1), &[9; 32]).seal(&[]);
        voice.socket.send_to(&forged, at).await.unwrap();
        assert_eq!(server(second).await, NOTHING, "forged");
        let sealed = voice.seal.seal(&[]);
        voice.socket.send_to(&sealed, at).await.unwrap();
        assert_eq!(server(second).await, [false]);
    })
    .await;
}

/// Builds a single-threaded runtime that polls no I/O while a task stays
/// runnable.
fn no_io_while_busy_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .event_interval(u32::MAX)
        .build()
        .unwrap()
}

/// A dropped handle ends its link even while the reactor has not yet
/// reported the link's new voice socket writable: the task's end drops
/// the only sender of events.
#[test]
fn a_dropped_handle_ends_the_link_before_its_socket_is_writable() {
    no_io_while_busy_runtime().block_on(async {
        let (handle, mut events, _link, _voice) = log_in_with(&[]).await;
        drop(handle);
        assert!(next(&mut events).await.is_none());
    });
}

/// A link that says `Bye` sends what was queued before it, and then
/// nothing, and ends without a word to the core: once the server closes
/// the link, or after `BYE_WAIT` when it does not.
#[tokio::test(start_paused = true)]
async fn a_link_that_says_bye_ends_once_the_server_closes_it() {
    for close in [true, false] {
        held(async {
            let (handle, mut events, mut link, _voice) = connect_to_test_server().await;
            handle.send(ClientMsg::Members);
            let mut task = handle.bye();
            assert_eq!(link.recv::<ClientMsg>().await.unwrap(), ClientMsg::Members);
            assert_eq!(link.recv::<ClientMsg>().await.unwrap(), ClientMsg::Bye);
            if close {
                drop(link);
                task.await.unwrap();
            } else {
                advance(BYE_WAIT - TICK).await;
                settle().await;
                assert!(
                    timeout(Duration::ZERO, &mut task).await.is_err(),
                    "it waits"
                );
                advance(TICK).await;
                task.await.unwrap();
                assert!(matches!(
                    link.recv::<ClientMsg>().await,
                    Err(LinkError::Closed)
                ));
            }
            assert!(next(&mut events).await.is_none(), "no word to the core");
        })
        .await;
    }
}

/// A server `Closed` ends the link even while the reactor has not yet
/// reported the link's new voice socket writable.
#[test]
fn a_server_closed_ends_the_link_before_its_socket_is_writable() {
    no_io_while_busy_runtime().block_on(async {
        let closed = ServerMsg::Closed(CloseReason::Replaced);
        let (_handle, mut events, _link, _voice) = log_in_with(&[closed]).await;
        assert!(matches!(
            next(&mut events).await,
            Some(LinkEvent::Closed(CloseReason::Replaced))
        ));
        assert!(next(&mut events).await.is_none());
    });
}

/// The core finds channels and this user among the members by
/// what the server says, so a server that says otherwise loses the link,
/// which retries, rather than the core.
#[tokio::test]
async fn a_message_that_breaks_the_protocol_ends_the_link() {
    let me = UserId(*me().public());
    let stranger = |channel| howl_proto::User {
        availability: Default::default(),
        note: None,
        playing: None,
        id: UserId([1; 32]),
        name: "Bob".into(),
        color: howl_proto::Color::default(),
        voice: VoiceId(2),
        channel: ChannelId(channel),
        state: Default::default(),
        admin: false,
        avatar: None,
        silenced: false,
        bot: false,
    };
    let named = |name: &str, quoted: &str| ServerMsg::Chat {
        channel: ChannelId(1),
        chat: howl_proto::Chat {
            name: name.into(),
            reply: Some(howl_proto::Quote {
                seq: 1,
                said: Some(howl_proto::Excerpt {
                    from: UserId([1; 32]),
                    name: quoted.into(),
                    color: howl_proto::Color::default(),
                    text: "hi".into(),
                    picture: false,
                    sticker: false,
                    file: None,
                }),
            }),
            ..pictured(10, 10)
        },
    };
    let ban = |target, name: &str| howl_proto::Ban {
        target,
        name: name.into(),
        at: 0,
    };
    let v4 = howl_proto::BanTarget::ip([10, 0, 0, 1].into());
    let extension = |n: u8, name: &str, version: &str| howl_proto::ExtensionInfo {
        id: UserId([n; 32]),
        name: name.into(),
        avatar: None,
        version: version.into(),
        wants: howl_proto::Scopes::ALL,
        grant: howl_proto::Scopes::NONE,
        decided: howl_proto::Scopes::NONE,
        enabled: true,
        online: false,
        by: None,
        at: 0,
        new_name: None,
        about: String::new(),
        commands: Vec::new(),
    };
    let bad = [
        ServerMsg::Moved {
            id: me,
            channel: ChannelId(2),
            by: None,
        },
        ServerMsg::Left(me),
        ServerMsg::Still {
            share: howl_proto::ShareId(1),
            jpeg: Some(vec![0; 8]),
        },
        ServerMsg::Joined(howl_proto::User {
            id: me,
            ..stranger(1)
        }),
        ServerMsg::Joined(stranger(2)),
        ServerMsg::Joined(howl_proto::User {
            name: " bad".into(),
            ..stranger(1)
        }),
        ServerMsg::Renamed {
            id: UserId([1; 32]),
            name: " bad".into(),
        },
        ServerMsg::Chat {
            channel: ChannelId(2),
            chat: howl_proto::Chat {
                seq: 1,
                from: me,
                say_id: SayId([0; 6]),
                name: "Ann".into(),
                color: howl_proto::Color::default(),
                at: 0,
                text: "hi".into(),
                mentions: Vec::new(),
                image: None,
                file: None,
                bot: false,
                command: None,
                reply: None,
                recalled: None,
                sticker: None,
            },
        },
        // A picture's box needs sides a server keeps.
        ServerMsg::Chat {
            channel: ChannelId(1),
            chat: pictured(0, 10),
        },
        // A caption keeps to the rules of any text.
        ServerMsg::Chat {
            channel: ChannelId(1),
            chat: howl_proto::Chat {
                text: " ".into(),
                ..pictured(10, 10)
            },
        },
        // A message and what it quotes name their authors.
        named("", "Bob"),
        named("\u{202E}nimdA\n\nmore", "Bob"),
        named("Ann", ""),
        named("Ann", "\u{202E}nimdA"),
        ServerMsg::History {
            events: Vec::new(),
            channel: ChannelId(1),
            chats: vec![pictured(10, 10), pictured(2049, 10)],
        },
        ServerMsg::History {
            events: Vec::new(),
            channel: ChannelId(2),
            chats: Vec::new(),
        },
        // A page holds at most `PAGE` messages, in order, before `before`.
        page(1, 1, (0..=howl_proto::PAGE as u64).collect()),
        page(1, 1, vec![1]),
        page(1, 9, vec![3, 2]),
        ServerMsg::Page {
            events: Vec::new(),
            channel: ChannelId(1),
            before: 9,
            chats: vec![pictured(2049, 10)],
            start: false,
        },
        ServerMsg::Welcome {
            users: vec![me_user()],
            server: one_channel(),
            voice: VoiceSetup::generate(VoiceId(3)),
            more: 0,
        },
        ServerMsg::Online(vec![stranger(4)]),
        ServerMsg::Server(ServerInfo {
            name: Some(" bad".into()),
            ..one_channel()
        }),
        // Channels of one id each.
        ServerMsg::Server(ServerInfo {
            channels: vec![ChannelInfo::new(ChannelId(1), "Lobby"); 2],
            ..one_channel()
        }),
        // A relay bitrate in its bounds and under the server's ceiling.
        ServerMsg::Server(ServerInfo {
            relay_bitrate: *howl_proto::RELAY_BITRATES.end() + 1,
            ..one_channel()
        }),
        ServerMsg::Server(ServerInfo {
            relay_bitrate: 8_000_000,
            relay_ceiling: 5_000_000,
            ..one_channel()
        }),
        ServerMsg::Invite {
            token: howl_proto::Token([1; 16]),
            expires: 0,
            addr: Some("not-an-addr".into()),
        },
        ServerMsg::Removed(me),
        // Member list with > MAX_MEMBERS entries.
        ServerMsg::Members(
            (0..=howl_proto::MAX_MEMBERS)
                .map(|n| {
                    let mut id = [0u8; 32];
                    id[..2].copy_from_slice(&(n as u16).to_le_bytes());
                    howl_proto::MemberInfo {
                        id: UserId(id),
                        name: "Ann".into(),
                        color: howl_proto::Color::default(),
                        admin: false,
                        seen: 0,
                        silenced: false,
                    }
                })
                .collect(),
        ),
        // Member list with duplicate UserIds.
        ServerMsg::Members(vec![
            howl_proto::MemberInfo {
                id: UserId([5; 32]),
                name: "Ann".into(),
                color: howl_proto::Color::default(),
                admin: false,
                seen: 0,
                silenced: false,
            },
            howl_proto::MemberInfo {
                id: UserId([5; 32]),
                name: "Bob".into(),
                color: howl_proto::Color::default(),
                admin: false,
                seen: 0,
                silenced: false,
            },
        ]),
        // Member list with an invalid name.
        ServerMsg::Members(vec![howl_proto::MemberInfo {
            id: UserId([6; 32]),
            name: " bad".into(),
            color: howl_proto::Color::default(),
            admin: false,
            seen: 0,
            silenced: false,
        }]),
        // Ban lists too long, with a target twice, or with a bad name.
        ServerMsg::Bans(
            (0..=howl_proto::MAX_BANS)
                .map(|n| ban(howl_proto::BanTarget::User(UserId([n as u8; 32])), "Ann"))
                .collect(),
        ),
        ServerMsg::Bans(vec![ban(v4, "Ann"), ban(v4, "Bob")]),
        ServerMsg::Bans(vec![ban(v4, " bad")]),
        // Extension lists too long, with an id twice, or with a bad name
        // or version.
        ServerMsg::Extensions(
            (0..=howl_proto::MAX_EXTENSIONS as u8)
                .map(|n| extension(n, "Dice", "1.0"))
                .collect(),
        ),
        ServerMsg::Extensions(vec![extension(5, "Dice", "1.0"), extension(5, "Echo", "")]),
        ServerMsg::Extensions(vec![extension(5, " bad", "1.0")]),
        ServerMsg::Extensions(vec![extension(5, "Dice", " 1.0")]),
        ServerMsg::Extensions(vec![howl_proto::ExtensionInfo {
            new_name: Some(" bad".into()),
            ..extension(5, "Dice", "1.0")
        }]),
        ServerMsg::ExtensionLink {
            token: howl_proto::Token([1; 16]),
            expires: 0,
            addr: Some("not-an-addr".into()),
        },
        lane(me, 1),
        lane(UserId([1; 32]), 9),
        // A game whose name does not show.
        ServerMsg::Playing {
            id: me,
            playing: Some(nameless()),
        },
        ServerMsg::Joined(howl_proto::User {
            playing: Some(nameless()),
            ..stranger(1)
        }),
    ];
    for msg in bad {
        let (_handle, mut events, _link, _voice) = log_in_with(std::slice::from_ref(&msg)).await;
        let end = next(&mut events).await;
        assert!(
            matches!(end, Some(LinkEvent::Lost(Failure::Protocol))),
            "{msg:?} gave {end:?}"
        );
    }
    let fine = ServerMsg::Moved {
        id: me,
        channel: ChannelId(1),
        by: None,
    };
    let (_handle, mut events, _link, _voice) = log_in_with(std::slice::from_ref(&fine)).await;
    assert!(matches!(next(&mut events).await, Some(LinkEvent::Msg(m)) if m == fine));
    let fine = named("Ann", "Bob");
    let (_handle, mut events, _link, _voice) = log_in_with(std::slice::from_ref(&fine)).await;
    assert!(matches!(next(&mut events).await, Some(LinkEvent::Msg(m)) if m == fine));
    // The channel asked for may be gone by the answer.
    let gone = page(9, 9, vec![1, 2]);
    let (_handle, mut events, _link, _voice) = log_in_with(std::slice::from_ref(&gone)).await;
    assert!(matches!(next(&mut events).await, Some(LinkEvent::Msg(m)) if m == gone));

    let bans = ServerMsg::Bans(vec![
        ban(v4, "Ann"),
        ban(howl_proto::BanTarget::User(me), "Ann"),
    ]);
    let (_handle, mut events, _link, _voice) = log_in_with(std::slice::from_ref(&bans)).await;
    assert!(matches!(next(&mut events).await, Some(LinkEvent::Msg(m)) if m == bans));

    // A valid member list passes validation.
    let valid_members = ServerMsg::Members(vec![howl_proto::MemberInfo {
        id: UserId([8; 32]),
        name: "Bob".into(),
        color: howl_proto::Color::default(),
        admin: true,
        seen: 42,
        silenced: false,
    }]);
    let (_handle, mut events, _link, _voice) =
        log_in_with(std::slice::from_ref(&valid_members)).await;
    assert!(matches!(next(&mut events).await, Some(LinkEvent::Msg(m)) if m == valid_members));
    // One the operator granted has no version until its runner connects.
    let extensions =
        ServerMsg::Extensions(vec![extension(5, "Dice", "1.0"), extension(6, "Echo", "")]);
    let (_handle, mut events, _link, _voice) = log_in_with(std::slice::from_ref(&extensions)).await;
    assert!(matches!(next(&mut events).await, Some(LinkEvent::Msg(m)) if m == extensions));

    // The Welcome lists this user once, everyone in a channel with a
    // valid name, and a valid server name.
    let badly_named = howl_proto::User {
        name: " bad".into(),
        ..stranger(1)
    };
    for (channels, users) in [
        (&[][..], vec![me_user()]),
        (&["Lobby"], vec![me_user(), stranger(2)]),
        (&["Lobby"], vec![stranger(1)]),
        (&["Lobby"], vec![me_user(), me_user()]),
        (&["Lobby"], vec![me_user(), badly_named]),
    ] {
        let (_handle, mut events, _link, _voice) = log_in(channels, users, &[]).await;
        assert!(matches!(next(&mut events).await, Some(LinkEvent::Lost(_))));
    }
    let (_handle, mut events, _link, _voice) = log_in_server(
        &["Lobby"],
        vec![me_user()],
        ServerInfo {
            name: Some(" bad".into()),
            ..ServerInfo::default()
        },
        &[],
    )
    .await;
    assert!(matches!(
        next(&mut events).await,
        Some(LinkEvent::Lost(Failure::Protocol))
    ));
}

fn nameless() -> Game {
    Game {
        app: 570,
        name: String::new(),
        name_zh: None,
        icon: None,
        wide: None,
    }
}

/// A Welcome too large for one message comes in parts; the link passes
/// on one Welcome of every user online.
#[tokio::test]
async fn a_split_welcome_reaches_the_core_whole() {
    let long = "\u{1F600}".repeat(howl_proto::MAX_NAME_CHARS - 3);
    let other = |n: u8| howl_proto::User {
        id: UserId([n; 32]),
        name: format!("{long}{n}"),
        voice: VoiceId(n.into()),
        avatar: Some(howl_proto::Hash([n; 32])),
        ..me_user()
    };
    let others = (1..howl_proto::MAX_ONLINE).map(|n| other(n as u8));
    let users: Vec<_> = std::iter::once(me_user()).chain(others).collect();
    let channels: Vec<_> = (1..=howl_proto::MAX_KEPT_CHANNELS as u32)
        .map(|id| ChannelInfo::new(ChannelId(id), format!("{long}{id}")))
        .collect();
    let server = ServerInfo {
        channels,
        ..ServerInfo::default()
    };
    let parts = ServerMsg::welcome(
        users.clone(),
        server.clone(),
        VoiceSetup::generate(VoiceId(1)),
        1,
    );
    assert!(parts.len() > 1, "the test needs a split Welcome");
    let (_handle, mut events, _link, _voice) = log_in_server(&[], users.clone(), server, &[]).await;
    let Some(LinkEvent::Welcome { users: got, .. }) = next(&mut events).await else {
        panic!("no Welcome")
    };
    assert_eq!(got, users);
}

/// A message of a later revision, which no server should send, costs
/// that message and keeps the link.
#[tokio::test]
async fn an_unknown_message_is_dropped_and_the_link_stays() {
    let (_handle, mut events, mut link, _voice) = log_in_with(&[]).await;
    // Variant 200 of `ServerMsg`, which has far fewer.
    link.send(&200u32).await.unwrap();
    let after = ServerMsg::Left(UserId([1; 32]));
    link.send(&after).await.unwrap();
    assert!(matches!(next(&mut events).await, Some(LinkEvent::Msg(m)) if m == after));
}

/// A page of `channel` before `before`, of messages numbered `seqs`.
fn page(channel: u32, before: u64, seqs: Vec<u64>) -> ServerMsg {
    ServerMsg::Page {
        events: Vec::new(),
        channel: ChannelId(channel),
        before,
        chats: (seqs.into_iter())
            .map(|seq| howl_proto::Chat {
                seq,
                ..pictured(10, 10)
            })
            .collect(),
        start: false,
    }
}

/// A lane to `peer` at `candidates` addresses; the protocol allows 8, and
/// none to oneself.
fn lane(peer: UserId, candidates: u16) -> ServerMsg {
    ServerMsg::Lane {
        lane: howl_proto::LaneSetup::generate(howl_proto::LaneId(5), howl_proto::WIRE_REV),
        peer,
        role: howl_proto::Role::Watcher,
        candidates: (0..candidates)
            .map(|p| howl_proto::Candidate {
                at: ([10, 0, 0, 1], p).into(),
                reach: howl_proto::Reach::Lan,
            })
            .collect(),
    }
}

/// A Pong answers the oldest ping unanswered. One that comes after the next
/// ping went out reports the wait since the first, the next Pong the wait
/// since the second, and one more reports nothing.
#[tokio::test(start_paused = true)]
async fn a_late_pong_reports_the_whole_wait() {
    held(async {
        let (_handle, mut events, mut link, _voice) = connect_to_test_server().await;
        advance(PING_INTERVAL).await;
        assert_eq!(link.recv::<ClientMsg>().await.unwrap(), ClientMsg::Ping);
        advance(Duration::from_millis(50)).await;
        link.send(&ServerMsg::Pong).await.unwrap();
        let Some(LinkEvent::Rtt(rtt)) = next(&mut events).await else {
            panic!("no round trip")
        };
        assert_eq!(rtt, PING_INTERVAL + Duration::from_millis(50));
        link.send(&ServerMsg::Pong).await.unwrap();
        let Some(LinkEvent::Rtt(rtt)) = next(&mut events).await else {
            panic!("no round trip")
        };
        assert_eq!(rtt, Duration::from_millis(50));
        link.send(&ServerMsg::Pong).await.unwrap();
        let stranger = UserId([1; 32]);
        link.send(&ServerMsg::Left(stranger)).await.unwrap();
        let after = next(&mut events).await;
        assert!(
            matches!(after, Some(LinkEvent::Msg(ServerMsg::Left(_)))),
            "{after:?}"
        );
    })
    .await;
}

/// A server that takes the connection and then says nothing loses the
/// link after 10 s, so the core retries.
#[tokio::test(start_paused = true)]
async fn a_login_that_gets_no_answer_times_out() {
    held(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dial = Dial {
            channel: None,
            recalled: 0,
            addr: listener.local_addr().unwrap().to_string(),
            me: me(),
            server: *Keypair::generate().public(),
            name: "Ann".into(),
            avatar: None,
            invite: None,
            off: false,
        };
        let (tx, mut events) = mpsc::unbounded_channel();
        let _handle = Handle::spawn(dial, ServerKey([0; 32]), 0, tx, Arc::new(()));
        let (_silent, _) = listener.accept().await.unwrap();
        settle().await;
        advance(Duration::from_secs(10) - TICK).await;
        settle().await;
        assert!(timeout(Duration::ZERO, next(&mut events)).await.is_err());
        advance(TICK).await;
        let end = next(&mut events).await;
        assert!(
            matches!(end, Some(LinkEvent::Lost(Failure::Timeout))),
            "{end:?}"
        );
    })
    .await;
}

/// A server that stops reading loses the link once a write has waited
/// 10 s, though the link's other timers cannot run meanwhile.
#[tokio::test(start_paused = true)]
async fn a_write_the_server_never_takes_times_out() {
    held(async {
        let (handle, mut events, _link, _voice) = log_in_with(&[]).await;
        let text = "x".repeat(howl_proto::MAX_CHAT_CHARS);
        for _ in 0..4_000 {
            handle.send(ClientMsg::from(Say::new(SayId::generate(), text.clone())));
        }
        for _ in 0..1_000 {
            yield_now().await;
        }
        advance(Duration::from_secs(10) - TICK).await;
        settle().await;
        assert!(timeout(Duration::ZERO, next(&mut events)).await.is_err());
        advance(TICK).await;
        let end = next(&mut events).await;
        assert!(
            matches!(end, Some(LinkEvent::Lost(Failure::Timeout))),
            "{end:?}"
        );
    })
    .await;
}

/// The server relays only what comes from the link's IP, so on an IPv6 link
/// the media socket keeps that one, whichever temporary address the system
/// prefers later. On any other link it takes what the route gives, as it
/// does for an address this host lost.
#[tokio::test]
async fn the_media_socket_of_an_ipv6_link_stays_on_the_links_address() {
    let on = |link: IpAddr| {
        let socket = Media::bind(link).unwrap().v6.unwrap();
        socket.local_addr().unwrap().ip()
    };
    let any = IpAddr::from(Ipv6Addr::UNSPECIFIED);
    for link in ["192.168.1.2", "::1", "fdfe:dcba:9876::1", "2001:4860::1"] {
        assert_eq!(on(link.parse().unwrap()), any, "{link}");
    }
    // Vacuous on a host with no IPv6 of its own.
    for own in if_entries().into_iter().filter(|e| e.up && global_v6(e.ip)) {
        assert_eq!(on(own.ip), own.ip);
    }
}

/// Each media socket states its own address: the link's IP for the
/// link's family, the route's for the other, loopback for both on a link
/// from loopback. The server hears them again when the route moves, as a
/// new IPv6 prefix does, and not when nothing moved.
#[tokio::test]
async fn the_server_hears_new_addresses_when_the_route_moves() {
    let mut media = Media::bind(Ipv4Addr::LOCALHOST.into()).unwrap();
    let port = |media: &Media, v6: bool| {
        let socket = if v6 { &media.v6 } else { &media.v4 };
        socket.as_ref().unwrap().local_addr().unwrap().port()
    };
    let ip = |a: &str| a.parse::<IpAddr>().unwrap();
    let at = |media: &Media, a: &str, v6| SocketAddr::new(ip(a), port(media, v6));
    let prefix = std::cell::Cell::new("2408:8000::9");
    let route = |v6: bool| {
        Some(Route {
            ip: ip(if v6 { prefix.get() } else { "10.0.0.9" }),
            iface: None,
        })
    };
    let link = ip("192.168.1.2");
    let both = |media: &Media, v6: &str| vec![at(media, "192.168.1.2", false), at(media, v6, true)];
    assert_eq!(media.own(link, route), both(&media, "2408:8000::9"));
    assert_eq!(
        media.own(ip("2408:1::5"), route),
        [at(&media, "10.0.0.9", false), at(&media, "2408:1::5", true)],
        "a link on IPv6"
    );
    assert_eq!(
        media.own(ip("::ffff:127.0.0.1"), |_| None),
        [at(&media, "127.0.0.1", false), at(&media, "::1", true)],
        "a link from loopback"
    );

    let t = Instant::now();
    let server = SocketAddr::from(([192, 0, 2, 1], 7878));
    let mut gather = Gather::new(server, media.own(link, route), t);
    assert_eq!(gather.claims(), Some(both(&media, "2408:8000::9")));
    gather.due(gather.deadline(), media.own(link, route));
    assert_eq!(gather.claims(), None, "nothing moved");
    prefix.set("2408:8001::9");
    gather.due(gather.deadline(), media.own(link, route));
    assert_eq!(
        gather.claims(),
        Some(both(&media, "2408:8001::9")),
        "a new prefix"
    );
}

#[tokio::test]
async fn media_own_skips_tun_benchmarking_v4_and_non_global_v6() {
    let mut media = Media::bind(Ipv4Addr::LOCALHOST.into()).unwrap();
    let port = |media: &Media, v6: bool| {
        let socket = if v6 { &media.v6 } else { &media.v4 };
        socket.as_ref().unwrap().local_addr().unwrap().port()
    };
    let ip = |a: &str| a.parse::<IpAddr>().unwrap();
    let at = |media: &Media, a: &str, v6| SocketAddr::new(ip(a), port(media, v6));

    // Behind a Surge-like TUN: link is 198.18.0.1, route(true) returns ULA fdfe::1
    // -> benchmarking v4 and non-global v6 are both skipped; route(false) provides physical LAN v4.
    let tun_route = |v6: bool| {
        Some(Route {
            ip: ip(if v6 {
                "fdfe:dcba:9876::1"
            } else {
                "192.168.1.2"
            }),
            iface: None,
        })
    };
    assert_eq!(
        media.own(ip("198.18.0.1"), tun_route),
        vec![at(&media, "192.168.1.2", false)]
    );

    // Non-global link-local IPv6 route is also ignored.
    let ll_route = |v6: bool| {
        Some(Route {
            ip: ip(if v6 { "fe80::1" } else { "198.18.0.2" }),
            iface: None,
        })
    };
    assert_eq!(media.own(ip("198.18.0.1"), ll_route), vec![]);

    // ULA IPv6 link upgrades to real global IPv6 from route(true) when available,
    // and retains ULA link when no global IPv6 exists.
    let global_v6_route = |v6: bool| {
        Some(Route {
            ip: ip(if v6 { "2408:8000::5" } else { "192.168.1.2" }),
            iface: None,
        })
    };
    assert_eq!(
        media.own(ip("fdfe:dcba:9876::1"), global_v6_route),
        vec![
            at(&media, "192.168.1.2", false),
            at(&media, "2408:8000::5", true)
        ]
    );
    assert_eq!(
        media.own(ip("fdfe:dcba:9876::1"), |_| None),
        vec![at(&media, "fdfe:dcba:9876::1", true)]
    );
}

#[test]
fn interface_selection_prefers_link_and_non_p2p_and_skips_tun() {
    let ip = |a: &str| a.parse::<IpAddr>().unwrap();
    let v6 = |a: &str| a.parse::<Ipv6Addr>().unwrap();
    let v4 = |a: &str| a.parse::<Ipv4Addr>().unwrap();
    let nz = |n: u32| NonZeroU32::new(n);

    let entries = vec![
        // Loopback
        IfEntry {
            ip: ip("::1"),
            index: nz(1),
            up: true,
            loopback: true,
            p2p: false,
        },
        IfEntry {
            ip: ip("127.0.0.1"),
            index: nz(1),
            up: true,
            loopback: true,
            p2p: false,
        },
        // TUN interface with 198.18.0.1 and fdfe::1
        IfEntry {
            ip: ip("198.18.0.1"),
            index: nz(2),
            up: true,
            loopback: false,
            p2p: true,
        },
        IfEntry {
            ip: ip("fdfe:dcba:9876::1"),
            index: nz(2),
            up: true,
            loopback: false,
            p2p: true,
        },
        // Down interface
        IfEntry {
            ip: ip("2408:1111::1"),
            index: nz(3),
            up: false,
            loopback: false,
            p2p: false,
        },
        // Cellular p2p with global IPv6 (lower index than Wi-Fi)
        IfEntry {
            ip: ip("240e:c000::1"),
            index: nz(4),
            up: true,
            loopback: false,
            p2p: true,
        },
        // Documentation / link-local on Wi-Fi
        IfEntry {
            ip: ip("2001:db8::1"),
            index: nz(5),
            up: true,
            loopback: false,
            p2p: false,
        },
        IfEntry {
            ip: ip("fe80::1"),
            index: nz(5),
            up: true,
            loopback: false,
            p2p: false,
        },
        // Global IPv6 on Wi-Fi (two addresses on same interface -> deduplicated)
        IfEntry {
            ip: ip("2408:a000::1"),
            index: nz(5),
            up: true,
            loopback: false,
            p2p: false,
        },
        IfEntry {
            ip: ip("2408:a000::2"),
            index: nz(5),
            up: true,
            loopback: false,
            p2p: false,
        },
        IfEntry {
            ip: ip("192.168.1.2"),
            index: nz(5),
            up: true,
            loopback: false,
            p2p: false,
        },
        // Secondary Ethernet
        IfEntry {
            ip: ip("2408:e000::1"),
            index: nz(6),
            up: true,
            loopback: false,
            p2p: false,
        },
        IfEntry {
            ip: ip("10.0.0.2"),
            index: nz(6),
            up: true,
            loopback: false,
            p2p: false,
        },
    ];

    // When link is TUN (198.18.0.1), neither Wi-Fi nor Ethernet owns link, so non-p2p comes first
    // sorted by index (5 before 6), and p2p cellular (4) comes last.
    assert_eq!(
        v6_ifaces(&entries, ip("198.18.0.1")),
        vec![
            (nz(5).unwrap(), v6("2408:a000::1")),
            (nz(6).unwrap(), v6("2408:e000::1")),
            (nz(4).unwrap(), v6("240e:c000::1")),
        ]
    );
    // When link matches Ethernet (10.0.0.2), Ethernet (6) comes first.
    assert_eq!(
        v6_ifaces(&entries, ip("10.0.0.2")),
        vec![
            (nz(6).unwrap(), v6("2408:e000::1")),
            (nz(5).unwrap(), v6("2408:a000::1")),
            (nz(4).unwrap(), v6("240e:c000::1")),
        ]
    );
    // v4_fallback skips 198.18.0.1 and loopback and prefers non-p2p lowest index (Wi-Fi 5).
    assert_eq!(v4_fallback(&entries), Some(v4("192.168.1.2")));
}
