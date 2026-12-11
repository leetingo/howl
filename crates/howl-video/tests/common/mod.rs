//! What the codec tests share.

use howl_video::{Codec, Frame};

/// A stream's temporal units, each from its temporal delimiter OBU.
pub fn av1_units(stream: &[u8]) -> Vec<Frame> {
    let mut units: Vec<Vec<u8>> = Vec::new();
    let mut rest = stream;
    while let Some(&head) = rest.first() {
        let start = 1 + usize::from(head & 4 != 0);
        // obu_size, in leb128
        let read = rest[start..].iter().position(|b| b & 0x80 == 0).unwrap() + 1;
        let size = (rest[start..start + read].iter().rev())
            .fold(0, |size, b| size << 7 | usize::from(b & 0x7f));
        let (obu, tail) = rest.split_at(start + read + size);
        if (head >> 3) & 0xf == 2 {
            units.push(Vec::new());
        }
        units.last_mut().unwrap().extend_from_slice(obu);
        rest = tail;
    }
    (units.into_iter().enumerate())
        .map(|(i, data)| Frame {
            codec: Codec::Av1,
            keyframe: i == 0,
            data,
        })
        .collect()
}
