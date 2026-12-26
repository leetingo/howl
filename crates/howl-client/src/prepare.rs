//! Turns an image the user picked into the JPEGs a server keeps or into a
//! sticker, names a file the user picked by its hash, and turns a share's
//! still into its JPEG and back. All but the last run once, when the user
//! sends, on a blocking thread, as a phone photo takes about 0.1 s, the
//! hash of a whole chat file up to a second, a long moving sticker several,
//! and the core's thread carries the voice. Decoding and encoding again
//! drops the EXIF, and with it a photo's GPS position, after the pixels
//! took the orientation it gives; an image that makes no picture goes as a
//! file or not at all, as `picture_of` says. A file goes into a part file
//! of the cache as it is read, so only an image is ever read whole.

mod sticker;

use std::io::{Cursor, Read, Seek as _};
use std::path::Path;

use howl_proto::{
    AVATAR_SIDE, GAME_ICON_SIDE, GAME_WIDE, Hash, MAX_FILE, MAX_GAME_ICON, MAX_PICTURE, MAX_SIDE,
    MAX_SMALL, MAX_STILL, Picture, STILL_SIDE, Sticker, THUMB_SIDE, jpeg_dimensions,
};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::{self, FilterType};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageReader, Rgb, RgbImage};

use crate::cache::{Content, PartWriter};
use crate::view::{ImageError, Source, Still};

/// The most pixels the core decodes, as a 50 MP photo takes 200 MB.
pub const MAX_PIXELS: u64 = 50_000_000;
/// The largest image file the core takes: `MAX_PIXELS` at 4 bytes each,
/// more than any image within `MAX_PIXELS` takes compressed. An app checks
/// a file's size before it reads it.
pub const MAX_IMAGE_BYTES: u64 = MAX_PIXELS * 4;
/// A color profile up to this size stays, so a wide-gamut photo keeps its
/// colors; Display P3 takes 536 bytes.
const MAX_ICC: usize = 4 * 1024;
/// Each output's qualities, tried in turn until it fits its bound. The
/// first fits all but noise-like images.
const FULL: &[u8] = &[80, 60, 40];
const THUMB: &[u8] = &[70, 50, 30];
const AVATAR: &[u8] = &[85, 65, 45];
/// Steam compressed these pictures once already, and an icon shows at the
/// size it has, so little may go here.
const GAME_ICON: &[u8] = &[95, 85, 65];
const GAME_WIDE_PICTURE: &[u8] = &[85, 65, 45];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Avatar,
    /// A chat picture, or a file as it is, as `picture_of` says.
    Attachment,
    /// A small WebP, moving if the image moves.
    Sticker,
    /// The icon and the wide picture of a game, from a JPEG of Steam's.
    GameIcon,
    GameWide,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadLimitError {
    TooLarge,
    Unreadable,
}

/// Reads the regular file at `path` if it fits within `max` bytes, reading
/// at most `max + 1` bytes so a file that grows after `stat` never exceeds
/// the bound.
fn read_file_within(path: &Path, max: u64) -> Result<Vec<u8>, ReadLimitError> {
    let meta = std::fs::metadata(path).map_err(|_| ReadLimitError::Unreadable)?;
    if !meta.is_file() {
        return Err(ReadLimitError::Unreadable);
    }
    let file = std::fs::File::open(path).map_err(|_| ReadLimitError::Unreadable)?;
    let meta = file.metadata().map_err(|_| ReadLimitError::Unreadable)?;
    if !meta.is_file() {
        return Err(ReadLimitError::Unreadable);
    }
    read_reader_within(file, meta.len(), max)
}

/// Reads `from`, whose size was reported as `size`, only if within `max`
/// bytes and reading at most `max + 1` bytes.
fn read_reader_within(mut from: impl Read, size: u64, max: u64) -> Result<Vec<u8>, ReadLimitError> {
    if size > max {
        return Err(ReadLimitError::TooLarge);
    }
    let cap = usize::try_from(size.min(max)).unwrap_or(0);
    let mut bytes = Vec::with_capacity(cap);
    from.by_ref()
        .take(max.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| ReadLimitError::Unreadable)?;
    if bytes.len() as u64 > max {
        return Err(ReadLimitError::TooLarge);
    }
    Ok(bytes)
}

/// Reads an image file the user picked. One over `MAX_IMAGE_BYTES` is too
/// large before a byte of it is read.
pub fn read_image(path: &Path) -> Result<Vec<u8>, ImageError> {
    read_file_within(path, MAX_IMAGE_BYTES).map_err(|err| match err {
        ReadLimitError::TooLarge => ImageError::TooLarge,
        ReadLimitError::Unreadable => ImageError::Unreadable,
    })
}

/// The blobs made, each under its hash.
#[derive(Debug, PartialEq)]
pub enum Made {
    /// The full picture's bytes, then the thumbnail's.
    Picture(Picture, [Vec<u8>; 2]),
    Avatar(Hash, Vec<u8>),
    /// A game's icon or wide picture, as its shape says.
    Game(Hash, Vec<u8>),
    /// The sticker, then its WebP.
    Sticker(Sticker, Vec<u8>),
    /// A file as it is, of any size, which a server may refuse.
    File(Hash, Content),
}

/// Makes the blobs of this shape from what the user chose, and writes a
/// file into a part file of `dir`, the cache's. Blocks for as long as a
/// photo takes, or a whole file's hash.
pub fn make(shape: Shape, source: Source, dir: &Path) -> Result<Made, ImageError> {
    match (shape, source) {
        (Shape::Avatar, Source::Bytes(bytes)) => {
            let face = avatar(&bytes)?;
            Ok(Made::Avatar(Hash::of(&face), face))
        }
        (Shape::Avatar, Source::Path(path)) => {
            let face = avatar(&read_image(&path)?)?;
            Ok(Made::Avatar(Hash::of(&face), face))
        }
        (Shape::Attachment, Source::Bytes(bytes)) => match picture_of(&bytes)? {
            Some(picture) => Ok(picture),
            // No file is named for what no server keeps.
            None if bytes.len() > MAX_FILE => Err(ImageError::FileTooLarge),
            None => file(&bytes[..], dir),
        },
        (Shape::Attachment, Source::Path(path)) => attachment(&path, dir),
        (Shape::Sticker, Source::Bytes(mut bytes)) => sticker::make(&mut bytes, dir),
        (Shape::Sticker, Source::Path(path)) => sticker::make(&mut read_image(&path)?, dir),
        (shape @ (Shape::GameIcon | Shape::GameWide), source) => {
            let bytes = match source {
                Source::Bytes(bytes) => bytes,
                Source::Path(path) => read_image(&path)?,
            };
            let picture = match shape {
                Shape::GameIcon => game_icon(&bytes),
                _ => game_wide(&bytes),
            }?;
            Ok(Made::Game(Hash::of(&picture), picture))
        }
    }
}

/// The picture made of an attachment, or `None` if it goes as a file, as it
/// is. An image that makes no picture, as one over `MAX_PIXELS`, goes as a
/// file only without metadata, which in a photo may tell where it was taken.
fn picture_of(bytes: &[u8]) -> Result<Option<Made>, ImageError> {
    match picture(bytes) {
        Ok((picture, jpegs)) => Ok(Some(Made::Picture(picture, jpegs))),
        Err(why) if has_metadata(bytes) => Err(why),
        Err(_) => Ok(None),
    }
}

/// Whether the bytes are an image that holds EXIF, XMP or IPTC, or some that
/// does not read.
fn has_metadata(bytes: &[u8]) -> bool {
    let Ok(mut decoder) = decoder(bytes) else {
        return false;
    };
    [
        decoder.exif_metadata(),
        decoder.xmp_metadata(),
        decoder.iptc_metadata(),
    ]
    .iter()
    .any(|held| !matches!(held, Ok(None)))
}

/// The file at `path` as `picture_of` says, else as a file. Only an image is
/// read whole.
fn attachment(path: &Path, dir: &Path) -> Result<Made, ImageError> {
    let mut from = std::fs::File::open(path).map_err(|_| ImageError::Unreadable)?;
    let meta = from.metadata().map_err(|_| ImageError::Unreadable)?;
    if !meta.is_file() {
        return Err(ImageError::Unreadable);
    }
    let mut head = [0; 32];
    let n = read_head(&mut from, &mut head).map_err(|_| ImageError::Unreadable)?;
    if image::guess_format(&head[..n]).is_ok() && meta.len() <= MAX_IMAGE_BYTES {
        from.rewind().map_err(|_| ImageError::Unreadable)?;
        let bytes = read_reader_within(&mut from, meta.len(), MAX_IMAGE_BYTES)
            .map_err(|_| ImageError::Unreadable)?;
        if let Some(picture) = picture_of(&bytes)? {
            return Ok(picture);
        }
    }
    if meta.len() > MAX_FILE as u64 {
        return Err(ImageError::FileTooLarge);
    }
    from.rewind().map_err(|_| ImageError::Unreadable)?;
    // A file that grew since it was looked at is cut off past the bound,
    // and refused.
    file(from.take(MAX_FILE as u64 + 1), dir)
}

/// As many of the first bytes as fill `head`, or all there are.
fn read_head(from: &mut impl Read, head: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < head.len() {
        match from.read(&mut head[n..])? {
            0 => break,
            read => n += read,
        }
    }
    Ok(n)
}

/// The bytes of `from` as a chat file, in a part file of `dir`: a read
/// that fails is no file, and a write that fails keeps no copy.
fn file(mut from: impl Read, dir: &Path) -> Result<Made, ImageError> {
    let mut part = PartWriter::new(dir).map_err(|_| ImageError::NotSaved)?;
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(ImageError::Unreadable),
        };
        part.write(&buf[..n]).map_err(|_| ImageError::NotSaved)?;
    }
    let (hash, part) = part.finish().map_err(|_| ImageError::NotSaved)?;
    if part.size() > MAX_FILE as u64 {
        return Err(ImageError::FileTooLarge);
    }
    Ok(Made::File(hash, Content::Part(part)))
}

/// JPEG, PNG, WebP or GIF, of which the first frame, as a picture of at
/// most `MAX_SIDE` a side and a thumbnail of at most `THUMB_SIDE`: the
/// picture, then the full JPEG's bytes and the thumbnail's.
pub fn picture(bytes: &[u8]) -> Result<(Picture, [Vec<u8>; 2]), ImageError> {
    let (image, icc) = decode(bytes)?;
    let icc = icc.as_deref();
    let (full, image) = shrink_to(fit(image, u32::from(MAX_SIDE)), FULL, MAX_PICTURE, icc);
    // From the smaller image, as the result is the same and 5 times faster.
    let (thumb, _) = shrink_to(
        fit(image.clone(), u32::from(THUMB_SIDE)),
        THUMB,
        MAX_SMALL,
        icc,
    );
    let picture = Picture {
        full: Hash::of(&full),
        thumb: Hash::of(&thumb),
        width: image.width() as u16,
        height: image.height() as u16,
    };
    Ok((picture, [full, thumb]))
}

/// The middle square, at `AVATAR_SIDE` a side, as an avatar or an icon.
pub fn avatar(bytes: &[u8]) -> Result<Vec<u8>, ImageError> {
    middle(bytes, (AVATAR_SIDE, AVATAR_SIDE), AVATAR, MAX_SMALL)
}

/// The icon of a game, at `GAME_ICON_SIDE` a side.
fn game_icon(bytes: &[u8]) -> Result<Vec<u8>, ImageError> {
    let sides = (GAME_ICON_SIDE, GAME_ICON_SIDE);
    middle(of_steam(bytes)?, sides, GAME_ICON, MAX_GAME_ICON)
}

/// The wide picture of a game, at `GAME_WIDE`.
fn game_wide(bytes: &[u8]) -> Result<Vec<u8>, ImageError> {
    middle(of_steam(bytes)?, GAME_WIDE, GAME_WIDE_PICTURE, MAX_SMALL)
}

/// The bytes, if they may be a picture of Steam's. No user picked them, so
/// what they claim to be is checked before a pixel is decoded.
fn of_steam(bytes: &[u8]) -> Result<&[u8], ImageError> {
    let fits = |(w, h): (u16, u16)| w.max(h) <= MAX_SIDE;
    (jpeg_dimensions(bytes).is_some_and(fits))
        .then_some(bytes)
        .ok_or(ImageError::Unreadable)
}

/// The largest middle part of the image that has the shape of `sides`, at
/// that size.
fn middle(
    bytes: &[u8],
    sides: (u16, u16),
    qualities: &[u8],
    max: usize,
) -> Result<Vec<u8>, ImageError> {
    let (image, icc) = decode(bytes)?;
    let (width, height) = (u32::from(sides.0), u32::from(sides.1));
    let (w, h) = (u64::from(image.width()), u64::from(image.height()));
    let across = (h * u64::from(width) / u64::from(height)).clamp(1, w) as u32;
    let down = (w * u64::from(height) / u64::from(width)).clamp(1, h) as u32;
    let x = (image.width() - across) / 2;
    let y = (image.height() - down) / 2;
    let part = imageops::crop_imm(&image, x, y, across, down).to_image();
    let small = imageops::resize(&part, width, height, FilterType::Triangle);
    encode(&small, qualities, max, icc.as_deref()).ok_or(ImageError::TooLarge)
}

/// The JPEG of a share's still, as a server takes it. `None` for a picture
/// of no pixels or fewer than its sides say.
pub fn still(still: &Still) -> Option<Vec<u8>> {
    let (pixels, _) = still.rgba.as_chunks::<4>();
    let pixels = pixels.iter().flat_map(|[r, g, b, _]| [*r, *g, *b]);
    let image = RgbImage::from_raw(still.width, still.height, pixels.collect())?;
    if image.is_empty() {
        return None;
    }
    let image = fit(image, u32::from(STILL_SIDE));
    Some(shrink_to(image, THUMB, MAX_STILL, None).0)
}

/// The picture of a share's still that `valid_still` passed.
pub fn shown(jpeg: &[u8]) -> Option<Still> {
    let (image, _) = decode(jpeg).ok()?;
    let (width, height) = image.dimensions();
    let rgba = (image.pixels()).flat_map(|Rgb([r, g, b])| [*r, *g, *b, 255]);
    let rgba = rgba.collect();
    Some(Still {
        width,
        height,
        rgba,
    })
}

/// The pixels as the EXIF says to show them, on white where they were
/// transparent, and the color profile, if small.
fn decode(bytes: &[u8]) -> Result<(RgbImage, Option<Vec<u8>>), ImageError> {
    let (image, icc) = pixels(bytes)?;
    Ok((on_white(image), icc))
}

/// The pixels as the EXIF says to show them, and the color profile, if
/// small.
fn pixels(bytes: &[u8]) -> Result<(DynamicImage, Option<Vec<u8>>), ImageError> {
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(ImageError::TooLarge);
    }
    let mut decoder = decoder(bytes)?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err(ImageError::Unreadable);
    }
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(ImageError::TooLarge);
    }
    // A broken EXIF only loses the turn.
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let icc = decoder.icc_profile().ok().flatten();
    let icc = icc.filter(|p| p.len() <= MAX_ICC);
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| ImageError::Unreadable)?;
    image.apply_orientation(orientation);
    Ok((image, icc))
}

fn decoder(bytes: &[u8]) -> Result<impl ImageDecoder + '_, ImageError> {
    (ImageReader::new(Cursor::new(bytes)).with_guessed_format())
        .map_err(|_| ImageError::Unreadable)?
        .into_decoder()
        .map_err(|_| ImageError::Unreadable)
}

/// JPEG has no transparency.
fn on_white(image: DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.into_rgb8();
    }
    let rgba = image.into_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let over = |c: u8| ((u16::from(c) * u16::from(a) + 255 * u16::from(255 - a)) / 255) as u8;
        Rgb([over(r), over(g), over(b)])
    })
}

/// Shrinks the image to at most `side` a side; a smaller one stays.
fn fit(image: RgbImage, side: u32) -> RgbImage {
    let (w, h) = within(image.dimensions(), side);
    if (w, h) == image.dimensions() {
        return image;
    }
    imageops::resize(&image, w, h, FilterType::Triangle)
}

/// These sides shrunk to at most `side`; smaller ones stay. The short side
/// rounds to the nearest pixel, so a thumbnail made from the full picture
/// keeps the original's shape.
fn within((w, h): (u32, u32), side: u32) -> (u32, u32) {
    let long = u64::from(w.max(h));
    if long <= u64::from(side) {
        return (w, h);
    }
    let scale = |n: u32| ((u64::from(n) * u64::from(side) + long / 2) / long).max(1) as u32;
    (scale(w), scale(h))
}

/// The JPEG at the first quality that fits `max` bytes, and the image it
/// holds: one that fits at none shrinks by a quarter and tries again.
fn shrink_to(
    mut image: RgbImage,
    qualities: &[u8],
    max: usize,
    icc: Option<&[u8]>,
) -> (Vec<u8>, RgbImage) {
    loop {
        if let Some(out) = encode(&image, qualities, max, icc) {
            return (out, image);
        }
        let (w, h) = image.dimensions();
        image = fit(image, w.max(h) * 3 / 4);
    }
}

fn encode(image: &RgbImage, qualities: &[u8], max: usize, icc: Option<&[u8]>) -> Option<Vec<u8>> {
    qualities.iter().find_map(|&quality| {
        let mut out = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut out, quality);
        if let Some(icc) = icc {
            // The encoder takes any profile; one it did not is no loss.
            let _ = encoder.set_icc_profile(icc.to_vec());
        }
        // An image in memory, of nonzero sides, always encodes.
        encoder.encode_image(image).ok()?;
        (out.len() <= max).then_some(out)
    })
}

#[cfg(test)]
mod tests {
    use howl_proto::{Image, Purpose, jpeg_dimensions};
    use image::{ImageFormat, Rgba, RgbaImage};

    use super::*;

    const RED: Rgb<u8> = Rgb([255, 0, 0]);
    const BLUE: Rgb<u8> = Rgb([0, 0, 255]);

    /// Red on the left, blue on the right.
    fn halves(width: u32, height: u32) -> RgbImage {
        RgbImage::from_fn(width, height, |x, _| if x < width / 2 { RED } else { BLUE })
    }

    fn jpeg(image: &RgbImage) -> Vec<u8> {
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 90)
            .encode_image(image)
            .unwrap();
        out
    }

    fn png(image: &RgbaImage) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// An APP1 segment with an EXIF orientation, which a camera writes
    /// instead of turning the pixels, and a GPS tag's worth of bytes.
    fn with_exif(jpeg: &[u8], orientation: u16) -> Vec<u8> {
        let mut tiff = b"MM\0\x2a\0\0\0\x08\0\x01".to_vec();
        tiff.extend([0x01, 0x12, 0x00, 0x03, 0, 0, 0, 1]);
        tiff.extend(orientation.to_be_bytes());
        tiff.extend([0, 0, 0, 0, 0, 0]);
        tiff.extend(b"GPS 31.2304 N 120.1551 E");
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend(tiff);
        let mut out = jpeg[..2].to_vec();
        out.extend([0xFF, 0xE1]);
        out.extend(((app1.len() + 2) as u16).to_be_bytes());
        out.extend(app1);
        out.extend(&jpeg[2..]);
        out
    }

    fn decoded(jpeg: &[u8]) -> RgbImage {
        image::load_from_memory(jpeg).unwrap().into_rgb8()
    }

    fn near(a: Rgb<u8>, b: Rgb<u8>) -> bool {
        a.0.iter().zip(b.0).all(|(x, y)| x.abs_diff(y) < 40)
    }

    #[test]
    fn a_photo_shrinks_to_the_largest_side_with_a_thumbnail_both_kept_by_a_server() {
        let (p, [full, thumb]) = picture(&jpeg(&halves(4032, 2268))).unwrap();
        assert_eq!((p.width, p.height), (2048, 1152));
        assert_eq!(jpeg_dimensions(&full), Some((2048, 1152)));
        assert_eq!(jpeg_dimensions(&thumb), Some((480, 270)));
        assert!(Purpose::Full.allows(Image::of(&full), full.len()));
        assert!(Purpose::Thumb.allows(Image::of(&thumb), thumb.len()));
        // A small one keeps its size.
        let (small, [_, thumb]) = picture(&jpeg(&halves(300, 200))).unwrap();
        assert_eq!((small.width, small.height), (300, 200));
        assert_eq!(jpeg_dimensions(&thumb), Some((300, 200)));
    }

    #[test]
    fn the_exif_turns_the_pixels_and_then_goes() {
        let turned = with_exif(&jpeg(&halves(40, 20)), 6);
        let (p, [full, thumb]) = picture(&turned).unwrap();
        assert_eq!((p.width, p.height), (20, 40));
        // Turned a quarter clockwise, the left half is the top one.
        let out = decoded(&full);
        assert!(near(*out.get_pixel(10, 5), RED));
        assert!(near(*out.get_pixel(10, 35), BLUE));
        for blob in [&full, &thumb, &avatar(&turned).unwrap()] {
            assert!(!blob.windows(4).any(|w| w == b"Exif"));
            assert!(!blob.windows(3).any(|w| w == b"GPS"));
        }
    }

    #[test]
    fn a_games_pictures_take_the_sides_a_server_keeps() {
        let made = |shape, w, h| {
            let source = Source::Bytes(with_exif(&jpeg(&halves(w, h)), 1));
            match make(shape, source, Path::new("")) {
                Ok(Made::Game(hash, bytes)) if hash == Hash::of(&bytes) => Some(bytes),
                Ok(_) => panic!("another shape"),
                Err(_) => None,
            }
        };
        for (shape, purpose, sources) in [
            (
                Shape::GameIcon,
                Purpose::GameIcon,
                [(32, 32), (64, 64), (33, 32), (1, 1)],
            ),
            (
                Shape::GameWide,
                Purpose::GameWide,
                [(460, 215), (920, 430), (460, 200), (1, 2048)],
            ),
        ] {
            for (w, h) in sources {
                let picture = made(shape, w, h).unwrap();
                assert!(purpose.allows(Image::of(&picture), picture.len()));
                assert!(!picture.windows(4).any(|w| w == b"Exif"), "{w}x{h}");
            }
            assert_eq!(made(shape, 2049, 10), None, "too large to decode");
        }
        let cut = decoded(&made(Shape::GameWide, 920, 215).unwrap());
        assert!(near(*cut.get_pixel(10, 100), RED));
        assert!(near(*cut.get_pixel(450, 100), BLUE));
        let png = png(&RgbaImage::new(32, 32));
        let made = make(Shape::GameIcon, Source::Bytes(png), Path::new(""));
        assert!(matches!(made, Err(ImageError::Unreadable)), "no JPEG");
    }

    #[test]
    fn an_avatar_is_the_middle_square_at_256() {
        // Blue, then red in the middle third, then blue.
        let wide = RgbImage::from_fn(
            600,
            200,
            |x, _| {
                if (200..400).contains(&x) { RED } else { BLUE }
            },
        );
        let face = avatar(&jpeg(&wide)).unwrap();
        assert!(Purpose::Avatar.allows(Image::of(&face), face.len()));
        assert_eq!(jpeg_dimensions(&face), Some((256, 256)));
        let out = decoded(&face);
        assert!(near(*out.get_pixel(5, 128), RED));
        assert!(near(*out.get_pixel(250, 128), RED));
        // A tiny one grows to the size a server takes.
        let tiny = avatar(&jpeg(&halves(16, 16))).unwrap();
        assert_eq!(jpeg_dimensions(&tiny), Some((256, 256)));
    }

    #[test]
    fn transparency_is_white_and_a_gif_gives_its_first_frame() {
        let clear = RgbaImage::from_pixel(64, 64, Rgba([0, 0, 0, 0]));
        let (_, [full, _]) = picture(&png(&clear)).unwrap();
        assert!(near(
            *decoded(&full).get_pixel(32, 32),
            Rgb([255, 255, 255])
        ));

        let mut gif = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
            let frame = |c| image::Frame::new(RgbaImage::from_pixel(32, 32, c));
            encoder.encode_frame(frame(Rgba([255, 0, 0, 255]))).unwrap();
            encoder.encode_frame(frame(Rgba([0, 0, 255, 255]))).unwrap();
        }
        let (_, [full, _]) = picture(&gif).unwrap();
        assert!(near(*decoded(&full).get_pixel(16, 16), RED));
    }

    fn noise(width: u32, height: u32) -> RgbImage {
        let mut n = 0x9E37_79B9_u32;
        RgbImage::from_fn(width, height, |_, _| {
            n ^= n << 13;
            n ^= n >> 17;
            n ^= n << 5;
            let [r, g, b, _] = n.to_le_bytes();
            Rgb([r, g, b])
        })
    }

    #[test]
    fn noise_takes_a_lower_quality_or_fewer_pixels_to_fit() {
        let noise = noise(2048, 2048);
        let (p, [full, thumb]) = picture(&jpeg(&noise)).unwrap();
        assert!(p.width < 2048);
        assert_eq!(jpeg_dimensions(&full), Some((p.width, p.height)));
        assert!(Purpose::Full.allows(Image::of(&full), full.len()));
        assert!(Purpose::Thumb.allows(Image::of(&thumb), thumb.len()));
        let face = imageops::resize(&noise, 256, 256, FilterType::Nearest);
        let face = avatar(&jpeg(&face)).unwrap();
        assert!(Purpose::Avatar.allows(Image::of(&face), face.len()));
    }

    #[test]
    fn a_still_becomes_a_jpeg_a_server_takes_and_back() {
        let of = |image: &RgbImage| Still {
            width: image.width(),
            height: image.height(),
            rgba: (image.pixels())
                .flat_map(|p| [p.0[0], p.0[1], p.0[2], 255])
                .collect(),
        };
        let jpeg = still(&of(&halves(1920, 1080))).unwrap();
        assert!(howl_proto::valid_still(&jpeg));
        let back = shown(&jpeg).unwrap();
        assert_eq!((back.width, back.height), (480, 270));
        assert_eq!(back.rgba.len(), 480 * 270 * 4);
        let first: [u8; 4] = back.rgba[..4].try_into().unwrap();
        assert!(near(Rgb([first[0], first[1], first[2]]), RED));
        assert_eq!(first[3], 255);

        let jpeg = still(&of(&noise(480, 480))).unwrap();
        assert!(howl_proto::valid_still(&jpeg), "noise too");
        for (width, height, len) in [(0, 0, 0), (0, 4, 0), (4, 4, 12)] {
            let rgba = vec![0; len].into();
            let bad = Still {
                width,
                height,
                rgba,
            };
            assert_eq!(still(&bad), None);
        }
    }

    #[test]
    fn what_is_no_image_or_too_large_is_refused() {
        assert_eq!(picture(b"hello").err(), Some(ImageError::Unreadable));
        let cut = jpeg(&halves(64, 64));
        assert_eq!(
            picture(&cut[..cut.len() / 2]).err(),
            Some(ImageError::Unreadable)
        );
        // The core reads no further than its sides.
        let huge = huge(10_000, 5_001);
        assert_eq!(avatar(&huge).err(), Some(ImageError::TooLarge));
    }

    /// A JPEG whose frame header says these sides.
    fn huge(width: u16, height: u16) -> Vec<u8> {
        let mut huge = jpeg(&halves(8, 8));
        let frame = huge.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        huge[frame + 5..frame + 7].copy_from_slice(&height.to_be_bytes());
        huge[frame + 7..frame + 9].copy_from_slice(&width.to_be_bytes());
        huge
    }

    /// A PNG with an EXIF of no entries.
    fn png_with_exif(image: &RgbImage) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = image::codecs::png::PngEncoder::new(&mut out);
        let exif = b"II*\0\x08\0\0\0\0\0\0\0\0\0".to_vec();
        encoder.set_exif_metadata(exif).unwrap();
        image.write_with_encoder(encoder).unwrap();
        out
    }

    /// A photo that makes no picture, as it is too large or cut off, goes
    /// nowhere: its EXIF would tell everyone where it was taken. A large
    /// image that holds none, such as a map, goes as a file.
    #[test]
    fn a_photo_too_large_for_a_picture_never_goes_with_its_position() {
        let dir = tempfile::tempdir().unwrap();
        let attach = |bytes: &[u8]| {
            let path = dir.path().join("photo.jpg");
            std::fs::write(&path, bytes).unwrap();
            [Source::Bytes(bytes.to_vec()), Source::Path(path)]
                .map(|source| make(Shape::Attachment, source, dir.path()))
        };
        for (width, height) in [(12_000, 9_000), (16_320, 12_240)] {
            let map = huge(width, height);
            for made in attach(&map) {
                assert!(matches!(made, Ok(Made::File(hash, _)) if hash == Hash::of(&map)));
            }
            for made in attach(&with_exif(&map, 1)) {
                assert_eq!(made, Err(ImageError::TooLarge));
            }
        }
        // One cut off within its pixels.
        let photo = png_with_exif(&halves(64, 64));
        let cut = &photo[..photo.len() - 40];
        for made in attach(cut) {
            assert_eq!(made, Err(ImageError::Unreadable));
        }
    }

    /// A file too large is refused from its size alone, which a file that
    /// will not read shows.
    #[test]
    fn a_file_too_large_is_refused_before_it_is_read() {
        struct Unreadable;
        impl Read for Unreadable {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
        }
        let refused = read_reader_within(Unreadable, MAX_IMAGE_BYTES + 1, MAX_IMAGE_BYTES);
        assert_eq!(refused, Err(ReadLimitError::TooLarge));
        let read = read_reader_within(Unreadable, MAX_IMAGE_BYTES, MAX_IMAGE_BYTES);
        assert_eq!(read, Err(ReadLimitError::Unreadable));
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read_file_within(dir.path(), 16),
            Err(ReadLimitError::Unreadable)
        );
        // A reader whose stream grows past the reported size stops at max + 1.
        let mut grown = std::io::Cursor::new(vec![b'x'; 20]);
        assert_eq!(
            read_reader_within(&mut grown, 4, 8),
            Err(ReadLimitError::TooLarge)
        );
        assert_eq!(grown.position(), 9);
        let path = dir.path().join("photo.jpg");
        std::fs::write(&path, b"bytes").unwrap();
        assert_eq!(read_image(&path).unwrap(), b"bytes");
    }

    /// A small color profile stays, so a wide-gamut photo keeps its
    /// colors; a larger one goes.
    #[test]
    fn a_small_color_profile_stays_and_a_large_one_goes() {
        let profiled = |icc: Vec<u8>| {
            let mut out = Vec::new();
            let mut encoder = JpegEncoder::new_with_quality(&mut out, 90);
            encoder.set_icc_profile(icc).unwrap();
            encoder.encode_image(&halves(64, 64)).unwrap();
            out
        };
        let kept = |jpeg: &[u8]| {
            let reader = ImageReader::new(Cursor::new(jpeg)).with_guessed_format();
            reader
                .unwrap()
                .into_decoder()
                .unwrap()
                .icc_profile()
                .unwrap()
        };
        let small = vec![7; MAX_ICC];
        let face = avatar(&profiled(small.clone())).unwrap();
        assert_eq!(kept(&face), Some(small));
        let face = avatar(&profiled(vec![7; MAX_ICC + 1])).unwrap();
        assert_eq!(kept(&face), None);
    }

    /// The bytes of a file the core made, as the cache would keep them.
    fn kept(made: Result<Made, ImageError>) -> (Hash, Vec<u8>) {
        let Ok(Made::File(hash, Content::Part(part))) = made else {
            panic!("no file: {made:?}")
        };
        let dir = tempfile::tempdir().unwrap();
        let job = crate::cache::FileJob::Write(hash, Content::Part(part));
        assert_eq!(
            job.run(dir.path()),
            Some(crate::cache::FileDone::Saved(hash, true))
        );
        (
            hash,
            std::fs::read(crate::cache::path(dir.path(), hash)).unwrap(),
        )
    }

    #[test]
    fn what_is_made_comes_under_its_hash() {
        let dir = tempfile::tempdir().unwrap();
        let photo = jpeg(&halves(900, 600));
        let made = make(Shape::Attachment, Source::Bytes(photo.clone()), dir.path());
        let Ok(Made::Picture(p, [full, thumb])) = made else {
            panic!("no picture")
        };
        assert_eq!((p.width, p.height), (900, 600));
        assert_eq!((Hash::of(&full), Hash::of(&thumb)), (p.full, p.thumb));
        let made = make(Shape::Avatar, Source::Bytes(photo.clone()), dir.path());
        let Ok(Made::Avatar(face, bytes)) = made else {
            panic!("no avatar")
        };
        assert_eq!(Hash::of(&bytes), face);
    }

    /// The bytes decide, whatever the name or type said: what no picture
    /// is made of goes as a file, as it is, if a server keeps one.
    #[test]
    fn an_attachment_is_a_picture_only_if_the_core_reads_one() {
        let dir = tempfile::tempdir().unwrap();
        let attach = |bytes: Vec<u8>| make(Shape::Attachment, Source::Bytes(bytes), dir.path());
        let pdf = b"%PDF-1.7 named scan.jpg".to_vec();
        assert_eq!(kept(attach(pdf.clone())), (Hash::of(&pdf), pdf));
        let heic = b"\0\0\0\x18ftypheic\0\0\0\0".to_vec();
        assert!(matches!(attach(heic), Ok(Made::File(..))));
        let large = vec![0; MAX_FILE + 1];
        assert_eq!(attach(large), Err(ImageError::FileTooLarge));
    }

    /// A file the system gives by its path is read only as far as needed:
    /// an image whole, to make its picture, any other file into the cache
    /// a part at a time, and one over `MAX_FILE` not at all.
    #[test]
    fn an_attachment_by_path_is_read_only_as_far_as_needed() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            make(Shape::Attachment, Source::Path(path), dir.path())
        };
        let photo = jpeg(&halves(900, 600));
        assert!(matches!(at("photo.jpg", &photo), Ok(Made::Picture(..))));
        let notes: Vec<u8> = (0..300_000).map(|i| (i % 251) as u8).collect();
        assert_eq!(kept(at("notes.bin", &notes)), (Hash::of(&notes), notes));
        // Named as a PNG, but no image the core reads.
        let broken = b"\x89PNG\r\n\x1a\n and no more".to_vec();
        assert_eq!(kept(at("broken.png", &broken)).1, broken);
        let large = dir.path().join("large.bin");
        let file = std::fs::File::create(&large).unwrap();
        file.set_len(MAX_FILE as u64 + 1).unwrap();
        let made = make(Shape::Attachment, Source::Path(large), dir.path());
        assert_eq!(made, Err(ImageError::FileTooLarge));
        let missing = Source::Path(dir.path().join("gone"));
        let made = make(Shape::Attachment, missing, dir.path());
        assert_eq!(made, Err(ImageError::Unreadable));
        let folder = make(
            Shape::Attachment,
            Source::Path(dir.path().into()),
            dir.path(),
        );
        assert_eq!(folder, Err(ImageError::Unreadable));
    }
}
