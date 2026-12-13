use sonora::config::{EchoCanceller, MaxProcessingRate};
use sonora::{AudioProcessing, Config, StreamConfig};
use sonora_common_audio::cascaded_biquad_filter::{BiQuadCoefficients, CascadedBiQuadFilter};

use crate::SAMPLE_RATE;

/// The 10 ms that AEC3 takes at a time.
pub(crate) const CHUNK: usize = SAMPLE_RATE as usize / 100;

/// What goes out as silence after a crossing of the capture boundary: the
/// `Canceller::DELAY` samples made of what the microphone captured before
/// it, and the few more over which AEC3's band filters spread a sample.
/// 99 % of a click's energy is out 33 samples after the delay.
pub(crate) const BLANK: usize = 2 * CHUNK;

/// Sonora's high-pass filter for 48 kHz, which AEC3 needs in front of it.
const HIGH_PASS: [BiQuadCoefficients; 3] = [
    BiQuadCoefficients {
        b: [0.921_379, -1.842_755_2, 0.921_379],
        a: [-1.960_45, 0.961_186_3],
    },
    BiQuadCoefficients {
        b: [1.0, -1.999_978_9, 1.0],
        a: [-1.992_383_4, 0.992_600_1],
    },
    BiQuadCoefficients {
        b: [1.0, -1.999_963_3, 1.0],
        a: [-1.998_357, 0.998_492_84],
    },
];

/// Software echo cancellation for a device whose platform cancels none:
/// WebRTC's AEC3 as Sonora ports it, at 48 kHz in three bands. It learns
/// the delay and the room from what the speaker played, so it needs all of
/// it, and once a device changes, a new one.
///
/// Each audio period gives `capture` the microphone's samples, then
/// `render` what the period plays. Neither allocates nor takes a lock.
/// One call frees a buffer once: AEC3's comfort noise lets it go after
/// 1000 blocks of 4 ms in which the microphone did not clip.
///
/// The microphone comes out `Self::DELAY` samples late.
pub struct Canceller {
    /// Howl's, not Sonora's, so that a crossing can clear it: its state
    /// rings on for over 100 ms with what the microphone captured before.
    high_pass: CascadedBiQuadFilter,
    apm: AudioProcessing,
    /// Microphone samples, the first `at` of them, waiting for a whole
    /// chunk.
    captured: [f32; CHUNK],
    /// The last chunk with the echo removed. Its samples from `at` on have
    /// not gone out yet.
    cleaned: [f32; CHUNK],
    at: usize,
    /// Samples still to go out as silence after a crossing of the capture
    /// boundary.
    blank: usize,
    played: [f32; CHUNK],
    filled: usize,
    /// Where AEC3 writes the render chunk, which it leaves as it is.
    sink: [f32; CHUNK],
}

impl Default for Canceller {
    fn default() -> Self {
        Self::new()
    }
}

impl Canceller {
    /// How late the microphone comes out, 19 ms: a chunk to fill, and 430
    /// samples inside AEC3.
    pub const DELAY: usize = CHUNK + 430;

    pub fn new() -> Self {
        let mut config = Config {
            echo_canceller: Some(EchoCanceller {
                enforce_high_pass_filtering: false,
                ..EchoCanceller::default()
            }),
            ..Config::default()
        };
        // At the default 32 kHz, AEC3 drops what lies above 16 kHz.
        config.pipeline.maximum_internal_processing_rate = MaxProcessingRate::Rate48kHz;
        let mono = StreamConfig::new(SAMPLE_RATE, 1);
        Self {
            high_pass: CascadedBiQuadFilter::new(&HIGH_PASS),
            apm: AudioProcessing::builder()
                .config(config)
                .capture_config(mono)
                .render_config(mono)
                .build(),
            captured: [0.0; CHUNK],
            cleaned: [0.0; CHUNK],
            at: 0,
            blank: 0,
            played: [0.0; CHUNK],
            filled: 0,
            sink: [0.0; CHUNK],
        }
    }

    /// Replaces `samples`, as the microphone captured them, with what it
    /// captured `Self::DELAY` samples before, the echo removed. A sample
    /// that is not finite counts as silence.
    pub fn capture(&mut self, samples: &mut [f32]) {
        for samples in samples.chunks_mut(CHUNK) {
            let (now, later) = samples.split_at_mut(samples.len().min(CHUNK - self.at));
            self.take(now);
            self.take(later);
        }
    }

    /// `capture` for samples that reach the end of the current chunk at
    /// most.
    fn take(&mut self, samples: &mut [f32]) {
        let span = self.at..self.at + samples.len();
        let captured = &mut self.captured[span.clone()];
        for (kept, &sample) in captured.iter_mut().zip(&*samples) {
            *kept = finite(sample);
        }
        self.high_pass.process_in_place(captured);
        for (sample, &clean) in samples.iter_mut().zip(&self.cleaned[span]) {
            *sample = match self.blank.checked_sub(1) {
                Some(left) => {
                    self.blank = left;
                    0.0
                }
                None => clean,
            };
        }
        self.at += samples.len();
        if self.at == CHUNK {
            self.at = 0;
            // Fails only for a stream shape other than the one built.
            let _ = self
                .apm
                .process_capture_f32(&[&self.captured], &mut [&mut self.cleaned]);
        }
    }

    /// Takes `samples` as the speaker plays them, all of them in order.
    pub fn render(&mut self, samples: &[f32]) {
        for &sample in samples {
            self.played[self.filled] = finite(sample);
            self.filled += 1;
            if self.filled == CHUNK {
                self.filled = 0;
                let _ = self
                    .apm
                    .process_render_f32(&[&self.played], &mut [&mut self.sink]);
            }
        }
    }

    /// The capture boundary was crossed: what `capture` and AEC3 still
    /// hold from before goes out as silence, and the high-pass filter
    /// forgets it. The echo's model stays, as the room did.
    pub fn cross(&mut self) {
        self.blank = BLANK;
        self.high_pass.reset();
    }
}

fn finite(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use sonora::high_pass_filter::HighPassFilter;

    use super::*;

    #[test]
    fn the_high_pass_filter_is_sonoras() {
        let mut state = 0x9e37_79b9_u32;
        let noise: Vec<f32> = (0..4800)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as f32 / u32::MAX as f32 - 0.5
            })
            .collect();
        let mut sonoras = [noise.clone()];
        HighPassFilter::new(SAMPLE_RATE as i32, 1).process_channels(&mut sonoras);
        let mut ours = noise;
        CascadedBiQuadFilter::new(&HIGH_PASS).process_in_place(&mut ours);
        assert_eq!(ours, sonoras[0]);
    }
}
