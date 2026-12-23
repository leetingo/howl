//! Makes a sticker: any picture the core reads, still or moving, as one
//! small WebP that loops without end. The alpha stays. The metadata goes,
//! but for a small color profile, with which a wide-gamut photo keeps its
//! colors in a viewer that reads it, as macOS does. NSH on Windows shows
//! the pixels as if they were sRGB, as it shows a chat picture.
//!
//! A moving picture is read a picture at a time, and never further than the
//! `STICKER_TIME` that is kept. Shrunk, the pictures wait in a file of up to
//! 82 MB, from which each step to fit `MAX_STICKER` encodes them again. So
//! as the pictures grow in number, only their encoded form takes more
//! memory.

use std::fs::File;
use std::io::{Cursor, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::Path;
use std::time::Duration;

use howl_proto::{
    Hash, MAX_STICKER, MAX_STICKER_DECODED, STICKER_FRAME, STICKER_SIDE, STICKER_TIME,
};
use howl_video::{MovingWebp, Pictures, WebpFormat, say_alpha, webp};
use image::codecs::gif::GifDecoder;
use image::codecs::png::PngDecoder;
use image::codecs::webp::WebPDecoder;
use image::imageops::{self, FilterType};
use image::metadata::Orientation;
use image::{
    AnimationDecoder, DynamicImage, Frame, Frames, ImageDecoder, ImageFormat, ImageResult, Limits,
    RgbaImage,
};

use super::{MAX_ICC, MAX_IMAGE_BYTES, MAX_PIXELS, Made, Sticker, pixels, within};
use crate::view::ImageError;

/// The most pixels of a moving picture. Its decoder holds up to four
/// copies, which then take no more than one still of `MAX_PIXELS`.
/// An APNG's, where a picture clears the canvas, also lists its every pixel
/// for a moment: three copies or more, which no limit counts.
const MAX_CANVAS: u64 = MAX_PIXELS / 4;
/// The most pixels read of a moving picture, over all its pictures, which
/// bounds the time it takes: 10 s of 1080p at 48 pictures a second. What
/// comes after is cut, as after `STICKER_TIME`.
const MAX_READ: u64 = MAX_PIXELS * 20;
/// What a decoder may take beside its copies of the canvas.
const DECODER_BYTES: u64 = 4 * 1024 * 1024;

/// How a sticker is encoded: its longest side, its quality, and the
/// shortest one picture of it shows, in `STICKER_FRAME`s.
struct Step {
    side: u16,
    quality: u8,
    frames: u32,
}

/// Tried in turn, until the sticker fits `MAX_STICKER`.
const STEPS: [Step; 6] = [
    step(STICKER_SIDE, 60, 1),
    step(STICKER_SIDE, 45, 1),
    step(STICKER_SIDE, 30, 1),
    step(240, 30, 1),
    step(240, 30, 2),
    step(240, 30, 4),
];

const fn step(side: u16, quality: u8, frames: u32) -> Step {
    Step {
        side,
        quality,
        frames,
    }
}

/// The sticker made of `bytes`. The file its pictures wait in is in `dir`
/// and gone when this returns.
pub fn make(bytes: &mut [u8], dir: &Path) -> Result<Made, ImageError> {
    let reel = Reel::of(bytes, dir)?;
    let mut cuts: Vec<Cut> = STEPS.iter().filter_map(|step| reel.cut(step)).collect();
    // A step that changes nothing, as the picture is that small or slow.
    cuts.dedup();
    let (first, rest) = cuts.split_first().ok_or(ImageError::TooLarge)?;
    let made = |cut: &Cut, webp: Vec<u8>| {
        let sticker = Sticker {
            hash: Hash::of(&webp),
            width: cut.width,
            height: cut.height,
        };
        Made::Sticker(sticker, webp)
    };
    let whole = reel.encode(first, Pictures::Whole)?;
    if whole.len() <= MAX_STICKER {
        return Ok(made(first, whole));
    }
    let changes = reel.encode(first, Pictures::Changes)?;
    if changes.len() <= MAX_STICKER {
        return Ok(made(first, changes));
    }
    // Changes alone look worse, so only where they save much.
    let pictures = if changes.len() < whole.len() / 4 * 3 {
        Pictures::Changes
    } else {
        Pictures::Whole
    };
    for cut in rest {
        let webp = reel.encode(cut, pictures)?;
        if webp.len() <= MAX_STICKER {
            return Ok(made(cut, webp));
        }
    }
    Err(ImageError::TooLarge)
}

/// Gives each picture of a moving one its place in time, so that each
/// shows for at least `frame` and all within `STICKER_TIME`.
struct Pace {
    frame: Duration,
    /// When the next picture may show.
    next: Duration,
}

impl Pace {
    fn new(frame: Duration) -> Self {
        Self {
            frame,
            next: Duration::ZERO,
        }
    }

    /// When the picture that shows from `from` until `until` in the source
    /// shows here: then, or as soon as the last one has had its time.
    /// `None` for one that is over by then, which is left out.
    fn place(&mut self, from: Duration, until: Duration) -> Option<Duration> {
        let at = from.max(self.next);
        if at >= until || at + self.frame > STICKER_TIME {
            return None;
        }
        self.next = at + self.frame;
        Some(at)
    }

    /// When the last picture ends, if the source ends at `end`.
    fn end(&self, end: Duration) -> Duration {
        end.max(self.next).min(STICKER_TIME)
    }
}

/// The pictures of a sticker at its first step's size and pace, in a file.
struct Reel {
    file: File,
    width: u16,
    height: u16,
    icc: Option<Vec<u8>>,
    first: RgbaImage,
    /// In order. A still has one.
    shown: Vec<Held>,
    end: Duration,
}

/// A picture of a reel.
struct Held {
    at: Duration,
    /// Not the same as the first.
    moved: bool,
}

/// The pictures of a reel that one step takes, and how it encodes them.
#[derive(PartialEq)]
struct Cut {
    width: u16,
    height: u16,
    quality: u8,
    /// Each picture's place in the reel, and when it shows.
    shown: Vec<(usize, Duration)>,
    end: Duration,
}

impl Reel {
    fn empty(dir: &Path) -> Result<Self, ImageError> {
        Ok(Self {
            file: tempfile::tempfile_in(dir).map_err(|_| ImageError::NotSaved)?,
            width: 0,
            height: 0,
            icc: None,
            first: RgbaImage::default(),
            shown: Vec::new(),
            end: Duration::ZERO,
        })
    }

    fn of(bytes: &mut [u8], dir: &Path) -> Result<Self, ImageError> {
        if bytes.len() as u64 > MAX_IMAGE_BYTES {
            return Err(ImageError::TooLarge);
        }
        // Else its decoder gives clear pixels as black.
        say_alpha(bytes);
        let mut reel = Self::empty(dir)?;
        match Moving::open(bytes)? {
            Some(moving) => {
                if !reel.film(moving, Duration::ZERO)?
                    && let Some(again) = Moving::open(bytes)?
                {
                    // So fast a loop that it would stand still, as two
                    // pictures of 20 ms do: it plays slower.
                    reel = Self::empty(dir)?;
                    reel.film(again, STICKER_FRAME)?;
                }
            }
            None => {
                let (image, icc) = pixels(bytes)?;
                reel.icc = icc;
                // `pixels` took the turn.
                reel.add(small(image, Orientation::NoTransforms), Duration::ZERO)?;
            }
        }
        // The profile of a gray or CMYK image does not fit the RGB pixels.
        reel.icc = reel.icc.filter(|icc| icc.get(16..20) == Some(b"RGB "));
        Ok(reel)
    }

    /// Reads the pictures as far as `STICKER_TIME`, each as one that shows
    /// for at least `least`. A file that breaks off plays what came before,
    /// as viewers play it: many a GIF lacks its end. `false` if only
    /// pictures left out differ from the first.
    fn film(&mut self, moving: Moving, least: Duration) -> Result<bool, ImageError> {
        self.icc = moving.icc;
        let mut pace = Pace::new(STICKER_FRAME);
        let mut now = Duration::ZERO;
        let (mut moves, mut lost) = (false, false);
        let most = MAX_READ / moving.canvas.max(1);
        for frame in moving.frames.take(most as usize) {
            let Ok(frame) = frame else { break };
            let from = now;
            now += played(&frame).max(least);
            let small = || small(frame.into_buffer().into(), moving.turn);
            match pace.place(from, now) {
                Some(at) => moves |= self.add(small(), at)?,
                None if !moves && !lost => lost = small() != self.first,
                None => {}
            }
            if now >= STICKER_TIME {
                break;
            }
        }
        if self.shown.is_empty() {
            return Err(ImageError::Unreadable);
        }
        self.end = pace.end(now);
        Ok(moves || !lost)
    }

    /// Whether this picture differs from the first.
    fn add(&mut self, image: RgbaImage, at: Duration) -> Result<bool, ImageError> {
        self.file
            .write_all(&image)
            .map_err(|_| ImageError::NotSaved)?;
        let moved = !self.shown.is_empty() && image != self.first;
        self.shown.push(Held { at, moved });
        if self.shown.len() == 1 {
            // The same sides for every picture.
            (self.width, self.height) = (image.width() as u16, image.height() as u16);
            self.first = image;
        }
        Ok(moved)
    }

    /// The pictures this step takes, no more than fit `MAX_STICKER_DECODED`:
    /// where they are more, each shows longer. `None` if of a moving picture
    /// only pictures that are the same would stay.
    fn cut(&self, step: &Step) -> Option<Cut> {
        let (w, h) = within((self.width.into(), self.height.into()), step.side.into());
        let bytes = w as usize * h as usize * 4;
        let (mut shown, mut end) = self.paced(STICKER_FRAME * step.frames);
        if shown.len() * bytes > MAX_STICKER_DECODED {
            let most = (MAX_STICKER_DECODED / bytes) as u128;
            // Whole hundredths of a second, as NSH on iOS counts time.
            let frame = self.end.as_millis().div_ceil(most * 10) * 10;
            (shown, end) = self.paced(Duration::from_millis(frame as u64));
        }
        let moves = self.shown.iter().any(|picture| picture.moved);
        if moves && !shown.iter().any(|(i, _)| self.shown[*i].moved) {
            return None;
        }
        Some(Cut {
            width: w as u16,
            height: h as u16,
            quality: step.quality,
            shown,
            end,
        })
    }

    /// The pictures that stay if each shows for at least `frame`: the place
    /// of each in the reel and when it shows, and when the last ends.
    fn paced(&self, frame: Duration) -> (Vec<(usize, Duration)>, Duration) {
        if self.shown.len() == 1 {
            return (vec![(0, Duration::ZERO)], self.end);
        }
        let mut pace = Pace::new(frame);
        let from = self.shown.iter().map(|picture| picture.at);
        let until = from.clone().skip(1).chain([self.end]);
        let shown = (from.zip(until).enumerate())
            .filter_map(|(i, (from, until))| Some((i, pace.place(from, until)?)))
            .collect();
        (shown, pace.end(self.end))
    }

    fn encode(&self, cut: &Cut, pictures: Pictures) -> Result<Vec<u8>, ImageError> {
        let format = WebpFormat {
            width: cut.width,
            height: cut.height,
            quality: cut.quality,
            icc: self.icc.as_deref(),
        };
        // Only a lack of memory fails the encoder here.
        let failed = ImageError::NotSaved;
        if let [(i, _)] = cut.shown[..] {
            return webp(format, &self.picture(i, cut)?).ok_or(failed);
        }
        let mut moving = MovingWebp::new(format, pictures).ok_or(failed)?;
        for &(i, at) in &cut.shown {
            moving.push(&self.picture(i, cut)?, at).ok_or(failed)?;
        }
        moving.finish(cut.end).ok_or(failed)
    }

    /// The picture `i` at the cut's sides.
    fn picture(&self, i: usize, cut: &Cut) -> Result<RgbaImage, ImageError> {
        let (w, h) = (u32::from(self.width), u32::from(self.height));
        let mut image = RgbaImage::new(w, h);
        let mut file = &self.file;
        file.seek(SeekFrom::Start(i as u64 * image.len() as u64))
            .and_then(|_| file.read_exact(&mut image))
            .map_err(|_| ImageError::NotSaved)?;
        Ok(shrink(image.into(), cut.width.max(cut.height)).into_rgba8())
    }
}

/// A moving picture, whose decoder gives each picture whole.
struct Moving<'a> {
    frames: Frames<'a>,
    /// The pixels of one picture.
    canvas: u64,
    turn: Orientation,
    icc: Option<Vec<u8>>,
}

impl<'a> Moving<'a> {
    /// `None` for a still, or for what is no picture at all. Any GIF counts
    /// as moving, as only its end says how many pictures it has.
    fn open(bytes: &'a [u8]) -> Result<Option<Self>, ImageError> {
        let from = Cursor::new(bytes);
        let unreadable = |_| ImageError::Unreadable;
        match image::guess_format(bytes) {
            Ok(ImageFormat::Gif) => {
                let gif = GifDecoder::new(from).map_err(unreadable)?;
                Self::of(gif, |gif| Ok(gif.into_frames())).map(Some)
            }
            Ok(ImageFormat::Png) => {
                let png = PngDecoder::with_limits(from, limits(MAX_IMAGE_BYTES));
                let png = png.map_err(unreadable)?;
                match png.is_apng() {
                    Ok(true) => Self::of(png, |png| Ok(png.apng()?.into_frames())).map(Some),
                    _ => Ok(None),
                }
            }
            Ok(ImageFormat::WebP) => {
                let webp = WebPDecoder::new(from).map_err(unreadable)?;
                match webp.has_animation() {
                    true => Self::of(webp, |webp| Ok(webp.into_frames())).map(Some),
                    false => Ok(None),
                }
            }
            _ => Ok(None),
        }
    }

    fn of<D: ImageDecoder>(
        mut decoder: D,
        frames: impl FnOnce(D) -> ImageResult<Frames<'a>>,
    ) -> Result<Self, ImageError> {
        let (width, height) = decoder.dimensions();
        let canvas = u64::from(width) * u64::from(height);
        if canvas > MAX_CANVAS {
            return Err(ImageError::TooLarge);
        }
        // A broken EXIF only loses the turn.
        let turn = decoder.orientation().unwrap_or(Orientation::NoTransforms);
        let icc = decoder.icc_profile().ok().flatten();
        // A GIF's picture may say it is larger than the canvas.
        let limited = decoder.set_limits(limits(canvas * 4 * 4 + DECODER_BYTES));
        let frames = limited.and_then(|()| frames(decoder));
        Ok(Self {
            frames: frames.map_err(|_| ImageError::Unreadable)?,
            canvas,
            turn,
            icc: icc.filter(|icc| icc.len() <= MAX_ICC),
        })
    }
}

fn limits(bytes: u64) -> Limits {
    let mut limits = Limits::no_limits();
    limits.max_alloc = Some(bytes);
    limits
}

/// How long the picture shows, as browsers play it: one of 10 ms or less
/// shows for 100 ms.
fn played(frame: &Frame) -> Duration {
    let delay = Duration::from(frame.delay());
    if delay <= Duration::from_millis(10) {
        return Duration::from_millis(100);
    }
    delay
}

/// A source's picture as a reel holds it.
fn small(image: DynamicImage, turn: Orientation) -> RgbaImage {
    let mut image = shrink(image, STICKER_SIDE);
    image.apply_orientation(turn);
    image.into_rgba8()
}

/// The image at most `side` a side; a smaller one stays. Each pixel counts
/// by its alpha, so what is transparent lends its edge no color.
fn shrink(image: DynamicImage, side: u16) -> DynamicImage {
    let (w, h) = within((image.width(), image.height()), side.into());
    if (w, h) == (image.width(), image.height()) {
        return image;
    }
    if !image.color().has_alpha() {
        return imageops::resize(&image.into_rgb8(), w, h, FilterType::Triangle).into();
    }
    let mut image = image.into_rgba8();
    for pixel in image.pixels_mut() {
        let [r, g, b, a] = pixel.0;
        let times = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
        pixel.0 = [times(r), times(g), times(b), a];
    }
    let mut image = imageops::resize(&image, w, h, FilterType::Triangle);
    for pixel in image.pixels_mut() {
        let [r, g, b, a] = pixel.0;
        let over = |c: u8| (u16::from(c) * 255 / u16::from(a.max(1))).min(255) as u8;
        pixel.0 = [over(r), over(g), over(b), a];
    }
    image.into()
}

#[cfg(test)]
mod tests {
    use image::codecs::gif::GifEncoder;
    use image::metadata::LoopCount;
    use image::{Delay, ExtendedColorType, ImageEncoder as _, Rgba};

    use super::super::{Shape, Source};
    use super::*;

    const RED: Rgba<u8> = Rgba([230, 30, 30, 255]);
    const GREEN: Rgba<u8> = Rgba([30, 200, 60, 255]);
    const BLUE: Rgba<u8> = Rgba([30, 60, 220, 255]);
    const CLEAR: Rgba<u8> = Rgba([0; 4]);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn sticker(source: Source) -> Result<(Sticker, Vec<u8>), ImageError> {
        let dir = tempfile::tempdir().unwrap();
        let made = super::super::make(Shape::Sticker, source, dir.path());
        // The file the pictures waited in is gone.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        match made? {
            Made::Sticker(sticker, webp) => {
                let image = howl_proto::Image::of(&webp);
                let taken = howl_proto::Purpose::Sticker.allows(image, webp.len());
                assert!(taken, "no server takes {sticker:?}");
                assert_eq!(
                    image.map(|i| (i.width, i.height)),
                    Some((sticker.width, sticker.height))
                );
                assert!(sticker.valid());
                Ok((sticker, webp))
            }
            other => panic!("no sticker: {other:?}"),
        }
    }

    /// What a viewer shows: each picture and for how long.
    type Shown = Vec<(RgbaImage, Duration)>;

    /// The sticker as every app gets it, decoded with the `image` crate as
    /// NSH decodes it on Windows, and within the bounds the server and the
    /// apps rely on.
    fn shown(source: Vec<u8>) -> Shown {
        let (sticker, webp) = sticker(Source::Bytes(source)).unwrap();
        assert_eq!(sticker.hash, Hash::of(&webp));
        assert!(webp.len() <= MAX_STICKER);
        assert!(sticker.width.max(sticker.height) <= STICKER_SIDE);
        let decoder = WebPDecoder::new(Cursor::new(&webp)).unwrap();
        let sides = (u32::from(sticker.width), u32::from(sticker.height));
        assert_eq!(decoder.dimensions(), sides);
        if !decoder.has_animation() {
            let image = image::load_from_memory(&webp).unwrap().into_rgba8();
            return vec![(image, Duration::ZERO)];
        }
        assert!(matches!(decoder.loop_count(), LoopCount::Infinite));
        let frames = decoder.into_frames().map(|frame| {
            let frame = frame.unwrap();
            let time = Duration::from(frame.delay());
            assert!(time >= STICKER_FRAME, "{time:?}");
            (frame.into_buffer(), time)
        });
        let shown: Shown = frames.collect();
        assert!(total(&shown) <= STICKER_TIME);
        let decoded = shown.len() * sides.0 as usize * sides.1 as usize * 4;
        assert!(decoded <= MAX_STICKER_DECODED, "{decoded}");
        shown
    }

    fn total(shown: &Shown) -> Duration {
        shown.iter().map(|(_, time)| *time).sum()
    }

    fn near(a: Rgba<u8>, b: Rgba<u8>) -> bool {
        a.0.iter().zip(b.0).all(|(x, y)| x.abs_diff(y) < 40)
    }

    /// `back`, with a green bar that is a tenth of the width and in the
    /// `n`th tenth.
    fn bar(width: u32, height: u32, n: usize, back: Rgba<u8>) -> RgbaImage {
        let tenth = width / 10;
        let from = (n as u32 % 10) * tenth;
        RgbaImage::from_fn(width, height, |x, _| match x {
            x if (from..from + tenth).contains(&x) => GREEN,
            _ => back,
        })
    }

    /// In which tenth the bar is.
    fn tenth(image: &RgbaImage) -> usize {
        let y = image.height() / 2;
        let tenth = image.width() / 10;
        let green = |n: &u32| near(*image.get_pixel(n * tenth + tenth / 2, y), GREEN);
        let tenths: Vec<u32> = (0..10).filter(green).collect();
        assert_eq!(tenths.len(), 1, "one bar: {tenths:?}");
        tenths[0] as usize
    }

    /// `count` pictures of a moving bar on blue, each shown for the next of
    /// `delays`, in ms.
    fn bars(width: u32, height: u32, count: usize, delays: &[u32]) -> Vec<Frame> {
        let delays = delays.iter().cycle();
        (0..count)
            .zip(delays)
            .map(|(n, delay)| {
                let delay = Delay::from_numer_denom_ms(*delay, 1);
                Frame::from_parts(bar(width, height, n, BLUE), 0, 0, delay)
            })
            .collect()
    }

    /// `count` pictures, which are `frames` again and again.
    fn turns(frames: &[Frame], count: usize) -> Vec<Frame> {
        frames.iter().cycle().take(count).cloned().collect()
    }

    fn gif(frames: Vec<Frame>) -> Vec<u8> {
        let mut out = Vec::new();
        GifEncoder::new_with_speed(&mut out, 30)
            .encode_frames(frames)
            .unwrap();
        out
    }

    fn png(image: &RgbaImage) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend(kind);
        out.extend(data);
        let crc = out[4..].iter().fold(!0_u32, |crc, byte| {
            (0..8).fold(crc ^ u32::from(*byte), |c, _| {
                (c >> 1) ^ if c & 1 == 1 { 0xEDB8_8320 } else { 0 }
            })
        });
        out.extend((!crc).to_be_bytes());
        out
    }

    /// The data of a PNG's chunks of this kind, joined.
    fn png_data(png: &[u8], kind: &[u8; 4]) -> Vec<u8> {
        let (mut at, mut out) = (8, Vec::new());
        while at < png.len() {
            let len = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
            if png[at + 4..at + 8] == *kind {
                out.extend(&png[at + 8..at + 8 + len]);
            }
            at += len + 12;
        }
        out
    }

    /// An APNG of whole pictures, each shown for `delay` seconds.
    fn apng(images: &[RgbaImage], delay: (u16, u16)) -> Vec<u8> {
        let first = png(&images[0]);
        let mut out = first[..8].to_vec();
        out.extend(png_chunk(b"IHDR", &png_data(&first, b"IHDR")));
        let count = (images.len() as u32).to_be_bytes();
        out.extend(png_chunk(b"acTL", &[count, [0; 4]].concat()));
        let mut order = 0_u32;
        let mut next = || {
            order += 1;
            (order - 1).to_be_bytes()
        };
        for (i, image) in images.iter().enumerate() {
            let mut control = next().to_vec();
            control.extend(image.width().to_be_bytes());
            control.extend(image.height().to_be_bytes());
            control.extend([0; 8]);
            control.extend(delay.0.to_be_bytes());
            control.extend(delay.1.to_be_bytes());
            control.extend([0, 0]);
            out.extend(png_chunk(b"fcTL", &control));
            let data = png_data(&png(image), b"IDAT");
            match i {
                0 => out.extend(png_chunk(b"IDAT", &data)),
                _ => out.extend(png_chunk(b"fdAT", &[&next()[..], &data].concat())),
            }
        }
        out.extend(png_chunk(b"IEND", &[]));
        out
    }

    fn moving_webp(frames: &[Frame]) -> Vec<u8> {
        let (width, height) = frames[0].buffer().dimensions();
        let format = WebpFormat {
            width: width as u16,
            height: height as u16,
            quality: 90,
            icc: None,
        };
        let mut webp = MovingWebp::new(format, Pictures::Whole).unwrap();
        let mut now = Duration::ZERO;
        for frame in frames {
            webp.push(frame.buffer(), now).unwrap();
            now += Duration::from(frame.delay());
        }
        webp.finish(now).unwrap()
    }

    /// Pixels of 8 colors, as a GIF holds them, in no order.
    fn noise(width: u32, height: u32, seed: u32) -> RgbaImage {
        let mut n = 0x9E37_79B9 ^ (seed + 1).wrapping_mul(0x0101_6B2F);
        RgbaImage::from_fn(width, height, |_, _| {
            n ^= n << 13;
            n ^= n >> 17;
            n ^= n << 5;
            let [r, g, b, _] = n.to_le_bytes().map(|byte| byte / 128 * 255);
            Rgba([r, g, b, 255])
        })
    }

    /// A still keeps its shape and its alpha, a larger one shrinks, and a
    /// smaller one does not grow.
    /// The first picture starts clear at its sides, which the encoder
    /// leaves out of it: the still has them all the same.
    #[test]
    fn a_moving_sticker_s_still_is_its_first_picture() {
        let of = |n: usize| {
            let image = RgbaImage::from_fn(200, 100, |x, y| {
                let inside = (60..140).contains(&x) && (20..80).contains(&y);
                if inside { [RED, BLUE][n % 2] } else { CLEAR }
            });
            Frame::from_parts(image, 0, 0, Delay::from_numer_denom_ms(100, 1))
        };
        let moving = gif((0..4).map(of).collect());
        let (_, webp) = sticker(Source::Bytes(moving)).unwrap();
        let still = howl_proto::webp_still(&webp).unwrap();
        assert!(still.len() < webp.len());
        let decoder = WebPDecoder::new(Cursor::new(&still)).unwrap();
        let frames = decoder.into_frames().collect_frames().unwrap();
        assert_eq!(frames.len(), 1);
        let first = frames[0].buffer();
        assert_eq!(first.dimensions(), (200, 100));
        assert!(near(*first.get_pixel(100, 50), RED));
        assert_eq!(first.get_pixel(5, 5).0[3], 0, "clear");
        let (_, webp) = sticker(Source::Bytes(png(&bar(60, 60, 0, BLUE)))).unwrap();
        assert_eq!(howl_proto::webp_still(&webp), None, "it does not move");
    }

    #[test]
    fn a_still_becomes_a_small_webp_with_its_alpha() {
        let disc = |side: u32| {
            RgbaImage::from_fn(side, side / 2, |x, y| {
                let (dx, dy) = (x.abs_diff(side / 2), y.abs_diff(side / 4));
                let inside = dx * dx + dy * dy < (side / 5) * (side / 5);
                if inside { RED } else { CLEAR }
            })
        };
        for (side, out) in [(1280, 320), (100, 100)] {
            let shown = shown(png(&disc(side)));
            let [(image, _)] = &shown[..] else {
                panic!("moves")
            };
            assert_eq!(image.dimensions(), (out, out / 2));
            assert!(near(*image.get_pixel(out / 2, out / 4), RED));
            assert_eq!(image.get_pixel(2, 2).0[3], 0);
        }
    }

    /// The color of clear pixels, black in most files, is no part of the
    /// edge of what is not clear.
    #[test]
    fn a_shrunk_edge_takes_no_color_from_what_is_clear() {
        // Every other column is clear, so each pixel shrunk is half clear.
        let striped = RgbaImage::from_fn(1280, 1280, |x, _| {
            if x % 2 == 0 {
                Rgba([250, 250, 250, 255])
            } else {
                CLEAR
            }
        });
        let shown = shown(png(&striped));
        let pixel = shown[0].0.get_pixel(160, 160);
        assert!(pixel.0[3].abs_diff(128) < 12, "{pixel:?}");
        assert!(pixel.0[0] > 235, "{pixel:?}");
    }

    #[test]
    fn a_photo_is_turned_and_its_exif_goes() {
        let mut jpeg = Vec::new();
        let halves = RgbaImage::from_fn(400, 200, |x, _| if x < 200 { RED } else { BLUE });
        let halves = DynamicImage::from(halves).into_rgb8();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90);
        // Turned a quarter clockwise, as a phone held upright writes it.
        let turned = b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0GPS 31.23";
        encoder.set_exif_metadata(turned.to_vec()).unwrap();
        encoder.encode_image(&halves).unwrap();
        assert!(jpeg.windows(3).any(|w| w == b"GPS"));
        let (made, webp) = sticker(Source::Bytes(jpeg.clone())).unwrap();
        assert_eq!((made.width, made.height), (160, 320));
        assert!(!webp.windows(3).any(|w| w == b"GPS"));
        assert!(!webp.windows(4).any(|w| w == b"EXIF"));
        let shown = shown(jpeg);
        assert!(near(*shown[0].0.get_pixel(80, 40), RED));
        assert!(near(*shown[0].0.get_pixel(80, 280), BLUE));
    }

    /// A small RGB profile stays. One of another color space, as a gray
    /// photo has, is not the pixels', and a large one is not worth it.
    #[test]
    fn a_small_rgb_profile_stays() {
        let profiled = |space: &[u8; 4], len: usize| {
            let mut icc = vec![7; len];
            icc[16..20].copy_from_slice(space);
            let mut out = Vec::new();
            let mut encoder = image::codecs::png::PngEncoder::new(&mut out);
            encoder.set_icc_profile(icc.clone()).unwrap();
            let image = bar(40, 40, 3, BLUE);
            encoder
                .write_image(&image, 40, 40, ExtendedColorType::Rgba8)
                .unwrap();
            let (_, webp) = sticker(Source::Bytes(out)).unwrap();
            let kept = WebPDecoder::new(Cursor::new(webp)).unwrap().icc_profile();
            (icc, kept.unwrap())
        };
        let (icc, kept) = profiled(b"RGB ", 600);
        assert_eq!(kept, Some(icc));
        assert_eq!(profiled(b"GRAY", 600).1, None);
        assert_eq!(profiled(b"RGB ", MAX_ICC + 1).1, None);
    }

    /// Slow enough, every picture stays, in order and for its own time,
    /// whatever the format.
    #[test]
    fn a_moving_picture_keeps_its_pictures_and_their_times() {
        let frames = bars(200, 100, 12, &[70, 130]);
        let clear: Vec<_> = (0..12).map(|n| bar(200, 100, n, CLEAR)).collect();
        let times: Vec<_> = frames.iter().map(|f| Duration::from(f.delay())).collect();
        let seventy = vec![ms(70); 12];
        for (name, source, times) in [
            ("GIF", gif(frames.clone()), &times),
            ("WebP", moving_webp(&frames), &times),
            ("APNG", apng(&clear, (7, 100)), &seventy),
        ] {
            let shown = shown(source);
            let order: Vec<_> = shown.iter().map(|(image, _)| tenth(image)).collect();
            assert_eq!(order, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 1], "{name}");
            let got: Vec<_> = shown.iter().map(|(_, time)| *time).collect();
            assert_eq!(&got, times, "{name}");
            // The second picture's bar has left the first tenth.
            let left = shown[1].0.get_pixel(10, 50).0[3];
            assert_eq!(left, if name == "APNG" { 0 } else { 255 }, "{name}");
        }
    }

    /// Over 20 a second, some pictures go, spread evenly, and the time to
    /// play it all stays, but for less than a `STICKER_FRAME`.
    #[test]
    fn a_fast_moving_picture_drops_pictures_and_keeps_its_time() {
        // 25 a second for 2 s: every fifth goes.
        let shown_of = |source| {
            let shown = shown(source);
            (shown.len(), total(&shown))
        };
        let gif = gif(bars(100, 50, 50, &[40]));
        assert_eq!(shown_of(gif), (40, ms(2000)));
        // 60 a second, whose delay is no whole number of ms.
        let images: Vec<_> = (0..60).map(|n| bar(100, 50, n, CLEAR)).collect();
        let (count, time) = shown_of(apng(&images, (1, 60)));
        assert!((19..=20).contains(&count), "{count}");
        assert!(time.abs_diff(ms(1000)) <= ms(1), "{time:?}");
    }

    /// Two pictures that take turns so fast that the ones left would all be
    /// the same: each stays, for the shortest time a picture shows.
    #[test]
    fn a_loop_too_fast_to_keep_its_time_plays_slower() {
        let fast = |count| gif(turns(&bars(100, 50, 2, &[20]), count));
        let images: Vec<_> = (0..20).map(|n| bar(100, 50, n % 2, CLEAR)).collect();
        for (name, source, count) in [
            ("one turn of 20 ms", fast(2), 2),
            ("20 ms", fast(4), 4),
            ("25 ms", apng(&images, (1, 40)), 20),
        ] {
            let shown = shown(source);
            let order: Vec<_> = shown.iter().map(|(image, _)| tenth(image)).collect();
            assert_eq!(order, [0, 1].repeat(count / 2), "{name}");
            assert!(shown.iter().all(|(_, time)| *time == STICKER_FRAME));
        }
        // Nothing moves here, however fast.
        assert_eq!(shown(gif(turns(&bars(100, 50, 1, &[20]), 4))).len(), 1);
    }

    /// Nor does a step that takes fewer pictures leave a still.
    #[test]
    fn two_detailed_pictures_in_turns_are_refused_rather_than_stopped() {
        let two = [0, 1].map(|seed| {
            let delay = Delay::from_numer_denom_ms(50, 1);
            Frame::from_parts(noise(320, 320, seed), 0, 0, delay)
        });
        let refused = sticker(Source::Bytes(gif(turns(&two, 24))));
        assert_eq!(refused.err(), Some(ImageError::TooLarge));
    }

    /// The largest and longest at 20 a second is over `MAX_STICKER_DECODED`,
    /// so it shows fewer pictures at its full size.
    #[test]
    fn a_long_one_stays_small_enough_decoded_to_move() {
        let ten = gif(bars(320, 320, 10, &[50]));
        // 13 bytes and the file's color table.
        let (header, rest) = ten.split_at(13 + (6 << (ten[10] & 7)));
        let pictures = rest[..rest.len() - 1].repeat(20);
        let shown = shown([header, &pictures, &[0x3B]].concat());
        assert_eq!(shown[0].0.dimensions(), (320, 320));
        assert_eq!(total(&shown), STICKER_TIME);
        assert_eq!(shown.len(), 142);
    }

    /// Where fewer pictures would lose the only one that differs, a long
    /// one keeps them all, smaller.
    #[test]
    fn a_long_one_with_a_single_change_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut reel = Reel::empty(dir.path()).unwrap();
        (reel.width, reel.height, reel.end) = (320, 320, STICKER_TIME);
        for n in 0..200 {
            let at = STICKER_FRAME * n;
            reel.shown.push(Held { at, moved: n == 3 });
        }
        let sides = |step| reel.cut(step).map(|cut| (cut.width, cut.shown.len()));
        assert_eq!(
            STEPS.each_ref().map(sides),
            [None, None, None, Some((240, 200)), None, None]
        );
    }

    /// An opaque bar over clear ground, each picture as what changed, in a
    /// file that does not say it has alpha, as img2webp writes it.
    #[test]
    fn a_moving_webp_that_hides_its_alpha_keeps_it() {
        let hidden = |back| {
            let format = WebpFormat {
                width: 200,
                height: 100,
                quality: 90,
                icc: None,
            };
            let mut webp = MovingWebp::new(format, Pictures::Changes).unwrap();
            for n in 0..5 {
                let at = ms(100 * n as u64);
                webp.push(&bar(200, 100, n, back), at).unwrap();
            }
            let mut file = webp.finish(ms(500)).unwrap();
            assert_eq!(file[12..16], *b"VP8X");
            file[20] &= !0x10;
            file
        };
        for back in [CLEAR, BLUE] {
            let shown = shown(hidden(back));
            assert_eq!(shown.len(), 5);
            for (n, (image, _)) in shown.iter().enumerate() {
                assert_eq!(tenth(image), n);
                let ground = *image.get_pixel(190, 50);
                assert_eq!(ground.0[3], back.0[3]);
                assert!(back == CLEAR || near(ground, BLUE), "{ground:?}");
            }
        }
    }

    /// What takes too long to read is cut there, as a long one is.
    #[test]
    fn a_large_moving_picture_plays_as_far_as_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let source = gif(bars(100, 50, 8, &[70]));
        let mut moving = Moving::open(&source).unwrap().unwrap();
        // As if it were so large, which takes minutes unoptimized.
        moving.canvas = MAX_READ / 5;
        let mut reel = Reel::empty(dir.path()).unwrap();
        assert_eq!(reel.film(moving, Duration::ZERO), Ok(true));
        assert_eq!(reel.shown.len(), 5);
        assert_eq!(reel.end, ms(350));
    }

    /// As in browsers: a delay of 10 ms or less, which many files have
    /// where they mean none, is 100 ms.
    #[test]
    fn a_picture_with_no_delay_shows_for_a_tenth_of_a_second() {
        let shown = shown(gif(bars(100, 50, 6, &[0, 10])));
        let times: Vec<_> = shown.iter().map(|(_, time)| *time).collect();
        assert_eq!(times, vec![ms(100); 6]);
    }

    #[test]
    fn a_long_moving_picture_is_cut_at_ten_seconds() {
        let shown = shown(gif(bars(100, 50, 150, &[90])));
        assert_eq!(total(&shown), STICKER_TIME);
        assert_eq!(shown.len(), 111);
        // It starts where the source does.
        assert_eq!(tenth(&shown[0].0), 0);
        assert_eq!(tenth(&shown[100].0), 0);
    }

    /// What does not fit loses quality, then size, then pictures, and what
    /// still does not fit is refused.
    #[test]
    fn one_too_detailed_shrinks_until_it_fits_or_is_refused() {
        let noisy = |count: u32, delay| {
            let frames = (0..count).map(|seed| {
                let delay = Delay::from_numer_denom_ms(delay, 1);
                Frame::from_parts(noise(320, 320, seed), 0, 0, delay)
            });
            gif(frames.collect())
        };
        let shown = shown(noisy(24, 50));
        assert_eq!(shown[0].0.dimensions(), (240, 240));
        assert_eq!(total(&shown), ms(1200));
        assert_eq!(shown.len(), 12);
        let refused = sticker(Source::Bytes(noisy(24, 200)));
        assert_eq!(refused.err(), Some(ImageError::TooLarge));
    }

    /// Where little moves, a sticker too large with each picture whole
    /// fits at its full size and pace.
    #[test]
    fn a_detailed_one_that_mostly_stands_still_loses_nothing() {
        let back = noise(320, 320, 0);
        let frames = (0..16).map(|n| {
            let mut image = back.clone();
            imageops::overlay(&mut image, &bar(320, 20, n, BLUE), 0, 150);
            Frame::from_parts(image, 0, 0, Delay::from_numer_denom_ms(50, 1))
        });
        let shown = shown(gif(frames.collect()));
        assert_eq!(shown[0].0.dimensions(), (320, 320));
        assert_eq!(shown.len(), 16);
    }

    #[test]
    fn a_sticker_comes_from_a_path_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("party");
        let source = gif(bars(100, 50, 4, &[100]));
        std::fs::write(&path, &source).unwrap();
        let by_path = sticker(Source::Path(path)).unwrap();
        assert_eq!(by_path, sticker(Source::Bytes(source)).unwrap());
        let gone = sticker(Source::Path(dir.path().join("gone")));
        assert_eq!(gone.err(), Some(ImageError::Unreadable));
    }

    /// A still that is cut off is refused, as is a moving picture before
    /// its first is whole. Cut later, it plays as far as it goes.
    #[test]
    fn what_is_broken_is_refused_or_plays_as_far_as_it_goes() {
        let frames = bars(100, 50, 6, &[100]);
        let images: Vec<_> = frames.iter().map(|f| f.buffer().clone()).collect();
        let (gif, still) = (gif(frames.clone()), png(&images[0]));
        for (name, bytes) in [
            ("GIF", &gif[..40]),
            ("PNG", &still[..still.len() / 2]),
            ("APNG", &apng(&images, (1, 10))[..120]),
            ("WebP", &moving_webp(&frames)[..60]),
            ("text", b"hello"),
            ("nothing", b""),
        ] {
            let refused = sticker(Source::Bytes(bytes.to_vec()));
            assert_eq!(refused.err(), Some(ImageError::Unreadable), "{name}");
        }
        // Without its end mark alone, as many a GIF comes.
        assert_eq!(gif.last(), Some(&0x3B));
        assert_eq!(shown(gif[..gif.len() - 1].to_vec()).len(), 6);
        let half = shown(gif[..gif.len() / 2].to_vec());
        assert!((1..6).contains(&half.len()), "{}", half.len());
    }

    /// A canvas of 4 Gpx, a picture larger than its canvas, and thousands
    /// of pictures cost neither the memory nor the time they ask for.
    #[test]
    fn a_hostile_file_is_refused_or_cut_early() {
        let header = |w: u16, h: u16| {
            let mut out = b"GIF89a".to_vec();
            out.extend(w.to_le_bytes());
            out.extend(h.to_le_bytes());
            // Two colors, black and white.
            out.extend([0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
            out
        };
        // One white pixel, shown for `delay` hundredths of a second, of a
        // picture that says it has these sides.
        let pixel = |w: u16, h: u16, delay: u16| {
            let mut out = vec![0x21, 0xF9, 4, 4];
            out.extend(delay.to_le_bytes());
            out.extend([0, 0, 0x2C, 0, 0, 0, 0]);
            out.extend(w.to_le_bytes());
            out.extend(h.to_le_bytes());
            out.extend([0, 2, 2, 0x4C, 1, 0]);
            out
        };
        let refused = |bytes| sticker(Source::Bytes(bytes)).err();
        let huge = [header(65535, 65535), pixel(1, 1, 5), vec![0x3B]].concat();
        assert_eq!(refused(huge), Some(ImageError::TooLarge));
        let beyond = [header(8, 8), pixel(65535, 65535, 5), vec![0x3B]].concat();
        assert_eq!(refused(beyond), Some(ImageError::Unreadable));
        // Broken after its first 10 s, which no one reads.
        let mut many = [header(16, 16), pixel(1, 1, 2).repeat(100_000)].concat();
        many.extend([0xFF; 100]);
        assert_eq!(shown(many).len(), 1);
    }
}
