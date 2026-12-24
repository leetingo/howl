//! The Windows decoder: Media Foundation's decoders on the GPU's video
//! hardware. Each picture stays in the decoder's Direct3D 11 texture,
//! which the screen draws from with no copy.
#![warn(clippy::undocumented_unsafe_blocks)]

use std::ffi::{CStr, c_void};
use std::mem::{ManuallyDrop, transmute};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{E_NOTIMPL, E_POINTER, HMODULE, LUID, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0,
    D3D11_DECODER_PROFILE_H264_VLD_NOFGT, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEX2D_ARRAY_VPOV, D3D11_TEX2D_VPIV,
    D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11_VIDEO_COLOR,
    D3D11_VIDEO_COLOR_0, D3D11_VIDEO_COLOR_RGBA, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_ALPHA_FILL_MODE_OPAQUE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
    D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2DARRAY, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext1,
    ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_TYPE,
    DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT_NV12, DXGI_RATIONAL,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1,
};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaType,
    IMFSample, IMFTransform, IMFVideoSampleAllocatorEx, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX,
    MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFMediaType_Video,
    MFNominalRange_0_255, MFSTARTUP_LITE, MFT_CATEGORY_VIDEO_DECODER, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_LOCALMFT,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFVideoFormat_AV1, MFVideoFormat_H264, MFVideoFormat_HEVC,
    MFVideoFormat_NV12, MFVideoTransferMatrix_BT601,
};
use windows::Win32::System::Com::{CoIncrementMTAUsage, CoTaskMemFree};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::core::{GUID, HRESULT, Interface, PCSTR, w};

use crate::found::Found;
use crate::wgc_rules::{self, Adapter};
use crate::yuv::{self, Colors, Matrix, Planes};
use crate::{Codec, Error, Frame, Shows, Still, sps};

/// Media Foundation's functions, found at run time: Windows N has no
/// mfplat.dll until its Media Feature Pack is in, and a program that
/// imports from it does not start there at all.
pub(crate) struct Mf {
    device_manager:
        unsafe extern "system" fn(*mut u32, *mut Option<IMFDXGIDeviceManager>) -> HRESULT,
    media_type: unsafe extern "system" fn(*mut Option<IMFMediaType>) -> HRESULT,
    memory_buffer: unsafe extern "system" fn(u32, *mut Option<IMFMediaBuffer>) -> HRESULT,
    sample: unsafe extern "system" fn(*mut Option<IMFSample>) -> HRESULT,
    attributes: unsafe extern "system" fn(*mut Option<IMFAttributes>, u32) -> HRESULT,
    sample_allocator: unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT,
    enumerate: unsafe extern "system" fn(
        GUID,
        u32,
        *const MFT_REGISTER_TYPE_INFO,
        *const MFT_REGISTER_TYPE_INFO,
        *mut c_void,
        *mut *mut Option<IMFActivate>,
        *mut u32,
    ) -> HRESULT,
}

/// Media Foundation, started once for the process; `None` where the
/// system has none, and then nothing here decodes.
pub(crate) fn mf() -> Option<&'static Mf> {
    static MF: OnceLock<Option<Mf>> = OnceLock::new();
    MF.get_or_init(Mf::start).as_ref()
}

impl Mf {
    // Each field's type is what its export becomes.
    #[allow(clippy::missing_transmute_annotations)]
    fn start() -> Option<Self> {
        // SAFETY: the system's own mfplat.dll, never unloaded, so what it
        // exports stays callable; each export has the type Microsoft's
        // headers give it. The MTA stays up for good, so a thread that
        // never set up COM, as the link's threads that decode, makes and
        // uses decoders in it.
        unsafe {
            let dll = LoadLibraryExW(w!("mfplat.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let find = |name: &CStr| GetProcAddress(dll, PCSTR(name.as_ptr().cast()));
            let startup: unsafe extern "system" fn(u32, u32) -> HRESULT =
                transmute(find(c"MFStartup")?);
            let mf = Self {
                device_manager: transmute(find(c"MFCreateDXGIDeviceManager")?),
                media_type: transmute(find(c"MFCreateMediaType")?),
                memory_buffer: transmute(find(c"MFCreateMemoryBuffer")?),
                sample: transmute(find(c"MFCreateSample")?),
                attributes: transmute(find(c"MFCreateAttributes")?),
                sample_allocator: transmute(find(c"MFCreateVideoSampleAllocatorEx")?),
                enumerate: transmute(find(c"MFTEnum2")?),
            };
            CoIncrementMTAUsage().ok()?;
            startup(MF_VERSION, MFSTARTUP_LITE).ok().ok()?;
            Some(mf)
        }
    }

    pub(crate) fn media_type(&self) -> windows::core::Result<IMFMediaType> {
        let mut out = None;
        // SAFETY: the out pointer lives for the call.
        unsafe { (self.media_type)(&mut out) }.ok()?;
        made(out)
    }

    pub(crate) fn attributes(&self) -> windows::core::Result<IMFAttributes> {
        let mut out = None;
        // SAFETY: the out pointer lives for the call.
        unsafe { (self.attributes)(&mut out, 4) }.ok()?;
        made(out)
    }

    /// A pool of Direct3D samples, which a sample goes back to once no
    /// one holds it.
    pub(crate) fn sample_allocator(&self) -> windows::core::Result<IMFVideoSampleAllocatorEx> {
        let mut out = std::ptr::null_mut();
        // SAFETY: the out pointer lives for the call, and takes an
        // interface of the IID asked for, with a reference to it.
        unsafe {
            (self.sample_allocator)(&IMFVideoSampleAllocatorEx::IID, &mut out).ok()?;
            Ok(IMFVideoSampleAllocatorEx::from_raw(out))
        }
    }

    /// A sample holding a copy of `data`, one frame.
    pub(crate) fn sample_of(&self, data: &[u8], time: i64) -> windows::core::Result<IMFSample> {
        let len = u32::try_from(data.len()).map_err(|_| windows::core::Error::from(E_NOTIMPL))?;
        let (mut buffer, mut sample) = (None, None);
        // SAFETY: the out pointers live for the calls; the buffer holds
        // `len` bytes while locked, and the copy writes no more.
        unsafe {
            (self.memory_buffer)(len, &mut buffer).ok()?;
            let buffer = made(buffer)?;
            let mut at = std::ptr::null_mut();
            buffer.Lock(&mut at, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), at, data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(len)?;
            (self.sample)(&mut sample).ok()?;
            let sample = made(sample)?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time)?;
            Ok(sample)
        }
    }

    /// The system's synchronous decoders of `codec` that give NV12, best
    /// first. Asynchronous ones, a GPU maker's own, need an event loop
    /// this decoder does not run.
    fn decoders(&self, codec: Codec) -> Vec<IMFActivate> {
        let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT;
        let types = (kind(codec).1, MFVideoFormat_NV12);
        self.transforms(MFT_CATEGORY_VIDEO_DECODER, flags, types, None)
    }

    /// The system's transforms of `category` from one video subtype to
    /// another, best first; with `on`, only those of its adapter.
    pub(crate) fn transforms(
        &self,
        category: GUID,
        flags: MFT_ENUM_FLAG,
        (from, to): (GUID, GUID),
        on: Option<&Gpu>,
    ) -> Vec<IMFActivate> {
        let adapter = match on.map(Gpu::adapter) {
            None => None,
            Some(Ok(adapter)) => Some(adapter),
            Some(Err(_)) => return Vec::new(),
        };
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: from,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: to,
        };
        let flags = flags | MFT_ENUM_FLAG_SORTANDFILTER;
        let (mut list, mut count) = (std::ptr::null_mut(), 0);
        // SAFETY: the type infos, the attributes and the out pointers live
        // for the call.
        let listed = unsafe {
            (self.enumerate)(
                category,
                flags.0 as u32,
                &input,
                &output,
                adapter
                    .as_ref()
                    .map_or(std::ptr::null_mut(), Interface::as_raw),
                &mut list,
                &mut count,
            )
        };
        if listed.is_err() || list.is_null() {
            return Vec::new();
        }
        // SAFETY: the list holds `count` references, each taken once, and
        // the list itself is the system's to free.
        unsafe {
            let found = (0..count as usize)
                .filter_map(|i| list.add(i).read())
                .collect();
            CoTaskMemFree(Some(list.cast::<c_void>()));
            found
        }
    }
}

/// The Direct3D 11 device that decodes and shows: the decoders' textures
/// are on it, so the screen reads them where they are.
pub(crate) struct Gpu {
    mf: &'static Mf,
    pub(crate) device: ID3D11Device,
    pub(crate) context: ID3D11DeviceContext,
    pub(crate) video: ID3D11VideoDevice,
    pub(crate) video_context: ID3D11VideoContext1,
    pub(crate) manager: IMFDXGIDeviceManager,
}

// SAFETY: the device is multithread protected, so its contexts take calls
// from any thread, and the device manager is free-threaded.
unsafe impl Send for Gpu {}
// SAFETY: as above.
unsafe impl Sync for Gpu {}

/// The device in use: made at the first use, and made again in place of
/// one that is lost. `None` while no GPU decodes video.
pub(crate) fn gpu() -> Option<Arc<Gpu>> {
    static IN_USE: Mutex<Option<Arc<Gpu>>> = Mutex::new(None);
    let mut in_use = crate::lock(&IN_USE);
    if in_use.as_ref().is_none_or(|gpu| gpu.lost()) {
        *in_use = Gpu::choose();
    }
    in_use.clone()
}

impl Gpu {
    /// Whether the device is lost: removed, reset or hung, as by a driver
    /// update or a GPU timeout. Nothing made on it works again.
    pub(crate) fn lost(&self) -> bool {
        // SAFETY: a plain query.
        unsafe { self.device.GetDeviceRemovedReason() }.is_err()
    }

    /// Maps a staging copy of `texture`'s subresource `index` (clipped to `area`
    /// when `Some`) and passes `(base_ptr, row_pitch)` to `read`.
    pub(crate) fn read_staging<R>(
        &self,
        texture: &ID3D11Texture2D,
        index: u32,
        area: Option<(u32, u32)>,
        read: impl FnOnce(*const u8, usize) -> R,
    ) -> Option<R> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        let (mut copy, mut mapped) = (None, D3D11_MAPPED_SUBRESOURCE::default());
        // SAFETY: `copy` is a staging texture of `texture`'s format on the same
        // device, mapped only for `read`.
        unsafe {
            texture.GetDesc(&mut desc);
            let (width, height) = area.unwrap_or((desc.Width, desc.Height));
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                ArraySize: 1,
                MipLevels: 1,
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                ..desc
            };
            self.device
                .CreateTexture2D(&desc, None, Some(&mut copy))
                .ok()?;
            let copy: ID3D11Texture2D = copy?;
            let box_ = area.map(|(right, bottom)| D3D11_BOX {
                right,
                bottom,
                back: 1,
                ..D3D11_BOX::default()
            });
            (self.context).CopySubresourceRegion(
                &copy,
                0,
                0,
                0,
                0,
                texture,
                index,
                box_.as_ref().map(std::ptr::from_ref),
            );
            (self.context)
                .Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .ok()?;
            let out = read(mapped.pData.cast::<u8>(), mapped.RowPitch as usize);
            self.context.Unmap(&copy, 0);
            Some(out)
        }
    }

    /// The device on the GPU that `wgc_rules::device` picks of the PC's
    /// hardware GPUs.
    fn choose() -> Option<Arc<Self>> {
        let mf = mf()?;
        // SAFETY: plain calls; the system lists the adapters until it has
        // none left.
        let adapters: Vec<IDXGIAdapter1> = unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            (0..)
                .map_while(|i| factory.EnumAdapters1(i).ok())
                .filter(|a| {
                    let software = DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32;
                    a.GetDesc1().is_ok_and(|d| d.Flags & software == 0)
                })
                .collect()
        };
        let facts: Vec<Adapter> = adapters.iter().map(facts).collect();
        let make = |i: usize| Self::on(mf, &adapters[i]).map(Arc::new);
        wgc_rules::device(&facts, make, |gpu| gpu.encoder_starts())
    }

    fn on(mf: &'static Mf, adapter: &IDXGIAdapter1) -> Option<Self> {
        let (mut device, mut context) = (None, None);
        // SAFETY: the out pointers live for the call.
        unsafe {
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .ok()?;
        let (device, context): (ID3D11Device, ID3D11DeviceContext) = (device?, context?);
        let (mut token, mut manager) = (0, None);
        // SAFETY: plain calls on the new device; the out pointers live for
        // the calls. The decoders, the screen and the thread that shows
        // all use the device, so it takes calls from any thread.
        unsafe {
            let _ = (device.cast::<ID3D11Multithread>().ok()?).SetMultithreadProtected(true);
            (mf.device_manager)(&mut token, &mut manager).ok().ok()?;
        }
        let manager: IMFDXGIDeviceManager = manager?;
        // SAFETY: a plain call with the live device.
        unsafe { manager.ResetDevice(&device, token) }.ok()?;
        Some(Self {
            mf,
            video: device.cast().ok()?,
            video_context: context.cast().ok()?,
            device,
            context,
            manager,
        })
    }

    /// What picks this device's adapter in an enumeration: a hardware
    /// encoder of another GPU in the PC takes the device, then fails on
    /// each picture.
    fn adapter(&self) -> windows::core::Result<IMFAttributes> {
        let attributes = self.mf.attributes()?;
        // SAFETY: plain calls on the live device; the LUID lives for the
        // call that copies it.
        unsafe {
            let adapter = self.device.cast::<IDXGIDevice>()?.GetAdapter()?;
            let luid = adapter.GetDesc()?.AdapterLuid;
            let bytes = std::slice::from_raw_parts((&raw const luid).cast(), size_of::<LUID>());
            attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, bytes)?;
        }
        Ok(attributes)
    }

    /// Whether one of the GPU's hardware encoders of H.264, which every
    /// share can send, starts and takes this device: one may be listed and
    /// still fail to start.
    fn encoder_starts(&self) -> bool {
        let types = (MFVideoFormat_NV12, MFVideoFormat_H264);
        let flags = MFT_ENUM_FLAG_HARDWARE;
        let encoders = (self.mf).transforms(MFT_CATEGORY_VIDEO_ENCODER, flags, types, Some(self));
        encoders.iter().any(|encoder| {
            // SAFETY: plain calls on an encoder this side owns, in the
            // order a hardware encoder is set up, then let go.
            unsafe {
                let started = encoder.ActivateObject::<IMFTransform>().and_then(|t| {
                    t.GetAttributes()?
                        .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                    t.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, self.manager.as_raw() as usize)
                });
                let _ = encoder.ShutdownObject();
                started.is_ok()
            }
        })
    }

    /// Whether the GPU's video hardware decodes `codec` to NV12.
    fn has(&self, codec: Codec) -> bool {
        let (profile, _) = kind(codec);
        // SAFETY: a plain query.
        unsafe {
            self.video
                .CheckVideoDecoderFormat(&profile, DXGI_FORMAT_NV12)
        }
        .is_ok_and(|yes| yes.as_bool())
    }
}

/// Whether `adapter` drives a display, and the main one: the main display
/// has the desktop's origin at its top left.
fn facts(adapter: &IDXGIAdapter1) -> Adapter {
    // SAFETY: plain calls; the system lists the outputs until it has none
    // left.
    let screens: Vec<RECT> = unsafe {
        (0..)
            .map_while(|i| adapter.EnumOutputs(i).ok())
            .filter_map(|output| output.GetDesc().ok())
            .filter(|d| d.AttachedToDesktop.as_bool())
            .map(|d| d.DesktopCoordinates)
            .collect()
    };
    Adapter {
        main: screens.iter().any(|r| r.left == 0 && r.top == 0),
        screens: !screens.is_empty(),
    }
}

/// Each codec's Direct3D decoder profile and Media Foundation subtype.
pub(crate) fn kind(codec: Codec) -> (GUID, GUID) {
    match codec {
        Codec::H264 => (D3D11_DECODER_PROFILE_H264_VLD_NOFGT, MFVideoFormat_H264),
        Codec::H265 => (D3D11_DECODER_PROFILE_HEVC_VLD_MAIN, MFVideoFormat_HEVC),
        Codec::Av1 => (D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0, MFVideoFormat_AV1),
    }
}

/// Whether this PC decodes `codec` in hardware: the GPU has the codec, and
/// one of the system's decoders of it starts with pictures in Direct3D
/// textures. Learned by starting such a decoder of each codec.
pub fn decodes(codec: Codec) -> bool {
    static FOUND: Found = Found::new();
    FOUND.get(codec, |codec| {
        // Only whether one starts: a session starts at its stream's size.
        gpu().is_some_and(|gpu| gpu.has(codec) && Session::open(&gpu, codec, (1280, 720)).is_ok())
    })
}

/// Decodes frames to pictures. A frame that does not decode, or follows
/// one that did not or a loss of the device, needs a keyframe first.
pub struct Decoder {
    session: Option<Session>,
    out: Box<Out>,
    /// The last frame failed, so frames wait for a keyframe.
    broken: bool,
}

type Out = dyn Fn(Result<Picture, Error>) + Send + Sync;

// SAFETY: one thread at a time uses the decoder, and Media Foundation's
// decoders take calls from any thread of the MTA, which `Mf::start` keeps
// up.
unsafe impl Send for Decoder {}

impl Decoder {
    /// Each picture goes to `out` on the thread that decodes its frame, in
    /// order, to show on the screen of `Shows`. A frame that fails gives
    /// its error instead, before `decode` returns.
    pub fn new(_: Shows, out: impl Fn(Result<Picture, Error>) + Send + Sync + 'static) -> Self {
        Self {
            session: None,
            out: Box::new(out),
            broken: false,
        }
    }

    /// A decoder whose pictures are to be read.
    pub(crate) fn for_still(out: impl Fn(Result<Picture, Error>) + Send + Sync + 'static) -> Self {
        Self::new(Shows::Watch, out)
    }

    /// Decodes `frame`. After an error the decoder takes only a keyframe,
    /// as a frame that refers to a lost one would show garbage.
    pub fn decode(&mut self, frame: &Frame) {
        self.feed(frame, true);
    }

    /// Decodes `frame` as `decode` does, for the frames after it, but
    /// gives no picture of it. It never refuses a frame.
    pub fn skim(&mut self, frame: &Frame) -> bool {
        self.feed(frame, false);
        true
    }

    fn feed(&mut self, frame: &Frame, show: bool) {
        let result = self.try_decode(frame, show);
        self.broken = result.is_err();
        if let Err(e) = result {
            (self.out)(Err(e));
        }
    }

    fn try_decode(&mut self, frame: &Frame, show: bool) -> Result<(), Error> {
        // A lost device ends the session even when no call here failed, as
        // when the screen met the loss first.
        let going = !self.broken
            && (self.session.as_ref()).is_some_and(|s| s.codec == frame.codec && !s.gpu.lost());
        if !going {
            if !frame.keyframe {
                return Err(Error::BadFrame);
            }
            // A fresh decoder after a failure, on the device in use: the
            // old one may hold what went wrong. It ends first, so its last
            // pictures come before the new one's.
            self.session = None;
            let size = sps::of_keyframe(frame.codec, &frame.data).ok_or(Error::BadFrame)?;
            self.session = Some(Session::open(
                &gpu().ok_or(Error::Unsupported)?,
                frame.codec,
                size,
            )?);
        }
        let session = self.session.as_mut().ok_or(Error::BadFrame)?;
        session.decode(&frame.data, show.then_some(&*self.out))
    }
}

/// One of the system's decoders, set up for one codec.
struct Session {
    gpu: Arc<Gpu>,
    codec: Codec,
    transform: IMFTransform,
    /// The pictures' size and colors, from the decoder's output type.
    format: Format,
    /// The next frame's number, its sample time.
    next: i64,
}

impl Session {
    /// The first of the system's decoders of `codec` that puts its pictures
    /// in textures on `gpu`.
    fn open(gpu: &Arc<Gpu>, codec: Codec, size: (u32, u32)) -> Result<Self, Error> {
        (gpu.mf.decoders(codec).into_iter())
            .find_map(|decoder| Self::start(gpu, codec, &decoder, size).ok())
            .ok_or(Error::Unsupported)
    }

    fn start(
        gpu: &Arc<Gpu>,
        codec: Codec,
        decoder: &IMFActivate,
        (width, height): (u32, u32),
    ) -> windows::core::Result<Self> {
        // SAFETY: plain calls on a decoder this session owns, in the order
        // Media Foundation's decoders are set up: the device, the input,
        // the output, then streaming.
        unsafe {
            let transform: IMFTransform = decoder.ActivateObject()?;
            let attributes = transform.GetAttributes()?;
            if attributes.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
                return Err(E_NOTIMPL.into());
            }
            // Each picture out as soon as its frame is in: a share's
            // frames are never reordered.
            attributes.SetUINT32(&MF_LOW_LATENCY, 1)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, gpu.manager.as_raw() as usize)?;
            let input = gpu.mf.media_type()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &kind(codec).1)?;
            // The stream's own size, which the keyframe names: a later
            // change gives a new output type.
            input.SetUINT64(
                &MF_MT_FRAME_SIZE,
                u64::from(width) << 32 | u64::from(height),
            )?;
            transform.SetInputType(0, &input, 0)?;
            let format = output(&transform)?;
            let provides =
                MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0;
            // A decoder that wants samples of ours gives pictures in memory.
            if transform.GetOutputStreamInfo(0)?.dwFlags & provides as u32 == 0 {
                return Err(E_NOTIMPL.into());
            }
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                gpu: gpu.clone(),
                codec,
                transform,
                format,
                next: 0,
            })
        }
    }

    /// Decodes `data`, one frame, and gives `out` each picture the decoder
    /// has; with no `out` it drops them.
    fn decode(&mut self, data: &[u8], out: Option<&Out>) -> Result<(), Error> {
        // Rising times in 100 ns units, as for 60 frames a second. Nothing
        // here reads them. Unverified: a decoder may refuse samples
        // without them.
        let time = self.next * 166_667;
        self.next += 1;
        let sample = (self.gpu.mf)
            .sample_of(data, time)
            .map_err(|_| Error::BadFrame)?;
        // SAFETY: a plain call with a sample this session made.
        unsafe { self.transform.ProcessInput(0, &sample, 0) }.map_err(|_| Error::BadFrame)?;
        loop {
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER::default()];
            let mut status = 0;
            // SAFETY: the empty buffer asks the decoder for a sample of its
            // own, which it gives with a reference this side takes below.
            let result = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };
            let [buffer] = buffers;
            drop(ManuallyDrop::into_inner(buffer.pEvents));
            let sample = ManuallyDrop::into_inner(buffer.pSample);
            match result {
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.format = output(&self.transform).map_err(|_| Error::BadFrame)?;
                }
                Err(_) => return Err(Error::BadFrame),
                Ok(()) => {
                    let sample = sample.ok_or(Error::BadFrame)?;
                    let Some(out) = out else {
                        continue;
                    };
                    let picture =
                        Picture::of(sample, self.format, &self.gpu).map_err(|_| Error::BadFrame)?;
                    // A panic must not unwind through the decoder's calls;
                    // the frame fails.
                    catch_unwind(AssertUnwindSafe(|| out(Ok(picture))))
                        .map_err(|_| Error::BadFrame)?;
                }
            }
        }
    }
}

/// Asks for NV12, which the video hardware gives, and reads what the
/// pictures will be.
fn output(transform: &IMFTransform) -> windows::core::Result<Format> {
    for i in 0.. {
        // SAFETY: plain calls; the decoder ends its list with an error.
        unsafe {
            let offered = transform.GetOutputAvailableType(0, i)?;
            if offered.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                transform.SetOutputType(0, &offered, 0)?;
                return Ok(Format::of(&offered));
            }
        }
    }
    unreachable!("the decoder ends its list of types")
}

/// What the pictures of an output type are.
#[derive(Clone, Copy)]
struct Format {
    /// What shows: the top left of the texture, which a decoder pads to
    /// its blocks, as 1080 lines to 1088.
    width: u32,
    height: u32,
    color: DXGI_COLOR_SPACE_TYPE,
}

impl Format {
    fn of(kind: &IMFMediaType) -> Self {
        let mut area = [0u8; 16];
        // SAFETY: plain reads of the type's attributes; the blob is an
        // MFVideoArea, 16 bytes.
        let (frame, area, matrix, range) = unsafe {
            (
                kind.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0),
                (kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None)).map(|()| area),
                kind.GetUINT32(&MF_MT_YUV_MATRIX),
                kind.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE),
            )
        };
        // The area's size follows its two offsets.
        let shown = area.ok().map(|a| {
            let at =
                |i: usize| u32::try_from(i32::from_le_bytes([a[i], a[i + 1], a[i + 2], a[i + 3]]));
            (at(8).unwrap_or(0), at(12).unwrap_or(0))
        });
        let (width, height) = shown
            .filter(|&(w, h)| w > 0 && h > 0)
            .unwrap_or(((frame >> 32) as u32, frame as u32));
        // A stream that says neither is HD video, as a share is.
        let sd = matrix == Ok(MFVideoTransferMatrix_BT601.0 as u32);
        let full = range == Ok(MFNominalRange_0_255.0 as u32);
        let color = match (full, sd) {
            (false, false) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            (false, true) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
            (true, false) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
            (true, true) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
        };
        Self {
            width,
            height,
            color,
        }
    }
}

/// A decoded picture: one slice of the decoder's texture array.
pub struct Picture {
    /// The device the texture is on.
    pub(crate) gpu: Arc<Gpu>,
    pub(crate) texture: ID3D11Texture2D,
    pub(crate) index: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) color: DXGI_COLOR_SPACE_TYPE,
    /// Keeps the texture out of the decoder's pool while the picture lives.
    _sample: IMFSample,
}

// SAFETY: the texture's device is multithread protected, and a sample
// returns to its decoder's pool from any thread.
unsafe impl Send for Picture {}

impl Picture {
    fn of(sample: IMFSample, format: Format, gpu: &Arc<Gpu>) -> windows::core::Result<Self> {
        let mut texture: Option<ID3D11Texture2D> = None;
        // SAFETY: plain calls on the sample the decoder gave; the out
        // pointer lives for the call.
        let index = unsafe {
            let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
            buffer.GetResource(
                &ID3D11Texture2D::IID,
                (&raw mut texture).cast::<*mut c_void>(),
            )?;
            buffer.GetSubresourceIndex()?
        };
        Ok(Self {
            gpu: gpu.clone(),
            texture: texture.ok_or_else(|| windows::core::Error::from(E_POINTER))?,
            index,
            width: format.width,
            height: format.height,
            color: format.color,
            _sample: sample,
        })
    }

    pub fn width(&self) -> usize {
        self.width as usize
    }

    pub fn height(&self) -> usize {
        self.height as usize
    }

    /// A copy of the picture in memory, in the colors the screen shows it
    /// in.
    pub(crate) fn read(&self) -> Option<Still> {
        let (matrix, full) = match self.color {
            DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601 => (Matrix::Bt601, false),
            DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601 => (Matrix::Bt601, true),
            DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709 => (Matrix::Bt709, true),
            _ => (Matrix::Bt709, false),
        };
        // NV12 is copied in whole 2x2 blocks.
        let even = (
            self.width.next_multiple_of(2),
            self.height.next_multiple_of(2),
        );
        let (lines, shown) = (even.1 as usize, (0..self.width(), 0..self.height()));
        self.gpu
            .read_staging(&self.texture, self.index, Some(even), |base, stride| {
                // SAFETY: a mapped NV12 texture holds its luma, `lines` rows
                // of `stride` bytes, then half as many rows of chroma.
                let bytes = unsafe { std::slice::from_raw_parts(base, stride * lines / 2 * 3) };
                let planes = Planes::nv12(stride, lines);
                yuv::to_still(bytes, &planes, shown, Colors { matrix, full })
            })?
    }
}

#[cfg(feature = "measure")]
impl Picture {
    /// Reads the stamp from a copy of the picture in memory.
    pub fn stamp(&self) -> Option<crate::Stamp> {
        let (width, height) = (self.width(), self.height());
        if crate::Stamp::height(width) > height {
            return None;
        }
        self.gpu
            .read_staging(&self.texture, self.index, None, |base, stride| {
                crate::Stamp::read(width, |x, y| {
                    // SAFETY: the decoder's NV12 picture lies inside the
                    // texture, so `base` is valid for `height * stride` bytes
                    // of luma, one byte a pixel, and width <= stride. `read`
                    // asks for x < width and y = `Stamp::height(width) / 2`,
                    // which is below `height`: 0 when the band is empty, else
                    // inside the band, which the check above keeps within
                    // `height`.
                    unsafe { *base.add(y * stride + x) }
                })
            })?
    }
}

/// The build number of Windows, which `RtlGetVersion` tells as it is.
pub(crate) fn windows_build() -> u32 {
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: `version` lives for the call with its size filled in.
    // RtlGetVersion, unlike GetVersionEx, ignores the app's manifest.
    if unsafe { RtlGetVersion(&mut version) }.is_ok() {
        version.dwBuildNumber
    } else {
        0
    }
}

/// D3D11 video processor scaling + color-space conversion shared by render and encode.
pub(crate) struct Blitter {
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
}

impl Blitter {
    pub(crate) fn new(
        gpu: &Gpu,
        input: (u32, u32),
        output: (u32, u32),
        fps: u32,
        quality: bool,
    ) -> windows::core::Result<Self> {
        let rate = DXGI_RATIONAL {
            Numerator: fps,
            Denominator: 1,
        };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: input.0,
            InputHeight: input.1,
            OutputFrameRate: rate,
            OutputWidth: output.0,
            OutputHeight: output.1,
            Usage: if quality {
                D3D11_VIDEO_USAGE_OPTIMAL_QUALITY
            } else {
                D3D11_VIDEO_USAGE_OPTIMAL_SPEED
            },
        };
        let context = &gpu.video_context;
        // SAFETY: plain calls on the live device and the processor made here.
        unsafe {
            let enumerator = gpu.video.CreateVideoProcessorEnumerator(&desc)?;
            let processor = gpu.video.CreateVideoProcessor(&enumerator, 0)?;
            context.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            if quality {
                context.VideoProcessorSetOutputColorSpace1(
                    &processor,
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                );
                context.VideoProcessorSetOutputAlphaFillMode(
                    &processor,
                    D3D11_VIDEO_PROCESSOR_ALPHA_FILL_MODE_OPAQUE,
                    0,
                );
            } else {
                let black = D3D11_VIDEO_COLOR {
                    Anonymous: D3D11_VIDEO_COLOR_0 {
                        RGBA: D3D11_VIDEO_COLOR_RGBA {
                            R: 0.0,
                            G: 0.0,
                            B: 0.0,
                            A: 1.0,
                        },
                    },
                };
                context.VideoProcessorSetStreamColorSpace1(
                    &processor,
                    0,
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                );
                context.VideoProcessorSetOutputColorSpace1(
                    &processor,
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                );
                context.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);
            }
            Ok(Self {
                enumerator,
                processor,
            })
        }
    }

    pub(crate) fn blit(
        &self,
        gpu: &Gpu,
        input: (&ID3D11Texture2D, u32),
        output: (&ID3D11Texture2D, Option<u32>),
        src: (u32, u32),
        dst: (u32, u32),
        in_color: Option<DXGI_COLOR_SPACE_TYPE>,
    ) -> windows::core::Result<()> {
        let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: input.1,
                },
            },
        };
        let output_desc = match output.1 {
            None => D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            },
            Some(index) => D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2DArray: D3D11_TEX2D_ARRAY_VPOV {
                        MipSlice: 0,
                        FirstArraySlice: index,
                        ArraySize: 1,
                    },
                },
            },
        };
        let [left, top, right, bottom] = crate::letterbox::letterbox(src, dst);
        let fit = RECT {
            left,
            top,
            right,
            bottom,
        };
        let source = RECT {
            left: 0,
            top: 0,
            right: src.0 as i32,
            bottom: src.1 as i32,
        };
        let (video, context) = (&gpu.video, &gpu.video_context);
        let (mut input_view, mut output_view) = (None, None);
        // SAFETY: views reference live textures on `gpu` for this call, and
        // the stream's input view is dropped below.
        unsafe {
            video.CreateVideoProcessorInputView(
                input.0,
                &self.enumerator,
                &input_desc,
                Some(&mut input_view),
            )?;
            video.CreateVideoProcessorOutputView(
                output.0,
                &self.enumerator,
                &output_desc,
                Some(&mut output_view),
            )?;
            let output_view = made(output_view)?;
            if let Some(color) = in_color {
                context.VideoProcessorSetStreamColorSpace1(&self.processor, 0, color);
                context.VideoProcessorSetOutputTargetRect(&self.processor, true, Some(&fit));
            }
            context.VideoProcessorSetStreamSourceRect(&self.processor, 0, true, Some(&source));
            context.VideoProcessorSetStreamDestRect(&self.processor, 0, true, Some(&fit));
            let streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(input_view),
                ..Default::default()
            }];
            let drawn = context.VideoProcessorBlt(&self.processor, &output_view, 0, &streams);
            let [stream] = streams;
            drop(ManuallyDrop::into_inner(stream.pInputSurface));
            drawn
        }
    }
}

/// What a call that succeeded made.
pub(crate) fn made<T>(made: Option<T>) -> windows::core::Result<T> {
    made.ok_or_else(|| E_POINTER.into())
}
