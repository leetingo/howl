//! Images the core reads, and the app online with the picker answered by
//! the test.

use std::io::Cursor;
use std::path::Path;

use nsh_core::ImageData;
use nsh_core::picker::PickedFile;
use nsh_testing::Headless;

use super::drive::{Driver, open_chat, sends, start, until};

/// A PNG the core reads, of `width` × `height`.
pub fn png(width: u32, height: u32) -> Vec<u8> {
    let image = image::RgbImage::from_fn(width, height, |x, y| image::Rgb([x as u8, y as u8, 128]));
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// A round face of `side` points, clear around it, its color and look by
/// `seed`; `tilt` moves its eyes.
fn drawn_face(seed: u8, side: u32, tilt: f32) -> image::RgbaImage {
    let hue = |n: u8| 120 + (seed.wrapping_mul(47).wrapping_add(n) % 120);
    let skin = image::Rgba([hue(110), hue(60), hue(10), 255]);
    let ink = image::Rgba([40, 36, 48, 255]);
    image::RgbaImage::from_fn(side, side, |x, y| {
        let at = |n: u32| (n as f32 + 0.5) / side as f32 * 2.0 - 1.0;
        let (x, y) = (at(x), at(y));
        let within = |cx: f32, cy: f32, r: f32| (x - cx).hypot(y - cy) < r;
        let eye = within(-0.35 + tilt, -0.2, 0.12) || within(0.35 + tilt, -0.2, 0.12);
        let mouth = within(tilt, 0.15, 0.5) && !within(tilt, 0.02, 0.5) && y > 0.2;
        match (within(0.0, 0.0, 0.95), eye || mouth) {
            (false, _) => image::Rgba([0, 0, 0, 0]),
            (true, true) => ink,
            (true, false) => skin,
        }
    })
}

/// `drawn_face` as a PNG.
pub fn face(seed: u8, side: u32) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let face = drawn_face(seed, side, 0.0);
    face.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// `drawn_face` looking left and right, as a GIF of `frames`, 50 ms each.
pub fn moving_face(seed: u8, side: u32, frames: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut gif = image::codecs::gif::GifEncoder::new_with_speed(&mut out, 30);
    gif.set_repeat(image::codecs::gif::Repeat::Infinite)
        .unwrap();
    for n in 0..frames {
        let tilt = (n as f32 / 20.0 * std::f32::consts::TAU).sin() * 0.25;
        let delay = image::Delay::from_numer_denom_ms(50, 1);
        let face = drawn_face(seed, side, tilt);
        gif.encode_frame(image::Frame::from_parts(face, 0, 0, delay))
            .unwrap();
    }
    drop(gif);
    out
}

pub fn picked(bytes: Vec<u8>) -> PickedFile {
    PickedFile::new("photo.png", "image/png", ImageData::new(bytes))
}

pub fn url(path: &Path) -> String {
    format!("file://{}", path.display())
}

pub fn pictures(app: &Headless) -> usize {
    app.screen().count("id:thumbnail").unwrap()
}

pub fn online_app(dir: &Path) -> Driver {
    let (addr, key) = super::server();
    let mut app = start(super::config(
        dir.join("me"),
        addr,
        key,
        Some(super::invite(addr)),
    ));
    app.answer_picks_myself();
    open_chat(&mut app);
    until(&mut app, "online", sends);
    app
}
