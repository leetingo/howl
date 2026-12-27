//! Voice datagrams: `[VoiceId u32][seq u64][ciphertext]`. The 12-byte header
//! is the associated data of ChaCha20-Poly1305 and `seq` is its nonce.

use std::fmt;
use std::time::Duration;

use chacha20poly1305::aead::AeadInOut;
use chacha20poly1305::{ChaCha20Poly1305, KeyInit};

use crate::wire::Wire;

/// Every IPv6 path carries 1280-byte packets, 1232 bytes after the IPv6 and
/// UDP headers, so a voice datagram is never fragmented.
pub const MAX_DATAGRAM: usize = 1200;
const HEADER: usize = 12;
const TAG: usize = 16;
pub(crate) const MAX_PLAIN: usize = MAX_DATAGRAM - HEADER - TAG;
/// The most voice bytes one datagram carries, after the speaker and frame
/// numbers the server adds.
pub const MAX_VOICE: usize = MAX_PLAIN - 8;
/// A client sends at least this often, so the server knows its address and
/// NAT mappings stay open.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
/// The most voice a client sends: one datagram per frame of at least
/// `MIN_VOICE_FRAME`, its FEC inside, with Opus at the bitrate of its
/// channel's `VoiceQuality` or less. On a link that loses voice it sends
/// each frame twice. A server holds each session's voice to
/// a budget made from them.
pub const MIN_VOICE_FRAME: Duration = Duration::from_millis(20);
/// Accepted distance below the newest sequence number.
const WINDOW: u64 = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Wire)]
pub struct VoiceId(pub u32);

/// How well a channel's voice sounds, as an admin sets it: every client in
/// the channel encodes at its bitrate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Wire)]
pub enum VoiceQuality {
    #[default]
    Standard,
    High,
    Highest,
}

impl VoiceQuality {
    pub const ALL: [Self; 3] = [Self::Standard, Self::High, Self::Highest];

    /// Opus's bitrate, in bits per second.
    pub const fn bitrate(self) -> u32 {
        match self {
            Self::Standard => 32_000,
            Self::High => 48_000,
            Self::Highest => 64_000,
        }
    }
}

/// One session's voice keys, from the server over the Noise link.
#[derive(Clone, PartialEq, Eq, Wire)]
pub struct VoiceSetup {
    pub id: VoiceId,
    pub c2s: [u8; 32],
    pub s2c: [u8; 32],
}

impl VoiceSetup {
    pub fn generate(id: VoiceId) -> Self {
        let [c2s, s2c] = two_keys();
        Self { id, c2s, s2c }
    }
}

/// One key for each direction. Equal keys would let one end's own
/// datagrams pass as the other's.
pub(crate) fn two_keys() -> [[u8; 32]; 2] {
    let mut keys = [[0u8; 32]; 2];
    while keys[0] == keys[1] {
        getrandom::fill(keys.as_flattened_mut()).expect("the system random source works");
    }
    keys
}

impl fmt::Debug for VoiceSetup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "VoiceSetup({:?})", self.id)
    }
}

pub fn datagram_id(datagram: &[u8]) -> Option<VoiceId> {
    Some(VoiceId(u32::from_be_bytes(*datagram.first_chunk()?)))
}

/// The sequence number in the header; authentic once `Opener::open`
/// accepted the datagram. Each `Sealer` numbers its datagrams 0, 1, 2…
pub fn datagram_seq(datagram: &[u8]) -> Option<u64> {
    let header: &[u8; HEADER] = datagram.first_chunk()?;
    Some(u64::from_be_bytes(*header.last_chunk()?))
}

/// Seals and opens datagrams with one key. Each sequence number may be
/// sealed once: it is the nonce.
pub(crate) struct Cipher(ChaCha20Poly1305);

impl Cipher {
    pub(crate) fn new(key: &[u8; 32]) -> Self {
        Self(ChaCha20Poly1305::new(&(*key).into()))
    }

    /// Replaces the contents of `datagram`.
    pub(crate) fn seal(&self, id: u32, seq: u64, plain: &[u8], datagram: &mut Vec<u8>) {
        assert!(
            plain.len() <= MAX_PLAIN,
            "a caller bounds voice by MAX_VOICE and video by MAX_FRAGMENT"
        );
        datagram.clear();
        datagram.extend_from_slice(&id.to_be_bytes());
        datagram.extend_from_slice(&seq.to_be_bytes());
        datagram.extend_from_slice(plain);
        let (header, body) = datagram.split_at_mut(HEADER);
        let tag = self
            .0
            .encrypt_inout_detached(&nonce(seq), header, body.into())
            .expect("a datagram is far below the cipher's limit");
        datagram.extend_from_slice(&tag);
    }

    /// Decrypts within `datagram`, whose size and number `seq` a `Window`
    /// checked; `plain_of` then reads it. False for one this key did not
    /// seal, which stays as it came, so another key may try it.
    pub(crate) fn open(&self, seq: u64, datagram: &mut [u8]) -> bool {
        let (header, rest) = datagram.split_at_mut(HEADER);
        let (body, tag) = rest.split_at_mut(rest.len() - TAG);
        let tag = (&*tag).try_into().expect("a tag's length");
        self.0
            .decrypt_inout_detached(&nonce(seq), header, body.into(), tag)
            .is_ok()
    }
}

/// The plaintext of a datagram that `Cipher::open` decrypted.
pub(crate) fn plain_of(datagram: &[u8]) -> &[u8] {
    &datagram[HEADER..datagram.len() - TAG]
}

pub struct Sealer {
    cipher: Cipher,
    /// The datagram's first four bytes: a voice session or a lane.
    id: u32,
    next: u64,
}

impl Sealer {
    pub fn new(id: VoiceId, key: &[u8; 32]) -> Self {
        Self::with_id(id.0, key)
    }

    pub(crate) fn with_id(id: u32, key: &[u8; 32]) -> Self {
        Self {
            cipher: Cipher::new(key),
            id,
            next: 0,
        }
    }

    pub fn seal(&mut self, plain: &[u8]) -> Vec<u8> {
        let mut datagram = Vec::with_capacity(HEADER + plain.len() + TAG);
        self.seal_into(plain, &mut datagram);
        datagram
    }

    /// Replaces the contents of `datagram`, so a relay can reuse one buffer.
    pub fn seal_into(&mut self, plain: &[u8], datagram: &mut Vec<u8>) {
        let seq = self.next;
        self.next += 1;
        self.cipher.seal(self.id, seq, plain, datagram);
    }
}

pub struct Opener {
    cipher: Cipher,
    window: Window,
}

impl Opener {
    pub fn new(key: &[u8; 32]) -> Self {
        Self {
            cipher: Cipher::new(key),
            window: Window::new(),
        }
    }

    /// The plaintext and whether it is the newest datagram so far, or `None`
    /// for a forged, replayed or too old one.
    pub fn open(&mut self, datagram: &[u8]) -> Option<(Vec<u8>, bool)> {
        let mut plain = datagram.to_vec();
        let (len, newest) = self.open_in_place(&mut plain).map(|(p, n)| (p.len(), n))?;
        plain.truncate(HEADER + len);
        plain.drain(..HEADER);
        Some((plain, newest))
    }

    /// Like `open`, but decrypts within `datagram`, so a relay allocates
    /// nothing.
    pub fn open_in_place<'a>(&mut self, datagram: &'a mut [u8]) -> Option<(&'a [u8], bool)> {
        let seq = self.window.unseen(datagram)?;
        if !self.cipher.open(seq, datagram) {
            return None;
        }
        Some((plain_of(datagram), self.window.mark(seq)))
    }
}

/// Which sequence numbers came, so that none is taken twice.
pub(crate) struct Window {
    /// One past the newest sequence number seen; 0 before the first.
    top: u64,
    seen: [u64; (WINDOW / 64) as usize],
}

impl Window {
    pub(crate) fn new() -> Self {
        Self {
            top: 0,
            seen: [0; _],
        }
    }

    /// The sequence number of `datagram`, if it has a datagram's size and
    /// its number did not come before. Not authentic until it opens.
    pub(crate) fn unseen(&self, datagram: &[u8]) -> Option<u64> {
        if !(HEADER + TAG..=MAX_DATAGRAM).contains(&datagram.len()) {
            return None;
        }
        // `top` is one past the newest, so the largest number has no room.
        datagram_seq(datagram).filter(|&seq| seq != u64::MAX && !self.is_seen(seq))
    }

    /// The window is the `WINDOW` numbers below `top`; anything older counts
    /// as seen.
    fn is_seen(&self, seq: u64) -> bool {
        if seq >= self.top {
            return false;
        }
        if self.top - seq > WINDOW {
            return true;
        }
        let (word, bit) = self.slot(seq);
        self.seen[word] & bit != 0
    }

    /// Notes the number of a datagram that opened, and says whether it is
    /// the newest so far.
    pub(crate) fn mark(&mut self, seq: u64) -> bool {
        let newest = seq >= self.top;
        if newest {
            if seq - self.top >= WINDOW {
                self.seen = [0; _];
            } else {
                for old in self.top..seq {
                    let (word, bit) = self.slot(old);
                    self.seen[word] &= !bit;
                }
            }
            self.top = seq + 1;
        }
        let (word, bit) = self.slot(seq);
        self.seen[word] |= bit;
        newest
    }

    fn slot(&self, seq: u64) -> (usize, u64) {
        let i = seq % WINDOW;
        ((i / 64) as usize, 1 << (i % 64))
    }
}

fn nonce(seq: u64) -> chacha20poly1305::Nonce {
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(&seq.to_be_bytes());
    nonce.into()
}

/// A client's plaintext: empty for a keepalive, else `[frame u32][voice]`.
pub fn uplink(frame: u32, voice: &[u8]) -> Vec<u8> {
    [&frame.to_be_bytes()[..], voice].concat()
}

/// `None` for a keepalive, an empty or a malformed frame.
pub fn parse_uplink(plain: &[u8]) -> Option<(u32, &[u8])> {
    let (frame, voice) = plain.split_first_chunk()?;
    (!voice.is_empty() && voice.len() <= MAX_VOICE).then(|| (u32::from_be_bytes(*frame), voice))
}

/// Replaces `plain` with the server's plaintext: `[speaker u32][frame u32][voice]`.
pub fn downlink(plain: &mut Vec<u8>, speaker: VoiceId, frame: u32, voice: &[u8]) {
    plain.clear();
    plain.extend_from_slice(&speaker.0.to_be_bytes());
    plain.extend_from_slice(&frame.to_be_bytes());
    plain.extend_from_slice(voice);
}

pub fn parse_downlink(plain: &[u8]) -> Option<(VoiceId, u32, &[u8])> {
    let (speaker, rest) = plain.split_first_chunk()?;
    let (frame, voice) = parse_uplink(rest)?;
    Some((VoiceId(u32::from_be_bytes(*speaker)), frame, voice))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Sealer, Opener) {
        let setup = VoiceSetup::generate(VoiceId(7));
        (Sealer::new(setup.id, &setup.c2s), Opener::new(&setup.c2s))
    }

    #[test]
    fn sealed_voice_opens_once() {
        let (mut sealer, mut opener) = pair();
        let datagram = sealer.seal(&uplink(3, b"hi"));
        assert_eq!(datagram_id(&datagram), Some(VoiceId(7)));
        assert_eq!(datagram_seq(&datagram), Some(0));
        assert_eq!(datagram_seq(&sealer.seal(b"")), Some(1));
        assert_eq!(datagram_seq(&datagram[..HEADER - 1]), None);
        let (plain, newest) = opener.open(&datagram).unwrap();
        assert_eq!(parse_uplink(&plain), Some((3, &b"hi"[..])));
        assert!(newest);
        assert_eq!(opener.open(&datagram), None, "a replay is refused");
    }

    #[test]
    fn a_wrong_key_or_a_changed_header_is_refused() {
        let (mut sealer, mut opener) = pair();
        let datagram = sealer.seal(b"x");
        assert_eq!(Opener::new(&[9; 32]).open(&datagram), None);
        for (byte, field) in [(0, "VoiceId"), (5, "seq")] {
            let mut changed = datagram.clone();
            changed[byte] ^= 1;
            assert_eq!(opener.open(&changed), None, "a changed {field}");
        }
        assert!(opener.open(&datagram).is_some(), "a refusal marks nothing");
    }

    #[test]
    fn reordering_within_the_window_is_accepted_and_older_is_not() {
        let (mut sealer, mut opener) = pair();
        let datagrams: Vec<_> = (0..=WINDOW + 1).map(|_| sealer.seal(b"")).collect();
        let last = datagrams.len() - 1;
        assert!(opener.open(&datagrams[last]).unwrap().1);
        assert!(
            !opener.open(&datagrams[last - 1]).unwrap().1,
            "late but in the window, and not the newest"
        );
        assert!(
            opener.open(&datagrams[2]).is_some(),
            "the oldest still in the window"
        );
        assert!(opener.open(&datagrams[1]).is_none(), "below the window");
        assert!(opener.open(&datagrams[last - 1]).is_none(), "seen already");
    }

    #[test]
    fn the_largest_sequence_number_is_refused_and_breaks_nothing() {
        let (mut sealer, mut opener) = pair();
        let first = sealer.seal(b"");
        let mut last = Vec::new();
        sealer.cipher.seal(sealer.id, u64::MAX, b"", &mut last);
        assert_eq!(opener.open(&last), None);
        assert!(opener.open(&first).is_some());
        assert_eq!(
            opener.open(&first),
            None,
            "the window still refuses replays"
        );
    }

    #[test]
    fn the_two_keys_always_differ() {
        let setup = VoiceSetup::generate(VoiceId(1));
        assert_ne!(setup.c2s, setup.s2c);
    }

    #[test]
    fn voice_frames_round_trip_and_are_bounded() {
        let mut plain = vec![1, 2, 3];
        downlink(&mut plain, VoiceId(5), 9, b"opus");
        assert_eq!(parse_downlink(&plain), Some((VoiceId(5), 9, &b"opus"[..])));
        assert_eq!(parse_uplink(&[]), None);
        assert_eq!(parse_uplink(&uplink(1, &[])), None);
        assert_eq!(parse_uplink(&uplink(1, &[0; MAX_VOICE + 1])), None);
        downlink(&mut plain, VoiceId(5), 9, &[0; MAX_VOICE]);
        assert!(plain.len() <= MAX_PLAIN);
    }
}
