use crate::{FRAME, SAMPLE_RATE, Stereo};

/// The least and the most a tick may cut, 2.5 to 15 ms: from the pitch
/// period of a high voice to several periods of a low one.
const LEAST: usize = SAMPLE_RATE as usize / 400;
const MOST: usize = 15 * SAMPLE_RATE as usize / 1000;
/// The two ends of a cut fade into each other over 10 ms, and are compared
/// over the same.
const FADE: usize = SAMPLE_RATE as usize / 100;
/// A cut has this much sound to work with: the tick it leaves, and itself.
const _: () = assert!(FADE < FRAME && MOST + FADE <= 2 * FRAME);
/// The search compares every fourth sample first, then each lag around the
/// best.
const COARSE: usize = 4;
/// How alike the two ends must be, as their normalized correlation. Voiced
/// speech cut by whole periods is above it, so its pitch stays whole.
const ALIKE: f32 = 0.8;
/// -50 dBFS, as a mean square: under it a cut anywhere is not heard.
const QUIET: f32 = 1e-5;
/// The sound held: the tick to play, and up to two frames taken ahead.
const ROOM: usize = 3 * FRAME;

/// The mean square of both sides of `sound`.
pub(crate) fn power(sound: &[Stereo]) -> f32 {
    let samples = sound.as_flattened();
    samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32
}

/// Plays a track faster than it came, at the pitch it has, to give back
/// delay: each cut drops whole pitch periods, 15 ms a tick at most, where
/// the sound before it and after it are alike. Nothing allocates after
/// `new`.
pub(crate) struct Hasten {
    held: Box<[Stereo; ROOM]>,
    len: usize,
}

impl Hasten {
    pub(crate) fn new() -> Self {
        Self {
            held: Box::new([[0.0; 2]; ROOM]),
            len: 0,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.len = 0;
    }

    /// Whether another frame taken ahead gives the next cut what it needs.
    pub(crate) fn wants(&self) -> bool {
        self.len < FRAME + MOST
    }

    pub(crate) fn push(&mut self, frame: &[Stereo; FRAME]) {
        // A tick plays a frame, and `wants` bounds what is taken ahead.
        if let Some(to) = self.held.get_mut(self.len..self.len + FRAME) {
            to.copy_from_slice(frame);
            self.len += FRAME;
        }
    }

    /// Plays the next frame. Cuts first, if it holds more than that frame:
    /// anywhere if the sound the cut takes is no louder than `quiet`, a mean
    /// square, else only a `voice`, whose periods a cut goes by. Music is
    /// not cut while it sounds.
    pub(crate) fn play(&mut self, quiet: f32, voice: bool, out: &mut [Stereo; FRAME]) {
        let ahead = self.len.saturating_sub(FRAME);
        if ahead >= LEAST {
            let most = ahead.min(MOST);
            // What it drops, and what the two ends fade over.
            let cut = match power(&self.held[..most + FADE]) <= quiet {
                true => Some(most),
                false if voice => self.find(most),
                false => None,
            };
            if let Some(cut) = cut {
                self.cut(cut);
            }
        }
        let n = self.len.min(FRAME);
        out[..n].copy_from_slice(&self.held[..n]);
        out[n..].fill([0.0; 2]);
        self.held.copy_within(n..self.len, 0);
        self.len -= n;
    }

    /// The best length to cut from the start, up to `most`. It goes by the
    /// left side, as a voice is the same on both.
    fn find(&self, most: usize) -> Option<usize> {
        let x = &self.held[..self.len];
        let power = |at: usize| x[at..at + FADE].iter().map(|s| s[0] * s[0]).sum::<f32>();
        if power(0).max(power(most)) <= QUIET * FADE as f32 {
            return Some(most);
        }
        let score = |lag: usize, step: usize| {
            let (mut both, mut a2, mut b2) = (0.0_f32, 1e-9_f32, 1e-9_f32);
            for i in (0..FADE).step_by(step) {
                let (a, b) = (x[i][0], x[i + lag][0]);
                both += a * b;
                a2 += a * a;
                b2 += b * b;
            }
            both / (a2 * b2).sqrt()
        };
        let best = |lags: &mut dyn Iterator<Item = usize>, step: usize| {
            lags.map(|lag| (score(lag, step), lag))
                .max_by(|a, b| a.0.total_cmp(&b.0))
        };
        let (_, near) = best(&mut (LEAST..=most).step_by(COARSE), COARSE)?;
        let around = near.saturating_sub(COARSE).max(LEAST)..=(near + COARSE).min(most);
        let (best, lag) = best(&mut around.into_iter(), 1)?;
        (best >= ALIKE).then_some(lag)
    }

    /// Drops `cut` samples: the start fades into what comes `cut` later.
    fn cut(&mut self, cut: usize) {
        for i in 0..FADE {
            let w = (i + 1) as f32 / (FADE + 1) as f32;
            let to = self.held[i + cut];
            for (s, to) in self.held[i].iter_mut().zip(to) {
                *s += (to - *s) * w;
            }
        }
        self.held.copy_within(FADE + cut..self.len, FADE);
        self.len -= cut;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays `frames` of `sound` with one frame taken ahead at the start,
    /// and returns what played and how much it had cut by each tick.
    fn hasten(frames: usize, sound: impl Fn(usize) -> f32) -> (Vec<f32>, Vec<usize>) {
        let frame = |n: usize| std::array::from_fn(|i| [sound(n * FRAME + i); 2]);
        let mut hasten = Hasten::new();
        hasten.push(&frame(0));
        let (mut heard, mut cut) = (Vec::new(), Vec::new());
        for n in 1..=frames {
            hasten.push(&frame(n));
            let mut out = [[0.0; 2]; FRAME];
            hasten.play(0.0, true, &mut out);
            heard.extend(out.map(|s| s[0]));
            cut.push(FRAME - hasten.len);
        }
        (heard, cut)
    }

    /// A tone of a voice's pitch loses whole periods, so it goes on with no
    /// step and at the same pitch, and the frame ahead is given back.
    #[test]
    fn a_tone_is_cut_by_whole_periods() {
        for hz in [90.0_f32, 140.0, 233.0, 390.0] {
            let step = std::f32::consts::TAU * hz / SAMPLE_RATE as f32;
            let (heard, cut) = hasten(20, |i| 0.5 * (step * i as f32).sin());
            let left = FRAME - cut.last().unwrap();
            // Less than a period that fits, or than the least cut.
            let period = (SAMPLE_RATE as f32 / hz) as usize;
            assert!(
                left <= period.max(LEAST) + 2,
                "{hz} Hz: {left} samples left"
            );
            let jump = heard.windows(2).map(|w| (w[1] - w[0]).abs());
            let most = jump.fold(0.0, f32::max);
            assert!(most < 0.5 * step * 1.2, "{hz} Hz: a step of {most}");
            let rises = heard.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0);
            let expected = heard.len() as f32 * hz / SAMPLE_RATE as f32;
            let rises = rises.count() as f32;
            assert!((rises - expected).abs() <= 1.5, "{hz} Hz: {rises} periods");
        }
    }

    /// Loud noise has no period to cut by, so it waits for a pause: there,
    /// or in near silence, 15 ms go in a tick.
    #[test]
    fn noise_waits_for_a_pause() {
        let noise = |i: usize| ((i as u32).wrapping_mul(0x9E37_79B9) >> 7) % 1000;
        let noise = |i: usize| (noise(i * i + 7 * i) as f32 / 500.0 - 1.0) * 0.2;
        let (_, cut) = hasten(20, noise);
        assert_eq!(cut.last(), Some(&0));
        let (_, cut) = hasten(1, |i| 0.01 * noise(i));
        assert_eq!(cut, [MOST]);
        let mut hasten = Hasten::new();
        for n in 0..2 {
            hasten.push(&std::array::from_fn(|i| [noise(n * FRAME + i); 2]));
        }
        hasten.play(1.0, true, &mut [[0.0; 2]; FRAME]);
        assert_eq!(hasten.len, FRAME - MOST);
    }

    /// With nothing ahead, sound passes as it came.
    #[test]
    fn with_nothing_ahead_nothing_changes() {
        let mut hasten = Hasten::new();
        for n in 0..5 {
            let frame =
                std::array::from_fn(|i| [1e-4, -2e-4].map(|by| (n * FRAME + i) as f32 * by));
            hasten.push(&frame);
            let mut out = [[0.0; 2]; FRAME];
            hasten.play(1.0, true, &mut out);
            assert_eq!(out, frame);
        }
    }
}
