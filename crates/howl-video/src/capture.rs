//! Where a share's pictures come from: a window or a display, picked in
//! the system's picker or on a Mac named, a phone's own screen from iOS
//! 27 on, a phone's camera, or with the `measure` feature, stamped test
//! pictures.

use std::sync::Arc;

#[cfg(target_os = "ios")]
use crate::camera::Camera;
use crate::encode::{Compressor, Layers};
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

/// Captures a source and encodes it in its layers until dropped.
/// Dropping it waits for the system to stop the capture, some tens of
/// milliseconds; a phone's screen goes on, as `hold` keeps it.
pub struct Encoder {
    // Stops the frames before the compressors go.
    _driver: Driver,
    layers: Arc<Layers>,
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // Before the capture stops, so that what it makes meanwhile
        // reaches no one.
        self.layers.close();
    }
}

/// Held for its drop, which stops the capture.
enum Driver {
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

impl Encoder {
    /// Starts capturing `source` and encoding it with `codec` in the
    /// layers of `layout`, and waits for the system to start it: some
    /// tens of milliseconds. Each frame goes to `out` on a thread of the
    /// system's, in order for each layer. An error goes there when the
    /// capture stops by itself, such as when the window closes, and
    /// nothing follows it. Once the encoder is dropped, `out` gets
    /// nothing.
    pub fn start(
        source: &Source,
        codec: Codec,
        layout: &Layout,
        out: impl FnMut(Result<Encoded, Error>) + Send + 'static,
    ) -> Result<Self, Error> {
        let (layers, driver) = match *source {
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
                let make = |size| Compressor::layers(size, codec, layout, out);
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
                let layers = Compressor::layers(size, codec, layout, out)?;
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
                    Camera::start(lens, |size| Compressor::layers(size, codec, &layout, out))?;
                (layers, Driver::Camera { _camera: camera })
            }
            #[cfg(target_os = "macos")]
            Source::Camera(_) => return Err(Error::Unsupported),
        };
        Ok(Self {
            _driver: driver,
            layers,
        })
    }

    /// How many layers it runs: a lower layer that did not start is left
    /// out, with those below it.
    pub fn layers(&self) -> usize {
        self.layers.len()
    }

    /// Makes the next frame of `layer` a keyframe.
    pub fn keyframe(&self, layer: u8) {
        self.layers.keyframe(layer);
    }

    /// Encodes the next frames of `layer` at `bps`, at most the rate its
    /// picture is given.
    pub fn bitrate(&self, layer: u8, bps: u32) {
        self.layers.bitrate(layer, bps);
    }

    /// Whether `layer` encodes the pictures from now on: one no one
    /// watches costs nothing.
    pub fn pause(&self, layer: u8, paused: bool) {
        self.layers.pause(layer, paused);
    }
}
