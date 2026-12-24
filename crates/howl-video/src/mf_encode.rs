//! The Windows encoder: the GPU's hardware encoder, through Media
//! Foundation. It takes BGRA textures, which the GPU's video processor
//! turns into NV12 at the share's size, and gives Annex B or AV1 frames;
//! a keyframe comes only when asked for.
#![warn(clippy::undocumented_unsafe_blocks)]

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{E_NOTIMPL, E_POINTER};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D,
};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFDXGIBuffer,
    IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFShutdown, IMFTransform,
    IMFVideoSampleAllocatorEx, MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MEError,
    METransformHaveOutput, METransformNeedInput, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_AVG_BITRATE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX,
    MF_SA_D3D11_AWARE, MF_SA_D3D11_BINDFLAGS, MF_SA_D3D11_USAGE, MF_TRANSFORM_ASYNC,
    MF_TRANSFORM_ASYNC_UNLOCK, MFMediaType_Video, MFNominalRange_16_235,
    MFSampleExtension_CleanPoint, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_DATA_BUFFER_NO_SAMPLE,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoTransFunc_709,
    MFVideoTransferMatrix_BT709, eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_High,
    eAVEncH265VProfile_Main_420_8,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface};

use crate::framer::seal;
use crate::layers::Make;
use crate::mf::{Blitter, Gpu, gpu, kind, made};
use crate::output::Output;
use crate::rate::within;
use crate::wgc_rules::refused;
use crate::{Codec, Error, Frame};

/// Pictures the encoder may hold at once, and the last one kept for a
/// keyframe. A capture that gets ahead of it draws over that last one.
const PICTURES: u32 = 6;

/// The longest an encoder that ends waits for the frames of the pictures
/// it has: many times what they take, unless the GPU hangs.
const LAST_FRAMES: Duration = Duration::from_millis(500);

fn failed(e: windows::core::Error) -> Error {
    refused(e.code().0)
}

/// Encodes pictures until dropped. Each frame goes to the sink on a
/// thread of its own, in order.
pub(crate) struct Compressor {
    shared: Arc<Shared>,
    /// Waits for the encoder's events, until it shuts down.
    events: Option<JoinHandle<()>>,
}

/// What the caller's threads and the events' thread share.
struct Shared {
    gpu: Arc<Gpu>,
    transform: IMFTransform,
    codec_api: ICodecAPI,
    allocator: IMFVideoSampleAllocatorEx,
    size: (u32, u32),
    fps: u32,
    /// The most bitrate its pictures are given.
    most: u32,
    output: Output,
    /// Held through each call into the encoder, which takes one at a time.
    feed: Mutex<Feed>,
    /// Told when a frame of a picture in `feed.inside` comes out.
    out: Condvar,
}

// SAFETY: the device is multithread protected, and an asynchronous
// transform takes calls from any thread of the MTA, which `mf` keeps up;
// `feed` keeps them one at a time.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

#[derive(Default)]
struct Feed {
    /// Pictures the encoder asked for and has not had.
    wanted: u32,
    /// Pictures the encoder has, whose frames have not come out.
    inside: u32,
    /// The newest picture that the encoder has not had.
    pending: Option<IMFSample>,
    /// The last picture and its time, encoded again as a keyframe when one
    /// is asked for: a window that does not change gives no new picture.
    last: Option<(IMFSample, i64)>,
    /// The encoder has had `last`, and may still read it.
    last_given: bool,
    processor: Option<((u32, u32), Blitter)>,
}

impl Compressor {
    /// Starts the first of the GPU's encoders of `codec` that takes
    /// `width` x `height` pictures at `fps`, given at most `most` bits a
    /// second. It scales a picture of any size to fit.
    pub(crate) fn new(
        codec: Codec,
        (width, height): (u32, u32),
        fps: u32,
        most: u32,
        out: impl FnMut(Result<Frame, Error>) + Send + 'static,
    ) -> Result<Arc<Self>, Error> {
        let gpu = gpu().ok_or(Error::Unsupported)?;
        let mf = crate::mf::mf().ok_or(Error::Unsupported)?;
        let encoders = mf.transforms(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE,
            (MFVideoFormat_NV12, kind(codec).1),
            Some(&gpu),
        );
        let output = Output::new(codec, out);
        let mut refusal = Error::Unsupported;
        let mut started = None;
        for encoder in encoders {
            // SAFETY: a plain call on the system's activation object.
            let made = unsafe { encoder.ActivateObject::<IMFTransform>() }.and_then(|t| {
                match start(&gpu, &t, codec, (width, height), fps, most) {
                    Ok(api) => Ok((t, api)),
                    // An asynchronous encoder runs its own queue from the
                    // moment it is made, until it shuts down.
                    Err(e) => {
                        shut_down(&t);
                        Err(e)
                    }
                }
            });
            match made {
                Ok(made) => {
                    started = Some(made);
                    break;
                }
                Err(e) => refusal = failed(e),
            }
        }
        let (transform, codec_api) = started.ok_or(refusal)?;
        let allocator = pool(&gpu, (width, height), fps).map_err(failed);
        let allocator = match allocator {
            Ok(allocator) => allocator,
            Err(e) => {
                shut_down(&transform);
                return Err(e);
            }
        };
        let shared = Arc::new(Shared {
            gpu,
            transform,
            codec_api,
            allocator,
            size: (width, height),
            fps,
            most,
            output,
            feed: Mutex::default(),
            out: Condvar::new(),
        });
        let events = shared.clone();
        let events = std::thread::Builder::new()
            .name("howl-encoder".into())
            .spawn(move || events.run())
            .map_err(|_| Error::System(-1));
        match events {
            Ok(events) => Ok(Arc::new(Self {
                shared,
                events: Some(events),
            })),
            Err(e) => {
                shut_down(&shared.transform);
                Err(e)
            }
        }
    }

    /// Encodes the top left `width` x `height` pixels of `texture`, a
    /// BGRA texture on the shared device, taken at `time`, and keeps it.
    pub(crate) fn encode(
        &self,
        texture: &ID3D11Texture2D,
        width: u32,
        height: u32,
        time: Duration,
    ) {
        let s = &self.shared;
        let mut feed = s.feed();
        if let Some(picture) = feed.keep(s, texture, (width, height), time) {
            feed.pending = Some(picture);
            s.give(&mut feed);
        }
    }

    /// Keeps a new picture without encoding it, for `again`. The capture
    /// reuses its texture, so the picture is drawn at this layer's size
    /// now.
    pub(crate) fn keep(&self, texture: &ID3D11Texture2D, width: u32, height: u32, time: Duration) {
        let s = &self.shared;
        s.feed().keep(s, texture, (width, height), time);
    }

    /// Makes a keyframe of the last picture at once: a window that does
    /// not change gives no new picture to make it from.
    pub(crate) fn keyframe(&self) {
        let s = &self.shared;
        s.output
            .force_key
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.again();
    }

    /// Encodes the last picture, one only kept or once more.
    fn again(&self) {
        let s = &self.shared;
        let mut feed = s.feed();
        let Some((picture, time)) = feed.last.as_mut() else {
            return;
        };
        // Each picture's time must pass the one before. A capture gives
        // its next picture a frame later, far more than 1 ms.
        *time += 10_000;
        // SAFETY: a plain call; an encoder that took the picture before
        // read its time then, long ago.
        if unsafe { picture.SetSampleTime(*time) }.is_ok() {
            feed.pending = Some(picture.clone());
            s.give(&mut feed);
        }
    }

    /// Encodes the next frames at `bps`, at most what the picture's size
    /// is given. A rate the encoder does not take leaves the one before.
    pub(crate) fn bitrate(&self, bps: u32) {
        let s = &self.shared;
        let rate = within(bps, s.most);
        // Held like each other call into the encoder.
        let _feed = s.feed();
        let _ = set(
            &s.codec_api,
            &CODECAPI_AVEncCommonMeanBitRate,
            rate.into(),
            false,
        );
    }

    /// No frame reaches the sink from now on.
    pub(crate) fn close(&self) {
        self.shared.output.sink.close();
    }
}

impl Drop for Compressor {
    fn drop(&mut self) {
        self.close();
        let s = &self.shared;
        // A shutdown with a picture inside goes wrong. NVIDIA's encoders
        // finish each picture in a callback that holds no reference to the
        // encoder: one that runs then uses an encoder that is gone. AMD's
        // can wait for each other for good.
        let mut feed = s.feed();
        feed.pending = None;
        let (feed, _) = (s.out)
            .wait_timeout_while(feed, LAST_FRAMES, |feed| feed.inside > 0)
            .unwrap_or_else(PoisonError::into_inner);
        if feed.inside > 0 {
            // The encoder failed, the GPU hangs, or an encoder gave fewer
            // frames than it took pictures: it stays as it is.
            std::mem::forget(s.clone());
            return;
        }
        drop(feed);
        // Its events end with the shutdown, and so does their thread.
        shut_down(&s.transform);
        if let Some(events) = self.events.take() {
            let _ = events.join();
        }
    }
}

fn shut_down(transform: &IMFTransform) {
    // SAFETY: plain calls; an asynchronous transform shuts down its
    // event queue, which wakes the thread that waits on it.
    unsafe {
        if let Ok(shutdown) = transform.cast::<IMFShutdown>() {
            let _ = shutdown.Shutdown();
        }
    }
}

impl Shared {
    fn feed(&self) -> MutexGuard<'_, Feed> {
        crate::lock(&self.feed)
    }

    /// Gives the encoder the pending picture, if it asked for one.
    fn give(&self, feed: &mut Feed) {
        if feed.wanted == 0 {
            return;
        }
        let Some(picture) = feed.pending.take() else {
            return;
        };
        feed.last_given |= (feed.last.as_ref()).is_some_and(|(last, _)| *last == picture);
        let forced = self.output.take_key();
        // SAFETY: plain calls on the live encoder, one at a time under
        // `feed`; the value lives for the call.
        let given = unsafe {
            let key = VARIANT::from(1u32);
            let keyed = match forced {
                true => self
                    .codec_api
                    .SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &key),
                false => Ok(()),
            };
            keyed.and_then(|()| self.transform.ProcessInput(0, &picture, 0))
        };
        match given {
            Ok(()) => {
                feed.wanted -= 1;
                feed.inside += 1;
            }
            Err(e) => self.output.lost(e.code().0, forced),
        }
    }

    /// Answers the encoder's events until it shuts down.
    fn run(&self) {
        let Ok(events) = self.transform.cast::<IMFMediaEventGenerator>() else {
            return self.output.sink.fail(Error::Unsupported);
        };
        loop {
            // SAFETY: a plain call, which waits for the next event.
            let event = unsafe { events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) };
            let Ok(event) = event else { return };
            // SAFETY: plain reads of the event.
            let (kind, status) = unsafe { (event.GetType(), event.GetStatus()) };
            match kind.map(|k| k as i32) {
                Ok(k) if k == METransformNeedInput.0 => {
                    let mut feed = self.feed();
                    feed.wanted += 1;
                    self.give(&mut feed);
                }
                Ok(k) if k == METransformHaveOutput.0 => {
                    // Taken under the lock, and given to the sink after it,
                    // in order, as this thread alone gives frames.
                    let frame = self.take();
                    if let Some(frame) = frame {
                        // A panic must not end the thread the events need.
                        let _ = catch_unwind(AssertUnwindSafe(|| self.output.send(frame)));
                    }
                }
                Ok(k) if k == MEError.0 => {
                    let code = status.map_or(-1, |s| s.0);
                    return self.output.sink.fail(Error::System(code));
                }
                _ => {}
            }
        }
    }

    /// Takes a frame the encoder has.
    fn take(&self) -> Option<Frame> {
        let mut feed = self.feed();
        let result = self.process_output(&mut feed);
        match result {
            Ok(frame) => frame,
            Err(e) => {
                self.output.lost(e.code().0, false);
                None
            }
        }
    }

    fn process_output(&self, feed: &mut Feed) -> windows::core::Result<Option<Frame>> {
        let t = &self.transform;
        // SAFETY: plain calls on the live encoder; a sample this side
        // gives, or the one the encoder gives, comes back with a
        // reference this side takes below.
        unsafe {
            let info = t.GetOutputStreamInfo(0)?;
            let provides =
                MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0;
            let ours = match info.dwFlags & provides as u32 {
                0 => {
                    let mf = crate::mf::mf().ok_or(E_NOTIMPL)?;
                    Some(mf.sample_of(&vec![0; info.cbSize as usize], 0)?)
                }
                _ => None,
            };
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                pSample: ManuallyDrop::new(ours),
                ..Default::default()
            }];
            let mut status = 0;
            let result = t.ProcessOutput(0, &mut buffers, &mut status);
            let [buffer] = buffers;
            drop(ManuallyDrop::into_inner(buffer.pEvents));
            let sample = ManuallyDrop::into_inner(buffer.pSample);
            if let Err(e) = result {
                if e.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                    // The picture's frame comes after it.
                    t.SetOutputType(0, &t.GetOutputAvailableType(0, 0)?, 0)?;
                    return Ok(None);
                }
                // Its picture may still be inside, so it stays counted:
                // the end then waits in vain, but never shuts down an
                // encoder at work.
                return Err(e);
            }
            // An output may bring events alone, before the picture's frame.
            let empty = MFT_OUTPUT_DATA_BUFFER_NO_SAMPLE.0 as u32;
            let Some(sample) = sample.filter(|_| buffer.dwStatus & empty != empty) else {
                return Ok(None);
            };
            feed.inside = feed.inside.saturating_sub(1);
            self.out.notify_all();
            Ok(frame_of(self.output.codec, &sample, || {
                sequence_header(&t.GetOutputCurrentType(0).ok()?)
            }))
        }
    }
}

/// Sets up `transform`, one of the GPU's encoders, for `codec` at `size`,
/// and starts it streaming.
fn start(
    gpu: &Gpu,
    transform: &IMFTransform,
    codec: Codec,
    (width, height): (u32, u32),
    fps: u32,
    rate: u32,
) -> windows::core::Result<ICodecAPI> {
    // SAFETY: plain calls on an encoder this side owns, in the order Media
    // Foundation's hardware encoders are set up: unlocked, the device, the
    // settings, the output, the input, then streaming.
    unsafe {
        let attributes = transform.GetAttributes()?;
        if attributes.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 0
            || attributes.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0
        {
            return Err(E_NOTIMPL.into());
        }
        attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, gpu.manager.as_raw() as usize)?;
        let api: ICodecAPI = transform.cast()?;
        // Each picture out as soon as it is in.
        set(&api, &CODECAPI_AVLowLatencyMode, true.into(), true)?;
        // No B-frames: each frame decodes as it arrives. NVIDIA's encoders
        // have no such setting and make none in low latency mode.
        set(
            &api,
            &CODECAPI_AVEncMPVDefaultBPictureCount,
            0u32.into(),
            false,
        )?;
        // Keyframes come when a watcher asks, not on a period.
        set(&api, &CODECAPI_AVEncMPVGOPSize, u32::MAX.into(), true)?;
        let cbr = eAVEncCommonRateControlMode_CBR.0 as u32;
        set(
            &api,
            &CODECAPI_AVEncCommonRateControlMode,
            cbr.into(),
            false,
        )?;
        set(&api, &CODECAPI_AVEncCommonMeanBitRate, rate.into(), false)?;
        let mf = crate::mf::mf().ok_or(E_NOTIMPL)?;
        let output = mf.media_type()?;
        output.SetGUID(&MF_MT_SUBTYPE, &kind(codec).1)?;
        output.SetUINT32(&MF_MT_AVG_BITRATE, rate)?;
        match codec {
            Codec::H264 => {
                output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?
            }
            Codec::H265 => {
                output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH265VProfile_Main_420_8.0 as u32)?
            }
            Codec::Av1 => {}
        }
        let input = mf.media_type()?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        for kind in [&output, &input] {
            describe(kind, (width, height), fps)?;
        }
        transform.SetOutputType(0, &output, 0)?;
        transform.SetInputType(0, &input, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(api)
    }
}

/// Sets `api` to `value`. One the encoder has not is left out, unless the
/// share relies on it.
fn set(api: &ICodecAPI, key: &GUID, value: VARIANT, needed: bool) -> windows::core::Result<()> {
    // SAFETY: plain calls; the value lives for the call.
    unsafe {
        match api.IsSupported(key) {
            Ok(()) => api.SetValue(key, &value),
            Err(e) if needed => Err(e),
            Err(_) => Ok(()),
        }
    }
}

/// What the input and output of an encoder share: the size, the rate,
/// whole frames, and HD video's colors, which the converter makes.
fn describe(
    kind: &IMFMediaType,
    (width, height): (u32, u32),
    fps: u32,
) -> windows::core::Result<()> {
    // SAFETY: plain calls on a type this side made.
    unsafe {
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetUINT64(
            &MF_MT_FRAME_SIZE,
            u64::from(width) << 32 | u64::from(height),
        )?;
        kind.SetUINT64(&MF_MT_FRAME_RATE, u64::from(fps) << 32 | 1)?;
        kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        kind.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        kind.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        kind.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        kind.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)
    }
}

/// A pool of NV12 textures at the share's size, which the video
/// processor draws into and the encoder reads.
fn pool(
    gpu: &Gpu,
    (width, height): (u32, u32),
    fps: u32,
) -> windows::core::Result<IMFVideoSampleAllocatorEx> {
    let mf = crate::mf::mf().ok_or(E_NOTIMPL)?;
    let allocator = mf.sample_allocator()?;
    let attributes = mf.attributes()?;
    let kind = mf.media_type()?;
    // SAFETY: plain calls on objects this side made.
    unsafe {
        attributes.SetUINT32(&MF_SA_D3D11_BINDFLAGS, D3D11_BIND_RENDER_TARGET.0 as u32)?;
        attributes.SetUINT32(&MF_SA_D3D11_USAGE, D3D11_USAGE_DEFAULT.0 as u32)?;
        kind.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        describe(&kind, (width, height), fps)?;
        allocator.SetDirectXManager(&gpu.manager)?;
        allocator.InitializeSampleAllocatorEx(2, PICTURES, &attributes, &kind)?;
    }
    Ok(allocator)
}

impl Feed {
    /// Makes the picture of `texture`'s top left `content` pixels from
    /// `time` the last one, and returns it; `None` when it is lost.
    fn keep(
        &mut self,
        s: &Shared,
        texture: &ID3D11Texture2D,
        content: (u32, u32),
        time: Duration,
    ) -> Option<IMFSample> {
        let picture = match self.convert(s, texture, content) {
            Ok(Some(picture)) => picture,
            // The encoder has every picture: it is behind, and this one is
            // dropped.
            Ok(None) => return None,
            Err(e) => {
                s.output.lost(e.code().0, false);
                return None;
            }
        };
        let time = (time.as_nanos() / 100) as i64;
        // SAFETY: a plain call on a sample the encoder has not had.
        if let Err(e) = unsafe { picture.SetSampleTime(time) } {
            s.output.lost(e.code().0, false);
            return None;
        }
        self.last = Some((picture.clone(), time));
        self.last_given = false;
        Some(picture)
    }

    /// The picture of `texture`'s top left `content` pixels, in a texture
    /// of the pool: scaled to fit the share's size with its shape kept, on
    /// black. An encoder that is behind leaves the pool empty: the picture
    /// then goes over the last one, which is older. `None` when the encoder
    /// has that too.
    fn convert(
        &mut self,
        s: &Shared,
        texture: &ID3D11Texture2D,
        content: (u32, u32),
    ) -> windows::core::Result<Option<IMFSample>> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` lives for the call.
        unsafe { texture.GetDesc(&mut desc) };
        let input = (desc.Width, desc.Height);
        if self.processor.as_ref().is_none_or(|(p, _)| *p != input) {
            self.processor = Some((input, Blitter::new(&s.gpu, input, s.size, s.fps, false)?));
        }
        let (_, blitter) = self.processor.as_ref().ok_or(E_POINTER)?;
        // The last one is drawn over rather than let go: the pool may take
        // back a sample later than its release.
        let unread = (self.last.as_ref()).filter(|_| !self.last_given);
        // SAFETY: a plain call; an empty pool fails it.
        let picture = unsafe { s.allocator.AllocateSample() }.ok();
        let Some(picture) = picture.or_else(|| unread.map(|(last, _)| last.clone())) else {
            return Ok(None);
        };
        let (into, index) = target(&picture)?;
        let mut into_desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `into_desc` lives for the call.
        unsafe { into.GetDesc(&mut into_desc) };
        let src = (content.0.min(input.0), content.1.min(input.1));
        blitter.blit(
            &s.gpu,
            (texture, 0),
            (&into, (into_desc.ArraySize != 1).then_some(index)),
            src,
            s.size,
            None,
        )?;
        Ok(Some(picture))
    }
}

/// The texture, and its slice, that a sample of the pool holds.
fn target(picture: &IMFSample) -> windows::core::Result<(ID3D11Texture2D, u32)> {
    let mut texture: Option<ID3D11Texture2D> = None;
    // SAFETY: plain calls on the pool's sample; the out pointer lives for
    // the call.
    unsafe {
        let buffer: IMFDXGIBuffer = picture.GetBufferByIndex(0)?.cast()?;
        buffer.GetResource(
            &ID3D11Texture2D::IID,
            (&raw mut texture).cast::<*mut c_void>(),
        )?;
        Ok((made(texture)?, buffer.GetSubresourceIndex()?))
    }
}

/// The compressors of a share's layers, which its source feeds.
pub(crate) struct Layers(crate::layers::Layers<Arc<Compressor>>);

impl Layers {
    /// A compressor for each layer of a `source` picture in `layout`.
    pub(crate) fn new(
        source: (u32, u32),
        codec: Codec,
        layout: &crate::Layout,
        out: impl FnMut(Result<crate::Encoded, Error>) + Send + 'static,
    ) -> Result<Arc<Self>, Error> {
        let make = |make: Make, out| Compressor::new(codec, make.size, make.fps, make.most, out);
        let again = |c: &Arc<Compressor>| c.again();
        let layers = crate::layers::Layers::new(source, codec, layout, out, make, again)?;
        Ok(Arc::new(Self(layers)))
    }

    /// Encodes the top left `width` x `height` pixels of `texture` in each
    /// layer, or only keeps them there, as `layers::Layers::picture` says.
    pub(crate) fn encode(
        &self,
        texture: &ID3D11Texture2D,
        width: u32,
        height: u32,
        time: Duration,
    ) {
        self.0.picture(Some(time), |c, on| {
            if on {
                c.encode(texture, width, height, time);
            } else {
                c.keep(texture, width, height, time);
            }
        });
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn keyframe(&self, layer: u8) {
        if let Some(c) = self.0.get(layer) {
            c.keyframe();
        }
    }

    pub(crate) fn bitrate(&self, layer: u8, bps: u32) {
        if let Some(c) = self.0.get(layer) {
            c.bitrate(bps);
        }
    }

    pub(crate) fn pause(&self, layer: u8, paused: bool) {
        self.0.pause(layer, paused);
    }

    pub(crate) fn fail(&self, error: Error) {
        self.0.fail(error);
    }

    pub(crate) fn close(&self) {
        self.0.close();
    }
}

/// The frame in an encoded sample. A keyframe that does not carry its
/// parameter sets or sequence header gets the output type's.
fn frame_of(
    codec: Codec,
    sample: &IMFSample,
    header: impl FnOnce() -> Option<Vec<u8>>,
) -> Option<Frame> {
    // SAFETY: plain calls on the encoder's sample; its bytes are read only
    // while locked, within its length.
    let (data, keyframe) = unsafe {
        let buffer = sample.ConvertToContiguousBuffer().ok()?;
        let (mut at, mut len) = (std::ptr::null_mut(), 0);
        buffer.Lock(&mut at, None, Some(&mut len)).ok()?;
        let data = (!at.is_null()).then(|| std::slice::from_raw_parts(at, len as usize).to_vec());
        let _ = buffer.Unlock();
        let keyframe = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
        (data?, keyframe)
    };
    Some(seal(codec, keyframe, data, header))
}

/// The parameter sets or sequence header an output type carries.
fn sequence_header(kind: &IMFMediaType) -> Option<Vec<u8>> {
    // SAFETY: plain reads of the type; the blob is read within its size.
    unsafe {
        let size = kind.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).ok()?;
        let mut blob = vec![0; size as usize];
        kind.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None)
            .ok()?;
        Some(blob)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::time::Instant;

    use windows::Win32::Graphics::Direct3D11::D3D11_BIND_SHADER_RESOURCE;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

    use super::*;

    const SIZE: (u32, u32) = (1280, 720);

    fn texture(gpu: &Gpu) -> ID3D11Texture2D {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: SIZE.0,
            Height: SIZE.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            ..Default::default()
        };
        let mut texture = None;
        // SAFETY: the out pointer lives for the call.
        unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut texture)) }.unwrap();
        texture.unwrap()
    }

    /// A pool with no picture left, as when the GPU is behind: the newest
    /// picture still goes out, over the one that waits.
    #[test]
    fn a_picture_that_finds_the_pool_empty_takes_the_place_of_the_last() {
        let Some(gpu) = gpu() else {
            eprintln!("skipped: no GPU here");
            return;
        };
        let texture = texture(&gpu);
        let (tx, frames) = channel();
        let c = Compressor::new(Codec::H264, SIZE, 60, 8_000_000, move |f| {
            let _ = tx.send(f.is_ok());
        })
        .expect("this PC encodes it");
        c.keep(&texture, SIZE.0, SIZE.1, Duration::ZERO);
        // SAFETY: a plain call; an empty pool fails it.
        let rest: Vec<_> =
            std::iter::from_fn(|| unsafe { c.shared.allocator.AllocateSample() }.ok()).collect();
        c.encode(&texture, SIZE.0, SIZE.1, Duration::from_millis(16));
        assert_eq!(frames.recv_timeout(Duration::from_secs(5)), Ok(true));
        // The encoder has the last one now, so there is none to draw over.
        c.encode(&texture, SIZE.0, SIZE.1, Duration::from_millis(32));
        assert!(frames.recv_timeout(Duration::from_millis(200)).is_err());
        drop(rest);
    }

    /// An encoder that ends too early takes the whole program down, so a
    /// failure here is a crash. The moment that does it is a fraction of
    /// a millisecond while a picture is encoded, so the end sweeps over
    /// the time one takes.
    #[test]
    fn an_encoder_ends_at_any_moment_after_a_picture() {
        let Some(gpu) = gpu() else {
            eprintln!("skipped: no GPU here");
            return;
        };
        let texture = texture(&gpu);
        for n in 0..200 {
            let (tx, frames) = channel();
            let c = Compressor::new(Codec::H264, SIZE, 60, 8_000_000, move |f| {
                let _ = tx.send(f.is_ok());
            })
            .expect("this PC encodes it");
            let encode = |n: u64| c.encode(&texture, SIZE.0, SIZE.1, Duration::from_millis(16 * n));
            let mut took = Duration::ZERO;
            for n in 0..3 {
                let given = Instant::now();
                encode(n);
                assert_eq!(frames.recv_timeout(Duration::from_secs(5)), Ok(true));
                took = given.elapsed();
            }
            encode(3);
            let end = Instant::now() + took * (n % 50) / 50;
            while Instant::now() < end {
                std::hint::spin_loop();
            }
            let ending = Instant::now();
            drop(c);
            let took = ending.elapsed();
            assert!(took < Duration::from_millis(250), "at once: {took:?}");
        }
    }
}
