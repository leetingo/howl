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
