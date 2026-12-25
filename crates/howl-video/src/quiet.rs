//! How much silence a share's sound is owed where Windows gives none.
//! Microsoft says that a process loopback capture "receives silence" from
//! an app with no stream that plays, but not whether as packets or as no
//! packets, so this holds for both.

use std::time::Duration;

use crate::SOUND_RATE;

/// Longer than packets of a playing sound stay away.
const GAP: Duration = Duration::from_millis(100);
/// The most silence given at once: a wake from sleep is owed far more.
const MOST: u64 = SOUND_RATE as u64;

/// Holds the sound to the PC's clock, but only where no packet comes. A
/// playing sound falls behind too, by a slower clock or a pause too short
/// to tell, and what it lacks waits for the next silence.
#[derive(Default)]
pub(crate) struct Quiet {
    /// When the last packet came.
    last: Duration,
    /// All frames given since the start, of packets and of silence.
    given: u64,
}

impl Quiet {
    /// Packets of `frames` came at `now`, of sound or of silence.
    pub(crate) fn packet(&mut self, now: Duration, frames: u64) {
        if frames > 0 {
            self.last = now;
            self.given += frames;
        }
    }

    /// The frames of silence to give at `now`: none until no packet came
    /// for `GAP`, then all that the sound is behind.
    pub(crate) fn owed(&mut self, now: Duration) -> u64 {
        if now.saturating_sub(self.last) <= GAP {
            return 0;
        }
        let due = (now.as_secs_f64() * f64::from(SOUND_RATE)) as u64;
        let owed = due.saturating_sub(self.given);
        self.given = self.given.max(due);
        owed.min(MOST)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = SOUND_RATE as u64 / 1000;

    /// What one capture gave until `end`, in ms: the silence put in while
    /// a sound went on, and all that it gave, in frames. The app plays while
    /// `plays`. Its packets hold 10 ms by a clock `slow` parts in a million
    /// behind the PC's, and each comes `delay` ms after its sound. While the
    /// app is silent, `packets` of silence come, or none.
    fn capture(
        end: u64,
        slow: u64,
        packets: bool,
        delay: impl Fn(u64) -> u64,
        plays: impl Fn(u64) -> bool,
    ) -> (u64, u64) {
        let mut quiet = Quiet::default();
        let (mut holes, mut given) = (0, 0);
        let mut on_the_way = Vec::new();
        let mut made = 0;
        // When the newest sound that came was made.
        let mut heard = None;
        for ms in 0..end {
            let now = Duration::from_millis(ms);
            if ms * (1_000_000 - slow) / 10_000_000 > made {
                made += 1;
                if packets || plays(ms) {
                    on_the_way.push((ms + delay(ms), plays(ms).then_some(ms)));
                }
            }
            let waiting = on_the_way.len();
            on_the_way.retain(|&(at, sound)| {
                heard = if at <= ms { sound.or(heard) } else { heard };
                at > ms
            });
            let came = (waiting - on_the_way.len()) as u64;
            if came > 0 {
                quiet.packet(now, came * 10 * MS);
                given += came * 10 * MS;
            } else if ms % 20 != 0 {
                // The capture wakes for a packet, or each 20 ms.
                continue;
            }
            let owed = quiet.owed(now);
            given += owed;
            if heard.is_some_and(|last| (last..=ms).all(&plays)) {
                holes += owed;
            }
        }
        (holes, given)
    }

    #[test]
    fn a_slow_sound_clock_puts_no_silence_into_a_playing_sound() {
        // The lag passes 100 ms after 17 minutes.
        let (holes, _) = capture(2_000_000, 100, false, |_| 20, |_| true);
        assert_eq!(holes, 0);
    }

    #[test]
    fn a_sound_that_starts_after_silence_has_no_hole_and_the_time_goes_on() {
        for packets in [false, true] {
            for on in (3_000..3_100).step_by(7) {
                let late = |ms: u64| 20 + ms * 7919 % 20;
                let (holes, given) = capture(on + 2_000, 0, packets, late, |ms| ms >= on);
                assert_eq!(holes, 0, "from {on} ms, silence as packets: {packets}");
                let off = given.abs_diff((on + 2_000) * MS);
                assert!(off <= 60 * MS, "{} ms off", off / MS);
            }
        }
    }

    #[test]
    fn many_pauses_leave_the_sound_as_long_as_the_time() {
        // Ten minutes. A long pause each 2 s, or eight too short to fill
        // and a long one each 10 s.
        let long = |ms: u64| ms % 2_000 < 1_000;
        let short = |ms: u64| ms % 1_000 < 910 && ms % 10_000 < 9_000;
        for plays in [long, short] {
            let (holes, given) = capture(600_000, 100, false, |_| 20, plays);
            assert_eq!(holes, 0);
            let off = given.abs_diff(600_000 * MS);
            assert!(off <= 20 * MS, "{} ms off", off / MS);
        }
    }

    #[test]
    fn a_wake_from_sleep_gives_a_second_and_goes_on() {
        let mut quiet = Quiet::default();
        quiet.packet(Duration::from_secs(1), MOST);
        let woke = Duration::from_secs(8 * 3_600);
        assert_eq!(quiet.owed(woke), MOST);
        assert_eq!(quiet.owed(woke + Duration::from_millis(20)), 20 * MS);
    }
}
