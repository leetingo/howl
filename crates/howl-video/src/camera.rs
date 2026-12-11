//! A phone's camera as a share's source: an AVCaptureSession whose 420f
//! pictures go straight into an encoder made at their size, upright as
//! the phone is held. Once their size changes, as the phone turns between
//! portrait and landscape, the encoder ends with `Error::Turned`. The
//! system stops the camera of an app in the background; the client
//! pauses the share there and drops the camera with its encoder.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceInput,
    AVCaptureDevicePosition, AVCaptureDeviceRotationCoordinator,
    AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureOutput, AVCaptureSession,
    AVCaptureSessionPreset1280x720, AVCaptureVideoDataOutput,
    AVCaptureVideoDataOutputSampleBufferDelegate, AVMediaType, AVMediaTypeVideo,
};
use objc2_core_media::CMSampleBuffer;
use objc2_core_video::{
    CVPixelBufferGetHeight, CVPixelBufferGetWidth, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
};
use objc2_foundation::{NSDictionary, NSString};

use crate::buffer::{dict, key, num};
use crate::encode::Layers;
use crate::shape::{Shape, Step};
use crate::{Error, Lens};

fn video() -> Option<&'static AVMediaType> {
    // SAFETY: a framework constant.
    unsafe { AVMediaTypeVideo }
}

/// The camera of `lens`, else the other one: a device with one camera
/// still shares it.
fn device(lens: Lens) -> Option<Retained<AVCaptureDevice>> {
    let other = match lens {
        Lens::Front => Lens::Back,
        Lens::Back => Lens::Front,
    };
    facing(lens).or_else(|| facing(other))
}

fn facing(lens: Lens) -> Option<Retained<AVCaptureDevice>> {
    let position = match lens {
        Lens::Front => AVCaptureDevicePosition::Front,
        Lens::Back => AVCaptureDevicePosition::Back,
    };
    // SAFETY: a plain query with framework constants.
    unsafe {
        AVCaptureDevice::defaultDeviceWithDeviceType_mediaType_position(
            AVCaptureDeviceTypeBuiltInWideAngleCamera,
            video(),
            position,
        )
    }
}

/// What says how the phone is held, by gravity, for `device`'s pictures.
fn coordinator(device: &AVCaptureDevice) -> Retained<AVCaptureDeviceRotationCoordinator> {
    // SAFETY: a video device, and no preview.
    unsafe {
        AVCaptureDeviceRotationCoordinator::initWithDevice_previewLayer(
            AVCaptureDeviceRotationCoordinator::alloc(),
            device,
            None,
        )
    }
}

/// How far the device's pictures turn to stand upright as the phone is
/// held now: 0, 90, 180 or 270 degrees.
fn upright(coordinator: &AVCaptureDeviceRotationCoordinator) -> u32 {
    // SAFETY: a plain read.
    let degrees = unsafe { coordinator.videoRotationAngleForHorizonLevelCapture() };
    ((degrees.round() as i64).rem_euclid(360) as u32 + 45) / 90 % 4 * 90
}

/// How many cameras a camera share switches among: two where the front
/// and the back lens open different cameras, none on a simulator.
pub fn cameras() -> usize {
    match (device(Lens::Front), device(Lens::Back)) {
        (Some(front), Some(back)) if front != back => 2,
        (None, None) => 0,
        _ => 1,
    }
}

/// Asks the user, the first time, to let the app use the camera. `done`
/// gets the answer once, on a thread of the system's when it asked.
pub fn allow_camera(done: impl FnOnce(Result<(), Error>) + Send + 'static) {
    let Some(video) = video() else {
        return done(Err(Error::Unsupported));
    };
    // SAFETY: a plain query.
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(video) } {
        AVAuthorizationStatus::Authorized => done(Ok(())),
        AVAuthorizationStatus::NotDetermined => {
            let done = Mutex::new(Some(done));
            let answer = RcBlock::new(move |granted: Bool| {
                if let Some(done) = done.lock().unwrap().take() {
                    done(if granted.as_bool() {
                        Ok(())
                    } else {
                        Err(Error::Permission)
                    });
                }
            });
            // SAFETY: the system keeps the block until it answers.
            unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(video, &answer) };
        }
        _ => done(Err(Error::Permission)),
    }
}

struct Tap {
    coordinator: Retained<AVCaptureDeviceRotationCoordinator>,
    /// The turn the connection gives the pictures now.
    turn: AtomicU32,
    shape: Mutex<Shape<Arc<Layers>>>,
    /// Where the first picture's size goes, to make the encoder at.
    first: SyncSender<(u32, u32)>,
}

define_class!(
    // SAFETY: NSObject has no subclassing rules, and Tap does not
    // implement Drop.
    #[unsafe(super(NSObject))]
    #[name = "HowlCameraTap"]
    #[ivars = Tap]
    struct CameraTap;

    unsafe impl NSObjectProtocol for CameraTap {}

    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for CameraTap {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn output(
            &self,
            _output: &AVCaptureOutput,
            sample: &CMSampleBuffer,
            connection: &AVCaptureConnection,
        ) {
            let tap = self.ivars();
            let turn = upright(&tap.coordinator);
            if turn != tap.turn.load(Ordering::Relaxed) {
                // A quarter turn changes the size of the pictures to come,
                // which ends the encoder.
                // SAFETY: the connection is alive for the call.
                unsafe {
                    if connection.isVideoRotationAngleSupported(f64::from(turn)) {
                        connection.setVideoRotationAngle(f64::from(turn));
                        tap.turn.store(turn, Ordering::Relaxed);
                    }
                }
            }
            // SAFETY: the sample is alive for the call.
            let (image, pts) = unsafe { (sample.image_buffer(), sample.presentation_time_stamp()) };
            let Some(image) = image else {
                return;
            };
            let size = (
                CVPixelBufferGetWidth(&image),
                CVPixelBufferGetHeight(&image),
            );
            let size = (size.0 as u32, size.1 as u32);
            let step = crate::lock(&tap.shape).picture(size);
            match step {
                // The start that waits for it may have given up.
                Step::Make(size) => {
                    let _ = tap.first.try_send(size);
                }
                Step::Encode(layers) => layers.encode(&image, pts),
                Step::End(layers) => layers.fail(Error::Turned),
                Step::Drop => {}
            }
        }
    }
);

/// A running camera, until dropped.
pub(crate) struct Camera {
    session: Retained<AVCaptureSession>,
    /// The output holds its delegate weakly.
    tap: Retained<CameraTap>,
}

// SAFETY: a session may be stopped from any thread.
unsafe impl Send for Camera {}

impl Camera {
    /// The preset gives 30 frames a second on every iPhone.
    pub(crate) const FPS: u32 = 30;
    /// How long a running camera may take to give its first picture.
    const FIRST: Duration = Duration::from_secs(3);

    /// Starts `lens`, which the user let the app use, into the layers
    /// `make` makes at the size of its first picture, and blocks until
    /// that picture comes: some hundreds of milliseconds.
    pub(crate) fn start(
        lens: Lens,
        make: impl FnOnce((u32, u32)) -> Result<Arc<Layers>, Error>,
    ) -> Result<(Self, Arc<Layers>), Error> {
        let video = video().ok_or(Error::Unsupported)?;
        // SAFETY: a plain query.
        let status = unsafe { AVCaptureDevice::authorizationStatusForMediaType(video) };
        if status != AVAuthorizationStatus::Authorized {
            return Err(Error::Permission);
        }
        let device = device(lens).ok_or(Error::Unsupported)?;
        let format = num(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange as i32);
        let settings = dict(&[(key!(kCVPixelBufferPixelFormatTypeKey), format.as_ref())]);
        let (first, sized) = sync_channel(1);
        // SAFETY: each object is alive and used as AVFoundation says, all
        // on this one thread until the session runs.
        let camera = unsafe {
            let input = AVCaptureDeviceInput::deviceInputWithDevice_error(&device)
                .map_err(|e| Error::System(e.code() as i32))?;
            let session = AVCaptureSession::new();
            session.beginConfiguration();
            session.setSessionPreset(AVCaptureSessionPreset1280x720);
            let output = AVCaptureVideoDataOutput::new();
            // A CFDictionary of CFStrings is an NSDictionary of NSStrings.
            let settings = &*(&raw const *settings).cast::<NSDictionary<NSString, AnyObject>>();
            output.setVideoSettings(Some(settings));
            output.setAlwaysDiscardsLateVideoFrames(true);
            let coordinator = coordinator(&device);
            let turn = upright(&coordinator);
            let tap = CameraTap::alloc().set_ivars(Tap {
                coordinator,
                turn: AtomicU32::new(turn),
                shape: Mutex::new(Shape::Waiting),
                first,
            });
            let tap: Retained<CameraTap> = msg_send![super(tap), init];
            let queue = DispatchQueue::new("app.howl.camera", None);
            output
                .setSampleBufferDelegate_queue(Some(ProtocolObject::from_ref(&*tap)), Some(&queue));
            let fits = session.canAddInput(&input) && session.canAddOutput(&output);
            if fits {
                session.addInput(&input);
                session.addOutput(&output);
                if let Some(connection) = output.connectionWithMediaType(video)
                    && connection.isVideoRotationAngleSupported(f64::from(turn))
                {
                    connection.setVideoRotationAngle(f64::from(turn));
                }
            }
            session.commitConfiguration();
            if !fits {
                return Err(Error::Unsupported);
            }
            session.startRunning();
            Self { session, tap }
        };
        let size = sized
            .recv_timeout(Self::FIRST)
            .map_err(|_| Error::Stopped)?;
        let layers = make(size)?;
        crate::lock(&camera.tap.ivars().shape).made(size, layers.clone());
        Ok((camera, layers))
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        // SAFETY: the session is alive; this blocks until it stops.
        unsafe { self.session.stopRunning() };
    }
}
