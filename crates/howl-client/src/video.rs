//! The video device the client shares and watches with, behind a trait so
//! tests run lanes with no hardware.

use std::sync::{Arc, Mutex, MutexGuard, Once};

use howl_proto::{Codec, Codecs, MAX_FRAGMENT, MAX_FRAGMENTS};

use crate::view::{Lens, Pick, ShareProblem, ShareSource, Shareable, Still, UserId};

pub use howl_video::Shows;

mod turning;

use turning::Turning;

/// One encoded frame, as the codec gives it and a lane carries it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoFrame {
    pub codec: Codec,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

/// One encoded frame of one layer of a share, and the size of its
/// picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerFrame {
    /// 0 is the largest.
    pub layer: u8,
    pub size: (u32, u32),
    pub frame: VideoFrame,
}

pub use howl_video::Layout;

/// What an encoding hands on, besides the problem that ends it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Made {
    /// How many layers it runs, the top one first, once it started and
    /// each time it starts again. It may come after the frames it counts.
    Layers(usize),
    /// It starts again into the same output, as its source took a new
    /// shape: each layer starts over, running, at the encoder's own
    /// bitrate, with a keyframe that may be of a new size. Nothing of the
    /// encoder before it follows.
    Again,
    Frame(LayerFrame),
}

/// Where an encoding's output goes, from any thread: what it made, then
/// at most one problem, which ends it.
pub type Captured = Box<dyn FnMut(Result<Made, ShareProblem>) + Send>;

/// What the user picked to share, from any thread: the source and its
/// size, `None` when they closed the picker, or why it could not open.
pub type Picked = Box<dyn FnOnce(Result<Option<Pick>, ShareProblem>) + Send>;

/// Where a share's sound goes, from any thread: 48 kHz stereo f32, left
/// and right interleaved, in chunks of any whole number of frames.
pub type Heard = Box<dyn FnMut(&[f32]) + Send>;

/// What this device may share besides a window: a phone's own screen or
/// its camera. A desktop picks its screens and windows in the picker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CanShare {
    pub screen: bool,
    /// Whether a screen or window share carries the sound it plays. A
    /// camera's share never does.
    pub sound: bool,
    /// How many cameras a camera share switches among: none, one, or a
    /// front and a back.
    pub cameras: usize,
    /// The system is too old to share on any device (Windows before build
    /// 20348), so the app names the system that shares.
    pub system_too_old: bool,
}

/// Why the system ended a capture that the device holds, from any thread.
pub type Stopped = Box<dyn FnOnce(ShareProblem) + Send>;

/// What a watch's decoder calls when it needs a keyframe, from any
/// thread: for each frame that fails, as `decode` takes it or later in
/// the decoder, and on Android for each new surface of the screen, which
/// shows nothing until a keyframe.
pub type Failed = Box<dyn Fn() + Send + Sync>;

/// The client's video device. A link's task calls `encodes`, `decodes`,
/// `watch` and what they return, which must not block for long. Starting
/// and stopping a capture may: the link calls `share`, and drops what it
/// returns, on a thread of its own. So may the first `encodes`, which the
/// client calls on a thread of its own before a link gets a share. Each
/// default neither shares nor watches.
pub trait Video: Send + Sync + 'static {
    /// Shows the system's picker of what to share, from the front end's
    /// UI thread; `done` gets the answer once, later. A newer pick ends
    /// one still open with `None`.
    fn pick(&self, done: Picked) {
        done(Err(ShareProblem::Unsupported));
    }
    /// Asks the user, the first time, to let the app use the camera;
    /// `done` gets `lens` once it may, from any thread.
    fn camera(&self, _lens: Lens, done: Picked) {
        done(Err(ShareProblem::Unsupported));
    }
    /// Asked as the app starts, so it starts an encoder only where the
    /// system cannot tell without one.
    fn can_share(&self) -> CanShare {
        CanShare::default()
    }
    /// What may be shared now, each screen and then each window, for the
    /// app's own picker on a device whose system has none. `None` where
    /// the system shows its picker, through `pick`.
    fn sources(&self) -> Option<Result<Vec<Shareable>, ShareProblem>> {
        None
    }
    /// One picture of `source` as it is now, scaled down to fit
    /// `largest` pixels, for its tile in the app's picker. It may take a
    /// while, so it runs on a thread of its own. `None` where the device
    /// takes none.
    fn still(&self, _source: &ShareSource, _largest: (u32, u32)) -> Option<Still> {
        None
    }
    /// The picture of `frame`, a keyframe of this user's own share, scaled
    /// down to fit `largest` pixels. It may take a while, so it runs on a
    /// thread of its own. `None` where the device cannot decode it.
    fn still_of(&self, _frame: &VideoFrame, _largest: (u32, u32)) -> Option<Still> {
        None
    }
    fn encodes(&self) -> Codecs {
        Codecs::default()
    }
    fn decodes(&self) -> Codecs {
        Codecs::default()
    }
    /// How many layers a share encodes at most, each a smaller picture of
    /// the same source.
    fn layers(&self) -> usize {
        1
    }
    /// The most pictures a second a share sends.
    fn most_fps(&self) -> u32 {
        60
    }
    /// The most bytes a watch keeps to go back in, on an app that lets
    /// the user move where a watch plays. Only then does a watch keep up
    /// to the last minute, and ask for the keyframes that bound what a
    /// seek decodes.
    fn rewinds(&self) -> Option<usize> {
        None
    }
    /// Starts capturing `source` and encoding it as `codec` in the layers
    /// of `layout`, until the encoding is dropped. A lower layer that
    /// does not start is left out, with those below it, as `Made::Layers`
    /// may tell. Each layer's first frame is a keyframe.
    fn share(
        &self,
        _source: &ShareSource,
        _layout: &Layout,
        _codec: Codec,
        _out: Captured,
    ) -> Result<Box<dyn Encoding>, ShareProblem> {
        Err(ShareProblem::Unsupported)
    }
    /// A decoder for `sharer`'s frames, which shows what it decodes on
    /// the screen of `Shows::Watch` and calls `failed` when it needs a
    /// keyframe.
    fn watch(&self, _sharer: UserId, failed: Failed) -> Box<dyn Decoding> {
        Box::new(Refuse(failed))
    }
    /// A decoder for this user's own frames, as they go to the watchers,
    /// which shows on the screen of `Shows::Preview`, beside any watch,
    /// and calls `failed` when it needs a keyframe.
    fn preview(&self, failed: Failed) -> Box<dyn Decoding> {
        Box::new(Refuse(failed))
    }
    /// Starts capturing the sound `source` plays, but not this app's own,
    /// so the call's voices do not go back to it; until what it returns is
    /// dropped. `None` where the device cannot: the share goes on silent.
    /// Called, and dropped, where `share` is.
    fn hear(&self, _source: &ShareSource, _out: Heard) -> Option<Box<dyn Send>> {
        None
    }
    /// Tells the device what this user shares, on any server, from the
    /// request to its end, also while a link is down: `goal`. A device
    /// that holds a capture across its encoders, as Android holds the
    /// screen the user let it record, holds it while `goal` names it. If
    /// the system ends that capture first, `stopped` gets why, once.
    fn hold(&self, _goal: Option<&ShareSource>, _stopped: Stopped) {}
}

pub trait Encoding: Send {
    /// Makes the next frame of `layer` a keyframe.
    fn keyframe(&self, layer: u8);
    /// Encodes the next frames of `layer` at about `bps` bits per second,
    /// at most what the encoder gives the picture's size. By default the
    /// encoder keeps its own.
    fn bitrate(&self, _layer: u8, _bps: u32) {}
    /// A paused layer makes no frames until it goes on; by default each
    /// layer always runs.
    fn pause(&self, _layer: u8, _paused: bool) {}
}

pub trait Decoding: Send {
    /// Starts decoding `frame`, to show. After a frame failed, the next
    /// frame it can take is a keyframe.
    fn decode(&mut self, frame: VideoFrame);
    /// Starts decoding `frame` as `decode` does, but shows nothing of it:
    /// a seek passes the frames from a keyframe to the one it shows.
    /// `false` when the decoder is too busy to take it now; it took
    /// nothing.
    fn skim(&mut self, frame: VideoFrame) -> bool;
}

/// No video: it neither shares nor watches.
impl Video for () {}

struct Refuse(Failed);

impl Decoding for Refuse {
    fn decode(&mut self, _: VideoFrame) {
        (self.0)();
    }

    fn skim(&mut self, _: VideoFrame) -> bool {
        (self.0)();
        true
    }
}

// The device's decoders take a frame as large as the wire carries.
const _: () = assert!(howl_video::MAX_FRAME == MAX_FRAGMENTS as usize * MAX_FRAGMENT);
// A share's sound is captured at the rate the Opus encoder takes.
const _: () = assert!(howl_video::SOUND_RATE == howl_audio::SAMPLE_RATE);

/// This device's capture, codecs and screens, through howl-video.
pub struct DeviceVideo {
    screens: Screens<howl_video::Picture, howl_video::Decoder>,
    /// The one codec it encodes with, if it is held to one. It decodes
    /// that one and H.264.
    only: Option<Codec>,
    rewinds: Option<usize>,
}

impl DeviceVideo {
    /// The pictures of each screen's newest decoder go to `show`, with
    /// the screen. When that decoder's watch or preview ends, `clear`
    /// empties its screen.
    pub fn new(
        show: impl Fn(Shows, howl_video::Picture) + Send + Sync + 'static,
        clear: impl Fn(Shows) + Send + Sync + 'static,
    ) -> Self {
        Self {
            screens: Screens::new(show, clear),
            only: None,
            rewinds: None,
        }
    }

    /// For an app that lets the user move where a watch plays: a watch
    /// keeps at most `cap` bytes to go back in.
    pub fn rewinding(self, cap: usize) -> Self {
        Self {
            rewinds: Some(cap),
            ..self
        }
    }

    /// Holds it to `codec`, where the device has it.
    pub fn only(self, codec: Option<Codec>) -> Self {
        Self {
            only: codec,
            ..self
        }
    }

    fn has(&self, codec: Codec, device: fn(howl_video::Codec) -> bool) -> bool {
        self.only.is_none_or(|only| only == codec) && device(to_device(codec))
    }

    fn decoding(&self, shows: Shows, failed: Failed) -> DeviceWatch {
        DeviceWatch {
            watcher: self.screens.of(shows).watch(failed),
            shows,
        }
    }
}

/// The device's screens, one for each of `Shows`: a watch and the preview
/// each decode and show on their own, at once.
struct Screens<P, D>([Arc<Display<P, D>>; Shows::ALL.len()]);

impl<P, D> Screens<P, D> {
    fn new(
        show: impl Fn(Shows, P) + Send + Sync + 'static,
        clear: impl Fn(Shows) + Send + Sync + 'static,
    ) -> Self {
        let (show, clear) = (Arc::new(show), Arc::new(clear));
        Self(Shows::ALL.map(|shows| {
            let (show, clear) = (show.clone(), clear.clone());
            Arc::new(Display::new(
                move |picture| show(shows, picture),
                move || clear(shows),
            ))
        }))
    }

    fn of(&self, shows: Shows) -> &Arc<Display<P, D>> {
        &self.0[shows as usize]
    }
}

/// One screen, which every watch, or every preview of this user's own
/// share, shows on. Only the newest live one decodes and shows: a watch
/// that moves to another server overlaps the old one for a moment, and an
/// Android surface takes one decoder at a time. An older one lets go of
/// its decoder; once every newer one ends, it decodes again from its next
/// keyframe.
struct Display<P, D> {
    show: Box<dyn Fn(P) + Send + Sync>,
    clear: Box<dyn Fn() + Send + Sync>,
    /// A picture shows, and the screen clears, under this lock, so no
    /// picture of a watch shows after its end cleared the screen.
    live: Mutex<Live<D>>,
}

/// The watches that have not ended, oldest first, and the last number
/// given.
struct Live<D> {
    numbered: u64,
    watches: Vec<Slot<D>>,
}

/// One watch's decoder, while it has one, and what asks its sharer for a
/// keyframe.
struct Slot<D> {
    number: u64,
    decoder: Arc<Mutex<Option<D>>>,
    failed: Arc<Failed>,
}

impl<D> Clone for Slot<D> {
    fn clone(&self) -> Self {
        Self {
            number: self.number,
            decoder: self.decoder.clone(),
            failed: self.failed.clone(),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

/// Lets go of the decoder in `slot`. Never under the display's lock: a
/// decoder that ends may wait for a picture on its way to the screen.
fn release<D>(slot: &Slot<D>) {
    let decoder = lock(&slot.decoder).take();
    drop(decoder);
}

impl<P, D> Display<P, D> {
    fn new(
        show: impl Fn(P) + Send + Sync + 'static,
        clear: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            show: Box::new(show),
            clear: Box::new(clear),
            live: Mutex::new(Live {
                numbered: 0,
                watches: Vec::new(),
            }),
        }
    }

    /// Starts a watch, which from now on is the only one that decodes and
    /// shows; `failed` asks its sharer for a keyframe.
    fn watch(self: &Arc<Self>, failed: Failed) -> Watcher<P, D> {
        let mut live = lock(&self.live);
        live.numbered += 1;
        let slot = Slot {
            number: live.numbered,
            decoder: Arc::default(),
            failed: Arc::new(failed),
        };
        let older = live.watches.last().cloned();
        live.watches.push(slot.clone());
        drop(live);
        if let Some(older) = older {
            release(&older);
        }
        Watcher {
            display: self.clone(),
            slot,
        }
    }

    fn is_newest(live: &Live<D>, number: u64) -> bool {
        live.watches.last().is_some_and(|s| s.number == number)
    }
}

/// One watch's place on the screen, until dropped.
struct Watcher<P, D> {
    display: Arc<Display<P, D>>,
    slot: Slot<D>,
}

impl<P: 'static, D: Send + 'static> Watcher<P, D> {
    /// Shows this watch's pictures while it is the newest, from any thread.
    fn shows(&self) -> impl Fn(P) + Send + Sync + 'static {
        let (display, number) = (self.display.clone(), self.slot.number);
        move |picture| {
            let live = lock(&display.live);
            if Display::<P, D>::is_newest(&live, number) {
                (display.show)(picture);
            }
        }
    }

    /// Runs `f` on this watch's decoder, made by `make` if it has none,
    /// while it is the newest watch; an older watch lets go of its
    /// decoder instead.
    fn decode(&self, make: impl FnOnce() -> D, f: impl FnOnce(&mut D)) {
        let mut decoder = lock(&self.slot.decoder);
        if Display::<P, D>::is_newest(&lock(&self.display.live), self.slot.number) {
            f(decoder.get_or_insert_with(make));
        } else {
            let gone = decoder.take();
            drop(decoder);
            drop(gone);
        }
    }
}

impl<P, D> Drop for Watcher<P, D> {
    fn drop(&mut self) {
        // The decoder ends first, so it gives no picture after the clear.
        release(&self.slot);
        let mut live = lock(&self.display.live);
        let newest = Display::<P, D>::is_newest(&live, self.slot.number);
        live.watches.retain(|s| s.number != self.slot.number);
        let back = newest.then(|| live.watches.last().cloned()).flatten();
        if newest {
            (self.display.clear)();
        }
        drop(live);
        // The watch before it shows again from its sharer's next keyframe.
        if let Some(back) = back {
            (back.failed)();
        }
    }
}

/// A watch through this device's decoder, or the preview of this user's
/// own share, on the screen of `shows`.
struct DeviceWatch {
    watcher: Watcher<howl_video::Picture, howl_video::Decoder>,
    shows: Shows,
}

fn to_device(codec: Codec) -> howl_video::Codec {
    match codec {
        Codec::H264 => howl_video::Codec::H264,
        Codec::H265 => howl_video::Codec::H265,
        Codec::Av1 => howl_video::Codec::Av1,
    }
}

/// The size of the picture that `frame`, a keyframe, names in itself.
pub fn size_of(frame: &VideoFrame) -> Option<(u32, u32)> {
    howl_video::keyframe_size(to_device(frame.codec), &frame.data)
}

fn from_device(codec: howl_video::Codec) -> Codec {
    match codec {
        howl_video::Codec::H264 => Codec::H264,
        howl_video::Codec::H265 => Codec::H265,
        howl_video::Codec::Av1 => Codec::Av1,
    }
}

fn to_lens(lens: Lens) -> howl_video::Lens {
    match lens {
        Lens::Front => howl_video::Lens::Front,
        Lens::Back => howl_video::Lens::Back,
    }
}

fn to_source(source: &ShareSource) -> howl_video::Source {
    match *source {
        ShareSource::Window(id) => howl_video::Source::Window(id),
        ShareSource::Screen(id) => howl_video::Source::Screen(id),
        ShareSource::Camera(lens) => howl_video::Source::Camera(to_lens(lens)),
        #[cfg(feature = "measure")]
        ShareSource::Test { width, height, fps } => {
            howl_video::Source::Synthetic { width, height, fps }
        }
    }
}

/// What the user may pick or list: a camera is asked for by its lens,
/// and test pictures are only ever named.
fn from_source(source: howl_video::Source) -> Option<ShareSource> {
    match source {
        howl_video::Source::Window(id) => Some(ShareSource::Window(id)),
        howl_video::Source::Screen(id) => Some(ShareSource::Screen(id)),
        // Not by name: howl-video has test pictures whenever any crate of
        // the build turns on its `measure`, also without this crate's.
        _ => None,
    }
}

fn from_pick(pick: howl_video::Pick) -> Option<Pick> {
    let source = from_source(pick.source)?;
    let (width, height) = pick.size;
    Some(Pick {
        source,
        width,
        height,
    })
}

/// Starts learning, once, which codecs this device encodes: `encodes`
/// starts an encoder of each, some 200 ms in all. Started as the user
/// opens a picker, the share it starts then waits less for it. Not
/// started before: on a Mac what it starts stays in memory until the app
/// ends.
fn learn_encoders() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        std::thread::spawn(|| Codec::BEST_FIRST.map(|c| howl_video::encodes(to_device(c))));
    });
}

// A method with a default counts too: left out, it does nothing, in silence.
#[deny(clippy::missing_trait_methods)]
impl Video for DeviceVideo {
    fn pick(&self, done: Picked) {
        learn_encoders();
        howl_video::pick(move |picked| {
            done(
                picked
                    .map(|p| p.and_then(from_pick))
                    .map_err(|e| problem(e, None)),
            );
        });
    }

    fn camera(&self, lens: Lens, done: Picked) {
        learn_encoders();
        howl_video::allow_camera(move |allowed| {
            done(
                allowed
                    .map(|()| {
                        let (width, height) = howl_video::CAMERA_SIZE;
                        let source = ShareSource::Camera(lens);
                        Some(Pick {
                            source,
                            width,
                            height,
                        })
                    })
                    .map_err(|e| problem(e, Some(&ShareSource::Camera(lens)))),
            );
        });
    }

    fn can_share(&self) -> CanShare {
        let encodes = howl_video::has_encoder(howl_video::Codec::H264);
        // Where the list may ask the user for leave to record the screen,
        // it waits for the press, which then says what is missing.
        let screen = encodes && (howl_video::picks_screen() || howl_video::LISTS_SOURCES);
        CanShare {
            screen,
            sound: screen && howl_video::hears(),
            cameras: if encodes { howl_video::cameras() } else { 0 },
            system_too_old: howl_video::system_too_old(),
        }
    }

    /// Where the system has no picker of its own.
    fn sources(&self) -> Option<Result<Vec<Shareable>, ShareProblem>> {
        learn_encoders();
        let listed = (!howl_video::picks_screen()).then(howl_video::sources)?;
        let all = listed.map_err(|e| problem(e, None)).map(|all| {
            (all.into_iter())
                .filter_map(|s| {
                    let (width, height) = s.size;
                    Some(Shareable {
                        source: from_source(s.source)?,
                        app: s.app,
                        title: s.title,
                        width,
                        height,
                        main: s.main,
                    })
                })
                .collect()
        });
        Some(all)
    }

    fn still(&self, source: &ShareSource, largest: (u32, u32)) -> Option<Still> {
        howl_video::still(&to_source(source)).map(|s| thumbnail(s, largest))
    }

    fn still_of(&self, frame: &VideoFrame, largest: (u32, u32)) -> Option<Still> {
        let frame = howl_video::Frame {
            codec: to_device(frame.codec),
            keyframe: frame.keyframe,
            data: frame.data.clone(),
        };
        howl_video::still_of(&frame).map(|s| thumbnail(s, largest))
    }

    fn encodes(&self) -> Codecs {
        (Codec::BEST_FIRST.into_iter())
            .filter(|c| self.has(*c, howl_video::encodes))
            .collect()
    }

    /// Always H.264 where the device has it: a sharer whose watchers
    /// have no other codec in common sends that, so the server takes no
    /// watcher without it.
    fn decodes(&self) -> Codecs {
        (Codec::BEST_FIRST.into_iter())
            .filter(|&c| {
                let h264 = c == Codec::H264 && howl_video::decodes(to_device(c));
                h264 || self.has(c, howl_video::decodes)
            })
            .collect()
    }

    fn layers(&self) -> usize {
        howl_video::LAYERS
    }

    fn most_fps(&self) -> u32 {
        howl_video::MOST_FPS
    }

    fn share(
        &self,
        source: &ShareSource,
        layout: &Layout,
        codec: Codec,
        out: Captured,
    ) -> Result<Box<dyn Encoding>, ShareProblem> {
        let shows = source.clone();
        let (source, codec, layout) = (to_source(source), to_device(codec), layout.clone());
        let start: turning::Start<howl_video::Encoder> = Arc::new(move |out| {
            let encoder = howl_video::Encoder::start(&source, codec, &layout, out)?;
            let layers = encoder.layers();
            Ok((encoder, layers))
        });
        Ok(Box::new(Turning::start(start, out, shows)?))
    }

    fn hold(&self, goal: Option<&ShareSource>, stopped: Stopped) {
        let shows = goal.cloned();
        howl_video::hold(goal.map(to_source).as_ref(), move |e| {
            stopped(problem(e, shows.as_ref()));
        });
    }

    fn hear(&self, source: &ShareSource, out: Heard) -> Option<Box<dyn Send>> {
        let hearing = howl_video::hear(&to_source(source), out).ok()?;
        Some(Box::new(hearing))
    }

    fn watch(&self, _: UserId, failed: Failed) -> Box<dyn Decoding> {
        Box::new(self.decoding(Shows::Watch, failed))
    }

    fn rewinds(&self) -> Option<usize> {
        self.rewinds
    }

    fn preview(&self, failed: Failed) -> Box<dyn Decoding> {
        Box::new(self.decoding(Shows::Preview, failed))
    }
}

/// `still` as RGBA, shrunk to fit `largest`. Its alpha is dropped: a
/// window's capture may leave it 0, which would show nothing.
fn thumbnail(still: howl_video::Still, largest: (u32, u32)) -> Still {
    let howl_video::Still {
        width,
        height,
        bgra,
    } = still;
    let scale = (f64::from(largest.0) / f64::from(width))
        .min(f64::from(largest.1) / f64::from(height))
        .min(1.0);
    let fits = |side: u32| ((f64::from(side) * scale).round() as u32).max(1);
    let (w, h) = (fits(width), fits(height));
    let bgra = image::RgbaImage::from_raw(width, height, bgra).expect("a whole picture");
    let mut rgba = image::imageops::thumbnail(&bgra, w, h).into_raw();
    for [b, _, r, a] in rgba.as_chunks_mut::<4>().0 {
        std::mem::swap(b, r);
        *a = u8::MAX;
    }
    Still {
        width: w,
        height: h,
        rgba: rgba.into(),
    }
}

/// Why a share of `source` ended, or why a pick or a list failed with
/// none.
fn problem(e: howl_video::Error, source: Option<&ShareSource>) -> ShareProblem {
    match (e, source) {
        (howl_video::Error::Permission, Some(ShareSource::Camera(_))) => ShareProblem::NoCamera,
        (howl_video::Error::Permission, _) => ShareProblem::NoPermission,
        (howl_video::Error::NoWindow, Some(ShareSource::Screen(_))) => ShareProblem::NoScreen,
        (howl_video::Error::NoWindow, _) => ShareProblem::NoWindow,
        (howl_video::Error::Unsupported, _) => ShareProblem::Unsupported,
        (howl_video::Error::Stopped, _) => ShareProblem::Stopped,
        // `Turning` starts an encoder that turned again.
        (
            howl_video::Error::System(_) | howl_video::Error::BadFrame | howl_video::Error::Turned,
            _,
        ) => ShareProblem::Failed,
    }
}

// A method with a default counts too: left out, it does nothing, in silence.
#[deny(clippy::missing_trait_methods)]
impl Encoding for howl_video::Encoder {
    fn keyframe(&self, layer: u8) {
        howl_video::Encoder::keyframe(self, layer);
    }

    fn bitrate(&self, layer: u8, bps: u32) {
        howl_video::Encoder::bitrate(self, layer, bps);
    }

    fn pause(&self, layer: u8, paused: bool) {
        howl_video::Encoder::pause(self, layer, paused);
    }
}

impl DeviceWatch {
    /// Gives `frame` to the device's decoder with `f`, while this watch is
    /// the newest; else it takes it and does nothing.
    fn give(
        &self,
        frame: VideoFrame,
        f: impl FnOnce(&mut howl_video::Decoder, &howl_video::Frame) -> bool,
    ) -> bool {
        let frame = howl_video::Frame {
            codec: to_device(frame.codec),
            keyframe: frame.keyframe,
            data: frame.data,
        };
        let watcher = &self.watcher;
        let make = || {
            let (shows, failed) = (watcher.shows(), watcher.slot.failed.clone());
            howl_video::Decoder::new(self.shows, move |decoded| match decoded {
                Ok(picture) => shows(picture),
                Err(_) => failed(),
            })
        };
        let mut took = true;
        watcher.decode(make, |decoder| took = f(decoder, &frame));
        took
    }
}

impl Decoding for DeviceWatch {
    fn decode(&mut self, frame: VideoFrame) {
        self.give(frame, |decoder, frame| {
            decoder.decode(frame);
            true
        });
    }

    fn skim(&mut self, frame: VideoFrame) -> bool {
        self.give(frame, howl_video::Decoder::skim)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn a_still_shrinks_to_fit_its_tile_in_rgba_and_shows_whole() {
        // Four blue pixels across, two down, with the alpha a window's
        // capture may leave at 0.
        let bgra = [255, 0, 0, 0].repeat(8);
        let still = howl_video::Still {
            width: 4,
            height: 2,
            bgra,
        };
        let small = thumbnail(still, (2, 2));
        assert_eq!((small.width, small.height), (2, 1));
        assert_eq!(*small.rgba, *[0, 0, 255, 255].repeat(2));
        let still = howl_video::Still {
            width: 3,
            height: 1,
            bgra: [0, 255, 0, 9].repeat(3),
        };
        let kept = thumbnail(still, (8, 8));
        assert_eq!((kept.width, kept.height), (3, 1));
    }

    /// The share button shows from `can_share` as the app starts: no
    /// button whose share then fails, and none missing.
    #[test]
    fn a_device_offers_a_screen_share_at_start_exactly_where_its_encoder_starts() {
        let video = DeviceVideo::new(|_, _| {}, |_| {});
        let offered = video.can_share().screen;
        assert_eq!(offered, video.encodes().has(Codec::H264));
    }

    /// It still decodes H.264, without which the server takes no watcher.
    #[test]
    fn a_device_held_to_a_codec_encodes_no_other_and_decodes_h264_too() {
        let all = DeviceVideo::new(|_, _| {}, |_| {});
        for codec in Codec::BEST_FIRST {
            let held = DeviceVideo::new(|_, _| {}, |_| {}).only(Some(codec));
            let of = |codecs: Codecs, these: &[Codec]| {
                (these.iter().copied()).filter(|c| codecs.has(*c)).collect()
            };
            assert_eq!(held.encodes(), of(all.encodes(), &[codec]));
            assert_eq!(held.decodes(), of(all.decodes(), &[codec, Codec::H264]));
        }
    }

    /// What reached a screen: each picture shown, and `None` for each
    /// clear.
    type Screen = Arc<Mutex<Vec<Option<u32>>>>;

    /// A decoder that counts the decoders alive.
    struct Counted(Arc<AtomicUsize>);

    impl Counted {
        fn new(alive: &Arc<AtomicUsize>) -> Self {
            alive.fetch_add(1, Ordering::Relaxed);
            Self(alive.clone())
        }
    }

    impl Drop for Counted {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// A display of numbered pictures, and its screen.
    fn display() -> (Arc<Display<u32, Counted>>, Screen) {
        let screen = Arc::new(Mutex::new(Vec::new()));
        let (shown, cleared) = (screen.clone(), screen.clone());
        let display = Display::new(
            move |p| shown.lock().unwrap().push(Some(p)),
            move || cleared.lock().unwrap().push(None),
        );
        (Arc::new(display), screen)
    }

    /// A watch, and how many keyframes it asked for.
    fn watch(display: &Arc<Display<u32, Counted>>) -> (Watcher<u32, Counted>, Arc<AtomicUsize>) {
        let asked = Arc::new(AtomicUsize::new(0));
        let ask = asked.clone();
        let failed = Box::new(move || {
            ask.fetch_add(1, Ordering::Relaxed);
        });
        (display.watch(failed), asked)
    }

    /// Whether the watch's frame reached its decoder.
    fn decodes(watch: &Watcher<u32, Counted>, alive: &Arc<AtomicUsize>) -> bool {
        let mut decoded = false;
        watch.decode(|| Counted::new(alive), |_| decoded = true);
        decoded
    }

    #[test]
    fn an_older_watch_shows_nothing_once_a_newer_one_starts() {
        let (display, screen) = display();
        let (old, _) = watch(&display);
        old.shows()(1);
        let (new, _) = watch(&display);
        old.shows()(2);
        new.shows()(3);
        assert_eq!(*screen.lock().unwrap(), [Some(1), Some(3)]);
    }

    #[test]
    fn the_end_of_the_last_watch_clears_the_screen() {
        let (display, screen) = display();
        let (watch, _) = watch(&display);
        let late = watch.shows();
        late(1);
        drop(watch);
        late(2);
        assert_eq!(*screen.lock().unwrap(), [Some(1), None]);
    }

    #[test]
    fn the_end_of_an_older_watch_leaves_the_newer_one_on_screen() {
        let (display, screen) = display();
        let (old, _) = watch(&display);
        let (new, _) = watch(&display);
        drop(old);
        new.shows()(1);
        assert_eq!(*screen.lock().unwrap(), [Some(1)]);
    }

    /// A watch on another server stands in for the one before on the
    /// same screen while both live: one decoder at a time, and the older
    /// one's again once the newer ends.
    #[test]
    fn an_older_watch_lets_go_of_its_decoder_and_comes_back_after_the_newer() {
        let (display, screen) = display();
        let alive = Arc::new(AtomicUsize::new(0));
        let (old, asked) = watch(&display);
        assert!(decodes(&old, &alive));
        assert_eq!(alive.load(Ordering::Relaxed), 1);

        let (newer, _) = watch(&display);
        assert_eq!(alive.load(Ordering::Relaxed), 0, "let go at once");
        assert!(!decodes(&old, &alive));
        assert!(decodes(&newer, &alive));
        assert_eq!(alive.load(Ordering::Relaxed), 1, "the newer's only");
        old.shows()(1);
        newer.shows()(2);

        drop(newer);
        assert_eq!(alive.load(Ordering::Relaxed), 0);
        assert_eq!(asked.load(Ordering::Relaxed), 1, "asks for a keyframe");
        assert!(decodes(&old, &alive), "decodes again");
        old.shows()(3);
        assert_eq!(*screen.lock().unwrap(), [Some(2), None, Some(3)]);
    }

    /// What reached each screen: each picture shown with its screen, and
    /// a clear as `None`.
    type Shown = Arc<Mutex<Vec<(Shows, Option<u32>)>>>;

    fn screens() -> (Screens<u32, Counted>, Shown) {
        let shown = Arc::new(Mutex::new(Vec::new()));
        let (pictures, clears) = (shown.clone(), shown.clone());
        let screens = Screens::new(
            move |s, p| pictures.lock().unwrap().push((s, Some(p))),
            move |s| clears.lock().unwrap().push((s, None)),
        );
        (screens, shown)
    }

    /// The preview of this user's share is a picture of its own: the
    /// watch goes on decoding and showing beside it, and neither's end
    /// touches the other.
    #[test]
    fn a_preview_and_a_watch_both_decode_and_show_at_once() {
        let (screens, shown) = screens();
        let alive = Arc::new(AtomicUsize::new(0));
        let (watching, asked) = watch(screens.of(Shows::Watch));
        let (preview, _) = watch(screens.of(Shows::Preview));
        assert!(decodes(&watching, &alive));
        assert!(decodes(&preview, &alive));
        assert_eq!(alive.load(Ordering::Relaxed), 2, "two decoders");
        assert!(decodes(&watching, &alive), "the watch goes on");
        watching.shows()(1);
        preview.shows()(2);

        drop(preview);
        assert_eq!(alive.load(Ordering::Relaxed), 1);
        assert!(decodes(&watching, &alive));
        watching.shows()(3);
        assert_eq!(asked.load(Ordering::Relaxed), 0, "no keyframe needed");
        assert_eq!(
            *shown.lock().unwrap(),
            [
                (Shows::Watch, Some(1)),
                (Shows::Preview, Some(2)),
                (Shows::Preview, None),
                (Shows::Watch, Some(3)),
            ]
        );
    }
}
