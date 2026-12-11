//! Stamped test pictures as a share's source on Windows, for measurement:
//! painted in memory at a steady rate and uploaded to a BGRA texture, which
//! the encoder converts as it does a capture's.
#![warn(clippy::undocumented_unsafe_blocks)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

use crate::Error;
use crate::mf::{Gpu, gpu};
use crate::mf_encode::Layers;
use crate::wgc_rules::refused;

/// Makes stamped test pictures at a steady rate on its own thread.
pub(crate) struct Ticker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// The texture the pictures go up to, for the thread that paints.
struct Upload {
    gpu: Arc<Gpu>,
    texture: ID3D11Texture2D,
}

// SAFETY: the device is multithread protected.
unsafe impl Send for Upload {}

impl Ticker {
    /// Feeds `layers` `width` by `height` test pictures at `fps`.
    pub(crate) fn start(
        layers: &Arc<Layers>,
        width: u32,
        height: u32,
        fps: u32,
    ) -> Result<Self, Error> {
        let gpu = gpu().ok_or(Error::Unsupported)?;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            // An AMD GPU's video processor refuses an input that is not
            // also a render target.
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            ..Default::default()
        };
        let mut texture = None;
        // SAFETY: the out pointer lives for the call.
        unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut texture)) }
            .map_err(|e| refused(e.code().0))?;
        let upload = Upload {
            texture: texture.ok_or(Error::Unsupported)?,
            gpu,
        };
        let to = layers.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            let upload = upload;
            let (w, h) = (width as usize, height as usize);
            let mut pixels = vec![0u8; w * h * 4];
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
                crate::stamp::paint(frame, w, h, |y, xs, value| {
                    pixels[(y * w + xs.start) * 4..(y * w + xs.end) * 4].fill(value);
                });
                // SAFETY: the texture is `w` x `h` BGRA, as many bytes as
                // `pixels` holds, row after row.
                unsafe {
                    (upload.gpu.context).UpdateSubresource(
                        &upload.texture,
                        0,
                        None,
                        pixels.as_ptr().cast(),
                        (w * 4) as u32,
                        0,
                    );
                }
                to.encode(&upload.texture, width, height, period * frame);
            }
        });
        Ok(Self {
            stop,
            thread: Some(thread),
        })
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
