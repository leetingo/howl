//! Where an Android share's relay draws each picture into the encoder's
//! surface, at what size, and how a camera's stand as the phone turns.

/// How many degrees past halfway the phone turns before it counts as held
/// the next way: held near halfway, it would turn back and forth with the
/// sensor's noise, and each turn between portrait and landscape starts the
/// camera again.
const PAST: u32 = 15;

/// How far the phone is turned clockwise, 0, 90, 180 or 270 degrees, once
/// its sensor says `degrees`, from 0 to 359, and it was `turned` before.
pub(crate) fn quarter(degrees: u32, turned: u32) -> u32 {
    let off = degrees.abs_diff(turned);
    if off.min(360 - off) <= 45 + PAST {
        turned
    } else {
        (degrees + 45) / 90 % 4 * 90
    }
}

/// The size an encoder makes a picture of `fit`'s size at: whole blocks of
/// 16 pixels each way. WebRTC gives Android's encoders no other size, as
/// not every one takes it. `place` cuts what is over, at most 15 pixels
/// of a side.
pub(crate) fn blocks((width, height): (u32, u32)) -> (u32, u32) {
    let whole = |side: u32| (side / 16 * 16).max(16);
    (whole(width), whole(height))
}

/// The matrix, column-major for GL, that takes the relay's quad, -1 to 1
/// each way, into the clip space of an `output` sized surface: the quad
/// samples an `input` sized buffer through `st`, its SurfaceTexture's
/// transform matrix, and the buffer, as its producer wrote it, shows
/// turned `degrees` clockwise, scaled to cover the output and cropped to
/// it.
pub(crate) fn place(
    st: &[f32; 16],
    input: (u32, u32),
    output: (u32, u32),
    degrees: u32,
) -> [f32; 16] {
    let (iw, ih) = (f64::from(input.0.max(1)), f64::from(input.1.max(1)));
    let (ow, oh) = (f64::from(output.0.max(1)), f64::from(output.1.max(1)));
    let (w, h) = if degrees.is_multiple_of(180) {
        (iw, ih)
    } else {
        (ih, iw)
    };
    let cover = (ow / w).max(oh / h);
    let (cos, sin) = match degrees % 360 {
        90 => (0.0, 1.0),
        180 => (-1.0, 0.0),
        270 => (0.0, -1.0),
        _ => (1.0, 0.0),
    };
    // Clockwise in GL's clip space, whose y points up.
    let turn = [[cos, sin], [-sin, cos]];
    let m = mul(
        [[2.0 / ow * cover, 0.0], [0.0, 2.0 / oh * cover]],
        mul(turn, mul([[iw / 2.0, 0.0], [0.0, ih / 2.0]], written(st))),
    );
    let m = m.map(|row| row.map(|v| v as f32));
    [
        m[0][0], m[1][0], 0.0, 0.0, //
        m[0][1], m[1][1], 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, //
        0.0, 0.0, 0.0, 1.0,
    ]
}

/// What moves the quad's corners so that it shows the buffer as its
/// producer wrote it. Camera2 gives a SurfaceTexture's buffers a
/// transform, a quarter turn by the sensor's orientation and a mirror for
/// a front camera, so that a preview stands upright as the device's
/// natural orientation; `st` applies it. GLConsumer makes `st` as a flip
/// of y, then a crop, after that transform: the transform is what stays
/// once the flip is undone, each entry rounded to -1, 0 or 1.
fn written(st: &[f32; 16]) -> [[f64; 2]; 2] {
    let unit = |v: f32| f64::from(v.round().clamp(-1.0, 1.0));
    [[unit(st[0]), unit(st[4])], [-unit(st[1]), -unit(st[5])]]
}

fn mul(a: [[f64; 2]; 2], b: [[f64; 2]; 2]) -> [[f64; 2]; 2] {
    let at = |r: usize, c: usize| a[r][0] * b[0][c] + a[r][1] * b[1][c];
    [[at(0, 0), at(0, 1)], [at(1, 0), at(1, 1)]]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A screen's: the buffer upright, GL's y flipped.
    const SCREEN: [f32; 16] = [
        1.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 1.0,
    ];

    /// The output pixel, x right and y down, that the pixel at `at` of the
    /// input's buffer, x right and y down from its first row, shows at.
    fn shown(
        st: &[f32; 16],
        input: (u32, u32),
        output: (u32, u32),
        degrees: u32,
        at: (f64, f64),
    ) -> (f64, f64) {
        let mvp = place(st, input, output, degrees);
        let f = |i: usize| f64::from(st[i]);
        // The quad's texture coordinate that samples there: st's inverse.
        let (s, t) = (
            at.0 / f64::from(input.0) - f(12),
            at.1 / f64::from(input.1) - f(13),
        );
        let det = f(0) * f(5) - f(4) * f(1);
        let u = (f(5) * s - f(4) * t) / det;
        let v = (f(0) * t - f(1) * s) / det;
        let (x, y) = (2.0 * u - 1.0, 2.0 * v - 1.0);
        let m = |i: usize| f64::from(mvp[i]);
        let clip = (m(0) * x + m(4) * y, m(1) * x + m(5) * y);
        let (ow, oh) = (f64::from(output.0), f64::from(output.1));
        let round = |v: f64| (v * 1000.0).round() / 1000.0;
        (
            round((clip.0 + 1.0) / 2.0 * ow),
            round((1.0 - clip.1) / 2.0 * oh),
        )
    }

    /// The transforms of an emulator's cameras, which turn their 1280 by
    /// 720 pictures for the display: the back one's sensor stands at 90
    /// degrees, the front one's at 270 and mirrored.
    const BACK: [f32; 16] = [
        0.0, -1.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 1.0,
    ];
    const FRONT: [f32; 16] = [
        0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 1.0,
    ];
    const CAMERA: (u32, u32) = (1280, 720);
    const UPRIGHT: (u32, u32) = (720, 1280);

    /// Where the phone ends up as its sensor says each of `degrees`.
    fn held(turned: u32, degrees: impl IntoIterator<Item = u32>) -> Vec<u32> {
        let mut now = turned;
        let mut seen = vec![now];
        for d in degrees {
            now = quarter(d, now);
            if seen.last() != Some(&now) {
                seen.push(now);
            }
        }
        seen
    }

    #[test]
    fn a_phone_held_near_halfway_keeps_the_way_it_stood() {
        for (turned, halfway) in [(0, 45), (0, 315), (90, 45), (90, 135), (270, 315)] {
            let noise = [0, 6, 1, 10, 3, 8, 0, 10].map(|n| halfway - 5 + n);
            assert_eq!(held(turned, noise), [turned], "{halfway} from {turned}");
        }
    }

    #[test]
    fn a_phone_turned_all_the_way_round_stands_each_way_in_turn() {
        assert_eq!(held(0, 0..360), [0, 90, 180, 270, 0], "clockwise");
        assert_eq!(held(0, (0..360).rev()), [0, 270, 180, 90, 0], "back");
        assert_eq!(held(0, [180]), [0, 180], "over at once");
        assert_eq!(held(270, [355]), [270, 0], "past the top");
    }

    #[test]
    fn a_camera_picture_keeps_its_shape_whatever_its_buffer_transform() {
        for (st, degrees) in [(BACK, 90), (FRONT, 270), (BACK, 0), (FRONT, 180)] {
            let at = |p| shown(&st, CAMERA, UPRIGHT, degrees, p);
            let middle = at((640.0, 360.0));
            let step = |p: (f64, f64)| ((p.0 - middle.0).hypot(p.1 - middle.1) * 1000.0).round();
            assert_eq!(
                step(at((641.0, 360.0))),
                step(at((640.0, 361.0))),
                "a pixel stays square, turned {degrees}"
            );
        }
    }

    #[test]
    fn a_camera_picture_turns_from_its_buffer_as_the_camera_wrote_it() {
        // The back camera turned 90 degrees clockwise: its top on the right.
        let at = |p| shown(&BACK, CAMERA, UPRIGHT, 90, p);
        assert_eq!(at((0.0, 0.0)), (720.0, 0.0));
        assert_eq!(at((1280.0, 0.0)), (720.0, 1280.0));
        // The front camera turned 270, and not mirrored: its top on the left.
        let at = |p| shown(&FRONT, CAMERA, UPRIGHT, 270, p);
        assert_eq!(at((0.0, 0.0)), (0.0, 1280.0));
        assert_eq!(at((1280.0, 0.0)), (0.0, 0.0));
    }

    #[test]
    fn a_screen_shows_upright_scaled_to_the_output() {
        let at = |p| shown(&SCREEN, (1080, 2400), (540, 1200), 0, p);
        assert_eq!(at((0.0, 0.0)), (0.0, 0.0));
        assert_eq!(at((1080.0, 0.0)), (540.0, 0.0));
        assert_eq!(at((1080.0, 2400.0)), (540.0, 1200.0));
    }

    #[test]
    fn a_phones_screen_is_encoded_in_whole_blocks_and_stays_in_shape() {
        use crate::{Codec, size::fit};
        let p1080 = Some((1920, 1080));
        for (w, h) in [(1080, 2340), (1220, 2712), (1344, 2992), (2560, 1600)] {
            for largest in [None, p1080, Some((1280, 720))] {
                let fits = fit(w.into(), h.into(), largest, Codec::H264);
                let size = blocks(fits);
                assert_eq!((size.0 % 16, size.1 % 16), (0, 0), "{size:?}");
                let at = |x: u32, y: u32| shown(&SCREEN, (w, h), size, 0, (x.into(), y.into()));
                let ((left, top), (right, bottom)) = (at(0, 0), at(w, h));
                let across = (right - left) / f64::from(w);
                let down = (bottom - top) / f64::from(h);
                assert!((across - down).abs() < 1e-4, "a pixel stays square");
                let cut = (
                    right - left - f64::from(size.0),
                    bottom - top - f64::from(size.1),
                );
                let some = |cut: f64| (-0.01..17.0).contains(&cut);
                assert!(some(cut.0) && some(cut.1), "{w}x{h} as {size:?}: {cut:?}");
            }
        }
        assert_eq!(blocks((1280, 720)), (1280, 720));
        assert_eq!(blocks((2, 2)), (16, 16));
    }

    #[test]
    fn a_picture_of_another_shape_covers_the_output_and_is_cropped() {
        // 16:9 into 4:3: as tall as the output, its sides cut.
        let at = |p| shown(&SCREEN, (1920, 1080), (960, 720), 0, p);
        assert_eq!(at((0.0, 0.0)), (-160.0, 0.0));
        assert_eq!(at((1920.0, 1080.0)), (1120.0, 720.0));
    }

    #[test]
    fn a_quarter_turn_clockwise_puts_the_top_on_the_right() {
        let at = |p| shown(&SCREEN, (1280, 720), (720, 1280), 90, p);
        assert_eq!(at((0.0, 0.0)), (720.0, 0.0), "top left to top right");
        assert_eq!(at((1280.0, 0.0)), (720.0, 1280.0));
        assert_eq!(at((0.0, 720.0)), (0.0, 0.0));
    }
}
