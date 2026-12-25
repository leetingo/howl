//! AV1 frames travel as temporal units of OBUs in the low-overhead format
//! (AV1 spec 5.2). VideoToolbox takes ISOBMFF samples: the same OBUs
//! without temporal delimiters, and the sequence header in an `av1C` atom
//! of the format (AV1-ISOBMFF 2.3, 2.4).

pub const SEQUENCE_HEADER: u8 = 1;
pub const TEMPORAL_DELIMITER: u8 = 2;

/// One OBU: `bytes` is all of it, header and size included, and
/// `payload` its tail after them.
pub struct Obu<'a> {
    pub kind: u8,
    pub bytes: &'a [u8],
    pub payload: &'a [u8],
}

/// The OBUs of `data`. `None` unless each one has its size field and ends
/// within `data`.
pub fn obus(data: &[u8]) -> Option<Vec<Obu<'_>>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let rest = &data[at..];
        let head = rest[0];
        let (forbidden, kind, extension, sized) =
            (head >> 7, (head >> 3) & 0xf, head & 4 != 0, head & 2 != 0);
        if forbidden != 0 || !sized {
            return None;
        }
        let start = 1 + usize::from(extension);
        let (size, read) = leb128(rest.get(start..)?)?;
        let end = (start + read).checked_add(size)?;
        out.push(Obu {
            kind,
            bytes: rest.get(..end)?,
            payload: &rest[start + read..end],
        });
        at += end;
    }
    Some(out)
}

/// An AV1 frame for VideoToolbox: its sequence headers, and its other OBUs
/// as one sample, which keeps the sequence headers but drops the temporal
/// delimiters, as ISOBMFF samples carry none.
pub fn to_sample(data: &[u8]) -> Option<(Vec<&[u8]>, Vec<u8>)> {
    let mut headers = Vec::new();
    let mut sample = Vec::with_capacity(data.len());
    for obu in obus(data)? {
        match obu.kind {
            TEMPORAL_DELIMITER => continue,
            SEQUENCE_HEADER => headers.push(obu.bytes),
            _ => {}
        }
        sample.extend_from_slice(obu.bytes);
    }
    Some((headers, sample))
}

/// A keyframe's temporal unit that decodes with nothing before it: one
/// with no sequence header of its own gets the one in `header`, OBUs or an
/// `av1C` atom's body, after its temporal delimiter. A unit that does not
/// parse stays as it is, as does one with a header that does not.
pub fn with_sequence_header(unit: Vec<u8>, header: impl FnOnce() -> Option<Vec<u8>>) -> Vec<u8> {
    let whole = || {
        let all = obus(&unit)?;
        if all.iter().any(|o| o.kind == SEQUENCE_HEADER) {
            return None;
        }
        let header = header()?;
        // An av1C body: its marker and version, then 3 bytes, then its OBUs.
        let config = match header.first() {
            Some(0x81) => header.get(4..)?,
            _ => &header[..],
        };
        let found = obus(config)?;
        let seq = found.iter().find(|o| o.kind == SEQUENCE_HEADER)?;
        let lead = (all.iter())
            .take_while(|o| o.kind == TEMPORAL_DELIMITER)
            .count();
        let parts = (all[..lead].iter().map(|o| o.bytes))
            .chain([seq.bytes])
            .chain(all[lead..].iter().map(|o| o.bytes));
        Some(parts.flatten().copied().collect())
    };
    whole().unwrap_or(unit)
}

/// What the `av1C` atom and the format take from a sequence header.
#[derive(Debug, PartialEq, Eq)]
pub struct SequenceHeader {
    pub profile: u8,
    pub level: u8,
    pub tier: bool,
    pub high_bitdepth: bool,
    pub twelve_bit: bool,
    pub monochrome: bool,
    pub subsampling_x: bool,
    pub subsampling_y: bool,
    pub chroma_sample_position: u8,
    pub width: u32,
    pub height: u32,
}

impl SequenceHeader {
    /// Parses a sequence header OBU's payload (AV1 spec 5.5). Each field
    /// is read, as the color config comes after the variable-length ones.
    pub fn parse(payload: &[u8]) -> Option<Self> {
        let mut r = Bits {
            data: payload,
            at: 0,
        };
        let profile = r.bits(3)? as u8;
        let _still_picture = r.flag()?;
        let reduced = r.flag()?;
        let (level, tier);
        if reduced {
            level = r.bits(5)? as u8;
            tier = false;
        } else {
            let mut buffer_delay_bits = 0;
            let mut decoder_model = false;
            if r.flag()? {
                // timing_info
                r.bits(32)?;
                r.bits(32)?;
                if r.flag()? {
                    r.uvlc()?;
                }
                decoder_model = r.flag()?;
                if decoder_model {
                    buffer_delay_bits = r.bits(5)? + 1;
                    r.bits(32)?;
                    r.bits(5)?;
                    r.bits(5)?;
                }
            }
            let display_delay = r.flag()?;
            let points = r.bits(5)? + 1;
            let mut first = None;
            for _ in 0..points {
                r.bits(12)?;
                let level = r.bits(5)? as u8;
                let tier = level > 7 && r.flag()?;
                first.get_or_insert((level, tier));
                if decoder_model && r.flag()? {
                    r.bits(buffer_delay_bits)?;
                    r.bits(buffer_delay_bits)?;
                    r.flag()?;
                }
                if display_delay && r.flag()? {
                    r.bits(4)?;
                }
            }
            (level, tier) = first?;
        }
        let width_bits = r.bits(4)? + 1;
        let height_bits = r.bits(4)? + 1;
        let width = r.bits(width_bits)? + 1;
        let height = r.bits(height_bits)? + 1;
        if !reduced && r.flag()? {
            // delta_frame_id_length_minus_2, additional_frame_id_length_minus_1
            r.bits(4)?;
            r.bits(3)?;
        }
        // use_128x128_superblock, enable_filter_intra, enable_intra_edge_filter
        r.bits(3)?;
        if !reduced {
            // enable_interintra_compound, enable_masked_compound,
            // enable_warped_motion, enable_dual_filter
            r.bits(4)?;
            let order_hint = r.flag()?;
            if order_hint {
                // enable_jnt_comp, enable_ref_frame_mvs
                r.bits(2)?;
            }
            let screen_content = r.flag()? || r.flag()?;
            if screen_content && !r.flag()? {
                // seq_force_integer_mv
                r.flag()?;
            }
            if order_hint {
                r.bits(3)?;
            }
        }
        // enable_superres, enable_cdef, enable_restoration
        r.bits(3)?;

        // color_config
        let high_bitdepth = r.flag()?;
        let twelve_bit = profile == 2 && high_bitdepth && r.flag()?;
        let monochrome = profile != 1 && r.flag()?;
        let (mut primaries, mut transfer, mut matrix) = (2, 2, 2);
        if r.flag()? {
            (primaries, transfer, matrix) = (r.bits(8)?, r.bits(8)?, r.bits(8)?);
        }
        let (subsampling_x, subsampling_y, chroma_sample_position) = if monochrome {
            // color_range
            r.flag()?;
            (true, true, 0)
        } else if (primaries, transfer, matrix) == (1, 13, 0) {
            // sRGB is full range 4:4:4 and says so by these alone.
            (false, false, 0)
        } else {
            r.flag()?;
            let (x, y) = match profile {
                0 => (true, true),
                1 => (false, false),
                _ if twelve_bit => {
                    let x = r.flag()?;
                    (x, x && r.flag()?)
                }
                _ => (true, false),
            };
            (x, y, if x && y { r.bits(2)? as u8 } else { 0 })
        };
        if !monochrome {
            // separate_uv_delta_q
            r.flag()?;
        }
        // film_grain_params_present
        r.flag()?;
        // trailing_one_bit: a header read with a wrong length of fields
        // would give the atom wrong values.
        if !r.flag()? {
            return None;
        }
        Some(Self {
            profile,
            level,
            tier,
            high_bitdepth,
            twelve_bit,
            monochrome,
            subsampling_x,
            subsampling_y,
            chroma_sample_position,
            width,
            height,
        })
    }

    /// The `av1C` atom's body (AV1-ISOBMFF 2.3.3) with `obu`, this
    /// header's whole OBU, as its config OBUs.
    pub fn config(&self, obu: &[u8]) -> Vec<u8> {
        let bit = |b: bool, shift: u8| u8::from(b) << shift;
        let mut out = vec![
            // marker, version 1
            0x81,
            self.profile << 5 | self.level,
            bit(self.tier, 7)
                | bit(self.high_bitdepth, 6)
                | bit(self.twelve_bit, 5)
                | bit(self.monochrome, 4)
                | bit(self.subsampling_x, 3)
                | bit(self.subsampling_y, 2)
                | self.chroma_sample_position,
            // no initial presentation delay
            0,
        ];
        out.extend_from_slice(obu);
        out
    }
}

/// A value of up to 8 bytes, 7 bits each, and its length (AV1 spec 4.10.5).
fn leb128(data: &[u8]) -> Option<(usize, usize)> {
    let mut value = 0u64;
    for (i, &byte) in data.iter().take(8).enumerate() {
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((usize::try_from(u32::try_from(value).ok()?).ok()?, i + 1));
        }
    }
    None
}

/// Reads bits from the most significant down.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut value = 0;
        for _ in 0..n {
            let byte = self.data.get(self.at / 8)?;
            value = value << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Some(value)
    }

    fn flag(&mut self) -> Option<bool> {
        Some(self.bits(1)? == 1)
    }

    /// AV1 spec 4.10.3.
    fn uvlc(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
        }
        if zeros >= 32 {
            return Some(u32::MAX);
        }
        Some(self.bits(zeros)? + ((1u64 << zeros) - 1) as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &[u8] = include_bytes!("../tests/av1.obu");

    /// Packs (value, bit count) fields, most significant bit first.
    fn pack(fields: &[(u32, u32)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut n = 0;
        for &(value, width) in fields {
            for i in (0..width).rev() {
                if n % 8 == 0 {
                    out.push(0);
                }
                let bit = (value >> i & 1) as u8;
                *out.last_mut().unwrap() |= bit << (7 - n % 8);
                n += 1;
            }
        }
        out
    }

    fn header(kind: u8, payload: &[u8]) -> Vec<u8> {
        [&[kind << 3 | 2, payload.len() as u8][..], payload].concat()
    }

    #[test]
    fn the_fixture_s_sequence_header_parses() {
        let all = obus(FIXTURE).unwrap();
        assert_eq!(all[0].kind, TEMPORAL_DELIMITER);
        assert_eq!(all[1].kind, SEQUENCE_HEADER);
        let seq = SequenceHeader::parse(all[1].payload).unwrap();
        assert_eq!(
            seq,
            SequenceHeader {
                profile: 0,
                level: 0,
                tier: false,
                high_bitdepth: false,
                twelve_bit: false,
                monochrome: false,
                subsampling_x: true,
                subsampling_y: true,
                chroma_sample_position: 0,
                width: 160,
                height: 90,
            }
        );
        let config = seq.config(all[1].bytes);
        assert_eq!(config[..4], [0x81, 0x00, 0x0c, 0x00]);
        assert_eq!(&config[4..], all[1].bytes);
    }

    #[test]
    fn a_sample_drops_temporal_delimiters_and_keeps_the_rest() {
        let td = header(TEMPORAL_DELIMITER, &[]);
        let seq = header(SEQUENCE_HEADER, &[1, 2, 3]);
        let frame = header(6, &[4, 5]);
        let unit = [td.clone(), seq.clone(), frame.clone()].concat();
        let (headers, sample) = to_sample(&unit).unwrap();
        assert_eq!(headers, [&seq[..]]);
        assert_eq!(sample, [seq, frame.clone()].concat());

        let unit = [td, frame.clone()].concat();
        let (headers, sample) = to_sample(&unit).unwrap();
        assert!(headers.is_empty(), "a frame without a sequence header");
        assert_eq!(sample, frame);
    }

    #[test]
    fn a_keyframe_without_a_sequence_header_gets_the_header_s_after_its_delimiter() {
        let td = header(TEMPORAL_DELIMITER, &[]);
        let seq = header(SEQUENCE_HEADER, &[1, 2, 3]);
        let frame = header(6, &[4, 5]);
        let whole = [td.clone(), seq.clone(), frame.clone()].concat();
        let bare = [td, frame].concat();
        let from_obus = with_sequence_header(bare.clone(), || Some(seq.clone()));
        assert_eq!(from_obus, whole);
        let av1c = [&[0x81, 0, 0x0c, 0][..], &seq].concat();
        let from_av1c = with_sequence_header(bare, || Some(av1c));
        assert_eq!(from_av1c, whole);
        let kept = with_sequence_header(whole.clone(), || panic!("not asked"));
        assert_eq!(kept, whole);
        let cut = whole[..whole.len() - 1].to_vec();
        let kept = with_sequence_header(cut.clone(), || Some(seq));
        assert_eq!(kept, cut, "one that does not parse");
    }

    #[test]
    fn obus_without_a_size_or_past_the_end_are_refused() {
        assert!(obus(&FIXTURE[..FIXTURE.len() - 1]).is_none());
        assert!(obus(&[2 << 3, 0]).is_none(), "no size field");
        assert!(obus(&[0x80 | 2 << 3 | 2, 0]).is_none(), "forbidden bit");
        assert!(obus(&[2 << 3 | 2, 0x80]).is_none(), "a cut size");
        let long = [&[2 << 3 | 2][..], &[0x80; 8], &[0]].concat();
        assert!(obus(&long).is_none(), "a size of more than 8 bytes");
        // An extension byte sits between the header and the size.
        let extended = obus(&[2 << 3 | 4 | 2, 0x08, 1, 9]).unwrap();
        assert_eq!(extended[0].payload, [9]);
    }

    #[test]
    fn a_cut_sequence_header_is_refused() {
        let seq = &obus(FIXTURE).unwrap()[1];
        for n in 0..seq.payload.len() {
            assert_eq!(SequenceHeader::parse(&seq.payload[..n]), None, "{n} bytes");
        }
        let mut shifted = seq.payload.to_vec();
        *shifted.last_mut().unwrap() &= !1;
        assert_eq!(
            SequenceHeader::parse(&shifted),
            None,
            "no trailing one bit where the fields end"
        );
    }

    /// A reduced still picture header, then `color`, film grain and the
    /// trailing bit.
    fn reduced(profile: u32, color: &[(u32, u32)]) -> Option<SequenceHeader> {
        let head = [
            (profile, 3),
            (1, 1),
            (1, 1),
            (9, 5),
            (9, 4),
            (9, 4),
            (639, 10),
            (479, 10),
            (0b101, 3),
            (0, 3),
        ];
        SequenceHeader::parse(&pack(&[&head[..], color, &[(0, 1), (1, 1)]].concat()))
    }

    #[test]
    fn a_reduced_still_picture_header_parses() {
        // 8-bit, color, not described, limited range, chroma position 1,
        // separate_uv_delta_q.
        let seq = reduced(0, &[(0, 1), (0, 1), (0, 1), (0, 1), (1, 2), (0, 1)]).unwrap();
        assert_eq!((seq.profile, seq.level, seq.tier), (0, 9, false));
        assert_eq!((seq.width, seq.height), (640, 480));
        assert!(seq.subsampling_x && seq.subsampling_y);
        assert_eq!(seq.chroma_sample_position, 1);

        // Monochrome: the color range, and nothing about chroma.
        let mono = reduced(0, &[(0, 1), (1, 1), (0, 1), (1, 1)]).unwrap();
        assert!(mono.monochrome && mono.subsampling_x && mono.subsampling_y);

        // Profile 1 sRGB: 4:4:4 with no color range read.
        let srgb = reduced(1, &[(0, 1), (1, 1), (1, 8), (13, 8), (0, 8), (0, 1)]).unwrap();
        assert!(!srgb.monochrome && !srgb.subsampling_x && !srgb.subsampling_y);
        assert_eq!((srgb.width, srgb.height), (640, 480));
    }

    #[test]
    fn timing_decoder_model_and_operating_points_are_read_past() {
        let payload = pack(&[
            (2, 3),
            (0, 1),
            (0, 1),
            // timing_info: ticks, time scale, equal interval of uvlc 4
            (1, 1),
            (1001, 32),
            (60000, 32),
            (1, 1),
            (0b00101, 5),
            // decoder_model_info: a 10-bit buffer delay
            (1, 1),
            (9, 5),
            (1, 32),
            (4, 5),
            (4, 5),
            // initial_display_delay_present, two operating points
            (1, 1),
            (1, 5),
            (0x103, 12),
            (12, 5),
            (1, 1),
            (1, 1),
            (100, 10),
            (200, 10),
            (0, 1),
            (1, 1),
            (3, 4),
            (0x101, 12),
            (4, 5),
            (0, 1),
            (0, 1),
            // 1920x1080, frame ids
            (11, 4),
            (11, 4),
            (1919, 12),
            (1079, 12),
            (1, 1),
            (4, 4),
            (2, 3),
            (0, 3),
            // compound tools, order hint and its tools, screen content
            // forced on, integer mv forced on, order hint bits
            (0, 4),
            (1, 1),
            (0b11, 2),
            (0, 1),
            (1, 1),
            (0, 1),
            (1, 1),
            (6, 3),
            (0, 3),
            // 12-bit 4:2:2, BT.2020 PQ, limited range
            (1, 1),
            (1, 1),
            (0, 1),
            (1, 1),
            (9, 8),
            (16, 8),
            (9, 8),
            (0, 1),
            (1, 1),
            (0, 1),
            (1, 1),
            (0, 1),
            (1, 1),
        ]);
        let seq = SequenceHeader::parse(&payload).unwrap();
        assert_eq!(
            seq,
            SequenceHeader {
                profile: 2,
                level: 12,
                tier: true,
                high_bitdepth: true,
                twelve_bit: true,
                monochrome: false,
                subsampling_x: true,
                subsampling_y: false,
                chroma_sample_position: 0,
                width: 1920,
                height: 1080,
            }
        );
        assert_eq!(seq.config(&[])[1..3], [2 << 5 | 12, 0b1110_1000]);
    }
}
