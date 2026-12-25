//! What the output of Android's and Windows' encoders makes: frames whose
//! keyframes carry their parameter sets, which a watcher who joins at a
//! keyframe decodes with nothing before it. MediaCodec gives the parameters
//! once, in a codec config buffer of their own; Windows keeps them in the
//! output's type.

use crate::{Codec, Frame, annexb, obu};

pub(crate) struct Framer {
    codec: Codec,
    /// The codec config buffer as MediaCodec gave it.
    config: Vec<u8>,
}

impl Framer {
    pub(crate) fn new(codec: Codec) -> Self {
        Self {
            codec,
            config: Vec::new(),
        }
    }

    /// Takes one output buffer: the codec's parameters when `config`, which
    /// make no frame, else a frame.
    pub(crate) fn take(&mut self, data: &[u8], config: bool, keyframe: bool) -> Option<Frame> {
        if config {
            self.config = data.to_vec();
            return None;
        }
        Some(seal(self.codec, keyframe, data.to_vec(), || {
            Some(self.config.clone())
        }))
    }
}

/// The frame an encoder's output makes: without its filler, a keyframe with
/// the parameter sets or sequence header of `header` when it has none.
pub(crate) fn seal(
    codec: Codec,
    keyframe: bool,
    data: Vec<u8>,
    header: impl FnOnce() -> Option<Vec<u8>>,
) -> Frame {
    let data = annexb::without_filler(codec, data);
    let data = match (keyframe, codec) {
        (false, _) => data,
        (true, Codec::Av1) => obu::with_sequence_header(data, header),
        (true, _) => annexb::with_parameter_sets(codec, data, header),
    };
    Frame {
        codec,
        keyframe,
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &[u8] = &[0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3];
    const IDR: &[u8] = &[0, 0, 0, 1, 0x65, 9, 9];
    const P: &[u8] = &[0, 0, 0, 1, 0x41, 8];

    #[test]
    fn an_h264_keyframe_carries_the_parameter_sets_and_others_do_not() {
        let mut f = Framer::new(Codec::H264);
        assert_eq!(f.take(CONFIG, true, false), None, "no frame of its own");
        let key = f.take(IDR, false, true).unwrap();
        assert!(key.keyframe);
        assert_eq!(key.data, [CONFIG, IDR].concat());
        assert_eq!(f.take(P, false, false).unwrap().data, P);
    }

    #[test]
    fn a_keyframe_that_carries_its_parameter_sets_keeps_them_once() {
        let mut f = Framer::new(Codec::H264);
        f.take(CONFIG, true, false);
        let whole = [CONFIG, IDR].concat();
        assert_eq!(f.take(&whole, false, true).unwrap().data, whole);
    }

    #[test]
    fn an_h265_keyframe_takes_its_vps_sps_and_pps() {
        // nal_unit_type 32, 33, 34, then 19 (IDR_W_RADL).
        let config = [
            0, 0, 0, 1, 0x40, 1, 0, 0, 0, 1, 0x42, 1, 0, 0, 0, 1, 0x44, 1,
        ];
        let idr = [0, 0, 0, 1, 0x26, 1, 7];
        let mut f = Framer::new(Codec::H265);
        f.take(&config, true, false);
        assert_eq!(
            f.take(&idr, false, true).unwrap().data,
            [&config[..], &idr].concat()
        );
    }

    /// OBU headers with the size field: kind << 3 | 2.
    fn obu(kind: u8, payload: &[u8]) -> Vec<u8> {
        [&[kind << 3 | 2, payload.len() as u8][..], payload].concat()
    }

    #[test]
    fn an_av1_keyframe_takes_the_sequence_header_after_its_delimiter() {
        let sequence = obu(obu::SEQUENCE_HEADER, &[0, 0, 0]);
        let delimiter = obu(obu::TEMPORAL_DELIMITER, &[]);
        let frame = obu(6, &[5, 5]);
        let mut f = Framer::new(Codec::Av1);
        // As an av1C record: marker and version, profile and level, flags,
        // no initial delay, then the config OBUs.
        let record = [&[0x81, 0, 0x0c, 0][..], &sequence].concat();
        f.take(&record, true, false);
        let key = f.take(&[&delimiter[..], &frame].concat(), false, true);
        assert_eq!(
            key.unwrap().data,
            [&delimiter[..], &sequence, &frame].concat()
        );
        let next = [&delimiter[..], &frame].concat();
        assert_eq!(f.take(&next, false, false).unwrap().data, next);
    }

    #[test]
    fn an_av1_keyframe_with_its_sequence_header_is_kept() {
        let sequence = obu(obu::SEQUENCE_HEADER, &[0, 0, 0]);
        let mut f = Framer::new(Codec::Av1);
        f.take(&sequence, true, false);
        let whole = [&sequence[..], &obu(6, &[1])].concat();
        assert_eq!(f.take(&whole, false, true).unwrap().data, whole);
    }

    #[test]
    fn a_frame_loses_its_filler_and_a_delimiter_stays_first() {
        let mut f = Framer::new(Codec::H264);
        f.take(CONFIG, true, false);
        let filler: &[u8] = &[0, 0, 0, 1, 0x0c, 0xff, 0xff, 0x80];
        let padded = f.take(&[P, filler].concat(), false, false);
        assert_eq!(padded.unwrap().data, P);
        let aud: &[u8] = &[0, 0, 0, 1, 0x09, 0xf0];
        let key = f.take(&[aud, IDR].concat(), false, true);
        assert_eq!(key.unwrap().data, [aud, CONFIG, IDR].concat());
    }
}
