//! The Android decoder: AMediaCodec in its asynchronous mode, drawing each
//! picture straight into the screen's surface, so no picture reaches Rust
//! or is copied; only a still is read, by a codec of its own.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_void};
use std::mem::transmute;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};

use ndk_sys::{
    AMediaCodec, AMediaCodec_configure, AMediaCodec_createDecoderByType, AMediaCodec_delete,
    AMediaCodec_getInputBuffer, AMediaCodec_queueInputBuffer, AMediaCodec_releaseOutputBuffer,
    AMediaCodec_setOutputSurface, AMediaCodec_start, AMediaCodecBufferInfo,
    AMediaCodecOnAsyncNotifyCallback, AMediaFormat, AMediaFormat_delete, AMediaFormat_getInt32,
    AMediaFormat_new, AMediaFormat_setBuffer, AMediaFormat_setInt32, AMediaFormat_setString,
    media_status_t,
};

use crate::obu::{self, SequenceHeader};
use crate::sps;
use crate::surface::{self, Out, Picture, Window};
use crate::{Codec, Error, Frame, MAX_FRAME, Shows, annexb};

mod encoder;
mod still;
pub(crate) use encoder::Compressor;
pub use encoder::{encodes, has_encoder};
pub(crate) use still::still;

/// Frames that may wait for the codec's input buffers: a second at 60
/// fps. A codec further behind shows old pictures, so the watcher asks
/// for a keyframe instead.
const WAITING: usize = 60;
/// Frames of a seek that may wait for the codec's input buffers: a seek
/// gives them faster than the codec decodes, so it waits for room here
/// rather than fail at `WAITING`.
const AHEAD: usize = 8;

fn mime(codec: Codec) -> &'static CStr {
    match codec {
        Codec::H264 => c"video/avc",
        Codec::H265 => c"video/hevc",
        Codec::Av1 => c"video/av01",
    }
}

/// Whether this device decodes `codec` in hardware, at whatever sizes its
/// decoder takes. The first ask opens the decoder once. Before Android 9
/// (API 28) it decodes nothing.
pub fn decodes(codec: Codec) -> bool {
    // H.265 and AV1 wait for a test on a real device: the emulator's H.265
    // decoder starts but gives no picture.
    static PROBED: OnceLock<bool> = OnceLock::new();
    codec == Codec::H264 && *PROBED.get_or_init(|| probe(codec))
}

/// Whether the decoder the system picks for `codec`, which a watch opens
/// too, is hardware.
fn probe(codec: Codec) -> bool {
    let Some(decoder) = api28().and_then(|_| Owned::create(codec)) else {
        return false;
    };
    let hardware = decoder.name().is_some_and(|name| !software(&name));
    // Only whether the codec runs in hardware: a session starts at its
    // stream's own size.
    let format = Format::new(codec, (1280, 720));
    // SAFETY: the codec and format are alive; no surface, no crypto.
    hardware
        && ok(unsafe { AMediaCodec_configure(decoder.ptr(), format.0, null_mut(), null_mut(), 0) })
}

/// Android's own test of a software codec (MediaCodecList::isSoftwareCodec
/// in AOSP's libstagefright), which API 28 offers no call for.
fn software(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("omx.google.")
        || name.starts_with("c2.android.")
        || !(name.starts_with("omx.") || name.starts_with("c2."))
}

fn ok(status: media_status_t) -> bool {
    status == media_status_t::AMEDIA_OK
}

type SetCallback = unsafe extern "C" fn(
    *mut AMediaCodec,
    AMediaCodecOnAsyncNotifyCallback,
    *mut c_void,
) -> media_status_t;
type GetName = unsafe extern "C" fn(*mut AMediaCodec, *mut *mut c_char) -> media_status_t;
type ReleaseName = unsafe extern "C" fn(*mut AMediaCodec, *mut c_char);
type GetRect = unsafe extern "C" fn(
    *mut AMediaFormat,
    *const c_char,
    *mut i32,
    *mut i32,
    *mut i32,
    *mut i32,
) -> bool;

/// The calls of API 28 the decoder needs. The app runs from API 26, whose
/// libmediandk lacks them, and an import of one fails the app's load
/// there, so they are looked up as the app runs.
struct Api28 {
    set_callback: SetCallback,
    get_name: GetName,
    release_name: ReleaseName,
    get_rect: GetRect,
}

/// The API 28 calls, or `None` before Android 9.
fn api28() -> Option<&'static Api28> {
    static API: OnceLock<Option<Api28>> = OnceLock::new();
    let lookup = || {
        // SAFETY: the app links libmediandk, so it stays loaded; each
        // symbol has the type its NDK header gives it.
        unsafe {
            let lib = NonNull::new(libc::dlopen(c"libmediandk.so".as_ptr(), libc::RTLD_NOW))?;
            let sym = |name: &CStr| NonNull::new(libc::dlsym(lib.as_ptr(), name.as_ptr()));
            Some(Api28 {
                set_callback: transmute::<*mut c_void, SetCallback>(
                    sym(c"AMediaCodec_setAsyncNotifyCallback")?.as_ptr(),
                ),
                get_name: transmute::<*mut c_void, GetName>(sym(c"AMediaCodec_getName")?.as_ptr()),
                release_name: transmute::<*mut c_void, ReleaseName>(
                    sym(c"AMediaCodec_releaseName")?.as_ptr(),
                ),
                get_rect: transmute::<*mut c_void, GetRect>(sym(c"AMediaFormat_getRect")?.as_ptr()),
            })
        }
    };
    API.get_or_init(lookup).as_ref()
}

/// A decoder, deleted on drop.
struct Owned(NonNull<AMediaCodec>);

// SAFETY: AMediaCodec's calls may come from any thread: each posts to the
// codec's own looper and waits for its answer. That looper's thread runs
// the callbacks too, so they make no calls.
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}

impl Owned {
    fn create(codec: Codec) -> Option<Self> {
        // SAFETY: a plain constructor; null when there is no decoder.
        NonNull::new(unsafe { AMediaCodec_createDecoderByType(mime(codec).as_ptr()) }).map(Self)
    }

    fn ptr(&self) -> *mut AMediaCodec {
        self.0.as_ptr()
    }

    fn name(&self) -> Option<String> {
        let api = api28()?;
        let mut name: *mut c_char = null_mut();
        // SAFETY: the codec is alive; the name is its own until released.
        unsafe {
            if !ok((api.get_name)(self.ptr(), &mut name)) || name.is_null() {
                return None;
            }
            let owned = CStr::from_ptr(name).to_string_lossy().into_owned();
            (api.release_name)(self.ptr(), name);
            Some(owned)
        }
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: nothing uses the codec after this. Deletion waits for a
        // callback that runs, and none runs after it.
        unsafe { AMediaCodec_delete(self.ptr()) };
    }
}

/// A media format, deleted on drop.
pub(super) struct Format(*mut AMediaFormat);

impl Format {
    pub(super) fn empty() -> Self {
        // SAFETY: a new, empty format.
        Self(unsafe { AMediaFormat_new() })
    }

    /// Its input buffers take any frame the wire carries: a codec sizes
    /// them by the picture, and a keyframe too large for them never
    /// decodes.
    fn new(codec: Codec, (width, height): (i32, i32)) -> Self {
        let format = Self::empty();
        format.string(c"mime", mime(codec));
        format.int(c"width", width);
        format.int(c"height", height);
        format.int(c"max-input-size", MAX_FRAME as i32);
        format
    }

    pub(super) fn string(&self, key: &CStr, value: &CStr) {
        // SAFETY: the format copies the NUL-terminated value.
        unsafe { AMediaFormat_setString(self.0, key.as_ptr(), value.as_ptr()) };
    }

    pub(super) fn int(&self, key: &CStr, value: i32) {
        // SAFETY: the format is alive.
        unsafe { AMediaFormat_setInt32(self.0, key.as_ptr(), value) };
    }

    fn set(&mut self, key: &CStr, data: &[u8]) {
        // SAFETY: the format copies `data`.
        unsafe { AMediaFormat_setBuffer(self.0, key.as_ptr(), data.as_ptr().cast(), data.len()) };
    }

    fn get(&self, key: &CStr) -> Option<i32> {
        let mut value = 0;
        // SAFETY: the format is alive, and `value` for the call.
        unsafe { AMediaFormat_getInt32(self.0, key.as_ptr(), &mut value) }.then_some(value)
    }

    /// What shows of a decoder's buffers, which may be padded past it: the
    /// first and last column and row, as left, top, right and bottom.
    fn crop(&self) -> Option<[i32; 4]> {
        let api = api28()?;
        let [mut left, mut top, mut right, mut bottom] = [0; 4];
        // SAFETY: the format is alive, and the numbers for the call.
        unsafe {
            (api.get_rect)(
                self.0,
                c"crop".as_ptr(),
                &mut left,
                &mut top,
                &mut right,
                &mut bottom,
            )
        }
        .then_some([left, top, right, bottom])
    }
}

impl Drop for Format {
    fn drop(&mut self) {
        // SAFETY: nothing uses the format after this.
        unsafe { AMediaFormat_delete(self.0) };
    }
}

/// Decodes frames into the screen's surface, and hands out each picture
/// to say whether it shows. A frame that does not decode, or follows one
/// that did not, needs a keyframe first. While the screen has no surface
/// it drops every frame and fails none, as nothing shows: a watcher asks
/// the sharer for a keyframe as a frame fails, which costs every watcher
/// bitrate. A new surface then asks for one.
pub struct Decoder {
    /// None from a failed frame to the next keyframe.
    session: Option<Session>,
    out: Arc<Out>,
    /// The screen whose surface it draws into.
    shows: Shows,
}

/// One running codec, until the stream's parameters change.
struct Session {
    worker: Option<JoinHandle<()>>,
    // Deleted before the feed: a deleted codec calls back no more.
    codec: Arc<Owned>,
    feed: Arc<Feed>,
    kind: Codec,
    params: Vec<Vec<u8>>,
    /// The number of the screen's surface it draws into.
    surface: u64,
    // Let go after the codec is deleted, so the codec never draws into a
    // released surface.
    window: Window,
}

/// What `decode` and the codec's callbacks share with the worker.
struct Feed {
    events: Sender<Event>,
    /// Frames sent to the worker and not yet queued.
    waiting: AtomicUsize,
    /// The session failed a frame on the worker's thread, so it takes no
    /// more.
    failed: AtomicBool,
}

enum Event {
    /// A frame, and whether its picture shows.
    Frame(Vec<u8>, bool),
    /// A free input buffer.
    Input(usize),
    /// A decoded picture's output buffer, and its frame's time.
    Output(usize, u64),
    /// The size of the pictures from here on.
    Size(i32, i32),
    /// The codec failed.
    Error,
    End,
}

impl Decoder {
    /// Each picture goes to `out` on the decoder's own thread, in order,
    /// drawn into the surface of the screen of `shows` once that screen
    /// shows it. A frame that fails gives its error instead, before
    /// `decode` returns or later on that thread. So does each new surface
    /// of the screen, on the thread that gives it: one that comes after the
    /// last went shows nothing until a keyframe.
    pub fn new(shows: Shows, out: impl Fn(Result<Picture, Error>) + Send + Sync + 'static) -> Self {
        let out: Arc<Out> = Arc::new(out);
        surface::listen(shows, &out);
        Self {
            session: None,
            out,
            shows,
        }
    }

    /// Starts decoding `frame`. After an error the decoder takes only a
    /// keyframe, as a frame that refers to a lost one would show garbage.
    pub fn decode(&mut self, frame: &Frame) {
        self.feed(frame, true);
    }

    /// Decodes `frame` as `decode` does, for the frames after it, but
    /// draws no picture of it. `false` while `AHEAD` frames wait for the
    /// codec: it took nothing.
    pub fn skim(&mut self, frame: &Frame) -> bool {
        let busy = |s: &Session| s.feed.waiting.load(Ordering::Relaxed) >= AHEAD;
        if self.session.as_ref().is_some_and(busy) {
            return false;
        }
        self.feed(frame, false);
        true
    }

    fn feed(&mut self, frame: &Frame, show: bool) {
        // A session that failed a frame may never decode again: a codec
        // can stop taking input and say nothing of it. So the next
        // keyframe makes a new one.
        if (self.session.as_ref()).is_some_and(|s| s.feed.failed.load(Ordering::Relaxed)) {
            self.session = None;
        }
        let (number, window) = surface::current(self.shows);
        let Some(window) = window else {
            // The session lets go of the surface that went.
            self.session = None;
            return;
        };
        if let Err(e) = self.try_decode(frame, number, &window, show) {
            self.session = None;
            (self.out)(Err(e));
        }
    }

    fn try_decode(
        &mut self,
        frame: &Frame,
        number: u64,
        window: &Window,
        show: bool,
    ) -> Result<(), Error> {
        let (params, data) = parts(frame)?;
        // A surface that replaces a live one takes the pictures on with no
        // keyframe.
        if let Some(s) = self.session.as_mut()
            && s.surface != number
            && !s.draw_into(number, window)
        {
            self.session = None;
        }
        if !params.is_empty()
            && (self.session.as_ref()).is_none_or(|s| s.kind != frame.codec || s.params != params)
        {
            // The old codec lets go of the surface first: a surface takes
            // one codec at a time.
            self.session = None;
            self.session = Some(Session::new(
                frame.codec,
                &params,
                number,
                window,
                &self.out,
            )?);
        }
        let Some(s) = self.session.as_ref().filter(|s| s.kind == frame.codec) else {
            return Err(Error::BadFrame);
        };
        s.feed.take(&data, show)
    }
}

impl Session {
    fn new(
        kind: Codec,
        params: &[&[u8]],
        surface: u64,
        window: &Window,
        out: &Arc<Out>,
    ) -> Result<Self, Error> {
        let api = api28().ok_or(Error::Unsupported)?;
        let format = format_of(kind, params).ok_or(Error::BadFrame)?;
        let (events, inbox) = mpsc::channel();
        let feed = Arc::new(Feed {
            events,
            waiting: AtomicUsize::new(0),
            failed: AtomicBool::new(false),
        });
        // Made after the feed, so on an early return it is deleted first.
        let codec = Arc::new(Owned::create(kind).ok_or(Error::Unsupported)?);
        let callbacks = AMediaCodecOnAsyncNotifyCallback {
            onAsyncInputAvailable: Some(on_input),
            onAsyncOutputAvailable: Some(on_output),
            onAsyncFormatChanged: Some(on_format),
            onAsyncError: Some(on_error),
        };
        // SAFETY: the feed outlives the codec, and the format and window
        // are alive for the calls; the codec takes its own reference to
        // the window.
        unsafe {
            check((api.set_callback)(
                codec.ptr(),
                callbacks,
                Arc::as_ptr(&feed).cast_mut().cast(),
            ))?;
            check(AMediaCodec_configure(
                codec.ptr(),
                format.0,
                window.as_ptr(),
                null_mut(),
                0,
            ))?;
            check(AMediaCodec_start(codec.ptr()))?;
        }
        let worker = {
            let (codec, feed, out) = (codec.clone(), feed.clone(), out.clone());
            thread::Builder::new()
                .name("howl-decode".into())
                .spawn(move || work(&codec, &feed, inbox, &*out))
                .map_err(|e| Error::System(e.raw_os_error().unwrap_or(0)))?
        };
        Ok(Self {
            worker: Some(worker),
            codec,
            feed,
            kind,
            params: params.iter().map(|p| p.to_vec()).collect(),
            surface,
            window: window.clone(),
        })
    }

    /// Draws into `window`, the screen's surface `surface`, from now on.
    fn draw_into(&mut self, surface: u64, window: &Window) -> bool {
        // SAFETY: the codec and window are alive.
        let drawn = ok(unsafe { AMediaCodec_setOutputSurface(self.codec.ptr(), window.as_ptr()) });
        if drawn {
            self.surface = surface;
            self.window = window.clone();
        }
        drawn
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // The worker ends before the codec it uses.
        self.feed.send(Event::End);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn check(status: media_status_t) -> Result<(), Error> {
    if ok(status) {
        Ok(())
    } else {
        Err(Error::System(status.0))
    }
}

/// A frame's parameter sets, or its sequence header, and what the codec
/// takes of it.
type Parts<'a> = (Vec<&'a [u8]>, Cow<'a, [u8]>);

fn parts(frame: &Frame) -> Result<Parts<'_>, Error> {
    Ok(match frame.codec {
        Codec::Av1 => {
            let (headers, units) = obu::to_sample(&frame.data).ok_or(Error::BadFrame)?;
            (headers, units.into())
        }
        // MediaCodec takes Annex B as it comes.
        codec => {
            let units = annexb::units(&frame.data).into_iter();
            let params = units.filter(|u| annexb::is_parameter_set(codec, u));
            (params.collect(), frame.data.as_slice().into())
        }
    })
}

/// The format a session starts with, at the size its sequence parameter
/// set or header names, with the parameters as Android's own extractors
/// give them.
fn format_of(codec: Codec, params: &[&[u8]]) -> Option<Format> {
    let size = |(w, h): (u32, u32)| Some((i32::try_from(w).ok()?, i32::try_from(h).ok()?));
    Some(match codec {
        Codec::H264 => {
            let mut format = Format::new(codec, size(sps::size(codec, params)?)?);
            // nal_unit_type 7: SPS; the rest are PPS.
            let (sps, pps): (Vec<&[u8]>, Vec<&[u8]>) =
                params.iter().copied().partition(|unit| unit[0] & 0x1f == 7);
            format.set(c"csd-0", &start_coded(&sps));
            format.set(c"csd-1", &start_coded(&pps));
            format
        }
        Codec::H265 => {
            let mut format = Format::new(codec, size(sps::size(codec, params)?)?);
            format.set(c"csd-0", &start_coded(params));
            format
        }
        Codec::Av1 => {
            let sequence = params.first()?;
            let header = SequenceHeader::parse(obu::obus(sequence)?.first()?.payload)?;
            let mut format = Format::new(codec, size((header.width, header.height))?);
            format.set(c"csd-0", &header.config(sequence));
            format
        }
    })
}

/// NAL units as Annex B.
fn start_coded(units: &[&[u8]]) -> Vec<u8> {
    (units.iter())
        .flat_map(|unit| [&[0, 0, 0, 1][..], unit])
        .flatten()
        .copied()
        .collect()
}

impl Feed {
    /// Sends `data` to the codec, unless the codec is a second behind.
    fn take(&self, data: &[u8], show: bool) -> Result<(), Error> {
        if self.waiting.load(Ordering::Relaxed) >= WAITING {
            return Err(Error::BadFrame);
        }
        self.waiting.fetch_add(1, Ordering::Relaxed);
        self.events
            .send(Event::Frame(data.to_vec(), show))
            .map_err(|_| Error::BadFrame)
    }

    /// Callbacks that come while the session ends find no worker.
    fn send(&self, event: Event) {
        let _ = self.events.send(event);
    }
}

/// Meets frames with the codec's free input buffers, in order, and hands
/// out its pictures. The codec's callbacks cannot: they run on the thread
/// that answers the codec's calls, so a call from one waits for itself.
fn work(codec: &Owned, feed: &Feed, inbox: Receiver<Event>, out: &Out) {
    let mut free = VecDeque::new();
    let mut frames = VecDeque::new();
    // The times of the frames queued that draw nothing, oldest first.
    let mut skimmed = VecDeque::new();
    let (mut size, mut time) = ((0, 0), 0);
    let shown = Arc::new(AtomicBool::new(false));
    // A panic must not end the worker, which releases the codec's buffers.
    let give = |decoded| catch_unwind(AssertUnwindSafe(|| out(decoded))).is_ok();
    let fail = || {
        feed.failed.store(true, Ordering::Relaxed);
        give(Err(Error::BadFrame));
    };
    for event in inbox {
        match event {
            Event::Frame(data, show) => frames.push_back((data, show)),
            Event::Input(index) => free.push_back(index),
            Event::Size(width, height) => size = (width, height),
            Event::Output(index, at) => {
                // A frame the codec dropped leaves its time behind.
                while skimmed.front().is_some_and(|&t| t < at) {
                    skimmed.pop_front();
                }
                let draw = if skimmed.front() == Some(&at) {
                    skimmed.pop_front();
                    false
                } else {
                    shown.store(false, Ordering::Relaxed);
                    let picture = Picture {
                        width: size.0,
                        height: size.1,
                        shown: shown.clone(),
                    };
                    if !give(Ok(picture)) {
                        fail();
                    }
                    shown.load(Ordering::Relaxed)
                };
                // SAFETY: the codec lent output buffer `index` until now.
                unsafe { AMediaCodec_releaseOutputBuffer(codec.ptr(), index, draw) };
            }
            Event::Error => fail(),
            Event::End => return,
        }
        while let Some(&index) = free.front()
            && let Some((data, show)) = frames.pop_front()
        {
            free.pop_front();
            feed.waiting.fetch_sub(1, Ordering::Relaxed);
            // The time orders the frames, and names those that draw nothing.
            if !show {
                skimmed.push_back(time);
            }
            if !queue(codec.ptr(), index, &data, time, 0) {
                fail();
            }
            time += 1;
        }
    }
}

/// Copies `data` into the codec's input buffer `index` and queues it with
/// `flags`; `false` when it does not fit.
fn queue(codec: *mut AMediaCodec, index: usize, data: &[u8], time: u64, flags: u32) -> bool {
    let mut capacity = 0;
    // SAFETY: the codec is alive and lends input buffer `index`, of
    // `capacity` bytes, until it is queued.
    unsafe {
        let buffer = AMediaCodec_getInputBuffer(codec, index, &mut capacity);
        if buffer.is_null() || data.len() > capacity {
            return false;
        }
        buffer.copy_from_nonoverlapping(data.as_ptr(), data.len());
        ok(AMediaCodec_queueInputBuffer(
            codec,
            index,
            0,
            data.len(),
            time,
            flags,
        ))
    }
}

/// The feed a callback's codec was set up with.
///
/// # Safety
/// `feed` is that userdata; the feed outlives the codec.
unsafe fn feed<'a>(feed: *mut c_void) -> &'a Feed {
    // SAFETY: as above.
    unsafe { &*feed.cast::<Feed>() }
}

unsafe extern "C" fn on_input(_: *mut AMediaCodec, feed_at: *mut c_void, index: i32) {
    // SAFETY: the codec calls back with its session's feed.
    unsafe { feed(feed_at) }.send(Event::Input(index as usize));
}

unsafe extern "C" fn on_output(
    _: *mut AMediaCodec,
    feed_at: *mut c_void,
    index: i32,
    info: *mut AMediaCodecBufferInfo,
) {
    // SAFETY: the codec calls back with its session's feed, and the
    // buffer's info for the call.
    unsafe {
        let at = (*info).presentationTimeUs as u64;
        feed(feed_at).send(Event::Output(index as usize, at));
    }
}

unsafe extern "C" fn on_format(
    _: *mut AMediaCodec,
    feed_at: *mut c_void,
    format: *mut AMediaFormat,
) {
    // The callback's to delete: the NDK makes one for each call and deletes
    // none.
    let format = Format(format);
    let (width, height) = match format.crop() {
        Some([left, top, right, bottom]) => (right - left + 1, bottom - top + 1),
        None => (format.get(c"width").zip(format.get(c"height"))).unwrap_or((0, 0)),
    };
    // SAFETY: the codec calls back with its session's feed.
    unsafe { feed(feed_at) }.send(Event::Size(width, height));
}

unsafe extern "C" fn on_error(
    _: *mut AMediaCodec,
    feed_at: *mut c_void,
    _: media_status_t,
    _: i32,
    _: *const c_char,
) {
    // SAFETY: the codec calls back with its session's feed.
    unsafe { feed(feed_at) }.send(Event::Error);
}

#[cfg(test)]
mod tests;
