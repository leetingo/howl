//! The Windows screen: the GPU's video processor draws each decoded
//! texture into a composition swap chain, and NSH stacks the swap chain's
//! DirectComposition visual with the window's own drawing.
#![warn(clippy::undocumented_unsafe_blocks)]

use std::sync::{Arc, Mutex, MutexGuard};

use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionDesktopDevice, IDCompositionRectangleClip, IDCompositionVisual2,
    IDCompositionVisual3,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory2, IDXGISwapChain1,
};
use windows::core::Interface;
use windows_nsh::Win32::Graphics::DirectComposition as nsh;
use windows_nsh::core::Interface as _;

use crate::mf::{Blitter, Gpu, Picture, gpu, made};

/// Shows pictures in a view of NSH's. Made with no GPU work; the swap
/// chain comes with the first placement of a view that shows it, and
/// again after the GPU's device is lost. One view at a time shows the
/// screen.
#[derive(Default)]
pub struct Screen {
    state: Arc<Mutex<State>>,
}

/// Shows pictures on a screen, from any thread.
#[derive(Clone)]
pub struct Shown {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    /// The picture on the screen, kept to draw again at a new size and in
    /// a view that comes after it.
    shown: Option<Picture>,
    /// The view that shows the screen, as last placed.
    view: Option<View>,
    chain: Option<Chain>,
}

/// What the screen knows of the view that shows it.
struct View {
    /// Its size in pixels.
    size: (u32, u32),
    /// Asks NSH, from any thread, to place the view again: its visual
    /// takes a new chain at a placement.
    place_again: Arc<dyn Fn() + Send + Sync>,
}

/// A swap chain the size of the view, on the device that decodes.
struct Chain {
    gpu: Arc<Gpu>,
    swap: IDXGISwapChain1,
    size: (u32, u32),
    processor: Option<(Sizes, Blitter)>,
}

/// A picture's size and the view's size, which a `Blitter` is made for.
type Sizes = ((u32, u32), (u32, u32));

// SAFETY: the device is multithread protected, and the state's lock keeps
// the chain's uses apart.
unsafe impl Send for Chain {}

/// Where NSH put the view, in the window's pixels: NSH's `Placement` in
/// this crate's terms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    /// The view's pixels to the window's: M11, M12, M21, M22, M31, M32.
    pub matrix: [f32; 6],
    /// The view's size in pixels.
    pub size: (i32, i32),
    /// What the view's clipping ancestors leave visible: left, top, right
    /// and bottom.
    pub clip: [f32; 4],
    /// The view's corner radii in pixels, clockwise from the top left.
    pub radii: [f32; 4],
    pub alpha: f32,
}

/// The screen's visuals in a view, until dropped: an outer one with the
/// view's clip and opacity, holding an inner one with its transform and
/// corners, which shows the swap chain.
pub struct Mount {
    state: Arc<Mutex<State>>,
    outer: IDCompositionVisual2,
    clip: IDCompositionRectangleClip,
    inner: IDCompositionVisual2,
    corners: IDCompositionRectangleClip,
    place_again: Arc<dyn Fn() + Send + Sync>,
    /// What the visuals are set to.
    placed: Option<Place>,
    /// The chain the inner visual shows.
    swap: Option<IDXGISwapChain1>,
}

impl Screen {
    pub fn feed(&self) -> Shown {
        Shown {
            state: self.state.clone(),
        }
    }

    /// The screen's visuals on `device`, NSH's composition device for the
    /// window the view is in, from the UI thread. `place_again` asks NSH,
    /// from any thread, to place the view again.
    pub fn mount(
        &self,
        device: &nsh::IDCompositionDesktopDevice,
        place_again: impl Fn() + Send + Sync + 'static,
    ) -> Option<Mount> {
        let raw = device.as_raw();
        // SAFETY: NSH's device as this crate's windows-rs version sees it:
        // the same COM object, and the clone takes a reference of its own.
        let device = unsafe { IDCompositionDesktopDevice::from_raw_borrowed(&raw) }?.clone();
        // SAFETY: plain calls on the live device and the visuals made here.
        unsafe {
            let outer = device.CreateVisual().ok()?;
            let inner = device.CreateVisual().ok()?;
            let clip = device.CreateRectangleClip().ok()?;
            let corners = device.CreateRectangleClip().ok()?;
            outer.SetClip(&clip).ok()?;
            inner.SetClip(&corners).ok()?;
            outer.AddVisual(&inner, true, None).ok()?;
            Some(Mount {
                state: self.state.clone(),
                outer,
                clip,
                inner,
                corners,
                place_again: Arc::new(place_again),
                placed: None,
                swap: None,
            })
        }
    }
}

impl Mount {
    /// The visual NSH stacks with the window's drawing.
    pub fn visual(&self) -> nsh::IDCompositionVisual2 {
        // SAFETY: the same COM object seen through NSH's windows-rs
        // version, which takes the reference the clone made.
        unsafe { nsh::IDCompositionVisual2::from_raw(self.outer.clone().into_raw()) }
    }

    /// Puts the visuals where NSH put the view, from the UI thread; `None`
    /// when the frame did not draw it. NSH commits the composition after.
    pub fn place(&mut self, at: Option<Place>) {
        let Some(p) = at else {
            self.placed = None;
            return;
        };
        let size = (p.size.0.max(1) as u32, p.size.1.max(1) as u32);
        let swap = {
            let mut state = lock(&self.state);
            state.view = Some(View {
                size,
                place_again: self.place_again.clone(),
            });
            // At every placement, not only a new one: a chain that could
            // not be made, or a resize that failed, tries again.
            if state.chain.as_ref().is_none_or(|c| c.size != size) {
                state.draw();
            }
            state.chain.as_ref().map(|c| c.swap.clone())
        };
        if let Some(swap) = swap.filter(|s| self.swap.as_ref() != Some(s)) {
            // SAFETY: a plain call on the live visual, on the UI thread.
            if unsafe { self.inner.SetContent(&swap) }.is_ok() {
                self.swap = Some(swap);
            }
        }
        if self.placed == at {
            return;
        }
        self.placed = at;
        let [m11, m12, m21, m22, m31, m32] = p.matrix;
        let [left, top, right, bottom] = p.clip;
        let [tl, tr, br, bl] = p.radii;
        let c = &self.corners;
        // SAFETY: plain calls on the live visuals, on the UI thread.
        unsafe {
            let _ = self.inner.SetTransform2(&Matrix3x2 {
                m11,
                m12,
                m21,
                m22,
                m31,
                m32,
            });
            let _ = c.SetLeft2(0.0);
            let _ = c.SetTop2(0.0);
            let _ = c.SetRight2(p.size.0 as f32);
            let _ = c.SetBottom2(p.size.1 as f32);
            let _ = c.SetTopLeftRadiusX2(tl);
            let _ = c.SetTopLeftRadiusY2(tl);
            let _ = c.SetTopRightRadiusX2(tr);
            let _ = c.SetTopRightRadiusY2(tr);
            let _ = c.SetBottomRightRadiusX2(br);
            let _ = c.SetBottomRightRadiusY2(br);
            let _ = c.SetBottomLeftRadiusX2(bl);
            let _ = c.SetBottomLeftRadiusY2(bl);
            let _ = self.clip.SetLeft2(left);
            let _ = self.clip.SetTop2(top);
            let _ = self.clip.SetRight2(right);
            let _ = self.clip.SetBottom2(bottom);
            if let Ok(v) = self.outer.cast::<IDCompositionVisual3>() {
                let _ = v.SetOpacity2(p.alpha.clamp(0.0, 1.0));
            }
        }
    }
}

impl Drop for Mount {
    /// The picture stays, for a view that comes after.
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        // Not those of a view that took this one's place already.
        let ours = |v: &View| Arc::ptr_eq(&v.place_again, &self.place_again);
        if state.view.as_ref().is_some_and(ours) {
            state.view = None;
            state.chain = None;
        }
    }
}

impl Shown {
    /// Shows `picture` at once, in place of the one before.
    pub fn show(&self, picture: Picture) {
        let mut state = lock(&self.state);
        state.shown = Some(picture);
        state.draw();
    }

    /// Shows nothing until the next picture.
    pub fn clear(&self) {
        let mut state = lock(&self.state);
        state.shown = None;
        state.draw();
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    crate::lock(state)
}

impl State {
    /// Draws the picture, or nothing, once a view is placed. A lost device
    /// takes the chain with it, and the next draw makes one on the device
    /// in use.
    fn draw(&mut self) {
        let Some(view) = &self.view else { return };
        if self.chain.is_none() {
            let Some(chain) = gpu().and_then(|gpu| Chain::new(gpu, view.size)) else {
                return;
            };
            self.chain = Some(chain);
            (view.place_again)();
        }
        let Some(chain) = &mut self.chain else { return };
        // A picture from before a loss is on the lost device.
        let picture = (self.shown.as_ref()).filter(|p| Arc::ptr_eq(&p.gpu, &chain.gpu));
        let drawn = chain.resize(view.size).and_then(|()| chain.draw(picture));
        // Else a failed draw leaves the last one on the screen, and the
        // next tries again.
        if drawn.is_err() && chain.gpu.lost() {
            self.chain = None;
        }
    }
}

impl Chain {
    fn new(gpu: Arc<Gpu>, size: (u32, u32)) -> Option<Self> {
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.0,
            Height: size.1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            // Clear where no picture is, so the view's background shows
            // around a picture of another shape.
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };
        // SAFETY: a factory, and a swap chain on the live device.
        let swap = unsafe {
            CreateDXGIFactory2::<IDXGIFactory2>(DXGI_CREATE_FACTORY_FLAGS(0))
                .and_then(|f| f.CreateSwapChainForComposition(&gpu.device, &desc, None))
        };
        Some(Self {
            gpu,
            swap: swap.ok()?,
            size,
            processor: None,
        })
    }

    /// Makes the buffers `size` pixels, unless they are.
    fn resize(&mut self, size: (u32, u32)) -> windows::core::Result<()> {
        if size != self.size {
            // SAFETY: no view of the old buffers outlives a draw.
            unsafe {
                (self.swap).ResizeBuffers(
                    0,
                    size.0,
                    size.1,
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )
            }?;
            self.size = size;
        }
        Ok(())
    }

    /// Draws `picture`, or nothing, on the whole chain, and presents it.
    fn draw(&mut self, picture: Option<&Picture>) -> windows::core::Result<()> {
        let mut target = None;
        // SAFETY: plain calls on the live device, with a view of the
        // chain's buffer that ends with the call.
        unsafe {
            let buffer: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            (self.gpu.device).CreateRenderTargetView(&buffer, None, Some(&mut target))?;
            (self.gpu.context).ClearRenderTargetView(&made(target)?, &[0.0; 4]);
            if let Some(picture) = picture {
                self.blit(picture, &buffer)?;
            }
            // Not paced to the display: the thread that decodes must not
            // wait.
            self.swap.Present(0, DXGI_PRESENT(0)).ok()
        }
    }

    /// Draws `picture` into `buffer` where it fits, converted to RGB and
    /// scaled by the video processor: the one pass the picture takes.
    fn blit(&mut self, picture: &Picture, buffer: &ID3D11Texture2D) -> windows::core::Result<()> {
        let src = (picture.width, picture.height);
        let sizes = (src, self.size);
        if self.processor.as_ref().is_none_or(|(s, _)| *s != sizes) {
            self.processor = Some((sizes, Blitter::new(&self.gpu, src, self.size, 60, true)?));
        }
        let Some((_, blitter)) = &self.processor else {
            return Ok(());
        };
        blitter.blit(
            &self.gpu,
            (&picture.texture, picture.index),
            (buffer, None),
            src,
            self.size,
            Some(picture.color),
        )
    }
}
