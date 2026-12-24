//! A phone's screen, captured once from the share's start to its end,
//! across the encoders that come and go as watchers do. Apple does not say
//! that a second stream may start on one pick of the user's, so a share
//! never asks for one: the picture and the sound both come from this one.
//! Built for a Mac's tests as well, where the same calls run.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
#[cfg(target_os = "ios")]
use objc2_core_foundation::CFNumber;
use objc2_core_foundation::CFRetained;
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::CVPixelBuffer;
use objc2_foundation::NSError;
#[cfg(target_os = "ios")]
use objc2_screen_capture_kit::SCStreamFrameInfo;
use objc2_screen_capture_kit::{
    SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamOutput, SCStreamOutputType,
};

use crate::encode::Layers;
use crate::screen::{Found, Stream, filter_of, refused, size_of};
use crate::size::fit;
use crate::sound::{Ear, listen};
use crate::upright::{self, Turn, Upright};
use crate::{Codec, Error, Source, lock};

/// How long an encoder waits for the capture to start: the old one's stop
/// and the new one's start each take the system 5 s at most.
const START: Duration = Duration::from_secs(10);

/// SCStreamErrorFailedToStartAudioCapture.
const NO_SOUND: i32 = -3818;

type Stopped = Box<dyn FnOnce(Error) + Send>;

enum Phase {
    Starting,
    /// The stream, held for its drop, which stops it.
    Running(#[allow(dead_code)] Stream<Tap>),
    Ended(Error),
}

/// The capture that the share holds.
struct Shot {
    source: Source,
    /// Each capture's own, as a stream may tell of itself after the next
    /// one took its place.
    number: u64,
    /// The size of a picture that stands upright, as last found.
    size: (u32, u32),
    turner: Upright,
    phase: Phase,
    /// Told once if the capture ends by itself.
    stopped: Option<Stopped>,
    /// The newest picture, for an encoder that comes while the screen is
    /// still and gives no next one.
    last: Option<Shown>,
    /// The running encoder's.
    layers: Weak<Layers>,
    /// The running hearing's.
    ear: Weak<Mutex<Ear>>,
}

struct Shown {
    image: CFRetained<CVPixelBuffer>,
    /// How it still has to turn to stand upright.
    turn: Option<Turn>,
    at: CMTime,
}
// SAFETY: a captured picture is not changed once it came, and any thread
// may release it.
unsafe impl Send for Shown {}

impl Shot {
    /// Keeps the newest picture. The running encoder's layers, and the
    /// picture they take, upright: none of another size, as once the phone
    /// turned.
    fn picture(
        &mut self,
        shown: Shown,
    ) -> Option<(Arc<Layers>, Option<CFRetained<CVPixelBuffer>>)> {
        self.last = Some(shown);
        // A turn costs the battery, so a picture that no one sees stays as
        // it came.
        let layers = self.layers.upgrade()?;
        let size = self.size;
        let image = self.upright().map(|(image, _)| image);
        Some((layers, image.filter(|_| self.size == size)))
    }

    /// The newest picture, upright, and its time. Its size is the capture's
    /// from now on.
    fn upright(&mut self) -> Option<(CFRetained<CVPixelBuffer>, CMTime)> {
        let last = self.last.as_mut()?;
        // One the system does not turn shows as it came.
        let turned = (last.turn.take()).and_then(|turn| self.turner.turn(&last.image, turn));
        if let Some(turned) = turned {
            last.image = turned;
        }
        self.size = upright::size_of(&last.image);
        Some((last.image.clone(), last.at))
    }
}

static SHOT: Mutex<Option<Shot>> = Mutex::new(None);
/// Each change of the shot's phase, for an encoder that waits for it.
static CHANGED: Condvar = Condvar::new();

/// Runs `job` after those before it, on the one thread that starts and
/// stops streams: the system takes its time for each, and an old stream
/// stops before the next one starts.
fn in_turn(job: impl FnOnce() + Send + 'static) {
    static JOBS: OnceLock<Sender<Box<dyn FnOnce() + Send>>> = OnceLock::new();
    let jobs = JOBS.get_or_init(|| {
        let (jobs, rx) = channel::<Box<dyn FnOnce() + Send>>();
        thread::spawn(move || rx.into_iter().for_each(|job| job()));
        jobs
    });
    let _ = jobs.send(Box::new(job));
}

fn is_held(number: u64) -> bool {
    lock(&SHOT).as_ref().is_some_and(|s| s.number == number)
}

/// Captures the screen that `goal` names until it names another source or
/// none. See the crate's `hold`.
pub fn hold(goal: Option<&Source>, stopped: impl FnOnce(Error) + Send + 'static) {
    static NUMBERS: AtomicU64 = AtomicU64::new(0);

    let want = goal.filter(|s| matches!(s, Source::Screen(_)));
    let mut shot = lock(&SHOT);
    if let Some(s) = shot.as_mut().filter(|s| Some(&s.source) == want) {
        if let Phase::Ended(e) = s.phase {
            drop(shot);
            stopped(e);
        } else {
            s.stopped = Some(Box::new(stopped));
        }
        return;
    }
    let old = shot.take();
    CHANGED.notify_all();
    let Some(source) = want else {
        drop(shot);
        if old.is_some() {
            in_turn(move || drop(old));
        }
        return;
    };
    let number = NUMBERS.fetch_add(1, Ordering::Relaxed);
    *shot = Some(Shot {
        source: source.clone(),
        number,
        size: (0, 0),
        turner: Upright::default(),
        phase: Phase::Starting,
        stopped: Some(Box::new(stopped)),
        last: None,
        layers: Weak::new(),
        ear: Weak::new(),
    });
    drop(shot);
    let source = source.clone();
    in_turn(move || {
        drop(old);
        // The share may have ended while the old stream stopped.
        if !is_held(number) {
            return;
        }
        let started = filter_of(&source).and_then(|filter| start(&filter, number));
        let mut shot = lock(&SHOT);
        let Some(s) = shot.as_mut().filter(|s| s.number == number) else {
            // The share ended meanwhile; the stream goes outside the lock,
            // as its last picture may wait for it.
            drop(shot);
            return drop(started);
        };
        match started {
            // It may have ended by itself already.
            Ok(_) if matches!(s.phase, Phase::Ended(_)) => {}
            Ok((stream, size)) => {
                s.phase = Phase::Running(stream);
                // A picture that came already told its own.
                if s.last.is_none() {
                    s.size = size;
                }
                CHANGED.notify_all();
            }
            Err(e) => {
                drop(shot);
                ended(number, e);
            }
        }
    });
}

/// The capture `number` ended by itself, or did not start.
fn ended(number: u64, error: Error) {
    let mut shot = lock(&SHOT);
    let Some(s) = shot.as_mut().filter(|s| s.number == number) else {
        return;
    };
    if matches!(s.phase, Phase::Ended(_)) {
        return;
    }
    let old = std::mem::replace(&mut s.phase, Phase::Ended(error));
    let (stopped, layers) = (s.stopped.take(), s.layers.upgrade());
    CHANGED.notify_all();
    drop(shot);
    // Not on the stream's own thread, which its stop may wait for.
    in_turn(move || drop(old));
    if let Some(layers) = layers {
        layers.fail(error);
    }
    if let Some(stopped) = stopped {
        stopped(error);
    }
}

/// The layers that `make` makes for the captured size get the pictures of
/// `source` from now on, the newest one at once, until they are dropped,
/// or until a picture of another size ends them with `Error::Turned`.
/// Waits for the capture to start.
pub(crate) fn show(
    source: &Source,
    make: impl FnOnce((u32, u32)) -> Result<Arc<Layers>, Error>,
) -> Result<Arc<Layers>, Error> {
    let waits = |shot: &mut Option<Shot>| {
        (shot.as_ref()).is_some_and(|s| s.source == *source && matches!(s.phase, Phase::Starting))
    };
    let (mut shot, _) = CHANGED
        .wait_timeout_while(lock(&SHOT), START, waits)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let size = match shot.as_mut().filter(|s| s.source == *source) {
        Some(s) => match s.phase {
            Phase::Running(_) => {
                s.upright();
                s.size
            }
            Phase::Ended(e) => return Err(e),
            Phase::Starting => return Err(Error::System(-1)),
        },
        None => return Err(Error::Stopped),
    };
    drop(shot);
    let layers = make(size)?;
    let mut shot = lock(&SHOT);
    let running = |s: &&mut Shot| s.source == *source && matches!(s.phase, Phase::Running(_));
    let s = shot.as_mut().filter(running).ok_or(Error::Stopped)?;
    s.layers = Arc::downgrade(&layers);
    let last = s.upright();
    if s.size != size {
        // The phone turned while they were made.
        drop(shot);
        layers.fail(Error::Turned);
        return Ok(layers);
    }
    // Under the lock, so that the next picture comes after it.
    if let Some((image, at)) = last {
        layers.encode(&image, at);
    }
    Ok(layers)
}

/// Hands on the share's sound until dropped.
pub struct Hearing {
    /// Held for its drop.
    _ear: Arc<Mutex<Ear>>,
}

/// As `none::hear` says: all that the phone's apps play.
pub fn hear(source: &Source, out: impl FnMut(&[f32]) + Send + 'static) -> Result<Hearing, Error> {
    let ear = Arc::new(Mutex::new(Ear::new(out)));
    let mut shot = lock(&SHOT);
    let s = (shot.as_mut().filter(|s| s.source == *source)).ok_or(Error::Stopped)?;
    s.ear = Arc::downgrade(&ear);
    Ok(Hearing { _ear: ear })
}

define_class!(
    // SAFETY: NSObject has no subclassing rules, and the ivars do not
    // implement Drop.
    #[unsafe(super(NSObject))]
    #[name = "HowlHeldTap"]
    // The number of its capture.
    #[ivars = u64]
    struct Tap;

    unsafe impl NSObjectProtocol for Tap {}

    unsafe impl SCStreamOutput for Tap {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            let number = self.ivars();
            if kind == SCStreamOutputType::Audio {
                let shot = lock(&SHOT);
                let ours = shot.as_ref().filter(|s| s.number == *number);
                let ear = ours.and_then(|s| s.ear.upgrade());
                drop(shot);
                if let Some(ear) = ear {
                    // SAFETY: an audio sample, alive for the call.
                    unsafe { listen(&mut lock(&ear), sample) };
                }
                return;
            }
            if kind != SCStreamOutputType::Screen {
                return;
            }
            // SAFETY: the sample is alive for the call.
            let (image, at) = unsafe { (sample.image_buffer(), sample.presentation_time_stamp()) };
            // A frame with no change carries no picture.
            let Some(image) = image else {
                return;
            };
            let turn = Turn::of(orientation(sample));
            let mut shot = lock(&SHOT);
            let ours = shot.as_mut().filter(|s| s.number == *number);
            let shows = ours.and_then(|s| s.picture(Shown { image, turn, at }));
            drop(shot);
            match shows {
                Some((layers, Some(image))) => layers.encode(&image, at),
                Some((layers, None)) => layers.fail(Error::Turned),
                None => {}
            }
        }
    }

    unsafe impl SCStreamDelegate for Tap {
        #[unsafe(method(stream:didStopWithError:))]
        fn stopped(&self, _stream: &SCStream, error: &NSError) {
            ended(*self.ivars(), refused(Some(error)));
        }
    }
);

/// Which way up the picture in `sample` is, by CGImagePropertyOrientation:
/// 1 for one that is upright, or where the system does not say.
#[cfg(target_os = "ios")]
fn orientation(sample: &CMSampleBuffer) -> i32 {
    unsafe extern "C" {
        // iOS has it as long as ScreenCaptureKit; the bindings do not.
        static SCStreamFrameInfoVideoOrientation: &'static SCStreamFrameInfo;
    }
    // SAFETY: the framework, which runs this stream, sets its constants
    // before any code runs and never changes them.
    let key = unsafe { SCStreamFrameInfoVideoOrientation };
    crate::screen::frame_info(sample, key)
        .and_then(|v| v.downcast::<CFNumber>().ok())
        .and_then(|n| n.as_i32())
        .unwrap_or(1)
}

/// A Mac's displays stand upright.
#[cfg(target_os = "macos")]
fn orientation(_: &CMSampleBuffer) -> i32 {
    1
}

/// Captures what `filter` shows, and its sound, at the largest size any
/// encoder takes, which each scales down from. A share whose sound the
/// system refuses goes on without it.
fn start(filter: &Found, number: u64) -> Result<(Stream<Tap>, (u32, u32)), Error> {
    match run(filter, number, true) {
        Err(Error::System(NO_SOUND)) => run(filter, number, false),
        started => started,
    }
}

fn run(filter: &Found, number: u64, sound: bool) -> Result<(Stream<Tap>, (u32, u32)), Error> {
    let (width, height) = size_of(&filter.0);
    // H.264 takes the least of every codec.
    let size = fit(f64::from(width), f64::from(height), None, Codec::H264);
    // SAFETY: each object is alive and used as ScreenCaptureKit says.
    unsafe {
        let config = SCStreamConfiguration::new();
        config.setWidth(size.0 as usize);
        config.setHeight(size.1 as usize);
        if sound {
            crate::sound::ask(&config);
        }
        let tap = Tap::alloc().set_ivars(number);
        let tap: Retained<Tap> = msg_send![super(tap), init];
        let stream = SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            &filter.0,
            &config,
            Some(ProtocolObject::from_ref(&*tap)),
        );
        for kind in [SCStreamOutputType::Screen, SCStreamOutputType::Audio] {
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*tap),
                    kind,
                    None,
                )
                .map_err(|e| Error::System(e.code() as i32))?;
        }
        Ok((Stream::start(stream, tap)?, size))
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::ptr::NonNull;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use objc2_core_video::CVPixelBufferPool;

    use super::*;
    use crate::encode::Compressor;
    use crate::{Layout, sources};

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < end, "{what}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// The encoder that ran is told, and the next one gets the turned
    /// size, and the picture, which a still screen gives only once.
    #[test]
    fn a_picture_of_a_turned_phone_ends_the_encoder_and_waits_for_the_next() {
        let layout = Layout {
            fps: 60,
            bitrate: None,
            boxes: vec![None],
        };
        let layers = |size| Compressor::layers(size, Codec::H264, &layout, |_| {}).unwrap();
        let (portrait, side) = ((360, 640), (640, 360));
        // As the capture gives each, the phone turned or not.
        let picture = |turn| {
            let image = layers(portrait).pool().unwrap();
            let mut made = std::ptr::null_mut();
            // SAFETY: the pool is alive, and a new buffer comes retained.
            let image = unsafe {
                let to = NonNull::from(&mut made);
                assert_eq!(CVPixelBufferPool::create_pixel_buffer(None, &image, to), 0);
                CFRetained::from_raw(NonNull::new(made).unwrap())
            };
            // SAFETY: a plain value.
            let at = unsafe { CMTime::new(0, 60) };
            Shown { image, turn, at }
        };
        let running = layers(portrait);
        let mut shot = Shot {
            source: Source::Screen(1),
            number: 0,
            size: portrait,
            turner: Upright::default(),
            phase: Phase::Starting,
            stopped: None,
            last: None,
            layers: Arc::downgrade(&running),
            ear: Weak::new(),
        };
        let turned = Some(Turn::Clockwise);
        // The size of what the encoder takes.
        let takes = |shot: &mut Shot, turn| {
            let (_, image) = shot.picture(picture(turn))?;
            Some(image.map(|image| upright::size_of(&image)))
        };
        let kept = |shot: &Shot| shot.last.as_ref().map(|s| upright::size_of(&s.image));
        assert_eq!(takes(&mut shot, None), Some(Some(portrait)));
        assert_eq!(takes(&mut shot, turned), Some(None));
        assert_eq!((shot.size, kept(&shot)), (side, Some(side)));
        let next = layers(side);
        shot.layers = Arc::downgrade(&next);
        assert_eq!(takes(&mut shot, turned), Some(Some(side)));
        // No one watches, so nothing turns until the next encoder comes.
        drop(next);
        assert_eq!(takes(&mut shot, turned), None);
        assert_eq!(kept(&shot), Some(portrait), "as it came");
        let (image, _) = shot.upright().unwrap();
        assert_eq!((shot.size, upright::size_of(&image)), (side, side));
    }

    fn number() -> Option<u64> {
        lock(&SHOT).as_ref().map(|s| s.number)
    }

    /// Encoders come and go over one capture, which each gets a keyframe
    /// from at once, though the screen may be still, and the sound comes
    /// from it too. It ends with the share alone.
    #[test]
    fn encoders_come_and_go_over_one_capture() {
        let screen = (sources()
            .expect("this process may record the screen")
            .into_iter())
        .map(|s| s.source)
        .find(|s| matches!(s, Source::Screen(_)))
        .expect("a display");
        let layout = Layout {
            fps: 60,
            bitrate: None,
            boxes: vec![Some((1280, 720))],
        };
        hold(Some(&screen), |e| panic!("the capture ended: {e}"));
        let first = number();
        for run in 0..3 {
            let keys = Arc::new(AtomicUsize::new(0));
            let into = keys.clone();
            let layers = show(&screen, |size| {
                Compressor::layers(size, Codec::H264, &layout, move |f| {
                    if f.is_ok_and(|f| f.frame.keyframe) {
                        into.fetch_add(1, Ordering::Relaxed);
                    }
                })
            })
            .unwrap();
            until("a keyframe", || keys.load(Ordering::Relaxed) > 0);
            layers.close();
            drop(layers);
            hold(Some(&screen), |e| panic!("the capture ended: {e}"));
            assert_eq!(number(), first, "run {run}");
        }
        let heard = Arc::new(AtomicUsize::new(0));
        let into = heard.clone();
        let hearing = hear(&screen, move |pcm| {
            into.fetch_add(pcm.len(), Ordering::Relaxed);
        })
        .unwrap();
        until("the sound", || heard.load(Ordering::Relaxed) > 0);
        hold(None, |_| {});
        assert!(matches!(
            show(&screen, |_| unreachable!()),
            Err(Error::Stopped)
        ));
        drop(hearing);
        assert!(hear(&screen, |_| {}).is_err());
        // A share that ends as it starts leaves no stream behind.
        hold(Some(&screen), |e| panic!("the capture ended: {e}"));
        hold(None, |_| {});
        let (done, all) = channel();
        in_turn(move || done.send(()).unwrap());
        all.recv_timeout(START).unwrap();
        assert!(lock(&SHOT).is_none());
    }
}
