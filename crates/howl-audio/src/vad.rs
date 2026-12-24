use std::f64::consts::PI;

use crate::FRAME;

/// 48 kHz in, 16 kHz to the network.
const RATIO: usize = 3;
/// The decimation low-pass: scipy's `firwin(61, 1 / 3, window=("kaiser",
/// 5.0))`, the filter of the study the gate's thresholds come from.
const TAPS: usize = 61;
const KAISER_BETA: f64 = 5.0;
/// Samples the network rates at once, and the samples before them it sees
/// as context: 32 ms at 16 kHz.
const WINDOW: usize = 512;
const CONTEXT: usize = 64;
const INPUT: usize = CONTEXT + WINDOW;
/// The STFT: 256-sample frames every 128 samples over the input and a
/// reflected tail of `CONTEXT`.
const FFT: usize = 256;
const HOP: usize = 128;
const BINS: usize = FFT / 2 + 1;
const STEPS: usize = (INPUT + CONTEXT - FFT) / HOP + 1;
const HIDDEN: usize = 128;
const GATES: usize = 4 * HIDDEN;
/// Encoder layers as (inputs, outputs, stride); each has 3 taps, a
/// padding of 1 and a ReLU.
const CONVS: [(usize, usize, usize); 4] =
    [(BINS, 128, 1), (128, 64, 2), (64, 64, 2), (64, HIDDEN, 1)];
const KERNEL: usize = 3;

/// The 16 kHz branch of Silero VAD v6.3 as `silero/export.py` writes it.
static WEIGHTS: &[u8] = include_bytes!("../silero/weights.bin");
const _: () = {
    let mut floats = 2 * BINS * FFT + GATES * 2 * HIDDEN + 2 * GATES + HIDDEN + 1;
    let mut i = 0;
    while i < CONVS.len() {
        let (inputs, outputs, _) = CONVS[i];
        floats += outputs * inputs * KERNEL + outputs;
        i += 1;
    }
    assert!(WEIGHTS.len() == 4 * floats);
};

/// Silero VAD v6.3: rates how likely the microphone holds speech. It
/// tells speech from coughs, keys and machines better than RNNoise does,
/// but rates only every 32 ms and starts later on a word.
///
/// Only `new` allocates. `process` and `reset` allocate nothing, take no
/// lock and do a fixed amount of work, so they run on the audio thread.
pub struct Vad {
    net: Net,
    taps: [f32; TAPS],
    /// The last `TAPS - 1` input samples.
    history: [f32; TAPS - 1],
    /// The context, then the window as it fills.
    input: [f32; INPUT],
    filled: usize,
    hidden: [f32; HIDDEN],
    cell: [f32; HIDDEN],
    score: f32,
}

impl Vad {
    pub fn new() -> Self {
        Self {
            net: Net::new(),
            taps: taps(),
            history: [0.0; TAPS - 1],
            input: [0.0; INPUT],
            filled: 0,
            hidden: [0.0; HIDDEN],
            cell: [0.0; HIDDEN],
            score: 0.0,
        }
    }

    /// Forgets all audio, as a fresh `Vad`.
    pub fn reset(&mut self) {
        // By name, so a new field does not compile until it has its place.
        let Self {
            net: _,
            taps: _,
            history,
            input,
            filled,
            hidden,
            cell,
            score,
        } = self;
        (*history, *input, *filled) = ([0.0; TAPS - 1], [0.0; INPUT], 0);
        (*hidden, *cell, *score) = ([0.0; HIDDEN], [0.0; HIDDEN], 0.0);
    }

    /// Takes the next 20 ms of the microphone and returns the score, from 0
    /// to 1, of the latest complete 32 ms window: 0 before the first.
    pub fn process(&mut self, frame: &[f32; FRAME]) -> f32 {
        let mut x = [0.0_f32; TAPS - 1 + FRAME];
        x[..TAPS - 1].copy_from_slice(&self.history);
        for (to, s) in x[TAPS - 1..].iter_mut().zip(frame) {
            // One NaN or infinity would stay in the network's state, and so
            // would a sample loud enough to overflow the STFT's squares.
            *to = if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
        self.history.copy_from_slice(&x[FRAME..]);
        for at in (0..FRAME).step_by(RATIO) {
            self.input[CONTEXT + self.filled] = dot(&self.taps, &x[at..at + TAPS]);
            self.filled += 1;
            if self.filled == WINDOW {
                self.score = self.net.run(&self.input, &mut self.hidden, &mut self.cell);
                self.input.copy_within(WINDOW.., 0);
                self.filled = 0;
            }
        }
        self.score
    }
}

#[cfg(test)]
impl Vad {
    /// Holds no audio, as a fresh `Vad`.
    pub(crate) fn is_fresh(&self) -> bool {
        let zero = |s: &[f32]| s.iter().all(|&s| s == 0.0);
        self.filled == 0
            && self.score == 0.0
            && [&self.history[..], &self.input, &self.hidden, &self.cell].map(zero) == [true; 4]
    }
}

impl Default for Vad {
    fn default() -> Self {
        Self::new()
    }
}

/// scipy's `firwin` with a Kaiser window: a windowed sinc, scaled to a
/// gain of 1 at 0 Hz. Symmetric, so it needs no reversing to convolve.
fn taps() -> [f32; TAPS] {
    let half = (TAPS - 1) as f64 / 2.0;
    let cutoff = 1.0 / RATIO as f64;
    let h: [f64; TAPS] = std::array::from_fn(|n| {
        let m = n as f64 - half;
        let sinc = match m == 0.0 {
            true => 1.0,
            false => (PI * cutoff * m).sin() / (PI * cutoff * m),
        };
        let window =
            bessel_i0(KAISER_BETA * (1.0 - (m / half).powi(2)).sqrt()) / bessel_i0(KAISER_BETA);
        cutoff * sinc * window
    });
    let gain: f64 = h.iter().sum();
    h.map(|v| (v / gain) as f32)
}

/// The modified Bessel function of the first kind, order 0, by its series.
fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..50 {
        term *= (x / 2.0 / k as f64).powi(2);
        sum += term;
    }
    sum
}

/// Sixteen running sums, so the compiler can vectorize the loop and its
/// result keeps no long chain of dependent adds.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let (a16, a1) = a.as_chunks::<16>();
    let (b16, b1) = b[..a.len()].as_chunks::<16>();
    let mut sums = [0.0_f32; 16];
    for (a, b) in a16.iter().zip(b16) {
        for ((sum, a), b) in sums.iter_mut().zip(a).zip(b) {
            *sum += a * b;
        }
    }
    let tail: f32 = a1.iter().zip(b1).map(|(a, b)| a * b).sum();
    sums.iter().sum::<f32>() + tail
}

fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

struct Conv {
    /// `[output][input][tap]`.
    weight: Box<[f32]>,
    bias: Box<[f32]>,
    inputs: usize,
    stride: usize,
}

impl Conv {
    /// `x` and `y` are `[channel][step]`.
    fn run(&self, x: &[f32], steps: usize, y: &mut [f32]) -> usize {
        let out = (steps - 1) / self.stride + 1;
        let row = self.inputs * KERNEL;
        let mut column = [0.0_f32; BINS * KERNEL];
        for t in 0..out {
            for (i, taps) in column[..row]
                .as_chunks_mut::<KERNEL>()
                .0
                .iter_mut()
                .enumerate()
            {
                for (k, tap) in taps.iter_mut().enumerate() {
                    let at = (self.stride * t + k)
                        .checked_sub(1)
                        .filter(|&at| at < steps);
                    *tap = at.map_or(0.0, |at| x[i * steps + at]);
                }
            }
            for (o, bias) in self.bias.iter().enumerate() {
                let sum = bias + dot(&self.weight[o * row..][..row], &column[..row]);
                y[o * out + t] = sum.max(0.0);
            }
        }
        out
    }
}

/// The network, its tensors as `silero/export.py` lists them.
struct Net {
    /// `[2 * BINS][FFT]`: the real parts, then the imaginary ones.
    stft: Box<[f32]>,
    encoder: [Conv; 4],
    /// `[GATES][2 * HIDDEN]`: each row the input weights, then the hidden
    /// ones, so a gate is one dot product with input and hidden state.
    lstm: Box<[f32]>,
    lstm_bias: Box<[f32]>,
    out: Box<[f32]>,
    out_bias: f32,
}

impl Net {
    fn new() -> Self {
        let mut bytes = WEIGHTS;
        let mut take = |n: usize| -> Box<[f32]> {
            let (head, rest) = bytes.split_at(4 * n);
            bytes = rest;
            head.as_chunks()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect()
        };
        let stft = take(2 * BINS * FFT);
        let encoder = CONVS.map(|(inputs, outputs, stride)| Conv {
            weight: take(outputs * inputs * KERNEL),
            bias: take(outputs),
            inputs,
            stride,
        });
        let (input, hidden) = (take(GATES * HIDDEN), take(GATES * HIDDEN));
        let (input_bias, hidden_bias) = (take(GATES), take(GATES));
        let lstm = (0..GATES)
            .flat_map(|g| {
                [
                    &input[g * HIDDEN..][..HIDDEN],
                    &hidden[g * HIDDEN..][..HIDDEN],
                ]
            })
            .flatten()
            .copied()
            .collect();
        let lstm_bias = input_bias
            .iter()
            .zip(&hidden_bias)
            .map(|(a, b)| a + b)
            .collect();
        Self {
            stft,
            encoder,
            lstm,
            lstm_bias,
            out: take(HIDDEN),
            out_bias: take(1)[0],
        }
    }

    /// Rates `input` and steps the LSTM state.
    fn run(
        &self,
        input: &[f32; INPUT],
        hidden: &mut [f32; HIDDEN],
        cell: &mut [f32; HIDDEN],
    ) -> f32 {
        let mut padded = [0.0_f32; INPUT + CONTEXT];
        padded[..INPUT].copy_from_slice(input);
        for (i, s) in padded[INPUT..].iter_mut().enumerate() {
            *s = input[INPUT - 2 - i];
        }
        let mut a = [0.0_f32; BINS * STEPS];
        for t in 0..STEPS {
            let x = &padded[HOP * t..][..FFT];
            for b in 0..BINS {
                let re = dot(&self.stft[b * FFT..][..FFT], x);
                let im = dot(&self.stft[(BINS + b) * FFT..][..FFT], x);
                a[b * STEPS + t] = (re * re + im * im).sqrt();
            }
        }
        let mut b = [0.0_f32; BINS * STEPS];
        let mut steps = STEPS;
        for (i, conv) in self.encoder.iter().enumerate() {
            let (x, y) = if i % 2 == 0 {
                (&a, &mut b)
            } else {
                (&b, &mut a)
            };
            steps = conv.run(x, steps, y);
        }
        // Four layers: the last wrote `a`, one step of HIDDEN channels.
        let mut x = [0.0_f32; 2 * HIDDEN];
        x[..HIDDEN].copy_from_slice(&a[..HIDDEN]);
        x[HIDDEN..].copy_from_slice(hidden);
        // Input, forget, cell and output gates.
        let mut gates = [[0.0_f32; HIDDEN]; 4];
        let rows = self.lstm.as_chunks::<{ 2 * HIDDEN }>().0;
        for ((gate, row), bias) in gates
            .as_flattened_mut()
            .iter_mut()
            .zip(rows)
            .zip(&self.lstm_bias)
        {
            *gate = bias + dot(row, &x);
        }
        let [i, f, g, o] = &gates;
        for (k, (h, c)) in hidden.iter_mut().zip(cell.iter_mut()).enumerate() {
            *c = sigmoid(f[k]) * *c + sigmoid(i[k]) * g[k].tanh();
            *h = sigmoid(o[k]) * c.tanh();
        }
        let relu = hidden.map(|h| h.max(0.0));
        sigmoid(self.out_bias + dot(&self.out, &relu))
    }
}
