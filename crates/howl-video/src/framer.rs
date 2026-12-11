//! What an Android encoder's output buffers make: frames whose keyframes
//! carry their parameter sets, which a watcher who joins at a keyframe
//! decodes with nothing before it. MediaCodec gives the parameters once,
//! in a codec config buffer of their own.

use crate::{Codec, Frame, annexb, obu};

pub(crate) struct Framer {
    codec: Codec,
    /// H.264 and H.265: the parameter sets as Annex B. AV1: the sequence
    /// header OBUs.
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
            self.config = match self.codec {
                Codec::Av1 => sequence_headers(data),
                _ => data.to_vec(),
            };
            return None;
        }
        let data = if keyframe {
            self.with_config(data)
        } else {
            data.to_vec()
        };
        Some(Frame {
            codec: self.codec,
            keyframe,
            data,
        })
    }

    /// A keyframe as it is when it carries its parameters, else with the
    /// codec's in front: after the temporal delimiter for AV1, as a
    /// temporal unit starts with one.
    fn with_config(&self, data: &[u8]) -> Vec<u8> {
        match self.codec {
            Codec::Av1 => {
                let Some(obus) = obu::obus(data) else {
                    return data.to_vec();
                };
                if obus.iter().any(|o| o.kind == obu::SEQUENCE_HEADER) {
                    return data.to_vec();
                }
                let at = (obus.first())
                    .filter(|o| o.kind == obu::TEMPORAL_DELIMITER)
                    .map_or(0, |o| o.bytes.len());
                [&data[..at], &self.config, &data[at..]].concat()
            }
            codec => {
                let units = annexb::units(data);
                if units.iter().any(|u| annexb::is_parameter_set(codec, u)) {
                    data.to_vec()
                } else {
                    [&self.config, data].concat()
                }
            }
        }
    }
}

/// The sequence header OBUs of an AV1 encoder's config: OBUs, or an `av1C`
/// record (AV1-ISOBMFF 2.3) whose config OBUs follow its 4 bytes.
fn sequence_headers(config: &[u8]) -> Vec<u8> {
    // The record's first byte: marker 1, version 1.
    let obus = match config.first() {
        Some(0x81) => &config[4.min(config.len())..],
        _ => config,
    };
    (obu::obus(obus).unwrap_or_default().iter())
        .filter(|o| o.kind == obu::SEQUENCE_HEADER)
        .flat_map(|o| o.bytes)
        .copied()
        .collect()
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
}
