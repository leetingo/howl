//! The software echo canceller in the loop a Duplex runs it in: what the
//! Media plays comes back through a room into the microphone, and the
//! canceller sits between the microphone and `process`.

mod common;
use common::{Counting, Counts, Rng, counting, encode};

use std::f32::consts::PI;
use std::time::{Duration, Instant};

use howl_audio::{Canceller, FRAME, Media, Port, SAMPLE_RATE, media};

const DELAY: usize = Canceller::DELAY;

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const RATE: f32 = SAMPLE_RATE as f32;

fn db(ratio: f64) -> f64 {
    10.0 * ratio.max(1e-20).log10()
}

fn energy(x: &[f32]) -> f64 {
    x.iter().map(|&s| f64::from(s) * f64::from(s)).sum()
}

fn seconds(at: f32) -> usize {
    (at * RATE) as usize
}

/// A talker: a glottal buzz around `f0` with harmonics falling 6 dB per
/// octave, through the three formants of a vowel that changes with each
/// syllable, in words of 3 to 7 syllables with pauses between, at an RMS of
/// about -22 dBFS while it speaks. `seed` picks the syllable lengths, the
/// vowels and the pauses.
fn talker(f0: f32, length: f32, seed: u32) -> Vec<f32> {
    const VOWELS: [[f32; 3]; 5] = [
        [730.0, 1090.0, 2440.0],
        [270.0, 2290.0, 3010.0],
        [300.0, 870.0, 2240.0],
        [530.0, 1840.0, 2480.0],
        [570.0, 840.0, 2410.0],
    ];
    let mut rng = Rng(seed);
    let len = seconds(length);
    // Each syllable: its start, its length and its vowel; None is a pause.
    let mut plan = Vec::new();
    let mut t = 0;
    while t < len {
        for _ in 0..3 + rng.next() % 5 {
            let n = seconds(0.12 + 0.14 * rng.unit() as f32);
            plan.push((t, n, Some(VOWELS[rng.next() as usize % VOWELS.len()])));
            t += n;
        }
        let n = seconds(0.2 + 0.5 * rng.unit() as f32);
        plan.push((t, n, None));
        t += n;
    }
    let r = (-PI * 80.0 / RATE).exp();
    let (mut phase, mut formant) = (0.0_f32, [[0.0_f32; 2]; 3]);
    let mut out = vec![0.0; len];
    for &(start, n, vowel) in &plan {
        let end = (start + n).min(len);
        let (Some(vowel), Some(samples)) = (vowel, out.get_mut(start..end)) else {
            continue;
        };
        for (j, sample) in samples.iter_mut().enumerate() {
            let t = (start + j) as f32 / RATE;
            let pitch = f0 * (1.0 + 0.15 * (2.0 * PI * 0.9 * t).sin());
            phase = (phase + pitch / RATE).fract();
            let buzz: f32 = (1..)
                .map(|k| k as f32)
                .take_while(|k| k * pitch < 5000.0)
                .map(|k| (2.0 * PI * k * phase).sin() / k)
                .sum();
            let mut y = 0.0;
            for (f, mem) in vowel.iter().zip(&mut formant) {
                let v = buzz + 2.0 * r * (2.0 * PI * f / RATE).cos() * mem[0] - r * r * mem[1];
                *mem = [v, mem[0]];
                y += v * (1.0 - r);
            }
            *sample = y * (PI * j as f32 / n as f32).sin();
        }
    }
    let spoken = out.iter().filter(|s| **s != 0.0).count().max(1);
    let rms = (energy(&out) / spoken as f64).sqrt() as f32;
    let gain = 10_f32.powf(-22.0 / 20.0) / rms;
    out.iter_mut().for_each(|s| *s *= gain);
    out
}

/// A fixed room: the direct path `delay` after the speaker plays it, 6 dB
/// down, and 40 reflections over the next 60 ms that fall 30 dB.
fn room(delay: f32) -> Vec<(usize, f32)> {
    let mut rng = Rng(0x0e_c40);
    let direct = seconds(delay);
    let mut taps = vec![(direct, 0.5)];
    for _ in 0..40 {
        let after = rng.unit() as f32 * 0.06;
        let sign = if rng.next() & 1 == 0 { 1.0 } else { -1.0 };
        let gain = 0.2 * 10_f32.powf(-30.0 * after / 0.06 / 20.0);
        taps.push((direct + seconds(after), sign * gain));
    }
    taps
}

/// What one run left: the echo as it reached the microphone, and what
/// `process` got after the canceller, `DELAY` samples late.
struct Run {
    echo: Vec<f32>,
    sent: Vec<f32>,
    /// Per period: the sample it ended at, and what the canceller's two
    /// calls did on the heap.
    heap: Vec<(usize, Counts)>,
    /// Per period, the canceller's two calls' time.
    took: Vec<Duration>,
}

/// Plays `far` to the Media as a remote talker, and loops what it plays
/// through `room` into a microphone that also hears `near`, in periods of
/// `periods` samples in turn. The canceller runs as a Duplex runs it.
fn run(far: &[f32], near: &[f32], room: &[(usize, f32)], periods: &[usize]) -> Run {
    let (mut media, mut port): (Media, Port) = media().unwrap();
    let packets = encode(far);
    let mut canceller = Canceller::new();
    let len = near.len();
    let mut played = Vec::with_capacity(len);
    let mut echo = vec![0.0; len];
    let mut sent = Vec::with_capacity(len);
    let (mut heap, mut took) = (Vec::new(), Vec::new());
    let (mut mic, mut out) = ([0.0; 4096], [0.0; 4096]);
    let (mut delivered, mut at) = (0, 0);
    for &period in periods.iter().cycle() {
        if at >= len {
            break;
        }
        let n = period.min(len - at);
        // A frame's packet reaches the Port once the frame was spoken.
        while delivered < packets.len() && delivered * FRAME <= at {
            port.deliver(1, delivered as u32, &packets[delivered]);
            delivered += 1;
        }
        for i in at..at + n {
            echo[i] = (room.iter())
                .filter_map(|&(lag, gain)| Some(gain * played.get(i.checked_sub(lag)?)?))
                .sum();
            mic[i - at] = near[i] + echo[i];
        }
        let start = Instant::now();
        let ((), captured) = counting(|| canceller.capture(&mut mic[..n]));
        let capture = start.elapsed();
        media.process(&mic[..n], &mut out[..n]);
        let start = Instant::now();
        let ((), rendered) = counting(|| canceller.render(&out[..n]));
        took.push(capture + start.elapsed());
        heap.push((at + n, add(captured, rendered)));
        played.extend_from_slice(&out[..n]);
        sent.extend_from_slice(&mic[..n]);
        port.collect(|_, _| {});
        at += n;
    }
    sent.drain(..DELAY);
    sent.resize(len, 0.0);
    Run {
        echo,
        sent,
        heap,
        took,
    }
}

fn add(a: Counts, b: Counts) -> Counts {
    Counts {
        allocs: a.allocs + b.allocs,
        frees: a.frees + b.frees,
        live: a.live + b.live,
    }
}

/// Echo return loss enhancement over `[from, to)` seconds, where only the
/// far end talks: how far the canceller lowered the echo.
fn erle(run: &Run, from: f32, to: f32) -> f64 {
    let span = seconds(from)..seconds(to);
    db(energy(&run.echo[span.clone()]) / energy(&run.sent[span]))
}

/// Over `[from, to)` seconds of double talk, against `alone`, what went
/// out when the near end talked with no echo: the level of the part of it
/// that a single gain on `alone` explains, and the level of the rest.
fn kept(run: &Run, alone: &Run, from: f32, to: f32) -> (f64, f64) {
    let span = seconds(from)..seconds(to);
    let (alone, sent) = (&alone.sent[span.clone()], &run.sent[span]);
    let dot: f64 = (alone.iter().zip(sent))
        .map(|(&a, &b)| f64::from(a) * f64::from(b))
        .sum();
    let gain = dot / energy(alone);
    let rest: f64 = (alone.iter().zip(sent))
        .map(|(&a, &b)| (f64::from(b) - gain * f64::from(a)).powi(2))
        .sum();
    (db(gain * gain), db(rest / energy(alone)))
}

/// Callback lengths as WASAPI, AAudio and Core Audio give them.
const PERIODS: [usize; 5] = [441, 512, 480, 1024, 256];

/// The far end talks alone for 8 s, then both talk for 8 s.
fn talk(delay: f32) -> (Run, Run) {
    let far = talker(110.0, 16.0, 1);
    let mut near = talker(190.0, 16.0, 2);
    near[..seconds(8.0)].fill(0.0);
    let room = room(delay);
    let both = run(&far, &near, &room, &PERIODS);
    let alone = run(&vec![0.0; far.len()], &near, &room, &PERIODS);
    (both, alone)
}

/// The floors sit about 3 dB under what each delay measured. In the first
/// 2 s, AEC3 still looks for the delay and fits its filter, and holds the
/// echo down by suppression alone. Later, what goes out while the far end
/// talks alone is near -90 dBFS, which bounds the ERLE. In double talk,
/// AEC3's suppressor turns down the bands that carry echo, near end and
/// all, and lets some echo through.
fn check(delay: f32) {
    let (both, alone) = talk(delay);
    let (early, late) = (erle(&both, 0.0, 2.0), erle(&both, 4.0, 8.0));
    let (gain, rest) = kept(&both, &alone, 9.0, 16.0);
    println!(
        "{delay} s: ERLE {early:.1} dB in 0-2 s, {late:.1} dB in 4-8 s; \
         near end in double talk {gain:.1} dB, rest {rest:.1} dB"
    );
    assert!(early >= 29.0, "early ERLE {early:.1} dB");
    assert!(late >= 58.0, "ERLE {late:.1} dB");
    assert!(gain >= -8.0, "near end {gain:.1} dB");
    assert!(rest <= -4.0, "rest {rest:.1} dB");
}

#[test]
fn echo_falls_and_the_near_end_stays_at_40_ms() {
    check(0.04);
}

#[test]
fn echo_falls_and_the_near_end_stays_at_90_ms() {
    check(0.09);
}

#[test]
fn echo_falls_and_the_near_end_stays_at_150_ms() {
    check(0.15);
}

/// Sonora frees a 260-byte buffer of its comfort noise generator once,
/// after 1000 blocks of 4 ms in which the microphone did not clip, and
/// touches the heap at no other time. These talkers never clip, so the free
/// comes 4 s in.
#[test]
fn the_canceller_never_allocates_and_frees_only_once_4_s_in() {
    let far = talker(110.0, 10.0, 3);
    let near = talker(190.0, 10.0, 4);
    let run = run(&far, &near, &room(0.09), &PERIODS);
    let allocs: usize = run.heap.iter().map(|(_, c)| c.allocs).sum();
    assert_eq!(allocs, 0);
    let frees: Vec<usize> = (run.heap.iter())
        .filter(|(_, c)| c.frees > 0)
        .map(|&(at, _)| at)
        .collect();
    assert!(
        matches!(frees[..], [at] if (seconds(3.9)..seconds(4.2)).contains(&at)),
        "frees at {frees:?}"
    );
}

/// Noise into the microphone, with nothing played: it comes out `DELAY`
/// samples late, and the samples pass on nearly whole.
#[test]
fn the_microphone_comes_out_19_ms_late() {
    let mut rng = Rng(7);
    let noise: Vec<f32> = (0..seconds(2.0))
        .map(|_| 0.05 * (rng.unit() as f32 * 2.0 - 1.0))
        .collect();
    let run = run(&vec![0.0; noise.len()], &noise, &[], &PERIODS);
    let span = seconds(0.5)..seconds(1.9);
    let alike = |lag: usize| {
        let dot: f64 = (noise[span.clone()]
            .iter()
            .zip(&run.sent[span.start + lag..]))
        .map(|(&a, &b)| f64::from(a) * f64::from(b))
        .sum();
        dot / energy(&noise[span.clone()])
    };
    assert!(alike(0) > 0.85, "{}", alike(0));
    assert!((1..64).all(|lag| alike(lag) < 0.2));
}

/// `cargo test --release -p howl-audio --test canceller -- --ignored`:
/// the canceller's time per 10 ms chunk, one chunk per period.
#[test]
#[ignore = "a measurement; run it in release"]
fn cost() {
    let far = talker(110.0, 60.0, 5);
    let near = talker(190.0, 60.0, 6);
    let run = run(&far, &near, &room(0.09), &[480]);
    let mut took = run.took;
    took.sort();
    let at = |q: f64| took[((took.len() - 1) as f64 * q) as usize];
    println!(
        "{} chunks: P50 {:?}, P99 {:?}, max {:?}",
        took.len(),
        at(0.5),
        at(0.99),
        took[took.len() - 1]
    );
}
