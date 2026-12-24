//! A share's layers: one captured picture, encoded at each layer's size
//! by a compressor of its own, whose frames all reach one sink.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::pace::Gate;
use crate::rate::ceiling;
use crate::sink::Sink;
use crate::size::fit;
use crate::{Codec, Encoded, Error, Frame, LAYERS, Layout};

/// What one layer's compressor is made with.
pub(crate) struct Make {
    pub size: (u32, u32),
    pub fps: u32,
    /// The most bitrate it is given.
    pub most: u32,
}

/// Where one layer's frames go, from any thread.
pub(crate) type Out = Box<dyn FnMut(Result<Frame, Error>) + Send>;

pub(crate) struct Layers<C> {
    // Lets go of the compressors before `all` does, so that they end with
    // the layers.
    gate: Gate,
    all: Arc<Vec<Layer<C>>>,
    sink: Arc<Sink<Encoded>>,
}

struct Layer<C> {
    compressor: C,
    /// It takes no pictures: no one watches it.
    paused: AtomicBool,
}

impl<C> Layer<C> {
    fn runs(&self) -> bool {
        !self.paused.load(Ordering::Relaxed)
    }
}

/// The size of each layer `layout` asks of a `source` picture, the top
/// layer's first: each one smaller than the one above it, at most
/// `LAYERS`.
pub(crate) fn sizes(source: (u32, u32), codec: Codec, layout: &Layout) -> Vec<(u32, u32)> {
    let (width, height) = (f64::from(source.0), f64::from(source.1));
    let mut sizes: Vec<(u32, u32)> = Vec::new();
    for size in (layout.boxes.iter()).map(|b| fit(width, height, *b, codec)) {
        if sizes.len() < LAYERS && sizes.last().is_none_or(|above| size.0 < above.0) {
            sizes.push(size);
        }
    }
    sizes
}

impl<C: Send + Sync + 'static> Layers<C> {
    /// A compressor for each layer `layout` asks of a `source` picture,
    /// made by `make`, which takes where its frames go. A lower layer
    /// whose compressor does not start is left out, with those below it,
    /// as a device may encode only so many at once; the top layer's
    /// failure is the share's. `again` has a compressor encode the last
    /// picture it kept.
    pub(crate) fn new(
        source: (u32, u32),
        codec: Codec,
        layout: &Layout,
        out: impl FnMut(Result<Encoded, Error>) + Send + 'static,
        mut make: impl FnMut(Make, Out) -> Result<C, Error>,
        again: impl Fn(&C) + Send + 'static,
    ) -> Result<Self, Error> {
        let sink = Arc::new(Sink::new(out));
        let sizes = sizes(source, codec, layout);
        let top = *sizes.first().ok_or(Error::Unsupported)?;
        let mut all = Vec::new();
        for (layer, size) in (0u8..).zip(sizes) {
            let to = sink.clone();
            let out = Box::new(move |made: Result<Frame, Error>| match made {
                Ok(frame) => to.send(Encoded { frame, layer, size }),
                Err(e) => to.fail(e),
            });
            let most = ceiling(size, top, layout.fps, layout.bitrate);
            let fps = layout.fps;
            match make(Make { size, fps, most }, out) {
                Ok(compressor) => all.push(Layer {
                    compressor,
                    paused: AtomicBool::new(false),
                }),
                Err(e) if all.is_empty() => return Err(e),
                Err(_) => break,
            }
        }
        let all = Arc::new(all);
        let held = all.clone();
        let gate = Gate::new(layout.fps, move || {
            for layer in held.iter().filter(|l| l.runs()) {
                again(&layer.compressor);
            }
        });
        Ok(Self { gate, all, sink })
    }

    /// Runs `take` on each layer's compressor for a picture from `time`,
    /// with whether it encodes the picture now or only keeps it: a layer
    /// that takes no pictures keeps it for its next keyframe, and one that
    /// comes before the frame rate allows waits for its turn.
    pub(crate) fn picture(&self, time: Option<Duration>, mut take: impl FnMut(&C, bool)) {
        self.gate.picture(time, |goes| {
            for layer in self.all.iter() {
                take(&layer.compressor, goes && layer.runs());
            }
        });
    }

    /// How many layers started, the top one first.
    pub(crate) fn len(&self) -> usize {
        self.all.len()
    }

    pub(crate) fn get(&self, layer: u8) -> Option<&C> {
        self.all.get(usize::from(layer)).map(|l| &l.compressor)
    }

    /// Whether `layer` takes the pictures from now on. One that takes them
    /// again makes a keyframe only when asked.
    pub(crate) fn pause(&self, layer: u8, paused: bool) {
        if let Some(l) = self.all.get(usize::from(layer)) {
            l.paused.store(paused, Ordering::Relaxed);
        }
    }

    /// Ends the frames of every layer with `error`: the source stopped.
    pub(crate) fn fail(&self, error: Error) {
        self.sink.fail(error);
    }

    /// No frame of any layer reaches the sink from now on.
    pub(crate) fn close(&self) {
        self.sink.close();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::mpsc::channel;

    use super::*;

    const P720: Option<(u32, u32)> = Some((1280, 720));
    const P360: Option<(u32, u32)> = Some((640, 360));

    fn layout(boxes: &[Option<(u32, u32)>]) -> Layout {
        Layout {
            fps: 60,
            bitrate: None,
            boxes: boxes.to_vec(),
        }
    }

    #[test]
    fn each_layer_is_smaller_than_the_one_above_it() {
        let three = layout(&[Some((1920, 1080)), P720, P360]);
        let h264 = Codec::H264;
        assert_eq!(
            sizes((3840, 2160), h264, &three),
            [(1920, 1080), (1280, 720), (640, 360)]
        );
        assert_eq!(sizes((1280, 720), h264, &three), [(1280, 720), (640, 360)]);
        assert_eq!(sizes((600, 300), h264, &three), [(600, 300)]);
        let upright = sizes((720, 1280), h264, &layout(&[None, P720, P360]));
        assert_eq!(upright, [(720, 1280), (360, 640)], "a phone's camera");
    }

    #[test]
    fn a_lower_layer_that_does_not_start_is_left_out_with_those_below() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let kept = got.clone();
        let chosen = Layout {
            fps: 30,
            bitrate: Some(16_000_000),
            boxes: vec![None, P720, P360],
        };
        let layers = Layers::new(
            (1920, 1080),
            Codec::H264,
            &chosen,
            move |f: Result<Encoded, Error>| kept.lock().unwrap().push(f.map(|f| f.layer).ok()),
            |make, mut out| {
                if make.size.0 == 640 {
                    return Err(Error::Unsupported);
                }
                out(Ok(Frame {
                    codec: Codec::H264,
                    keyframe: true,
                    data: vec![1],
                }));
                Ok(make)
            },
            |_| {},
        )
        .unwrap();
        let mut made = Vec::new();
        layers.picture(None, |m, on| made.push((m.size, m.most, on)));
        let p720 = ((1280, 720), 7_111_111, true);
        assert_eq!(made, [((1920, 1080), 16_000_000, true), p720]);
        assert_eq!(
            *got.lock().unwrap(),
            [Some(0), Some(1)],
            "each says its layer"
        );
        layers.pause(1, true);
        let mut on = Vec::new();
        layers.picture(None, |_, running| on.push(running));
        assert_eq!(on, [true, false]);
    }

    /// The picture a layer kept last, which it shows once asked again.
    type Kept = Mutex<u64>;

    /// A share at 10 pictures a second of a screen that gave pictures at
    /// `times`, in ms, and then stands still: what its top layer encodes,
    /// and what its lower one does, which no one watches.
    fn encoded(times: &[u64]) -> [Vec<u64>; 2] {
        let layout = Layout {
            fps: 10,
            ..layout(&[Some((1920, 1080)), P360])
        };
        let (tx, rx) = channel();
        let again = tx.clone();
        let layers = Layers::new(
            (1920, 1080),
            Codec::H264,
            &layout,
            |_| {},
            |make, _| Ok((make.size.0, Kept::default())),
            move |(width, kept)| again.send((*width, *kept.lock().unwrap())).unwrap(),
        )
        .unwrap();
        layers.pause(1, true);
        for &time in times {
            layers.picture(Some(Duration::from_millis(time)), |(width, kept), goes| {
                *kept.lock().unwrap() = time;
                if goes {
                    tx.send((*width, time)).unwrap();
                }
            });
        }
        let got: Vec<_> =
            std::iter::from_fn(|| rx.recv_timeout(Duration::from_millis(500)).ok()).collect();
        let of = |layer| (got.iter().filter(|g| g.0 == layer)).map(|g| g.1).collect();
        [of(1920), of(640)]
    }

    #[test]
    fn the_newest_picture_goes_out_once_the_screen_stands_still() {
        assert_eq!(encoded(&[0, 30, 60]), [vec![0, 60], vec![]], "held back");
        assert_eq!(
            encoded(&[0, 50, 100]),
            [vec![0, 100], vec![]],
            "out already"
        );
    }

    #[test]
    fn a_top_layer_that_does_not_start_fails_the_share() {
        let made = Layers::<u8>::new(
            (1920, 1080),
            Codec::H264,
            &layout(&[None]),
            |_| {},
            |_, _| Err(Error::System(-1)),
            |_| {},
        );
        assert!(matches!(made, Err(Error::System(-1))));
    }
}
