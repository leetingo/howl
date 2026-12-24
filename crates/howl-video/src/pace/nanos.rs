//! The pacer for a caller that keeps its state as numbers.

use std::time::Duration;

use super::Pacer;

/// `Pacer::admit` for a caller that keeps the pacer's state: `next` is
/// when the next picture is due, in nanoseconds, negative before the
/// first. The new state when the picture from `time` goes to the encoder.
///
/// The error is how long a picture that comes too early waits: a frame's
/// time. If no newer one takes its place by then, it goes out as one from
/// that later time, as it may be the last before the source stands still.
/// A source that goes on gives its next one sooner than that.
pub(crate) fn admit_nanos(fps: u32, next: i64, time: i64) -> Result<i64, i64> {
    let nanos = |n: i64| Duration::from_nanos(n.max(0) as u64);
    let whole = |d: Duration| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX);
    let mut pacer = Pacer::new(fps);
    pacer.next = (next >= 0).then(|| nanos(next));
    let admitted = pacer.admit(nanos(time));
    match pacer.next.filter(|_| admitted) {
        Some(next) => Ok(whole(next)),
        None => Err(whole(pacer.interval)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = 1_000_000;
    /// Frame rates, each with a faster source's.
    const RATES: [(u32, i64); 7] = [
        (30, 36),
        (30, 60),
        (30, 90),
        (60, 75),
        (60, 90),
        (60, 120),
        (60, 144),
    ];

    /// The pictures a relay draws, by when each came, and when it drew
    /// them: it holds an early one until its wait is over or the next one
    /// comes.
    fn drawn(fps: u32, came: &[i64]) -> Vec<(i64, i64)> {
        let (mut due, mut held, mut drawn) = (-1, None, Vec::new());
        for &time in came.iter().chain(&[i64::MAX / 2]) {
            if let Some((picture, at)) = held.take_if(|(_, at)| *at < time) {
                due = admit_nanos(fps, due, at).expect("it waited long enough");
                drawn.push((picture, at));
            }
            if time == i64::MAX / 2 {
                break;
            }
            match admit_nanos(fps, due, time) {
                Ok(next) => {
                    (due, held) = (next, None);
                    drawn.push((time, time));
                }
                Err(wait) => held = Some((time, time + wait)),
            }
        }
        drawn
    }

    /// `n` pictures at `hz`, from `from`.
    fn source(hz: i64, from: i64, n: i64) -> Vec<i64> {
        (0..n).map(|i| from + i * 1000 * MS / hz).collect()
    }

    #[test]
    fn the_last_picture_before_a_still_screen_goes_out_soon_after() {
        for (fps, hz) in RATES {
            for n in 1..40 {
                let came = source(hz, 7 * MS, n);
                let last = *came.last().unwrap();
                let (picture, at) = *drawn(fps, &came).last().unwrap();
                assert_eq!(picture, last, "{fps} of {hz} Hz, {n} pictures");
                assert!(at - last <= 1000 * MS / i64::from(fps), "{}", at - last);
            }
        }
    }

    #[test]
    fn a_source_that_goes_on_has_each_picture_drawn_as_it_comes() {
        for (fps, hz) in RATES {
            let came = source(hz, 7 * MS, 2 * hz);
            let mut drawn = drawn(fps, &came);
            drawn.pop();
            assert!(drawn.iter().all(|(came, at)| came == at), "{fps} of {hz}");
            let most = 2 * fps as usize;
            assert!(
                (most - 2..=most + 1).contains(&drawn.len()),
                "{fps} of {hz}"
            );
        }
    }

    #[test]
    fn a_picture_after_one_that_waited_keeps_the_rate() {
        // Two pictures 10 ms apart, then none until the screen moves again.
        let mut came = vec![0, 10 * MS];
        came.extend(source(60, 60 * MS, 60));
        let drawn = drawn(30, &came);
        assert_eq!(drawn[1].0, 10 * MS);
        let gaps = drawn.windows(2).map(|w| w[1].1 - w[0].1);
        assert!(gaps.min() > Some(1000 * MS / 30 / 4), "{drawn:?}");
        assert!(drawn.len() <= 33, "{}", drawn.len());
    }
}
