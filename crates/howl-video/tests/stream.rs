//! Recorded shares decode on each platform that decodes: every picture, at
//! its size, in order, with its stamp. They need no encoder, so they run
//! on iOS too; on the simulator, with one booted:
//! `CARGO_TARGET_AARCH64_APPLE_IOS_SIM_RUNNER="xcrun simctl spawn booted"
//! cargo test -p howl-video --target aarch64-apple-ios-sim --test stream`.
#![cfg(any(target_vendor = "apple", target_os = "windows"))]

use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use howl_video::{Codec, Decoder, Frame, Shows, decodes};

mod common;
use common::av1_units;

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
