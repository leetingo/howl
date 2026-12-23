//! WebP, still and moving, as libwebp encodes it: lossy, with the alpha.
#![warn(clippy::undocumented_unsafe_blocks)]

use std::ffi::c_int;
use std::mem;
use std::ptr::{self, NonNull};
use std::time::Duration;

use libwebp_sys as sys;

/// In the first byte of a VP8X chunk's data, at 20 in the file.
const ALPHA_FLAG: u8 = 0x10;
/// In the same byte.
const MOVING_FLAG: u8 = 0x02;
const MUX_ABI: c_int = sys::WEBP_MUX_ABI_VERSION as c_int;
const ENCODER_ABI: c_int = sys::WEBP_ENCODER_ABI_VERSION as c_int;

/// The bytes of straight RGBA pixels of one size, rows top to bottom with
/// no padding, and how they are encoded.
#[derive(Clone, Copy, Debug)]
pub struct WebpFormat<'a> {
    pub width: u16,
    pub height: u16,
    /// From 0 to 100.
    pub quality: u8,
    /// The pixels' color profile, which the WebP then carries.
    pub icc: Option<&'a [u8]>,
}

/// How a moving WebP holds its pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pictures {
    /// Each whole. No larger where all of the picture moves.
    Whole,
    /// Each as what changed, and one in 9 to 17 whole. Much smaller where
    /// most of the picture stands still. libwebp keeps a block that
    /// changed a little, the more the lower the quality, so a smooth
    /// surface that moves breaks into squares.
    Changes,
}

/// One picture as a WebP. `None` without the memory for it, or for sides
/// that no WebP has: 0, or over 16383.
///
/// # Panics
///
/// When `rgba` holds another number of pixels than the format says.
pub fn webp(format: WebpFormat, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut picture = Picture::import(format, rgba)?;
    let mut written = Written::new();
    picture.0.writer = Some(sys::WebPMemoryWrite);
    picture.0.custom_ptr = ptr::from_mut(&mut written.0).cast();
    // SAFETY: the picture is initialized and holds its pixels, and its
    // writer's target is a memory writer that outlives the call.
    let done = unsafe { sys::WebPEncode(&config(format.quality)?, &mut picture.0) };
    if done == 0 {
        return None;
    }
    // SAFETY: the writer holds `size` bytes at `mem` until it is dropped,
    // and a finished encode wrote at least the header, so `mem` is set.
    let bytes = unsafe { std::slice::from_raw_parts(written.0.mem, written.0.size) };
    match format.icc {
        Some(icc) => with_profile(bytes, icc),
        None => Some(bytes.to_vec()),
    }
}

/// Has the header of a moving WebP say that it has alpha. Any other file
/// stays as it is.
///
/// libwebp says so only if a part it encoded has alpha, and an opaque part
/// may move over ground no part was drawn on. The image crate, and with it
/// the Windows app, then shows that ground black. Of a file whose every
/// pixel was drawn opaque, the flag changes nothing that is shown.
pub fn say_alpha(file: &mut [u8]) {
    let extended = file.starts_with(b"RIFF") && file.get(8..16) == Some(b"WEBPVP8X");
    if let Some(flags) = file.get_mut(20)
        && extended
        && *flags & MOVING_FLAG != 0
    {
        *flags |= ALPHA_FLAG;
    }
}

/// Pictures of one size as a moving WebP, which plays without end. It
/// holds the encoded pictures and a few raw ones.
pub struct MovingWebp<'a> {
    raw: NonNull<sys::WebPAnimEncoder>,
    format: WebpFormat<'a>,
    config: sys::WebPConfig,
    /// Some pixel of some picture is not opaque.
    clear: bool,
}

impl<'a> MovingWebp<'a> {
    /// `None` without the memory for it, or for a side of 0. One over
    /// 16383 fails the first `push`.
    pub fn new(format: WebpFormat<'a>, pictures: Pictures) -> Option<Self> {
        let config = config(format.quality)?;
        // SAFETY: the struct holds only integers, which may be zero.
        let mut options: sys::WebPAnimEncoderOptions = unsafe { mem::zeroed() };
        // SAFETY: the options are writable, and stay so for the call.
        if unsafe { sys::WebPAnimEncoderOptionsInitInternal(&mut options, MUX_ABI) } == 0 {
            return None;
        }
        // The fewest and the most pictures from one whole one to the next.
        (options.kmin, options.kmax) = match pictures {
            Pictures::Whole => (0, 1),
            Pictures::Changes => (9, 17),
        };
        // SAFETY: the options are initialized, and libwebp checks the sides.
        let raw = unsafe {
            sys::WebPAnimEncoderNewInternal(
                c_int::from(format.width),
                c_int::from(format.height),
                &options,
                MUX_ABI,
            )
        };
        let moving = Self {
            raw: NonNull::new(raw)?,
            format,
            config,
            clear: false,
        };
        if let Some(icc) = format.icc {
            // SAFETY: the encoder is live, the name has 4 bytes, and
            // libwebp copies the profile.
            let set = unsafe { sys::WebPAnimEncoderSetChunk(raw, c"ICCP".as_ptr(), &data(icc), 1) };
            if set != sys::WebPMuxError::WEBP_MUX_OK {
                return None;
            }
        }
        Some(moving)
    }

    /// Shows `rgba` from `at`, counted from the start, until the next
    /// picture. `None` without the memory for it, or for a time before
    /// the last picture's.
    ///
    /// # Panics
    ///
    /// When `rgba` holds another number of pixels than the format says.
    pub fn push(&mut self, rgba: &[u8], at: Duration) -> Option<()> {
        let mut picture = Picture::import(self.format, rgba)?;
        self.clear |= rgba.as_chunks::<4>().0.iter().any(|[.., a]| *a != 255);
        // SAFETY: the encoder is live, and the picture of its size holds
        // its pixels. The encoder keeps no pointer to it after the call.
        let added = unsafe {
            sys::WebPAnimEncoderAdd(self.raw.as_ptr(), &mut picture.0, millis(at)?, &self.config)
        };
        (added != 0).then_some(())
    }

    /// The WebP, whose last picture shows until `end`. `None` as for
    /// `push`, or without a picture.
    pub fn finish(self, end: Duration) -> Option<Vec<u8>> {
        let end = millis(end)?;
        let mut out = Assembled(sys::WebPData::default());
        // SAFETY: the encoder is live; no picture means the end. The
        // assembled bytes are `out`'s, which frees them.
        let done = unsafe {
            sys::WebPAnimEncoderAdd(self.raw.as_ptr(), ptr::null_mut(), end, ptr::null()) != 0
                && sys::WebPAnimEncoderAssemble(self.raw.as_ptr(), &mut out.0) != 0
        };
        let mut out = done.then(|| out.to_vec())?;
        if self.clear {
            say_alpha(&mut out);
        }
        Some(out)
    }
}

impl Drop for MovingWebp<'_> {
    fn drop(&mut self) {
        // SAFETY: this value owns the encoder and does not use it again.
        unsafe { sys::WebPAnimEncoderDelete(self.raw.as_ptr()) };
    }
}

/// The still WebP `webp` with the color profile added.
fn with_profile(webp: &[u8], icc: &[u8]) -> Option<Vec<u8>> {
    struct Mux(NonNull<sys::WebPMux>);
    impl Drop for Mux {
        fn drop(&mut self) {
            // SAFETY: this value owns the mux and does not use it again.
            unsafe { sys::WebPMuxDelete(self.0.as_ptr()) };
        }
    }
    // SAFETY: `webp` outlives the mux, which does not copy it.
    let mux = Mux(NonNull::new(unsafe {
        sys::WebPMuxCreateInternal(&data(webp), 0, MUX_ABI)
    })?);
    let mut out = Assembled(sys::WebPData::default());
    // SAFETY: the mux is live, the name has 4 bytes, and `icc` outlives
    // the mux, which does not copy it. The assembled bytes are `out`'s,
    // which frees them.
    let done = unsafe {
        sys::WebPMuxSetChunk(mux.0.as_ptr(), c"ICCP".as_ptr(), &data(icc), 0)
            == sys::WebPMuxError::WEBP_MUX_OK
            && sys::WebPMuxAssemble(mux.0.as_ptr(), &mut out.0) == sys::WebPMuxError::WEBP_MUX_OK
    };
    done.then(|| out.to_vec())
}

/// Lossy at this quality, at libwebp's default effort.
///
/// libwebp's initializers leave the padding of their structs as it was, so
/// each struct here starts from zeros.
fn config(quality: u8) -> Option<sys::WebPConfig> {
    let preset = sys::WebPPreset::WEBP_PRESET_DEFAULT;
    // SAFETY: the struct holds numbers and an enum, whose zero is a variant.
    let mut config: sys::WebPConfig = unsafe { mem::zeroed() };
    // SAFETY: the config is writable, and stays so for the call.
    let done = unsafe {
        sys::WebPConfigInitInternal(
            &mut config,
            preset,
            f32::from(quality.min(100)),
            ENCODER_ABI,
        )
    };
    (done != 0).then_some(config)
}

fn millis(at: Duration) -> Option<c_int> {
    c_int::try_from(at.as_millis()).ok()
}

/// `bytes` as libwebp takes them: a pointer, which borrows nothing.
fn data(bytes: &[u8]) -> sys::WebPData {
    sys::WebPData {
        bytes: bytes.as_ptr(),
        size: bytes.len(),
    }
}

/// A picture's pixels, in libwebp's memory.
struct Picture(sys::WebPPicture);

impl Picture {
    fn import(format: WebpFormat, rgba: &[u8]) -> Option<Self> {
        let (width, height) = (c_int::from(format.width), c_int::from(format.height));
        let pixels = usize::from(format.width) * usize::from(format.height);
        assert_eq!(rgba.len(), pixels * 4, "the pixels of one picture");
        // SAFETY: the struct holds integers, pointers and optional functions,
        // which may be null, and two enums, whose zeros are variants.
        let mut picture = Self(unsafe { mem::zeroed() });
        // SAFETY: the picture is writable, and stays so for the call.
        if unsafe { sys::WebPPictureInitInternal(&mut picture.0, ENCODER_ABI) } == 0 {
            return None;
        }
        picture.0.use_argb = 1;
        picture.0.width = width;
        picture.0.height = height;
        // SAFETY: the picture is initialized, and `rgba` holds `height`
        // rows of `width` pixels, which the call copies.
        let read = unsafe { sys::WebPPictureImportRGBA(&mut picture.0, rgba.as_ptr(), width * 4) };
        (read != 0).then_some(picture)
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        // SAFETY: the picture is initialized, and its pixels are its own.
        unsafe { sys::WebPPictureFree(&mut self.0) };
    }
}

/// What libwebp encodes a still picture into.
struct Written(sys::WebPMemoryWriter);

impl Written {
    fn new() -> Self {
        // SAFETY: the struct holds integers and a pointer, which may be null.
        let mut writer = Self(unsafe { mem::zeroed() });
        // SAFETY: the writer is writable, and stays so for the call.
        unsafe { sys::WebPMemoryWriterInit(&mut writer.0) };
        writer
    }
}

impl Drop for Written {
    fn drop(&mut self) {
        // SAFETY: the writer is initialized and owns its bytes.
        unsafe { sys::WebPMemoryWriterClear(&mut self.0) };
    }
}

/// A whole WebP in memory libwebp allocated, or null before that.
struct Assembled(sys::WebPData);

impl Assembled {
    /// The bytes; none before there is a WebP.
    fn to_vec(&self) -> Vec<u8> {
        if self.0.bytes.is_null() {
            return Vec::new();
        }
        // SAFETY: libwebp gave `size` bytes at `bytes`, live until this
        // value drops.
        unsafe { std::slice::from_raw_parts(self.0.bytes, self.0.size) }.to_vec()
    }
}

impl Drop for Assembled {
    fn drop(&mut self) {
        // SAFETY: the bytes are null or libwebp's own, and not used again.
        unsafe { sys::WebPDataClear(&mut self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: [u8; 4] = [255, 0, 0, 255];
    const CLEAR: [u8; 4] = [0; 4];

    fn format(width: u16, height: u16) -> WebpFormat<'static> {
        WebpFormat {
            width,
            height,
            quality: 60,
            icc: None,
        }
    }

    fn pixels(count: usize, pixel: [u8; 4]) -> Vec<u8> {
        pixel.repeat(count)
    }

    /// Sides no WebP has, a time that goes back, and a moving one of no
    /// picture are refused, and leave nothing behind that a drop frees
    /// twice.
    #[test]
    fn what_libwebp_refuses_is_none() {
        assert!(MovingWebp::new(format(0, 4), Pictures::Whole).is_none());
        assert!(webp(format(0, 4), &[]).is_none());
        let long = pixels(16384, RED);
        assert!(webp(format(16384, 1), &long).is_none());
        let mut wide = MovingWebp::new(format(16384, 1), Pictures::Whole).unwrap();
        assert!(wide.push(&long, Duration::ZERO).is_none());
        let empty = MovingWebp::new(format(4, 4), Pictures::Whole).unwrap();
        assert_eq!(empty.finish(Duration::from_secs(1)), None);
        let mut moving = MovingWebp::new(format(4, 4), Pictures::Whole).unwrap();
        let ms = Duration::from_millis;
        assert!(moving.push(&pixels(16, RED), ms(100)).is_some());
        assert!(moving.push(&pixels(16, CLEAR), ms(50)).is_none());
        assert!(moving.push(&pixels(16, CLEAR), Duration::MAX).is_none());
    }

    #[test]
    #[should_panic(expected = "the pixels of one picture")]
    fn a_picture_of_other_sides_is_never_read() {
        let _ = webp(format(4, 4), &pixels(15, RED));
    }

    /// Both containers take the profile, which the still one gets apart.
    #[test]
    fn a_profile_is_in_the_file() {
        let icc = [7; 500];
        let format = WebpFormat {
            icc: Some(&icc),
            ..format(4, 4)
        };
        let still = webp(format, &pixels(16, RED)).unwrap();
        let mut moving = MovingWebp::new(format, Pictures::Changes).unwrap();
        moving.push(&pixels(16, RED), Duration::ZERO).unwrap();
        moving
            .push(&pixels(16, CLEAR), Duration::from_millis(50))
            .unwrap();
        let moving = moving.finish(Duration::from_millis(100)).unwrap();
        for file in [still, moving] {
            assert!(file.starts_with(b"RIFF"));
            let at = file.windows(4).position(|w| w == b"ICCP").unwrap();
            assert_eq!(file[at + 8..at + 508], icc);
        }
    }

    /// An opaque part that moves over clear pixels, each picture as what
    /// changed: no part encoded has alpha, and the file still says it has.
    #[test]
    fn a_file_with_clear_pixels_says_so() {
        let mut moving = MovingWebp::new(format(40, 20), Pictures::Changes).unwrap();
        for n in 0..3 {
            let part = |x: usize| if x / 10 == n { RED } else { CLEAR };
            let picture: Vec<u8> = (0..800).flat_map(|i| part(i % 40)).collect();
            let at = Duration::from_millis(50 * n as u64);
            moving.push(&picture, at).unwrap();
        }
        let file = moving.finish(Duration::from_millis(150)).unwrap();
        assert_eq!(file[12..16], *b"VP8X");
        assert_eq!(file[20] & ALPHA_FLAG, ALPHA_FLAG);
        // Not so a still, whose decoder then looks for the alpha.
        let icc = [7; 500];
        let format = WebpFormat {
            icc: Some(&icc),
            ..format(4, 4)
        };
        let still = webp(format, &pixels(16, RED)).unwrap();
        let mut said = still.clone();
        say_alpha(&mut said);
        assert_eq!(said, still);
        say_alpha(&mut []);
    }
}
