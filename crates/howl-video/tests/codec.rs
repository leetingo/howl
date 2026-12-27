//! The hardware codecs on this Mac, end to end on stamped test pictures.
#![cfg(target_os = "macos")]

use std::env;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use howl_video::{
    Codec, Decoder, Encoded, Encoder, Frame, Layout, Shows, Source, decodes, encodes, still_of,
};

mod common;
use common::{assert_pixel, av1_units};

const SOURCE: Source = Source::Synthetic {
    width: 1280,
    height: 720,
    fps: 60,
};
const WAIT: Duration = Duration::from_secs(5);

fn frames(source: &Source, codec: Codec) -> (Encoder, Receiver<Frame>) {
    sized(source, codec, None)
}

fn sized(source: &Source, codec: Codec, largest: Option<(u32, u32)>) -> (Encoder, Receiver<Frame>) {
    let (encoder, rx) = layered(source, codec, &[largest]);
    let (tx, frames) = channel();
    std::thread::spawn(move || {
        for made in rx {
            let _ = tx.send(made.frame);
        }
    });
    (encoder, frames)
}

fn layered(
    source: &Source,
    codec: Codec,
    boxes: &[Option<(u32, u32)>],
) -> (Encoder, Receiver<Encoded>) {
    let (tx, rx) = channel();
    let layout = Layout {
        fps: 60,
        bitrate: None,
        boxes: boxes.to_vec(),
    };
    let encoder = Encoder::start(source, codec, &layout, move |made| {
        if let Ok(made) = made {
            let _ = tx.send(made);
        }
    })
    .expect("this Mac encodes it");
    (encoder, rx)
}

/// Each layer is the same picture at its own size, and one no one
/// watches makes nothing until it is asked again, with a keyframe.
#[test]
fn each_layer_encodes_its_size_and_a_paused_one_waits() {
    let boxes = [None, Some((640, 360)), Some((320, 180))];
    let (encoder, made) = layered(&SOURCE, Codec::H264, &boxes);
    let mut sizes = [None; 3];
    let mut first = [None; 3];
    for m in made.iter().take(60) {
        sizes[usize::from(m.layer)] = Some(m.size);
        first[usize::from(m.layer)].get_or_insert(m.frame.keyframe);
    }
    assert_eq!(
        sizes,
        [Some((1280, 720)), Some((640, 360)), Some((320, 180))]
    );
    assert_eq!(first, [Some(true); 3], "each starts with a keyframe");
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

/// A decoder, and whether each frame it decodes shows.
fn decoder() -> (Decoder, Receiver<bool>) {
    let (tx, shown) = channel();
    let decoder = Decoder::new(Shows::Watch, move |decoded| {
        let _ = tx.send(decoded.is_ok());
    });
    (decoder, shown)
}

fn round_trip(codec: Codec) {
    let (_encoder, frames) = frames(&SOURCE, codec);
    let (tx, pictures) = channel();
    let mut decoder = Decoder::new(Shows::Watch, move |decoded| {
        let _ = tx.send(decoded.map(|p| (p.width(), p.height(), p.stamp(), p.surface())));
    });
    let first = frames.recv_timeout(WAIT).unwrap();
    assert!(first.keyframe, "a share starts with a keyframe");
    assert_eq!(&first.data[..4], &[0, 0, 0, 1], "frames are Annex B");
    decoder.decode(&first);
    let mut last = None;
    for _ in 0..30 {
        let frame = frames.recv_timeout(WAIT).unwrap();
        assert!(!frame.keyframe, "no keyframe unless asked");
        decoder.decode(&frame);
    }
    for _ in 0..31 {
        let (width, height, stamp, surface) = pictures.recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!((width, height), (1280, 720));
        assert!(surface.is_some(), "pictures stay in IOSurfaces");
        let frame = stamp.expect("the stamp survives the codec").frame;
        assert!(
            last.is_none_or(|last| frame == last + 1),
            "in order, none lost"
        );
        last = Some(frame);
    }
}

/// The picture others see of a share before they watch it.
#[test]
fn a_shares_keyframe_gives_the_picture_it_was_made_from() {
    for codec in [Codec::H264, Codec::H265] {
        if !encodes(codec) {
            eprintln!("skipped: this Mac does not encode {codec:?}");
            continue;
        }
        let (_encoder, frames) = frames(&SOURCE, codec);
        let still = still_of(&frames.recv_timeout(WAIT).unwrap()).expect("a picture");
        assert_eq!((still.width, still.height), (1280, 720));
        // Test picture 0: luma 70 and 170 by turns, 230 in the block.
        assert_pixel(&still, (640, 14), [63; 3]);
        assert_pixel(&still, (640, 36), [179; 3]);
        assert_pixel(&still, (90, 360), [249; 3]);
    }
}

/// The size the first decoded picture of a 4K share has, with the box
/// the sharer chose.
fn first_size(largest: Option<(u32, u32)>) -> (usize, usize) {
    let source = Source::Synthetic {
        width: 3840,
        height: 2160,
        fps: 30,
    };
    let (_encoder, frames) = sized(&source, Codec::H264, largest);
    let (tx, pictures) = channel();
    let mut decoder = Decoder::new(Shows::Watch, move |decoded| {
        let _ = tx.send(decoded.map(|p| (p.width(), p.height())));
    });
    decoder.decode(&frames.recv_timeout(WAIT).unwrap());
    pictures.recv_timeout(WAIT).unwrap().unwrap()
}

#[test]
fn a_share_is_made_at_the_size_the_sharer_chose() {
    assert_eq!(first_size(Some((1920, 1080))), (1920, 1080));
    assert_eq!(first_size(None), (3840, 2160), "原始 keeps the source's");
}

#[test]
fn h264_round_trips_with_its_stamps() {
    assert!(encodes(Codec::H264) && decodes(Codec::H264));
    round_trip(Codec::H264);
}

#[test]
fn h265_round_trips_where_the_hardware_has_it() {
    if !cfg!(target_arch = "aarch64") {
        eprintln!("skipped: an Intel Mac may lack H.265 hardware");
        return;
    }
    assert!(
        encodes(Codec::H265) && decodes(Codec::H265),
        "every Apple silicon Mac has H.265 hardware"
    );
    round_trip(Codec::H265);
}

#[test]
fn after_a_failure_a_decoder_waits_for_the_keyframe_it_asks_for() {
    let (encoder, frames) = frames(&SOURCE, Codec::H264);
    let first = frames.recv_timeout(WAIT).unwrap();
    assert!(first.keyframe);
    let (mut fresh, fresh_shown) = decoder();
    let next = frames.recv_timeout(WAIT).unwrap();
    fresh.decode(&next);
    assert_eq!(fresh_shown.try_recv(), Ok(false), "no keyframe yet");

    let (mut decoder, shown) = decoder();
    decoder.decode(&first);
    assert_eq!(shown.recv_timeout(WAIT), Ok(true));
    let wrong = Frame {
        codec: Codec::H265,
        ..next.clone()
    };
    decoder.decode(&wrong);
    let later = frames.recv_timeout(WAIT).unwrap();
    decoder.decode(&later);
    assert_eq!(
        shown.try_iter().collect::<Vec<_>>(),
        [false, false],
        "a good frame after a failure waits too"
    );
    encoder.keyframe(0);
    let key = (frames.iter().take(10))
        .find(|f| f.keyframe)
        .expect("a keyframe within a few frames");
    decoder.decode(&key);
    let after = frames.recv_timeout(WAIT).unwrap();
    decoder.decode(&after);
    for _ in 0..2 {
        assert_eq!(shown.recv_timeout(WAIT), Ok(true));
    }
}

#[test]
fn no_mac_encodes_av1() {
    assert!(!encodes(Codec::Av1));
}

/// 20 frames of 160x90, a keyframe first. Made with:
/// ffmpeg -f lavfi -i testsrc=size=160x90:rate=30 -frames:v 20
///   -pix_fmt yuv420p -f yuv4mpegpipe -y src.y4m
/// aomenc --rt --obu --annexb=0 --lag-in-frames=0 --kf-max-dist=1000
///   --end-usage=q --cq-level=50 --cpu-used=10 -q -o av1.obu src.y4m
const AV1: &[u8] = include_bytes!("av1.obu");
/// The same commands with size=96x64, -frames:v 4 and av1-small.obu:
/// another sequence header.
const AV1_SMALL: &[u8] = include_bytes!("av1-small.obu");

/// Whether to run an AV1 test. A Mac that lacks the hardware must say so,
/// so a broken probe fails rather than skips.
fn av1_here() -> bool {
    if decodes(Codec::Av1) {
        return true;
    }
    assert!(
        env::var("HOWL_NO_AV1_DECODER").is_ok_and(|v| v == "1"),
        "this Mac reports no AV1 decoder; set HOWL_NO_AV1_DECODER=1 if it truly has none"
    );
    eprintln!("skipped: HOWL_NO_AV1_DECODER=1");
    false
}

#[test]
fn av1_decodes_where_the_hardware_has_it() {
    if !av1_here() {
        return;
    }
    let (units, small) = (av1_units(AV1), av1_units(AV1_SMALL));
    assert_eq!((units.len(), small.len()), (20, 4));
    let (mut fresh, fresh_shown) = decoder();
    fresh.decode(&units[1]);
    assert_eq!(fresh_shown.try_recv(), Ok(false), "no keyframe yet");
    let (tx, pictures) = channel();
    let mut decoder = Decoder::new(Shows::Watch, move |decoded| {
        let _ = tx.send(decoded.map(|p| (p.width(), p.height(), p.surface())));
    });
    let sized = (units.iter().map(|u| (u, (160, 90)))).chain(small.iter().map(|u| (u, (96, 64))));
    for (unit, size) in sized {
        decoder.decode(unit);
        let (width, height, surface) = pictures.recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!((width, height), size, "a new sequence header, a new size");
        assert!(surface.is_some(), "pictures stay in IOSurfaces");
    }
}

#[test]
fn a_frame_that_fails_inside_the_decoder_makes_the_next_wait_for_a_keyframe() {
    if !av1_here() {
        return;
    }
    let units = av1_units(AV1);
    let (mut decoder, shown) = decoder();
    decoder.decode(&units[0]);
    assert_eq!(shown.recv_timeout(WAIT), Ok(true));
    let mut bad = units[1].clone();
    let half = bad.data.len() / 2;
    bad.data[half..].fill(0xff);
    decoder.decode(&bad);
    assert_eq!(shown.recv_timeout(WAIT), Ok(false), "the decoder fails it");
    decoder.decode(&units[2]);
    assert_eq!(
        shown.try_recv(),
        Ok(false),
        "a later frame waits for a keyframe"
    );
    decoder.decode(&units[0]);
    assert_eq!(shown.recv_timeout(WAIT), Ok(true));
}

#[test]
fn a_panic_in_the_picture_callback_fails_that_frame() {
    let (_encoder, frames) = frames(&SOURCE, Codec::H264);
    let (tx, failed) = channel();
    let mut decoder = Decoder::new(Shows::Watch, move |decoded| match decoded {
        Ok(_) => panic!("a watcher's bug"),
        Err(_) => {
            let _ = tx.send(());
        }
    });
    decoder.decode(&frames.recv_timeout(WAIT).unwrap());
    assert!(
        failed.recv_timeout(WAIT).is_ok(),
        "the frame whose picture panicked counts as failed"
    );
}

/// Writes the streams tests/stream.rs decodes: 10 frames of stamped
/// 640x360 test pictures, a keyframe first, each frame after its length in
/// 4 bytes little-endian. Run with
/// `cargo test -p howl-video --test codec -- --ignored records_the_streams`.
#[test]
#[ignore = "rewrites tests/h264.frames and tests/h265.frames"]
fn records_the_streams() {
    let source = Source::Synthetic {
        width: 640,
        height: 360,
        fps: 30,
    };
    for (codec, file) in [(Codec::H264, "h264.frames"), (Codec::H265, "h265.frames")] {
        let (_encoder, frames) = frames(&source, codec);
        let mut stream = Vec::new();
        for i in 0..10 {
            let frame = frames.recv_timeout(WAIT).unwrap();
            assert_eq!(frame.keyframe, i == 0, "one keyframe, the first");
            stream.extend_from_slice(&u32::try_from(frame.data.len()).unwrap().to_le_bytes());
            stream.extend_from_slice(&frame.data);
        }
        let path = format!("{}/tests/{file}", env!("CARGO_MANIFEST_DIR"));
        std::fs::write(path, stream).unwrap();
    }
}
