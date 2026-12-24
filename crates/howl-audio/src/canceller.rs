use sonora::config::{EchoCanceller, EchoCanceller3Config, MaxProcessingRate};
use sonora::{AudioProcessing, Config, StreamConfig};
use sonora_common_audio::cascaded_biquad_filter::{BiQuadCoefficients, CascadedBiQuadFilter};

use crate::{SAMPLE_RATE, Stereo};

/// The 10 ms that AEC3 takes at a time.
pub(crate) const CHUNK: usize = SAMPLE_RATE as usize / 100;

/// How late AEC3 gives back what it takes.
const LAG: usize = 430;

/// Cleaned samples that go out as silence after a crossing of the capture
/// boundary: `LAG`, and the few more over which AEC3's band filters spread
/// a sample. 99 % of a click's energy is out 33 samples after the lag.
pub(crate) const BLANK: usize = CHUNK;

/// `Canceller::cleaned`'s length.
const RING: u64 = 2 * CHUNK as u64;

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
/// it, and once a device changes, a new one. It hears both sides apart: by
/// their mix, it cannot tell how much of a share's sound the microphone got
/// from each speaker.
///
/// Each audio period gives `capture` the microphone's samples, then
/// `render` what the period plays. Neither allocates nor takes a lock.
/// One call frees a buffer once: AEC3's comfort noise lets it go after
/// 1000 blocks of 4 ms in which the microphone did not clip.
///
/// The microphone comes out `delay` samples late.
pub struct Canceller {
    /// Howl's, not Sonora's, so that a crossing can clear it: its state
    /// rings on for over 100 ms with what the microphone captured before.
    high_pass: CascadedBiQuadFilter,
    apm: AudioProcessing,
    /// Microphone samples, the last `taken % CHUNK` of them, waiting for a
    /// whole chunk.
    captured: [f32; CHUNK],
    /// The last two chunks with the echo removed: the microphone's sample
    /// `n` at `n % (2 * CHUNK)`.
    cleaned: [f32; 2 * CHUNK],
    /// Samples the microphone gave.
    taken: u64,
    /// Samples of `cleaned` that went out. Of the `taken` that went out,
    /// the rest were silence that let a chunk fill.
    sent: u64,
    /// `cleaned` goes out as silence before this sample: it holds what the
    /// microphone captured before a crossing of the capture boundary.
    quiet: u64,
    /// The last period's length.
    period: usize,
    /// What the speaker played, side by side.
    played: [[f32; CHUNK]; 2],
    filled: usize,
    /// Where AEC3 writes the render chunk, which it leaves as it is.
    sink: [[f32; CHUNK]; 2],
}

impl Default for Canceller {
    fn default() -> Self {
        Self::new()
    }
}

impl Canceller {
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
        // AEC3 models one speaker until it hears the sides differ, and then
        // builds itself anew with two, which allocates. It hears that at
        // once, in `two_speakers`, and never goes back. The tuning is the
        // one AEC3 has for two.
        let mut aec3 = EchoCanceller3Config::create_default_multichannel_config();
        aec3.multi_channel.stereo_detection_hysteresis_seconds = 0.0;
        aec3.multi_channel
            .stereo_detection_timeout_threshold_seconds = 0;
        let mut apm = AudioProcessing::builder()
            .config(config)
            .echo_canceller3_config(aec3)
            .capture_config(StreamConfig::new(SAMPLE_RATE, 1))
            .render_config(StreamConfig::new(SAMPLE_RATE, 2))
            .build();
        two_speakers(&mut apm);
        Self {
            high_pass: CascadedBiQuadFilter::new(&HIGH_PASS),
            apm,
            captured: [0.0; CHUNK],
            cleaned: [0.0; 2 * CHUNK],
            taken: 0,
            sent: 0,
            quiet: 0,
            period: 0,
            played: [[0.0; CHUNK]; 2],
            filled: 0,
            sink: [[0.0; CHUNK]; 2],
        }
    }

    /// How late the microphone comes out now: 430 samples, and less than
    /// a chunk more for periods that do not end where chunks do. The first
    /// period after a crossing sets it for a steady period length, and a
    /// period of another length raises it only as far as that period needs.
    pub fn delay(&self) -> usize {
        LAG + self.held()
    }

    fn held(&self) -> usize {
        (self.taken - self.sent) as usize
    }

    fn at(&self) -> usize {
        (self.taken % CHUNK as u64) as usize
    }

    /// Replaces `samples`, as the microphone captured them, with what it
    /// captured `delay` samples before, the echo removed. A sample that is
    /// not finite counts as silence.
    pub fn capture(&mut self, samples: &mut [f32]) {
        let len = samples.len();
        // The period's last sample must lie in a chunk AEC3 has cleaned. For
        // a steady length, the most wait it will need is set at once: growing
        // it later would cut silence into speech.
        let need = if len == self.period || self.taken == 0 {
            steady(len, self.at())
        } else {
            (self.at() + len) % CHUNK
        };
        self.period = len;
        let mut wait = need.saturating_sub(self.held());
        let mut read = 0;
        while read < len {
            let next = len.min(read + CHUNK - self.at());
            self.take(&samples[read..next]);
            // In place, so a sample goes out only once the microphone's
            // sample there is read.
            for sample in &mut samples[read..next] {
                if let Some(left) = wait.checked_sub(1) {
                    wait = left;
                    *sample = 0.0;
                } else {
                    *sample = self.send();
                }
            }
            read = next;
        }
    }

    /// Takes samples up to the end of the current chunk at most, and
    /// cleans the chunk once it is whole.
    fn take(&mut self, samples: &[f32]) {
        let at = self.at();
        let captured = &mut self.captured[at..at + samples.len()];
        for (kept, &sample) in captured.iter_mut().zip(samples) {
            *kept = finite(sample);
        }
        self.high_pass.process_in_place(captured);
        self.taken += samples.len() as u64;
        if at + samples.len() == CHUNK {
            let slot = ((self.taken - CHUNK as u64) % RING) as usize;
            // Fails only for a stream shape other than the one built.
            let _ = self.apm.process_capture_f32(
                &[&self.captured],
                &mut [&mut self.cleaned[slot..slot + CHUNK]],
            );
        }
    }

    fn send(&mut self) -> f32 {
        let n = self.sent;
        debug_assert!(n < self.taken - self.at() as u64, "not cleaned yet");
        self.sent += 1;
        if n < self.quiet {
            0.0
        } else {
            self.cleaned[(n % RING) as usize]
        }
    }

    /// Takes `samples` as the speaker plays them, all of them in order.
    pub fn render(&mut self, samples: &[Stereo]) {
        let [left, right] = &mut self.played;
        for sample in samples {
            left[self.filled] = finite(sample[0]);
            right[self.filled] = finite(sample[1]);
            self.filled += 1;
            if self.filled == CHUNK {
                self.filled = 0;
                let [sink, other] = &mut self.sink;
                let _ = self
                    .apm
                    .process_render_f32(&[left, right], &mut [sink, other]);
            }
        }
    }

    /// The capture boundary was crossed: what `capture` holds back from
    /// before it goes, what AEC3 still holds goes out as silence, and the
    /// high-pass filter forgets it. The echo's model stays, as the room did.
    pub fn cross(&mut self) {
        self.sent = self.taken;
        self.quiet = self.taken + BLANK as u64;
        self.high_pass.reset();
    }
}

/// Has AEC3 in `apm` hear a sound on one side, 120 dB under full scale, so
/// it models two speakers from here on. It takes in what played only as it
/// takes the microphone.
fn two_speakers(apm: &mut AudioProcessing) {
    let (left, silence) = ([1e-6; CHUNK], [0.0; CHUNK]);
    let (mut sink, mut other) = ([0.0; CHUNK], [0.0; CHUNK]);
    let _ = apm.process_render_f32(&[&left, &silence], &mut [&mut sink, &mut other]);
    let _ = apm.process_capture_f32(&[&silence], &mut [&mut sink]);
}

/// The most that periods of `len` samples, the first starting `at` into a
/// chunk, will ever need to wait. With `g` the greatest common divisor of
/// `len % CHUNK` and `CHUNK`, each period ends `at % g` past a multiple of
/// `g` into a chunk, and the latest such end is this.
fn steady(len: usize, at: usize) -> usize {
    let (mut g, mut b) = (len % CHUNK, CHUNK);
    while b != 0 {
        (g, b) = (b, g % b);
    }
    CHUNK - g + at % g
}

fn finite(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use std::iter;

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

    /// How late a click into the microphone peaks in what comes out, in
    /// periods of `period` samples: as late as the canceller says.
    fn lag(period: usize, at: usize) -> usize {
        let mut canceller = Canceller::new();
        let mut mic = vec![0.0; SAMPLE_RATE as usize / 4];
        mic[at] = 0.5;
        let (mut out, mut said) = (Vec::new(), Vec::new());
        for span in mic.chunks(period) {
            let mut samples = span.to_vec();
            canceller.capture(&mut samples);
            canceller.render(&vec![[0.0; 2]; samples.len()]);
            out.extend(samples);
            said.resize(out.len(), canceller.delay());
        }
        let peak = (0..out.len()).max_by(|&a, &b| out[a].abs().total_cmp(&out[b].abs()));
        let peak = peak.unwrap();
        assert_eq!(peak - at, said[peak], "period {period}, click at {at}");
        peak - at
    }

    fn noise(len: usize) -> Vec<f32> {
        let mut state = 0x2545_f491_u32;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                0.1 * (state as f32 / u32::MAX as f32 - 0.5)
            })
            .collect()
    }

    /// What a canceller gives for `mic` in periods of the lengths `periods`
    /// yields, crossing the capture boundary before the periods `crossings`
    /// lists. Nothing plays, so AEC3 cleans each chunk the same whatever
    /// the periods are.
    fn run(
        mic: &[f32],
        periods: impl IntoIterator<Item = usize>,
        crossings: &[usize],
    ) -> (Vec<f32>, Canceller) {
        let mut canceller = Canceller::new();
        let (mut out, mut at) = (Vec::new(), 0);
        for (i, period) in periods.into_iter().enumerate() {
            let Some(span) = mic.get(at..at + period) else {
                break;
            };
            if crossings.contains(&i) {
                canceller.cross();
            }
            let mut samples = span.to_vec();
            canceller.capture(&mut samples);
            out.extend(samples);
            at += period;
        }
        (out, canceller)
    }

    /// Steady periods of any length up to a Feed's 8192 send what AEC3
    /// cleaned, whole and in order: never a slot AEC3 has not written yet,
    /// and after the first period no silence. Whole chunks wait for AEC3's
    /// lag alone.
    #[test]
    fn a_steady_period_sends_what_aec3_cleaned_in_order() {
        let mic = noise(3 * 8192);
        let (cleaned, _) = run(&mic, iter::repeat(CHUNK), &[]);
        for period in (1..=490).chain([959, 961, 1024, 1056, 2180, 4099, 8192]) {
            let len = period * (4 * CHUNK).div_ceil(period).max(3);
            let (out, canceller) = run(&mic[..len], iter::repeat(period), &[]);
            let held = canceller.delay() - LAG;
            assert!(held < CHUNK, "period {period}: {held}");
            if period % CHUNK == 0 {
                assert_eq!(held, 0, "period {period}");
            }
            assert!(out[..held].iter().all(|&s| s == 0.0), "period {period}");
            assert!(out[held..] == cleaned[..len - held], "period {period}");
        }
    }

    /// The samples that are not silence, in order.
    fn heard(samples: &[f32]) -> Vec<f32> {
        samples.iter().copied().filter(|&s| s != 0.0).collect()
    }

    /// Periods that change length still send what AEC3 cleaned in order,
    /// with silence between where the wait grows.
    #[test]
    fn changing_periods_send_what_aec3_cleaned_in_order() {
        let mic = noise(SAMPLE_RATE as usize);
        let (cleaned, _) = run(&mic, iter::repeat(CHUNK), &[]);
        let periods = [441, 512, 480, 1024, 256, 1, 2180, 7, 1056, 960];
        let (out, canceller) = run(&mic, periods.into_iter().cycle(), &[]);
        assert!(canceller.delay() < LAG + CHUNK);
        let (out, cleaned) = (heard(&out), heard(&cleaned));
        assert!(out == cleaned[..out.len()]);
        assert!(out.len() > cleaned.len() - 2 * 2180, "{}", out.len());
    }

    /// After a crossing, steady periods of any length give one silence,
    /// the blank and less than a chunk more, then the microphone with no
    /// gap, wherever in a chunk the crossing falls.
    #[test]
    fn a_steady_period_cuts_no_gap_after_a_crossing() {
        let mic = noise(SAMPLE_RATE as usize);
        for period in [256, 441, 1024, 192, 240, 1056, 2180] {
            for cross in 3..8 {
                let at = format!("period {period}, crossing before period {cross}");
                let (out, _) = run(&mic, iter::repeat(period), &[cross]);
                let start = cross * period;
                let quiet = out[start..].iter().position(|&s| s != 0.0).unwrap();
                assert!((BLANK..BLANK + CHUNK).contains(&quiet), "{at}: {quiet}");
                let gap = out[start + quiet..].iter().position(|&s| s == 0.0);
                assert_eq!(gap, None, "{at}");
            }
        }
    }

    /// One longer period among whole chunks makes the microphone wait for
    /// what that period needs: one silence that long where it starts.
    #[test]
    fn a_stray_period_waits_once_for_what_it_needs() {
        let mic = noise(SAMPLE_RATE as usize);
        let periods = (0..40).map(|i| if i == 20 { 1056 } else { CHUNK });
        let (out, canceller) = run(&mic, periods, &[2]);
        assert_eq!(canceller.delay(), LAG + 1056 % CHUNK);
        let start = 2 * CHUNK;
        let quiet = out[start..].iter().position(|&s| s != 0.0).unwrap();
        let heard = start + quiet;
        let gaps: Vec<usize> = (heard..out.len()).filter(|&i| out[i] == 0.0).collect();
        let stray = 20 * CHUNK;
        assert_eq!(gaps, (stray..stray + 1056 % CHUNK).collect::<Vec<_>>());
    }

    /// AEC3 itself holds `LAG` samples. Periods of whole chunks wait for
    /// no more, and other periods for less than a chunk more, as `delay`
    /// says.
    #[test]
    fn the_microphone_waits_only_for_what_the_period_shape_needs() {
        for at in [4800, 4801, 5039, 5279] {
            for period in [480, 960] {
                assert_eq!(lag(period, at), LAG, "period {period}, click at {at}");
            }
            for period in [441, 192, 240, 256, 1024] {
                let lag = lag(period, at);
                assert!(lag < LAG + CHUNK, "period {period}, click at {at}: {lag}");
            }
        }
    }
}
