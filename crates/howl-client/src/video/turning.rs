//! A device's share that starts its encoder again, into the same output,
//! each time its source changes, as a phone that turns between portrait
//! and landscape, a shared window that is resized, or a change of the
//! displays that closes a monitor's capture, and each time a PC's GPU is
//! reset. It does as a quality change does: the new encoder takes the new
//! shape, and each layer's first frame is a keyframe, whose parameter
//! sets the watchers' decoders take the new size from. The output hears
//! `Made::Again` before the new encoder's first frame, and so sets each
//! layer's rate and pause anew: the new encoder may run fewer layers.

use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use super::{Captured, Encoding, LayerFrame, Made, VideoFrame, from_device, problem};
use crate::view::{ShareProblem, ShareSource};

/// A capture that closes this soon after it started again, and gave no
/// frame, closed at once: the system cannot give that source, and would
/// close every start.
const QUICK: Duration = Duration::from_secs(2);
/// After this many such closes in a row, the share stops.
const MOST_QUICK: u32 = 3;

/// What a device encoder hands on: each frame, then at most one error.
pub(super) type DeviceOut = Box<dyn FnMut(Result<howl_video::Encoded, howl_video::Error>) + Send>;

/// Starts a device encoder into `out`, from any thread, and says how many
/// layers it runs.
pub(super) type Start<E> =
    Arc<dyn Fn(DeviceOut) -> Result<(E, usize), howl_video::Error> + Send + Sync + 'static>;

pub(super) struct Turning<E> {
    run: Arc<Mutex<Run<E>>>,
}

struct Run<E> {
    encoder: Option<E>,
    /// Each start's number: only the newest encoder's turn counts.
    started: u64,
    ended: bool,
    /// When the encoder last started again, and how many closes in a row
    /// came within `QUICK` of their start, with no frame.
    again_at: Option<Instant>,
    quick: u32,
}

/// What every start of one share shares.
struct Share<E> {
    run: Weak<Mutex<Run<E>>>,
    start: Start<E>,
    out: Mutex<Captured>,
    /// What the share shows, which its problems name.
    source: ShareSource,
}

impl<E: Encoding + 'static> Turning<E> {
    pub(super) fn start(
        start: Start<E>,
        out: Captured,
        source: ShareSource,
    ) -> Result<Self, ShareProblem> {
        let run = Arc::new(Mutex::new(Run {
            encoder: None,
            started: 0,
            ended: false,
            again_at: None,
            quick: 0,
        }));
        let share = Arc::new(Share {
            run: Arc::downgrade(&run),
            start,
            out: Mutex::new(out),
            source,
        });
        let mut held = run.lock().unwrap();
        let encoder = (share.begin(&mut held)).map_err(|e| problem(e, Some(&share.source)))?;
        held.encoder = Some(encoder);
        drop(held);
        Ok(Self { run })
    }
}

impl<E: Encoding + 'static> Share<E> {
    /// Starts the next encoder, with `run` held so no other start or end
    /// comes between, and tells the output how many layers it runs.
    fn begin(self: &Arc<Self>, run: &mut Run<E>) -> Result<E, howl_video::Error> {
        run.started += 1;
        let (share, started, mut gave) = (self.clone(), run.started, false);
        let (encoder, layers) = (self.start)(Box::new(move |f| match f {
            Ok(howl_video::Encoded {
                frame: f,
                layer,
                size,
            }) => {
                gave = true;
                (share.out.lock().unwrap())(Ok(Made::Frame(LayerFrame {
                    layer,
                    size,
                    frame: VideoFrame {
                        codec: from_device(f.codec),
                        keyframe: f.keyframe,
                        data: f.data,
                    },
                })));
            }
            // Not on the encoder's own thread, which its drop waits for.
            Err(howl_video::Error::Turned) => {
                let share = share.clone();
                std::thread::spawn(move || share.again(started, gave));
            }
            Err(e) => (share.out.lock().unwrap())(Err(problem(e, Some(&share.source)))),
        }))?;
        (self.out.lock().unwrap())(Ok(Made::Layers(layers)));
        Ok(encoder)
    }

    /// The encoder of start `turned` ended as its source changed, after it
    /// `gave` a frame or none.
    fn again(self: &Arc<Self>, turned: u64, gave: bool) {
        let Some(run) = self.run.upgrade() else {
            return;
        };
        let mut run = run.lock().unwrap();
        if run.ended || run.started != turned {
            return;
        }
        // The old one stops first, as a device may capture one source at
        // a time.
        run.encoder = None;
        let quick = !gave && run.again_at.is_some_and(|at| at.elapsed() < QUICK);
        run.quick = if quick { run.quick + 1 } else { 0 };
        if run.quick >= MOST_QUICK {
            run.ended = true;
            let stopped = problem(howl_video::Error::Stopped, Some(&self.source));
            return (self.out.lock().unwrap())(Err(stopped));
        }
        run.again_at = Some(Instant::now());
        // Before the new encoder's first frame: the old one sends no more.
        (self.out.lock().unwrap())(Ok(Made::Again));
        match self.begin(&mut run) {
            Ok(encoder) => run.encoder = Some(encoder),
            Err(e) => (self.out.lock().unwrap())(Err(problem(e, Some(&self.source)))),
        }
    }
}

// A method with a default counts too: left out, it does nothing, in silence.
#[deny(clippy::missing_trait_methods)]
impl<E: Encoding> Encoding for Turning<E> {
    fn keyframe(&self, layer: u8) {
        if let Some(encoder) = &self.run.lock().unwrap().encoder {
            encoder.keyframe(layer);
        }
    }

    fn bitrate(&self, layer: u8, bps: u32) {
        if let Some(encoder) = &self.run.lock().unwrap().encoder {
            encoder.bitrate(layer, bps);
        }
    }

    fn pause(&self, layer: u8, paused: bool) {
        if let Some(encoder) = &self.run.lock().unwrap().encoder {
            encoder.pause(layer, paused);
        }
    }
}

impl<E> Drop for Turning<E> {
    fn drop(&mut self) {
        let mut run = self.run.lock().unwrap();
        run.ended = true;
        run.encoder = None;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use howl_proto::Codec;

    use crate::view::Lens;

    use super::*;

    /// What the fake device did: each encoder's output, how many run, and
    /// each rate and pause asked of an encoder, by its number.
    #[derive(Default)]
    struct Log {
        outs: Vec<DeviceOut>,
        running: usize,
        rates: Vec<(usize, u8, u32)>,
        paused: Vec<(usize, u8, bool)>,
    }

    struct Fake {
        n: usize,
        log: Arc<Mutex<Log>>,
    }

    impl Encoding for Fake {
        fn keyframe(&self, _: u8) {}
        fn bitrate(&self, layer: u8, bps: u32) {
            self.log.lock().unwrap().rates.push((self.n, layer, bps));
        }
        fn pause(&self, layer: u8, paused: bool) {
            (self.log.lock().unwrap().paused).push((self.n, layer, paused));
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.log.lock().unwrap().running -= 1;
        }
    }

    /// A device whose first encoder runs three layers, and each one
    /// after it two.
    fn device(log: &Arc<Mutex<Log>>) -> Start<Fake> {
        let log = log.clone();
        Arc::new(move |out| {
            let mut l = log.lock().unwrap();
            assert_eq!(l.running, 0, "the old one stopped first");
            l.running += 1;
            l.outs.push(out);
            let n = l.outs.len() - 1;
            let fake = Fake {
                n,
                log: log.clone(),
            };
            Ok((fake, if n == 0 { 3 } else { 2 }))
        })
    }

    fn frame(n: u8) -> howl_video::Encoded {
        howl_video::Encoded {
            frame: howl_video::Frame {
                codec: howl_video::Codec::H264,
                keyframe: true,
                data: vec![n],
            },
            layer: 0,
            size: (2, 2),
        }
    }

    fn until(what: &str, holds: impl Fn() -> bool) {
        crate::harness::until(what, Duration::from_secs(5), holds);
    }

    #[test]
    fn a_phone_that_turns_starts_its_encoder_again_into_the_same_output() {
        let log = Arc::new(Mutex::new(Log::default()));
        let (tx, rx) = mpsc::channel();
        let out: Captured = Box::new(move |f| tx.send(f).unwrap());
        let share = Turning::start(device(&log), out, ShareSource::Camera(Lens::Front)).unwrap();
        assert_eq!(rx.recv().unwrap(), Ok(Made::Layers(3)));
        share.bitrate(0, 2_000_000);
        share.pause(2, true);
        let tell = |n: usize, f| (log.lock().unwrap().outs[n])(f);
        let shown = |n: u8| {
            Made::Frame(LayerFrame {
                layer: 0,
                size: (2, 2),
                frame: VideoFrame {
                    codec: Codec::H264,
                    keyframe: true,
                    data: vec![n],
                },
            })
        };

        tell(0, Ok(frame(1)));
        assert_eq!(rx.recv().unwrap(), Ok(shown(1)));
        tell(0, Err(howl_video::Error::Turned));
        assert_eq!(rx.recv().unwrap(), Ok(Made::Again), "first");
        assert_eq!(rx.recv().unwrap(), Ok(Made::Layers(2)), "fewer now");
        until("running", || share.run.lock().unwrap().encoder.is_some());
        tell(1, Ok(frame(2)));
        assert_eq!(rx.recv().unwrap(), Ok(shown(2)), "the same output");
        let log_now = log.lock().unwrap();
        assert_eq!(
            log_now.rates,
            [(0, 0, 2_000_000)],
            "the output sets them anew"
        );
        assert_eq!(log_now.paused, [(0, 2, true)]);
        drop(log_now);

        tell(1, Err(howl_video::Error::Stopped));
        assert_eq!(rx.recv().unwrap(), Err(ShareProblem::Stopped));
        drop(share);
        assert_eq!(log.lock().unwrap().running, 0);
    }

    /// A phone held near the diagonal turns many times in a row, and its
    /// camera gave a picture each time.
    #[test]
    fn a_share_whose_encoders_give_frames_goes_on_however_often_it_turns() {
        let log = Arc::new(Mutex::new(Log::default()));
        let (tx, rx) = mpsc::channel();
        let out: Captured = Box::new(move |f| tx.send(f).unwrap());
        let share = Turning::start(device(&log), out, ShareSource::Camera(Lens::Front)).unwrap();
        let turns = 3 * MOST_QUICK as usize;
        for n in 0..turns {
            until("started", || log.lock().unwrap().outs.len() == n + 1);
            until("running", || share.run.lock().unwrap().encoder.is_some());
            let out = &mut log.lock().unwrap().outs[n];
            out(Ok(frame(n as u8)));
            out(Err(howl_video::Error::Turned));
        }
        until("the last start", || {
            log.lock().unwrap().outs.len() == turns + 1
        });
        assert!(rx.try_iter().all(|made| made.is_ok()), "the share goes on");
    }

    /// A monitor's capture that the system closes again at once after
    /// each start stops the share, rather than starting for ever.
    #[test]
    fn a_capture_that_keeps_closing_at_once_stops_the_share() {
        let log = Arc::new(Mutex::new(Log::default()));
        let (tx, rx) = mpsc::channel();
        let out: Captured = Box::new(move |f| tx.send(f).unwrap());
        let share = Turning::start(device(&log), out, ShareSource::Screen(1)).unwrap();
        assert_eq!(rx.recv().unwrap(), Ok(Made::Layers(3)));
        for n in 0..=MOST_QUICK as usize {
            until("started", || log.lock().unwrap().outs.len() == n + 1);
            until("running", || share.run.lock().unwrap().encoder.is_some());
            (log.lock().unwrap().outs[n])(Err(howl_video::Error::Turned));
        }
        let ended = || loop {
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(Ok(Made::Again | Made::Layers(_))) => {}
                other => return other,
            }
        };
        assert_eq!(ended(), Ok(Err(ShareProblem::Stopped)));
        assert_eq!(log.lock().unwrap().outs.len(), MOST_QUICK as usize + 1);
        assert_eq!(log.lock().unwrap().running, 0);
    }

    /// A share whose screen was unplugged says so, not that a window
    /// closed.
    #[test]
    fn a_share_says_which_source_went_away() {
        for (source, said) in [
            (ShareSource::Screen(1), ShareProblem::NoScreen),
            (ShareSource::Window(1), ShareProblem::NoWindow),
        ] {
            let log = Arc::new(Mutex::new(Log::default()));
            let (tx, rx) = mpsc::channel();
            let out: Captured = Box::new(move |f| tx.send(f).unwrap());
            let _share = Turning::start(device(&log), out, source).unwrap();
            assert_eq!(rx.recv().unwrap(), Ok(Made::Layers(3)));
            (log.lock().unwrap().outs[0])(Err(howl_video::Error::NoWindow));
            assert_eq!(rx.recv().unwrap(), Err(said));
        }
    }
}
