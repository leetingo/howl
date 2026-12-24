use std::collections::VecDeque;

/// Microphone samples waiting for the speaker's next period, when the two
/// are separate streams on separate clocks. A period that finds too few
/// takes zeros first, which delays the microphone by the shortfall; one that
/// finds more than its length plus `max` drops the oldest before it takes
/// any. So the delay grows only as far as the streams' jitter needs and
/// never past `max`, even right after a stall, and clock drift costs a few
/// lost or added samples at a time.
pub(crate) struct Backlog {
    samples: VecDeque<f32>,
    max: usize,
    /// The capture boundary's epoch at the last pull.
    epoch: u64,
}

impl Backlog {
    /// Holds up to `capacity` samples without allocating again.
    pub(crate) fn new(capacity: usize, max: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(capacity),
            max,
            epoch: 0,
        }
    }

    /// Appends `samples`. When the queue would grow past its capacity, the
    /// oldest samples make room instead.
    pub(crate) fn push(&mut self, samples: impl ExactSizeIterator<Item = f32>) {
        let room = self.samples.capacity();
        let len = samples.len();
        let over = (self.samples.len() + len).saturating_sub(room);
        self.samples.drain(..over.min(self.samples.len()));
        self.samples.extend(samples.skip(len.saturating_sub(room)));
    }

    /// Fills `out` with the oldest samples. When the capture boundary's
    /// `epoch` moved since the last pull, it first drops every buffered
    /// sample, so nothing captured before a crossing is pulled after it.
    pub(crate) fn pull(&mut self, out: &mut [f32], epoch: u64) {
        if epoch != self.epoch {
            self.epoch = epoch;
            self.samples.clear();
        }
        let over = self.samples.len().saturating_sub(out.len() + self.max);
        self.samples.drain(..over);
        let have = self.samples.len().min(out.len());
        let (zeros, rest) = out.split_at_mut(out.len() - have);
        zeros.fill(0.0);
        for (out, sample) in rest.iter_mut().zip(self.samples.drain(..have)) {
            *out = sample;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FRAME, Mic};

    fn ramp(from: usize, len: usize) -> Vec<f32> {
        (from..from + len).map(|i| i as f32).collect()
    }

    fn push(backlog: &mut Backlog, samples: &[f32]) {
        backlog.push(samples.iter().copied());
    }

    #[test]
    fn equal_periods_pass_every_sample_in_order() {
        let mut backlog = Backlog::new(64, 8);
        let mut out = [0.0; 4];
        for k in 0..5 {
            push(&mut backlog, &ramp(4 * k, 4));
            backlog.pull(&mut out, 0);
            assert_eq!(out.to_vec(), ramp(4 * k, 4));
        }
    }

    #[test]
    fn a_late_packet_delays_the_microphone_and_loses_nothing() {
        let mut backlog = Backlog::new(64, 8);
        let (source, mut next) = (ramp(0, 14), 0);
        let (mut heard, mut out) = (Vec::new(), [9.0; 4]);
        for len in [0, 2, 4, 4, 4] {
            push(&mut backlog, &source[next..next + len]);
            next += len;
            backlog.pull(&mut out, 0);
            heard.extend(out);
        }
        assert_eq!(heard, [vec![0.0; 6], source].concat());
    }

    #[test]
    fn a_faster_microphone_drops_its_oldest_samples_beyond_the_limit() {
        let mut backlog = Backlog::new(64, 3);
        push(&mut backlog, &ramp(0, 10));
        let mut out = [0.0; 4];
        backlog.pull(&mut out, 0);
        assert_eq!(out.to_vec(), ramp(3, 4));
        backlog.pull(&mut out, 0);
        assert_eq!(out, [0.0, 7.0, 8.0, 9.0]);
    }

    /// A stall leaves 80 ms of samples with a 20 ms limit; the next periods
    /// play on from 40 ms before the newest (a 20 ms period plus the
    /// limit), not from 80 ms ago.
    #[test]
    fn the_first_period_after_a_stall_starts_within_the_limit() {
        let mut backlog = Backlog::new(4096, 960);
        push(&mut backlog, &ramp(0, 3840));
        let mut out = vec![0.0; 960];
        backlog.pull(&mut out, 0);
        assert_eq!(out, ramp(1920, 960));
        out.truncate(480);
        backlog.pull(&mut out, 0);
        assert_eq!(out, ramp(2880, 480));
    }

    #[test]
    fn an_overflow_drops_only_the_oldest_samples() {
        let mut backlog = Backlog::new(4, 100);
        push(&mut backlog, &ramp(0, 4));
        push(&mut backlog, &ramp(10, 3));
        let mut out = [0.0; 4];
        backlog.pull(&mut out, 0);
        assert_eq!(out, [3.0, 10.0, 11.0, 12.0]);
    }

    #[test]
    fn silence_and_overflow_keep_the_newest_samples_without_allocating() {
        let mut backlog = Backlog::new(4, 100);
        let capacity = backlog.samples.capacity();
        backlog.push(std::iter::repeat_n(0.0, 2));
        push(&mut backlog, &ramp(0, 3 * capacity));
        assert_eq!(backlog.samples.capacity(), capacity);
        let mut out = vec![0.0; capacity];
        backlog.pull(&mut out, 0);
        assert_eq!(out, ramp(2 * capacity, capacity));
    }

    #[test]
    fn a_new_epoch_drops_buffered_samples_without_reallocating() {
        let mut backlog = Backlog::new(16, 8);
        let capacity = backlog.samples.capacity();
        push(&mut backlog, &ramp(1, 10));
        let mut out = [9.0; 4];
        backlog.pull(&mut out, 1);
        assert_eq!(backlog.samples.capacity(), capacity);
        assert_eq!(out, [0.0; 4]);
        push(&mut backlog, &ramp(20, 4));
        backlog.pull(&mut out, 1);
        assert_eq!(out.to_vec(), ramp(20, 4), "the same epoch keeps samples");
    }

    /// The microphone runs ahead of the speaker, so the backlog holds what
    /// it heard while muted. The unmute's crossing drops it before the
    /// next period hands it to the media.
    #[test]
    fn an_unmute_sends_nothing_the_backlog_held_from_while_muted() {
        let (mut media, mut port) = crate::media().unwrap();
        let (boundary, mute) = (port.boundary(), port.mute());
        // The key sends every frame, so silence goes too.
        port.talk().set(Some(true));
        mute.set(true);
        let mut backlog = Backlog::new(4096, 1920);
        let mut period = [0.0; FRAME];
        backlog.pull(&mut period, boundary.epoch());
        let epoch = boundary.epoch();
        media.process(
            &period,
            Mic {
                epoch,
                ..Mic::default()
            },
            &mut [[0.0; 2]; FRAME],
            None,
        );
        let vowel = (0..2 * FRAME).map(|n| 0.5 * (n as f32 * 0.06).sin());
        backlog.push(vowel);
        mute.set(false);
        let mut sent = Vec::new();
        for _ in 0..8 {
            backlog.push(std::iter::repeat_n(0.0, FRAME));
            let epoch = boundary.epoch();
            backlog.pull(&mut period, epoch);
            media.process(
                &period,
                Mic {
                    epoch,
                    ..Mic::default()
                },
                &mut [[0.0; 2]; FRAME],
                None,
            );
            port.collect(|_, packet| sent.push(packet.to_vec()));
        }
        assert!(!sent.is_empty(), "nothing was sent after the unmute");
        let mut decoder = crate::Decoder::new().unwrap();
        let mut heard = [0.0; FRAME];
        for packet in &sent {
            decoder.decode(packet, &mut heard).unwrap();
            let peak = heard.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
            assert!(peak < 1e-3, "the muted vowel went out, peak {peak}");
        }
    }
}
