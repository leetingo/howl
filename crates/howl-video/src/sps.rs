//! The picture size a stream names in itself: Android and Windows start
//! their decoders at it, and a watch tells its picture's shape by it.

use crate::obu::{self, SequenceHeader};
use crate::{Codec, annexb};

/// The size in pixels that a keyframe's parameter sets or AV1 sequence
/// header name; `None` for a frame that names none.
pub fn of_keyframe(codec: Codec, data: &[u8]) -> Option<(u32, u32)> {
    match codec {
        Codec::H264 | Codec::H265 => size(codec, &annexb::units(data)),
        Codec::Av1 => {
            let obus = obu::obus(data)?;
            let header = obus.iter().find(|o| o.kind == obu::SEQUENCE_HEADER)?;
            let header = SequenceHeader::parse(header.payload)?;
            Some((header.width, header.height)).filter(sane)
        }
    }
}

/// The stream is another user's: a side of no pixels, or of more than twice
/// what a share is made at (`size::fit`), comes from a damaged one.
fn sane(&(width, height): &(u32, u32)) -> bool {
    let side = 1..=16_384;
    side.contains(&width) && side.contains(&height)
}

/// The size in pixels, after the cropping, that the SPS among `params`
/// names; `None` for AV1, which its sequence header names, or a stream
/// without a readable SPS.
pub(crate) fn size(codec: Codec, params: &[&[u8]]) -> Option<(u32, u32)> {
    match codec {
        Codec::H264 => (params.iter())
            .find(|u| u.first().is_some_and(|h| h & 0x1f == 7))
            .and_then(|u| h264(u)),
        Codec::H265 => (params.iter())
            .find(|u| u.first().is_some_and(|h| h >> 1 & 0x3f == 33))
            .and_then(|u| h265(u)),
        Codec::Av1 => None,
    }
    .filter(sane)
}

/// The bits of a NAL unit's payload, without its emulation prevention.
struct Bits {
    bytes: Vec<u8>,
    at: usize,
}

impl Bits {
    fn new(unit: &[u8]) -> Self {
        let mut bytes = Vec::with_capacity(unit.len());
        let mut zeros = 0;
        for &b in unit {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            bytes.push(b);
        }
        Self { bytes, at: 0 }
    }

    fn bit(&mut self) -> Option<u32> {
        let byte = self.bytes.get(self.at / 8)?;
        let bit = byte >> (7 - self.at % 8) & 1;
        self.at += 1;
        Some(u32::from(bit))
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0, |v, _| Some(v << 1 | self.bit()?))
    }

    fn skip(&mut self, n: usize) {
        self.at += n;
    }

    /// Exp-Golomb, unsigned.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1 << zeros) - 1 + self.bits(zeros)?)
    }

    /// Exp-Golomb, signed.
    fn se(&mut self) -> Option<i32> {
        let v = self.ue()?;
        let magnitude = v.div_ceil(2) as i32;
        Some(if v % 2 == 1 { magnitude } else { -magnitude })
    }
}

/// H.264 7.3.2.1.1, from the NAL header on.
fn h264(unit: &[u8]) -> Option<(u32, u32)> {
    let mut b = Bits::new(unit);
    b.skip(8);
    let profile = b.bits(8)?;
    b.skip(16);
    b.ue()?;
    let mut chroma = 1;
    let mut separate = false;
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma = b.ue()?;
        if chroma == 3 {
            separate = b.bit()? == 1;
        }
        b.ue()?;
        b.ue()?;
        b.skip(1);
        if b.bit()? == 1 {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if b.bit()? == 1 {
                    scaling_list(&mut b, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    b.ue()?;
    match b.ue()? {
        0 => {
            b.ue()?;
        }
        1 => {
            b.skip(1);
            b.se()?;
            b.se()?;
            for _ in 0..b.ue()? {
                b.se()?;
            }
        }
        _ => {}
    }
    b.ue()?;
    b.skip(1);
    let width_mbs = b.ue()? + 1;
    let height_units = b.ue()? + 1;
    let frames_only = b.bit()?;
    if frames_only == 0 {
        b.skip(1);
    }
    b.skip(1);
    let crop = if b.bit()? == 1 {
        [b.ue()?, b.ue()?, b.ue()?, b.ue()?]
    } else {
        [0; 4]
    };
    let lines = 2 - frames_only;
    let (unit_x, unit_y) = match (chroma, separate) {
        (0, _) | (3, true) => (1, lines),
        (1, _) => (2, 2 * lines),
        (2, _) => (2, lines),
        _ => (1, lines),
    };
    Some((
        cropped(width_mbs, 16, crop[0], crop[1], unit_x)?,
        cropped(height_units, 16 * lines, crop[2], crop[3], unit_y)?,
    ))
}

/// `count` blocks of `block` pixels without `unit` pixels for each of the
/// two crops; `None` for what no u32 holds.
fn cropped(count: u32, block: u32, start: u32, end: u32, unit: u32) -> Option<u32> {
    (count.checked_mul(block)?).checked_sub(start.checked_add(end)?.checked_mul(unit)?)
}

fn scaling_list(b: &mut Bits, size: usize) -> Option<()> {
    let (mut last, mut next) = (8_i32, 8);
    for _ in 0..size {
        if next != 0 {
            next = last.wrapping_add(b.se()?) & 0xff;
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

/// H.265 7.3.2.2.1, from the NAL header on.
fn h265(unit: &[u8]) -> Option<(u32, u32)> {
    let mut b = Bits::new(unit);
    b.skip(16 + 4);
    let sub_layers = b.bits(3)? as usize;
    b.skip(1);
    // profile_tier_level: the general profile and level, then each sub
    // layer's, as present.
    b.skip(88 + 8);
    let mut present = Vec::with_capacity(sub_layers);
    for _ in 0..sub_layers {
        present.push((b.bit()?, b.bit()?));
    }
    if sub_layers > 0 {
        b.skip(2 * (8 - sub_layers));
    }
    for (profile, level) in present {
        b.skip(88 * profile as usize + 8 * level as usize);
    }
    b.ue()?;
    let chroma = b.ue()?;
    if chroma == 3 {
        b.skip(1);
    }
    let width = b.ue()?;
    let height = b.ue()?;
    let crop = if b.bit()? == 1 {
        [b.ue()?, b.ue()?, b.ue()?, b.ue()?]
    } else {
        [0; 4]
    };
    let (unit_x, unit_y) = match chroma {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    };
    Some((
        cropped(width, 1, crop[0], crop[1], unit_x)?,
        cropped(height, 1, crop[2], crop[3], unit_y)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_golomb_reads_past_emulation_prevention() {
        // 0x00 0x00 0x03 0x01: the 3 is no data.
        let mut b = Bits::new(&[0x00, 0x00, 0x03, 0x01, 0b1110_0000]);
        assert_eq!(b.bits(24), Some(1));
        assert_eq!(b.ue(), Some(0));
        assert_eq!(b.ue(), Some(0));
        assert_eq!(b.se(), Some(0));
        let mut b = Bits::new(&[0b0010_0011, 0b0000_0000]);
        assert_eq!(b.ue(), Some(3));
        assert_eq!(b.se(), Some(-1));
    }

    #[test]
    fn a_unit_cut_short_names_no_size() {
        assert_eq!(size(Codec::H264, &[&[0x67, 0x64, 0x00]]), None);
        assert_eq!(size(Codec::H265, &[&[0x42, 0x01, 0x01]]), None);
        assert_eq!(size(Codec::H264, &[&[0x68, 0xee]]), None, "no SPS");
    }

    #[test]
    fn the_largest_share_is_sane() {
        assert!(sane(&(8192, 4320)) && sane(&(4320, 8192)) && sane(&(2, 2)));
    }

    #[test]
    fn an_av1_header_names_a_sane_size_or_none() {
        // Sides of 16 bits: 64 pixels, then 65,536.
        let small = [0x0a, 9, 8, 0x3f, 0xc0, 0x0f, 0xc0, 0x0f, 0xc0, 0, 0x80];
        assert_eq!(of_keyframe(Codec::Av1, &small), Some((64, 64)));
        let large = [0x0a, 9, 8, 0x3f, 0xff, 0xff, 0xff, 0xff, 0xc0, 0, 0x80];
        assert_eq!(of_keyframe(Codec::Av1, &large), None);
    }

    #[test]
    fn a_scaling_list_takes_any_delta() {
        // se(v) at its largest.
        let mut b = Bits::new(&[0, 0, 0, 1, 0xff, 0xff, 0xff, 0xfc]);
        assert_eq!(scaling_list(&mut b, 1), Some(()));
    }

    /// Runs `check` on `runs` copies of `data`, each with 1 to 4 edits in
    /// its first 100 bytes, which hold the size: the same edits in every
    /// run of the test.
    fn damaged(data: &[u8], runs: usize, check: impl Fn(&[u8])) {
        let mut x = 0x9E37_79B9_7F4A_7C15_u64;
        let mut below = |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n as u64) as usize
        };
        for _ in 0..runs {
            let mut data = data.to_vec();
            for _ in 0..=below(4) {
                let at = below(100);
                match below(4) {
                    0 => data[at] ^= 1 << below(8),
                    1 => data[at] = [0, 1, 0x7f, 0x80, 0xff][below(5)],
                    2 => drop(data.remove(at)),
                    _ => data.insert(at, [0, below(256) as u8][below(2)]),
                }
            }
            check(&data);
        }
    }

    #[test]
    fn a_damaged_keyframe_names_a_sane_size_or_none() {
        let streams: [(Codec, &[u8]); 4] = [
            (Codec::H264, &include_bytes!("../tests/h264.264")[..160]),
            (Codec::H264, include_bytes!("../tests/bars-709.h264")),
            (Codec::H265, &include_bytes!("../tests/h265.265")[..160]),
            // Whole: a unit that ends early names no size.
            (Codec::Av1, include_bytes!("../tests/av1-small.obu")),
        ];
        for (codec, data) in streams {
            assert!(of_keyframe(codec, data).is_some(), "{codec:?}");
            damaged(data, 50_000, |data| {
                if let Some((w, h)) = of_keyframe(codec, data) {
                    let fits = (1..=16_384).contains(&w.min(h)) && w.max(h) <= 16_384;
                    assert!(fits, "{codec:?} {w}x{h}: {data:02x?}");
                }
            });
        }
    }
}
