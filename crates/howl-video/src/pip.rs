//! Picture in picture on iOS: the screen's own display layer goes on
//! showing a watched share, small over other apps, once the app goes to
//! the background while the share shows.

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, MainThreadMarker, define_class, msg_send, sel};
use objc2_av_foundation::AVSampleBufferDisplayLayer;
use objc2_av_kit::{
    AVPictureInPictureController, AVPictureInPictureControllerContentSource,
    AVPictureInPictureSampleBufferPlaybackDelegate,
};
use objc2_core_media::{
    CMTime, CMTimeRange, CMVideoDimensions, kCMTimeNegativeInfinity, kCMTimePositiveInfinity,
};
use objc2_foundation::NSObjectNSThreadPerformAdditions;

define_class!(
    // SAFETY: NSObject has no subclassing rules, and the class has no
    // state.
    #[unsafe(super(NSObject))]
    #[name = "HowlPipPlayback"]
    struct Playback;

    unsafe impl NSObjectProtocol for Playback {}

    // A share is live, so it never pauses, seeks or skips.
    unsafe impl AVPictureInPictureSampleBufferPlaybackDelegate for Playback {
        #[unsafe(method(pictureInPictureController:setPlaying:))]
        fn set_playing(&self, _: &AVPictureInPictureController, _: bool) {}

        #[unsafe(method(pictureInPictureControllerTimeRangeForPlayback:))]
        fn time_range(&self, _: &AVPictureInPictureController) -> CMTimeRange {
            // SAFETY: framework constants.
            unsafe {
                CMTimeRange {
                    start: kCMTimeNegativeInfinity,
                    duration: kCMTimePositiveInfinity,
                }
            }
        }

        #[unsafe(method(pictureInPictureControllerIsPlaybackPaused:))]
        fn paused(&self, _: &AVPictureInPictureController) -> bool {
            false
        }

        #[unsafe(method(pictureInPictureController:didTransitionToRenderSize:))]
        fn resized(&self, _: &AVPictureInPictureController, _: CMVideoDimensions) {}

        /// The call goes on under the small picture.
        #[unsafe(method(pictureInPictureControllerShouldProhibitBackgroundAudioPlayback:))]
        fn prohibits_audio(&self, _: &AVPictureInPictureController) -> bool {
            false
        }

        #[unsafe(method(pictureInPictureController:skipByInterval:completionHandler:))]
        fn skip(
            &self,
            _: &AVPictureInPictureController,
            _: CMTime,
            done: &block2::DynBlock<dyn Fn()>,
        ) {
            done.call(());
        }
    }
);

/// A layer's picture in picture, while it lives.
pub(crate) struct Pip {
    controller: Retained<AVPictureInPictureController>,
    /// The content source holds its delegate weakly.
    _playback: Retained<Playback>,
}

// SAFETY: the controller is used from other threads only through
// `performSelectorOnMainThread:`, which any thread may send.
unsafe impl Send for Pip {}
unsafe impl Sync for Pip {}

impl Pip {
    /// Picture in picture for `layer`, which starts by itself when the app
    /// goes to the background with the layer on screen; `None` where the
    /// device has none.
    pub(crate) fn new(_: MainThreadMarker, layer: &AVSampleBufferDisplayLayer) -> Option<Self> {
        // SAFETY: AVKit's documented initializers and setters, on the
        // main thread; they return nil only where PiP is unsupported,
        // which is checked first.
        unsafe {
            if !AVPictureInPictureController::isPictureInPictureSupported() {
                return None;
            }
            let playback: Retained<Playback> = msg_send![Playback::alloc(), init];
            let content =
                AVPictureInPictureControllerContentSource::initWithSampleBufferDisplayLayer_playbackDelegate(
                    AVPictureInPictureControllerContentSource::alloc(),
                    layer,
                    ProtocolObject::from_ref(&*playback),
                );
            let controller = AVPictureInPictureController::initWithContentSource(
                AVPictureInPictureController::alloc(),
                &content,
            );
            controller.setCanStartPictureInPictureAutomaticallyFromInline(true);
            Some(Self {
                controller,
                _playback: playback,
            })
        }
    }

    /// Ends picture in picture, from any thread: the share it showed ended.
    pub(crate) fn stop(&self) {
        // SAFETY: an NSObject method that any thread may send, which
        // calls the controller's documented stop on the main thread.
        unsafe {
            self.controller
                .performSelectorOnMainThread_withObject_waitUntilDone(
                    sel!(stopPictureInPicture),
                    None,
                    false,
                );
        }
    }
}
