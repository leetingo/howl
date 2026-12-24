//! The software echo canceller in the loop a Duplex runs it in: what the
//! Media plays comes back through a room into the microphone, and the
//! canceller sits between the microphone and `process`.

mod common;
use common::{Counting, Counts, Rng, counting, encode};

use std::f32::consts::PI;
use std::time::{Duration, Instant};

use howl_audio::{
    Canceller, Encoder, FRAME, MAX_PACKET, Media, Mic, Port, SAMPLE_RATE, Stereo, media,
};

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

/// The way from one side's speaker to the microphone: delays in samples
/// and their gains.
type Path = Vec<(usize, f32)>;

/// A fixed room with both sides' speakers in one place: the direct path
/// `delay` after they play it, 6 dB down, and 40 reflections over the next
/// 60 ms that fall 30 dB.
fn room(delay: f32) -> [Path; 2] {
    [path(delay, 0x0e_c40), path(delay, 0x0e_c40)]
}

/// `room` with the right speaker 17 cm further away and its own
/// reflections, as a laptop's or a desk's two speakers are.
fn wide_room(delay: f32) -> [Path; 2] {
    [path(delay, 0x0e_c40), path(delay + 0.0005, 0x51_de5)]
}

fn path(delay: f32, seed: u32) -> Path {
    let mut rng = Rng(seed);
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
/// `process` got after the canceller, as late as the canceller was at the
/// end.
struct Run {
    echo: Vec<f32>,
    sent: Vec<f32>,
    /// The canceller's delay at the end.
    delay: usize,
    /// Per period: the sample it ended at, and what the canceller's two
    /// calls did on the heap.
    heap: Vec<(usize, Counts)>,
    /// Per period, the canceller's two calls' time.
    took: Vec<Duration>,
}

/// Stereo packets of `sound`, as a share sends it.
fn share_packets(sound: &[Stereo]) -> Vec<Vec<u8>> {
    let mut encoder = Encoder::share().unwrap();
    let mut buf = [0; MAX_PACKET];
    let packet = |frame: &[Stereo; FRAME]| {
        let len = encoder.encode(frame.as_flattened(), &mut buf).unwrap();
        buf[..len].to_vec()
    };
    sound.as_chunks().0.iter().map(packet).collect()
}

/// `run_with_share`, with no share.
fn run(far: &[f32], near: &[f32], room: &[Path; 2], periods: &[usize]) -> Run {
    run_with_share(far, &[], near, room, periods)
}

/// Plays `far` to the Media as a remote talker and `share` as a share's
/// sound, and loops what each side plays, 6 dB down, through its path of
/// `room` into a microphone that also hears `near`, in periods of `periods`
/// samples in turn. The canceller runs as a Duplex runs it.
fn run_with_share(
    far: &[f32],
    share: &[Stereo],
    near: &[f32],
    room: &[Path; 2],
    periods: &[usize],
) -> Run {
    let (mut media, mut port): (Media, Port) = media().unwrap();
    let boundary = port.boundary();
    let (packets, share) = (encode(far), share_packets(share));
    let mut canceller = Canceller::new();
    let len = near.len();
    let mut played: Vec<Stereo> = Vec::with_capacity(len);
    let mut echo = vec![0.0; len];
    let mut sent = Vec::with_capacity(len);
    let (mut heap, mut took) = (Vec::new(), Vec::new());
    let (mut mic, mut out) = ([0.0; 4096], [[0.0; 2]; 4096]);
    let (mut delivered, mut at) = (0, 0);
    for &period in periods.iter().cycle() {
        if at >= len {
            break;
        }
        let n = period.min(len - at);
        // A frame's packet reaches the Port once the frame was spoken.
        while delivered < packets.len() && delivered * FRAME <= at {
            port.deliver(1, delivered as u32, &packets[delivered]);
            if let Some(share) = share.get(delivered) {
                port.deliver_share(2, delivered as u32, share, Duration::ZERO);
            }
            delivered += 1;
        }
        for i in at..at + n {
            echo[i] = (room.iter().enumerate())
                .flat_map(|(side, path)| path.iter().map(move |&(lag, gain)| (side, lag, gain)))
                .filter_map(|(side, lag, gain)| {
                    Some(0.5 * gain * played.get(i.checked_sub(lag)?)?[side])
                })
                .sum();
            mic[i - at] = near[i] + echo[i];
        }
        let start = Instant::now();
        let ((), captured) = counting(|| canceller.capture(&mut mic[..n]));
        let capture = start.elapsed();
        let mic_at = Mic {
            epoch: boundary.epoch(),
            ..Mic::default()
        };
        media.process(&mic[..n], mic_at, &mut out[..n], None);
        let start = Instant::now();
        let ((), rendered) = counting(|| canceller.render(&out[..n]));
        took.push(capture + start.elapsed());
        heap.push((at + n, add(captured, rendered)));
        played.extend_from_slice(&out[..n]);
        sent.extend_from_slice(&mic[..n]);
        port.collect(|_, _| {});
        at += n;
    }
    let delay = canceller.delay();
    sent.drain(..delay);
    sent.resize(len, 0.0);
    Run {
        echo,
        sent,
        delay,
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

/// The ERLE once the canceller has settled: the median of the far end as in
/// `talk` and of two that start a little later. AEC3 now and then lets some
/// 50 ms of echo through. Of 1200 far ends that differed only in their
/// start, 50 fell under 58 dB for it, down to 41.
fn settled(both: &Run, delay: f32) -> f64 {
    let later = [0.01, 0.02].map(|start| {
        let mut far = vec![0.0; seconds(start)];
        far.extend(talker(110.0, 8.0, 1));
        let near = vec![0.0; far.len()];
        run(&far, &near, &room(delay), &PERIODS)
    });
    let mut all = [both, &later[0], &later[1]].map(|run| erle(run, 4.0, 8.0));
    all.sort_by(f64::total_cmp);
    all[1]
}

/// The floors sit about 3 dB under what each delay measured. In the first
/// 2 s, AEC3 still looks for the delay and fits its filter, and holds the
/// echo down by suppression alone. Later, what goes out while the far end
/// talks alone is near -90 dBFS, which bounds the ERLE. In double talk,
/// AEC3's suppressor turns down the bands that carry echo, near end and
/// all, and lets some echo through.
fn check(delay: f32) {
    let (both, alone) = talk(delay);
    let (early, late) = (erle(&both, 0.0, 2.0), settled(&both, delay));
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
    let sides = (game(10.0, 11).into_iter()).zip(game(10.0, 12));
    let share: Vec<Stereo> = sides.map(|(l, r)| [l, r]).collect();
    let run = run_with_share(&far, &share, &near, &wide_room(0.09), &PERIODS);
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

/// Noise into the microphone, with nothing played, in periods of one
/// length: it comes out as late as the canceller says, 9 ms for whole
/// chunks, and the samples pass on nearly whole.
#[test]
fn the_microphone_comes_out_as_late_as_the_canceller_says() {
    let mut rng = Rng(7);
    let noise: Vec<f32> = (0..seconds(2.0))
        .map(|_| 0.05 * (rng.unit() as f32 * 2.0 - 1.0))
        .collect();
    for (period, delay) in [(480, 430), (960, 430), (441, 907), (192, 814)] {
        let run = run(
            &vec![0.0; noise.len()],
            &noise,
            &[vec![], vec![]],
            &[period],
        );
        assert_eq!(run.delay, delay, "period {period}");
        let span = seconds(0.5)..seconds(1.9);
        let alike = |lag: usize| {
            let dot: f64 = (noise[span.clone()]
                .iter()
                .zip(&run.sent[span.start + lag..]))
            .map(|(&a, &b)| f64::from(a) * f64::from(b))
            .sum();
            dot / energy(&noise[span.clone()])
        };
        assert!(alike(0) > 0.85, "period {period}: {}", alike(0));
        assert!((1..64).all(|lag| alike(lag) < 0.2), "period {period}");
    }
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

/// A game's sound at an RMS of -26 dBFS: noise that comes and goes twice a
/// second, over 80 Hz to 6 kHz. `seed` picks the noise.
fn game(length: f32, seed: u32) -> Vec<f32> {
    let mut rng = Rng(seed);
    let (mut low, mut slow) = (0.0_f32, 0.0_f32);
    let mut out: Vec<f32> = (0..seconds(length))
        .map(|i| {
            let white = rng.unit() as f32 * 2.0 - 1.0;
            low += 0.54 * (white - low);
            slow += 0.01 * (low - slow);
            let beat = (2.0 * PI * 2.0 * i as f32 / RATE).sin();
            (low - slow) * (0.6 + 0.4 * beat)
        })
        .collect();
    let rms = (energy(&out) / out.len() as f64).sqrt() as f32;
    let gain = 10_f32.powf(-26.0 / 20.0) / rms;
    out.iter_mut().for_each(|s| *s *= gain);
    out
}

/// The echo of a share's sound falls wherever it plays from: on the left
/// alone, with nothing in common between the sides, with one side the
/// other turned over, and under a voice in the centre. The floor sits 3 dB
/// under the least of them. A canceller that heard only the mix of both
/// sides left the second at 13 dB and the third whole.
#[test]
fn the_echo_of_a_share_in_stereo_falls() {
    let voice = talker(110.0, 8.0, 1);
    let silence = vec![0.0; voice.len()];
    let sides = [game(8.0, 11), game(8.0, 12)];
    let share = |right: f32| -> Vec<Stereo> {
        let sides = sides[0].iter().zip(&sides[1]);
        sides.map(|(&l, &r)| [l, right * r]).collect()
    };
    for (what, voice, share) in [
        ("on the left", &silence, share(0.0)),
        ("two sides", &silence, share(1.0)),
        (
            "opposite sides",
            &silence,
            sides[0].iter().map(|&s| [s, -s]).collect(),
        ),
        ("two sides and a voice", &voice, share(1.0)),
    ] {
        let run = run_with_share(voice, &share, &silence, &wide_room(0.09), &PERIODS);
        let (early, late) = (erle(&run, 0.0, 2.0), erle(&run, 4.0, 8.0));
        println!("{what}: ERLE {early:.1} dB in 0-2 s, {late:.1} dB in 4-8 s");
        assert!(late >= 32.0, "{what}: ERLE {late:.1} dB");
    }
}
