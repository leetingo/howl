//! The hardware H.264 and H.265 encoder. It takes pictures in IOSurfaces
//! and gives Annex B frames; a keyframe comes only when asked for.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{NonNull, null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, Type as _,
};
use objc2_core_media::{
    CMFormatDescription, CMSampleBuffer, CMTime, CMVideoCodecType,
    CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex, kCMSampleAttachmentKey_NotSync,
    kCMTimeInvalid, kCMVideoCodecType_H264, kCMVideoCodecType_HEVC,
};
use objc2_core_video::{
    CVPixelBuffer, kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey,
};
use objc2_video_toolbox::{
    VTCompressionSession, VTCopyVideoEncoderList, VTEncodeInfoFlags, VTSessionSetProperty,
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate,
    kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_ProfileLevel, kVTCompressionPropertyKey_RealTime,
    kVTEncodeFrameOptionKey_ForceKeyFrame, kVTProfileLevel_H264_High_AutoLevel,
    kVTProfileLevel_HEVC_Main_AutoLevel, kVTVideoEncoderList_CodecType,
    kVTVideoEncoderList_IsHardwareAccelerated,
    kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
};

use crate::buffer::{NV12, dict, key, num, yes};
use crate::layers::Make;
use crate::output::Output;
use crate::rate::within;
use crate::{Codec, Error, Frame, annexb};

fn codec_type(codec: Codec) -> Option<CMVideoCodecType> {
    match codec {
        Codec::H264 => Some(kCMVideoCodecType_H264),
        Codec::H265 => Some(kCMVideoCodecType_HEVC),
        // No Apple device encodes AV1 in hardware.
        Codec::Av1 => None,
    }
}

/// Whether this device has a hardware encoder of `codec`, from the
/// system's list where it tells. The first session a process starts keeps
/// VideoToolbox's encoder service up, 7-12 MiB, and 5-7 MiB in the
/// process, until the process ends. So only a share starts one, or this
/// where the list cannot tell.
pub fn has_encoder(codec: Codec) -> bool {
    let Some(kind) = codec_type(codec) else {
        return false;
    };
    let mut list = null();
    // SAFETY: the out pointer lives for the call.
    let status = unsafe { VTCopyVideoEncoderList(None, NonNull::from(&mut list)) };
    // SAFETY: a list that came is retained, and each entry is a
    // dictionary with CFString keys.
    let list: Option<CFRetained<CFArray<CFDictionary<CFString, CFType>>>> =
        NonNull::new(list.cast_mut())
            .filter(|_| status == 0)
            .map(|list| unsafe { CFRetained::from_raw(list.cast()) });
    listed(list.as_deref(), kind).unwrap_or_else(|| encodes(codec))
}

/// Whether `list`, the system's encoders, has a hardware encoder of
/// `kind`; `None` where it cannot tell: no list came, or an encoder of
/// `kind` lacks the optional hardware key.
fn listed(
    list: Option<&CFArray<CFDictionary<CFString, CFType>>>,
    kind: CMVideoCodecType,
) -> Option<bool> {
    let mut unstated = false;
    for encoder in list?.iter() {
        let field = |name| encoder.get(name);
        let is_kind = field(key!(kVTVideoEncoderList_CodecType))
            .and_then(|v| v.downcast::<CFNumber>().ok())
            .and_then(|n| n.as_i32())
            .is_some_and(|n| n as u32 == kind);
        if !is_kind {
            continue;
        }
        match field(key!(kVTVideoEncoderList_IsHardwareAccelerated))
            .and_then(|v| v.downcast::<CFBoolean>().ok())
        {
            Some(hardware) if hardware.as_bool() => return Some(true),
            Some(_) => {}
            None => unstated = true,
        }
    }
    (!unstated).then_some(false)
}

/// Whether this device encodes `codec` in hardware, learned by starting
/// a session of each codec. A share never falls back to a software
/// encoder.
pub fn encodes(codec: Codec) -> bool {
    static FOUND: Found = Found::new();
    let found = FOUND.get(|| {
        [Codec::H264, Codec::H265, Codec::Av1].map(|c| {
            let probe = Output::new(c, |_| {});
            // SAFETY: the probe session encodes nothing, so no callback
            // runs after it ends.
            new_session(c, 640, 360, 30, 1_000_000, &probe)
                .map(|session| unsafe { session.invalidate() })
                .is_ok()
        })
    });
    found[codec as usize]
}

/// What a probe found of each codec, kept once it found one. One that
/// found none may have met the hardware busy for a moment, so the next
/// share probes again.
struct Found(Mutex<Option<[bool; 3]>>);

impl Found {
    const fn new() -> Self {
        Self(Mutex::new(None))
    }

    /// What was found, or what `probe` finds: one probe at a time.
    fn get(&self, probe: impl FnOnce() -> [bool; 3]) -> [bool; 3] {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(found) = *kept {
            return found;
        }
        let found = probe();
        if found.contains(&true) {
            *kept = Some(found);
        }
        found
    }
}

/// kVTInvalidSessionErr: the system ended the session, as it may when the
/// app goes to the background, and it takes no frame again.
const ENDED: i32 = -12903;

pub(crate) struct Compressor {
    /// Changed under the `last` lock alone.
    session: Mutex<CFRetained<VTCompressionSession>>,
    codec: Codec,
    size: (u32, u32),
    fps: u32,
    /// The bitrate last set, for a session that takes an ended one's
    /// place.
    bps: AtomicU32,
    /// The last picture and its time, encoded again as a keyframe when one
    /// is asked for: a window that does not change gives no new picture.
    /// Held while a frame goes in, as the session takes one at a time.
    last: Mutex<Option<(CFRetained<CVPixelBuffer>, CMTime)>>,
    /// The callback's context: it lives past the session, which `Drop`
    /// ends first.
    output: Arc<Output>,
    /// The bitrate the picture's size and rate are given: a share is
    /// never sent faster.
    most: u32,
}

// SAFETY: VideoToolbox takes frames from any thread, one at a time, which
// each capture keeps to.
unsafe impl Send for Compressor {}
unsafe impl Sync for Compressor {}

impl Compressor {
    /// Pictures of any size, scaled to `width` x `height`, at `fps` and
    /// at most `most` bits per second. Each frame goes to `out` on a
    /// thread of the system's, in order.
    pub(crate) fn new(
        codec: Codec,
        (width, height): (u32, u32),
        fps: u32,
        most: u32,
        out: impl FnMut(Result<Frame, Error>) + Send + 'static,
    ) -> Result<Arc<Self>, Error> {
        let output = Arc::new(Output::new(codec, out));
        let session = new_session(codec, width, height, fps, most, &output)?;
        Ok(Arc::new(Self {
            session: Mutex::new(session),
            codec,
            size: (width, height),
            fps,
            bps: AtomicU32::new(most),
            last: Mutex::new(None),
            output,
            most,
        }))
    }

    /// A compressor for each layer of a `source` picture in `layout`.
    pub(crate) fn layers(
        source: (u32, u32),
        codec: Codec,
        layout: &crate::Layout,
        out: impl FnMut(Result<crate::Encoded, Error>) + Send + 'static,
    ) -> Result<Arc<Layers>, Error> {
        let make = |make: Make, out| Self::new(codec, make.size, make.fps, make.most, out);
        let again = |c: &Arc<Self>| c.again();
        let layers = crate::layers::Layers::new(source, codec, layout, out, make, again)?;
        Ok(Arc::new(Layers(layers)))
    }

    /// Encodes the next frames at `bps`, at most what the picture's size
    /// and rate are given.
    pub(crate) fn bitrate(&self, bps: u32) -> Result<(), Error> {
        let bps = within(bps, self.most);
        let session = crate::lock(&self.session);
        self.bps.store(bps, Ordering::Relaxed);
        set_rate(&session, bps)
    }

    /// Puts a new session in the place of one that the system ended.
    fn renew(&self) -> Result<(), Error> {
        let (width, height) = self.size;
        let new = new_session(self.codec, width, height, self.fps, self.most, &self.output)?;
        let mut session = crate::lock(&self.session);
        // As in `bitrate`, a rate it does not take leaves its own.
        let _ = set_rate(&new, self.bps.load(Ordering::Relaxed));
        let old = std::mem::replace(&mut *session, new);
        drop(session);
        // SAFETY: after this returns no callback of the old one runs.
        unsafe { old.invalidate() };
        Ok(())
    }

    /// Makes a keyframe of the last picture at once: a window that does
    /// not change gives no new picture to make it from.
    pub(crate) fn keyframe(&self) {
        self.output.force_key.store(true, Ordering::Relaxed);
        self.again();
    }

    /// Encodes the last picture, one only kept or once more.
    fn again(&self) {
        let mut last = self.last();
        if let Some((image, pts)) = last.as_mut() {
            // Each frame's time must pass the one before. A source gives
            // its next picture a frame period later, far more than 1 ms.
            // SAFETY: plain values.
            *pts = unsafe { pts.add(CMTime::new(1, 1000)) };
            self.compress(image, *pts);
        }
    }

    /// Encodes a new picture, and keeps it.
    pub(crate) fn encode(&self, image: &CVPixelBuffer, pts: CMTime) {
        let mut last = self.last();
        *last = Some((image.retain(), pts));
        self.compress(image, pts);
    }

    /// Keeps a new picture without encoding it, for `again`.
    fn keep(&self, image: &CVPixelBuffer, pts: CMTime) {
        *self.last() = Some((image.retain(), pts));
    }

    fn last(&self) -> MutexGuard<'_, Option<(CFRetained<CVPixelBuffer>, CMTime)>> {
        crate::lock(&self.last)
    }

    /// Takes one frame in, under the `last` lock.
    fn compress(&self, image: &CVPixelBuffer, pts: CMTime) {
        let forced = self.output.take_key();
        let mut status = self.submit(image, pts, forced);
        // A new session's first frame is a keyframe, which a watcher can
        // go on from.
        if status == ENDED {
            status = match self.renew() {
                Ok(()) => self.submit(image, pts, true),
                Err(Error::System(status)) => status,
                Err(_) => ENDED,
            };
        }
        if status != 0 {
            self.output.lost(status, forced);
        }
    }

    fn submit(&self, image: &CVPixelBuffer, pts: CMTime, forced: bool) -> i32 {
        let key = forced.then(|| dict(&[(key!(kVTEncodeFrameOptionKey_ForceKeyFrame), yes())]));
        // The callback learns from its frame's refcon whether it was to be
        // a keyframe.
        let refcon = if forced {
            NonNull::<c_void>::dangling().as_ptr()
        } else {
            null_mut()
        };
        let session = crate::lock(&self.session).clone();
        // SAFETY: the session and image are alive, and VideoToolbox takes
        // the properties as a CFDictionary of CF values.
        unsafe {
            session.encode_frame(
                image,
                pts,
                kCMTimeInvalid,
                key.as_deref().map(|d| d.as_opaque()),
                refcon,
                null_mut(),
            )
        }
    }

    /// Where test pictures come from.
    #[cfg(feature = "measure")]
    pub(crate) fn pool(&self) -> Option<CFRetained<objc2_core_video::CVPixelBufferPool>> {
        // SAFETY: the session is alive.
        unsafe { crate::lock(&self.session).pixel_buffer_pool() }
    }
}

impl Drop for Compressor {
    fn drop(&mut self) {
        // SAFETY: after these return no callback runs, so the output may
        // go.
        unsafe {
            let session = crate::lock(&self.session);
            session.complete_frames(kCMTimeInvalid);
            session.invalidate();
        }
    }
}

fn new_session(
    codec: Codec,
    width: u32,
    height: u32,
    fps: u32,
    most: u32,
    output: &Output,
) -> Result<CFRetained<VTCompressionSession>, Error> {
    let kind = codec_type(codec).ok_or(Error::Unsupported)?;
    let spec = dict(&[
        (
            key!(kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder),
            yes(),
        ),
        // Without it a keyframe is some 3 times larger and takes some
        // 2.5 times longer to encode and decode.
        (
            key!(kVTVideoEncoderSpecification_EnableLowLatencyRateControl),
            yes(),
        ),
    ]);
    let mut session = null_mut();
    // SAFETY: the dictionaries are CF dictionaries of CF values, and the
    // output outlives the session.
    let status = unsafe {
        VTCompressionSession::create(
            None,
            width as i32,
            height as i32,
            kind,
            Some(spec.as_opaque()),
            Some(pixel_attributes(width, height, NV12).as_opaque()),
            None,
            Some(on_encoded),
            (output as *const Output).cast_mut().cast(),
            NonNull::from(&mut session),
        )
    };
    let session = NonNull::new(session)
        .filter(|_| status == 0)
        .ok_or(match status {
            // kVTCouldNotFindVideoEncoderErr
            -12908 => Error::Unsupported,
            other => Error::System(other),
        })?;
    // SAFETY: create returned it retained.
    let session = unsafe { CFRetained::from_raw(session) };
    let set = configure(&session, codec, fps, most);
    if set.is_err() {
        // SAFETY: it encoded nothing, so no callback runs after it ends.
        unsafe { session.invalidate() };
    }
    set.map(|()| session)
}

/// Sets each property the share relies on, and fails if one does not take.
fn configure(
    session: &VTCompressionSession,
    codec: Codec,
    fps: u32,
    most: u32,
) -> Result<(), Error> {
    let profile = match codec {
        Codec::H265 => key!(kVTProfileLevel_HEVC_Main_AutoLevel),
        _ => key!(kVTProfileLevel_H264_High_AutoLevel),
    };
    let numbers = [
        (key!(kVTCompressionPropertyKey_AverageBitRate), most as i32),
        (
            key!(kVTCompressionPropertyKey_ExpectedFrameRate),
            fps as i32,
        ),
        // Keyframes come when a watcher asks, not on a period.
        (key!(kVTCompressionPropertyKey_MaxKeyFrameInterval), 1 << 30),
    ];
    let numbers = numbers.map(|(key, n)| (key, num(n)));
    let mut properties: Vec<(&CFString, &CFType)> = vec![
        (key!(kVTCompressionPropertyKey_RealTime), yes()),
        // No B-frames: each frame decodes as it arrives.
        (
            key!(kVTCompressionPropertyKey_AllowFrameReordering),
            CFBoolean::new(false).as_ref(),
        ),
        (
            key!(kVTCompressionPropertyKey_ProfileLevel),
            profile.as_ref(),
        ),
    ];
    properties.extend(numbers.iter().map(|(key, n)| (*key, n.as_ref())));
    set_each(session, &properties)?;
    // SAFETY: the session is alive.
    match unsafe { session.prepare_to_encode_frames() } {
        0 => Ok(()),
        status => Err(Error::System(status)),
    }
}

fn set_rate(session: &VTCompressionSession, bps: u32) -> Result<(), Error> {
    let rate = num(bps as i32);
    let key = key!(kVTCompressionPropertyKey_AverageBitRate);
    set_each(session, &[(key, rate.as_ref())])
}

fn set_each(
    session: &VTCompressionSession,
    properties: &[(&CFString, &CFType)],
) -> Result<(), Error> {
    for (key, value) in properties {
        // SAFETY: the session is alive, and each value is a CF value.
        match unsafe { VTSessionSetProperty(session, key, Some(value)) } {
            0 => {}
            status => return Err(Error::System(status)),
        }
    }
    Ok(())
}

unsafe extern "C-unwind" fn on_encoded(
    refcon: *mut c_void,
    frame: *mut c_void,
    status: i32,
    _flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    // SAFETY: the refcon is the session's output, alive while it runs.
    let output = unsafe { &*refcon.cast::<Output>() };
    let Some(sample) = NonNull::new(sample).filter(|_| status == 0) else {
        output.lost(status, !frame.is_null());
        return;
    };
    // A panic must not unwind into VideoToolbox; the frame is lost.
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: VideoToolbox lends the sample for the call.
        if let Some(frame) = frame_of(output.codec, unsafe { sample.as_ref() }) {
            output.send(frame);
        }
    }));
}

fn frame_of(codec: Codec, sample: &CMSampleBuffer) -> Option<Frame> {
    // SAFETY: the sample is alive; each call reads it.
    unsafe {
        let block = sample.data_buffer()?;
        let mut data = vec![0u8; block.data_length()];
        let to = NonNull::new(data.as_mut_ptr().cast())?;
        if block.copy_data_bytes(0, data.len(), to) != 0 {
            return None;
        }
        let keyframe = is_keyframe(sample);
        let params = if keyframe {
            let format = sample.format_description()?;
            parameter_sets(codec, &format)?
        } else {
            Vec::new()
        };
        let params: Vec<&[u8]> = params.iter().map(Vec::as_slice).collect();
        let data = annexb::from_prefixed(&params, &data)?;
        Some(Frame {
            codec,
            keyframe,
            data,
        })
    }
}

/// A sample without the NotSync attachment, or with it false.
fn is_keyframe(sample: &CMSampleBuffer) -> bool {
    // SAFETY: the sample is alive, and its attachments are dictionaries
    // with CFString keys.
    unsafe {
        let Some(all) = sample.sample_attachments_array(false) else {
            return true;
        };
        let all: &CFArray<CFDictionary<CFString, CFType>> = all.cast_unchecked();
        let Some(first) = all.get(0) else {
            return true;
        };
        first
            .get(kCMSampleAttachmentKey_NotSync)
            .and_then(|v| v.downcast::<CFBoolean>().ok())
            .is_none_or(|not_sync| !not_sync.as_bool())
    }
}

fn parameter_sets(codec: Codec, format: &CMFormatDescription) -> Option<Vec<Vec<u8>>> {
    let get = match codec {
        Codec::H264 => CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
        Codec::H265 => CMVideoFormatDescriptionGetHEVCParameterSetAtIndex,
        Codec::Av1 => return None,
    };
    let mut sets = Vec::new();
    let mut count = 1;
    while sets.len() < count {
        let (mut at, mut len) = (null(), 0);
        // SAFETY: the pointers are valid; the set lives in the format,
        // which outlives the copy.
        let status = unsafe {
            get(
                format,
                sets.len(),
                &mut at,
                &mut len,
                &mut count,
                null_mut(),
            )
        };
        if status != 0 || at.is_null() {
            return None;
        }
        // SAFETY: the format holds `len` bytes at `at` for its life.
        sets.push(unsafe { std::slice::from_raw_parts(at, len) }.to_vec());
    }
    Some(sets)
}

/// Pictures of `format` in IOSurfaces of the given size.
pub(crate) fn pixel_attributes(
    width: u32,
    height: u32,
    format: u32,
) -> CFRetained<CFDictionary<CFString, CFType>> {
    let empty = CFDictionary::<CFString, CFType>::empty();
    dict(&[
        (
            key!(kCVPixelBufferPixelFormatTypeKey),
            num(format as i32).as_ref(),
        ),
        (key!(kCVPixelBufferIOSurfacePropertiesKey), empty.as_ref()),
        (key!(kCVPixelBufferWidthKey), num(width as i32).as_ref()),
        (key!(kCVPixelBufferHeightKey), num(height as i32).as_ref()),
    ])
}

/// The compressors of a share's layers, which its source feeds.
pub(crate) struct Layers(crate::layers::Layers<Arc<Compressor>>);

impl Layers {
    /// Encodes a new picture in each layer that takes pictures, at most at
    /// the share's frame rate: an iPhone's screen and camera give pictures
    /// at their own. A Mac's capture keeps to the rate itself.
    pub(crate) fn encode(&self, image: &CVPixelBuffer, pts: CMTime) {
        // SAFETY: a plain value.
        let seconds = unsafe { pts.seconds() };
        let time = Duration::try_from_secs_f64(seconds).ok();
        self.0.picture(time, |c, on| {
            if on {
                c.encode(image, pts);
            } else {
                c.keep(image, pts);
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
            // A rate it does not take leaves the one before: the share
            // goes on, and the pacer still holds each lane to its
            // estimate.
            let _ = c.bitrate(bps);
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

    /// Where test pictures come from: the top layer's pool.
    #[cfg(feature = "measure")]
    pub(crate) fn pool(&self) -> Option<CFRetained<objc2_core_video::CVPixelBufferPool>> {
        self.0.get(0)?.pool()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};

    use objc2_core_video::CVPixelBufferPool;

    use super::*;
    use crate::output::FAILURES;

    type Got = Receiver<Result<Frame, Error>>;

    /// A sink that keeps what it takes for the test to read.
    fn sink() -> (impl FnMut(Result<Frame, Error>) + Send + 'static, Got) {
        let (tx, rx) = channel();
        let out = move |frame| {
            let _ = tx.send(frame);
        };
        (out, rx)
    }

    fn compressor() -> (Arc<Compressor>, Got) {
        let (out, rx) = sink();
        let made = Compressor::new(Codec::H264, (640, 360), 30, 1_000_000, out);
        (made.unwrap(), rx)
    }

    fn picture(c: &Compressor) -> CFRetained<CVPixelBuffer> {
        picture_of(&c.pool().unwrap())
    }

    fn picture_of(pool: &CVPixelBufferPool) -> CFRetained<CVPixelBuffer> {
        let mut image = null_mut();
        // SAFETY: the pool is alive, and a new buffer comes retained.
        unsafe {
            let status =
                CVPixelBufferPool::create_pixel_buffer(None, pool, NonNull::from(&mut image));
            assert_eq!(status, 0);
            CFRetained::from_raw(NonNull::new(image).unwrap())
        }
    }

    fn at(frame: i64) -> CMTime {
        // SAFETY: a plain value.
        unsafe { CMTime::new(frame, 30) }
    }

    fn next(rx: &Got) -> Frame {
        rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap()
    }

    /// A window that does not change gives no new picture, so the
    /// keyframe cannot wait for one.
    #[test]
    fn a_keyframe_asked_for_comes_at_once_from_the_last_picture() {
        let (c, rx) = compressor();
        let image = picture(&c);
        c.encode(&image, at(0));
        assert!(next(&rx).keyframe, "the first");
        c.encode(&image, at(1));
        assert!(!next(&rx).keyframe);
        c.keyframe();
        assert!(next(&rx).keyframe, "with no new picture");
    }

    /// A share at 15 pictures a second.
    fn at_15_fps() -> (Arc<Layers>, Receiver<Result<crate::Encoded, Error>>) {
        let (tx, rx) = channel();
        let layout = crate::Layout {
            fps: 15,
            bitrate: None,
            boxes: vec![None],
        };
        let layers = Compressor::layers((640, 360), Codec::H264, &layout, move |f| {
            let _ = tx.send(f);
        });
        (layers.unwrap(), rx)
    }

    /// An iPhone's camera gives 30 pictures a second whatever the share's
    /// rate.
    #[test]
    fn a_source_faster_than_the_share_is_encoded_at_the_shares_rate() {
        let (layers, rx) = at_15_fps();
        let image = picture_of(&layers.pool().unwrap());
        for frame in 0..30 {
            layers.encode(&image, at(frame));
        }
        // Each frame is out once the compressors end.
        drop(layers);
        let frames: Vec<_> = rx.iter().map(|f| f.unwrap()).collect();
        assert_eq!(frames.len(), 15, "a second at 15 fps");
        assert!(frames[0].frame.keyframe);
    }

    /// A page that stops scrolling, on an iPhone, whose screen gives its
    /// pictures at its own rate.
    #[test]
    fn the_last_picture_before_a_still_screen_goes_out_though_it_came_early() {
        let (layers, rx) = at_15_fps();
        let image = picture_of(&layers.pool().unwrap());
        layers.encode(&image, at(0));
        layers.encode(&image, at(1));
        for n in 0..2 {
            let frame = rx.recv_timeout(Duration::from_secs(5));
            assert!(frame.is_ok_and(|f| f.is_ok()), "picture {n}");
        }
    }

    #[test]
    fn a_running_session_takes_a_new_bitrate_between_frames() {
        let (c, rx) = compressor();
        let image = picture(&c);
        c.encode(&image, at(0));
        next(&rx);
        for bps in [0, 300_000, 1_500_000, u32::MAX] {
            assert!(c.bitrate(bps).is_ok(), "{bps}");
        }
        c.encode(&image, at(1));
        next(&rx);
    }

    /// A decoder starts at the size the stream's own SPS names, cropping
    /// and all: 1080 lines are coded as 1088.
    #[test]
    fn the_sps_of_a_keyframe_names_its_size() {
        for codec in [Codec::H264, Codec::H265] {
            if !encodes(codec) {
                continue;
            }
            for (width, height) in [(1920, 1080), (1280, 720), (882, 1920)] {
                let (out, rx) = sink();
                let c = Compressor::new(codec, (width, height), 30, 8_000_000, out).unwrap();
                c.encode(&picture(&c), at(0));
                let frame = next(&rx);
                let units = annexb::units(&frame.data);
                let size = crate::sps::size(codec, &units);
                assert_eq!(size, Some((width, height)), "{codec:?}");
            }
        }
    }

    /// The system ends a session as the app goes to the background; the
    /// share goes on with a keyframe of a new one.
    #[test]
    fn a_session_the_system_ended_gives_way_to_a_new_one() {
        let (c, rx) = compressor();
        let image = picture(&c);
        for n in 0..3 {
            c.encode(&image, at(2 * n));
            assert!(next(&rx).keyframe, "the first of session {n}");
            c.encode(&image, at(2 * n + 1));
            assert!(!next(&rx).keyframe);
            // SAFETY: the frames are out, so no callback runs after it.
            unsafe { crate::lock(&c.session).invalidate() };
        }
    }

    /// An invalidated session fails each frame as it goes in, and no new
    /// one starts at a size of nothing.
    #[test]
    fn an_encoder_that_fails_keeps_the_keyframe_asked_for_and_ends_the_share_if_it_goes_on() {
        let (mut c, rx) = compressor();
        let image = picture(&c);
        Arc::get_mut(&mut c).unwrap().size = (0, 0);
        // SAFETY: nothing encoded yet, so no callback runs after it ends.
        unsafe { crate::lock(&c.session).invalidate() };
        c.encode(&image, at(0));
        c.keyframe();
        assert!(
            c.output.force_key.load(Ordering::Relaxed),
            "still asked for"
        );
        for n in 2..FAILURES - 1 {
            c.encode(&image, at(i64::from(n)));
        }
        assert!(rx.try_recv().is_err(), "a while it may come back");
        c.encode(&image, at(i64::from(FAILURES)));
        let ended = rx.try_recv();
        assert!(matches!(ended, Ok(Err(Error::System(_)))), "{ended:?}");
        c.encode(&image, at(i64::from(FAILURES) + 1));
        assert!(rx.try_recv().is_err(), "once");
    }

    /// The encoder's callback reports a frame it dropped or failed.
    #[test]
    fn async_losses_keep_the_keyframe_and_ten_failures_in_a_row_end_the_share() {
        let (sink, rx) = sink();
        let out = Output::new(Codec::H264, sink);
        let refcon = (&raw const out).cast_mut().cast();
        let forced = NonNull::<c_void>::dangling().as_ptr();
        // SAFETY: `refcon` points to `out`, which outlives every call.
        let lost = |frame, status| unsafe {
            on_encoded(refcon, frame, status, VTEncodeInfoFlags(0), null_mut());
        };
        lost(forced, 0);
        assert!(out.force_key.load(Ordering::Relaxed), "a dropped keyframe");
        for _ in 1..FAILURES {
            lost(null_mut(), -12903);
        }
        let frame = Frame {
            codec: Codec::H264,
            keyframe: false,
            data: vec![1],
        };
        out.send(frame);
        assert!(matches!(rx.try_recv(), Ok(Ok(_))), "starts the count again");
        for _ in 1..FAILURES {
            lost(null_mut(), -12903);
        }
        assert!(rx.try_recv().is_err(), "transient below limit");
        lost(null_mut(), -12903);
        assert!(matches!(rx.try_recv(), Ok(Err(Error::System(-12903)))));
        lost(null_mut(), -12903);
        assert!(rx.try_recv().is_err(), "reported once");
    }

    /// The share button shows from the list; a share starts a session.
    #[test]
    fn the_system_lists_a_hardware_encoder_exactly_where_a_session_starts() {
        for codec in [Codec::H264, Codec::H265, Codec::Av1] {
            assert_eq!(has_encoder(codec), encodes(codec), "{codec:?}");
        }
    }

    /// Where the list cannot tell, a session does.
    #[test]
    fn a_list_tells_only_of_encoders_it_marks() {
        let h264 = kCMVideoCodecType_H264;
        let entry = |kind: CMVideoCodecType, hardware: Option<bool>| {
            let kind = num(kind as i32);
            let mut pairs = vec![(key!(kVTVideoEncoderList_CodecType), kind.as_ref())];
            if let Some(hardware) = hardware {
                let hardware = CFBoolean::new(hardware).as_ref();
                pairs.push((key!(kVTVideoEncoderList_IsHardwareAccelerated), hardware));
            }
            dict(&pairs)
        };
        let of = |entries: &[CFRetained<CFDictionary<CFString, CFType>>]| {
            listed(Some(&CFArray::from_retained_objects(entries)), h264)
        };
        assert_eq!(listed(None, h264), None, "no list");
        let soft = entry(h264, Some(false));
        let hard = entry(h264, Some(true));
        let unmarked = entry(h264, None);
        let other = entry(kCMVideoCodecType_HEVC, Some(true));
        assert_eq!(of(&[soft.clone(), hard]), Some(true));
        assert_eq!(of(&[soft.clone(), other]), Some(false));
        assert_eq!(of(&[soft, unmarked]), None);
    }

    /// A probe that found no encoder, as of hardware busy for a moment,
    /// runs again; one that found one is kept.
    #[test]
    fn a_probe_that_found_no_encoder_runs_again() {
        let found = Found::new();
        let mut probes = 0;
        let mut probe = |found: [bool; 3]| {
            probes += 1;
            found
        };
        assert_eq!(found.get(|| probe([false; 3])), [false; 3]);
        assert_eq!(
            found.get(|| probe([true, false, false])),
            [true, false, false]
        );
        assert_eq!(
            found.get(|| probe([false; 3])),
            [true, false, false],
            "kept"
        );
        assert_eq!(probes, 2);
    }

    #[test]
    fn a_property_the_encoder_refuses_fails_the_session() {
        let probe = Output::new(Codec::H264, |_| {});
        let session = new_session(Codec::H264, 640, 360, 30, 1_000_000, &probe).unwrap();
        let unknown = CFString::from_static_str("HowlNoSuchProperty");
        let refused = set_each(&session, &[(&unknown, yes())]);
        // SAFETY: it encoded nothing.
        unsafe { session.invalidate() };
        assert!(matches!(refused, Err(Error::System(_))), "{refused:?}");
    }
}
