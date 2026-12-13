//! Helpers for more than one test binary; each uses its own share.
#![allow(dead_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::f32::consts::PI;

use howl_audio::{DEFAULT_BITRATE, Encoder, FRAME, MAX_PACKET, SAMPLE_RATE};

/// What one thread allocated and freed: other tests run on other threads,
/// so they do not add to it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub allocs: usize,
    pub frees: usize,
    /// Bytes allocated and not freed.
    pub live: isize,
}

thread_local! {
    // Clippy on Android misses the const block.
    #[allow(clippy::missing_const_for_thread_local)]
    static COUNTS: Cell<Counts> = const {
        Cell::new(Counts {
            allocs: 0,
            frees: 0,
            live: 0,
        })
    };
}

/// The allocator a test binary sets with `#[global_allocator]` to count
/// what `counting` measures.
pub struct Counting;

#[allow(unsafe_code)]
// SAFETY: every call goes to System unchanged; the counts are a const
// thread-local without a destructor, so reading them never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut n = COUNTS.get();
        n.allocs += 1;
        n.live += layout.size() as isize;
        COUNTS.set(n);
        // SAFETY: the caller's contract is System's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let mut n = COUNTS.get();
        n.frees += 1;
        n.live -= layout.size() as isize;
        COUNTS.set(n);
        // SAFETY: the caller's contract is System's.
        unsafe { System.dealloc(ptr, layout) }
    }
}

impl Counts {
    /// Calls into the heap.
    pub fn heap(self) -> usize {
        self.allocs + self.frees
    }

    /// What this thread did since `before`.
    pub fn since(self, before: Counts) -> Counts {
        Counts {
            allocs: self.allocs - before.allocs,
            frees: self.frees - before.frees,
            live: self.live - before.live,
        }
    }
}

/// What this thread allocated and freed so far.
pub fn counts() -> Counts {
    COUNTS.get()
}

/// What `f` returns, and what this thread allocated and freed while it ran.
pub fn counting<T>(f: impl FnOnce() -> T) -> (T, Counts) {
    let before = counts();
    let out = f();
    (out, counts().since(before))
}

pub fn sine(hz: f32, amplitude: f32, seconds: usize) -> Vec<f32> {
    (0..seconds * SAMPLE_RATE as usize)
        .map(|n| amplitude * (2.0 * PI * hz * n as f32 / SAMPLE_RATE as f32).sin())
        .collect()
}

/// Synthetic speech that both RNNoise and Silero rate as speech: a glottal
/// buzz around 120 Hz with harmonics falling 6 dB per octave, through the
/// three formants of a vowel that changes every 200 ms syllable. Words are the `[start, end)` spans in
/// seconds; the peak is -10 dBFS.
pub fn voice(seconds: f32, words: &[(f32, f32)]) -> Vec<f32> {
    const VOWELS: [[f32; 3]; 4] = [
        [730.0, 1090.0, 2440.0],
        [270.0, 2290.0, 3010.0],
        [300.0, 870.0, 2240.0],
        [530.0, 1840.0, 2480.0],
    ];
    const SYLLABLE: f32 = 0.2;
    const RATE: f32 = SAMPLE_RATE as f32;
    let r = (-PI * 80.0 / RATE).exp();
    let mut phase = 0.0_f32;
    let mut formant = [[0.0_f32; 2]; 3];
    let mut out: Vec<f32> = (0..(seconds * RATE) as usize)
        .map(|i| {
            let t = i as f32 / RATE;
            let f0 = 120.0 + 20.0 * (2.0 * PI * 0.7 * t).sin();
            phase = (phase + f0 / RATE).fract();
            let buzz: f32 = (1..)
                .map(|k| k as f32)
                .take_while(|k| k * f0 < 4000.0)
                .map(|k| (2.0 * PI * k * phase).sin() / k)
                .sum();
            let vowel = VOWELS[(t / SYLLABLE) as usize % VOWELS.len()];
            let mut y = 0.0;
            for (f, mem) in vowel.iter().zip(&mut formant) {
                let v = buzz + 2.0 * r * (2.0 * PI * f / RATE).cos() * mem[0] - r * r * mem[1];
                *mem = [v, mem[0]];
                y += v * (1.0 - r);
            }
            let spoken = words.iter().any(|&(a, b)| (a..b).contains(&t));
            let syllable = (PI * (t / SYLLABLE).fract()).sin().max(0.3);
            if spoken { y * syllable } else { 0.0 }
        })
        .collect();
    let peak = out.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
    for s in &mut out {
        *s *= 10_f32.powf(-10.0 / 20.0) / peak;
    }
    out
}

/// Opus packets of `input`, one per frame.
pub fn encode(input: &[f32]) -> Vec<Vec<u8>> {
    let mut encoder = Encoder::new(DEFAULT_BITRATE).unwrap();
    let mut buf = [0; MAX_PACKET];
    let packet = |pcm: &[f32; FRAME]| {
        let len = encoder.encode(pcm, &mut buf).unwrap();
        buf[..len].to_vec()
    };
    input.as_chunks().0.iter().map(packet).collect()
}

/// xorshift32, so runs repeat without a rand dependency.
pub struct Rng(pub u32);

impl Rng {
    pub fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    pub fn percent(&mut self, p: u32) -> bool {
        self.next() % 100 < p
    }

    /// Uniform in [0, 1).
    pub fn unit(&mut self) -> f64 {
        f64::from(self.next() >> 8) / f64::from(1u32 << 24)
    }
}

pub fn level(frame: &[f32]) -> f32 {
    (frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32).sqrt()
}

/// How far `heard` is from `reference` turned up or down: the RMS of what
/// no single gain on `reference` explains, against the RMS of `heard`.
pub fn distortion(reference: &[f32], heard: &[f32]) -> f64 {
    let dot = |x: &[f32], y: &[f32]| {
        x.iter()
            .zip(y)
            .map(|(&a, &b)| f64::from(a) * f64::from(b))
            .sum::<f64>()
    };
    let gain = dot(reference, heard) / dot(reference, reference);
    let rest = (reference.iter().zip(heard))
        .map(|(&r, &h)| (f64::from(h) - gain * f64::from(r)).powi(2))
        .sum::<f64>();
    (rest / dot(heard, heard)).sqrt()
}
