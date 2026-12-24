#![warn(clippy::undocumented_unsafe_blocks)]

use std::alloc::{Layout, alloc, alloc_zeroed, dealloc, handle_alloc_error, realloc};
use std::ffi::{c_int, c_void};
use std::process::abort;
use std::ptr::NonNull;

use crate::FRAME;

/// Samples per RNNoise call: 10 ms at 48 kHz.
const HALF: usize = 480;
/// RNNoise works on samples in the 16-bit range.
const SCALE: f32 = 32_768.0;
/// Frames in which a fresh state's network ran before ratings below
/// `WARMUP_SPEECH` count. A fresh RNNoise state transiently rates initial
/// background noise above `Gate`'s open threshold (`0.5`), whereas speech
/// vowels rate `>= 0.98` from frame 1.
const WARMUP: u32 = 4;
/// Minimum voice rating that passes during warmup, so short answers (40-80 ms)
/// after silence or a capture reset are not swallowed while noise stays closed.
const WARMUP_SPEECH: f32 = 0.98;

/// How much of the removed sound `Denoiser::restore` gives back while the
/// user speaks: -12 dB. In loud noise RNNoise takes parts of the voice with
/// the noise. Measured on 40 Mandarin sentences in a vacuum cleaner's noise
/// at 5 dB, characters a recognizer got wrong, and on 96 noisy recordings,
/// DNSMOS's overall score: 23.9 % and 3.02 with nothing given back; 11.7 %
/// and 3.00 at -15 dB; 10.7 % and 2.98 at -12; 9.6 % and 2.94 at -9; 8.9 %
/// and 2.88 at -6. The same amount given back also between words scored
/// 9.5 % and 2.76 at -12 dB.
const GIVEN_BACK: f32 = 0.251;
/// How much of the way to RNNoise's rating the share given back goes in a
/// frame: up within a frame or two, as a word starts, and down over some
/// 100 ms, so it does not flutter inside a word.
const RISE: f32 = 0.7;
const FALL: f32 = 0.15;

#[repr(C)]
struct DenoiseState {
    _opaque: [u8; 0],
}

#[repr(C)]
struct RnnModel {
    _opaque: [u8; 0],
}

unsafe extern "C" {
    fn rnnoise_get_size() -> c_int;
    fn rnnoise_model_from_buffer(ptr: *const c_void, len: c_int) -> *mut RnnModel;
    fn rnnoise_create(model: *mut RnnModel) -> *mut DenoiseState;
    fn rnnoise_destroy(st: *mut DenoiseState);
    fn rnnoise_process_frame(st: *mut DenoiseState, out: *mut f32, input: *const f32) -> f32;
}

/// RNNoise allocates through these: rnnoise/alloc.h maps malloc, calloc,
/// realloc and free to them. A block starts with its size, which free needs
/// for the layout, in 16 bytes that keep the alignment malloc gives.
const HEAD: usize = 16;

fn layout(size: usize) -> Layout {
    match size
        .checked_add(HEAD)
        .map(|n| Layout::from_size_align(n, HEAD))
    {
        Some(Ok(layout)) => layout,
        _ => abort(),
    }
}

/// Never returns null: RNNoise does not check.
fn block(size: usize, zeroed: bool) -> *mut c_void {
    let layout = layout(size);
    // SAFETY: the layout is never zero-sized.
    let base = unsafe {
        match zeroed {
            true => alloc_zeroed(layout),
            false => alloc(layout),
        }
    };
    if base.is_null() {
        handle_alloc_error(layout);
    }
    // SAFETY: `base` is HEAD-aligned and holds HEAD + size bytes.
    unsafe {
        base.cast::<usize>().write(size);
        base.add(HEAD).cast()
    }
}

/// # Safety
/// `ptr` came from `block` and is still live.
unsafe fn base(ptr: *mut c_void) -> (*mut u8, Layout) {
    // SAFETY: `block` put the size HEAD bytes before `ptr`.
    unsafe {
        let base = ptr.cast::<u8>().sub(HEAD);
        (base, layout(base.cast::<usize>().read()))
    }
}

#[unsafe(no_mangle)]
extern "C" fn howl_rnnoise_malloc(size: usize) -> *mut c_void {
    block(size, false)
}

#[unsafe(no_mangle)]
extern "C" fn howl_rnnoise_calloc(n: usize, size: usize) -> *mut c_void {
    block(n.checked_mul(size).unwrap_or_else(|| abort()), true)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn howl_rnnoise_realloc(ptr: *mut c_void, size: usize) -> *mut c_void {
    if ptr.is_null() {
        return block(size, false);
    }
    let new = layout(size);
    // SAFETY: C passes only pointers it got from these functions.
    unsafe {
        let (old, layout) = base(ptr);
        let base = realloc(old, layout, new.size());
        if base.is_null() {
            handle_alloc_error(new);
        }
        base.cast::<usize>().write(size);
        base.add(HEAD).cast()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn howl_rnnoise_free(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: C passes only pointers it got from these functions.
        unsafe {
            let (base, layout) = base(ptr);
            dealloc(base, layout);
        }
    }
}

/// RNNoise's x86 build calls this when it creates a state, to pick its SSE2
/// (0), SSE4.1 (1) or AVX2 (2) code. Unlike upstream's x86cpu.c, std also
/// checks that the OS saves the YMM registers, without which AVX2 code
/// faults.
#[cfg(target_arch = "x86_64")]
#[unsafe(no_mangle)]
extern "C" fn rnn_select_arch() -> c_int {
    if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
        2
    } else if is_x86_feature_detected!("sse4.1") {
        1
    } else {
        0
    }
}

/// The layers read their floats and ints in place from the blob. Its records
/// start every 64 bytes from its start, so 64 aligns each of them.
#[repr(C, align(64))]
struct Aligned<T: ?Sized>(T);

/// RNNoise 0.2's model as upstream's dump_weights_blob writes it.
static MODEL: &Aligned<[u8]> = &Aligned(*include_bytes!("../rnnoise/weights.bin"));

/// RNNoise 0.2: removes noise from the microphone and rates how likely each
/// frame holds speech.
///
/// Only `new` allocates. `process` allocates nothing, takes no lock and
/// does a bounded amount of work: RNNoise skips its network on silent input.
/// It keeps its buffers on the stack instead, so the thread that runs it
/// needs about 80 KiB free: on an Apple M5 Pro it ran on an 80 KiB thread
/// stack and overflowed a 64 KiB one. CoreAudio's IO thread on macOS has
/// 524 KiB; a Rust thread gets 2 MiB by default on tier-1 platforms.
pub struct Denoiser {
    state: NonNull<DenoiseState>,
    /// Clean initialized state copied into `state` on `reset` without allocating.
    fresh: NonNull<DenoiseState>,
    state_size: usize,
    /// Frames with a network run still to come before sub-threshold ratings count.
    warmup: u32,
    /// The last frame taken, which is the one `process` last put out, noise
    /// and all: the output lags a frame.
    noisy: [f32; FRAME],
    taken: [f32; FRAME],
    /// RNNoise's rating, smoothed, at the last frame and the one before.
    speaks: f32,
    spoke: f32,
}

// SAFETY: `state` and `fresh` are heap memory that only this value owns. The
// model they point into is immutable static data. Every method takes `&mut self`.
unsafe impl Send for Denoiser {}

impl Denoiser {
    pub fn new() -> Self {
        // The model is mapped from the binary and paged in on first read.
        // Reading it here moves those page faults out of the first
        // `process`: on an Apple M5 Pro it then took 3 minor faults on this
        // thread and 5 on a new one, against 66 and 68 without the read.
        std::hint::black_box(MODEL.0.iter().step_by(4096).fold(0, |a, b| a ^ b));
        let len = c_int::try_from(MODEL.0.len()).expect("the model fits a C int");
        // SAFETY: `rnnoise_get_size` returns a positive constant struct size.
        let state_size = usize::try_from(unsafe { rnnoise_get_size() })
            .expect("DenoiseState size is non-negative");
        // SAFETY: the blob is static, so it outlives every state built from
        // it; RNNoise only reads it.
        let model = unsafe { rnnoise_model_from_buffer(MODEL.0.as_ptr().cast(), len) };
        // SAFETY: `model` is a valid buffer model. Each state copies what it
        // needs and keeps pointers only into the static blob (no self-pointers).
        let (state, fresh) = unsafe { (rnnoise_create(model), rnnoise_create(model)) };
        // SAFETY: `model` came from howl_rnnoise_malloc and nothing uses it
        // any more. rnnoise_model_free would fclose a `file` field that a
        // buffer model leaves uninitialized.
        unsafe { howl_rnnoise_free(model.cast()) };
        Self {
            state: NonNull::new(state).expect("the compiled-in model parses"),
            fresh: NonNull::new(fresh).expect("the compiled-in model parses"),
            state_size,
            warmup: WARMUP,
            noisy: [0.0; FRAME],
            taken: [0.0; FRAME],
            speaks: 0.0,
            spoke: 0.0,
        }
    }

    /// Resets filter, overlap-add, and RNN history to a fresh state without
    /// allocating, so no audio from before a capture boundary leaks out.
    pub fn reset(&mut self) {
        // SAFETY: `fresh` and `state` are distinct allocations of `state_size`
        // bytes initialized by `rnnoise_create`; `DenoiseState` holds only
        // static model pointers and POD filter/RNN buffers.
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.fresh.as_ptr().cast::<u8>(),
                self.state.as_ptr().cast::<u8>(),
                self.state_size,
            );
        }
        self.warmup = WARMUP;
        self.noisy.fill(0.0);
        self.taken.fill(0.0);
        (self.speaks, self.spoke) = (0.0, 0.0);
    }

    /// Removes noise from `frame` in place and returns how likely it holds
    /// speech, from 0 to 1. A fresh or reset state suppresses ratings below
    /// `WARMUP_SPEECH` until its network has run on `WARMUP` frames: RNNoise
    /// skips its network on silence and transiently rates the first noise it
    /// hears above the gate threshold, whereas clear speech passes at once.
    /// The output lags the input by 20 ms.
    pub fn process(&mut self, frame: &mut [f32; FRAME]) -> f32 {
        self.noisy = self.taken;
        self.taken = frame.map(|s| if s.is_finite() { s } else { 0.0 });
        let voice = self.run(frame);
        let step = if voice > self.speaks { RISE } else { FALL };
        self.spoke = self.speaks;
        self.speaks += (voice - self.speaks) * step;
        voice
    }

    /// Gives the frame `process` last put out a little of what it lost,
    /// `GIVEN_BACK`, while the user speaks. The voice keeps detail that
    /// RNNoise takes for noise, and it covers most of the noise that comes
    /// back with it. Between words nothing comes back.
    pub fn restore(&self, clean: &mut [f32; FRAME]) {
        let step = (self.speaks - self.spoke) / FRAME as f32;
        for (i, (clean, noisy)) in clean.iter_mut().zip(&self.noisy).enumerate() {
            let share = GIVEN_BACK * (self.spoke + step * (i + 1) as f32);
            *clean += (noisy - *clean) * share;
        }
    }

    fn run(&mut self, frame: &mut [f32; FRAME]) -> f32 {
        let mut voice = 0.0_f32;
        for half in frame.as_chunks_mut::<HALF>().0 {
            for s in half.iter_mut() {
                // RNNoise's filters keep one NaN or infinity in their state
                // and output NaN from then on. A finite sample over about
                // 1e34 becomes infinite once scaled.
                let v = *s * SCALE;
                *s = if v.is_finite() { v } else { 0.0 };
            }
            let ptr = half.as_mut_ptr();
            // SAFETY: `half` holds the HALF samples RNNoise reads and
            // writes. It reads all input before it writes output, so one
            // buffer may be both.
            let p = unsafe { rnnoise_process_frame(self.state.as_ptr(), ptr, ptr) };
            for s in half.iter_mut() {
                *s /= SCALE;
            }
            // The frame holds speech if either half does.
            voice = voice.max(p);
        }
        // RNNoise rates exactly 0 when it skipped the network.
        if voice > 0.0 && self.warmup > 0 {
            self.warmup -= 1;
            if voice < WARMUP_SPEECH {
                return 0.0;
            }
        }
        voice
    }
}

impl Default for Denoiser {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Denoiser {
    fn drop(&mut self) {
        // SAFETY: created by rnnoise_create and freed only here.
        unsafe {
            rnnoise_destroy(self.state.as_ptr());
            rnnoise_destroy(self.fresh.as_ptr());
        }
    }
}
