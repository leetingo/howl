//! The keys of one end of a lane, and the handshake that gives the two
//! ends keys the server lacks.
//!
//! The path keys come from the server (`LaneSetup`), as its relay reads the
//! path packets. The content keys come from a Noise KK handshake: a
//! `UserId` is a user's static key, so each end knows the other's before
//! the first message, and the server, which passes the two messages on,
//! holds neither private key. The watcher starts, in its `Watch`. The
//! sharer makes a new ephemeral key for each lane, so a first message sent
//! again gives other keys, and no key seals two datagrams of one number.
//!
//! The server still says who shares and who watches. An end is only as
//! sure of the person at the other end as it is of their `UserId`.

use snow::HandshakeState;

use crate::key::{Keypair, ServerKey};
use crate::lane::{LaneHello, LaneSetup, Layer, Packet};
use crate::msg::{ShareId, UserId};
use crate::rev::gate;
use crate::voice::{Cipher, Window, plain_of};

/// The first revision whose two ends seal a lane's content with keys of
/// their own. Below it the server's path keys seal all, and the server can
/// read and change the share. `LaneSetup::rev` is the server's word: until
/// `MIN_PEER_REV` reaches this, a server can name an older one and have a
/// lane go the old way.
pub const E2E_REV: u16 = gate(11);

const PARAMS: &str = "Noise_KK_25519_ChaChaPoly_BLAKE2s";
/// Another number for each change of what the two ends do with the keys.
const LABEL: &[u8] = b"howl lane 1";

/// What the two ends of a lane must agree on: a handshake between other
/// users, on another server or for another share fails.
pub struct LaneEnds<'a> {
    pub me: &'a Keypair,
    pub peer: UserId,
    pub server: ServerKey,
    pub share: ShareId,
}

impl LaneEnds<'_> {
    fn noise(&self, initiator: bool) -> HandshakeState {
        let share = self.share.0.to_be_bytes();
        let prologue = [LABEL, &self.server.0, &share].concat();
        let build = || {
            let noise = snow::Builder::new(PARAMS.parse()?)
                .local_private_key(self.me.private())?
                .remote_public_key(&self.peer.0)?
                .prologue(&prologue)?;
            match initiator {
                true => noise.build_initiator(),
                false => noise.build_responder(),
            }
        };
        build().expect("snow has the pattern, and each key its length")
    }
}

fn write(noise: &mut HandshakeState) -> LaneHello {
    let mut hello = [0; 48];
    let n = (noise.write_message(&[], &mut hello)).expect("each message is due, and fits");
    assert_eq!(n, hello.len(), "an ephemeral key and a tag");
    LaneHello(hello)
}

/// Whether the other end wrote `hello`, as an answer to all before it.
fn read(noise: &mut HandshakeState, hello: &LaneHello) -> bool {
    noise.read_message(&hello.0, &mut []).is_ok()
}

/// The watcher's side of a handshake, from its `Watch` on.
pub struct LaneAsk(Box<HandshakeState>);

impl LaneAsk {
    /// Also the message for the `Watch`.
    pub fn new(ends: &LaneEnds) -> (Self, LaneHello) {
        let mut noise = Box::new(ends.noise(true));
        let hello = write(&mut noise);
        (Self(noise), hello)
    }
}

/// What one end seals with, and what it opens with.
struct Pair {
    out: Cipher,
    from: Cipher,
}

impl Pair {
    fn of_sharer(s2w: &[u8; 32], w2s: &[u8; 32]) -> Self {
        Self {
            out: Cipher::new(s2w),
            from: Cipher::new(w2s),
        }
    }

    fn of_watcher(s2w: &[u8; 32], w2s: &[u8; 32]) -> Self {
        Self {
            out: Cipher::new(w2s),
            from: Cipher::new(s2w),
        }
    }
}

enum Content {
    /// An end is older than `E2E_REV`: the path keys seal it.
    Path,
    /// The watcher's, until the sharer answers.
    Asked(Box<HandshakeState>),
    Own(Pair),
}

/// All that one end of a lane seals and opens with. Both layers share the
/// sequence numbers of a direction, as a `Feedback` and a `Nack` name
/// datagrams by them.
pub struct LaneKeys {
    id: u32,
    next: u64,
    window: Window,
    path: Pair,
    content: Content,
    /// The other end can open content: it showed that it holds the content
    /// keys, or the path keys seal it.
    ready: bool,
}

impl LaneKeys {
    fn new(setup: &LaneSetup, path: Pair, content: Content) -> Self {
        Self {
            id: setup.id.0,
            next: 0,
            window: Window::new(),
            path,
            ready: matches!(content, Content::Path),
            content,
        }
    }

    /// The sharer's keys and, from `E2E_REV` on, its answer to the
    /// watcher's `hello`. `None` when that is missing or false: such a lane
    /// must not open, as only the server's keys are left for it.
    pub fn sharer(
        setup: &LaneSetup,
        ends: &LaneEnds,
        hello: Option<&LaneHello>,
    ) -> Option<(Self, Option<LaneHello>)> {
        let path = Pair::of_sharer(&setup.s2w, &setup.w2s);
        if setup.rev < E2E_REV {
            return Some((Self::new(setup, path, Content::Path), None));
        }
        let mut noise = ends.noise(false);
        if !read(&mut noise, hello?) {
            return None;
        }
        let answer = write(&mut noise);
        // Noise gives the initiator's key first: the watcher's.
        let (w2s, s2w) = noise.dangerously_get_raw_split();
        let own = Content::Own(Pair::of_sharer(&s2w, &w2s));
        Some((Self::new(setup, path, own), Some(answer)))
    }

    /// The watcher's keys. From `E2E_REV` on they seal and open no content
    /// until `answered`.
    pub fn watcher(setup: &LaneSetup, ask: LaneAsk) -> Self {
        let path = Pair::of_watcher(&setup.s2w, &setup.w2s);
        let content = match setup.rev < E2E_REV {
            true => Content::Path,
            false => Content::Asked(ask.0),
        };
        Self::new(setup, path, content)
    }

    /// Whether the sharer's answer has yet to come.
    pub fn asked(&self) -> bool {
        matches!(self.content, Content::Asked(_))
    }

    /// Takes the sharer's answer. False for a false one, after which the
    /// lane carries no content, and for one that is not `asked` for.
    pub fn answered(&mut self, hello: &LaneHello) -> bool {
        let Content::Asked(noise) = &mut self.content else {
            return false;
        };
        if !read(noise, hello) {
            return false;
        }
        let (w2s, s2w) = noise.dangerously_get_raw_split();
        self.content = Content::Own(Pair::of_watcher(&s2w, &w2s));
        self.ready = true;
        true
    }

    /// Whether this end may send content: the other end can open it.
    pub fn ready(&self) -> bool {
        self.ready
    }

    /// Replaces the contents of `datagram` with the written packet `plain`,
    /// sealed. False, and nothing to send, for content before `ready`.
    pub fn seal(&mut self, plain: &[u8], datagram: &mut Vec<u8>) -> bool {
        let cipher = match (Layer::of(plain[0]), &self.content) {
            (Layer::Path, _) | (Layer::Content, Content::Path) => &self.path.out,
            (Layer::Content, Content::Own(own)) if self.ready => &own.out,
            (Layer::Content, _) => return false,
        };
        cipher.seal(self.id, self.next, plain, datagram);
        self.next += 1;
        true
    }

    /// Decrypts within `datagram`. `None` for one the other end did not
    /// send, that came before, or whose packet the wrong key sealed: the
    /// server holds the path keys, and must not speak for the other end's
    /// content.
    pub fn open<'a>(&mut self, datagram: &'a mut [u8]) -> Option<Packet<'a>> {
        let seq = self.window.unseen(datagram)?;
        let layer = match &self.content {
            Content::Own(own) if own.from.open(seq, datagram) => Layer::Content,
            _ if self.path.from.open(seq, datagram) => Layer::Path,
            _ => return None,
        };
        let plain = plain_of(datagram);
        let packet = Packet::parse(plain)?;
        if layer != Layer::of(plain[0]) && !matches!(self.content, Content::Path) {
            return None;
        }
        self.window.mark(seq);
        self.ready |= layer == Layer::Content;
        Some(packet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lane::{
        Codec, Feedback, Fragment, LaneId, Nack, Offer, Sound, Via, Want, lane_id, lane_seq,
    };

    const SHARE: ShareId = ShareId(7);

    /// Two users, a server and a lane between them. The sharer first.
    struct Lane {
        users: [Keypair; 2],
        server: ServerKey,
        setup: LaneSetup,
    }

    impl Lane {
        fn new(rev: u16) -> Self {
            Self {
                users: [Keypair::generate(), Keypair::generate()],
                server: ServerKey([5; 32]),
                setup: LaneSetup::generate(LaneId(9), rev),
            }
        }

        /// What user `n` knows of the lane.
        fn ends(&self, n: usize) -> LaneEnds<'_> {
            LaneEnds {
                me: &self.users[n],
                peer: UserId(*self.users[1 - n].public()),
                server: self.server,
                share: SHARE,
            }
        }

        /// The sharer's keys and the watcher's, after the handshake.
        fn keys(&self) -> [LaneKeys; 2] {
            let (ask, hello) = LaneAsk::new(&self.ends(1));
            let (sharer, answer) =
                LaneKeys::sharer(&self.setup, &self.ends(0), Some(&hello)).unwrap();
            let mut watcher = LaneKeys::watcher(&self.setup, ask);
            assert!(answer.is_none_or(|a| watcher.answered(&a)));
            [sharer, watcher]
        }
    }

    fn sealed(keys: &mut LaneKeys, packet: Packet) -> Option<Vec<u8>> {
        let (mut plain, mut datagram) = (Vec::new(), Vec::new());
        packet.write(&mut plain);
        keys.seal(&plain, &mut datagram).then_some(datagram)
    }

    fn opens(keys: &mut LaneKeys, datagram: &[u8], packet: Packet) -> bool {
        keys.open(&mut datagram.to_vec()) == Some(packet)
    }

    const SOUND: Packet = Packet::Sound(Sound {
        frame: 3,
        data: b"opus",
    });

    /// One packet of each type, and whether the server may read it.
    fn packets() -> [(Packet<'static>, bool); 12] {
        let fragment = Fragment {
            frame: 1,
            index: 0,
            count: 1,
            keyframe: true,
            codec: Codec::H264,
            data: b"picture",
        };
        [
            (Packet::Punch(Via::Relay), true),
            (Packet::Answer(Via::Relay), true),
            (Packet::Path(Via::Relay), true),
            (Packet::Upgrade, true),
            (Packet::Fragment(fragment), false),
            (SOUND, false),
            (Packet::Keyframe, false),
            (Packet::Feedback(Feedback::new(0, 1, &[0, 1])), false),
            (Packet::Nack(Nack::new(&[0; 8])), false),
            (Packet::TooSlow, false),
            (
                Packet::Offer(Offer::new(None, None, &[(1920, 1080)])),
                false,
            ),
            (Packet::Want(Want::Auto), false),
        ]
    }

    #[test]
    fn each_end_opens_every_packet_the_other_sealed_and_none_of_its_own() {
        for rev in [E2E_REV - 1, E2E_REV] {
            let [mut sharer, mut watcher] = Lane::new(rev).keys();
            for (n, (packet, _)) in packets().into_iter().enumerate() {
                let up = sealed(&mut watcher, packet).unwrap();
                assert_eq!(
                    (lane_id(&up), lane_seq(&up)),
                    (Some(LaneId(9)), Some(n as u64))
                );
                assert!(!opens(&mut watcher, &up, packet), "its own: {packet:?}");
                assert!(opens(&mut sharer, &up, packet), "{rev}: {packet:?}");
                assert!(!opens(&mut sharer, &up, packet), "a replay: {packet:?}");
                if sharer.ready() {
                    let down = sealed(&mut sharer, packet).unwrap();
                    assert!(opens(&mut watcher, &down, packet), "{rev}: {packet:?}");
                }
            }
        }
    }

    /// The server's own keys open the path packets of a lane, which its
    /// relay reads, and nothing else.
    #[test]
    fn the_path_keys_open_only_the_path_packets() {
        let lane = Lane::new(E2E_REV);
        let [mut sharer, mut watcher] = lane.keys();
        let hears = sealed(&mut watcher, Packet::Keyframe).unwrap();
        assert!(opens(&mut sharer, &hears, Packet::Keyframe));
        for (packet, readable) in packets() {
            let ends = [&mut sharer, &mut watcher];
            for (keys, mut server) in ends.into_iter().zip(lane.setup.path_openers()) {
                let datagram = sealed(keys, packet).unwrap();
                assert_eq!(server.open(&datagram).is_some(), readable, "{packet:?}");
            }
        }
    }

    /// The server can seal with the path keys, so what it seals counts for
    /// nothing but a path; nor does an end's own key carry a path.
    #[test]
    fn a_packet_the_wrong_key_sealed_is_dropped() {
        let lane = Lane::new(E2E_REV);
        for (packet, path) in packets() {
            let mut plain = Vec::new();
            packet.write(&mut plain);
            let [_, mut watcher] = lane.keys();
            let mut forged = Vec::new();
            Cipher::new(&lane.setup.s2w).seal(9, 0, &plain, &mut forged);
            assert_eq!(opens(&mut watcher, &forged, packet), path, "{packet:?}");

            let [sharer, mut watcher] = lane.keys();
            let Content::Own(own) = &sharer.content else {
                panic!("keys of its own")
            };
            own.out.seal(9, 0, &plain, &mut forged);
            assert_eq!(opens(&mut watcher, &forged, packet), !path, "{packet:?}");
        }
    }

    /// No content goes before the other end can open it: the watcher waits
    /// for the answer, and the sharer for a packet that shows the watcher
    /// has it.
    #[test]
    fn content_waits_until_the_other_end_has_the_keys() {
        let lane = Lane::new(E2E_REV);
        let (ask, hello) = LaneAsk::new(&lane.ends(1));
        let mut watcher = LaneKeys::watcher(&lane.setup, ask);
        let (mut sharer, answer) =
            LaneKeys::sharer(&lane.setup, &lane.ends(0), Some(&hello)).unwrap();
        assert_eq!(sealed(&mut watcher, Packet::Keyframe), None);
        let punch = Packet::Punch(Via::Relay);
        let punched = sealed(&mut watcher, punch).unwrap();
        assert_eq!(lane_seq(&punched), Some(0), "what did not go has no number");
        assert!(
            opens(&mut sharer, &punched, punch),
            "the path needs no answer"
        );
        assert_eq!(sealed(&mut sharer, SOUND), None);
        assert!(watcher.answered(&answer.unwrap()) && watcher.ready());
        let asks = sealed(&mut watcher, Packet::Keyframe).unwrap();
        assert!(opens(&mut sharer, &asks, Packet::Keyframe) && sharer.ready());
        let sound = sealed(&mut sharer, SOUND).unwrap();
        assert!(opens(&mut watcher, &sound, SOUND));
    }

    /// The sharer takes no first message but one from the watcher the
    /// server named, for this share on this server.
    #[test]
    fn a_first_message_that_is_not_the_watchers_for_this_share_fails() {
        let lane = Lane::new(E2E_REV);
        let (_, hello) = LaneAsk::new(&lane.ends(1));
        let takes = |ends: LaneEnds, hello: Option<LaneHello>| {
            LaneKeys::sharer(&lane.setup, &ends, hello.as_ref()).is_some()
        };
        assert!(takes(lane.ends(0), Some(hello)));
        assert!(!takes(lane.ends(0), None), "none");
        for byte in 0..hello.0.len() {
            let mut changed = hello;
            changed.0[byte] ^= 1;
            assert!(!takes(lane.ends(0), Some(changed)), "byte {byte}");
        }
        let share = LaneEnds {
            share: ShareId(8),
            ..lane.ends(0)
        };
        assert!(!takes(share, Some(hello)), "another share");
        let server = LaneEnds {
            server: ServerKey([6; 32]),
            ..lane.ends(0)
        };
        assert!(!takes(server, Some(hello)), "another server");
        let stranger = Keypair::generate();
        let peer = LaneEnds {
            peer: UserId(*stranger.public()),
            ..lane.ends(0)
        };
        assert!(!takes(peer, Some(hello)), "another watcher");
        let me = LaneEnds {
            me: &stranger,
            ..lane.ends(0)
        };
        assert!(!takes(me, Some(hello)), "another sharer");
        assert!(!takes(lane.ends(1), Some(hello)), "the roles swapped");
    }

    /// A false answer gives the watcher no keys; one that comes when none
    /// is due changes nothing.
    #[test]
    fn an_answer_that_is_not_the_sharers_to_this_ask_fails() {
        let lane = Lane::new(E2E_REV);
        let answer_to = |hello: &LaneHello| {
            let (sharer, answer) =
                LaneKeys::sharer(&lane.setup, &lane.ends(0), Some(hello)).unwrap();
            (sharer, answer.unwrap())
        };
        let (_, other) = LaneAsk::new(&lane.ends(1));
        let ((_, others), ask) = (answer_to(&other), LaneAsk::new(&lane.ends(1)));
        let (_, mut changed) = answer_to(&ask.1);
        changed.0[0] ^= 1;
        for (bad, why) in [
            (others, "the answer to another ask"),
            (changed, "a changed one"),
            (ask.1, "its own message"),
        ] {
            let (ask, _) = LaneAsk::new(&lane.ends(1));
            let mut watcher = LaneKeys::watcher(&lane.setup, ask);
            assert!(!watcher.answered(&bad) && !watcher.ready(), "{why}");
        }
        let mut watcher = LaneKeys::watcher(&lane.setup, ask.0);
        let (mut sharer, answer) = answer_to(&ask.1);
        assert!(watcher.asked() && watcher.answered(&answer));
        assert!(!watcher.asked() && !watcher.answered(&answer), "once");
        let asks = sealed(&mut watcher, Packet::Keyframe).unwrap();
        assert!(opens(&mut sharer, &asks, Packet::Keyframe), "the keys stay");
    }

    /// A server that sends a watcher's message again, on a lane with the
    /// same path keys, gets other content keys: no number of one key is
    /// used twice.
    #[test]
    fn a_first_message_sent_again_gives_other_keys() {
        let lane = Lane::new(E2E_REV);
        let (ask, hello) = LaneAsk::new(&lane.ends(1));
        let sharer = || LaneKeys::sharer(&lane.setup, &lane.ends(0), Some(&hello)).unwrap();
        let ((_, first), (mut again, second)) = (sharer(), sharer());
        assert_ne!(first, second);
        let mut watcher = LaneKeys::watcher(&lane.setup, ask);
        assert!(watcher.answered(&first.unwrap()));
        let asks = sealed(&mut watcher, Packet::Keyframe).unwrap();
        assert!(!opens(&mut again, &asks, Packet::Keyframe));
        assert!(!again.ready(), "so it sends no content");
    }
}
