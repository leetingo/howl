//! H.264 and H.265 frames travel as Annex B, the form Windows' and
//! Android's encoders give. VideoToolbox works with 4-byte length prefixes
//! and keeps the parameter sets apart, so the Apple codecs convert at both
//! ends.

use crate::Codec;

const START: [u8; 4] = [0, 0, 0, 1];

/// The NAL units of an Annex B stream, without their start codes. Each
/// start code is 00 00 01, after any number of zero bytes; a NAL unit
/// never ends in a zero byte, so trailing zeros belong to the next code.
pub fn units(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= stream.len() {
        if stream[i..i + 3] == [0, 0, 1] {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    (starts.iter().enumerate())
        .map(|(k, &start)| {
            let end = starts.get(k + 1).map_or(stream.len(), |next| next - 3);
            let unit = &stream[start..end];
            let kept = unit
                .iter()
                .rposition(|&b| b != 0)
                .map_or(0, |last| last + 1);
            &unit[..kept]
        })
        .filter(|unit| !unit.is_empty())
        .collect()
}

pub fn is_parameter_set(codec: Codec, unit: &[u8]) -> bool {
    let Some(&head) = unit.first() else {
        return false;
    };
    match codec {
        // SPS and PPS.
        Codec::H264 => matches!(head & 0x1f, 7 | 8),
        // VPS, SPS and PPS.
        Codec::H265 => matches!((head >> 1) & 0x3f, 32..=34),
        Codec::Av1 => false,
    }
}

/// A keyframe that decodes with nothing before it: one with no parameter
/// sets of its own gets those of `header`, an Annex B stream, after any
/// access unit delimiter.
pub fn with_parameter_sets(
    codec: Codec,
    frame: Vec<u8>,
    header: impl FnOnce() -> Option<Vec<u8>>,
) -> Vec<u8> {
    let own = units(&frame);
    if own.iter().any(|u| is_parameter_set(codec, u)) {
        return frame;
    }
    let Some(header) = header() else {
        return frame;
    };
    let delimiter = |u: &[u8]| match codec {
        Codec::H264 => u[0] & 0x1f == 9,
        _ => (u[0] >> 1) & 0x3f == 35,
    };
    let lead = own.iter().take_while(|u| delimiter(u)).count();
    let header = units(&header);
    let sets = header.into_iter().filter(|u| is_parameter_set(codec, u));
    let all = (own[..lead].iter().copied())
        .chain(sets)
        .chain(own[lead..].iter().copied());
    all.flat_map(|u| [&START[..], u])
        .flatten()
        .copied()
        .collect()
}

/// `frame` without its filler data, which an encoder at a constant
/// bitrate pads each frame with. A decoder skips it, so it only fills the
/// lane, and Microsoft's H.264 decoder holds back a picture whose frame
/// ends in it until the next frame comes.
pub fn without_filler(codec: Codec, frame: Vec<u8>) -> Vec<u8> {
    let filler = |u: &[u8]| match codec {
        Codec::H264 => u[0] & 0x1f == 12,
        Codec::H265 => (u[0] >> 1) & 0x3f == 38,
        Codec::Av1 => false,
    };
    let own = units(&frame);
    if !own.iter().any(|u| filler(u)) {
        return frame;
    }
    (own.into_iter().filter(|u| !filler(u)))
        .flat_map(|u| [&START[..], u])
        .flatten()
        .copied()
        .collect()
}

/// An encoder's output as Annex B: `params` first, then the units of
/// `prefixed`. `None` for a length past the end.
pub fn from_prefixed(params: &[&[u8]], prefixed: &[u8]) -> Option<Vec<u8>> {
    let size = prefixed.len() + params.iter().map(|p| p.len() + START.len()).sum::<usize>();
    let mut out = Vec::with_capacity(size);
    for p in params {
        out.extend_from_slice(&START);
        out.extend_from_slice(p);
    }
    let mut rest = prefixed;
    while let Some((len, tail)) = rest.split_first_chunk::<4>() {
        let len = u32::from_be_bytes(*len) as usize;
        if len == 0 || len > tail.len() {
            return None;
        }
        out.extend_from_slice(&START);
        out.extend_from_slice(&tail[..len]);
        rest = &tail[len..];
    }
    rest.is_empty().then_some(out)
}

/// An Annex B frame for a decoder: its parameter sets, and its other units
/// with 4-byte length prefixes.
pub fn to_prefixed(codec: Codec, stream: &[u8]) -> (Vec<&[u8]>, Vec<u8>) {
    let mut params = Vec::new();
    let mut prefixed = Vec::with_capacity(stream.len());
    for unit in units(stream) {
        if is_parameter_set(codec, unit) {
            params.push(unit);
        } else {
            prefixed.extend_from_slice(&(unit.len() as u32).to_be_bytes());
            prefixed.extend_from_slice(unit);
        }
    }
    (params, prefixed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x28];
    const PPS: &[u8] = &[0x68, 0xee, 0x3c, 0x80];
    const SLICE: &[u8] = &[0x65, 0x88, 0x00, 0x00, 0x03, 0x00, 0x01, 0x10];
    const NEXT: &[u8] = &[0x41, 0x9a, 0x21];

    fn prefixed(units: &[&[u8]]) -> Vec<u8> {
        units
            .iter()
            .flat_map(|u| [&(u.len() as u32).to_be_bytes()[..], u].concat())
            .collect()
    }

    #[test]
    fn filler_data_is_dropped_and_nothing_else() {
        let annex_b = |units: &[&[u8]]| -> Vec<u8> {
            units
                .iter()
                .flat_map(|u| [&START[..], u])
                .flatten()
                .copied()
                .collect()
        };
        let aud: &[u8] = &[0x09, 0x30];
        let filler: &[u8] = &[0x0c, 0xff, 0xff, 0x80];
        let frame = annex_b(&[aud, NEXT, filler]);
        assert_eq!(without_filler(Codec::H264, frame), annex_b(&[aud, NEXT]));
        let plain = annex_b(&[aud, NEXT]);
        assert_eq!(without_filler(Codec::H264, plain.clone()), plain);
        let h265_filler: &[u8] = &[38 << 1, 0x01, 0xff, 0x80];
        let h265_slice: &[u8] = &[0x02, 0x01, 0xd0];
        let frame = annex_b(&[h265_slice, h265_filler]);
        assert_eq!(without_filler(Codec::H265, frame), annex_b(&[h265_slice]));
    }

    #[test]
    fn a_keyframe_goes_to_annex_b_and_back() {
        let stream = from_prefixed(&[SPS, PPS], &prefixed(&[SLICE, NEXT])).unwrap();
        assert_eq!(&stream[..4], &START);
        let (params, back) = to_prefixed(Codec::H264, &stream);
        assert_eq!(params, [SPS, PPS]);
        assert_eq!(back, prefixed(&[SLICE, NEXT]));
    }

    #[test]
    fn short_start_codes_and_trailing_zeros_split_right() {
        let stream = [&[0, 0, 1][..], SPS, &[0, 0, 0, 0, 1], SLICE, &[0, 0]].concat();
        assert_eq!(units(&stream), [SPS, SLICE]);
    }

    #[test]
    fn a_length_past_the_end_is_refused() {
        let mut bad = prefixed(&[SLICE]);
        bad[3] += 1;
        assert_eq!(from_prefixed(&[], &bad), None);
        assert_eq!(from_prefixed(&[], &[0, 0, 0]), None, "a cut length");
    }

    #[test]
    fn a_keyframe_without_parameter_sets_gets_the_header_s_after_its_delimiter() {
        let annex_b = |units: &[&[u8]]| -> Vec<u8> {
            units
                .iter()
                .flat_map(|u| [&START[..], u].concat())
                .collect()
        };
        const AUD: &[u8] = &[0x09, 0xf0];
        let header = || Some(annex_b(&[SPS, PPS]));
        let bare = annex_b(&[AUD, SLICE]);
        let whole = with_parameter_sets(Codec::H264, bare, header);
        assert_eq!(whole, annex_b(&[AUD, SPS, PPS, SLICE]));
        let own = annex_b(&[SPS, PPS, SLICE]);
        let kept = with_parameter_sets(Codec::H264, own.clone(), || panic!("not asked"));
        assert_eq!(kept, own);
    }

    #[test]
    fn parameter_sets_are_told_by_codec() {
        assert!(is_parameter_set(Codec::H264, SPS));
        assert!(!is_parameter_set(Codec::H264, SLICE));
        let vps = [0x40, 0x01];
        let idr = [0x26, 0x01];
        assert!(is_parameter_set(Codec::H265, &vps));
        assert!(!is_parameter_set(Codec::H265, &idr));
        assert!(
            !is_parameter_set(Codec::H265, SPS),
            "an H.264 SPS is a slice in H.265"
        );
    }
}
