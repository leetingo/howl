mod common;
use common::{Counting, Rng, counting, level, voice};

use std::array;
use std::time::{Duration, Instant};

use howl_audio::{
    Denoiser, FRAME, Gate, Heard, LEVEL_FLOOR, Mic, PreRoll, SAMPLE_RATE, Threshold, Vad,
};

const RATE: f32 = SAMPLE_RATE as f32;
// The rules under test, written out so that changing one fails a test.
const OPEN: f32 = 0.5;
const VERIFY: f32 = 0.10;
const PRE_ROLL: usize = 4;
const HANGOVER: usize = 15;
/// Frames in which the network ran before a fresh Denoiser reports.
const WARMUP: usize = 4;

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn db(x: f32) -> f32 {
    20.0 * x.max(1e-12).log10()
}

fn frames(pcm: &[f32]) -> impl Iterator<Item = [f32; FRAME]> + '_ {
    pcm.as_chunks::<FRAME>().0.iter().copied()
}

#[derive(Clone, Copy, Debug)]
enum Noise {
    White,
    /// Paul Kellet's filter: -3 dB per octave from 40 Hz up.
    Pink,
}

/// `seconds` of noise whose RMS level is `dbfs`.
fn noise(kind: Noise, dbfs: f32, seconds: f32, seed: u32) -> Vec<f32> {
    let mut rng = Rng(seed);
    let mut b = [0.0_f32; 3];
    let mut out: Vec<f32> = (0..(seconds * RATE) as usize)
        .map(|_| {
            let w = rng.unit() as f32 * 2.0 - 1.0;
            match kind {
                Noise::White => w,
                Noise::Pink => {
                    b[0] = 0.99765 * b[0] + w * 0.099_046;
                    b[1] = 0.963 * b[1] + w * 0.296_516_4;
                    b[2] = 0.57 * b[2] + w * 1.052_691_3;
                    b[0] + b[1] + b[2] + w * 0.1848
                }
            }
        })
        .collect();
    let gain = 10_f32.powf(dbfs / 20.0) / level(&out);
    for s in &mut out {
        *s *= gain;
    }
    out
}

fn add(a: &[f32], b: &[f32]) -> Vec<f32> {
    a.iter().zip(b).map(|(a, b)| a + b).collect()
}

/// The denoised signal and each frame's voice probability.
fn run(pcm: &[f32]) -> (Vec<f32>, Vec<f32>) {
    let mut d = Denoiser::new();
    let mut out = Vec::with_capacity(pcm.len());
    let mut voice = Vec::new();
    for mut f in frames(pcm) {
        voice.push(d.process(&mut f));
        out.extend_from_slice(&f);
    }
    (out, voice)
}

/// Each frame's RNNoise rating and Silero score.
fn scores(pcm: &[f32]) -> Vec<(f32, f32)> {
    let mut vad = Vad::new();
    let silero = frames(pcm).map(|f| vad.process(&f));
    run(pcm).1.into_iter().zip(silero).collect()
}

/// The frames the gate sends, by index, in the order sent.
fn sent(heard: impl IntoIterator<Item = Heard>) -> Vec<usize> {
    let (mut g, mut held) = (Gate::new(), PreRoll::new());
    let mut sent = Vec::new();
    for (i, heard) in heard.into_iter().enumerate() {
        held.take(i, g.step(heard), |i| sent.push(i));
    }
    sent
}

/// The frames the gate sends with `threshold`, from each frame's RNNoise
/// rating, Silero score and denoised level in dBFS.
fn gated(threshold: Threshold, rated: impl IntoIterator<Item = (f32, f32, f32)>) -> Vec<usize> {
    sent(rated.into_iter().map(|(r, s, l)| threshold.hears(r, s, l)))
}

/// The frames the gate sends at its default, which ignores the level.
fn gate(scores: &[(f32, f32)]) -> Vec<usize> {
    gated(
        Threshold::Auto,
        scores.iter().map(|&(r, s)| (r, s, f32::NAN)),
    )
}

/// Each frame's RNNoise rating, Silero score and denoised level in dBFS.
fn rated(pcm: &[f32]) -> Vec<(f32, f32, f32)> {
    let (clean, _) = run(pcm);
    let levels = frames(&clean).map(|f| db(level(&f)));
    scores(pcm)
        .into_iter()
        .zip(levels)
        .map(|((r, s), l)| (r, s, l))
        .collect()
}

/// The first word starts in the second half of a frame.
const WORDS: [(f32, f32); 3] = [(0.63, 1.4), (2.0, 2.6), (3.4, 4.4)];
/// Frames after a word's end that RNNoise may still rate as voice: its
/// output lags one frame, and its rating fell under OPEN up to 4 frames
/// after a synthetic word with pink noise 10 dB under it.
const TAIL: usize = 4;

/// Whether frame `i` overlaps the span from `start` to `end` seconds.
fn spoken_in(i: usize, start: f32, end: f32) -> bool {
    let frame = 0.02;
    i as f32 * frame < end && (i + 1) as f32 * frame > start
}

fn spoken(i: usize) -> bool {
    WORDS.iter().any(|&(a, b)| spoken_in(i, a, b))
}

#[test]
fn voice_keeps_its_level() {
    let clean = voice(5.0, &WORDS);
    let (out, _) = run(&clean);
    let change = db(level(&out)) - db(level(&clean));
    assert!(change.abs() < 2.0, "voice level changed by {change:.1} dB");
}

#[test]
fn noise_falls_by_40_db() {
    for kind in [Noise::White, Noise::Pink] {
        for dbfs in [-50.0, -30.0] {
            let (out, _) = run(&noise(kind, dbfs, 3.0, 9));
            // RNNoise needs about a second to learn the noise.
            let after = db(level(&out[SAMPLE_RATE as usize..]));
            assert!(
                after < dbfs - 40.0,
                "{kind:?} at {dbfs} dBFS: {after:.1} dBFS out"
            );
        }
    }
}

#[test]
fn voice_rates_high_and_noise_low() {
    let pcm = add(&voice(5.0, &WORDS), &noise(Noise::Pink, -40.0, 5.0, 9));
    let (_, voice) = run(&pcm);
    let (words, pauses): (Vec<_>, Vec<_>) = voice.iter().enumerate().partition(|(i, _)| spoken(*i));
    let heard = words.iter().filter(|(_, p)| **p >= OPEN).count();
    assert!(
        heard * 10 >= words.len() * 9,
        "{heard} of {} voiced frames",
        words.len()
    );
    let false_voice: Vec<_> = pauses
        .iter()
        .filter(|(i, p)| **p >= OPEN && !(1..=TAIL).any(|k| i.checked_sub(k).is_some_and(spoken)))
        .collect();
    assert!(false_voice.is_empty(), "{false_voice:?}");
}

#[test]
fn either_half_of_a_frame_rates_it() {
    // The first word warms the network up. In frame 50 only the second half
    // rates the second word, which starts there; in frame 66 only the first
    // half does, after it ended in frame 65.
    let (_, voice) = run(&voice(2.0, &[(0.2, 0.6), (1.01, 1.31)]));
    assert!(voice[50] >= OPEN, "start {:?}", &voice[49..52]);
    assert!(voice[66] >= OPEN, "end {:?}", &voice[65..68]);
}

#[test]
fn fresh_state_reports_once_the_network_ran_on_4_frames() {
    // Silence does not run the network, so it does not count.
    let pcm = [vec![0.0; FRAME * 50], noise(Noise::White, -30.0, 0.4, 9)].concat();
    let (_, voice) = run(&pcm);
    assert!(voice[..50 + WARMUP].iter().all(|p| *p == 0.0), "{voice:?}");
    assert!(voice[50 + WARMUP] > 0.0, "{voice:?}");
}

#[test]
fn a_frame_counts_for_the_warmup_if_either_half_ran_the_network() {
    // A short burst at a frame's start runs the network in its first half
    // only. The silent frame after each runs it in neither half and must not
    // undo the count.
    let burst = &noise(Noise::White, -70.0, 0.01, 9)[..60];
    let mut pcm = Vec::new();
    for _ in 0..WARMUP {
        pcm.extend(burst);
        pcm.extend(vec![0.0; 2 * FRAME - burst.len()]);
    }
    pcm.extend(noise(Noise::White, -30.0, 0.2, 9));
    let (_, voice) = run(&pcm);
    assert!(voice[..2 * WARMUP].iter().all(|p| *p == 0.0), "{voice:?}");
    assert!(voice[2 * WARMUP] > 0.0, "{voice:?}");
}

#[test]
fn rnnoise_hears_samples_in_the_16_bit_range() {
    // RNNoise skips its network, and rates 0, under an energy that white
    // noise reaches between -100 and -97 dBFS in 16-bit units.
    for (dbfs, runs) in [(-103.0, false), (-94.0, true)] {
        let (_, voice) = run(&noise(Noise::White, dbfs, 1.0, 9));
        let rated = voice[WARMUP..].iter().all(|p| *p > 0.0);
        let silent = voice.iter().all(|p| *p == 0.0);
        assert!(if runs { rated } else { silent }, "{dbfs} dBFS: {voice:?}");
    }
}

#[test]
fn noise_does_not_open_the_gate() {
    // From a fresh state and after digital silence, which once used up the
    // warm-up while the network did not run.
    for kind in [Noise::White, Noise::Pink] {
        for dbfs in [-60.0, -50.0, -40.0] {
            for seed in 1..=8 {
                for lead in [0, 50] {
                    let pcm = [vec![0.0; FRAME * lead], noise(kind, dbfs, 2.0, seed * 7919)];
                    let scores = scores(&pcm.concat());
                    assert!(
                        gate(&scores).is_empty(),
                        "{kind:?} at {dbfs} dBFS, seed {seed}, {lead} silent frames: {scores:?}"
                    );
                }
            }
        }
    }
}

/// RNNoise's fastest code that this CPU and OS run: AVX2 code on a CPU
/// whose OS does not save the YMM registers would fault.
#[cfg(target_arch = "x86_64")]
#[test]
#[allow(unsafe_code)]
fn rnnoise_picks_simd_this_machine_runs() {
    unsafe extern "C" {
        fn rnn_select_arch() -> std::ffi::c_int;
    }
    // SAFETY: it takes nothing and only reads what the CPU supports.
    let level = unsafe { rnn_select_arch() };
    let want = match () {
        _ if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") => 2,
        _ if is_x86_feature_detected!("sse4.1") => 1,
        _ => 0,
    };
    assert_eq!(level, want);
}

#[test]
fn silence_stays_silent() {
    let (out, voice) = run(&[0.0; FRAME * 50]);
    assert!(out.iter().all(|s| *s == 0.0));
    assert!(voice.iter().all(|p| *p == 0.0));
}

#[test]
fn a_bad_sample_does_not_stick() {
    let mut pcm = voice(4.0, &WORDS);
    pcm[20 * FRAME + 10] = f32::NAN;
    pcm[40 * FRAME + 10] = f32::INFINITY;
    pcm[50 * FRAME + 10] = f32::NEG_INFINITY;
    // Finite, but infinite once scaled to the 16-bit range.
    pcm[60 * FRAME + 10] = f32::MAX;
    let (out, voice) = run(&pcm);
    assert!(out.iter().all(|s| s.is_finite()));
    let late = (100..200).filter(|i| spoken(*i));
    assert!(late.clone().all(|i| voice[i] >= OPEN), "{voice:?}");
}

#[test]
fn rnnoise_allocates_through_rust_and_only_in_new() {
    let pcm = add(
        &voice(1.0, &[(0.2, 0.8)]),
        &noise(Noise::White, -40.0, 1.0, 9),
    );
    let input: Vec<_> = frames(&pcm).collect();
    // Nothing in Rust allocates here, so these come from C.
    let (mut d, new) = counting(Denoiser::new);
    assert!(
        new.allocs > 0,
        "RNNoise's allocations pass through Rust's allocator"
    );
    let (mut gate, mut held, mut vad) = (Gate::new(), PreRoll::new(), Vad::new());
    let (sent, used) = counting(|| {
        let mut sent = 0;
        for f in &input {
            let silero = vad.process(f);
            let mut f = *f;
            let voice = d.process(&mut f);
            let heard = Threshold::Level(-50).hears(voice, silero, db(level(&f)));
            held.take(f, gate.step(heard), |_| sent += 1);
        }
        sent
    });
    assert_eq!(used.heap(), 0);
    assert!(sent > 0, "the loop ran the voice through the gate");
    let ((), dropped) = counting(|| drop(d));
    assert_eq!(
        new.frees + dropped.frees,
        new.allocs,
        "RNNoise frees what it allocated"
    );
}

const QUIET: Heard = Heard {
    speech: false,
    verified: false,
};
const SPEECH: Heard = Heard {
    speech: true,
    verified: true,
};
const UNVERIFIED: Heard = Heard {
    speech: true,
    verified: false,
};
const ONLY_VERIFIED: Heard = Heard {
    speech: false,
    verified: true,
};

#[test]
fn the_threshold_hears_speech_from_rnnoise_and_verifies_it_with_silero() {
    let auto = Threshold::Auto;
    assert_eq!(auto.hears(OPEN, VERIFY, f32::NAN), SPEECH);
    assert_eq!(auto.hears(OPEN - 1e-6, VERIFY, f32::NAN), ONLY_VERIFIED);
    assert_eq!(auto.hears(OPEN, VERIFY - 1e-6, f32::NAN), UNVERIFIED);
    // The level applies to RNNoise's speech alone.
    assert_eq!(Threshold::Level(-30).hears(1.0, 1.0, -30.0), SPEECH);
    assert_eq!(Threshold::Level(-30).hears(1.0, 1.0, -30.5), ONLY_VERIFIED);
}

#[test]
fn gate_rules() {
    let quiet = |n| vec![QUIET; n];
    let on = |n| vec![SPEECH; n];
    let h = HANGOVER;
    let cases: [(&str, Vec<Heard>, Vec<usize>); 11] = [
        ("closed on silence", quiet(40), vec![]),
        (
            "one verified speech frame opens it: PRE_ROLL frames before, HANGOVER after",
            [quiet(10), on(1), quiet(h + 5)].concat(),
            (10 - PRE_ROLL..11 + h).collect(),
        ),
        (
            "a talk at the start has less to send before it",
            [on(1), quiet(h + 5)].concat(),
            (0..1 + h).collect(),
        ),
        (
            "a speech frame in the hangover's last frame restarts it",
            [quiet(10), on(1), quiet(h), on(1), quiet(h + 5)].concat(),
            (10 - PRE_ROLL..12 + 2 * h).collect(),
        ),
        (
            "frames already sent are not sent again",
            [on(1), quiet(h + 1), on(1), quiet(h + 5)].concat(),
            (0..3 + 2 * h).collect(),
        ),
        (
            "speech Silero does not verify does not open it",
            vec![UNVERIFIED; 40],
            vec![],
        ),
        (
            "the first verified speech frame opens it",
            [quiet(10), vec![UNVERIFIED; 5], on(1), quiet(h + 5)].concat(),
            (15 - PRE_ROLL..16 + h).collect(),
        ),
        (
            "Silero alone does not open it",
            vec![ONLY_VERIFIED; 40],
            vec![],
        ),
        (
            "a verified frame after the speech ended does not open it",
            [UNVERIFIED, ONLY_VERIFIED, ONLY_VERIFIED, QUIET].repeat(10),
            vec![],
        ),
        (
            "speech Silero does not verify does not hold it open",
            [quiet(10), on(1), vec![UNVERIFIED; h + 5]].concat(),
            (10 - PRE_ROLL..11 + h).collect(),
        ),
        (
            "Silero alone does not hold it open",
            [quiet(10), on(1), vec![ONLY_VERIFIED; h + 5]].concat(),
            (10 - PRE_ROLL..11 + h).collect(),
        ),
    ];
    for (name, input, want) in cases {
        assert_eq!(sent(input), want, "{name}");
    }
}

/// The gate sends what the reference rule in `gate-traces.py` sends, frame
/// by frame, on the voice study's RNNoise ratings and Silero scores of real
/// speech, noise and echo. GATE_TRACES names what `gate-traces.py` writes:
/// `cargo test -p howl-audio --test denoise -- --ignored the_gate_matches`.
#[test]
#[ignore]
fn the_gate_matches_the_study_replay() {
    let path = std::env::var("GATE_TRACES").expect("GATE_TRACES names a file");
    let text = std::fs::read_to_string(path).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let (mut traces, mut frames) = (0, 0);
    for trace in lines.as_chunks::<4>().0 {
        let numbers =
            |line: &str| -> Vec<f32> { line.split(' ').map(|n| n.parse().unwrap()).collect() };
        let (rnnoise, silero) = (numbers(trace[1]), numbers(trace[2]));
        let want: Vec<i64> = trace[3].split(' ').map(|n| n.parse().unwrap()).collect();
        // zip stops at the shorter list, so a missing score would go unchecked.
        assert_eq!(rnnoise.len(), want.len(), "{}", trace[0]);
        assert_eq!(silero.len(), want.len(), "{}", trace[0]);
        let (mut g, mut held) = (Gate::new(), PreRoll::new());
        let mut got = vec![-1; want.len()];
        for (i, (&r, &s)) in rnnoise.iter().zip(&silero).enumerate() {
            let step = g.step(Threshold::Auto.hears(r, s, f32::NAN));
            held.take(i, step, |j| got[j] = i as i64);
        }
        assert_eq!(got, want, "{}", trace[0]);
        traces += 1;
        frames += want.len();
    }
    println!("{traces} traces, {frames} frames: every frame as the reference rule sends it");
    assert_eq!(traces, 202);
}

/// After `close`, a word sends nothing held from before it, and the
/// hangover ends.
#[test]
fn a_closed_gate_starts_over() {
    let (mut g, mut held) = (Gate::new(), PreRoll::new());
    let mut sent = Vec::new();
    for i in 0..PRE_ROLL {
        held.take(i, g.step(QUIET), |i| sent.push(i));
    }
    g.close();
    held.clear();
    held.take(100, g.step(SPEECH), |i| sent.push(i));
    assert_eq!(sent, [100], "a frame held before the close went out");
    held.take(101, g.step(QUIET), |i| sent.push(i));
    assert_eq!(sent, [100, 101]);
    g.close();
    held.clear();
    held.take(200, g.step(QUIET), |i| sent.push(i));
    assert_eq!(sent, [100, 101], "a close also ends the hangover");
}

/// For each word: frames lost from its start, and frames sent after its
/// end. Output frame `i + 1` carries input frame `i`.
fn gate_latency(scores: &[(f32, f32)], words: &[(f32, f32)]) -> Vec<(usize, usize)> {
    latency(&gate(scores), words)
}

/// For each word: frames lost from its start, and frames sent after its
/// end, of the frames `sent`.
fn latency(sent: &[usize], words: &[(f32, f32)]) -> Vec<(usize, usize)> {
    let out = |i: usize| sent.contains(&(i + 1));
    words
        .iter()
        .map(|&(a, b)| {
            let first = (0..).find(|&i| spoken_in(i, a, b)).unwrap();
            let last = (first..).find(|&i| !spoken_in(i, a, b)).unwrap() - 1;
            let lost = (first..=last).take_while(|&i| !out(i)).count();
            let after = (last + 1..).take_while(|&i| out(i)).count();
            (lost, after)
        })
        .collect()
}

#[test]
fn gate_sends_whole_words_not_pauses() {
    let pcm = add(&voice(6.0, &WORDS), &noise(Noise::Pink, -40.0, 6.0, 9));
    let scores = scores(&pcm);
    for (lost, after) in gate_latency(&scores, &WORDS) {
        assert_eq!(lost, 0, "frames lost at a word's start");
        assert!(
            (HANGOVER - 1..=HANGOVER + TAIL).contains(&after),
            "sent {after} frames after a word"
        );
    }
    let sent = gate(&scores).len();
    let spoken = (0..scores.len()).filter(|i| spoken(*i)).count();
    assert!(
        sent <= spoken + WORDS.len() * (PRE_ROLL + HANGOVER + TAIL),
        "sent {sent} frames for {spoken} spoken"
    );
}

/// Short answers (40/60/80/100 ms vowels after 1 s of digital silence) open
/// the gate promptly and include the vowel's first frame on both raw and
/// denoised paths.
#[test]
fn short_answers_after_silence_open_and_keep_first_frame() {
    use howl_audio::{Decoder, media};
    for &ms in &[40_usize, 60, 80, 100] {
        let pcm = voice(1.5, &[(1.0, 1.0 + ms as f32 / 1000.0)]);
        for denoise in [false, true] {
            let (mut m, mut port) = media().unwrap();
            port.set_denoise(denoise);
            let boundary = port.boundary();
            let mut sent: Vec<(u32, Vec<u8>)> = Vec::new();
            let mut open_at = None;
            for (at, f) in (0..).zip(frames(&pcm)) {
                let mic = Mic {
                    epoch: boundary.epoch(),
                    ..Mic::default()
                };
                m.process(&f, mic, &mut [[0.0; 2]; FRAME], None);
                port.collect(|frame, pkt| {
                    // The gate opens on the frame the pre-roll goes with.
                    open_at.get_or_insert(at);
                    sent.push((frame, pkt.to_vec()));
                });
            }
            assert!(
                !sent.is_empty(),
                "short answer {ms} ms (denoise={denoise}) sent nothing"
            );
            let open_frame = open_at.unwrap();
            assert!(
                open_frame <= 52,
                "short answer {ms} ms (denoise={denoise}) opened late at frame {open_frame}"
            );
            // Frame 50 is the vowel's first frame (frame 51 carries it after RNNoise's 20 ms lag).
            let target = if denoise { 51 } else { 50 };
            let (_, first_vowel_pkt) =
                sent.iter().find(|(f, _)| *f == target).unwrap_or_else(|| {
                    panic!(
                        "short answer {ms} ms (denoise={denoise}) missed frame {target}: {:?}",
                        sent.iter().map(|(f, _)| f).collect::<Vec<_>>()
                    )
                });
            let mut dec = Decoder::new().unwrap();
            let mut decoded = [0.0; FRAME];
            dec.decode(first_vowel_pkt, &mut decoded).unwrap();
            let peak = decoded.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
            assert!(
                peak > 0.02,
                "short answer {ms} ms (denoise={denoise}) frame {target} silent (peak={peak})"
            );
        }
    }
}

/// `Denoiser::reset` allocates nothing and drops all overlap/filter/RNN state
/// so silence after reset produces exact zeros.
#[test]
fn denoiser_reset_allocates_nothing_and_clears_history() {
    let speech = voice(0.5, &[(0.0, 0.5)]);
    let mut d = Denoiser::new();
    for mut f in frames(&speech) {
        d.process(&mut f);
    }
    let ((), used) = counting(|| d.reset());
    assert_eq!(used.heap(), 0, "reset touched the heap");
    let mut silence = [0.0; FRAME];
    let rating = d.process(&mut silence);
    assert_eq!(rating, 0.0);
    assert!(
        silence.iter().all(|&s| s == 0.0),
        "pre-reset audio leaked out of Denoiser"
    );
}

/// While the user speaks, `restore` gives back a quarter of what the denoiser
/// took, from the same 20 ms as its output. Between words it gives back
/// nothing, and after a reset nothing from before it.
#[test]
fn restore_gives_back_a_quarter_while_the_user_speaks() {
    let voice = voice(3.0, &[(1.0, 2.0)]);
    let input = add(&voice, &noise(Noise::White, -30.0, 3.0, 5));
    let mut d = Denoiser::new();
    let (mut given, mut taken) = (Vec::new(), Vec::new());
    let mut before = [0.0; FRAME];
    for (i, frame) in frames(&input).enumerate() {
        let mut clean = frame;
        d.process(&mut clean);
        let mut out = clean;
        d.restore(&mut out);
        let lost: [f32; FRAME] = array::from_fn(|i| before[i] - clean[i]);
        let back: [f32; FRAME] = array::from_fn(|i| out[i] - clean[i]);
        let share = back.iter().zip(&lost).map(|(a, b)| a * b).sum::<f32>()
            / lost.iter().map(|s| s * s).sum::<f32>().max(1e-9);
        match i {
            60..=95 => given.push(share),
            10..=45 | 130..=149 => taken.push(share),
            _ => {}
        }
        before = frame;
    }
    assert!(
        given.iter().all(|s| (0.24..0.26).contains(s)),
        "while speaking: {given:?}"
    );
    assert!(
        taken.iter().all(|s| s.abs() < 0.01),
        "between words: {taken:?}"
    );
    d.reset();
    let mut silence = [0.0; FRAME];
    d.process(&mut silence);
    d.restore(&mut silence);
    assert!(
        silence.iter().all(|&s| s == 0.0),
        "sound from before a reset"
    );
}

/// Prints the cost per frame and what the gate does with synthetic noise and
/// speech. Synthetic input cannot reproduce the study numbers in gate.rs:
/// those come from `the_gate_matches_the_study_replay`'s traces. Run it in
/// release:
/// `cargo test --release -p howl-audio --test denoise -- --ignored --exact measure --nocapture`.
/// SPEECH may name a folder of 48 kHz mono float WAVs, one phrase each, as
/// macOS makes with `say -o x.wav --file-format=WAVE --data-format=LEF32@48000 "..."`.
#[test]
#[ignore]
fn measure() {
    let pcm = add(&voice(10.0, &WORDS), &noise(Noise::Pink, -40.0, 10.0, 9));
    let input: Vec<_> = frames(&pcm).collect();
    let mut means = Vec::new();
    let mut firsts = Vec::new();
    let mut worst = Duration::ZERO;
    for _ in 0..5 {
        let mut d = Denoiser::new();
        let start = Instant::now();
        for f in &input {
            let mut f = *f;
            let t = Instant::now();
            std::hint::black_box(d.process(&mut f));
            if firsts.len() < means.len() + 1 {
                firsts.push(t.elapsed());
            }
            worst = worst.max(t.elapsed());
        }
        means.push(start.elapsed() / input.len() as u32);
    }
    println!(
        "cpu per 20 ms frame, 5 runs: mean {means:?}, first frame {firsts:?}, worst frame {worst:?}"
    );

    let mut opened = Vec::new();
    let mut runs = 0;
    for kind in [Noise::White, Noise::Pink] {
        for dbfs in [-70.0, -60.0, -50.0, -40.0, -30.0, -20.0, -10.0] {
            for seed in 1..=50 {
                for lead in [0, 50] {
                    let pcm = [vec![0.0; FRAME * lead], noise(kind, dbfs, 5.0, seed * 7919)];
                    runs += 1;
                    if !gate(&scores(&pcm.concat())).is_empty() {
                        opened.push((kind, dbfs));
                    }
                }
            }
        }
    }
    println!(
        "noise runs that opened the gate: {} of {runs}",
        opened.len()
    );
    for kind in [Noise::White, Noise::Pink] {
        for dbfs in [-70.0, -60.0, -50.0, -40.0, -30.0, -20.0, -10.0] {
            let n = opened
                .iter()
                .filter(|(k, d)| *k as u8 == kind as u8 && *d == dbfs);
            println!("  {kind:?} {dbfs} dBFS: {} of 100", n.count());
        }
    }

    let clean = voice(5.0, &WORDS);
    let (out, _) = run(&clean);
    let (lag, corr) = (0..2000)
        .map(|lag| {
            let dot: f32 = clean.iter().zip(&out[lag..]).map(|(a, b)| a * b).sum();
            (
                lag,
                dot / (level(&clean) * level(&out) * clean.len() as f32),
            )
        })
        .fold((0, f32::MIN), |m, x| if x.1 > m.1 { x } else { m });
    println!(
        "synthetic voice: level {:+.2} dB, delay {lag} samples, correlation {corr:.3}",
        db(level(&out)) - db(level(&clean)),
    );
    for snr in [30.0, 20.0, 10.0, 0.0] {
        let noisy = add(&clean, &noise(Noise::Pink, db(level(&clean)) - snr, 5.0, 9));
        println!(
            "synthetic voice, pink noise {snr} dB under it: (frames lost at the start, sent after) {:?}",
            gate_latency(&scores(&noisy), &WORDS),
        );
    }

    let Ok(dir) = std::env::var("SPEECH") else {
        return;
    };
    // Each phrase after 1 s of silence, alone, so each start is a talk's.
    let mut phrases = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        let data = bytes.windows(4).position(|w| w == b"data").unwrap() + 8;
        let speech: Vec<f32> = bytes[data..]
            .as_chunks()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect();
        phrases.push([vec![0.0; FRAME * 50], speech].concat());
    }
    for snr in [f32::INFINITY, 30.0, 20.0, 10.0] {
        let mut lost = Vec::new();
        for clean in &phrases {
            let lv: Vec<f32> = frames(clean).map(|f| db(level(&f))).collect();
            let peak = lv.iter().fold(f32::MIN, |m, l| m.max(*l));
            // Speech: frames within 30 dB of the phrase's loudest.
            let first = lv.iter().position(|l| *l > peak - 30.0).unwrap();
            let speech = (first..lv.len()).filter(|i| lv[*i] > peak - 30.0);
            let active: Vec<f32> = speech
                .clone()
                .flat_map(|i| frames(clean).nth(i).unwrap())
                .collect();
            let pcm = match snr.is_finite() {
                true => add(
                    clean,
                    &noise(Noise::Pink, db(level(&active)) - snr, 30.0, 9),
                ),
                false => clean.clone(),
            };
            let sent = gate(&scores(&pcm));
            lost.push(speech.take_while(|i| !sent.contains(&(i + 1))).count() * 20);
        }
        lost.sort();
        println!(
            "{} phrases, pink noise {snr} dB under: ms lost at the start, median {} max {}",
            lost.len(),
            lost[lost.len() / 2],
            lost[lost.len() - 1]
        );
    }
}

/// The user's words at the synthetic voice's level, -16 to -41 dBFS a
/// frame, and another voice in the room 30 dB under it, over quiet noise.
fn user_and_room() -> (Vec<f32>, [(f32, f32); 1]) {
    const ROOM: [(f32, f32); 1] = [(4.8, 5.8)];
    let user = voice(6.0, &WORDS);
    let room: Vec<f32> = voice(6.0, &ROOM).iter().map(|s| s * 0.0316).collect();
    let noise = noise(Noise::Pink, -60.0, 6.0, 9);
    (add(&add(&user, &room), &noise), ROOM)
}

/// The default sends the quieter voice too; a level between the two keeps
/// it out and still sends the user's words whole.
#[test]
fn a_level_threshold_keeps_a_quieter_voice_out() {
    let (pcm, room) = user_and_room();
    let frames = rated(&pcm);
    let in_room = |sent: &[usize]| {
        sent.iter()
            .filter(|&&i| i > 0 && spoken_in(i - 1, room[0].0, room[0].1))
            .count()
    };
    let auto = gated(Threshold::Auto, frames.iter().copied());
    assert!(in_room(&auto) > 20, "the default hears the room: {auto:?}");
    let sent = gated(Threshold::Level(-45), frames.iter().copied());
    assert_eq!(in_room(&sent), 0, "{sent:?}");
    for (lost, after) in latency(&sent, &WORDS) {
        assert_eq!(lost, 0, "frames lost at a word's start");
        assert!(
            (HANGOVER - 1..=HANGOVER + TAIL).contains(&after),
            "sent {after} after a word"
        );
    }
}

/// A threshold above the loudest frame keeps the gate shut, and one at the
/// floor still needs speech: noise never opens it.
#[test]
fn a_level_threshold_above_the_voice_keeps_it_shut_and_noise_stays_out_at_any() {
    let pcm = add(&voice(6.0, &WORDS), &noise(Noise::Pink, -40.0, 6.0, 9));
    let frames = rated(&pcm);
    let loudest = frames.iter().fold(f32::MIN, |m, &(_, _, l)| m.max(l));
    assert!(
        !gated(
            Threshold::Level(loudest.floor() as i8 - 1),
            frames.iter().copied()
        )
        .is_empty()
    );
    let over = Threshold::Level(loudest.ceil() as i8 + 1);
    assert_eq!(gated(over, frames.iter().copied()), []);
    for kind in [Noise::White, Noise::Pink] {
        for seed in 1..=8 {
            let noise = rated(&noise(kind, -40.0, 2.0, seed * 7919));
            assert_eq!(
                gated(Threshold::Level(LEVEL_FLOOR), noise),
                [],
                "{kind:?} seed {seed}"
            );
        }
    }
}
