//! Blobs: chat pictures, avatars, icons and chat files, named by their
//! SHA-256; the link that carries their bytes; and the JPEG header a server
//! checks without decoding a pixel.

use std::fmt;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::key::{hex, parse_hex};
use crate::wire::Wire;

/// The largest chat picture. A 2048 px photo at q80 measured 254-427 KB,
/// so this leaves twice that for a detailed one.
pub const MAX_PICTURE: usize = 1024 * 1024;
/// The largest chat file, and so the largest blob.
pub const MAX_FILE: usize = 100 * 1024 * 1024;
/// The longest name of a chat file, in bytes, as most file systems take.
pub const MAX_FILE_NAME: usize = 255;
/// The longest side of a chat picture.
pub const MAX_SIDE: u16 = 2048;
/// The longest side of a chat picture's thumbnail.
pub const THUMB_SIDE: u16 = 480;
/// The width and the height of an avatar or icon.
pub const AVATAR_SIDE: u16 = 256;
/// The longest side of a share's still.
pub const STILL_SIDE: u16 = 480;
/// The longest side of a sticker.
pub const STICKER_SIDE: u16 = 320;
/// The largest sticker, a WebP. An animated emoji of 1.8 s measured
/// 256 KB.
pub const MAX_STICKER: usize = 512 * 1024;
/// The most bytes a sticker's pictures take decoded, at 4 a pixel. NSH on
/// iOS shows a moving picture as a still if they take over 64 MiB, and no
/// other app does so for less. The last 4 MiB are for the padding of the
/// rows, which it counts too.
pub const MAX_STICKER_DECODED: usize = 60 * 1024 * 1024;
/// The longest a moving sticker plays before it starts again.
pub const STICKER_TIME: Duration = Duration::from_secs(10);
/// The shortest one picture of a moving sticker shows: 20 a second.
pub const STICKER_FRAME: Duration = Duration::from_millis(50);
/// The largest JPEG of a share's still. It goes on the control link, which
/// carries every message, so it is half what a blob's thumbnail may be.
pub const MAX_STILL: usize = 32 * 1024;
/// The largest thumbnail, avatar or icon: about 3 times the measured ones.
pub const MAX_SMALL: usize = 64 * 1024;
/// The bytes in one `Data`, which must fit one message.
pub const PART: usize = 60 * 1024;
/// The blob links one session may have open: one to upload, one to
/// download images/avatars, and one to download large files so a large
/// file never blocks chat images.
pub const BLOB_LINKS: usize = 3;
/// The large `Get`s (`> MAX_PICTURE`) a server sends at once across every
/// link, and apart from them the large `Put`s it takes at once. When a
/// global `--blob-kbps` egress limit is set, paced `Get`s share up to
/// `BLOBS_IN_FLIGHT` permits across large and small blobs. Each large `Put`
/// waits in a file of up to `MAX_FILE`.
pub const BLOBS_IN_FLIGHT: usize = 8;
/// The small `Put`s (`<= MAX_PICTURE`) a server takes at once, and the
/// unpaced small `Get`s it sends at once, so slow large transfers never
/// starve avatars, icons, or chat pictures.
pub const SMALL_BLOBS_IN_FLIGHT: usize = 16;
/// A server takes one user's `Put`s from a budget that holds `PUT_BURST`
/// and refills one in each `PUT_REFILL`. A `Put` costs one for each
/// `MAX_PICTURE` it holds or begins. So a full budget takes two whole
/// `MAX_FILE`s and 10 chat pictures of two blobs each at once, and after
/// that one user puts 60 MiB a minute. One beyond waits until the budget
/// has refilled its cost: at most `PUT_REFILL` times that cost.
pub const PUT_BURST: usize = 2 * (MAX_FILE / MAX_PICTURE) + 20;
pub const PUT_REFILL: Duration = Duration::from_secs(1);
/// A server sends one user's blobs from a budget that holds `GET_BURST`
/// bytes and refills `GET_BYTES` in each `GET_WINDOW` (about 34 Mbit/s),
/// so a client in a loop cannot take all of its uplink. A full budget sends
/// two whole `MAX_FILE`s and 56 MiB of pictures at once. One beyond waits
/// until the budget has refilled its size.
pub const GET_BURST: usize = 256 * 1024 * 1024;
pub const GET_BYTES: usize = 256 * 1024 * 1024;
pub const GET_WINDOW: Duration = Duration::from_secs(60);
/// After `Found`, a server sends a blob's parts at this pace or faster, on
/// average: within `PART_TIME` for each part. A client gives up on a
/// `Get` that comes slower.
pub const PART_TIME: Duration = Duration::from_secs(40);

/// A blob's SHA-256, which names it on every server and in every cache.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Wire)]
pub struct Hash(pub [u8; 32]);

impl Hash {
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    /// Takes a blob's hash part by part, as its bytes come.
    pub fn hashing() -> Hashing {
        Hashing(Sha256::new())
    }

    /// 64 hex digits, either case, and nothing else.
    pub fn parse(text: &str) -> Option<Self> {
        parse_hex(text).map(Self)
    }
}

impl fmt::Display for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex(&self.0))
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hash({})", &hex(&self.0)[..8])
    }
}

/// A hash being taken; `Hash::hashing` starts one.
#[derive(Clone)]
pub struct Hashing(Sha256);

impl Hashing {
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    pub fn finish(self) -> Hash {
        Hash(self.0.finalize().into())
    }
}

/// What a reference uses a blob as. A server checks the use when a
/// message names the blob, not when the blob arrives, as one blob may
/// serve as more than one: a JPEG sent as a file may also be a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// A chat picture as sent.
    Full,
    /// A chat picture's thumbnail, which every client in the channel
    /// downloads.
    Thumb,
    /// A user's avatar, or a server's or a channel's icon.
    Avatar,
    /// A chat file: any bytes.
    File,
}

impl Purpose {
    /// Whether a blob of this size, in bytes, fits, with these sides for
    /// a JPEG; a blob that is no JPEG has no sides, which is 0 by 0.
    pub fn allows(self, width: u16, height: u16, size: usize) -> bool {
        let within = |side| width > 0 && height > 0 && width.max(height) <= side;
        let sides = match self {
            Self::Full => within(MAX_SIDE),
            Self::Thumb => within(THUMB_SIDE),
            Self::Avatar => width == AVATAR_SIDE && height == AVATAR_SIDE,
            Self::File => true,
        };
        sides && size <= self.largest()
    }

    /// The most bytes a blob of this use holds.
    pub fn largest(self) -> usize {
        match self {
            Self::Full => MAX_PICTURE,
            Self::Thumb | Self::Avatar => MAX_SMALL,
            Self::File => MAX_FILE,
        }
    }
}

/// A picture in a chat message. The sides are the full picture's, so a
/// client lays out its box before either blob arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Wire)]
pub struct Picture {
    pub full: Hash,
    pub thumb: Hash,
    pub width: u16,
    pub height: u16,
}

/// A file in a chat message. The size is the blob's, so a client shows it
/// before it fetches a byte.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Wire)]
pub struct ChatFile {
    pub hash: Hash,
    pub name: String,
    pub size: u32,
}

impl ChatFile {
    /// A size from 1 to `MAX_FILE`, and a name another device can save
    /// under: up to `MAX_FILE_NAME` bytes, no path, no control character,
    /// and not only dots and spaces.
    pub fn valid(&self) -> bool {
        let name = &self.name;
        (1..=MAX_FILE).contains(&(self.size as usize))
            && (1..=MAX_FILE_NAME).contains(&name.len())
            && !name
                .chars()
                .any(|c| c.is_control() || c == '/' || c == '\\')
            && name.chars().any(|c| c != '.' && c != ' ')
    }
}

/// From client to server on a link opened with `Open::Blobs`. The server
/// takes them one at a time, in order, so a client may send several
/// without waiting.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub enum BlobReq {
    Get(Hash),
    /// `size` bytes follow, in `Data` of `PART` bytes but the last. A size
    /// above `MAX_FILE` closes the link. A blob the server has already
    /// still sends its bytes, which saves a round trip.
    Put {
        hash: Hash,
        size: u32,
    },
    Data(Vec<u8>),
}

/// From server to client on a blob link: one answer per `Get` or `Put`,
/// in order.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub enum BlobReply {
    /// `size` bytes follow, as for a `Put`.
    Found {
        size: u32,
    },
    Missing,
    Data(Vec<u8>),
    /// The blob is kept: from now a session may name it.
    Stored,
    Refused(BlobRefusal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Wire)]
pub enum BlobRefusal {
    /// The bytes are not the ones the `Put` named.
    WrongHash,
}

/// The sides of a JPEG, read from its headers without decoding. Its
/// structure must be one a decoder can show: it starts with SOI, a
/// quantization table and exactly one frame header of 1 or 3 components
/// come before the first scan, that scan names only the frame's
/// components, and data follows it.
pub fn jpeg_dimensions(bytes: &[u8]) -> Option<(u16, u16)> {
    const DQT: u8 = 0xDB;
    const SOS: u8 = 0xDA;
    let [0xFF, 0xD8, ..] = bytes else { return None };
    let mut pos = 2;
    let mut tables = false;
    // The sides and the component ids.
    let mut frame: Option<((u16, u16), &[u8])> = None;
    loop {
        if *bytes.get(pos)? != 0xFF {
            return None;
        }
        // Any number of fill bytes may come before a marker.
        while *bytes.get(pos)? == 0xFF {
            pos += 1;
        }
        let marker = bytes[pos];
        pos += 1;
        match marker {
            // A stuffed byte, a second SOI, or the end before any scan.
            0x00 | 0xD8 | 0xD9 => return None,
            // Markers without a segment.
            0x01 | 0xD0..=0xD7 => continue,
            _ => {}
        }
        let len = usize::from(u16::from_be_bytes([*bytes.get(pos)?, *bytes.get(pos + 1)?]));
        let segment = bytes.get(pos..pos + len).filter(|_| len >= 2)?;
        if is_frame(marker) {
            let &[_, _, 8 | 12 | 16, h0, h1, w0, w1, n @ (1 | 3), ..] = segment else {
                return None;
            };
            let (height, width) = (u16::from_be_bytes([h0, h1]), u16::from_be_bytes([w0, w1]));
            if frame.is_some() || width == 0 || height == 0 || len != 8 + 3 * usize::from(n) {
                return None;
            }
            frame = Some(((width, height), &segment[8..]));
        }
        tables |= marker == DQT;
        if marker == SOS {
            let (sides, components) = frame.filter(|_| tables)?;
            let &[_, _, n, ref scan @ ..] = segment else {
                return None;
            };
            let n = usize::from(n);
            let named = scan.get(..2 * n)?;
            let of_frame = |id: &u8| components.chunks(3).any(|c| c[0] == *id);
            if !(1..=components.len() / 3).contains(&n)
                || len != 6 + 2 * n
                || !named.iter().step_by(2).all(of_frame)
            {
                return None;
            }
            // Data follows the scan header.
            bytes.get(pos + len)?;
            return Some(sides);
        }
        pos += len;
    }
}

/// Whether these bytes may be a share's still: a JPEG within `STILL_SIDE`
/// and `MAX_STILL`.
pub fn valid_still(jpeg: &[u8]) -> bool {
    jpeg.len() <= MAX_STILL && jpeg_dimensions(jpeg).is_some_and(|(w, h)| w.max(h) <= STILL_SIDE)
}

/// The start-of-frame markers, which give the image's sides: SOF0-SOF15
/// but DHT, JPG and DAC, which share the range.
fn is_frame(marker: u8) -> bool {
    matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A JPEG's headers and one byte of scan: enough for every check,
    /// though nothing can show it.
    fn jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
        out.extend_from_slice(&[1; 64]);
        out.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08]);
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
        out.extend_from_slice(&[0x00, 0xFF, 0xD9]);
        out
    }

    /// `jpeg` with its frame header for `components`, ids 1 up, and a
    /// scan that names `scan`.
    fn jpeg_of(components: u8, scan: &[u8]) -> Vec<u8> {
        let full = jpeg(64, 64);
        let frame = full.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        let mut out = full[..frame].to_vec();
        out.extend_from_slice(&[0xFF, 0xC0, 0x00, 8 + 3 * components, 0x08, 0, 64, 0, 64]);
        out.push(components);
        for id in 1..=components {
            out.extend_from_slice(&[id, 0x11, 0x00]);
        }
        let n_scan = u8::try_from(scan.len()).unwrap();
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 6 + 2 * n_scan, n_scan]);
        for id in scan {
            out.extend_from_slice(&[*id, 0x00]);
        }
        out.extend_from_slice(&[0x00, 0x3F, 0x00, 0x00, 0xFF, 0xD9]);
        out
    }

    #[test]
    fn a_hash_is_the_sha_256_of_the_bytes() {
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(Hash::of(b"abc").to_string(), abc);
        assert_eq!(Hash::parse(&abc.to_uppercase()), Some(Hash::of(b"abc")));
        assert_eq!(Hash::parse(&abc[1..]), None);
        let mut parts = Hash::hashing();
        parts.update(b"a");
        parts.update(b"bc");
        assert_eq!(parts.finish(), Hash::of(b"abc"));
    }

    #[test]
    fn the_sides_come_from_a_frame_header_that_a_scan_follows() {
        assert_eq!(jpeg_dimensions(&jpeg(2048, 1152)), Some((2048, 1152)));
        // Fill bytes before a marker, and a progressive frame.
        let mut padded = vec![0xFF, 0xD8, 0xFF, 0xFF];
        padded.extend_from_slice(&jpeg(320, 240)[3..]);
        let frame = padded.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        padded[frame + 1] = 0xC2;
        assert_eq!(jpeg_dimensions(&padded), Some((320, 240)));
        let full = jpeg(256, 256);
        let scan = full.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
        // A Huffman table is not a frame, and a scan needs one before it.
        let frame = full.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        let mut no_frame = full.clone();
        no_frame[frame + 1] = 0xC4;
        for bad in [
            &b""[..],
            b"\x89PNG\r\n\x1a\n",
            &jpeg(0, 256),
            &jpeg(256, 0),
            &full[..scan],
            &full[..scan + 10],
            &no_frame,
            &[0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x20, 0x00],
            &[0xFF, 0xD8, 0xFF, 0xD9],
        ] {
            assert_eq!(jpeg_dimensions(bad), None, "{bad:02x?}");
        }
    }

    #[test]
    fn a_still_is_a_jpeg_within_its_sides_and_size() {
        assert!(valid_still(&jpeg(STILL_SIDE, 270)));
        assert!(valid_still(&jpeg(222, STILL_SIDE)));
        assert!(!valid_still(&jpeg(STILL_SIDE + 1, 270)));
        assert!(!valid_still(&jpeg(222, STILL_SIDE + 1)));
        assert!(!valid_still(b"\x89PNG\r\n\x1a\n"));
        let mut full = jpeg(STILL_SIDE, 270);
        full.resize(MAX_STILL, 0);
        assert!(valid_still(&full));
        full.push(0);
        assert!(!valid_still(&full));
    }

    /// A decoder needs a quantization table, one frame of gray or color,
    /// and a scan of that frame's components; without them the server
    /// would keep a picture nothing shows.
    #[test]
    fn a_jpeg_that_nothing_could_decode_has_no_sides() {
        assert_eq!(jpeg_dimensions(&jpeg_of(1, &[1])), Some((64, 64)));
        assert_eq!(jpeg_dimensions(&jpeg_of(3, &[1, 2, 3])), Some((64, 64)));
        // A progressive picture's first scan may name fewer.
        assert_eq!(jpeg_dimensions(&jpeg_of(3, &[1])), Some((64, 64)));
        let full = jpeg(64, 64);
        let frame = full.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        let no_tables = [&full[..2], &full[frame..]].concat();
        let sof = &full[frame..frame + 13];
        let two_frames = [&full[..frame], sof, &full[frame..]].concat();
        let mut short_frame = full.clone();
        short_frame[frame + 3] = 0x0C;
        short_frame.insert(frame + 13, 0);
        let mut long_scan = jpeg_of(1, &[1]);
        let scan = long_scan
            .windows(2)
            .position(|w| w == [0xFF, 0xDA])
            .unwrap();
        long_scan[scan + 3] += 1;
        long_scan.insert(scan + 10, 0);
        for (bad, why) in [
            (no_tables, "no quantization table"),
            (two_frames, "a second frame"),
            (short_frame, "a frame header of another length"),
            (long_scan, "a scan header of another length"),
            (jpeg_of(0, &[]), "no components"),
            (jpeg_of(2, &[1, 2]), "two components"),
            (jpeg_of(1, &[2]), "a scan of a component the frame lacks"),
            (
                jpeg_of(1, &[1, 1]),
                "a scan of more components than the frame",
            ),
            (jpeg_of(3, &[]), "a scan of no component"),
        ] {
            assert_eq!(jpeg_dimensions(&bad), None, "{why}");
        }
    }

    #[test]
    fn each_purpose_has_its_bounds() {
        let small = MAX_SMALL;
        assert!(Purpose::Avatar.allows(256, 256, small));
        assert!(!Purpose::Avatar.allows(255, 256, 100));
        assert!(!Purpose::Avatar.allows(256, 255, 100));
        assert!(!Purpose::Avatar.allows(256, 256, small + 1));
        assert!(Purpose::Thumb.allows(480, 270, small));
        assert!(Purpose::Thumb.allows(270, 480, small));
        assert!(!Purpose::Thumb.allows(481, 270, 100));
        assert!(!Purpose::Thumb.allows(480, 270, small + 1));
        assert!(Purpose::Full.allows(2048, 2048, MAX_PICTURE));
        assert!(!Purpose::Full.allows(100, 2049, 100));
        assert!(!Purpose::Full.allows(100, 100, MAX_PICTURE + 1));
        assert!(!Purpose::Full.allows(0, 0, 100), "no JPEG");
        assert!(Purpose::File.allows(0, 0, MAX_FILE));
        assert!(Purpose::File.allows(4000, 3000, MAX_FILE), "any JPEG too");
        assert!(!Purpose::File.allows(0, 0, MAX_FILE + 1));
    }

    #[test]
    fn a_chat_file_has_a_size_and_a_name_any_device_saves_under() {
        let file = |name: &str, size: usize| ChatFile {
            hash: Hash([1; 32]),
            name: name.into(),
            size: size as u32,
        };
        assert!(file("报告 v2.pdf", 1).valid());
        assert!(file(&"a".repeat(MAX_FILE_NAME), MAX_FILE).valid());
        assert!(file(".bashrc", 10).valid());
        for (name, size) in [
            ("a.txt", 0),
            ("a.txt", MAX_FILE + 1),
            ("", 10),
            (&"名".repeat(86), 10),
            ("../a.txt", 10),
            ("a\\b.txt", 10),
            ("a\nb.txt", 10),
            ("..", 10),
            (" . ", 10),
        ] {
            assert!(!file(name, size).valid(), "{name:?} of {size}");
        }
    }

    #[test]
    fn a_full_part_fits_one_message() {
        let req = BlobReq::Data(vec![0xFF; PART]);
        let reply = BlobReply::Data(vec![0xFF; PART]);
        assert!(crate::link::fits(&req));
        assert!(crate::link::fits(&reply));
    }
}
