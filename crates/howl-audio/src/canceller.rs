use sonora::config::{EchoCanceller, MaxProcessingRate};
use sonora::{AudioProcessing, Config, StreamConfig};

use crate::SAMPLE_RATE;

/// The 10 ms that AEC3 takes at a time.
pub(crate) const CHUNK: usize = SAMPLE_RATE as usize / 100;

/// Software echo cancellation for a device whose platform cancels none:
/// WebRTC's AEC3 as Sonora ports it, at 48 kHz in three bands. It learns
/// the delay and the room from what the speaker played, so it needs all of
/// it, and once a device changes, a new one.
///
/// Each audio period gives `capture` the microphone's samples, then
/// `render` what the period plays. Neither allocates nor takes a lock,
/// but 4 s in, one call frees a buffer that AEC3 no longer needs. The microphone comes out 910 samples, 19 ms, late: 480 to fill a
/// chunk, and 430 inside AEC3.
pub struct Canceller {
    apm: AudioProcessing,
    /// Microphone samples, the first `at` of them, waiting for a whole
    /// chunk.
    captured: [f32; CHUNK],
    /// The last chunk with the echo removed. Its samples from `at` on have
    /// not gone out yet.
    cleaned: [f32; CHUNK],
    at: usize,
    /// Samples still to go out that were captured before a crossing of
    /// the capture boundary, which go out as silence.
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
    pub fn new() -> Self {
        let mut config = Config {
            echo_canceller: Some(EchoCanceller::default()),
            ..Config::default()
        };
        // At the default 32 kHz, AEC3 drops what lies above 16 kHz.
        config.pipeline.maximum_internal_processing_rate = MaxProcessingRate::Rate48kHz;
        let mono = StreamConfig::new(SAMPLE_RATE, 1);
        Self {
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
    /// captured `CHUNK` samples before, the echo removed. A sample that is
    /// not finite counts as silence.
    pub fn capture(&mut self, samples: &mut [f32]) {
        for sample in samples {
            let clean = self.cleaned[self.at];
            self.captured[self.at] = finite(*sample);
            *sample = match self.blank.checked_sub(1) {
                Some(left) => {
                    self.blank = left;
                    0.0
                }
                None => clean,
            };
            self.at += 1;
            if self.at == CHUNK {
                self.at = 0;
                // Fails only for a stream shape other than the one built.
                let _ = self
                    .apm
                    .process_capture_f32(&[&self.captured], &mut [&mut self.cleaned]);
            }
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

    /// The capture boundary was crossed: what `capture` still holds from
    /// before goes out as silence. The echo's model stays, as the room did.
    pub fn cross(&mut self) {
        self.blank = CHUNK;
    }
}

fn finite(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}
