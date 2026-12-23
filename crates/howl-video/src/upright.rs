//! Turns the pictures of a phone's screen upright. ScreenCaptureKit gives
//! a phone's stream one size for its life, as iOS has no
//! `updateConfiguration`, and says with each picture which way up it is.

use std::ptr::{NonNull, null_mut};

use objc2_core_foundation::CFRetained;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth,
    CVPixelBufferPool,
};
use objc2_video_toolbox::{
    VTPixelRotationSession, VTSessionSetProperty, kVTPixelRotationPropertyKey_Rotation,
    kVTRotation_180, kVTRotation_CCW90, kVTRotation_CW90,
};

use crate::buffer::key;
use crate::encode::pixel_attributes;

/// The pictures' width and height.
pub(crate) fn size_of(image: &CVPixelBuffer) -> (u32, u32) {
    let size = (CVPixelBufferGetWidth(image), CVPixelBufferGetHeight(image));
    (size.0 as u32, size.1 as u32)
}

/// How a picture turns to stand upright.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Turn {
    Clockwise,
    Half,
    Counterclockwise,
}

impl Turn {
    /// The turn of a picture whose CGImagePropertyOrientation is
    /// `orientation`; none for one that is upright, or mirrored, as no
    /// screen is.
    pub(crate) fn of(orientation: i32) -> Option<Self> {
        match orientation {
            3 => Some(Self::Half),
            6 => Some(Self::Clockwise),
            8 => Some(Self::Counterclockwise),
            _ => None,
        }
    }
}

/// What turns pictures, kept from one to the next.
#[derive(Default)]
pub(crate) struct Upright {
    session: Option<(Turn, CFRetained<VTPixelRotationSession>)>,
    pool: Option<Pool>,
}

/// Where turned pictures of one size and pixel format come from.
struct Pool {
    size: (u32, u32),
    format: u32,
    pool: CFRetained<CVPixelBufferPool>,
}

// SAFETY: a session and a pool may be used from any thread, one at a time.
unsafe impl Send for Upright {}

impl Upright {
    /// `image` turned by `turn`; `None` where the system does not turn it.
    pub(crate) fn turn(
        &mut self,
        image: &CVPixelBuffer,
        turn: Turn,
    ) -> Option<CFRetained<CVPixelBuffer>> {
        let (width, height) = size_of(image);
        let size = match turn {
            Turn::Half => (width, height),
            Turn::Clockwise | Turn::Counterclockwise => (height, width),
        };
        let format = CVPixelBufferGetPixelFormatType(image);
        let turned = self.picture(size, format)?;
        let session = self.session(turn)?;
        // SAFETY: the session and both pictures are alive, and the turned
        // one has the size that the turn needs.
        let status = unsafe { session.rotate_image(image, &turned) };
        (status == 0).then_some(turned)
    }

    fn session(&mut self, turn: Turn) -> Option<&VTPixelRotationSession> {
        if self.session.as_ref().is_none_or(|(t, _)| *t != turn) {
            let mut session = null_mut();
            // SAFETY: the out pointer lives for the call, and a new session
            // comes retained.
            let session = unsafe {
                let status = VTPixelRotationSession::create(None, NonNull::from(&mut session));
                let session = NonNull::new(session).filter(|_| status == 0)?;
                CFRetained::from_raw(session)
            };
            let by = match turn {
                Turn::Clockwise => key!(kVTRotation_CW90),
                Turn::Half => key!(kVTRotation_180),
                Turn::Counterclockwise => key!(kVTRotation_CCW90),
            };
            let rotation = key!(kVTPixelRotationPropertyKey_Rotation);
            // SAFETY: the session is alive, and the value is one the
            // property takes.
            let set = unsafe { VTSessionSetProperty(&session, rotation, Some(by.as_ref())) };
            if set != 0 {
                return None;
            }
            self.session = Some((turn, session));
        }
        self.session.as_ref().map(|(_, session)| &**session)
    }

    fn picture(&mut self, size: (u32, u32), format: u32) -> Option<CFRetained<CVPixelBuffer>> {
        let fits = |p: &Pool| p.size == size && p.format == format;
        if !self.pool.as_ref().is_some_and(fits) {
            let attributes = pixel_attributes(size.0, size.1, format);
            let mut pool = null_mut();
            // SAFETY: the attributes are a CF dictionary, the out pointer
            // lives for the call, and a new pool comes retained.
            let pool = unsafe {
                let to = NonNull::from(&mut pool);
                let status =
                    CVPixelBufferPool::create(None, None, Some(attributes.as_opaque()), to);
                CFRetained::from_raw(NonNull::new(pool).filter(|_| status == 0)?)
            };
            self.pool = Some(Pool { size, format, pool });
        }
        let pool = &self.pool.as_ref()?.pool;
        let mut image = null_mut();
        // SAFETY: the pool is alive, and a new buffer comes retained.
        unsafe {
            let to = NonNull::from(&mut image);
            let status = CVPixelBufferPool::create_pixel_buffer(None, pool, to);
            NonNull::new(image)
                .filter(|_| status == 0)
                .map(|image| CFRetained::from_raw(image))
        }
    }
}

#[cfg(test)]
mod tests {
    use objc2_core_video::{
        CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferLockBaseAddress,
        CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    };

    use super::*;
    use crate::buffer::{BGRA, NV12, Picture};

    /// The gray of each corner: top left, top right, bottom right, bottom
    /// left.
    fn corners(image: CFRetained<CVPixelBuffer>) -> [u8; 4] {
        let still = Picture(image).read().unwrap();
        let (w, h) = (still.width as usize, still.height as usize);
        let at = |x: usize, y: usize| still.bgra[(y * w + x) * 4];
        [at(8, 8), at(w - 8, 8), at(w - 8, h - 8), at(8, h - 8)]
    }

    /// The numbers are CGImagePropertyOrientation's: 6 is a picture whose
    /// top is at its left, 8 one whose top is at its right.
    #[test]
    fn a_picture_on_its_side_comes_out_upright_at_the_turned_size() {
        let mut upright = Upright::default();
        // Each quarter of the picture is of one gray.
        let image = upright.picture((320, 640), BGRA).unwrap();
        // SAFETY: the pixels are written only while locked, within
        // `height` rows of `stride` bytes.
        unsafe {
            let flags = CVPixelBufferLockFlags(0);
            assert_eq!(CVPixelBufferLockBaseAddress(&image, flags), 0);
            let base = CVPixelBufferGetBaseAddress(&image).cast::<u8>();
            let stride = CVPixelBufferGetBytesPerRow(&image);
            for (x, y) in (0..640).flat_map(|y| (0..320).map(move |x| (x, y))) {
                let gray = match (x < 160, y < 320) {
                    (true, true) => 40,
                    (false, true) => 90,
                    (false, false) => 140,
                    (true, false) => 190,
                };
                base.add(y * stride + x * 4).write_bytes(gray, 4);
            }
            CVPixelBufferUnlockBaseAddress(&image, flags);
        }
        assert_eq!(corners(image.clone()), [40, 90, 140, 190]);
        for (orientation, size, shows) in [
            (3, (320, 640), [140, 190, 40, 90]),
            (6, (640, 320), [190, 40, 90, 140]),
            (8, (640, 320), [90, 140, 190, 40]),
        ] {
            let turn = Turn::of(orientation).unwrap();
            let turned = upright.turn(&image, turn).expect("turned");
            assert_eq!(size_of(&turned), size, "{orientation}");
            for (got, want) in corners(turned).into_iter().zip(shows) {
                assert!(got.abs_diff(want) <= 2, "{orientation}: {got} for {want}");
            }
        }
        assert!(Turn::of(1).is_none(), "upright as it is");
        let nv12 = upright.picture((320, 640), NV12).unwrap();
        let turned = upright.turn(&nv12, Turn::Clockwise).unwrap();
        assert_eq!(size_of(&turned), (640, 320));
        assert_eq!(CVPixelBufferGetPixelFormatType(&turned), NV12);
    }
}
