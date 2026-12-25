//! A share's encoder on a Mac, an iPhone and Windows: what captures the
//! source, and the layers that encode its pictures.

use std::sync::Arc;

#[cfg(target_vendor = "apple")]
use crate::capture::{Driver, start};
#[cfg(target_vendor = "apple")]
use crate::encode::Layers;
#[cfg(target_os = "windows")]
use crate::mf_encode::Layers;
#[cfg(target_os = "windows")]
use crate::wgc::{Driver, start};
use crate::{Codec, Encoded, Error, Layout, Source};

/// Captures a source and encodes it in its layers until dropped.
/// Dropping it waits for the system to stop the capture, some tens of
/// milliseconds; a phone's screen goes on, as `hold` keeps it.
pub struct Encoder {
    // Stops the pictures before the compressors go.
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

impl Encoder {
    /// Starts capturing `source` and encoding it with `codec` in the
    /// layers of `layout`, and waits for the system to start it: some
    /// tens of milliseconds. Each frame goes to `out` on a thread that is
    /// not the caller's, in order for each layer. An error goes there when
    /// the capture stops by itself, such as when the window closes, and
    /// nothing follows it; `Error::Turned` is one that a new start cures.
    /// Once the encoder is dropped, `out` gets nothing.
    pub fn start(
        source: &Source,
        codec: Codec,
        layout: &Layout,
        out: impl FnMut(Result<Encoded, Error>) + Send + 'static,
    ) -> Result<Self, Error> {
        let (layers, driver) = start(source, codec, layout, out)?;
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
    /// watches only keeps the newest, for the keyframe it makes when it
    /// takes them again.
    pub fn pause(&self, layer: u8, paused: bool) {
        self.layers.pause(layer, paused);
    }
}
