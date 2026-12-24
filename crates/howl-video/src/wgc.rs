//! The Windows window and screen source: Windows.Graphics.Capture into
//! BGRA Direct3D 11 textures, and the share that encodes it. What it
//! decides is in `wgc_rules`.
#![warn(clippy::undocumented_unsafe_blocks)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess,
    GraphicsCaptureAccessKind, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::System::{DispatcherQueueController, DispatcherQueueHandler};
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GA_ROOT, GWL_EXSTYLE, GetAncestor, GetShellWindow, GetWindowLongPtrW,
    GetWindowThreadProcessId, InternalGetWindowText, IsIconic, IsWindow, IsWindowVisible,
    MONITORINFOF_PRIMARY,
};
use windows::core::{BOOL, IInspectable, Interface, PWSTR, Ref};

use crate::mf::{Gpu, gpu, windows_build};
use crate::mf_encode::{Compressor, Layers};
use crate::resize::Made;
use crate::sink::Sink;
use crate::wgc_rules::{
    self, Attached, Facts, Kind, Monitor, Panel, app_of, closed, ended, hwnd_of, refused, regrow,
    shareable, startable, window_id,
};
use crate::{Codec, Encoded, Error, Layout, Shareable, Source, Still};

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
/// Two, so the system fills one while the sink reads the other.
const BUFFERS: i32 = 2;

fn failed(e: windows::core::Error) -> Error {
    refused(e.code().0)
}

/// Sharing needs Windows 11 or Server 2022, build 20348 on, whose capture
/// may go without its yellow border. An older Windows only watches.
const SHARE_BUILD: u32 = 20348;

/// The most layers a share here encodes at once.
pub const LAYERS: usize = 3;
/// The most pictures a second a share here captures and encodes.
pub const MOST_FPS: u32 = 120;

/// Captures a window or a screen and encodes it in its layers until
/// dropped.
pub struct Encoder {
    // Stops the pictures before the compressors go.
    _driver: Driver,
    layers: Arc<Layers>,
}

/// Held for its drop, which stops the pictures.
enum Driver {
    #[cfg(feature = "measure")]
    Synthetic {
        _ticker: crate::synthetic_win::Ticker,
    },
    Capture {
        _capture: Capture,
    },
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
    /// layers of `layout`. Each frame goes to `out` on a thread of its
    /// own, in order for each layer. An error goes there when the capture
    /// stops by itself, such as when the window closes, and nothing
    /// follows it; `Error::Turned` is one that a new start cures. Once the
    /// encoder is dropped, `out` gets nothing.
    pub fn start(
        source: &Source,
        codec: Codec,
        layout: &Layout,
        mut out: impl FnMut(Result<Encoded, Error>) + Send + 'static,
    ) -> Result<Self, Error> {
        if !encodes(codec) {
            return Err(Error::Unsupported);
        }
        let gpu = gpu().ok_or(Error::Unsupported)?;
        let out = move |made: Result<Encoded, Error>| out(made.map_err(|e| ended(e, gpu.lost())));
        #[cfg(feature = "measure")]
        if let Source::Synthetic { width, height, fps } = *source {
            let fps = fps.min(layout.fps);
            let layout = Layout {
                fps,
                ..layout.clone()
            };
            let layers = Layers::new((width, height), codec, &layout, out)?;
            let ticker = crate::synthetic_win::Ticker::start(&layers, width, height, fps)?;
            return Ok(Self {
                _driver: Driver::Synthetic { _ticker: ticker },
                layers,
            });
        }
        let mut made = None;
        let capture = Capture::start(source, layout.fps, |said| {
            let share = Made {
                source,
                said: startable(said),
                codec,
                layout,
            };
            let layers = Layers::new(share.size(), codec, layout, out)?;
            made = Some(layers.clone());
            let turning = Arc::downgrade(&layers);
            let resize = share.follow(move || {
                if let Some(layers) = turning.upgrade() {
                    layers.fail(Error::Turned);
                }
            });
            let sink = move |shot: Result<Shot, Error>| match shot {
                Ok(s) => layers.encode(&s.texture, s.width, s.height, s.time),
                Err(e) => layers.fail(e),
            };
            Ok((sink, move |size| resize.shown(size)))
        })?;
        Ok(Self {
            _driver: Driver::Capture { _capture: capture },
            layers: made.ok_or(Error::Unsupported)?,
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

/// One captured picture. The pool reuses its texture once the sink's call
/// returns, so a sink that keeps the picture copies it.
pub(crate) struct Shot {
    /// BGRA, on the shared device. The picture is its top left `width` x
    /// `height` pixels.
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    /// The system's time of the picture, on the performance counter's
    /// clock.
    pub time: Duration,
}

/// Captures a window or a monitor until dropped.
pub(crate) struct Capture {
    sink: Arc<Sink<Shot>>,
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    /// The handlers' tokens, once registered: a start that fails midway
    /// removes the ones it got as it drops.
    arrived: Option<i64>,
    closed: Option<i64>,
    // Last: its thread outlives the item made there.
    _events: Events,
}

impl Capture {
    /// Starts capturing `source`, with the cursor, for a share at `fps`
    /// pictures a second. The system may give more, and each goes to the
    /// first of the two that `sink_for` makes for the source's size, the
    /// sink, on a thread of the system's. An error goes there when the
    /// capture stops by itself, as when the window closes or the GPU is
    /// lost, and nothing follows it. The second gets the size of the source
    /// from every picture. Once the capture is dropped, the sink gets
    /// nothing. The sink must not drop the capture: the drop waits for the
    /// sink's call to return.
    pub(crate) fn start<S, R>(
        source: &Source,
        fps: u32,
        sink_for: impl FnOnce((u32, u32)) -> Result<(S, R), Error>,
    ) -> Result<Self, Error>
    where
        S: FnMut(Result<Shot, Error>) + Send + 'static,
        R: Fn((u32, u32)) + Send + Sync + 'static,
    {
        supported()?;
        let target = Target::of(source)?;
        let events = Events::start()?;
        let item = events.item(target)?;
        let device = gpu().ok_or(Error::Unsupported)?.device.clone();
        let size = item.Size().map_err(failed)?;
        let (sink, shown) = sink_for(pixels(size))?;
        let pool =
            Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt(&device)?, FORMAT, BUFFERS, size)
                .map_err(failed)?;
        let session = pool.CreateCaptureSession(&item).map_err(failed)?;
        let _ = session.SetIsCursorCaptureEnabled(true);
        // The yellow border goes where the user lets apps capture without
        // it, which Windows may ask them the first time.
        let borderless =
            GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless);
        let _ = borderless.and_then(|asked| asked.join());
        let _ = session.SetIsBorderRequired(false);
        // Unverified: from Windows 11 24H2 on, a session gives 60 pictures
        // a second at most unless it is told, and rounds this up to whole
        // refreshes of the display. So half a frame's time, as a whole one
        // would round up to more than a frame's. An older Windows refuses it
        // and gives each picture.
        let half = TimeSpan::from_micros(500_000 / i64::from(fps.max(1)));
        let _ = session.SetMinUpdateInterval(half);
        let mut capture = Self {
            sink: Arc::new(Sink::new(sink)),
            item,
            pool,
            session,
            arrived: None,
            closed: None,
            _events: events,
        };
        let arrival = arrival(capture.sink.clone(), shown, device, size);
        capture.arrived = Some(capture.pool.FrameArrived(&arrival).map_err(failed)?);
        let gone = capture.sink.clone();
        let closed = capture
            .item
            .Closed(&TypedEventHandler::new(
                move |_: Ref<GraphicsCaptureItem>, _: Ref<IInspectable>| {
                    gone.fail(closed(target.kind(), target.present()));
                    Ok(())
                },
            ))
            .map_err(failed)?;
        capture.closed = Some(closed);
        // The event does not come again for a source that went before the
        // handler was there.
        if !target.present() {
            return Err(Error::NoWindow);
        }
        capture.session.StartCapture().map_err(failed)?;
        Ok(capture)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // First, so that nothing reaches the sink once drop returns, even
        // from a handler that runs meanwhile.
        self.sink.close();
        if let Some(token) = self.arrived {
            let _ = self.pool.RemoveFrameArrived(token);
        }
        if let Some(token) = self.closed {
            let _ = self.item.RemoveClosed(token);
        }
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// A thread of the system's with a message loop, for one capture. The
/// system raises an item's `Closed` through the dispatcher queue of the
/// thread that made the item, and never raises it for an item made on a
/// thread without one. The drop ends the thread.
struct Events(DispatcherQueueController);

impl Events {
    fn start() -> Result<Self, Error> {
        DispatcherQueueController::CreateOnDedicatedThread()
            .map(Self)
            .map_err(failed)
    }

    /// The item of `target`, made on the thread.
    fn item(&self, target: Target) -> Result<GraphicsCaptureItem, Error> {
        let (tx, made) = std::sync::mpsc::channel();
        let make = DispatcherQueueHandler::new(move || {
            let _ = tx.send(target.item());
            Ok(())
        });
        let queue = self.0.DispatcherQueue().map_err(failed)?;
        queue.TryEnqueue(&make).map_err(failed)?;
        // Now only the queue holds it, so one that never runs it ends the
        // wait.
        drop(make);
        made.recv().unwrap_or(Err(Error::Unsupported))
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        let _ = self.0.ShutdownQueueAsync().and_then(|ended| ended.join());
    }
}

/// What reads each frame as it arrives, on a thread of the system's.
fn arrival(
    sink: Arc<Sink<Shot>>,
    shown: impl Fn((u32, u32)) + Send + Sync + 'static,
    device: ID3D11Device,
    size: SizeInt32,
) -> TypedEventHandler<Direct3D11CaptureFramePool, IInspectable> {
    let pool_size = Mutex::new((size.Width, size.Height));
    TypedEventHandler::new(
        move |pool: Ref<Direct3D11CaptureFramePool>, _: Ref<IInspectable>| {
            let Ok(pool) = pool.ok() else { return Ok(()) };
            let frame = match pool.TryGetNextFrame() {
                Ok(frame) => frame,
                // An empty answer: another call took the frame.
                Err(e) if e.code().is_ok() => return Ok(()),
                Err(e) => {
                    sink.fail(failed(e));
                    return Ok(());
                }
            };
            match read(&frame, pool, &pool_size, &device, &shown) {
                Ok(shot) => sink.send(shot),
                Err(e) => sink.fail(e),
            }
            let _ = frame.Close();
            Ok(())
        },
    )
}

fn pixels(size: SizeInt32) -> (u32, u32) {
    (size.Width.max(0) as u32, size.Height.max(0) as u32)
}

fn read(
    frame: &Direct3D11CaptureFrame,
    pool: &Direct3D11CaptureFramePool,
    pool_size: &Mutex<(i32, i32)>,
    device: &ID3D11Device,
    shown: &impl Fn((u32, u32)),
) -> Result<Shot, Error> {
    // SAFETY: a plain query of a live device.
    unsafe { device.GetDeviceRemovedReason() }.map_err(failed)?;
    let content = frame.ContentSize().map_err(failed)?;
    shown(pixels(content));
    {
        let mut pool_size = crate::lock(pool_size);
        if let Some((width, height)) = regrow(*pool_size, (content.Width, content.Height)) {
            let size = SizeInt32 {
                Width: width,
                Height: height,
            };
            pool.Recreate(&winrt(device)?, FORMAT, BUFFERS, size)
                .map_err(failed)?;
            *pool_size = (width, height);
        }
    }
    let ticks = frame.SystemRelativeTime().map_err(failed)?.duration;
    let access: IDirect3DDxgiInterfaceAccess =
        frame.Surface().and_then(|s| s.cast()).map_err(failed)?;
    // SAFETY: the surface is alive and is a Direct3D 11 texture.
    let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(failed)?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `desc` lives for the call.
    unsafe { texture.GetDesc(&mut desc) };
    Ok(Shot {
        texture,
        width: pixels(content).0.min(desc.Width),
        height: pixels(content).1.min(desc.Height),
        time: Duration::from_nanos(ticks.max(0) as u64 * 100),
    })
}

/// What a capture shows, in values that may cross threads.
#[derive(Clone, Copy)]
enum Target {
    Window(isize),
    Monitor(u32),
}

impl Target {
    fn kind(self) -> Kind {
        match self {
            Self::Window(_) => Kind::Window,
            Self::Monitor(_) => Kind::Monitor,
        }
    }

    fn of(source: &Source) -> Result<Self, Error> {
        match *source {
            Source::Window(id) => Ok(Self::Window(hwnd_of(id))),
            Source::Screen(id) => Ok(Self::Monitor(id)),
            Source::Camera(_) => Err(Error::Unsupported),
            #[cfg(feature = "measure")]
            Source::Synthetic { .. } => Err(Error::Unsupported),
        }
    }

    fn present(self) -> bool {
        match self {
            // SAFETY: it only asks whether the handle names a window.
            Self::Window(hwnd) => unsafe { IsWindow(Some(HWND(hwnd as _))) }.as_bool(),
            Self::Monitor(id) => monitors().iter().any(|m| m.id == id),
        }
    }

    fn item(self) -> Result<GraphicsCaptureItem, Error> {
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(failed)?;
        match self {
            Self::Window(hwnd) if self.present() => {
                // SAFETY: the handle names a window, checked just above;
                // one closed since fails the call.
                unsafe { interop.CreateForWindow(HWND(hwnd as _)) }.map_err(failed)
            }
            Self::Monitor(id) => {
                let monitor = (monitors().into_iter())
                    .find(|m| m.id == id)
                    .ok_or(Error::NoWindow)?;
                // SAFETY: the handle came from the system just now; one
                // gone since fails the call.
                unsafe { interop.CreateForMonitor(HMONITOR(monitor.handle as _)) }.map_err(failed)
            }
            Self::Window(_) => Err(Error::NoWindow),
        }
    }
}

fn supported() -> Result<(), Error> {
    match GraphicsCaptureSession::IsSupported().map_err(failed)? {
        true => Ok(()),
        false => Err(Error::Unsupported),
    }
}

/// Whether this PC may share with `codec`, as `encodes` says: a hardware
/// encoder the system lists may still fail to start.
pub fn has_encoder(codec: Codec) -> bool {
    encodes(codec)
}

/// Whether this PC shares with `codec`: it captures, runs a Windows new
/// enough, and its GPU has a hardware encoder of it that starts. A share
/// never falls back to a software encoder. Learned once for each codec,
/// by starting one.
pub fn encodes(codec: Codec) -> bool {
    static FOUND: [OnceLock<bool>; 3] = [const { OnceLock::new() }; 3];
    *FOUND[codec as usize].get_or_init(|| {
        windows_build() >= SHARE_BUILD
            && supported().is_ok()
            && Compressor::new(codec, (640, 360), 30, 1_000_000, |_| {}).is_ok()
    })
}

/// As `none::system_too_old` says: Windows before build 20348.
pub fn system_too_old() -> bool {
    windows_build() < SHARE_BUILD
}

/// `device` as the capture API takes it. The handlers make it anew, as
/// windows-rs does not mark it as one that may cross threads.
fn winrt(device: &ID3D11Device) -> Result<IDirect3DDevice, Error> {
    let dxgi: IDXGIDevice = device.cast().map_err(failed)?;
    // SAFETY: `dxgi` is a live device.
    unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
        .and_then(|d| d.cast())
        .map_err(failed)
}

/// As `none::LISTS_SOURCES` says.
pub const LISTS_SOURCES: bool = true;

/// What a share may show now: each monitor, left to right, then each
/// window a user would pick, front to back. One the system would not
/// capture is left out.
pub(crate) fn listed() -> Result<Vec<Shareable>, Error> {
    supported()?;
    let screens = monitors().into_iter().filter_map(|m| {
        let source = Source::Screen(m.id);
        Some(Shareable {
            size: size(&source)?,
            source,
            app: String::new(),
            title: m.name,
            main: m.main,
        })
    });
    Ok(screens.chain(app_windows()?).collect())
}

/// The size in pixels a capture of `source` starts with; `None` for one
/// the system would not capture.
fn size(source: &Source) -> Option<(u32, u32)> {
    let size = Target::of(source).ok()?.item().ok()?.Size().ok()?;
    Some(pixels(size))
}

/// How long a still waits for the capture's first picture.
const STILL_WAIT: Duration = Duration::from_secs(1);

/// One picture of `source` as it is now, from a capture that runs until
/// its first picture comes. `None` when none came in time.
pub fn still(source: &Source) -> Option<Still> {
    let gpu = gpu()?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let _capture = Capture::start(source, 60, |_| {
        let sink = move |shot: Result<Shot, Error>| {
            let _ = tx.try_send(shot.ok().and_then(|s| read_back(&gpu, &s)));
        };
        Ok((sink, |_| {}))
    })
    .ok()?;
    rx.recv_timeout(STILL_WAIT).ok().flatten()
}

/// The shot's pixels, copied off the GPU while the pool lends them.
fn read_back(gpu: &Gpu, shot: &Shot) -> Option<Still> {
    let (width, height) = (shot.width, shot.height);
    let row = width as usize * 4;
    let mut bgra = vec![0; row * height as usize];
    gpu.read_staging(&shot.texture, 0, Some((width, height)), |base, stride| {
        for (y, out) in bgra.chunks_exact_mut(row).enumerate() {
            // SAFETY: `read_staging` guarantees `base` holds `height` rows of `stride` bytes.
            unsafe { std::ptr::copy_nonoverlapping(base.add(y * stride), out.as_mut_ptr(), row) };
        }
    })?;
    Some(Still {
        width,
        height,
        bgra,
    })
}

/// Each monitor attached now, left to right.
fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn each(monitor: HMONITOR, _: HDC, _: *mut RECT, found: LPARAM) -> BOOL {
        // SAFETY: `found` is the Vec that `monitors` lends for the call.
        unsafe { (*(found.0 as *mut Vec<isize>)).push(monitor.0 as isize) };
        true.into()
    }
    let mut found: Vec<isize> = Vec::new();
    // SAFETY: the callback runs within the call, while `found` lives.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(each), LPARAM(&raw mut found as isize)) };
    let attached = (found.into_iter())
        .filter_map(|handle| {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            // SAFETY: `info` is a MONITORINFOEXW whose cbSize says so.
            let ok = unsafe {
                GetMonitorInfoW(HMONITOR(handle as _), (&raw mut info).cast::<MONITORINFO>())
            };
            let rect = info.monitorInfo.rcMonitor;
            ok.as_bool().then(|| Attached {
                handle,
                gdi: wide(&info.szDevice),
                main: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                place: (rect.left, rect.top),
            })
        })
        .collect();
    wgc_rules::monitors(attached, &panels())
}

/// The panel of each active display path, as DisplayConfig tells.
fn panels() -> Vec<Panel> {
    let (mut paths, mut modes) = (0u32, 0u32);
    // SAFETY: the out pointers live for the call.
    let sized =
        unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths, &mut modes) };
    if sized != ERROR_SUCCESS {
        return Vec::new();
    }
    let mut path_info = vec![DISPLAYCONFIG_PATH_INFO::default(); paths as usize];
    let mut mode_info = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
    // SAFETY: the arrays hold as many as the counts say; a display that
    // came between the calls fails this one, and no panel is named.
    let queried = unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut paths,
            path_info.as_mut_ptr(),
            &mut modes,
            mode_info.as_mut_ptr(),
            None,
        )
    };
    if queried != ERROR_SUCCESS {
        return Vec::new();
    }
    let header = |kind, size: usize, adapter, id| DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: kind,
        size: size as u32,
        adapterId: adapter,
        id,
    };
    (path_info.iter().take(paths as usize))
        .filter_map(|p| {
            let (source, target) = (&p.sourceInfo, &p.targetInfo);
            let mut gdi = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: header(
                    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(),
                    source.adapterId,
                    source.id,
                ),
                ..Default::default()
            };
            let mut panel = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                header: header(
                    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                    size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(),
                    target.adapterId,
                    target.id,
                ),
                ..Default::default()
            };
            // SAFETY: each packet is whole, of the size its header says.
            let named = unsafe {
                DisplayConfigGetDeviceInfo(&mut gdi.header) == 0
                    && DisplayConfigGetDeviceInfo(&mut panel.header) == 0
            };
            named.then(|| Panel {
                gdi: wide(&gdi.viewGdiDeviceName),
                path: wide(&panel.monitorDevicePath),
                name: wide(&panel.monitorFriendlyDeviceName),
            })
        })
        .collect()
}

/// A string of a fixed array, up to its first nul.
fn wide(chars: &[u16]) -> String {
    let end = chars.iter().position(|&c| c == 0).unwrap_or(chars.len());
    String::from_utf16_lossy(&chars[..end])
}

/// Each top-level window a user would pick, front to back.
fn app_windows() -> Result<Vec<Shareable>, Error> {
    unsafe extern "system" fn each(window: HWND, found: LPARAM) -> BOOL {
        // SAFETY: `found` is the Vec that `app_windows` lends for the call.
        unsafe { (*(found.0 as *mut Vec<isize>)).push(window.0 as isize) };
        true.into()
    }
    let mut found: Vec<isize> = Vec::new();
    // SAFETY: the callback runs within the call, while `found` lives.
    unsafe { EnumWindows(Some(each), LPARAM(&raw mut found as isize)) }.map_err(failed)?;
    // SAFETY: it takes nothing.
    let shell = unsafe { GetShellWindow() };
    let mut apps = HashMap::new();
    let shareables = (found.into_iter()).filter_map(|raw| {
        let id = window_id(raw)?;
        let window = HWND(raw as _);
        let mut text = [0u16; 512];
        // SAFETY: plain reads of a window that may have closed since,
        // which give empty answers. InternalGetWindowText, unlike
        // GetWindowText, sends no message, so a hung window or this
        // process's own busy UI thread cannot block it.
        let facts = unsafe {
            let n = InternalGetWindowText(window, &mut text).clamp(0, text.len() as i32);
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(
                window,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast(),
                size_of::<u32>() as u32,
            );
            let title = String::from_utf16_lossy(&text[..n as usize]);
            let ok = shareable(&Facts {
                visible: IsWindowVisible(window).as_bool(),
                cloaked,
                ex_style: GetWindowLongPtrW(window, GWL_EXSTYLE) as u32,
                minimized: IsIconic(window).as_bool(),
                title: &title,
                root: GetAncestor(window, GA_ROOT) == window,
                shell: window == shell,
            });
            ok.then_some(title)
        };
        let title = facts?;
        let source = Source::Window(id);
        let size = size(&source)?;
        let mut pid = 0;
        // SAFETY: `pid` lives for the call.
        unsafe { GetWindowThreadProcessId(window, Some(&raw mut pid)) };
        let app = apps.entry(pid).or_insert_with(|| app_name(pid)).clone();
        Some(Shareable {
            source,
            app,
            title,
            size,
            main: false,
        })
    });
    Ok(shareables.collect())
}

/// The name of the app that runs as process `pid`, or empty when the
/// system does not tell.
fn app_name(pid: u32) -> String {
    // SAFETY: the handle is closed before return, and the buffer lives
    // for the call.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let read = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        match read {
            Ok(()) => app_of(&String::from_utf16_lossy(&path[..len as usize])),
            Err(_) => String::new(),
        }
    }
}
