//! The bitrate every encoder gives a share.

/// What a frame of `width` by `height` at `fps` is given at most, in bits
/// per second: 8 Mbit/s at 1080p60, which keeps text sharp in tests.
fn bitrate(width: u32, height: u32, fps: u32) -> u32 {
    let pixels = u64::from(width) * u64::from(height) * u64::from(fps);
    (pixels * 8_000_000 / (1920 * 1080 * 60)).clamp(u64::from(LEAST_BITRATE), u64::from(MOST))
        as u32
}

/// The lowest bitrate a share is encoded at.
pub const LEAST_BITRATE: u32 = 500_000;
/// The highest.
const MOST: u32 = 40_000_000;

/// What a layer of `size` pixels at `fps` is given at most, in bits per
/// second, in a share whose top layer is `top` pixels and is given
/// `chosen`, the sharer's choice: the layer's share of it by its pixels.
/// With no choice, what its size and frame rate are given.
pub fn ceiling(size: (u32, u32), top: (u32, u32), fps: u32, chosen: Option<u32>) -> u32 {
    let Some(chosen) = chosen else {
        return bitrate(size.0, size.1, fps);
    };
    let pixels = |(w, h): (u32, u32)| u64::from(w) * u64::from(h);
    let share = u64::from(chosen) * pixels(size) / pixels(top).max(1);
    share.clamp(u64::from(LEAST_BITRATE), u64::from(MOST)) as u32
}

/// The rate an encoder whose picture is given `most` takes when the lane
/// asks for `bps`.
#[allow(dead_code, reason = "a device with no encoder has no use for it")]
pub(crate) fn within(bps: u32, most: u32) -> u32 {
    bps.clamp(LEAST_BITRATE, most)
}

#[cfg(test)]
mod tests {
    use super::*;

    const P1080: (u32, u32) = (1920, 1080);

    #[test]
    fn a_share_gets_8_mbits_at_1080p60_in_proportion_within_bounds() {
        assert_eq!(bitrate(1920, 1080, 60), 8_000_000);
        assert_eq!(bitrate(1920, 1080, 30), 4_000_000);
        assert_eq!(bitrate(1280, 720, 30), 1_777_777);
        assert_eq!(bitrate(160, 90, 1), 500_000);
        assert_eq!(bitrate(7680, 4320, 120), 40_000_000);
    }

    #[test]
    fn a_chosen_bitrate_is_the_top_layers_and_a_lower_layer_gets_its_share_by_pixels() {
        assert_eq!(ceiling(P1080, P1080, 60, None), 8_000_000);
        assert_eq!(ceiling((1280, 720), P1080, 60, None), 3_555_555);
        assert_eq!(ceiling(P1080, P1080, 30, Some(16_000_000)), 16_000_000);
        assert_eq!(ceiling((960, 540), P1080, 30, Some(16_000_000)), 4_000_000);
        assert_eq!(ceiling((640, 360), P1080, 60, Some(2_000_000)), 500_000);
        assert_eq!(ceiling(P1080, P1080, 60, Some(u32::MAX)), 40_000_000);
    }

    #[test]
    fn a_lane_rate_stays_between_the_least_and_what_the_picture_is_given() {
        let most = bitrate(1920, 1080, 60);
        assert_eq!(within(100, most), 500_000);
        assert_eq!(within(3_000_000, most), 3_000_000);
        assert_eq!(within(u32::MAX, most), most);
    }
}
