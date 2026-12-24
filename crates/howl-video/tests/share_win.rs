//! Sharing from this PC: its hardware encoders, end to end through its
//! decoders on stamped test pictures, and a share of a window. Each needs
//! a GPU and Windows 11, so they run on a PC, not in CI; the window shares
//! need the desktop session: cross-build with `cargo test -p howl-video
//! --target x86_64-pc-windows-gnu --test share_win --no-run` and run the
//! test program there.
#![cfg(target_os = "windows")]

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use howl_video::{
    Codec, Decoder, Encoder, Error, Frame, Layout, Shows, Source, decodes, encodes, sources,
    still_of,
};
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_MINIMIZE, SW_RESTORE};

mod common;
use common::assert_pixel;
#[allow(unsafe_code)]
#[path = "common/window_win.rs"]
mod window;
use window::Window;

const SOURCE: Source = Source::Synthetic {
    width: 1280,
    height: 720,
    fps: 60,
};
const WAIT: Duration = Duration::from_secs(5);

fn layout() -> Layout {
    Layout {
        fps: 60,
        bitrate: None,
        boxes: vec![None],
    }
}

fn frames(source: &Source, codec: Codec) -> (Encoder, Receiver<Frame>) {
    let (tx, rx) = channel();
    let encoder = Encoder::start(source, codec, &layout(), move |made| {
        if let Ok(made) = made {
            let _ = tx.send(made.frame);
        }
    })
    .expect("this PC encodes it");
    (encoder, rx)
}

fn round_trip(codec: Codec) {
    let (encoder, frames) = frames(&SOURCE, codec);
    let (tx, pictures) = channel();
    let mut decoder = Decoder::new(Shows::Watch, move |decoded| {
        let _ = tx.send(decoded.map(|p| (p.width(), p.height(), p.stamp())));
    });
    let first = frames.recv_timeout(WAIT).unwrap();
    assert!(first.keyframe, "a share starts with a keyframe");
    decoder.decode(&first);
    for _ in 0..119 {
        let frame = frames.recv_timeout(WAIT).unwrap();
        assert!(!frame.keyframe, "no keyframe unless asked");
        decoder.decode(&frame);
    }
    let mut last = None;
    for _ in 0..120 {
        let (width, height, stamp) = pictures.recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!((width, height), (1280, 720));
        let frame = stamp.expect("the stamp survives the codec").frame;
        assert!(last.is_none_or(|last| frame > last), "in order");
        last = Some(frame);
    }
    let asked = Instant::now();
    encoder.keyframe(0);
    let key = (frames.iter().take(3))
        .find(|f| f.keyframe)
        .expect("a keyframe within a frame or two");
    let took = asked.elapsed();
    assert!(took < Duration::from_millis(50), "at once: {took:?}");
    decoder.decode(&key);
    let started = Instant::now();
    drop(encoder);
    let took = started.elapsed();
    assert!(
        took < Duration::from_secs(1),
        "a share ends at once: {took:?}"
    );
}

/// Each layer is the same picture at its own size, with an encoder of its
/// own, and one no one watches makes nothing until it is asked again.
#[test]
fn each_layer_encodes_its_size_and_a_paused_one_waits() {
    let (tx, made) = channel();
    let layout = Layout {
        fps: 60,
        bitrate: None,
        boxes: vec![None, Some((640, 360)), Some((320, 180))],
    };
    let encoder = Encoder::start(&SOURCE, Codec::H264, &layout, move |m| {
        if let Ok(m) = m {
            let _ = tx.send(m);
        }
    })
    .expect("this PC encodes it");
    let mut sizes = [None; 3];
    for m in made.iter().take(60) {
        sizes[usize::from(m.layer)] = Some(m.size);
    }
    assert_eq!(
        sizes,
        [Some((1280, 720)), Some((640, 360)), Some((320, 180))]
    );
    encoder.pause(1, true);
    // What the encoder holds still comes out.
    let later: Vec<u8> = made.iter().take(60).map(|m| m.layer).skip(20).collect();
    assert!(!later.contains(&1), "{later:?}");
    encoder.pause(1, false);
    encoder.keyframe(1);
    let back = (made.iter().take(60)).find(|m| m.layer == 1);
    assert!(
        back.is_some_and(|m| m.frame.keyframe),
        "back with a keyframe"
    );
}

/// A layer that no one watched for a while comes back with the picture
/// the source shows now, not the one from before its pause.
#[test]
fn a_paused_layer_comes_back_with_the_newest_picture() {
    let (tx, made) = channel();
    let layout = Layout {
        fps: 60,
        bitrate: None,
        boxes: vec![None, Some((640, 360))],
    };
    let encoder = Encoder::start(&SOURCE, Codec::H264, &layout, move |m| {
        if let Ok(m) = m {
            let _ = tx.send(m);
        }
    })
    .expect("this PC encodes it");
    // The source numbers its pictures from 0, one for each frame of the
    // top layer.
    let paused_at = (made.iter().take(60)).filter(|m| m.layer == 0).count() as u32;
    encoder.pause(1, true);
    for _ in (made.iter()).filter(|m| m.layer == 0).take(120) {}
    encoder.pause(1, false);
    encoder.keyframe(1);
    let key = (made.iter().take(60))
        .find(|m| m.layer == 1 && m.frame.keyframe)
        .expect("back with a keyframe");
    let (tx, pictures) = channel();
    let mut decoder = Decoder::new(Shows::Watch, move |decoded| {
        let _ = tx.send(decoded.map(|p| p.stamp()));
    });
    decoder.decode(&key.frame);
    let stamp = pictures.recv_timeout(WAIT).unwrap().unwrap();
    let shown = stamp.expect("the stamp survives the codec").frame;
    assert!(
        shown >= paused_at + 60,
        "picture {shown}, paused at picture {paused_at}"
    );
}

#[test]
fn h264_round_trips_with_its_stamps() {
    assert!(encodes(Codec::H264) && decodes(Codec::H264));
    round_trip(Codec::H264);
}

#[test]
fn h265_round_trips_where_the_hardware_has_it() {
    if !(encodes(Codec::H265) && decodes(Codec::H265)) {
        eprintln!("skipped: no H.265 hardware here");
        return;
    }
    round_trip(Codec::H265);
}

#[test]
fn av1_round_trips_where_the_hardware_has_it() {
    if !(encodes(Codec::Av1) && decodes(Codec::Av1)) {
        eprintln!("skipped: no AV1 hardware here");
        return;
    }
    round_trip(Codec::Av1);
}

/// The picture others see of a share before they watch it.
#[test]
fn a_shares_keyframe_gives_the_picture_it_was_made_from() {
    for codec in [Codec::H264, Codec::H265, Codec::Av1] {
        if !encodes(codec) {
            eprintln!("skipped: this PC does not encode {codec:?}");
            continue;
        }
        let (_encoder, frames) = frames(&SOURCE, codec);
        let still = still_of(&frames.recv_timeout(WAIT).unwrap()).expect("a picture");
        assert_eq!((still.width, still.height), (1280, 720));
        // Test picture 0, painted in RGB.
        assert_pixel(&still, (640, 14), [70; 3]);
        assert_pixel(&still, (640, 36), [170; 3]);
        assert_pixel(&still, (90, 360), [230; 3]);
    }
}

/// A window that does not change gives few pictures, so the keyframe a
/// watcher asks for cannot wait for the next one.
#[test]
fn a_window_share_starts_with_a_keyframe_and_gives_one_when_asked() {
    let window = Window::open();
    let (encoder, frames) = frames(&window.source(), Codec::H264);
    let first = frames.recv_timeout(WAIT).unwrap();
    assert!(first.keyframe);
    while frames.try_recv().is_ok() {}
    let asked = Instant::now();
    encoder.keyframe(0);
    let soon = asked + Duration::from_millis(100);
    let key = std::iter::from_fn(|| {
        let left = soon.checked_duration_since(Instant::now())?;
        frames.recv_timeout(left).ok()
    })
    .find(|f| f.keyframe);
    assert!(key.is_some(), "the last picture again, as a keyframe");
}

/// A share's frames are never reordered, so each picture comes out of the
/// decoder with its own frame, not a frame later: AMD's encoders pad each
/// frame with filler data, behind which Microsoft's decoder held it.
#[test]
fn h264_pictures_come_out_with_their_frames() {
    let (encoder, frames) = frames(&SOURCE, Codec::H264);
    let (tx, pictures) = channel();
    let mut decoder = Decoder::new(Shows::Watch, move |decoded| {
        let _ = tx.send(decoded.is_ok());
    });
    for n in 0..60 {
        decoder.decode(&frames.recv_timeout(WAIT).unwrap());
        assert_eq!(pictures.try_recv(), Ok(true), "frame {n}");
    }
    drop(encoder);
}

/// Shares `window` and gives what the share says once its first picture
/// is out: `None` for a picture.
fn shared(window: &Window) -> (Encoder, Receiver<Option<Error>>) {
    let (tx, said) = channel();
    let encoder = Encoder::start(&window.source(), Codec::H264, &layout(), move |made| {
        let _ = tx.send(made.err());
    })
    .expect("this PC encodes it");
    assert!(said.recv_timeout(WAIT).unwrap().is_none(), "a picture");
    (encoder, said)
}

/// Whether the share says within `wait` that its window closed. Any other
/// end fails the test.
fn window_closed(said: &Receiver<Option<Error>>, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    while let Some(left) = until.checked_duration_since(Instant::now()) {
        match said.recv_timeout(left) {
            Ok(None) => {}
            Ok(Some(Error::NoWindow)) => return true,
            Ok(Some(other)) => panic!("ended with {other}"),
            Err(_) => return false,
        }
    }
    false
}

/// The window's last picture may be long out when it closes, so no
/// picture tells of it.
#[test]
fn a_share_ends_at_once_when_its_window_closes() {
    let ends = |end: fn(&mut Window)| {
        let mut window = Window::open();
        let (_encoder, said) = shared(&window);
        end(&mut window);
        window_closed(&said, Duration::from_secs(1))
    };
    assert!(ends(|w| w.close()), "its close button");
    assert!(ends(Window::end_process), "the end of its process");
}

/// A start takes a while, and the window may close at any moment of it.
#[test]
fn a_window_that_closes_as_its_share_starts_ends_it() {
    for ms in (0..=120).step_by(10) {
        let window = Window::open();
        let (tx, said) = channel();
        let closer = window.closer();
        let closing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(ms));
            closer();
        });
        let encoder = Encoder::start(&window.source(), Codec::H264, &layout(), move |made| {
            let _ = tx.send(made.err());
        });
        closing.join().unwrap();
        // A start that fails told the user already.
        if encoder.is_ok() {
            let ended = window_closed(&said, Duration::from_secs(1));
            assert!(ended, "closed {ms} ms into the start");
        }
    }
}

/// It comes back with its next picture.
#[test]
fn a_share_goes_on_while_its_window_is_minimized_or_hidden() {
    for away in [SW_MINIMIZE, SW_HIDE] {
        let window = Window::open();
        let (_encoder, said) = shared(&window);
        window.show(away);
        assert!(!window_closed(&said, Duration::from_secs(1)), "{away:?}");
        window.show(SW_RESTORE);
        let back = said.recv_timeout(WAIT).unwrap();
        assert!(back.is_none(), "{away:?}");
    }
}

/// A full-screen game minimizes itself as its player leaves it, and then
/// a friend starts to watch.
#[test]
fn a_share_of_a_minimized_window_starts_and_shows_it_once_it_is_back() {
    let window = Window::open();
    window.show(SW_MINIMIZE);
    // The list leaves out a minimized window.
    while sources()
        .unwrap()
        .iter()
        .any(|s| s.source == window.source())
    {}
    let (tx, said) = channel();
    let _encoder = Encoder::start(&window.source(), Codec::H264, &layout(), move |made| {
        let _ = tx.send(made.err());
    })
    .expect("it waits for the window");
    assert!(!window_closed(&said, Duration::from_secs(1)));
    window.show(SW_RESTORE);
    assert!(said.recv_timeout(WAIT).unwrap().is_none(), "a picture");
}

/// Not a test: the window that `Window::open` opens, in a process of its
/// own.
#[test]
#[ignore = "opens a window for the other tests"]
fn window_of_its_own_process() {
    window::run();
}
