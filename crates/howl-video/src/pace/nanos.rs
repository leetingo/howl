//! The pacer for a caller that keeps its state as numbers.

use std::time::Duration;

use super::Pacer;

/// `Pacer::admit` for a caller that keeps the pacer's state: `next` is
/// when the next picture is due, in nanoseconds, negative before the
/// first. The new state when the picture from `time` goes to the encoder,
/// `None` when it is dropped.
pub(crate) fn admit_nanos(fps: u32, next: i64, time: i64) -> Option<i64> {
    let nanos = |n: i64| Duration::from_nanos(n.max(0) as u64);
    let mut pacer = Pacer::new(fps);
    pacer.next = (next >= 0).then(|| nanos(next));
    let admitted = pacer.admit(nanos(time));
    let next = pacer
        .next
        .map(|n| i64::try_from(n.as_nanos()).unwrap_or(i64::MAX));
    admitted.then_some(next).flatten()
}
