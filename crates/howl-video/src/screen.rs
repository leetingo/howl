//! A window, a display or a phone's screen through ScreenCaptureKit,
//! picked in the system's picker or on a Mac named. The iOS simulator's
//! SDK has no ScreenCaptureKit, so there this module is left out.

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, Message, define_class, msg_send};
use objc2_core_foundation::{CFArray, CFDictionary, CFRetained, CFString, CFType};
use objc2_core_media::CMSampleBuffer;
use objc2_foundation::NSError;
use objc2_screen_capture_kit::{
    SCContentFilter, SCContentSharingPicker, SCContentSharingPickerObserver, SCStream,
    SCStreamFrameInfo,
};

use crate::{Error, Pick, Source};

/// How long the system has to answer a capture request.
const ANSWER: Duration = Duration::from_secs(5);

/// ScreenCaptureKit asserts (CGS_REQUIRE_INIT) in a process with no
/// window server connection, which a tool without an NSApplication is.
/// Any CoreGraphics display call opens one.
#[cfg(target_os = "macos")]
fn connect() {
    use std::sync::Once;

    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        objc2_core_graphics::CGMainDisplayID();
    });
}

/// What a capture shows, as a completion handler found it, for the thread
/// that waits.
pub(crate) struct Found(pub(crate) Retained<SCContentFilter>);
// SAFETY: a filter is not changed once made, and one thread at a time
// reads it.
unsafe impl Send for Found {}

/// Waits for one answer from a completion handler.
fn wait<T>(rx: &Receiver<T>) -> Result<T, Error> {
    rx.recv_timeout(ANSWER).map_err(|_| Error::System(-1))
}

/// Asks the system what a share may show now, and reads the answer with
/// `read` on the system's thread.
#[cfg(target_os = "macos")]
fn content<T: 'static>(
    read: impl Fn(&objc2_screen_capture_kit::SCShareableContent) -> Result<T, Error> + 'static,
) -> Result<T, Error> {
    use objc2_screen_capture_kit::SCShareableContent;

    connect();
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let handler = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: the system lends both for the call.
            let answer = match unsafe { (content.as_ref(), error.as_ref()) } {
                (Some(content), _) => read(content),
                (None, error) => Err(refused(error)),
            };
            let _ = tx.lock().unwrap().send(answer);
        },
    );
    // SAFETY: the block lives until the system releases it.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&handler) };
    wait(&rx)?
}

/// The filter that shows `source`: the one the picker gave for it, else
/// on a Mac one window alone, wherever it is, or a whole display.
pub(crate) fn filter_of(source: &Source) -> Result<Found, Error> {
    if let Some((picked, found)) = PICKED.lock().unwrap().as_ref()
        && picked == source
    {
        return Ok(Found(found.0.clone()));
    }
    named(source)
}

/// A phone shares only what the user picked.
#[cfg(target_os = "ios")]
fn named(_: &Source) -> Result<Found, Error> {
    Err(Error::NoWindow)
}

#[cfg(target_os = "macos")]
fn named(source: &Source) -> Result<Found, Error> {
    let source = source.clone();
    content(move |content| {
        // SAFETY: plain reads of the content the system lends.
        let filter = unsafe {
            match source {
                Source::Window(id) => (content.windows().iter())
                    .find(|w| w.windowID() == id)
                    .map(|w| window_filter(&w)),
                Source::Screen(id) => (content.displays().iter())
                    .find(|d| d.displayID() == id)
                    .map(|d| display_filter(&d)),
                Source::Camera(_) => None,
                #[cfg(feature = "measure")]
                Source::Synthetic { .. } => None,
            }
        };
        filter.map(Found).ok_or(Error::NoWindow)
    })
}

/// A filter of one window alone, wherever it is.
#[cfg(target_os = "macos")]
fn window_filter(window: &objc2_screen_capture_kit::SCWindow) -> Retained<SCContentFilter> {
    // SAFETY: a new filter of a window the system listed.
    unsafe { SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), window) }
}

/// A filter of a whole display.
#[cfg(target_os = "macos")]
fn display_filter(display: &objc2_screen_capture_kit::SCDisplay) -> Retained<SCContentFilter> {
    // SAFETY: a new filter of a display the system listed.
    unsafe {
        SCContentFilter::initWithDisplay_excludingWindows(
            SCContentFilter::alloc(),
            display,
            &objc2_foundation::NSArray::new(),
        )
    }
}

/// What the system says of the picture in `sample` under `key`.
pub(crate) fn frame_info(
    sample: &CMSampleBuffer,
    key: &SCStreamFrameInfo,
) -> Option<CFRetained<CFType>> {
    // SAFETY: the sample is alive, and its attachments are dictionaries
    // with CFString keys, which an NSString key is too.
    unsafe {
        let all = sample.sample_attachments_array(false)?;
        let all: &CFArray<CFDictionary<CFString, CFType>> = all.cast_unchecked();
        all.get(0)?.get(&*(&raw const *key).cast::<CFString>())
    }
}

/// What a failed ScreenCaptureKit call means, by SCStreamErrorCode.
pub(crate) fn refused(error: Option<&NSError>) -> Error {
    match error.map(|e| e.code()) {
        // UserDeclined
        Some(-3801) => Error::Permission,
        // NoCaptureSource: no display or window left to capture.
        Some(-3815) => Error::NoWindow,
        // UserStopped, and SystemStoppedStream
        Some(-3817 | -3821) => Error::Stopped,
        Some(code) => Error::System(code as i32),
        None => Error::System(-1),
    }
}

/// The size in pixels of what `filter` shows now.
pub(crate) fn size_of(filter: &SCContentFilter) -> (u32, u32) {
    // SAFETY: the filter's info, read once; `filter_of` or the picker
    // opened the window server connection that it needs.
    #[cfg(target_os = "macos")]
    let (rect, scale) = unsafe {
        let info = objc2_screen_capture_kit::SCShareableContent::infoForFilter(filter);
        (info.contentRect(), f64::from(info.pointPixelScale()))
    };
    // SAFETY: plain reads of the filter the picker gave.
    #[cfg(target_os = "ios")]
    let (rect, scale) = unsafe { (filter.contentRect(), f64::from(filter.pointPixelScale())) };
    let pixels = |points: f64| (points * scale).round() as u32;
    (pixels(rect.size.width), pixels(rect.size.height))
}

/// A stream of the system's, which stops as this drops. That waits for the
/// system's answer.
pub(crate) struct Stream<T> {
    stream: Retained<SCStream>,
    /// The stream does not retain its output, so this does, until after the
    /// stream stops.
    _tap: Retained<T>,
}

// SAFETY: a stream may be stopped from any thread, and a tap's ivars may be
// used from any, as the system calls it from its own.
unsafe impl<T> Send for Stream<T> {}

impl<T> Stream<T> {
    /// Starts `stream`, whose output is `tap`.
    pub(crate) fn start(stream: Retained<SCStream>, tap: Retained<T>) -> Result<Self, Error> {
        // Made first, so that its drop stops a start with no answer in
        // time, which the system may still carry out.
        let this = Self { stream, _tap: tap };
        // SAFETY: the stream is alive.
        answer(|done| unsafe { this.stream.startCaptureWithCompletionHandler(Some(done)) })??;
        Ok(this)
    }
}

impl<T> Drop for Stream<T> {
    fn drop(&mut self) {
        // SAFETY: the stream is alive.
        let _ = answer(|done| unsafe { self.stream.stopCaptureWithCompletionHandler(Some(done)) });
    }
}

#[cfg(target_os = "macos")]
pub(crate) use mac::Capture;

/// A Mac's capture, which starts and ends with its encoder.
#[cfg(target_os = "macos")]
mod mac {
    use std::sync::Arc;

    use super::*;
    use objc2::DefinedClass;
    use objc2_core_foundation::{CFNumber, CGRect};
    use objc2_core_graphics::CGRectMakeWithDictionaryRepresentation;
    use objc2_screen_capture_kit::{
        SCStreamConfiguration, SCStreamDelegate, SCStreamFrameInfoContentRect,
        SCStreamFrameInfoContentScale, SCStreamFrameInfoScaleFactor, SCStreamOutput,
        SCStreamOutputType,
    };

    use crate::encode::Layers;
    use crate::resize::Resize;

    struct Tap {
        layers: Arc<Layers>,
        resize: Resize,
    }

    define_class!(
        // SAFETY: NSObject has no subclassing rules, and Tap does not
        // implement Drop.
        #[unsafe(super(NSObject))]
        #[name = "HowlVideoTap"]
        #[ivars = Tap]
        struct TapObject;

        unsafe impl NSObjectProtocol for TapObject {}

        unsafe impl SCStreamOutput for TapObject {
            #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
            fn output(
                &self,
                _stream: &SCStream,
                sample: &CMSampleBuffer,
                kind: SCStreamOutputType,
            ) {
                if kind != SCStreamOutputType::Screen {
                    return;
                }
                // SAFETY: the sample is alive for the call.
                let (image, pts) =
                    unsafe { (sample.image_buffer(), sample.presentation_time_stamp()) };
                // A frame with no change carries no picture.
                if let Some(image) = image {
                    if let Some(size) = shown(sample) {
                        self.ivars().resize.shown(size);
                    }
                    self.ivars().layers.encode(&image, pts);
                }
            }
        }

        unsafe impl SCStreamDelegate for TapObject {
            #[unsafe(method(stream:didStopWithError:))]
            fn stopped(&self, _stream: &SCStream, error: &NSError) {
                self.ivars().layers.fail(refused(Some(error)));
            }
        }
    );

    /// The size in pixels of the whole source that `sample` shows, which a
    /// larger source is scaled down from; `None` where the system does not
    /// say.
    pub(crate) fn shown(sample: &CMSampleBuffer) -> Option<(u32, u32)> {
        // SAFETY: plain reads of the frameworks' constants, and of a
        // dictionary that describes a rectangle.
        unsafe {
            let number = |key| {
                frame_info(sample, key)?
                    .downcast::<CFNumber>()
                    .ok()?
                    .as_f64()
            };
            let rect = frame_info(sample, SCStreamFrameInfoContentRect)?;
            let rect = rect.downcast::<CFDictionary>().ok()?;
            let mut shown = CGRect::default();
            if !CGRectMakeWithDictionaryRepresentation(Some(&rect), &mut shown) {
                return None;
            }
            let scale = number(SCStreamFrameInfoScaleFactor)?;
            let shrunk = number(SCStreamFrameInfoContentScale).filter(|s| *s > 0.0)?;
            let pixels = |points: f64| (points / shrunk * scale).round() as u32;
            Some((pixels(shown.size.width), pixels(shown.size.height)))
        }
    }

    /// Ends as it drops. A late or failed stop proves nothing about the
    /// frames: one may still come, to a layers the tap keeps alive and whose
    /// output the encoder closed first.
    pub(crate) struct Capture {
        _stream: Stream<TapObject>,
    }

    impl Capture {
        /// Starts capturing what `filter` shows at `width` x `height`, at
        /// most `fps` pictures a second, into `layers`, and tells
        /// `resize` the size of what each one shows.
        pub(crate) fn start(
            filter: &SCContentFilter,
            (width, height): (u32, u32),
            fps: u32,
            layers: Arc<Layers>,
            resize: Resize,
        ) -> Result<Self, Error> {
            // SAFETY: each object is alive and used as ScreenCaptureKit says.
            unsafe {
                let config = SCStreamConfiguration::new();
                config.setWidth(width as usize);
                config.setHeight(height as usize);
                config.setPixelFormat(crate::buffer::NV12);
                config.setMinimumFrameInterval(objc2_core_media::CMTime::new(1, fps as i32));
                config.setShowsCursor(true);
                // One more than the fewest it takes, as the encoder keeps the
                // last picture.
                config.setQueueDepth(4);
                let tap = TapObject::alloc().set_ivars(Tap { layers, resize });
                let tap: Retained<TapObject> = msg_send![super(tap), init];
                let stream = SCStream::initWithFilter_configuration_delegate(
                    SCStream::alloc(),
                    filter,
                    &config,
                    Some(ProtocolObject::from_ref(&*tap)),
                );
                stream
                    .addStreamOutput_type_sampleHandlerQueue_error(
                        ProtocolObject::from_ref(&*tap),
                        SCStreamOutputType::Screen,
                        None,
                    )
                    .map_err(|e| Error::System(e.code() as i32))?;
                Stream::start(stream, tap).map(|stream| Self { _stream: stream })
            }
        }
    }
}

/// Calls `call` with a completion handler and waits for its answer.
fn answer(
    call: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>),
) -> Result<Result<(), Error>, Error> {
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let done = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: the system lends the error for the call.
        let result = match unsafe { error.as_ref() } {
            None => Ok(()),
            error => Err(refused(error)),
        };
        let _ = tx.lock().unwrap().send(result);
    });
    call(&done);
    wait(&rx)
}

/// What the user picks: the source, `None` when they close the picker,
/// or why it could not open.
type Picking = Box<dyn FnOnce(Result<Option<Pick>, Error>) + Send>;

/// The source the picker gave last, with its filter. A capture of it
/// lists none of the screen's content, so the user's pick is all the
/// consent it needs.
static PICKED: Mutex<Option<(Source, Found)>> = Mutex::new(None);

/// The newest pick's observer. The picker may hold it weakly, so it lives
/// here until the next pick, never ending inside its own callback.
static PICKING: Mutex<Option<Retained<Picker>>> = Mutex::new(None);

define_class!(
    // SAFETY: NSObject has no subclassing rules, and the ivars do not
    // implement Drop.
    #[unsafe(super(NSObject))]
    #[name = "HowlSharePicker"]
    #[ivars = Mutex<Option<Picking>>]
    struct Picker;

    unsafe impl NSObjectProtocol for Picker {}

    unsafe impl SCContentSharingPickerObserver for Picker {
        #[unsafe(method(contentSharingPicker:didCancelForStream:))]
        fn cancelled(&self, _picker: &SCContentSharingPicker, _stream: Option<&SCStream>) {
            self.answer(Ok(None));
        }

        #[unsafe(method(contentSharingPicker:didUpdateWithFilter:forStream:))]
        fn picked(
            &self,
            _picker: &SCContentSharingPicker,
            filter: &SCContentFilter,
            _stream: Option<&SCStream>,
        ) {
            self.answer(remember(filter).map(Some));
        }

        #[unsafe(method(contentSharingPickerStartDidFailWithError:))]
        fn failed(&self, error: &NSError) {
            self.answer(Err(refused(Some(error))));
        }
    }
);

impl Picker {
    /// The first answer ends the pick: the picker stops showing and
    /// telling this observer.
    fn answer(&self, answer: Result<Option<Pick>, Error>) {
        let Some(done) = self.ivars().lock().unwrap().take() else {
            return;
        };
        // SAFETY: the shared picker lives for the process, and this
        // observer is alive for the call.
        unsafe {
            let picker = SCContentSharingPicker::sharedPicker();
            picker.removeObserver(ProtocolObject::from_ref(self));
            picker.setActive(false);
        }
        done(answer);
    }
}

/// Whether this device has the system's picker: from iOS 27 on, and from
/// macOS 15.2, the first whose filter names what the user picked.
pub fn picks_screen() -> bool {
    let picker = AnyClass::get(c"SCContentSharingPicker").is_some();
    #[cfg(target_os = "macos")]
    let picker = picker
        && AnyClass::get(c"SCContentFilter").is_some_and(|filter| {
            filter.responds_to(objc2::sel!(includedWindows))
                && filter.responds_to(objc2::sel!(includedDisplays))
        });
    picker
}

/// Shows the system's picker of one window or one display to share, on a
/// phone its whole screen. `done` gets the pick, or `None` once the user
/// closes the picker, on a thread of the system's; a newer pick ends this
/// one with `None`. Unsupported where `picks_screen` is false.
pub fn pick(done: impl FnOnce(Result<Option<Pick>, Error>) + Send + 'static) {
    if !picks_screen() {
        return done(Err(Error::Unsupported));
    }
    #[cfg(target_os = "macos")]
    connect();
    let done: Picking = Box::new(done);
    let observer = Picker::alloc().set_ivars(Mutex::new(Some(done)));
    // SAFETY: NSObject's init, on an object this thread allocated.
    let observer: Retained<Picker> = unsafe { msg_send![super(observer), init] };
    let older = PICKING.lock().unwrap().replace(observer.clone());
    if let Some(older) = older {
        older.answer(Ok(None));
    }
    // SAFETY: each object is alive and used as ScreenCaptureKit says.
    unsafe {
        let picker = SCContentSharingPicker::sharedPicker();
        // A phone's picker offers its screen alone, with no settings.
        #[cfg(target_os = "macos")]
        {
            use objc2_screen_capture_kit::{
                SCContentSharingPickerConfiguration, SCContentSharingPickerMode,
            };

            let config = SCContentSharingPickerConfiguration::new();
            config.setAllowedPickerModes(
                SCContentSharingPickerMode::SingleWindow
                    | SCContentSharingPickerMode::SingleDisplay,
            );
            // The share keeps what was picked; another pick is another
            // share.
            config.setAllowsChangingSelectedContent(false);
            picker.setDefaultConfiguration(&config);
        }
        picker.addObserver(ProtocolObject::from_ref(&*observer));
        picker.setActive(true);
        picker.present();
    }
}

/// What the picked `filter` shows, kept with it for the capture.
fn remember(filter: &SCContentFilter) -> Result<Pick, Error> {
    let source = picked(filter)?;
    *PICKED.lock().unwrap() = Some((source.clone(), Found(filter.retain())));
    Ok(Pick {
        source,
        size: size_of(filter),
    })
}

/// A phone's picker gives its own screen. Each pick has its number, so
/// that `held` starts a new capture for a new pick.
#[cfg(target_os = "ios")]
fn picked(_: &SCContentFilter) -> Result<Source, Error> {
    use std::sync::atomic::{AtomicU32, Ordering};

    static PICKS: AtomicU32 = AtomicU32::new(0);
    Ok(Source::Screen(PICKS.fetch_add(1, Ordering::Relaxed)))
}

#[cfg(target_os = "macos")]
fn picked(filter: &SCContentFilter) -> Result<Source, Error> {
    use objc2_screen_capture_kit::SCShareableContentStyle;

    // SAFETY: plain reads of the filter the system lends, which has them
    // where `picks_screen` lets a pick start.
    let source = unsafe {
        match filter.style() {
            SCShareableContentStyle::Window => {
                (filter.includedWindows().firstObject()).map(|w| Source::Window(w.windowID()))
            }
            SCShareableContentStyle::Display => {
                (filter.includedDisplays().firstObject()).map(|d| Source::Screen(d.displayID()))
            }
            _ => None,
        }
    };
    source.ok_or(Error::Unsupported)
}

/// As `none::LISTS_SOURCES` says: once the user lets the app record the
/// screen, which the first list asks them.
#[cfg(target_os = "macos")]
pub const LISTS_SOURCES: bool = true;

/// What a share may show now: each display, then each app window on
/// screen. Menu bar items and other windows above the apps' layer are
/// left out.
#[cfg(target_os = "macos")]
pub(crate) fn listed() -> Result<Vec<crate::Shareable>, Error> {
    use crate::Shareable;

    content(|content| {
        // SAFETY: plain reads of the content the system lends.
        let (displays, windows) = unsafe { (content.displays(), content.windows()) };
        let main = objc2_core_graphics::CGMainDisplayID();
        let displays = displays.iter().map(|d| {
            // SAFETY: as above.
            let id = unsafe { d.displayID() };
            Shareable {
                source: Source::Screen(id),
                app: String::new(),
                title: String::new(),
                size: size_of(&display_filter(&d)),
                main: id == main,
            }
        });
        let windows = (windows.iter())
            // SAFETY: as above.
            .filter(|w| unsafe { w.isOnScreen() && w.windowLayer() == 0 })
            .map(|w| {
                // SAFETY: as above.
                let (title, app) = unsafe { (w.title(), w.owningApplication()) };
                Shareable {
                    // SAFETY: as above.
                    source: Source::Window(unsafe { w.windowID() }),
                    // SAFETY: as above.
                    app: app
                        .map_or_else(String::new, |a| unsafe { a.applicationName() }.to_string()),
                    title: title.map_or_else(String::new, |t| t.to_string()),
                    size: size_of(&window_filter(&w)),
                    main: false,
                }
            });
        Ok(displays.chain(windows).collect())
    })
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::sync::Arc;

    use objc2_foundation::ns_string;

    use super::*;
    use crate::encode::Compressor;
    use crate::resize::Resize;
    use crate::size::fit;
    use crate::{Codec, sources};

    /// Each listed display and window has the size its share starts at,
    /// and none is empty, even while the system keeps a 0×0 window on
    /// screen.
    #[test]
    fn each_listed_source_has_the_size_its_share_starts_at() {
        let sources = sources().expect("this process may record the screen");
        assert!(!sources.is_empty());
        for s in sources {
            // A window may close after the list.
            if let Ok(filter) = filter_of(&s.source) {
                assert_eq!(s.size, size_of(&filter.0), "{s:?}");
                assert!(s.size.0 > 0 && s.size.1 > 0, "{s:?}");
            }
        }
    }

    #[test]
    fn a_stream_that_the_user_or_the_system_stops_did_not_fail() {
        for code in [-3817, -3821] {
            let error = NSError::new(code, ns_string!("SCStreamErrorDomain"));
            let means = refused(Some(&error));
            assert!(matches!(means, Error::Stopped), "{code}: {means:?}");
        }
    }

    /// A frame tells the size of the whole source, whatever the size of the
    /// stream it was scaled to, as the stream keeps the size it began with
    /// while the source changes its own.
    #[test]
    fn a_frame_tells_the_size_of_its_source_at_any_size_of_the_stream() {
        let sources = sources().expect("this process may record the screen");
        let layout = crate::Layout {
            fps: 60,
            bitrate: None,
            boxes: vec![None],
        };
        let screen = (sources.iter()).find(|s| matches!(s.source, Source::Screen(_)));
        let window = (sources.iter()).find(|s| {
            // Larger than the smallest a stream is scaled to below.
            matches!(s.source, Source::Window(_)) && s.size.0 > 400 && s.size.1 > 400
        });
        let listed = [screen, window].map(|s| s.expect("a display and a window on screen"));
        for s in listed {
            let filter = filter_of(&s.source).unwrap();
            let (width, height) = s.size;
            for stream in [
                (width, height),
                (width / 2, height / 2),
                (width / 2, height),
                (width + 200, height + 400),
            ] {
                let layers = Compressor::layers((640, 360), Codec::H264, &layout, |_| {}).unwrap();
                let (tx, sizes) = channel();
                let resize = Resize::told(move |size| {
                    let _ = tx.send(size);
                });
                let _capture = Capture::start(&filter.0, stream, 60, layers, resize).unwrap();
                let (w, h) = sizes.recv_timeout(ANSWER).expect("a frame");
                let near = w.abs_diff(width) <= 8 && h.abs_diff(height) <= 8;
                assert!(near, "{:?} {:?} in {stream:?}: {w}x{h}", s.source, s.size);
            }
        }
    }

    /// What shows that the capture runs, whatever the window shows, is
    /// that it holds the layers its output feeds.
    #[test]
    fn a_window_capture_keeps_its_output_until_it_stops() {
        let sources = sources().expect("this process may record the screen");
        let window = (sources.into_iter())
            .find(|s| matches!(s.source, Source::Window(_)))
            .expect("a window on screen");
        let filter = filter_of(&window.source).unwrap();
        let (width, height) = size_of(&filter.0);
        let (width, height) = fit(f64::from(width), f64::from(height), None, Codec::H264);
        let layout = crate::Layout {
            fps: 60,
            bitrate: None,
            boxes: vec![None],
        };
        let layers = Compressor::layers((width, height), Codec::H264, &layout, |_| {}).unwrap();
        let resize = Resize::nothing();
        let capture =
            Capture::start(&filter.0, (width, height), 60, layers.clone(), resize).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(Arc::strong_count(&layers), 2, "the output lives on");
        drop(capture);
        assert_eq!(Arc::strong_count(&layers), 1, "and goes with the capture");
    }
}
