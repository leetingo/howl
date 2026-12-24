//! The frame rate a share keeps to, by each picture's time, before the
//! encoder: a phone's screen and camera give pictures at their own rate,
//! and so does a Windows capture.

use std::time::Duration;

/// Which pictures go to the encoder as they come. An early one is held
/// back, and not lost: it may be the last before the screen stands still.
pub(crate) struct Pacer {
    interval: Duration,
    /// When the next picture is due.
    next: Option<Duration>,
}

impl Pacer {
    pub(crate) fn new(fps: u32) -> Self {
        Self {
            interval: Duration::from_secs(1) / fps.max(1),
            next: None,
        }
    }

    /// Whether the picture from `time` goes to the encoder now.
    pub(crate) fn admit(&mut self, time: Duration) -> bool {
        // How early a picture may come for its slot: a source's pictures
        // jitter around their slots, and one the system already holds to
        // the rate must not lose each early one, which would halve it.
        let slack = self.interval / 4;
        // How late a picture may come and keep the slots in place, so that
        // a source a little faster than the rate still gives the rate. A
        // later one moves the slots to it, but by half a slot only, so the
        // picture after a late one is not lost.
        let late = self.interval / 2;
        self.next = Some(match self.next {
            Some(next) if time + slack < next => return false,
            // A whole slot went by with no picture: the source paused, and
            // the slots start again from this one, with no burst.
            Some(next) if time < next + self.interval => {
                (next + self.interval).max(time + self.interval - late)
            }
            _ => time + self.interval,
        });
        true
    }
}

#[cfg(any(target_vendor = "apple", target_os = "windows", test))]
#[cfg_attr(
    not(any(target_vendor = "apple", target_os = "windows")),
    allow(dead_code, reason = "only its tests run here")
)]
mod gate;
#[cfg(any(target_vendor = "apple", target_os = "windows", test))]
pub(crate) use gate::Gate;

// Android's relay keeps the pacer's state in Java.
#[cfg(any(target_os = "android", test))]
mod nanos;
#[cfg(any(target_os = "android", test))]
pub(crate) use nanos::admit_nanos;

#[cfg(test)]
mod tests {
    use super::*;

    /// Which of the pictures at `times`, in microseconds, go through at
    /// most `fps` a second.
    fn paced(fps: u32, times: impl IntoIterator<Item = u64>) -> Vec<u64> {
        let mut pacer = Pacer::new(fps);
        (times.into_iter())
            .filter(|&t| pacer.admit(Duration::from_micros(t)))
            .collect()
    }

    /// `hz` pictures a second for two seconds.
    fn source(hz: u64) -> impl Iterator<Item = u64> {
        (0..2 * hz).map(move |i| i * 1_000_000 / hz)
    }

    #[test]
    fn a_30_fps_camera_shared_at_15_gives_every_second_picture() {
        let all: Vec<u64> = source(30).collect();
        let every_second: Vec<u64> = all.iter().copied().step_by(2).collect();
        assert_eq!(paced(15, all), every_second);
    }

    #[test]
    fn a_faster_source_is_paced_to_the_frame_rate_the_sharer_chose() {
        for (fps, hz, most) in [
            (15, 60, 30),
            (30, 60, 60),
            (30, 144, 60),
            (60, 90, 120),
            (60, 120, 120),
            (60, 240, 120),
            (120, 144, 240),
        ] {
            let got = paced(fps, source(hz)).len();
            assert!(
                (most - 2..=most + 1).contains(&got),
                "{fps} of {hz} Hz: {got}"
            );
        }
    }

    #[test]
    fn a_source_at_or_below_the_frame_rate_keeps_every_picture() {
        for (fps, hz) in [(120, 120), (60, 60), (60, 30), (30, 30), (30, 24)] {
            assert_eq!(paced(fps, source(hz)).len() as u64, 2 * hz, "{fps} of {hz}");
        }
    }

    /// A source the system already holds to the rate, as ScreenCaptureKit
    /// does on a Mac, loses nothing to a second pacer.
    #[test]
    fn pictures_that_jitter_around_the_rate_all_go_through() {
        let jitter = [0, 3000, -3000, 1500, -2500, 2900];
        let times = (0..120_i64).map(|i| (100_000 + i * 16_667 + jitter[i as usize % 6]) as u64);
        assert_eq!(paced(60, times).len(), 120);
        let jitter = [0, 6000, -6000, 4000, -7000, 8000];
        let times = (0..60_i64).map(|i| (100_000 + i * 33_333 + jitter[i as usize % 6]) as u64);
        assert_eq!(paced(30, times).len(), 60, "at 30 too");
    }

    #[test]
    fn a_late_picture_costs_none_after_it() {
        for late in [4_000, 8_000, 10_000] {
            let times = (0..60).map(|i| i * 16_667 + if i == 5 { late } else { 0 });
            assert_eq!(paced(60, times).len(), 60, "{late} µs late");
        }
    }

    #[test]
    fn after_a_pause_pictures_go_on_at_the_rate_with_no_burst() {
        let mut times: Vec<u64> = (0..10).map(|i| i * 16_667).collect();
        times.extend((0..40).map(|i| 1_000_000 + i * 4_167));
        let got = paced(60, times);
        let after = got.iter().filter(|&&t| t >= 1_000_000).count();
        assert!((10..=11).contains(&after), "{after} pictures");
    }

    /// The relay on Android keeps the state, which crosses JNI as plain
    /// numbers.
    #[test]
    fn a_pacer_whose_caller_keeps_its_state_paces_alike() {
        let mut next = -1;
        let mut kept = Vec::new();
        for t in source(30) {
            if let Some(n) = admit_nanos(15, next, t as i64 * 1000) {
                next = n;
                kept.push(t);
            }
        }
        assert_eq!(kept, paced(15, source(30)));
        assert!(next > 0);
    }
}
