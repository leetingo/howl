//! Recorded shares decode on Apple's systems and Windows: every picture, at
//! its size, in order, with its stamp. They need no encoder, so they run
//! on iOS too; on the simulator, with one booted:
//! `CARGO_TARGET_AARCH64_APPLE_IOS_SIM_RUNNER="xcrun simctl spawn booted"
//! cargo test -p howl-video --target aarch64-apple-ios-sim --test stream`.
#![cfg(any(target_vendor = "apple", target_os = "windows"))]

use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use howl_video::{Codec, Decoder, Frame, Shows, decodes, still_of};

mod common;
use common::{assert_pixel, av1_units};

/// 10 frames of stamped 640x360 test pictures from the macOS encoder, made
/// by codec.rs's `records_the_streams`. 360 lines are not whole 16-line
/// blocks, so a decoder pads the picture and must show only its part.
const H264: &[u8] = include_bytes!("h264.frames");
const H265: &[u8] = include_bytes!("h265.frames");
/// The same pictures in AV1, from h264.frames' frames without their
/// lengths in src.264:
/// ffmpeg -i src.264 -pix_fmt yuv420p -f yuv4mpegpipe src.y4m
/// aomenc --rt --obu --annexb=0 --lag-in-frames=0 --kf-max-dist=1000
///   --end-usage=q --cq-level=30 --cpu-used=10 -q -o av1-640.obu src.y4m
const AV1: &[u8] = include_bytes!("av1-640.obu");
/// One 320x180 keyframe of four upright bars, red, green, blue and gray,
/// in BT.709 with video range and in BT.601 with full range. 180 lines are
/// not whole blocks either. Like a share's, the stream says it reorders no
/// frames (-bf 0); Windows' decoder holds a lone frame of another back.
/// Made with matrix=bt709 range=tv space=bt709,
/// and with bt601, pc and smpte170m:
/// ffmpeg -f lavfi -i "color=red:s=80x180,format=gbrp[a];
///   color=lime:s=80x180,format=gbrp[b];color=blue:s=80x180,format=gbrp[c];
///   color=0x808080:s=80x180,format=gbrp[d];[a][b][c][d]hstack=4,
///   scale=out_color_matrix=$matrix:out_range=$range,format=yuv420p"
///   -frames:v 1 -c:v libx264 -profile:v high -bf 0 -crf 12
///   -color_range $range -colorspace $space -bsf:v "filter_units=remove_types=6,
///   h264_metadata=colour_primaries=$primaries:transfer_characteristics=$transfer"
///   -f h264
/// with 1 and 13 for the first, and 6 and 6 for the second: Android names
/// no standard for a matrix of other primaries.
const BARS_709: &[u8] = include_bytes!("bars-709.h264");
const BARS_601_FULL: &[u8] = include_bytes!("bars-601-full.h264");
const SIZE: (usize, usize) = (640, 360);
const WAIT: Duration = Duration::from_secs(5);

/// A recorded stream's frames: each after its length in 4 bytes
/// little-endian, a keyframe first.
fn frames(codec: Codec, mut stream: &[u8]) -> Vec<Frame> {
    let mut frames = Vec::new();
    while let Some((len, rest)) = stream.split_first_chunk::<4>() {
        let (data, rest) = rest.split_at(u32::from_le_bytes(*len) as usize);
        frames.push(Frame {
            codec,
            keyframe: frames.is_empty(),
            data: data.to_vec(),
        });
        stream = rest;
    }
    frames
}

/// A decoder, and whether each frame it decodes shows.
fn decoder() -> (Decoder, Receiver<bool>) {
    let (tx, shown) = channel();
    let decoder = Decoder::new(Shows::Watch, move |decoded| {
        let _ = tx.send(decoded.is_ok());
    });
    (decoder, shown)
}

fn decodes_every_picture(frames: &[Frame]) {
    assert_eq!(frames.len(), 10);
    let (tx, pictures) = channel();
    let mut decoder = Decoder::new(Shows::Watch, move |decoded| {
        let _ = tx.send(decoded.map(|p| (p.width(), p.height(), p.stamp())));
    });
    for frame in frames {
        decoder.decode(frame);
    }
    let mut first = None;
    for i in 0..frames.len() {
        let (width, height, stamp) = pictures.recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!((width, height), SIZE);
        let frame = stamp.expect("the stamp survives the codec").frame;
        let first = *first.get_or_insert(frame);
        assert_eq!(frame, first + i as u32, "in order, none lost");
    }
}

#[test]
fn h264_decodes_every_picture_in_order() {
    assert!(decodes(Codec::H264), "every watcher decodes H.264");
    decodes_every_picture(&frames(Codec::H264, H264));
}

#[test]
fn h265_decodes_every_picture_where_the_hardware_has_it() {
    if !decodes(Codec::H265) {
        eprintln!("skipped: this device reports no H.265 decoder");
        return;
    }
    decodes_every_picture(&frames(Codec::H265, H265));
}

#[test]
fn av1_decodes_every_picture_where_the_hardware_has_it() {
    if !decodes(Codec::Av1) {
        eprintln!("skipped: this device reports no AV1 decoder");
        return;
    }
    decodes_every_picture(&av1_units(AV1));
}

/// A decoder, and the stamp of each picture it gives.
fn stamping() -> (Decoder, Receiver<Option<u32>>) {
    let (tx, stamps) = channel();
    let decoder = Decoder::new(Shows::Watch, move |decoded| {
        let _ = tx.send(decoded.ok().and_then(|p| p.stamp()).map(|s| s.frame));
    });
    (decoder, stamps)
}

/// A seek decodes the frames from a keyframe to the one it shows: those
/// before it give no picture, and the one shown is whole.
#[test]
fn skimmed_frames_show_nothing_and_the_frame_after_them_shows_whole() {
    let frames = frames(Codec::H264, H264);
    let (mut first, stamps) = stamping();
    first.decode(&frames[0]);
    let start = stamps
        .recv_timeout(WAIT)
        .unwrap()
        .expect("a stamped picture");
    drop(first);
    let (mut decoder, stamps) = stamping();
    for frame in &frames[..7] {
        assert!(decoder.skim(frame));
    }
    decoder.decode(&frames[7]);
    assert_eq!(stamps.recv_timeout(WAIT), Ok(Some(start + 7)));
    decoder.decode(&frames[8]);
    assert_eq!(stamps.recv_timeout(WAIT), Ok(Some(start + 8)));
}

#[test]
fn after_a_failure_a_decoder_waits_for_a_keyframe() {
    let frames = frames(Codec::H264, H264);
    let (mut decoder, shown) = decoder();
    decoder.decode(&frames[1]);
    assert_eq!(shown.try_recv(), Ok(false), "no keyframe yet");
    decoder.decode(&frames[0]);
    assert_eq!(shown.recv_timeout(WAIT), Ok(true));
    let wrong = Frame {
        codec: Codec::H265,
        ..frames[1].clone()
    };
    decoder.decode(&wrong);
    decoder.decode(&frames[2]);
    assert_eq!(
        shown.try_iter().collect::<Vec<_>>(),
        [false, false],
        "a good frame after a failure waits too"
    );
    decoder.decode(&frames[0]);
    decoder.decode(&frames[1]);
    for _ in 0..2 {
        assert_eq!(shown.recv_timeout(WAIT), Ok(true));
    }
}

/// The first recorded picture: stripes 24 lines high, dark first, under
/// the stamp, and a bright block at the left of the middle.
#[test]
fn a_keyframe_gives_its_picture_at_its_own_size() {
    let streams = [
        frames(Codec::H264, H264),
        frames(Codec::H265, H265),
        av1_units(AV1),
    ];
    for frames in streams {
        let codec = frames[0].codec;
        if !decodes(codec) {
            eprintln!("skipped: this device reports no {codec:?} decoder");
            continue;
        }
        let still = still_of(&frames[0]).expect("a picture");
        assert_eq!((still.width as usize, still.height as usize), SIZE);
        assert_eq!(still.bgra.len(), 640 * 360 * 4);
        // Luma 70, 170 and 230 of the video range.
        assert_pixel(&still, (320, 12), [63; 3]);
        assert_pixel(&still, (320, 36), [179; 3]);
        assert_pixel(&still, (45, 180), [249; 3]);
        assert_pixel(&still, (639, 359), [63; 3]);
        assert_eq!(still_of(&frames[1]), None, "no keyframe");
    }
}

#[test]
fn a_picture_has_the_colors_its_stream_names() {
    for data in [BARS_709, BARS_601_FULL] {
        let still = still_of(&key(data)).expect("a picture");
        assert_eq!((still.width, still.height), (320, 180));
        for y in [2, 90, 179] {
            assert_pixel(&still, (40, y), [0, 0, 255]);
            assert_pixel(&still, (120, y), [0, 255, 0]);
            assert_pixel(&still, (200, y), [255, 0, 0]);
            assert_pixel(&still, (280, y), [128; 3]);
        }
    }
}

fn key(data: &[u8]) -> Frame {
    Frame {
        codec: Codec::H264,
        keyframe: true,
        data: data.to_vec(),
    }
}

#[test]
fn a_keyframe_that_does_not_decode_gives_no_picture() {
    assert_eq!(still_of(&key(&[])), None);
    assert_eq!(still_of(&key(&[7; 100])), None);
    let units = &frames(Codec::H264, H264)[1].data;
    assert_eq!(still_of(&key(units)), None, "no parameter sets");
}

/// A sharer may watch another share, or see the preview of theirs.
#[test]
fn a_still_leaves_a_decoder_at_work_alone() {
    let frames = frames(Codec::H264, H264);
    let (mut decoder, stamps) = stamping();
    let mut first = None;
    for (i, frame) in frames.iter().enumerate() {
        decoder.decode(frame);
        assert!(still_of(&key(BARS_709)).is_some());
        let stamp = stamps.recv_timeout(WAIT).unwrap().expect("its picture");
        assert_eq!(stamp, *first.get_or_insert(stamp) + i as u32);
    }
}

/// Windows decodes on the caller's thread, so the frame fails before
/// `decode` returns; codec.rs tests macOS, which fails it later.
#[cfg(target_os = "windows")]
#[test]
fn a_panic_in_the_picture_callback_fails_that_frame() {
    let frames = frames(Codec::H264, H264);
    let (tx, failed) = channel();
    let mut decoder = Decoder::new(Shows::Watch, move |decoded| match decoded {
        Ok(_) => panic!("a watcher's bug"),
        Err(_) => {
            let _ = tx.send(());
        }
    });
    decoder.decode(&frames[0]);
    assert_eq!(
        failed.try_recv(),
        Ok(()),
        "the frame whose picture panicked counts as failed"
    );
}
