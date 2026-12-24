use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use snow::{HandshakeState, TransportState};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use x25519_dalek::StaticSecret;

use crate::key::{Keypair, PublicKey};
use crate::rev::{Hello, MAX_HELLO, OutOfWindow, negotiate};
use crate::wire::{self, Wire, WireError};

const PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
/// Frozen: every build from 0.1.0 on completes the handshake with every
/// other, so that the hellos inside it tell a peer which side is too old.
const PROLOGUE: &[u8] = b"howl";
/// The Noise limit for one message, and so for one frame.
const MAX_FRAME: usize = 65535;
const TAG: usize = 16;
/// The largest plaintext one message can carry.
pub(crate) const MAX_MESSAGE: usize = MAX_FRAME - TAG;

/// Whether `msg` fits one message at every revision of the window that has
/// it, this build's among them.
#[cfg(test)]
pub(crate) fn fits<T: Wire>(msg: &T) -> bool {
    assert!(msg.holds(crate::rev::WIRE_REV));
    (crate::rev::MIN_PEER_REV..=crate::rev::WIRE_REV)
        .filter(|rev| msg.holds(*rev))
        .all(|rev| wire::to_vec(msg, rev).unwrap().len() <= MAX_MESSAGE)
}
/// The largest XX message: e, encrypted s, and a hello with its tag. A
/// peer that has not finished the handshake may send no longer frame.
const MAX_HANDSHAKE: usize = 32 + 48 + MAX_HELLO + TAG;

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("noise: {0}")]
    Noise(#[from] snow::Error),
    #[error("bad message: {0}")]
    Decode(WireError),
    /// A message of a variant this build does not know. The link stays:
    /// the receiver drops the frame and reads on.
    #[error("unknown message: {0}")]
    Unknown(WireError),
    #[error("the peer closed the link")]
    Closed,
    #[error("the server key is not the expected key")]
    WrongServerKey,
    #[error("the peer's key is a low-order point")]
    WeakKey,
    #[error("message too large")]
    TooLarge,
    #[error("the peer sent no hello this build reads")]
    NoHello,
    #[error("outside the peer's revision window: {0:?}")]
    Window(OutOfWindow),
}

/// An encrypted, framed, two-way message link.
pub struct Link<S> {
    framed: Framed<S, LengthDelimitedCodec>,
    noise: TransportState,
    buf: Vec<u8>,
    rev: u16,
    peer: Hello,
}

/// Runs the initiator side of Noise XX and checks the server's key.
pub async fn connect<S>(stream: S, me: &Keypair, server: &PublicKey) -> Result<Link<S>, LinkError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    connect_as(stream, me, server, Hello::ours()).await
}

/// As `connect`, with `ours` as this side's hello: a build of another
/// revision, as a test plays one.
pub async fn connect_as<S>(
    stream: S,
    me: &Keypair,
    server: &PublicKey,
    ours: Hello,
) -> Result<Link<S>, LinkError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut hs = builder(me)?.build_initiator()?;
    let mut framed = Framed::new(stream, codec(MAX_HANDSHAKE));
    let mut buf = vec![0u8; MAX_HANDSHAKE];
    write_handshake(&mut hs, &mut framed, &mut buf, &[]).await?;
    let payload = read_handshake(&mut hs, &mut framed, &mut buf).await?;
    if hs.get_remote_static() != Some(server.as_slice()) {
        return Err(LinkError::WrongServerKey);
    }
    let peer = Hello::decode(&payload).ok_or(LinkError::NoHello)?;
    // Sent even when one side is too old, so the server's log names this
    // build's version.
    write_handshake(&mut hs, &mut framed, &mut buf, &ours.encode()).await?;
    let rev = negotiate(&ours, peer).map_err(LinkError::Window)?;
    Ok(Link::new(framed, hs.into_transport_mode()?, rev, peer))
}

/// Runs the first two messages of Noise XX and returns the server's key,
/// which the server proved it holds. The handshake stops there, so the
/// server never learns this device's key.
pub async fn server_key<S>(stream: S) -> Result<PublicKey, LinkError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let me = Keypair::generate();
    let mut hs = builder(&me)?.build_initiator()?;
    let mut framed = Framed::new(stream, codec(MAX_HANDSHAKE));
    let mut buf = vec![0u8; MAX_HANDSHAKE];
    write_handshake(&mut hs, &mut framed, &mut buf, &[]).await?;
    read_handshake(&mut hs, &mut framed, &mut buf).await?;
    let server: PublicKey = hs
        .get_remote_static()
        .and_then(|key| key.try_into().ok())
        .ok_or(LinkError::Closed)?;
    // A low-order key would make every later handshake with it readable
    // to anyone, so it is never one to trust.
    if is_low_order(&me, &server) {
        return Err(LinkError::WeakKey);
    }
    Ok(server)
}

/// Runs the responder side of Noise XX and returns the client's key. A
/// client outside the window gets no link, and the error holds its hello.
pub async fn accept<S>(stream: S, me: &Keypair) -> Result<(Link<S>, PublicKey), LinkError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    accept_as(stream, me, Hello::ours()).await
}

/// As `accept`, with `ours` as this side's hello: a build of another
/// revision, as a test plays one.
pub async fn accept_as<S>(
    stream: S,
    me: &Keypair,
    ours: Hello,
) -> Result<(Link<S>, PublicKey), LinkError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut hs = builder(me)?.build_responder()?;
    let mut framed = Framed::new(stream, codec(MAX_HANDSHAKE));
    let mut buf = vec![0u8; MAX_HANDSHAKE];
    read_handshake(&mut hs, &mut framed, &mut buf).await?;
    write_handshake(&mut hs, &mut framed, &mut buf, &ours.encode()).await?;
    let payload = read_handshake(&mut hs, &mut framed, &mut buf).await?;
    let peer: PublicKey = hs
        .get_remote_static()
        .and_then(|key| key.try_into().ok())
        .ok_or(LinkError::Closed)?;
    // snow accepts low-order points. With one as the static key, the DH
    // result does not depend on any private key, so anyone could log in as
    // that identity.
    if is_low_order(me, &peer) {
        return Err(LinkError::WeakKey);
    }
    let hello = Hello::decode(&payload).ok_or(LinkError::NoHello)?;
    let rev = negotiate(&ours, hello).map_err(LinkError::Window)?;
    let link = Link::new(framed, hs.into_transport_mode()?, rev, hello);
    Ok((link, peer))
}

impl<S: AsyncRead + AsyncWrite + Unpin> Link<S> {
    fn new(
        mut framed: Framed<S, LengthDelimitedCodec>,
        noise: TransportState,
        rev: u16,
        peer: Hello,
    ) -> Self {
        framed.codec_mut().set_max_frame_length(MAX_FRAME);
        Self {
            framed,
            noise,
            buf: vec![0u8; MAX_FRAME],
            rev,
            peer,
        }
    }

    /// The session revision: every message on this link has its layout.
    pub fn rev(&self) -> u16 {
        self.rev
    }

    /// The peer's hello, with its version for the UI and the logs.
    pub fn peer(&self) -> &Hello {
        &self.peer
    }

    /// Lays out `msg` at the session revision. One that the revision lacks
    /// is this side's bug: a debug build panics, so that a test finds it.
    /// In a release it costs that message, as an unknown one costs its
    /// reader, and not the link. The sender does not learn of it, so one
    /// that waits for an answer checks the revision first.
    pub async fn send<T: Wire>(&mut self, msg: &T) -> Result<(), LinkError> {
        let plain = match wire::to_vec(msg, self.rev) {
            Ok(plain) => plain,
            Err(e) => {
                debug_assert!(false, "{e}");
                crate::log(format_args!("howl: did not send a message: {e}"));
                return Ok(());
            }
        };
        if plain.len() > MAX_MESSAGE {
            return Err(LinkError::TooLarge);
        }
        let n = self.noise.write_message(&plain, &mut self.buf)?;
        self.framed
            .send(Bytes::copy_from_slice(&self.buf[..n]))
            .await?;
        Ok(())
    }

    /// Cancel-safe: a dropped call loses no data, so it can sit in `select!`.
    /// Rejects frames with trailing bytes after the decoded value.
    pub async fn recv<T: Wire>(&mut self) -> Result<T, LinkError> {
        let frame = next_frame(&mut self.framed).await?;
        let n = self.noise.read_message(&frame, &mut self.buf)?;
        wire::from_slice(&self.buf[..n], self.rev).map_err(|e| match e {
            WireError::UnknownVariant { .. } => LinkError::Unknown(e),
            e => LinkError::Decode(e),
        })
    }
}

fn builder(me: &Keypair) -> Result<snow::Builder<'_>, snow::Error> {
    snow::Builder::new(PARAMS.parse()?)
        .local_private_key(me.private())?
        .prologue(PROLOGUE)
}

fn codec(max_frame: usize) -> LengthDelimitedCodec {
    LengthDelimitedCodec::builder()
        .length_field_length(2)
        .max_frame_length(max_frame)
        .new_codec()
}

async fn next_frame<S>(framed: &mut Framed<S, LengthDelimitedCodec>) -> Result<Bytes, LinkError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    Ok(framed.next().await.ok_or(LinkError::Closed)??.freeze())
}

async fn write_handshake<S>(
    hs: &mut HandshakeState,
    framed: &mut Framed<S, LengthDelimitedCodec>,
    buf: &mut [u8],
    payload: &[u8],
) -> Result<(), LinkError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let n = hs.write_message(payload, buf)?;
    framed.send(Bytes::copy_from_slice(&buf[..n])).await?;
    Ok(())
}

async fn read_handshake<S>(
    hs: &mut HandshakeState,
    framed: &mut Framed<S, LengthDelimitedCodec>,
    buf: &mut [u8],
) -> Result<Vec<u8>, LinkError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let frame = next_frame(framed).await?;
    let n = hs.read_message(&frame, buf)?;
    Ok(buf[..n].to_vec())
}

/// Clamped X25519 scalars are multiples of the cofactor 8, so the DH result
/// with a low-order point is all zeros, whatever our key is.
fn is_low_order(me: &Keypair, peer: &PublicKey) -> bool {
    !StaticSecret::from(*me.private())
        .diffie_hellman(&x25519_dalek::PublicKey::from(*peer))
        .was_contributory()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rev::{Version, WIRE_REV};
    use crate::{Denied, ServerMsg};

    #[test]
    fn low_order_points_are_found() {
        let me = Keypair::generate();
        let mut one = [0u8; 32];
        one[0] = 1;
        assert!(is_low_order(&me, &[0; 32]));
        assert!(is_low_order(&me, &one));
        assert!(!is_low_order(&me, Keypair::generate().public()));
    }

    #[tokio::test]
    async fn handshake_and_messages() {
        let (a, b) = tokio::io::duplex(1 << 16);
        let server = Keypair::generate();
        let client = Keypair::generate();
        let server_public = *server.public();
        let accepting = tokio::spawn(async move { accept(b, &server).await });
        let mut c = connect(a, &client, &server_public).await.unwrap();
        let (mut s, peer) = accepting.await.unwrap().unwrap();
        assert_eq!(peer, *client.public());
        c.send(&"hello".to_string()).await.unwrap();
        assert_eq!(s.recv::<String>().await.unwrap(), "hello");
        s.send(&vec![7u8; 1000]).await.unwrap();
        assert_eq!(c.recv::<Vec<u8>>().await.unwrap(), vec![7u8; 1000]);
        assert!(matches!(
            c.send(&vec![0u8; MAX_FRAME]).await,
            Err(LinkError::TooLarge)
        ));
    }

    /// Every build from 0.1.0 on must finish the handshake with every other.
    #[test]
    fn the_prologue_is_frozen() {
        assert_eq!(PROLOGUE, b"howl");
    }

    fn hello(rev: u16, min_rev: u16) -> Hello {
        let version = |minor| Version {
            major: 0,
            minor,
            patch: 0,
        };
        Hello {
            rev,
            min_rev,
            version: version(rev + 1),
            min_version: version(min_rev + 1),
        }
    }

    async fn pair(
        client: Hello,
        server: Hello,
    ) -> (Result<u16, LinkError>, Result<u16, LinkError>) {
        let (a, b) = tokio::io::duplex(1 << 16);
        let key = Keypair::generate();
        let public = *key.public();
        let accepting =
            tokio::spawn(async move { accept_as(b, &key, server).await.map(|(l, _)| l.rev()) });
        let c = connect_as(a, &Keypair::generate(), &public, client)
            .await
            .map(|l| l.rev());
        (c, accepting.await.unwrap())
    }

    #[tokio::test]
    async fn a_session_speaks_the_older_revision() {
        let (c, s) = pair(hello(3, 1), hello(2, 1)).await;
        assert_eq!((c.unwrap(), s.unwrap()), (2, 2));
        let (c, s) = pair(hello(2, 1), hello(3, 2)).await;
        assert_eq!((c.unwrap(), s.unwrap()), (2, 2));
    }

    #[tokio::test]
    #[cfg_attr(debug_assertions, should_panic(expected = "not on the wire"))]
    async fn a_message_the_session_lacks_costs_no_link() {
        let (a, b) = tokio::io::duplex(1 << 16);
        let key = Keypair::generate();
        let public = *key.public();
        let accepting = tokio::spawn(async move { accept(b, &key).await });
        let me = Keypair::generate();
        let mut old = connect_as(a, &me, &public, hello(2, 1)).await.unwrap();
        let (mut new, _) = accepting.await.unwrap().unwrap();
        new.send(&ServerMsg::Denied(Denied::Busy)).await.unwrap();
        new.send(&ServerMsg::Pong).await.unwrap();
        let heard = old.recv::<ServerMsg>().await.unwrap();
        assert_eq!(heard, ServerMsg::Pong);
    }

    #[tokio::test]
    async fn each_side_learns_which_side_is_too_old() {
        let (c, s) = pair(hello(1, 1), hello(4, 2)).await;
        let Err(LinkError::Window(OutOfWindow::WeAreTooOld { peer })) = c else {
            panic!("{c:?}")
        };
        assert_eq!(
            (peer.version.to_string(), peer.min_version.to_string()),
            ("0.5.0".into(), "0.3.0".into())
        );
        let Err(LinkError::Window(OutOfWindow::PeerTooOld { peer })) = s else {
            panic!("{s:?}")
        };
        assert_eq!(
            peer.version.to_string(),
            "0.2.0",
            "the server hears the client"
        );
        let (c, s) = pair(hello(4, 3), hello(2, 1)).await;
        let Err(LinkError::Window(OutOfWindow::PeerTooOld { peer })) = c else {
            panic!("{c:?}")
        };
        assert_eq!(peer.version.to_string(), "0.3.0");
        assert!(matches!(
            s,
            Err(LinkError::Window(OutOfWindow::WeAreTooOld { .. }))
        ));
    }

    /// A later build appends fields to its hello; this one reads the start.
    #[tokio::test]
    async fn a_longer_hello_from_a_later_build_is_read() {
        let (a, b) = tokio::io::duplex(1 << 16);
        let key = Keypair::generate();
        let public = *key.public();
        let accepting = tokio::spawn(async move { accept(b, &key).await.map(|(l, _)| l.rev()) });
        let me = Keypair::generate();
        let mut hs = builder(&me).unwrap().build_initiator().unwrap();
        let mut framed = Framed::new(a, codec(MAX_HANDSHAKE));
        let mut buf = vec![0u8; MAX_HANDSHAKE];
        write_handshake(&mut hs, &mut framed, &mut buf, &[])
            .await
            .unwrap();
        let payload = read_handshake(&mut hs, &mut framed, &mut buf)
            .await
            .unwrap();
        assert_eq!(hs.get_remote_static(), Some(public.as_slice()));
        assert_eq!(Hello::decode(&payload), Some(Hello::ours()));
        let mut later = Hello::ours().encode();
        later.resize(MAX_HELLO, 0xff);
        write_handshake(&mut hs, &mut framed, &mut buf, &later)
            .await
            .unwrap();
        assert_eq!(accepting.await.unwrap().unwrap(), WIRE_REV);
    }

    #[tokio::test]
    async fn a_peer_with_no_hello_gets_no_link() {
        let (a, b) = tokio::io::duplex(1 << 16);
        let key = Keypair::generate();
        let accepting = tokio::spawn(async move { accept(b, &key).await.map(|_| ()) });
        let me = Keypair::generate();
        let mut hs = builder(&me).unwrap().build_initiator().unwrap();
        let mut framed = Framed::new(a, codec(MAX_HANDSHAKE));
        let mut buf = vec![0u8; MAX_HANDSHAKE];
        write_handshake(&mut hs, &mut framed, &mut buf, &[])
            .await
            .unwrap();
        read_handshake(&mut hs, &mut framed, &mut buf)
            .await
            .unwrap();
        write_handshake(&mut hs, &mut framed, &mut buf, &[])
            .await
            .unwrap();
        assert!(matches!(accepting.await.unwrap(), Err(LinkError::NoHello)));
    }

    #[tokio::test]
    async fn wrong_server_key_is_refused() {
        let (a, b) = tokio::io::duplex(1 << 16);
        let server = Keypair::generate();
        tokio::spawn(async move { accept(b, &server).await });
        let other = *Keypair::generate().public();
        let result = connect(a, &Keypair::generate(), &other).await;
        assert!(matches!(result, Err(LinkError::WrongServerKey)));
    }

    #[tokio::test]
    async fn the_server_key_is_learned_without_the_clients() {
        let (a, b) = tokio::io::duplex(1 << 16);
        let server = Keypair::generate();
        let public = *server.public();
        let accepting = tokio::spawn(async move { accept(b, &server).await.map(|_| ()) });
        assert_eq!(server_key(a).await.unwrap(), public);
        assert!(accepting.await.unwrap().is_err(), "no session follows");
    }

    #[tokio::test]
    async fn trailing_bytes_after_a_message_fail_decode() {
        let (a, b) = tokio::io::duplex(1 << 16);
        let server = Keypair::generate();
        let client = Keypair::generate();
        let server_public = *server.public();
        let accepting = tokio::spawn(async move { accept(b, &server).await });
        let mut c = connect(a, &client, &server_public).await.unwrap();
        let (mut s, _) = accepting.await.unwrap().unwrap();
        // Open::Session (variant 0 + payload) must not decode as ClientMsg::Ping (variant 0).
        c.send(&crate::Open::Session {
            name: "Ann".into(),
            avatar: None,
            invite: None,
            off: false,
            channel: None,
            recalled: 0,
        })
        .await
        .unwrap();
        assert!(matches!(
            s.recv::<crate::ClientMsg>().await,
            Err(LinkError::Decode(_))
        ));
    }
}
