//! The apps' media: the platform's voice, `Silent` for headless tests, and
//! the device's video, which shows a watched share and the preview of this
//! user's own share each on a screen of its own, at once.

#[cfg(any(target_vendor = "apple", target_os = "android", target_os = "windows"))]
pub use howl_client::Screen;
pub use howl_client::{DeviceVideo, Shows, Voice};

/// The name each platform entry registers the native view of the screen
/// of `shows` under, and the UI mounts it by.
pub fn screen_view(shows: Shows) -> &'static str {
    match shows {
        Shows::Watch => "howl/screen",
        Shows::Preview => "howl/preview",
    }
}
#[cfg(target_os = "windows")]
pub use howl_client::{Mount, Place};
#[cfg(feature = "testing")]
pub use silent::Silent;

#[cfg(feature = "testing")]
mod silent {
    use std::collections::{HashMap, HashSet};
    use std::time::{Duration, Instant};

    use howl_client::Media;

    /// A pause this long ends speech: five 20 ms frames, so one lost packet
    /// does not blink the ring.
    const PAUSE: Duration = Duration::from_millis(100);

    /// Media without audio devices: it plays and records nothing, but a speaker
    /// whose packets arrive counts as speaking, so the room shows real speech.
    #[derive(Default)]
    pub struct Silent {
        heard: HashMap<u32, Instant>,
        speaking: HashSet<u32>,
    }

    impl Media for Silent {
        fn deliver(&mut self, speaker: u32, _: u32, _: &[u8]) {
            self.heard.insert(speaker, Instant::now());
        }

        fn forget(&mut self, speaker: u32) {
            self.heard.remove(&speaker);
            self.speaking.remove(&speaker);
        }

        fn speaking(&mut self, report: &mut dyn FnMut(u32, bool)) {
            let now = Instant::now();
            for (&speaker, &at) in &self.heard {
                let on = now - at < PAUSE;
                if on != self.speaking.contains(&speaker) {
                    if on {
                        self.speaking.insert(speaker);
                    } else {
                        self.speaking.remove(&speaker);
                    }
                    report(speaker, on);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn reports(media: &mut Silent) -> Vec<(u32, bool)> {
            let mut got = Vec::new();
            media.speaking(&mut |s, on| got.push((s, on)));
            got
        }

        #[test]
        fn a_speaker_speaks_while_packets_arrive_and_stops_after_a_pause() {
            let mut media = Silent::default();
            media.deliver(7, 0, &[1]);
            assert_eq!(reports(&mut media), [(7, true)]);
            media.deliver(7, 1, &[1]);
            assert_eq!(reports(&mut media), []);
            std::thread::sleep(PAUSE);
            assert_eq!(reports(&mut media), [(7, false)]);
            assert_eq!(reports(&mut media), []);
        }

        #[test]
        fn a_forgotten_speaker_is_never_reported_again() {
            let mut media = Silent::default();
            media.deliver(3, 0, &[1]);
            media.forget(3);
            assert_eq!(reports(&mut media), []);
        }
    }
}
