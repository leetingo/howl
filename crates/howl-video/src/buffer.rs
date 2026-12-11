//! What the system video APIs share: CoreFoundation values, and pictures
//! in IOSurface-backed pixel buffers.

use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetIOSurface, CVPixelBufferGetWidth,
};
use objc2_io_surface::IOSurfaceRef;

/// A framework's constant.
macro_rules! key {
    ($name:ident) => {
        // SAFETY: the frameworks set their constants before any code runs
        // and never change them.
        unsafe { $name }
    };
}
pub(crate) use key;

/// '420v': NV12 in video range, what capture gives and the codecs take
/// without a conversion.
pub(crate) const NV12: u32 = u32::from_be_bytes(*b"420v");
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
