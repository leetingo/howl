mod common;
use common::{Counting, counting};

use howl_audio::{FRAME, Vad};

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Per frame, the score `Vad` returns may differ this much from ONNX
/// Runtime's on the same audio.
const TOLERANCE: f32 = 1e-3;

fn floats(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

/// Each 20 ms frame's score.
fn scores(pcm: &[f32]) -> Vec<f32> {
    let mut vad = Vad::new();
    pcm.as_chunks::<FRAME>().0.iter().map(|f| vad.process(f)).collect()
}

/// The largest difference, and the frame it is at.
fn worst(ours: &[f32], reference: &[f32]) -> (f32, usize) {
    assert_eq!(ours.len(), reference.len());
    ours.iter()
        .zip(reference)
        .map(|(a, b)| (a - b).abs())
        .enumerate()
        .fold((0.0, 0), |m, (i, d)| if d > m.0 { (d, i) } else { m })
}

/// `silero/export.py fixture`: 2 s of speech, a pause and a word's start.
fn fixture() -> (Vec<f32>, Vec<f32>) {
    let pcm = include_bytes!("../silero/fixture.pcm").as_chunks().0.iter();
    let pcm = pcm.map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0).collect();
    (pcm, floats(include_bytes!("../silero/fixture.scores")))
}

#[test]
fn matches_onnx_runtime_on_the_fixture() {
    let (pcm, reference) = fixture();
    let (diff, at) = worst(&scores(&pcm), &reference);
    assert!(diff <= TOLERANCE, "{diff} at frame {at}");
    // The fixture spans both ends of the scale.
    assert!(reference.iter().any(|&s| s < 0.05) && reference.iter().any(|&s| s > 0.95));
}

/// After `reset`, the scores are a fresh Vad's, and neither call touches
/// the heap.
#[test]
fn reset_forgets_all_audio_without_the_heap() {
    let (pcm, _) = fixture();
    let frames = pcm.as_chunks::<FRAME>().0;
    let mut vad = Vad::new();
    let (ours, used) = counting(|| {
        frames[..37].iter().for_each(|f| _ = vad.process(f));
        vad.reset();
        frames.iter().map(|f| vad.process(f)).collect::<Vec<_>>().len()
    });
    // The one allocation is the Vec of scores.
    assert_eq!(used.allocs, 1);
    let mut again = Vad::new();
    let mut fresh = frames.iter().map(|f| again.process(f));
    vad.reset();
    assert!(frames.iter().all(|f| vad.process(f) == fresh.next().unwrap()));
    assert_eq!(ours, frames.len());
}

/// A sample that is not finite counts as silence, so it never stays in the
/// network's state.
#[test]
fn a_sample_that_is_not_finite_is_silence() {
    let (pcm, _) = fixture();
    let frames = pcm.as_chunks::<FRAME>().0;
    let mut bad = frames[3];
    bad[7] = f32::INFINITY;
    bad[8] = f32::NAN;
    let mut silenced = frames[3];
    silenced[7] = 0.0;
    silenced[8] = 0.0;
    let run = |third: &[f32; FRAME]| {
        let mut vad = Vad::new();
        let mut input = frames.to_vec();
        input[3] = *third;
        input.iter().map(|f| vad.process(f)).collect::<Vec<_>>()
    };
    let scores = run(&bad);
    assert!(scores.iter().all(|s| s.is_finite()));
    assert_eq!(scores, run(&silenced));
}

/// Recordings with ONNX Runtime's scores from `silero/export.py score`.
/// SILERO_CHECK names a folder of `NAME.pcm`, 48 kHz mono f32le, each
/// with its `NAME.ref`:
/// `cargo test --release -p howl-audio --test vad -- --ignored --nocapture`.
#[test]
#[ignore]
fn matches_onnx_runtime_on_recordings() {
    let dir = std::env::var("SILERO_CHECK").expect("SILERO_CHECK names a folder");
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "pcm"))
        .collect();
    paths.sort();
    let (mut most, mut frames) = (0.0_f32, 0);
    for path in &paths {
        let pcm = floats(&std::fs::read(path).unwrap());
        let reference = floats(&std::fs::read(path.with_extension("ref")).unwrap());
        let (diff, at) = worst(&scores(&pcm), &reference);
        println!("{}: {} frames, max diff {diff:.2e} at frame {at}", path.display(), reference.len());
        most = most.max(diff);
        frames += reference.len();
    }
    println!("{} recordings, {frames} frames, max diff {most:.2e}", paths.len());
    assert!(!paths.is_empty());
    assert!(most <= TOLERANCE, "{most}");
}
