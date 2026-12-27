//! What the system video APIs share: CoreFoundation values, and pictures
//! in IOSurface-backed pixel buffers.

use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetIOSurface, CVPixelBufferGetPixelFormatType,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress,
};
use objc2_io_surface::IOSurfaceRef;

use crate::Still;

/// A framework's constant.
macro_rules! key {
    ($name:ident) => {
        // SAFETY: the frameworks set their constants before any code runs
        // and never change them.
        unsafe { $name }
    };
}
pub(crate) use key;

/// '420v': NV12 in video range, what a Mac's capture is asked for and the
/// codecs take without a conversion.
pub(crate) const NV12: u32 = u32::from_be_bytes(*b"420v");
/// '32BGRA': what a still is read from.
pub(crate) const BGRA: u32 = u32::from_be_bytes(*b"BGRA");

/// A decoded picture, in an IOSurface.
pub struct Picture(pub(crate) CFRetained<CVPixelBuffer>);

// SAFETY: a pixel buffer may be retained and read from any thread.
unsafe impl Send for Picture {}

impl Picture {
    pub fn width(&self) -> usize {
        CVPixelBufferGetWidth(&self.0)
    }

    pub fn height(&self) -> usize {
        CVPixelBufferGetHeight(&self.0)
    }

    /// The IOSurface's id, which names it across processes.
    pub fn surface(&self) -> Option<u32> {
        surface_id(&self.0)
    }

    /// A copy of a picture that a decoder for a still gave, which is BGRA.
    pub(crate) fn read(&self) -> Option<Still> {
        let (width, height) = (self.width(), self.height());
        if CVPixelBufferGetPixelFormatType(&self.0) != BGRA || width == 0 || height == 0 {
            return None;
        }
        let read = CVPixelBufferLockFlags::ReadOnly;
        // SAFETY: the pixels are read only while locked: `height` rows of
        // `stride` bytes, of which a row's `width` pixels are the first.
        let bgra = unsafe {
            if CVPixelBufferLockBaseAddress(&self.0, read) != 0 {
                return None;
            }
            let base = CVPixelBufferGetBaseAddress(&self.0).cast::<u8>();
            let stride = CVPixelBufferGetBytesPerRow(&self.0);
            let bgra = (!base.is_null()).then(|| {
                (0..height)
                    .flat_map(|y| std::slice::from_raw_parts(base.add(y * stride), width * 4))
                    .copied()
                    .collect()
            });
            CVPixelBufferUnlockBaseAddress(&self.0, read);
            bgra?
        };
        Some(Still {
            width: u32::try_from(width).ok()?,
            height: u32::try_from(height).ok()?,
            bgra,
        })
    }
}

pub(crate) fn surface_id(image: &CVPixelBuffer) -> Option<u32> {
    CVPixelBufferGetIOSurface(Some(image)).map(|s: CFRetained<IOSurfaceRef>| s.id())
}

pub(crate) fn dict(pairs: &[(&CFString, &CFType)]) -> CFRetained<CFDictionary<CFString, CFType>> {
    let keys: Vec<&CFString> = pairs.iter().map(|(key, _)| *key).collect();
    let values: Vec<&CFType> = pairs.iter().map(|(_, value)| *value).collect();
    CFDictionary::from_slices(&keys, &values)
}

pub(crate) fn yes() -> &'static CFType {
    CFBoolean::new(true).as_ref()
}

pub(crate) fn num(n: i32) -> CFRetained<CFNumber> {
    CFNumber::new_i32(n)
}
