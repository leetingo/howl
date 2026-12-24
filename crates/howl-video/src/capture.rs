//! Where a share's pictures come from: a window or a display, picked in
//! the system's picker or on a Mac named, a phone's own screen from iOS
//! 27 on, a phone's camera, or with the `measure` feature, stamped test
//! pictures.

use std::sync::Arc;

#[cfg(target_os = "ios")]
use crate::camera::Camera;
use crate::encode::Layers;
#[cfg(target_os = "macos")]
use crate::resize::Made;
#[cfg(target_os = "macos")]
use crate::screen::{Capture, filter_of, size_of};
#[cfg(feature = "measure")]
use crate::synthetic::Ticker;
use crate::{Codec, Encoded, Error, Layout, Source};

/// The most layers a share here encodes at once.
pub const LAYERS: usize = 3;
/// The most pictures a second a share here captures and encodes.
#[cfg(target_os = "macos")]
pub const MOST_FPS: u32 = 120;
#[cfg(not(target_os = "macos"))]
pub const MOST_FPS: u32 = 60;

/// Held for its drop, which stops the capture.
pub(crate) enum Driver {
    #[cfg(feature = "measure")]
    Synthetic { _ticker: Ticker },
    #[cfg(target_os = "macos")]
    Capture { _capture: Capture },
    /// `held` keeps the capture, and lets go of the layers.
    #[cfg(all(target_os = "ios", not(target_abi = "sim")))]
    Held,
    #[cfg(target_os = "ios")]
    Camera { _camera: Camera },
}

/// Starts what `Encoder::start` says: the layers, and what feeds them.
pub(crate) fn start(
    source: &Source,
    codec: Codec,
    layout: &Layout,
    out: impl FnMut(Result<Encoded, Error>) + Send + 'static,
) -> Result<(Arc<Layers>, Driver), Error> {
    Ok(match *source {
        #[cfg(feature = "measure")]
        Source::Synthetic { width, height, fps } => {
            let fps = fps.min(layout.fps);
            let layout = Layout {
                fps,
                ..layout.clone()
            };
            let (layers, ticker) = Ticker::start(codec, (width, height), fps, &layout, out)?;
            (layers, Driver::Synthetic { _ticker: ticker })
        }
        #[cfg(all(target_os = "ios", not(target_abi = "sim")))]
        Source::Window(_) | Source::Screen(_) => {
            let make = |size| Layers::new(size, codec, layout, out);
            (crate::held::show(source, make)?, Driver::Held)
        }
        #[cfg(target_os = "macos")]
        Source::Window(_) | Source::Screen(_) => {
            let filter = filter_of(source)?;
            let made = Made {
                source,
                said: size_of(&filter.0),
                codec,
                layout,
            };
            let size = made.size();
            let layers = Layers::new(size, codec, layout, out)?;
            let turning = Arc::downgrade(&layers);
            let resize = made.follow(move || {
                if let Some(layers) = turning.upgrade() {
                    layers.fail(Error::Turned);
                }
            });
            let top = crate::layers::sizes(size, codec, layout)[0];
            let capture = Capture::start(&filter.0, top, layout.fps, layers.clone(), resize)?;
            (layers, Driver::Capture { _capture: capture })
        }
        #[cfg(target_abi = "sim")]
        Source::Window(_) | Source::Screen(_) => {
            let _ = (layout, out);
            return Err(Error::Unsupported);
        }
        #[cfg(target_os = "ios")]
        Source::Camera(lens) => {
            let layout = Layout {
                fps: layout.fps.min(Camera::FPS),
                ..layout.clone()
            };
            let (camera, layers) =
                Camera::start(lens, |size| Layers::new(size, codec, &layout, out))?;
            (layers, Driver::Camera { _camera: camera })
        }
        #[cfg(target_os = "macos")]
        Source::Camera(_) => return Err(Error::Unsupported),
    })
}
