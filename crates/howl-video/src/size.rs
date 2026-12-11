//! The size a share is made at, on every platform that captures.

use crate::Codec;

/// The largest picture `codec` takes: H.264 level 5.2's 36,864
/// macroblocks as a 16:9 box, and the 8K of HEVC and AV1 level 6.
fn widest(codec: Codec) -> (f64, f64) {
    match codec {
        Codec::H264 => (4096.0, 2304.0),
        Codec::H265 | Codec::Av1 => (8192.0, 4320.0),
    }
}

/// The size in pixels a share of a `width` x `height` picture has: scaled
/// down to fit `largest`, when the sharer chose one, and what `codec`
/// takes, never up, in even numbers as an encoder wants. A picture that
/// stands upright fits the box on its side.
pub(crate) fn fit(
    width: f64,
    height: f64,
    largest: Option<(u32, u32)>,
    codec: Codec,
) -> (u32, u32) {
    let (most_w, most_h) = widest(codec);
    let (long, short) = largest.map_or((most_w, most_h), |(w, h)| {
        (f64::from(w).min(most_w), f64::from(h).min(most_h))
    });
    let (box_w, box_h) = if height > width {
        (short, long)
    } else {
        (long, short)
    };
    let scale = (box_w / width).min(box_h / height).min(1.0);
    let even = |v: f64| ((v * scale) as u32 & !1).max(2);
    (even(width), even(height))
}

#[cfg(test)]
mod tests {
    use super::*;

    const P1080: Option<(u32, u32)> = Some((1920, 1080));

    #[test]
    fn a_large_picture_is_scaled_to_the_chosen_box_in_even_pixels() {
        let h264 = |w, h| fit(w, h, P1080, Codec::H264);
        assert_eq!(h264(3840.0, 2160.0), (1920, 1080));
        assert_eq!(h264(3024.0, 1964.0), (1662, 1080));
        assert_eq!(h264(5120.0, 1440.0), (1920, 540));
        assert_eq!(h264(801.0, 601.0), (800, 600));
        assert_eq!(h264(1.0, 1.0), (2, 2));
        assert_eq!(h264(1206.0, 2622.0), (882, 1920), "a phone upright");
    }

    #[test]
    fn the_source_size_is_kept_up_to_what_the_codec_takes() {
        assert_eq!(fit(3024.0, 1964.0, None, Codec::H264), (3024, 1964));
        assert_eq!(fit(5120.0, 2880.0, None, Codec::H264), (4096, 2304));
        assert_eq!(fit(5120.0, 2880.0, None, Codec::H265), (5120, 2880));
        assert_eq!(
            fit(5120.0, 2880.0, Some((3840, 2160)), Codec::H265),
            (3840, 2160)
        );
    }

    #[test]
    fn a_picture_smaller_than_the_box_is_never_scaled_up() {
        assert_eq!(
            fit(1280.0, 720.0, Some((3840, 2160)), Codec::H264),
            (1280, 720)
        );
    }
}
