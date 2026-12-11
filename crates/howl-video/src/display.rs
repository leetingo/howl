//! A screen a watched share or the preview shows on: an
//! AVSampleBufferDisplayLayer that shows decoded IOSurfaces with no copy,
//! on iOS the watch's also in picture in picture.

use std::ptr::NonNull;
use std::sync::{Arc, Mutex, MutexGuard};

use objc2::MainThreadMarker;
use objc2::rc::Retained;
#[cfg(target_os = "macos")]
use objc2_app_kit::NSView as View;
use objc2_av_foundation::{
    AVLayerVideoGravityResizeAspect, AVQueuedSampleBufferRendering,
    AVQueuedSampleBufferRenderingStatus, AVSampleBufferDisplayLayer, AVSampleBufferVideoRenderer,
};
use objc2_core_foundation::{CFArray, CFBoolean, CFMutableDictionary, CFRetained, CFString};
use objc2_core_media::{
    CMSampleBuffer, CMSampleTimingInfo, CMVideoFormatDescriptionCreateForImageBuffer,
    kCMSampleAttachmentKey_DisplayImmediately, kCMTimeInvalid,
};
use objc2_core_video::CVPixelBuffer;
#[cfg(target_os = "ios")]
use objc2_ui_kit::UIView as View;

use crate::buffer::Picture;

/// Shows pictures in a view. The view lives on the main thread; the feed
/// it gives shows pictures from any thread.
pub struct Screen {
    view: Retained<View>,
    feed: Shown,
}

/// Shows pictures on a screen, from any thread.
#[derive(Clone)]
pub struct Shown {
    renderer: Arc<Renderer>,
    #[cfg(target_os = "ios")]
    pip: Option<Arc<crate::pip::Pip>>,
}

/// The layer's renderer, taken on the main thread. The SDK says it takes
/// samples from a background thread (AVSampleBufferDisplayLayer.h) but
/// marks it NS_SWIFT_NONSENDABLE, so one thread at a time uses it.
struct Renderer(Mutex<Retained<AVSampleBufferVideoRenderer>>);
// SAFETY: as above; the mutex keeps the uses apart.
unsafe impl Send for Renderer {}
unsafe impl Sync for Renderer {}

impl Screen {
    pub fn new(mtm: MainThreadMarker) -> Self {
        Self::made(mtm, false)
    }

    /// A screen that goes on in picture in picture once the app goes to
    /// the background with it in view, where the device has that.
    #[cfg(target_os = "ios")]
    pub fn with_pip(mtm: MainThreadMarker) -> Self {
        Self::made(mtm, true)
    }

    fn made(mtm: MainThreadMarker, pip: bool) -> Self {
        #[cfg(not(target_os = "ios"))]
        let _ = pip;
        let (view, layer) = layer_view(mtm);
        // SAFETY: a new layer, set up on the main thread before any other
        // thread sees it.
        let renderer = unsafe {
            if let Some(gravity) = AVLayerVideoGravityResizeAspect {
                layer.setVideoGravity(gravity);
            }
            layer.sampleBufferRenderer()
        };
        Self {
            view,
            feed: Shown {
                renderer: Arc::new(Renderer(Mutex::new(renderer))),
                #[cfg(target_os = "ios")]
                pip: pip
                    .then(|| crate::pip::Pip::new(mtm, &layer))
                    .flatten()
                    .map(Arc::new),
            },
        }
    }

    pub fn view(&self) -> Retained<View> {
        self.view.clone()
    }

    pub fn feed(&self) -> Shown {
        self.feed.clone()
    }
}

impl Shown {
    /// Shows `picture` at once, in place of the one before.
    pub fn show(&self, picture: &Picture) {
        let Some(sample) = sample_of(&picture.0) else {
            return;
        };
        let renderer = self.renderer();
        // SAFETY: the renderer and the sample are alive.
        unsafe {
            if renderer.status() == AVQueuedSampleBufferRenderingStatus::Failed {
                renderer.flush();
            }
            renderer.enqueueSampleBuffer(&sample);
        }
    }

    /// Shows nothing until the next picture; the watch ended, so picture
    /// in picture ends too.
    pub fn clear(&self) {
        #[cfg(target_os = "ios")]
        if let Some(pip) = &self.pip {
            pip.stop();
        }
        // SAFETY: the renderer is alive.
        unsafe {
            self.renderer()
                .flushWithRemovalOfDisplayedImage_completionHandler(true, None)
        };
    }

    pub(crate) fn renderer(&self) -> MutexGuard<'_, Retained<AVSampleBufferVideoRenderer>> {
        crate::lock(&self.renderer.0)
    }
}

/// A layer-hosting view: the display layer is the view's own layer, so it
/// follows the frame the UI gives the view.
#[cfg(target_os = "macos")]
fn layer_view(mtm: MainThreadMarker) -> (Retained<View>, Retained<AVSampleBufferDisplayLayer>) {
    let view = View::new(mtm);
    // SAFETY: a plain new layer.
    let layer = unsafe { AVSampleBufferDisplayLayer::new() };
    view.setLayer(Some(&layer));
    view.setWantsLayer(true);
    (view, layer)
}

/// A UIView's layer is the one its class names, and the view sizes it, so
/// the display layer comes from a subclass that names it.
#[cfg(target_os = "ios")]
fn layer_view(mtm: MainThreadMarker) -> (Retained<View>, Retained<AVSampleBufferDisplayLayer>) {
    use objc2::MainThreadOnly as _;
    // SAFETY: UIView's plain initializer.
    let view: Retained<LayerView> = unsafe { objc2::msg_send![LayerView::alloc(mtm), init] };
    let layer = (view.layer().downcast())
        .unwrap_or_else(|_| unreachable!("the class names AVSampleBufferDisplayLayer"));
    (Retained::into_super(view), layer)
}

#[cfg(target_os = "ios")]
objc2::define_class!(
    // SAFETY: a UIView subclass with no state of its own, which only
    // names its layer's class.
    #[unsafe(super(View, objc2_ui_kit::UIResponder, objc2::runtime::NSObject))]
    #[thread_kind = objc2::MainThreadOnly]
    #[name = "HowlScreenView"]
    struct LayerView;

    impl LayerView {
        #[unsafe(method(layerClass))]
        fn layer_class() -> &'static objc2::runtime::AnyClass {
            <AVSampleBufferDisplayLayer as objc2::ClassType>::class()
        }
    }
);

/// A sample that holds `image` and that the layer shows on arrival.
fn sample_of(image: &CVPixelBuffer) -> Option<CFRetained<CMSampleBuffer>> {
    // SAFETY: each out pointer is valid, and each object comes retained.
    unsafe {
        let mut format = std::ptr::null();
        let status =
            CMVideoFormatDescriptionCreateForImageBuffer(None, image, NonNull::from(&mut format));
        let format = CFRetained::from_raw(NonNull::new(format.cast_mut()).filter(|_| status == 0)?);
        let mut timing = CMSampleTimingInfo {
            duration: kCMTimeInvalid,
            presentationTimeStamp: kCMTimeInvalid,
            decodeTimeStamp: kCMTimeInvalid,
        };
        let mut sample = std::ptr::null_mut();
        let status = CMSampleBuffer::create_ready_with_image_buffer(
            None,
            image,
            &format,
            NonNull::from(&mut timing),
            NonNull::from(&mut sample),
        );
        let sample = CFRetained::from_raw(NonNull::new(sample).filter(|_| status == 0)?);
        let all = sample.sample_attachments_array(true)?;
        let all: CFRetained<CFArray<CFMutableDictionary<CFString, CFBoolean>>> =
            CFRetained::cast_unchecked(all);
        all.get(0)?.set(
            kCMSampleAttachmentKey_DisplayImmediately,
            CFBoolean::new(true),
        );
        Some(sample)
    }
}
