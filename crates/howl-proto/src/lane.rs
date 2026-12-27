//! Share lanes: one sharer to one watcher, straight between the two or
//! through the server's relay. A lane's datagrams have the voice format,
//! `[LaneId u32][seq u64][ciphertext]`. The first plaintext byte is the
//! packet type, which says which of the lane's two keys seals the packet
//! (`Layer`): the server's, or one only the two ends hold (`LaneKeys`).

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::ops::RangeInclusive;
use std::time::Duration;

use crate::rev::gate;
use crate::voice::{MAX_PLAIN, Opener, Sealer, two_keys};
use crate::wire::{Reader, Schema, Wire, WireError, Writer};

/// The most a relayed lane carries, in bits per second of datagrams, both
/// ways together, as an admin sets it in `ServerInfo::relay_bitrate`. The
/// sharer holds its rate below it, and the server drops what goes past it.
/// At the least, a share's floor and its sound fit under it, and a 720p
/// keyframe fits its burst; a 2160p keyframe needs about half the most.
pub const RELAY_BITRATES: RangeInclusive<u32> = 2_000_000..=20_000_000;
/// A 1080p share's keyframes fit its burst.
pub const DEFAULT_RELAY_BITRATE: u32 = 4_000_000;
/// What a relayed lane that was quiet may pass on at once, in time at its
/// bitrate: the start of a keyframe.
pub const RELAY_BURST: Duration = Duration::from_millis(500);

/// Names a lane in its datagrams. The server takes lane and voice ids from
/// one space, so that a relay can tell any two apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Wire)]
pub struct LaneId(pub u32);

/// Whether `ip` is in a private or link-local range, which only hosts on
/// the same network reach: IPv4 10/8, 172.16/12, 192.168/16, 169.254/16
/// and 100.64/10 (carrier NAT); IPv6 fc00::/7 and fe80::/10. An IPv4
/// address in IPv6 form counts as IPv4.
pub fn private_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_private() || v4.is_link_local() || (a == 100 && b & 0xc0 == 64)
        }
        IpAddr::V6(v6) => v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

/// Whether `ip` is a global unicast IPv6 address (2000::/3, excluding
/// documentation 2001:db8::/32).
pub fn global_v6(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let [a, b, ..] = v6.segments();
            a & 0xe000 == 0x2000 && (a, b) != (0x2001, 0xdb8)
        }
        IpAddr::V4(_) => false,
    }
}

/// Whether `ip` is in the IPv4 benchmarking range (198.18.0.0/15),
/// commonly assigned to proxy/VPN TUN interfaces and never reachable by a
/// peer. An IPv4-mapped IPv6 address counts as IPv4.
pub fn benchmarking_v4(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            a == 198 && (b & 0xfe) == 18
        }
        IpAddr::V6(_) => false,
    }
}

/// How a candidate reaches its end, worst first, so that `Ord` is the
/// order in which a lane prefers its paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Wire)]
pub enum Reach {
    /// A public IPv4 address, often the end's NAT's; or 127/8 on a link
    /// from loopback.
    V4,
    /// An address in a `private_ip` range.
    Lan,
    /// A global IPv6 address; or ::1 on a link from loopback.
    V6,
}

/// An address the server lets the other end of a lane punch, of the class
/// the server gave it by its range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Wire)]
pub struct Candidate {
    pub at: SocketAddr,
    pub reach: Reach,
}

/// The path a lane takes, worst first, so that `Ord` is the order in
/// which a lane prefers them: the relay is the last resort.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Via {
    Relay,
    Direct(Reach),
}

impl Via {
    fn byte(self) -> u8 {
        match self {
            Via::Relay => 0,
            Via::Direct(Reach::V4) => 1,
            Via::Direct(Reach::Lan) => 2,
            Via::Direct(Reach::V6) => 3,
        }
    }

    fn from_byte(b: u8) -> Option<Self> {
        Some(match b {
            0 => Via::Relay,
            1 => Via::Direct(Reach::V4),
            2 => Via::Direct(Reach::Lan),
            3 => Via::Direct(Reach::V6),
            _ => return None,
        })
    }
}

/// One message of the handshake two ends of a lane make their own keys
/// with (`LaneKeys`): an ephemeral key and a tag. The server passes it on
/// and learns nothing from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Wire)]
pub struct LaneHello(pub(crate) [u8; 48]);

/// This user's end of a lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Wire)]
pub enum Role {
    /// This user shares; the watcher decodes these codecs.
    Sharer {
        decodes: Codecs,
        /// The one of the watcher's `Watch`, which this end answers with an
        /// `AnswerLane`.
        #[wire(since = 11)]
        hello: Option<LaneHello>,
    },
    Watcher,
}

/// One lane's path keys and revision, from the server to both ends. The
/// path keys seal what the relay opens to learn where an end is, and on a
/// lane before `E2E_REV` all else too.
#[derive(Clone, PartialEq, Eq, Wire)]
pub struct LaneSetup {
    pub id: LaneId,
    /// Sharer to watcher.
    pub s2w: [u8; 32],
    /// Watcher to sharer.
    pub w2s: [u8; 32],
    /// The older of the two ends' session revisions, as the server knows
    /// them: the lane's packets have its layout. The server compares the
    /// numbers only, so one older than both ends still gets it right.
    pub rev: u16,
}

impl LaneSetup {
    pub fn generate(id: LaneId, rev: u16) -> Self {
        let [s2w, w2s] = two_keys();
        Self { id, s2w, w2s, rev }
    }

    /// What opens the packets the sharer seals with its path key, then the
    /// watcher's.
    pub fn path_openers(&self) -> [Opener; 2] {
        [&self.s2w, &self.w2s].map(Opener::new)
    }

    /// What the end in `role` seals with and opens with.
    pub fn ends(&self, role: &Role) -> (Sealer, Opener) {
        let (out, from) = match role {
            Role::Sharer { .. } => (&self.s2w, &self.w2s),
            Role::Watcher => (&self.w2s, &self.s2w),
        };
        (Sealer::with_id(self.id.0, out), Opener::new(from))
    }
}

impl fmt::Debug for LaneSetup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LaneSetup({:?})", self.id)
    }
}

pub fn lane_id(datagram: &[u8]) -> Option<LaneId> {
    Some(LaneId(u32::from_be_bytes(*datagram.first_chunk()?)))
}

/// The order the other end sent a datagram in; trust it only once the
/// datagram opens.
pub fn lane_seq(datagram: &[u8]) -> Option<u64> {
    Some(u64::from_be_bytes(*datagram.get(4..)?.first_chunk()?))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
    H264,
    H265,
    Av1,
}

impl Codec {
    /// Each compresses better than the next.
    pub const BEST_FIRST: [Codec; 3] = [Codec::Av1, Codec::H265, Codec::H264];

    fn byte(self) -> u8 {
        self as u8
    }

    fn from_byte(b: u8) -> Option<Self> {
        Self::BEST_FIRST.into_iter().find(|c| c.byte() == b)
    }
}

/// A set of codecs, a bit each. A peer may set bits no codec has yet; they
/// mean nothing here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Codecs(u8);

impl Codecs {
    pub fn has(self, codec: Codec) -> bool {
        self.0 & (1 << codec.byte()) != 0
    }
}

/// A set of bits: a peer keeps the bits it does not know, and `has` never
/// sees them. The schema lists each codec's bit, so a new one shows.
impl Wire for Codecs {
    fn encode(&self, w: &mut Writer) -> Result<(), WireError> {
        self.0.encode(w)
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, WireError> {
        Ok(Self(u8::decode(r)?))
    }
    fn schema(s: &mut Schema) -> String {
        s.define("Codecs", std::any::type_name::<Self>(), "u8 bits", |_| {
            let mut bits = Codec::BEST_FIRST.map(|c| (c.byte(), c));
            bits.sort_by_key(|b| b.0);
            bits.iter().map(|(b, c)| format!("bit {b} {c:?}")).collect()
        })
    }
}

impl FromIterator<Codec> for Codecs {
    fn from_iter<I: IntoIterator<Item = Codec>>(codecs: I) -> Self {
        Self(codecs.into_iter().fold(0, |set, c| set | 1 << c.byte()))
    }
}

/// The codec a sharer encodes with: the best one it encodes and every
/// watcher decodes, else H.264, which every client must decode.
pub fn choose(encodes: Codecs, decodes: impl IntoIterator<Item = Codecs>) -> Codec {
    let all = decodes
        .into_iter()
        .fold(encodes, |all, d| Codecs(all.0 & d.0));
    Codec::BEST_FIRST
        .into_iter()
        .find(|&c| all.has(c))
        .unwrap_or(Codec::H264)
}

const PUNCH: u8 = 1;
const ANSWER: u8 = 2;
const FRAGMENT: u8 = 3;
const KEYFRAME: u8 = 4;
const PATH: u8 = 5;
const FEEDBACK: u8 = 6;
const NACK: u8 = 7;
const TOO_SLOW: u8 = 8;
const SOUND: u8 = 9;
const OFFER: u8 = 10;
const WANT: u8 = 11;
const UPGRADE: u8 = 12;
const KEYFRAME_FLAG: u8 = 1;
/// The first revision whose sharer reads `Want::Nothing`. An older one
/// drops the packet, and goes on with what the watcher wanted before.
pub const NO_PICTURE_REV: u16 = gate(9);
/// The most layers a share is encoded in at once.
pub const MAX_LAYERS: usize = 3;
/// What `Offer` writes for no layer, and `Want` for `Want::Auto`.
const NONE: u8 = u8::MAX;
/// What `Want` writes for `Want::Nothing`.
const NOTHING: u8 = u8::MAX - 1;
/// What `Offer` writes for no round trip.
const NO_RTT: u16 = u16::MAX;
/// The unit of a watcher's times in `Feedback`.
pub const TICK: Duration = Duration::from_micros(250);
/// A packet `Feedback` reports as not come.
const MISSED: u16 = u16::MAX;
/// Type, first sequence number and the watcher's time.
const FEEDBACK_HEADER: usize = 1 + 8 + 4;
/// The packets one `Feedback` reports on.
pub const MAX_REPORT: usize = (MAX_PLAIN - FEEDBACK_HEADER) / 2;
/// The sequence numbers one `Nack` asks for.
pub const MAX_NACK: usize = (MAX_PLAIN - 1) / 8;
/// Type, frame, index, count, flags and codec.
const FRAGMENT_HEADER: usize = 1 + 4 + 2 + 2 + 1 + 1;
/// The frame bytes one fragment carries.
pub const MAX_FRAGMENT: usize = MAX_PLAIN - FRAGMENT_HEADER;
/// Bounds what a receiver holds for one frame, some 4.7 MB: far above a
/// 2160p keyframe.
pub const MAX_FRAGMENTS: u16 = 4096;
/// Type and frame.
const SOUND_HEADER: usize = 1 + 4;
/// The most bytes of Opus one `Sound` packet carries.
pub const MAX_SOUND: usize = MAX_PLAIN - SOUND_HEADER;

/// Which key of a lane seals a packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Layer {
    /// The server's, so that the relay can read where an end is.
    Path,
    /// The two ends' own.
    Content,
}

impl Layer {
    /// The layer of the packet whose plaintext starts with `kind`. A type
    /// not named here is content: the server must not read it by mistake.
    pub(crate) fn of(kind: u8) -> Self {
        match kind {
            PUNCH | ANSWER | PATH | UPGRADE => Layer::Path,
            _ => Layer::Content,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packet<'a> {
    /// Opens the path. Each end answers every one at its source address,
    /// for the lane's whole life: an end that answers only while it punches
    /// itself can leave the other end with no path. A sharer answers a
    /// punch no better than its path with a `Path` along that path; on any
    /// other, or on one through a relay it asked for, it also punches the
    /// source, which may be no candidate, to try it as the path. Each names the
    /// path it tries, by the candidate it went to, and an `Answer` names the
    /// one of the punch it answers: so the sharer knows a path's class also
    /// where the punch came from no candidate.
    Punch(Via),
    Answer(Via),
    Fragment(Fragment<'a>),
    /// From the watcher: it cannot decode until a keyframe, or the frames
    /// it keeps to go back in have gone long without one.
    Keyframe,
    /// From the sharer, on the path it chose from an answer, as its
    /// keepalive, and in answer to a punch, so that one lost on the way
    /// does not end the watch. The watcher sends along the path of the
    /// newest one by sequence number, so the two ends never choose apart.
    /// Answered as a punch is, which keeps the sharer's path alive.
    Path(Via),
    /// From the watcher, about every 50 ms while packets come.
    Feedback(Feedback<'a>),
    /// From the watcher: the sharer's datagrams it misses, which the
    /// sharer sends again as they were.
    Nack(Nack<'a>),
    /// From the sharer: the watcher's path is too slow for the share, so
    /// it sends no more frames.
    TooSlow,
    /// From the sharer: 20 ms of the share's sound, one Opus packet of
    /// 48 kHz stereo.
    Sound(Sound<'a>),
    /// From the sharer, with each `Path` it sends as its keepalive and
    /// whenever it changes: what the watcher may choose among.
    Offer(Offer),
    /// From the watcher, with each keepalive and each `Keyframe`, and
    /// whenever it changes.
    Want(Want),
    /// From the sharer, along its path, every 250 ms while it
    /// punches for a better one: the watcher punches too, so that a punch
    /// each way passes both NATs while each lets the other in.
    Upgrade,
}

/// What a watcher takes of the share's picture. The sound comes with each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    /// The layer its path carries best.
    Auto,
    /// The layer the watcher chose, by its place in the offer.
    Layer(u8),
    /// No picture: only for a lane of `NO_PICTURE_REV` or later.
    Nothing,
}

/// The layers a share is encoded in, largest first, by their size in
/// pixels; the one this lane gets now; and the round trip the sharer
/// measures on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offer {
    pub on: Option<u8>,
    /// In milliseconds.
    pub rtt: Option<u16>,
    layers: [(u16, u16); MAX_LAYERS],
    count: u8,
}

impl Offer {
    /// Takes the first `MAX_LAYERS` of `layers`. A size past what a
    /// codec takes is written as the most a `u16` holds.
    pub fn new(on: Option<u8>, rtt: Option<u16>, layers: &[(u32, u32)]) -> Self {
        let mut sizes = [(0, 0); MAX_LAYERS];
        let side = |v: u32| v.min(u32::from(u16::MAX)) as u16;
        for (to, (w, h)) in sizes.iter_mut().zip(layers) {
            *to = (side(*w), side(*h));
        }
        Self {
            on,
            rtt,
            layers: sizes,
            count: layers.len().min(MAX_LAYERS) as u8,
        }
    }

    pub fn layers(&self) -> &[(u16, u16)] {
        &self.layers[..usize::from(self.count)]
    }
}

/// When each of the sharer's datagrams from `first` on came, in the
/// watcher's own time: only differences between its times mean anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Feedback<'a> {
    pub first: u64,
    /// The watcher's time as it sent this, in `TICK`s.
    pub now: u32,
    /// For each datagram, how many `TICK`s before `now` it came, two bytes
    /// each; `MISSED` if it has not.
    ago: &'a [u8],
}

impl<'a> Feedback<'a> {
    /// `ago` holds an entry from `feedback_entry` for each datagram.
    pub fn new(first: u64, now: u32, ago: &'a [u8]) -> Self {
        Self { first, now, ago }
    }

    /// Each datagram's number, and how many `TICK`s before `now` it came.
    pub fn arrivals(&self) -> impl Iterator<Item = (u64, Option<u16>)> + 'a {
        let first = self.first;
        (self.ago.as_chunks::<2>().0.iter().zip(0..)).map(move |(two, n)| {
            let ago = u16::from_be_bytes(*two);
            (first.wrapping_add(n), (ago != MISSED).then_some(ago))
        })
    }
}

/// One datagram's entry in `Feedback`: how long before the report it
/// came, or `None` if it has not.
pub fn feedback_entry(ago: Option<Duration>) -> [u8; 2] {
    let ticks = ago.map_or(MISSED, |d| {
        let ticks = d.as_micros() / TICK.as_micros();
        ticks.min(u128::from(MISSED - 1)) as u16
    });
    ticks.to_be_bytes()
}

/// The sequence numbers of the sharer's datagrams a watcher misses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Nack<'a>(&'a [u8]);

impl<'a> Nack<'a> {
    /// `seqs` holds up to `MAX_NACK` entries from `nack_entry`.
    pub fn new(seqs: &'a [u8]) -> Self {
        Self(seqs)
    }

    pub fn seqs(&self) -> impl Iterator<Item = u64> + 'a {
        self.0
            .as_chunks::<8>()
            .0
            .iter()
            .map(|b| u64::from_be_bytes(*b))
    }
}

pub fn nack_entry(seq: u64) -> [u8; 8] {
    seq.to_be_bytes()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sound<'a> {
    /// Counts 20 ms of the share, also while no sound went out, so the
    /// watcher plays each packet at its time.
    pub frame: u32,
    pub data: &'a [u8],
}

/// One piece of an encoded frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fragment<'a> {
    pub frame: u32,
    pub index: u16,
    pub count: u16,
    pub keyframe: bool,
    pub codec: Codec,
    /// `MAX_FRAGMENT` bytes in every fragment but a frame's last, so a
    /// receiver can place each one as it comes.
    pub data: &'a [u8],
}

impl Packet<'_> {
    /// Replaces `out` with the plaintext.
    pub fn write(&self, out: &mut Vec<u8>) {
        out.clear();
        match self {
            Packet::Punch(via) => out.extend([PUNCH, via.byte()]),
            Packet::Answer(via) => out.extend([ANSWER, via.byte()]),
            Packet::Keyframe => out.push(KEYFRAME),
            Packet::Path(via) => out.extend([PATH, via.byte()]),
            Packet::TooSlow => out.push(TOO_SLOW),
            Packet::Upgrade => out.push(UPGRADE),
            Packet::Feedback(f) => {
                out.push(FEEDBACK);
                out.extend_from_slice(&f.first.to_be_bytes());
                out.extend_from_slice(&f.now.to_be_bytes());
                out.extend_from_slice(f.ago);
            }
            Packet::Nack(n) => {
                out.push(NACK);
                out.extend_from_slice(n.0);
            }
            Packet::Fragment(f) => {
                out.push(FRAGMENT);
                out.extend_from_slice(&f.frame.to_be_bytes());
                out.extend_from_slice(&f.index.to_be_bytes());
                out.extend_from_slice(&f.count.to_be_bytes());
                out.push(if f.keyframe { KEYFRAME_FLAG } else { 0 });
                out.push(f.codec.byte());
                out.extend_from_slice(f.data);
            }
            Packet::Sound(s) => {
                out.push(SOUND);
                out.extend_from_slice(&s.frame.to_be_bytes());
                out.extend_from_slice(s.data);
            }
            Packet::Offer(o) => {
                out.push(OFFER);
                out.push(o.on.unwrap_or(NONE));
                out.extend_from_slice(&o.rtt.unwrap_or(NO_RTT).to_be_bytes());
                for (w, h) in o.layers() {
                    out.extend_from_slice(&w.to_be_bytes());
                    out.extend_from_slice(&h.to_be_bytes());
                }
            }
            Packet::Want(want) => {
                out.push(WANT);
                out.push(match want {
                    Want::Auto => NONE,
                    Want::Layer(layer) => *layer,
                    Want::Nothing => NOTHING,
                });
            }
        }
    }

    /// `None` for an unknown type or a malformed packet.
    pub fn parse(plain: &[u8]) -> Option<Packet<'_>> {
        let (&kind, rest) = plain.split_first()?;
        let via = || match *rest {
            [b] => Via::from_byte(b),
            _ => None,
        };
        match (kind, rest.is_empty()) {
            (PUNCH, false) => via().map(Packet::Punch),
            (ANSWER, false) => via().map(Packet::Answer),
            (KEYFRAME, true) => Some(Packet::Keyframe),
            (PATH, false) => via().map(Packet::Path),
            (TOO_SLOW, true) => Some(Packet::TooSlow),
            (UPGRADE, true) => Some(Packet::Upgrade),
            (FRAGMENT, false) => parse_fragment(rest).map(Packet::Fragment),
            (FEEDBACK, false) => parse_feedback(rest).map(Packet::Feedback),
            (NACK, false) => {
                let fits = rest.len() % 8 == 0 && rest.len() <= 8 * MAX_NACK;
                fits.then_some(Packet::Nack(Nack(rest)))
            }
            (SOUND, false) => {
                let (frame, data) = rest.split_first_chunk()?;
                let frame = u32::from_be_bytes(*frame);
                (!data.is_empty()).then_some(Packet::Sound(Sound { frame, data }))
            }
            (OFFER, false) => parse_offer(rest).map(Packet::Offer),
            (WANT, false) => match *rest {
                [NONE] => Some(Packet::Want(Want::Auto)),
                [NOTHING] => Some(Packet::Want(Want::Nothing)),
                [layer] if usize::from(layer) < MAX_LAYERS => {
                    Some(Packet::Want(Want::Layer(layer)))
                }
                _ => None,
            },
            _ => None,
        }
    }
}

fn parse_offer(rest: &[u8]) -> Option<Offer> {
    let (&[on, r0, r1], sizes) = rest.split_first_chunk()?;
    let (sizes, []) = sizes.as_chunks::<4>() else {
        return None;
    };
    let layers: Vec<(u32, u32)> = (sizes.iter())
        .map(|[w0, w1, h0, h1]| {
            (
                u16::from_be_bytes([*w0, *w1]),
                u16::from_be_bytes([*h0, *h1]),
            )
        })
        .map(|(w, h)| (u32::from(w), u32::from(h)))
        .collect();
    let on = (on != NONE).then_some(on);
    let fits = (1..=MAX_LAYERS).contains(&layers.len())
        && on.is_none_or(|on| usize::from(on) < layers.len());
    let rtt = u16::from_be_bytes([r0, r1]);
    fits.then(|| Offer::new(on, (rtt != NO_RTT).then_some(rtt), &layers))
}

/// Gives a written `Fragment` the frame number `frame`. A lane numbers the
/// frames it carries on from the layer it got before, so a watcher that
/// moves to another layer sees no frame go back.
pub fn renumber(plain: &mut [u8], frame: u32) {
    if plain.first() == Some(&FRAGMENT)
        && let Some(number) = plain.get_mut(1..5)
    {
        number.copy_from_slice(&frame.to_be_bytes());
    }
}

fn parse_feedback(rest: &[u8]) -> Option<Feedback<'_>> {
    let (first, rest) = rest.split_first_chunk()?;
    let (now, ago) = rest.split_first_chunk()?;
    let fits = !ago.is_empty() && ago.len() % 2 == 0 && ago.len() <= 2 * MAX_REPORT;
    fits.then(|| Feedback {
        first: u64::from_be_bytes(*first),
        now: u32::from_be_bytes(*now),
        ago,
    })
}

fn parse_fragment(rest: &[u8]) -> Option<Fragment<'_>> {
    let (frame, rest) = rest.split_first_chunk()?;
    let (index, rest) = rest.split_first_chunk()?;
    let (count, rest) = rest.split_first_chunk()?;
    let (&[flags, codec], data) = rest.split_first_chunk()?;
    let f = Fragment {
        frame: u32::from_be_bytes(*frame),
        index: u16::from_be_bytes(*index),
        count: u16::from_be_bytes(*count),
        keyframe: flags & KEYFRAME_FLAG != 0,
        codec: Codec::from_byte(codec)?,
        data,
    };
    let last = u32::from(f.index) + 1 == u32::from(f.count);
    let size = if last {
        1..=MAX_FRAGMENT
    } else {
        MAX_FRAGMENT..=MAX_FRAGMENT
    };
    (f.index < f.count && f.count <= MAX_FRAGMENTS && size.contains(&data.len())).then_some(f)
}

/// The fragments of one encoded frame, or `None` for an empty frame or one
/// larger than `MAX_FRAGMENTS` fragments carry.
pub fn fragments(
    frame: u32,
    codec: Codec,
    keyframe: bool,
    data: &[u8],
) -> Option<impl ExactSizeIterator<Item = Fragment<'_>>> {
    let count = u16::try_from(data.len().div_ceil(MAX_FRAGMENT)).ok()?;
    (1..=MAX_FRAGMENTS).contains(&count).then(|| {
        data.chunks(MAX_FRAGMENT)
            .zip(0..count)
            .map(move |(data, index)| Fragment {
                frame,
                index,
                count,
                keyframe,
                codec,
                data,
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice::{Cipher, MAX_DATAGRAM};

    fn written(packet: Packet<'_>) -> Vec<u8> {
        let mut out = vec![9; 3];
        packet.write(&mut out);
        out
    }

    #[test]
    fn a_frame_splits_into_fragments_that_rebuild_it() {
        let data: Vec<u8> = (0..3 * MAX_FRAGMENT + 5).map(|i| i as u8).collect();
        let sent: Vec<_> = fragments(7, Codec::H265, true, &data)
            .unwrap()
            .map(|f| written(Packet::Fragment(f)))
            .collect();
        assert_eq!(sent.len(), 4);
        let mut rebuilt = Vec::new();
        for (n, plain) in sent.iter().enumerate() {
            let Some(Packet::Fragment(f)) = Packet::parse(plain) else {
                panic!("fragment {n} did not parse")
            };
            assert_eq!((f.frame, f.index, f.count), (7, n as u16, 4));
            assert!(f.keyframe);
            assert_eq!(f.codec, Codec::H265);
            rebuilt.extend_from_slice(f.data);
        }
        assert_eq!(rebuilt, data);
    }

    #[test]
    fn every_fragment_fits_one_datagram() {
        let data = vec![1; 2 * MAX_FRAGMENT];
        let (cipher, mut datagram) = (Cipher::new(&[1; 32]), Vec::new());
        for f in fragments(0, Codec::H264, false, &data).unwrap() {
            cipher.seal(1, 0, &written(Packet::Fragment(f)), &mut datagram);
            assert_eq!(datagram.len(), MAX_DATAGRAM);
        }
    }

    /// The protocol's limit, written out, as both ends of a lane must hold
    /// the same one.
    const MOST_FRAGMENTS: u16 = 4096;

    #[test]
    fn an_empty_or_oversized_frame_has_no_fragments() {
        assert!(fragments(0, Codec::H264, false, &[]).is_none());
        let most = usize::from(MOST_FRAGMENTS) * MAX_FRAGMENT;
        assert!(fragments(0, Codec::H264, false, &vec![0; most]).is_some());
        assert!(fragments(0, Codec::H264, false, &vec![0; most + 1]).is_none());
    }

    fn fragment(index: u16, count: u16, data: &[u8]) -> Vec<u8> {
        written(Packet::Fragment(Fragment {
            frame: 1,
            index,
            count,
            keyframe: false,
            codec: Codec::H264,
            data,
        }))
    }

    #[test]
    fn malformed_packets_are_refused() {
        let full = &[0; MAX_FRAGMENT][..];
        assert!(Packet::parse(&fragment(0, 2, full)).is_some());
        assert!(Packet::parse(&fragment(1, 2, b"end")).is_some());
        let last = MOST_FRAGMENTS - 1;
        assert!(Packet::parse(&fragment(last, MOST_FRAGMENTS, b"end")).is_some());
        for (bad, why) in [
            (fragment(2, 2, b"x"), "index past the count"),
            (fragment(u16::MAX, u16::MAX, b"x"), "the largest index"),
            (fragment(0, 0, b"x"), "no fragments"),
            (fragment(0, MOST_FRAGMENTS + 1, full), "too many fragments"),
            (fragment(0, 2, b"short"), "a short fragment before the last"),
            (fragment(0, 1, b""), "no data"),
            (vec![FRAGMENT, 0, 0], "a cut header"),
            (vec![PUNCH, 0, 0], "a punch with a body past its class"),
            (
                vec![FEEDBACK, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                "no report",
            ),
            (
                vec![FEEDBACK, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
                "half an entry",
            ),
            (vec![NACK, 0, 0, 0], "a cut number"),
            (vec![SOUND, 0, 0, 0, 1], "sound with no Opus"),
            (vec![SOUND, 0, 0, 1], "a cut sound header"),
            (vec![99], "an unknown type"),
            (vec![], "nothing"),
        ] {
            assert_eq!(Packet::parse(&bad), None, "{why}");
        }
        let mut unknown_codec = fragment(0, 1, b"x");
        unknown_codec[FRAGMENT_HEADER - 1] = 3;
        assert_eq!(Packet::parse(&unknown_codec), None, "an unknown codec");
    }

    #[test]
    fn an_offer_and_a_choice_round_trip_and_hold_to_their_bounds() {
        let layers = [(1920, 1080), (1280, 720), (640, 360)];
        for offer in [
            Offer::new(Some(1), Some(42), &layers),
            Offer::new(None, None, &layers[..1]),
            Offer::new(Some(2), Some(u16::MAX - 1), &layers),
        ] {
            assert_eq!(
                Packet::parse(&written(Packet::Offer(offer))),
                Some(Packet::Offer(offer))
            );
        }
        let offer = Offer::new(Some(0), None, &[(8192, 4320), (1, 1), (2, 2), (3, 3)]);
        assert_eq!(
            offer.layers(),
            [(8192, 4320), (1, 1), (2, 2)],
            "three at most"
        );
        for (want, byte) in [
            (Want::Auto, 255),
            (Want::Layer(0), 0),
            (Want::Layer(2), 2),
            (Want::Nothing, 254),
        ] {
            let plain = written(Packet::Want(want));
            assert_eq!(plain, [WANT, byte], "its byte on the lane");
            assert_eq!(Packet::parse(&plain), Some(Packet::Want(want)));
        }
        let mut past = written(Packet::Offer(Offer::new(Some(0), None, &layers[..2])));
        past[1] = 2;
        for (bad, why) in [
            (past, "a layer past the offer"),
            (vec![OFFER, NONE, 0, 0], "no layers"),
            (vec![OFFER, NONE, 0, 0, 0, 1, 0], "a cut size"),
            (
                [&[OFFER, NONE, 0, 0][..], &[0, 1, 0, 1].repeat(4)].concat(),
                "four layers",
            ),
            (vec![WANT, MAX_LAYERS as u8], "a layer past the most"),
            (vec![WANT], "no layer"),
            (vec![WANT, 0, 0], "two"),
        ] {
            assert_eq!(Packet::parse(&bad), None, "{why}");
        }
    }

    #[test]
    fn a_fragment_takes_the_lanes_frame_number_and_nothing_else_changes() {
        let mut plain = fragment(0, 1, b"data");
        renumber(&mut plain, 0xdead_beef);
        let Some(Packet::Fragment(f)) = Packet::parse(&plain) else {
            panic!("a fragment")
        };
        assert_eq!((f.frame, f.data), (0xdead_beef, &b"data"[..]));
        let mut sound = written(Packet::Sound(Sound {
            frame: 1,
            data: b"x",
        }));
        let before = sound.clone();
        renumber(&mut sound, 9);
        assert_eq!(sound, before, "only a fragment");
    }

    #[test]
    fn the_small_packets_round_trip() {
        for p in [Packet::Keyframe, Packet::TooSlow, Packet::Upgrade] {
            assert_eq!(Packet::parse(&written(p)), Some(p));
        }
    }

    #[test]
    fn each_path_packet_carries_its_class_and_no_other_byte() {
        let all = [
            Via::Relay,
            Via::Direct(Reach::V4),
            Via::Direct(Reach::Lan),
            Via::Direct(Reach::V6),
        ];
        assert!(all.is_sorted(), "the owner's order: v6 > LAN > v4 > relay");
        for via in all {
            for p in [Packet::Punch(via), Packet::Answer(via), Packet::Path(via)] {
                let plain = written(p);
                assert_eq!(Packet::parse(&plain), Some(p));
                assert_eq!(Packet::parse(&plain[..1]), None, "no class");
                let long = [&plain[..], &[0]].concat();
                assert_eq!(Packet::parse(&long), None, "a byte past it");
            }
        }
        assert_eq!(Packet::parse(&[PUNCH, 4]), None, "no such class");
    }

    #[test]
    fn a_feedback_carries_each_arrival_and_each_miss() {
        let ago: Vec<u8> = [
            Some(Duration::from_millis(3)),
            None,
            Some(Duration::from_secs(60)),
        ]
        .into_iter()
        .flat_map(feedback_entry)
        .collect();
        let sent = written(Packet::Feedback(Feedback::new(u64::MAX, 7, &ago)));
        let Some(Packet::Feedback(f)) = Packet::parse(&sent) else {
            panic!("no feedback")
        };
        assert_eq!(f.now, 7);
        let got: Vec<_> = f.arrivals().collect();
        assert_eq!(
            got,
            [(u64::MAX, Some(12)), (0, None), (1, Some(MISSED - 1))]
        );

        let full = vec![0; 2 * MAX_REPORT];
        let most = written(Packet::Feedback(Feedback::new(0, 0, &full)));
        assert!(Packet::parse(&most).is_some());
        assert!(most.len() <= MAX_PLAIN);
        let over = [&most[..], &[0, 0]].concat();
        assert_eq!(Packet::parse(&over), None, "past MAX_REPORT");
    }

    #[test]
    fn a_nack_carries_its_numbers() {
        let seqs: Vec<u8> = [5, u64::MAX].into_iter().flat_map(nack_entry).collect();
        let sent = written(Packet::Nack(Nack::new(&seqs)));
        let Some(Packet::Nack(n)) = Packet::parse(&sent) else {
            panic!("no nack")
        };
        assert_eq!(n.seqs().collect::<Vec<_>>(), [5, u64::MAX]);
        let full = vec![0; 8 * MAX_NACK];
        let most = written(Packet::Nack(Nack::new(&full)));
        assert!(Packet::parse(&most).is_some() && most.len() <= MAX_PLAIN);
        let over = [&most[..], &[0; 8]].concat();
        assert_eq!(Packet::parse(&over), None, "past MAX_NACK");
        assert_eq!(Packet::parse(&[NACK]), None, "no numbers");
    }

    #[test]
    fn the_largest_sound_packet_round_trips_in_one_datagram() {
        let data = vec![7; MAX_SOUND];
        let sound = Packet::Sound(Sound {
            frame: 0xfeed_beef,
            data: &data,
        });
        let plain = written(sound);
        assert_eq!(Packet::parse(&plain), Some(sound));
        let mut datagram = Vec::new();
        Cipher::new(&[1; 32]).seal(1, 0, &plain, &mut datagram);
        assert_eq!(datagram.len(), MAX_DATAGRAM);
    }

    #[test]
    fn the_sharer_takes_the_best_codec_all_can_use_else_h264() {
        let set = |cs: &[Codec]| cs.iter().copied().collect::<Codecs>();
        let all = set(&Codec::BEST_FIRST);
        let mac = set(&[Codec::H264, Codec::H265]);
        let old = set(&[Codec::H264]);
        assert_eq!(choose(mac, vec![all, mac]), Codec::H265);
        assert_eq!(choose(all, [all]), Codec::Av1);
        let mut once = vec![all, old];
        assert_eq!(choose(all, once.drain(..)), Codec::H264, "one pass");
        assert_eq!(
            choose(mac, [mac, old]),
            Codec::H264,
            "one watcher lacks H.265"
        );
        assert_eq!(
            choose(set(&[Codec::Av1]), [set(&[Codec::H265])]),
            Codec::H264,
            "nothing in common"
        );
        assert_eq!(choose(mac, []), Codec::H265, "no watcher yet");
    }

    #[test]
    fn a_set_ignores_bits_no_codec_has() {
        let set: Codecs = crate::wire::from_slice(&[0b1111_1010], 1).unwrap();
        assert!(set.has(Codec::H265));
        assert!(!set.has(Codec::H264));
        assert!(!set.has(Codec::Av1));
    }

    #[test]
    fn ip_range_helpers_classify_global_v6_and_benchmarking_v4() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        for addr in ["2408:8000::1", "3fff::1"] {
            assert!(global_v6(ip(addr)), "{addr}");
        }
        for addr in [
            "2001:db8::1",
            "fdfe:dcba:9876::1",
            "fe80::1",
            "::1",
            "64:ff9b::1",
            "::ffff:8.8.8.8",
            "8.8.8.8",
        ] {
            assert!(!global_v6(ip(addr)), "{addr}");
        }
        for addr in ["198.18.0.1", "198.19.255.254", "::ffff:198.18.0.1"] {
            assert!(benchmarking_v4(ip(addr)), "{addr}");
        }
        for addr in ["198.17.255.255", "198.20.0.1", "192.168.1.1", "2408::1"] {
            assert!(!benchmarking_v4(ip(addr)), "{addr}");
        }
    }
}
