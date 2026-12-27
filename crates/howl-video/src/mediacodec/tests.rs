//! The decoder on the device or emulator adb sees (android-test.sh), one
//! test at a time, as each screen's surface is one for the process. An
//! image reader's window stands in for the screen view's surface: it
//! takes the pictures as the view's does, with no copy.

use std::ffi::c_void;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::Duration;

use ndk_sys::{
    AHardwareBuffer_UsageFlags, AIMAGE_FORMATS, AImage, AImage_delete, AImage_getTimestamp,
    AImageReader, AImageReader_ImageListener, AImageReader_acquireNextImage, AImageReader_delete,
    AImageReader_getWindow, AImageReader_newWithUsage, AImageReader_setImageListener,
    ANativeWindow_acquire,
};

use super::*;
use crate::sink::Sink;
use crate::{Screen, Shows};

const WAIT: Duration = Duration::from_secs(5);

/// 20 frames of 320x180, a keyframe first, each after its access unit
/// delimiter, from this Mac's hardware encoders as a Mac shares. Made with:
/// ffmpeg -f lavfi -i testsrc=size=320x180:rate=30 -frames:v 20
///   -pix_fmt yuv420p -c:v h264_videotoolbox -realtime 1 -bf 0 -g 1000
///   -b:v 200k -bsf:v h264_metadata=aud=insert -f h264 h264.264
const H264: &[u8] = include_bytes!("../../tests/h264.264");
/// The same with hevc_videotoolbox, hevc_metadata and -f hevc.
const H265: &[u8] = include_bytes!("../../tests/h265.265");
/// See tests/codec.rs: 20 frames of 160x90, then 4 of 96x64.
const AV1: &[u8] = include_bytes!("../../tests/av1.obu");
const AV1_SMALL: &[u8] = include_bytes!("../../tests/av1-small.obu");
/// See tests/stream.rs: 320x180 in four bars, red, green, blue and gray.
const BARS_709: &[u8] = include_bytes!("../../tests/bars-709.h264");
const BARS_601_FULL: &[u8] = include_bytes!("../../tests/bars-601-full.h264");

/// A stream's frames, each from its access unit delimiter.
fn access_units(codec: Codec, stream: &[u8]) -> Vec<Frame> {
    let delimiter = |unit: &[u8]| match codec {
        Codec::H264 => unit[0] & 0x1f == 9,
        _ => (unit[0] >> 1) & 0x3f == 35,
    };
    let mut frames: Vec<Vec<u8>> = Vec::new();
    for unit in annexb::units(stream) {
        if delimiter(unit) {
            frames.push(Vec::new());
        }
        let frame = frames.last_mut().unwrap();
        frame.extend_from_slice(&[0, 0, 0, 1]);
        frame.extend_from_slice(unit);
    }
    numbered(codec, frames)
}

/// A stream's temporal units, each from its temporal delimiter OBU.
fn temporal_units(stream: &[u8]) -> Vec<Frame> {
    let mut units: Vec<Vec<u8>> = Vec::new();
    for obu in obu::obus(stream).unwrap() {
        if obu.kind == 2 {
            units.push(Vec::new());
        }
        units.last_mut().unwrap().extend_from_slice(obu.bytes);
    }
    numbered(Codec::Av1, units)
}

fn numbered(codec: Codec, frames: Vec<Vec<u8>>) -> Vec<Frame> {
    (frames.into_iter().enumerate())
        .map(|(i, data)| Frame {
            codec,
            keyframe: i == 0,
            data,
        })
        .collect()
}

/// An image reader with the screen view's use, which says the time of
/// each picture drawn into it: the frame's number in its session.
struct Reader {
    reader: *mut AImageReader,
    drawn: Receiver<u64>,
    // The listener's context, alive as long as the reader.
    _sent: Box<Sender<u64>>,
}

impl Reader {
    fn new() -> Self {
        let (sent, drawn) = channel();
        let sent = Box::new(sent);
        let mut reader = null_mut();
        // SAFETY: the reader keeps the listener's context, which lives in
        // the box until the reader is deleted.
        unsafe {
            let made = AImageReader_newWithUsage(
                320,
                180,
                AIMAGE_FORMATS::AIMAGE_FORMAT_PRIVATE.0 as i32,
                AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE.0,
                4,
                &mut reader,
            );
            assert!(ok(made));
            let mut listener = AImageReader_ImageListener {
                context: (&*sent as *const Sender<u64>).cast_mut().cast(),
                onImageAvailable: Some(on_image),
            };
            assert!(ok(AImageReader_setImageListener(reader, &mut listener)));
        }
        Self {
            reader,
            drawn,
            _sent: sent,
        }
    }

    fn window(&self) -> Window {
        let mut window = null_mut();
        // SAFETY: the reader owns its window; the acquire gives the
        // returned one a reference of its own.
        unsafe {
            assert!(ok(AImageReader_getWindow(self.reader, &mut window)));
            ANativeWindow_acquire(window);
        }
        Window::from_raw(NonNull::new(window).unwrap())
    }

    fn next(&self) -> u64 {
        self.drawn.recv_timeout(WAIT).expect("a picture drawn")
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: no image of it is held.
        unsafe { AImageReader_delete(self.reader) };
    }
}

/// Takes each picture at once, so the codec never waits for a buffer.
unsafe extern "C" fn on_image(sent: *mut c_void, reader: *mut AImageReader) {
    let mut image: *mut AImage = null_mut();
    let mut time = 0;
    // SAFETY: the context is the reader's sender; the image is ours until
    // deleted.
    unsafe {
        if !ok(AImageReader_acquireNextImage(reader, &mut image)) {
            return;
        }
        AImage_getTimestamp(image, &mut time);
        AImage_delete(image);
        // Each frame's presentation time is its number in microseconds.
        let _ = (*sent.cast::<Sender<u64>>()).send(time as u64 / 1000);
    }
}

/// A decoder whose screen shows every picture, and what each frame gave:
/// its picture's size, or `None` when it failed.
fn showing() -> (Decoder, Receiver<Option<(usize, usize)>>) {
    let (sizes, handed) = channel();
    let decoder = Decoder::new(Shows::Watch, move |decoded: Result<Picture, Error>| {
        let _ = sizes.send(decoded.ok().map(|picture| {
            Screen::show(Shows::Watch, &picture);
            (picture.width(), picture.height())
        }));
    });
    (decoder, handed)
}

/// Whether `frame` fails as `decode` takes it.
fn refused(decoder: &mut Decoder, sizes: &Receiver<Option<(usize, usize)>>, frame: &Frame) -> bool {
    decoder.decode(frame);
    sizes.try_recv() == Ok(None)
}

/// Whether the device says it decodes `codec`; a watch never uses a codec
/// it does not.
fn decoded(codec: Codec) -> bool {
    decodes(codec) || {
        eprintln!("skipped: {codec:?} is not decoded here");
        false
    }
}

/// Each frame shows before the next comes, as a watcher wants.
fn shows_each_frame_at_once(frames: &[Frame], size: (usize, usize)) {
    assert_eq!(frames.len(), 20);
    if !decoded(frames[0].codec) {
        return;
    }
    let reader = Reader::new();
    surface::attach(Shows::Watch, reader.window(), None);
    let (mut decoder, sizes) = showing();
    for (number, frame) in frames.iter().enumerate() {
        decoder.decode(frame);
        assert_eq!(sizes.recv_timeout(WAIT), Ok(Some(size)));
        assert_eq!(reader.next(), number as u64, "in order, none lost");
    }
}

/// A seek decodes the frames from a keyframe to the one it shows: those
/// before it draw nothing, and the one shown draws whole.
#[test]
fn skimmed_frames_draw_nothing_and_the_frame_after_them_draws() {
    let frames = access_units(Codec::H264, H264);
    if !decoded(Codec::H264) {
        return;
    }
    let reader = Reader::new();
    surface::attach(Shows::Watch, reader.window(), None);
    let (mut decoder, sizes) = showing();
    for frame in &frames[..7] {
        let deadline = std::time::Instant::now() + WAIT;
        while !decoder.skim(frame) {
            assert!(std::time::Instant::now() < deadline, "the codec takes it");
            std::thread::yield_now();
        }
    }
    decoder.decode(&frames[7]);
    assert_eq!(sizes.recv_timeout(WAIT), Ok(Some((320, 180))));
    assert_eq!(reader.next(), 7, "the frames before it drew nothing");
    decoder.decode(&frames[8]);
    assert_eq!(sizes.recv_timeout(WAIT), Ok(Some((320, 180))));
    assert_eq!(reader.next(), 8);
}

#[test]
fn the_device_says_which_codecs_it_decodes_in_hardware() {
    for codec in [Codec::H264, Codec::H265, Codec::Av1] {
        let name = Owned::create(codec).and_then(|c| c.name());
        let (hardware, claimed) = (probe(codec), decodes(codec));
        eprintln!("{codec:?}: {name:?}, in hardware: {hardware}, decoded: {claimed}");
    }
    assert!(software("c2.android.avc.decoder") && software("OMX.google.h264.decoder"));
    assert!(!software("c2.qti.avc.decoder") && !software("OMX.Exynos.avc.dec"));
}

#[test]
fn h264_shows_each_frame_at_once() {
    shows_each_frame_at_once(&access_units(Codec::H264, H264), (320, 180));
}

#[test]
fn h265_shows_each_frame_at_once() {
    shows_each_frame_at_once(&access_units(Codec::H265, H265), (320, 180));
}

#[test]
fn av1_shows_each_frame_at_once_and_a_new_sequence_header_its_size() {
    if !decoded(Codec::Av1) {
        return;
    }
    let reader = Reader::new();
    surface::attach(Shows::Watch, reader.window(), None);
    let (mut decoder, sizes) = showing();
    let (units, small) = (temporal_units(AV1), temporal_units(AV1_SMALL));
    assert_eq!((units.len(), small.len()), (20, 4));
    let sized =
        (units.into_iter().map(|u| (u, (160, 90)))).chain(small.into_iter().map(|u| (u, (96, 64))));
    for (unit, size) in sized {
        decoder.decode(&unit);
        assert_eq!(sizes.recv_timeout(WAIT), Ok(Some(size)));
        reader.next();
    }
}

/// A watch and the preview each draw into their own screen's surface,
/// both at once.
#[test]
fn a_decoder_of_each_screen_draws_into_its_own_surface_at_once() {
    let frames = access_units(Codec::H264, H264);
    if !decoded(Codec::H264) {
        return;
    }
    let (watch, preview) = (Reader::new(), Reader::new());
    surface::attach(Shows::Watch, watch.window(), None);
    surface::attach(Shows::Preview, preview.window(), None);
    let on = |shows: Shows| {
        let (sizes, handed) = channel();
        let decoder = Decoder::new(shows, move |decoded: Result<Picture, Error>| {
            let _ = sizes.send(decoded.ok().map(|picture| {
                Screen::show(shows, &picture);
                (picture.width(), picture.height())
            }));
        });
        (decoder, handed)
    };
    let (mut watching, watched) = on(Shows::Watch);
    let (mut previewing, previewed) = on(Shows::Preview);
    for (number, frame) in frames.iter().enumerate() {
        watching.decode(frame);
        previewing.decode(frame);
        assert_eq!(watched.recv_timeout(WAIT), Ok(Some((320, 180))));
        assert_eq!(previewed.recv_timeout(WAIT), Ok(Some((320, 180))));
        assert_eq!(watch.next(), number as u64);
        assert_eq!(preview.next(), number as u64);
    }
    surface::detach(Shows::Preview);
}

#[test]
fn a_new_surface_takes_the_pictures_on_with_no_keyframe() {
    let frames = access_units(Codec::H264, H264);
    let (first, second) = (Reader::new(), Reader::new());
    surface::attach(Shows::Watch, first.window(), None);
    let (mut decoder, sizes) = showing();
    for (number, frame) in frames[..10].iter().enumerate() {
        decoder.decode(frame);
        assert!(sizes.recv_timeout(WAIT).unwrap().is_some());
        assert_eq!(first.next(), number as u64);
    }
    surface::attach(Shows::Watch, second.window(), None);
    assert_eq!(
        sizes.try_recv(),
        Ok(None),
        "it asks for a keyframe all the same, which a still share needs"
    );
    for (number, frame) in frames.iter().enumerate().skip(10) {
        assert!(!frame.keyframe);
        decoder.decode(frame);
        assert!(sizes.recv_timeout(WAIT).unwrap().is_some());
        assert_eq!(second.next(), number as u64);
    }
}

/// A watcher asks the sharer for a keyframe as a frame fails, and every
/// keyframe costs every watcher bitrate. Without a surface nothing shows,
/// so nothing fails and nothing asks; a new surface asks once, as a still
/// share sends nothing to show on it.
#[test]
fn without_a_surface_nothing_asks_and_a_new_surface_asks_once() {
    let frames = access_units(Codec::H264, H264);
    surface::detach(Shows::Watch);
    let (mut decoder, sizes) = showing();
    for frame in &frames[..3] {
        decoder.decode(frame);
    }
    assert_eq!(sizes.try_recv(), Err(TryRecvError::Empty), "no surface yet");
    let reader = Reader::new();
    surface::attach(Shows::Watch, reader.window(), None);
    assert_eq!(sizes.try_recv(), Ok(None), "the new surface asks");
    assert_eq!(sizes.try_recv(), Err(TryRecvError::Empty), "once");
    assert!(
        refused(&mut decoder, &sizes, &frames[1]),
        "the next frame waits for a keyframe"
    );
    decoder.decode(&frames[0]);
    decoder.decode(&frames[1]);
    assert_eq!((reader.next(), reader.next()), (0, 1));
    assert!(sizes.recv_timeout(WAIT).unwrap().is_some());
    assert!(sizes.recv_timeout(WAIT).unwrap().is_some());
    surface::detach(Shows::Watch);
    decoder.decode(&frames[2]);
    assert_eq!(
        sizes.try_recv(),
        Err(TryRecvError::Empty),
        "the surface went"
    );
    let second = Reader::new();
    surface::attach(Shows::Watch, second.window(), None);
    assert_eq!(sizes.try_recv(), Ok(None), "the new surface asks");
    assert!(
        refused(&mut decoder, &sizes, &frames[3]),
        "the surface went with the frames it refers to"
    );
}

#[test]
fn only_the_pictures_the_screen_shows_are_drawn() {
    let frames = access_units(Codec::H264, H264);
    let reader = Reader::new();
    surface::attach(Shows::Watch, reader.window(), None);
    let handed = Arc::new(AtomicUsize::new(0));
    let counted = handed.clone();
    let mut decoder = Decoder::new(Shows::Watch, move |decoded: Result<Picture, Error>| {
        let picture = decoded.expect("every frame decodes");
        if counted.fetch_add(1, Ordering::Relaxed) % 2 == 1 {
            Screen::show(Shows::Watch, &picture);
        }
    });
    for frame in &frames {
        decoder.decode(frame);
    }
    let drawn: Vec<u64> = (0..frames.len() / 2).map(|_| reader.next()).collect();
    let odd: Vec<u64> = (0..frames.len() as u64).filter(|n| n % 2 == 1).collect();
    assert_eq!(drawn, odd);
}

#[test]
fn a_panic_in_the_picture_callback_fails_its_frame() {
    let frames = access_units(Codec::H264, H264);
    let reader = Reader::new();
    surface::attach(Shows::Watch, reader.window(), None);
    let (gave, given) = channel();
    let mut decoder = Decoder::new(Shows::Watch, move |decoded: Result<Picture, Error>| {
        let picture = decoded.is_ok();
        let _ = gave.send(picture);
        assert!(!picture, "a watcher's bug");
    });
    decoder.decode(&frames[0]);
    assert_eq!(given.recv_timeout(WAIT), Ok(true));
    assert_eq!(given.recv_timeout(WAIT), Ok(false), "the failure is told");
    decoder.decode(&frames[1]);
    assert_eq!(
        given.try_recv(),
        Ok(false),
        "the next frame waits for a keyframe"
    );
    decoder.decode(&frames[0]);
    assert_eq!(given.recv_timeout(WAIT), Ok(true));
}

#[test]
fn a_codec_that_hangs_is_made_anew_by_the_next_keyframe() {
    let frames = access_units(Codec::H264, H264);
    let reader = Reader::new();
    surface::attach(Shows::Watch, reader.window(), None);
    let (mut decoder, sizes) = showing();
    decoder.decode(&frames[0]);
    assert_eq!(sizes.recv_timeout(WAIT), Ok(Some((320, 180))));
    reader.next();
    // A codec that takes no more input, and says nothing of it.
    let session = decoder.session.as_ref().unwrap();
    session.feed.waiting.store(WAITING, Ordering::Relaxed);
    assert!(refused(&mut decoder, &sizes, &frames[0]), "it refuses");
    decoder.decode(&frames[0]);
    assert_eq!(sizes.recv_timeout(WAIT), Ok(Some((320, 180))));
}

#[test]
fn a_surface_is_let_go_only_after_the_codec_that_draws_into_it() {
    let frames = access_units(Codec::H264, H264);
    let reader = Reader::new();
    let window = reader.window();
    surface::attach(Shows::Watch, window.clone(), None);
    let (mut decoder, sizes) = showing();
    decoder.decode(&frames[0]);
    assert!(sizes.recv_timeout(WAIT).unwrap().is_some());
    surface::detach(Shows::Watch);
    assert_eq!(window.holders(), 2, "the codec may still draw into it");
    decoder.decode(&frames[1]);
    assert_eq!(window.holders(), 1, "let go once the codec is off it");
}

#[test]
fn a_keyframe_as_large_as_the_wire_carries_decodes() {
    let mut frames = access_units(Codec::H264, H264);
    // Filler data (nal_unit_type 12), which the decoder skips.
    let key = &mut frames[0].data;
    let filler = MAX_FRAME - key.len() - 6;
    key.extend_from_slice(&[0, 0, 0, 1, 0x0c]);
    key.extend(std::iter::repeat_n(0xff, filler));
    key.push(0x80);
    assert_eq!(key.len(), MAX_FRAME);
    let reader = Reader::new();
    surface::attach(Shows::Watch, reader.window(), None);
    let (mut decoder, sizes) = showing();
    for frame in &frames[..2] {
        decoder.decode(frame);
        assert_eq!(sizes.recv_timeout(WAIT), Ok(Some((320, 180))));
    }
}

/// A software decoder makes it, so it needs no hardware and no surface.
#[test]
fn a_still_has_the_size_and_the_colors_its_stream_names() {
    for data in [BARS_709, BARS_601_FULL] {
        let still = crate::still_of(&Frame {
            codec: Codec::H264,
            keyframe: true,
            data: data.to_vec(),
        })
        .expect("a picture");
        assert_eq!((still.width, still.height), (320, 180));
        for y in [2, 90, 179] {
            let bars = [[0, 0, 255], [0, 255, 0], [255, 0, 0], [128; 3]];
            for (x, want) in [40, 120, 200, 280].into_iter().zip(bars) {
                let got = &still.bgra[(y * 320 + x) * 4..][..3];
                let near = got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 8);
                assert!(near, "{got:?} at {x},{y}, not {want:?}");
            }
        }
    }
}

#[test]
fn a_still_leaves_a_watch_alone_and_a_broken_keyframe_gives_none() {
    let frames = access_units(Codec::H264, H264);
    if !decoded(Codec::H264) {
        return;
    }
    let reader = Reader::new();
    surface::attach(Shows::Watch, reader.window(), None);
    let (mut decoder, sizes) = showing();
    for (number, frame) in frames[..5].iter().enumerate() {
        decoder.decode(frame);
        assert!(crate::still_of(&frames[0]).is_some());
        assert_eq!(sizes.recv_timeout(WAIT), Ok(Some((320, 180))));
        assert_eq!(reader.next(), number as u64);
    }
    let broken = Frame {
        data: vec![7; 100],
        ..frames[0].clone()
    };
    assert_eq!(crate::still_of(&broken), None);
    assert_eq!(crate::still_of(&frames[1]), None, "no keyframe");
}

/// An encoder of 320x180 H.264 whose surface the decoder draws into, as
/// a share's relay does, and its frames. The emulator has software
/// encoders only: run `adb shell setprop debug.howl.soft_encoder 1` first.
fn encoding() -> Option<(Compressor, Receiver<Frame>)> {
    if !encodes(Codec::H264) {
        eprintln!("skipped: H264 is not encoded here");
        return None;
    }
    let (tx, frames) = channel();
    let sink = Arc::new(Sink::new(move |f: Result<Frame, Error>| {
        let _ = tx.send(f.expect("no failure"));
    }));
    let compressor = Compressor::new(Codec::H264, (320, 180), 30, 500_000, sink).unwrap();
    // SAFETY: the window is the compressor's; the acquire gives the screen
    // a reference of its own.
    unsafe { ANativeWindow_acquire(compressor.window()) };
    surface::attach(
        Shows::Watch,
        Window::from_raw(NonNull::new(compressor.window()).unwrap()),
        None,
    );
    Some((compressor, frames))
}

#[test]
fn an_encoder_gives_one_keyframe_with_its_parameter_sets_then_only_what_changed() {
    let Some((compressor, encoded)) = encoding() else {
        return;
    };
    let (mut decoder, sizes) = showing();
    for frame in access_units(Codec::H264, H264) {
        decoder.decode(&frame);
        assert_eq!(sizes.recv_timeout(WAIT), Ok(Some((320, 180))));
    }
    let first = encoded.recv_timeout(WAIT).unwrap();
    assert!(first.keyframe);
    let units = annexb::units(&first.data);
    assert!(units.iter().any(|u| u[0] & 0x1f == 7), "an SPS");
    assert!(units.iter().any(|u| u[0] & 0x1f == 8), "a PPS");
    let rest: Vec<Frame> =
        std::iter::from_fn(|| encoded.recv_timeout(Duration::from_millis(500)).ok())
            .take(15)
            .collect();
    assert!(rest.len() >= 10, "frames follow: {}", rest.len());
    assert!(rest.iter().all(|f| !f.keyframe), "no keyframe on a period");
    drop(decoder);
    drop(compressor);
    surface::detach(Shows::Watch);
}

/// The relay draws the last picture again for it, as a still screen
/// gives no new one.
#[test]
fn a_keyframe_asked_for_is_the_next_picture() {
    let Some((compressor, encoded)) = encoding() else {
        return;
    };
    let (mut decoder, sizes) = showing();
    let frames = access_units(Codec::H264, H264);
    for frame in &frames[..3] {
        decoder.decode(frame);
        assert_eq!(sizes.recv_timeout(WAIT), Ok(Some((320, 180))));
    }
    while encoded.recv_timeout(Duration::from_millis(300)).is_ok() {}
    compressor.keyframe();
    decoder.decode(&frames[3]);
    assert_eq!(sizes.recv_timeout(WAIT), Ok(Some((320, 180))));
    let key = encoded.recv_timeout(WAIT).expect("a frame");
    assert!(key.keyframe);
    let units = annexb::units(&key.data);
    assert!(units.iter().any(|u| u[0] & 0x1f == 7), "with its SPS");
    drop(decoder);
    drop(compressor);
    surface::detach(Shows::Watch);
}

/// The encoder's own frames decode, keyframe first.
#[test]
fn what_the_encoder_gives_decodes() {
    let Some((compressor, encoded)) = encoding() else {
        return;
    };
    let (mut decoder, sizes) = showing();
    for frame in &access_units(Codec::H264, H264)[..10] {
        decoder.decode(frame);
        assert_eq!(sizes.recv_timeout(WAIT), Ok(Some((320, 180))));
    }
    let made: Vec<Frame> =
        std::iter::from_fn(|| encoded.recv_timeout(Duration::from_millis(500)).ok())
            .take(5)
            .collect();
    drop(decoder);
    drop(compressor);
    let reader = Reader::new();
    surface::attach(Shows::Watch, reader.window(), None);
    let (mut decoder, sizes) = showing();
    for frame in &made {
        decoder.decode(frame);
        assert_eq!(sizes.recv_timeout(WAIT), Ok(Some((320, 180))));
    }
}
