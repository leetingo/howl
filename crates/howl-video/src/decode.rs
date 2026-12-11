//! The decoder: frames in, pictures in IOSurfaces out.

use std::ffi::{c_int, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{NonNull, null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use objc2_core_foundation::{CFData, CFDictionary, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMTime, CMVideoFormatDescriptionCreate,
    CMVideoFormatDescriptionCreateFromH264ParameterSets,
    CMVideoFormatDescriptionCreateFromHEVCParameterSets,
    kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms, kCMVideoCodecType_AV1,
    kCMVideoCodecType_HEVC,
};
use objc2_core_video::{
    CVImageBuffer, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey,
};
use objc2_video_toolbox::{
    VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord,
    VTDecompressionSession, VTIsHardwareDecodeSupported, VTSessionSetProperty,
    kVTDecompressionPropertyKey_RealTime,
};

use crate::buffer::{NV12, Picture, dict, key, num, yes};
use crate::obu::{self, SequenceHeader};
use crate::{Codec, Error, Frame, Shows, annexb};

/// Each frame's length prefix in VideoToolbox's buffers.
const PREFIX: c_int = 4;

/// What a frame decoded only for the frames after it carries to its
/// callback, so its picture never shows.
static SKIMMED: u8 = 0;

fn skimmed() -> *mut c_void {
    (&raw const SKIMMED).cast_mut().cast()
}

/// Whether this device decodes `codec`: H.264 always, which every watcher
/// must; another codec only in hardware.
pub fn decodes(codec: Codec) -> bool {
    match codec {
        Codec::H264 => true,
        // SAFETY: a plain query.
        Codec::H265 => unsafe { VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC) },
        // SAFETY: a plain query.
        Codec::Av1 => unsafe { VTIsHardwareDecodeSupported(kCMVideoCodecType_AV1) },
    }
}

/// Decodes frames to pictures. A frame that does not decode, or follows
/// one that did not, needs a keyframe first.
pub struct Decoder {
    // Ends before the sink, its callback's context. None from a failed
    // frame to the next keyframe.
    session: Option<Session>,
    sink: Arc<Sink>,
}

struct Sink {
    out: Box<dyn Fn(Result<Picture, Error>) + Send + Sync>,
    /// The session failed a frame on the system's thread.
    failed: AtomicBool,
}

struct Session {
    session: CFRetained<VTDecompressionSession>,
    format: CFRetained<CMFormatDescription>,
    codec: Codec,
    params: Vec<Vec<u8>>,
}

// SAFETY: the decoder is used from one thread at a time; VideoToolbox's
// own threads touch only the sink, which is Sync.
unsafe impl Send for Decoder {}

impl Decoder {
    /// Each picture goes to `out` on a thread of the system's, in order,
    /// to show on the screen of `Shows`. A frame that fails gives its
    /// error instead, before `decode` returns or later on that thread.
    pub fn new(_: Shows, out: impl Fn(Result<Picture, Error>) + Send + Sync + 'static) -> Self {
        Self {
            session: None,
            sink: Arc::new(Sink {
                out: Box::new(out),
                failed: AtomicBool::new(false),
            }),
        }
    }

    /// Starts decoding `frame`. After an error the decoder takes only a
    /// keyframe, as a frame that refers to a lost one would show garbage.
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
        // A session that failed a frame may never decode again: iOS ends a
        // hardware session in the background, and the keyframe asked for
        // then has the same parameters. So the next keyframe makes a new
        // one.
        if self.sink.failed.load(Ordering::Relaxed) {
            self.end();
        }
        if let Err(e) = self.try_decode(frame, show) {
            self.end();
            (self.sink.out)(Err(e));
        }
    }

    fn try_decode(&mut self, frame: &Frame, show: bool) -> Result<(), Error> {
        let (params, units) = match frame.codec {
            Codec::Av1 => obu::to_sample(&frame.data).ok_or(Error::BadFrame)?,
            _ => annexb::to_prefixed(frame.codec, &frame.data),
        };
        if !params.is_empty()
            && (self.session.as_ref()).is_none_or(|s| s.codec != frame.codec || s.params != params)
        {
            self.end();
            self.session = Some(Session::new(frame.codec, &params, &self.sink)?);
        }
        let Some(s) = self.session.as_ref().filter(|s| s.codec == frame.codec) else {
            return Err(Error::BadFrame);
        };
        let sample = sample_of(&s.format, &units).ok_or(Error::BadFrame)?;
        let (flags, refcon) = match show {
            true => (VTDecodeFrameFlags::empty(), null_mut()),
            false => (VTDecodeFrameFlags::Frame_DoNotOutputFrame, skimmed()),
        };
        // SAFETY: the session and sample are alive, and the refcon is a
        // marker the callback only compares.
        let status = unsafe {
            s.session.decode_frame(
                &sample,
                VTDecodeFrameFlags::Frame_EnableAsynchronousDecompression | flags,
                refcon,
                null_mut(),
            )
        };
        if status != 0 {
            return Err(Error::BadFrame);
        }
        Ok(())
    }

    /// Ends the session before any new one starts, so its last pictures
    /// come first. What it fails as it ends fails no frame after it.
    fn end(&mut self) {
        self.session = None;
        self.sink.failed.store(false, Ordering::Relaxed);
    }
}

impl Session {
    fn new(codec: Codec, params: &[&[u8]], sink: &Arc<Sink>) -> Result<Self, Error> {
        let format = format_of(codec, params).ok_or(Error::BadFrame)?;
        let record = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(on_decoded),
            decompressionOutputRefCon: Arc::as_ptr(sink).cast_mut().cast(),
        };
        let attributes = dict(&[
            (
                key!(kCVPixelBufferPixelFormatTypeKey),
                num(NV12 as i32).as_ref(),
            ),
            (
                key!(kCVPixelBufferIOSurfacePropertiesKey),
                CFDictionary::<CFString, CFType>::empty().as_ref(),
            ),
        ]);
        let mut session = null_mut();
        // SAFETY: the format and dictionary are alive, and the sink outlives
        // the session.
        let status = unsafe {
            VTDecompressionSession::create(
                None,
                &format,
                None,
                Some(attributes.as_opaque()),
                &record,
                NonNull::from(&mut session),
            )
        };
        let session = NonNull::new(session)
            .filter(|_| status == 0)
            .ok_or(Error::System(status))?;
        // SAFETY: create returned it retained.
        let session = unsafe { CFRetained::from_raw(session) };
        // SAFETY: the property takes a CFBoolean.
        unsafe {
            VTSessionSetProperty(&session, kVTDecompressionPropertyKey_RealTime, Some(yes()))
        };
        Ok(Self {
            session,
            format,
            codec,
            params: params.iter().map(|p| p.to_vec()).collect(),
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: after these return no callback runs.
        unsafe {
            self.session.wait_for_asynchronous_frames();
            self.session.invalidate();
        }
    }
}

fn format_of(codec: Codec, params: &[&[u8]]) -> Option<CFRetained<CMFormatDescription>> {
    let pointers: Vec<NonNull<u8>> = (params.iter())
        .map(|p| NonNull::new(p.as_ptr().cast_mut()))
        .collect::<Option<_>>()?;
    let sizes: Vec<usize> = params.iter().map(|p| p.len()).collect();
    let mut format = null();
    let (pointers_at, sizes_at) = (
        NonNull::new(pointers.as_ptr().cast_mut())?,
        NonNull::new(sizes.as_ptr().cast_mut())?,
    );
    // SAFETY: both arrays hold `params.len()` entries that outlive the call.
    let status = unsafe {
        match codec {
            Codec::H264 => CMVideoFormatDescriptionCreateFromH264ParameterSets(
                None,
                params.len(),
                pointers_at,
                sizes_at,
                PREFIX,
                NonNull::from(&mut format),
            ),
            Codec::H265 => CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                None,
                params.len(),
                pointers_at,
                sizes_at,
                PREFIX,
                None,
                NonNull::from(&mut format),
            ),
            Codec::Av1 => return av1_format(params.first()?),
        }
    };
    let format = NonNull::new(format.cast_mut()).filter(|_| status == 0)?;
    // SAFETY: create returned it retained.
    Some(unsafe { CFRetained::from_raw(format) })
}

/// An AV1 format from `sequence`, a sequence header OBU: VideoToolbox
/// reads the stream's parameters from its `av1C` atom.
fn av1_format(sequence: &[u8]) -> Option<CFRetained<CMFormatDescription>> {
    let header = SequenceHeader::parse(obu::obus(sequence)?.first()?.payload)?;
    let config = CFData::from_bytes(&header.config(sequence));
    let atoms = dict(&[(&CFString::from_static_str("av1C"), config.as_ref())]);
    let extensions = dict(&[(
        key!(kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms),
        atoms.as_ref(),
    )]);
    let mut format = null();
    // SAFETY: the dictionary holds CFString keys and CF values, and is
    // copied by the call.
    let status = unsafe {
        CMVideoFormatDescriptionCreate(
            None,
            kCMVideoCodecType_AV1,
            i32::try_from(header.width).ok()?,
            i32::try_from(header.height).ok()?,
            Some(extensions.as_opaque()),
            NonNull::from(&mut format),
        )
    };
    let format = NonNull::new(format.cast_mut()).filter(|_| status == 0)?;
    // SAFETY: create returned it retained.
    Some(unsafe { CFRetained::from_raw(format) })
}

/// A sample buffer holding a copy of `data`, the frame's units.
fn sample_of(format: &CMFormatDescription, data: &[u8]) -> Option<CFRetained<CMSampleBuffer>> {
    // SAFETY: the block is made to `data`'s size before the copy, and the
    // sample takes its own retain of the block and the format.
    unsafe {
        let mut block = null_mut();
        let len = data.len();
        // kCMBlockBufferAssureMemoryNowFlag
        let made = CMBlockBuffer::create_with_memory_block(
            None,
            null_mut(),
            len,
            None,
            null(),
            0,
            len,
            1,
            NonNull::from(&mut block),
        );
        let block = CFRetained::from_raw(NonNull::new(block).filter(|_| made == 0)?);
        let from = NonNull::new(data.as_ptr().cast_mut())?.cast();
        if CMBlockBuffer::replace_data_bytes(from, &block, 0, len) != 0 {
            return None;
        }
        let mut sample = null_mut();
        let status = CMSampleBuffer::create_ready(
            None,
            Some(&block),
            Some(format),
            1,
            0,
            null(),
            1,
            &len,
            NonNull::from(&mut sample),
        );
        Some(CFRetained::from_raw(
            NonNull::new(sample).filter(|_| status == 0)?,
        ))
    }
}

unsafe extern "C-unwind" fn on_decoded(
    refcon: *mut c_void,
    frame: *mut c_void,
    status: i32,
    _flags: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    _pts: CMTime,
    _duration: CMTime,
) {
    // SAFETY: the refcon is the decoder's sink, alive while the session is.
    let sink = unsafe { &*refcon.cast::<Sink>() };
    // The decoder gives a skimmed frame no picture, or one not to show.
    if status == 0 && frame == skimmed() {
        return;
    }
    // A panic must not unwind into VideoToolbox's frames.
    let give = |decoded| catch_unwind(AssertUnwindSafe(|| (sink.out)(decoded))).is_ok();
    let shown = NonNull::new(image)
        .filter(|_| status == 0)
        .is_some_and(|image| {
            // SAFETY: VideoToolbox lends the image; the picture retains it.
            give(Ok(Picture(unsafe { CFRetained::retain(image) })))
        });
    if !shown {
        sink.failed.store(true, Ordering::Relaxed);
        give(Err(Error::BadFrame));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use objc2_core_media::kCMTimeInvalid;

    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    /// The first frame of tests/h264.frames, a keyframe.
    fn keyframe() -> Frame {
        let frames = include_bytes!("../tests/h264.frames");
        let (len, rest) = frames.split_first_chunk::<4>().unwrap();
        Frame {
            codec: Codec::H264,
            keyframe: true,
            data: rest[..u32::from_le_bytes(*len) as usize].to_vec(),
        }
    }

    /// A decoder that has shown `key`, and whether each frame after shows.
    fn showing(key: &Frame) -> (Decoder, Receiver<bool>) {
        let (tx, shown) = channel();
        let mut decoder = Decoder::new(Shows::Watch, move |decoded| {
            let _ = tx.send(decoded.is_ok());
        });
        decoder.decode(key);
        assert_eq!(shown.recv_timeout(WAIT), Ok(true));
        (decoder, shown)
    }

    /// iOS ends a hardware session in the background, and the keyframe a
    /// watcher asks for then has the same parameters.
    #[test]
    fn a_session_the_system_ended_is_made_anew_by_the_next_keyframe() {
        let key = keyframe();
        let (mut decoder, shown) = showing(&key);
        let session = &decoder.session.as_ref().unwrap().session;
        // SAFETY: its one frame is out, so no callback runs after it ends.
        unsafe { session.invalidate() };
        decoder.decode(&key);
        assert_eq!(shown.try_recv(), Ok(false), "the ended session fails it");
        decoder.decode(&key);
        assert_eq!(shown.recv_timeout(WAIT), Ok(true));
    }

    /// A frame in flight as the system ends the session fails on the
    /// system's thread, so the next keyframe makes a new session at once.
    #[test]
    fn a_session_that_failed_a_frame_on_its_thread_is_made_anew_by_the_next_keyframe() {
        let key = keyframe();
        let (mut decoder, shown) = showing(&key);
        let session = &decoder.session.as_ref().unwrap().session;
        let refcon = Arc::as_ptr(&decoder.sink).cast_mut().cast();
        // SAFETY: as above; `refcon` is the session's own, and the sink
        // outlives the call. -12903 is kVTInvalidSessionErr.
        unsafe {
            session.invalidate();
            on_decoded(
                refcon,
                null_mut(),
                -12903,
                VTDecodeInfoFlags(0),
                null_mut(),
                kCMTimeInvalid,
                kCMTimeInvalid,
            );
        }
        assert_eq!(shown.try_recv(), Ok(false), "the failure is told");
        decoder.decode(&key);
        assert_eq!(shown.recv_timeout(WAIT), Ok(true));
    }
}
