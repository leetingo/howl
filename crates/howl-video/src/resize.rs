//! A shared window or display that takes a new size: its share starts
//! again at that size, once the size settles, as an encoder keeps the one
//! it was made at. Until then the capture scales the picture into the old
//! size.

use std::sync::Mutex;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::Duration;

use crate::layers::sizes;
use crate::{Codec, Layout, Source, lock};

/// How long a source keeps a size before its share takes it: a window
/// whose edge is dragged has another with each picture, and each start
/// costs the watchers a keyframe.
const SETTLE: Duration = Duration::from_millis(500);
/// A top layer this many pixels from the one that runs, or fewer, is not
/// worth a start. A size read from a picture that was scaled down is off
/// by a few.
const SLIGHT: u32 = 8;
/// The long and the short side of the smallest picture a share starts
/// again at. A hardware encoder may refuse a smaller one, which would end
/// the share: FFmpeg's ticket 9251 reports one of NVIDIA's for H.264 that
/// takes no side under 145.
const LEAST: Size = (192, 160);

/// What an encoder of a source is made for.
pub(crate) struct Made<'a> {
    pub source: &'a Source,
    /// The size the system said the source has as its capture started.
    pub said: (u32, u32),
    pub codec: Codec,
    pub layout: &'a Layout,
}

type Size = (u32, u32);

/// A source whose pictures told another size than the system had said.
struct Told {
    source: Source,
    said: Size,
    told: Size,
}

/// The last one.
static TOLD: Mutex<Option<Told>> = Mutex::new(None);

impl Made<'_> {
    /// The size to make the encoder at: what the system said, but where it
    /// says the same as before the source's pictures told another size,
    /// what they told. The filter a picker gave may keep the size of the
    /// pick, and a share that trusted it would start again for ever.
    pub(crate) fn size(&self) -> Size {
        (lock(&TOLD).as_ref())
            .filter(|t| t.source == *self.source && t.said == self.said)
            .map_or(self.said, |t| t.told)
    }

    /// Follows the size the source's pictures tell, and calls `turned`
    /// once it settles at one that wants an encoder of another size.
    pub(crate) fn follow(&self, turned: impl FnOnce() + Send + 'static) -> Resize {
        self.settle(SETTLE, turned)
    }

    fn settle(&self, settle: Duration, turned: impl FnOnce() + Send + 'static) -> Resize {
        let (source, said, made) = (self.source.clone(), self.said, self.size());
        let (codec, layout) = (self.codec, self.layout.clone());
        let (sizes, rx) = channel();
        // On a thread, as a source that settled may stand still and give no
        // picture to tell by. It ends with the `Resize`.
        let _ = thread::Builder::new()
            .name("howl-resize".into())
            .spawn(move || {
                while let Ok(mut size) = rx.recv() {
                    loop {
                        match rx.recv_timeout(settle) {
                            Ok(next) => size = next,
                            Err(RecvTimeoutError::Timeout) => break,
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                    if anew(made, size, codec, &layout) {
                        *lock(&TOLD) = Some(Told {
                            source,
                            said,
                            told: size,
                        });
                        return turned();
                    }
                }
            });
        Resize {
            last: Mutex::new(made),
            sizes,
        }
    }
}

/// Whether a source that went from `made` to `now` wants another encoder.
fn anew(made: Size, now: Size, codec: Codec, layout: &Layout) -> bool {
    let top = |source| sizes(source, codec, layout).first().copied();
    let (Some(was), Some(now)) = (top(made), top(now)) else {
        return false;
    };
    !too_small(now) && (was.0.abs_diff(now.0) > SLIGHT || was.1.abs_diff(now.1) > SLIGHT)
}

/// Whether an encoder may refuse pictures of `size`.
pub(crate) fn too_small(size: Size) -> bool {
    size.0.max(size.1) < LEAST.0 || size.0.min(size.1) < LEAST.1
}

/// Takes the size of the source from each of its pictures, until dropped.
pub(crate) struct Resize {
    /// The newest size, held as it is sent, so that they go in order.
    last: Mutex<Size>,
    sizes: Sender<Size>,
}

impl Resize {
    /// A picture shows the source at `size`. An empty one tells nothing.
    pub(crate) fn shown(&self, size: Size) {
        let mut last = lock(&self.last);
        if *last != size && size.0 > 0 && size.1 > 0 {
            *last = size;
            // Its thread ends once the share starts again.
            let _ = self.sizes.send(size);
        }
    }
}

#[cfg(test)]
#[allow(dead_code, reason = "only the Mac's capture tests use them")]
impl Resize {
    /// One that hands each new size to `told`.
    pub(crate) fn told(told: impl Fn(Size) + Send + 'static) -> Self {
        let (sizes, rx) = channel();
        thread::spawn(move || rx.into_iter().for_each(told));
        let last = Mutex::new((0, 0));
        Self { last, sizes }
    }

    pub(crate) fn nothing() -> Self {
        Self::told(|_| {})
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    use super::*;
    use crate::wgc_rules::startable;

    const LAYOUT: Layout = Layout {
        fps: 60,
        bitrate: None,
        boxes: Vec::new(),
    };
    const SHORT: Duration = Duration::from_millis(200);
    const LONG: Duration = Duration::from_secs(5);
    /// `TOLD` holds one source, as a device has one share: one test at a
    /// time.
    static ONE: Mutex<()> = Mutex::new(());

    /// A share of window `id`, which the system says is `said`, at 1080p at
    /// most: its size, and its follower with what tells that it turned.
    fn share(id: u32, said: Size) -> (Size, Resize, Receiver<()>) {
        let layout = Layout {
            boxes: vec![Some((1920, 1080)), Some((640, 360))],
            ..LAYOUT
        };
        let made = Made {
            source: &Source::Window(id),
            said,
            codec: Codec::H264,
            layout: &layout,
        };
        let (tx, turned) = channel();
        let resize = made.settle(SHORT, move || {
            let _ = tx.send(());
        });
        (made.size(), resize, turned)
    }

    #[test]
    fn a_window_that_grows_starts_its_share_again_once_at_the_size_it_settles_at() {
        let _one = lock(&ONE);
        let (size, resize, turned) = share(1, (800, 600));
        assert_eq!(size, (800, 600));
        resize.shown((800, 600));
        // A drag of its edge: the size never stands still for long.
        for w in 0..50 {
            resize.shown((800 + 10 * w, 600));
            thread::sleep(SHORT / 40);
        }
        assert!(turned.try_recv().is_err(), "not while it is dragged");
        resize.shown((1600, 900));
        turned.recv_timeout(LONG).expect("with no picture after it");

        // The system may go on saying the size of the pick.
        let (size, resize, turned) = share(1, (800, 600));
        assert_eq!(size, (1600, 900));
        resize.shown((1600, 900));
        assert!(turned.recv_timeout(3 * SHORT).is_err(), "it settled");
        assert_eq!(share(1, (1000, 700)).0, (1000, 700), "a newer word");
        assert_eq!(share(2, (800, 600)).0, (800, 600), "another window");
    }

    /// Whether a share of a 2560 x 1440 window goes on as it becomes
    /// `size`.
    fn goes_on(id: u32, size: Size) -> bool {
        let (_, resize, turned) = share(id, (2560, 1440));
        resize.shown(size);
        turned.recv_timeout(3 * SHORT).is_err()
    }

    #[test]
    fn a_share_goes_on_while_its_picture_keeps_its_size() {
        let _one = lock(&ONE);
        assert!(goes_on(3, (3840, 2160)), "still 1080p");
        assert!(goes_on(4, (2566, 1444)), "a few pixels");
        assert!(goes_on(5, (0, 0)), "empty");
        assert!(goes_on(6, (300, 40)), "too small to encode");
        assert!(!goes_on(7, (1280, 720)), "smaller");
        assert!(!goes_on(8, (1440, 2560)), "upright");
    }

    #[test]
    fn a_share_of_a_minimized_window_starts_at_a_size_that_encodes_until_it_is_back() {
        let _one = lock(&ONE);
        let button = startable((160, 28));
        let (size, resize, turned) = share(10, button);
        assert!(size.0 >= 145 && size.1 >= 145, "{size:?}");
        resize.shown((160, 28));
        assert!(turned.recv_timeout(3 * SHORT).is_err(), "still minimized");
        resize.shown((1920, 1080));
        turned.recv_timeout(LONG).expect("back");
        assert_eq!(share(10, button).0, (1920, 1080), "minimized again");
        assert_eq!(startable((800, 600)), (800, 600), "a window in view");
    }

    #[test]
    fn a_window_back_at_its_size_goes_on() {
        let _one = lock(&ONE);
        let (_, resize, turned) = share(9, (800, 600));
        resize.shown((1600, 900));
        resize.shown((800, 600));
        assert!(turned.recv_timeout(3 * SHORT).is_err());
    }
}
