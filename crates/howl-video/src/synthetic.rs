//! Stamped test pictures as a share's source, for measurement: made at a
//! steady rate in the encoder's own pool of IOSurfaces.

use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use objc2_core_foundation::CFRetained;
use objc2_core_media::CMTime;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferGetHeightOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferPool, CVPixelBufferUnlockBaseAddress,
};

use crate::encode::{Compressor, Layers};
use crate::{Codec, Encoded, Error, Layout};

/// Makes stamped test pictures at a steady rate on its own thread.
pub(crate) struct Ticker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

struct Pool(CFRetained<CVPixelBufferPool>);
// SAFETY: a pixel buffer pool hands out buffers on any thread.
unsafe impl Send for Pool {}

impl Ticker {
    /// Starts the compressors of `layout`'s layers for `codec`, and a
    /// ticker that feeds them `size` test pictures at `fps`.
    pub(crate) fn start(
        codec: Codec,
        size: (u32, u32),
        fps: u32,
        layout: &Layout,
        out: impl FnMut(Result<Encoded, Error>) + Send + 'static,
    ) -> Result<(Arc<Layers>, Self), Error> {
        let layers = Compressor::layers(size, codec, layout, out)?;
        let pool = Pool(layers.pool().ok_or(Error::Unsupported)?);
        let to = layers.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            let pool = pool;
            let period = Duration::from_secs(1) / fps.max(1);
            let start = Instant::now();
            for frame in 0u32.. {
                if stopped.load(Ordering::Relaxed) {
                    break;
                }
                let at = start + period * frame;
                if let Some(wait) = at.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
                let Some(image) = new_image(&pool.0) else {
                    continue;
                };
                paint(&image, frame);
                // SAFETY: a plain value.
                to.encode(&image, unsafe { CMTime::new(i64::from(frame), fps as i32) });
            }
        });
        let ticker = Self {
            stop,
            thread: Some(thread),
        };
        Ok((layers, ticker))
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn new_image(pool: &CVPixelBufferPool) -> Option<CFRetained<CVPixelBuffer>> {
    let mut image = std::ptr::null_mut();
    // SAFETY: the pool is alive, and a new buffer comes retained.
    unsafe {
        let status = CVPixelBufferPool::create_pixel_buffer(None, pool, NonNull::from(&mut image));
        Some(CFRetained::from_raw(
            NonNull::new(image).filter(|_| status == 0)?,
        ))
    }
}

/// Paints test picture `frame` into `image`'s luma, on gray chroma.
fn paint(image: &CVPixelBuffer, frame: u32) {
    let Some(_locked) = Locked::new(image) else {
        return;
    };
    // SAFETY: each plane is written only while locked, within its rows.
    unsafe {
        let width = objc2_core_video::CVPixelBufferGetWidth(image);
        let rows = |plane| {
            let base = CVPixelBufferGetBaseAddressOfPlane(image, plane).cast::<u8>();
            let stride = CVPixelBufferGetBytesPerRowOfPlane(image, plane);
            let height = CVPixelBufferGetHeightOfPlane(image, plane);
            (!base.is_null())
                .then(|| std::slice::from_raw_parts_mut(base, stride * height))
                .map(|all| (all, stride, height))
        };
        if let Some((luma, stride, height)) = rows(0) {
            crate::stamp::paint(frame, width, height, |y, xs, value| {
                luma[y * stride..][xs].fill(value);
            });
        }
        if let Some((chroma, _, _)) = rows(1) {
            chroma.fill(128);
        }
    }
}

/// A pixel buffer locked for writing until dropped.
struct Locked<'a>(&'a CVPixelBuffer);

impl<'a> Locked<'a> {
    fn new(image: &'a CVPixelBuffer) -> Option<Self> {
        // SAFETY: the buffer is alive; each lock that succeeds has its
        // unlock in drop.
        let status = unsafe { CVPixelBufferLockBaseAddress(image, CVPixelBufferLockFlags(0)) };
        Self::held(status, image)
    }

    /// A guard only for a lock that held: a guard dropped unlocks.
    fn held(status: i32, image: &'a CVPixelBuffer) -> Option<Self> {
        (status == 0).then(|| Self(image))
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: locked in new.
        unsafe { CVPixelBufferUnlockBaseAddress(self.0, CVPixelBufferLockFlags(0)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::NV12;

    #[test]
    fn a_picture_too_short_for_its_stamp_is_painted_without_it() {
        let (width, height) = (3840, 16);
        let mut image = std::ptr::null_mut();
        // SAFETY: the attributes are a CF dictionary; a new buffer comes
        // retained.
        let image = unsafe {
            let attributes = crate::encode::pixel_attributes(width, height, NV12);
            let status = objc2_core_video::CVPixelBufferCreate(
                None,
                width as usize,
                height as usize,
                NV12,
                Some(attributes.as_opaque()),
                NonNull::from(&mut image),
            );
            assert_eq!(status, 0);
            CFRetained::from_raw(NonNull::new(image).unwrap())
        };
        paint(&image, 1);
        assert_eq!(crate::meter::stamp_of(&image), None);
        paint(&image, 2);
    }

    /// A buffer counts its locks; an unlock of one not locked fails.
    #[test]
    fn a_lock_that_failed_is_not_unlocked() {
        let mut image = std::ptr::null_mut();
        // SAFETY: the attributes are a CF dictionary; a new buffer comes
        // retained, and is unlocked as often as it was locked.
        unsafe {
            let attributes = crate::encode::pixel_attributes(64, 64, NV12);
            let status = objc2_core_video::CVPixelBufferCreate(
                None,
                64,
                64,
                NV12,
                Some(attributes.as_opaque()),
                NonNull::from(&mut image),
            );
            assert_eq!(status, 0);
            let image = CFRetained::from_raw(NonNull::new(image).unwrap());
            let flags = CVPixelBufferLockFlags(0);
            assert_eq!(CVPixelBufferLockBaseAddress(&image, flags), 0);
            assert!(Locked::held(-6660, &image).is_none());
            assert_eq!(
                CVPixelBufferUnlockBaseAddress(&image, flags),
                0,
                "still ours"
            );
        }
    }
}
