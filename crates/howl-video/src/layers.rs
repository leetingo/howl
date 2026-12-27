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

impl Make {
    /// Small enough for any encoder: one that does not start with it means
    /// that the device has none.
    pub(crate) const PROBE: Self = Self {
        size: (640, 360),
        fps: 30,
        most: 1_000_000,
    };
}

/// Where one layer's frames go, from any thread.
pub(crate) type Out = Box<dyn FnMut(Result<Frame, Error>) + Send>;

/// One layer's compressor, made with what each platform encodes with.
pub(crate) trait Compress: Sized + Send + Sync + 'static {
    /// Takes pictures of any size, scaled to fit `make`'s. Each frame goes
    /// to `out` on a thread of its own, in order.
    fn new(codec: Codec, make: Make, out: Out) -> Result<Self, Error>;

    /// Encodes the last picture, one only kept or once more.
    fn again(&self);

    /// Makes a keyframe of the last picture at once: a window that does
    /// not change gives no new picture to make it from.
    fn keyframe(&self);

    /// Encodes the next frames at `bps`, at most what it was made with. A
    /// rate it does not take leaves the one before: the share goes on, and
    /// the pacer still holds each lane to its estimate.
    fn bitrate(&self, bps: u32);
}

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

impl<C: Compress> Layers<C> {
    /// A compressor for each layer `layout` asks of a `source` picture. A
    /// lower layer whose compressor does not start is left out, with those
    /// below it, as a device may encode only so many at once; the top
    /// layer's failure is the share's.
    pub(crate) fn new(
        source: (u32, u32),
        codec: Codec,
        layout: &Layout,
        out: impl FnMut(Result<Encoded, Error>) + Send + 'static,
    ) -> Result<Arc<Self>, Error> {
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
            match C::new(codec, Make { size, fps, most }, out) {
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
                layer.compressor.again();
            }
        });
        Ok(Arc::new(Self { gate, all, sink }))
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

    /// Makes the next frame of `layer` a keyframe.
    pub(crate) fn keyframe(&self, layer: u8) {
        if let Some(c) = self.get(layer) {
            c.keyframe();
        }
    }

    pub(crate) fn bitrate(&self, layer: u8, bps: u32) {
        if let Some(c) = self.get(layer) {
            c.bitrate(bps);
        }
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
    #[cfg_attr(target_os = "android", ignore = "Android sends one layer")]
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

    /// It takes H.264 at any size, and H.265 only above 640 pixels. Each
    /// frame it makes holds one byte, the picture's number.
    struct Fake {
        make: Make,
        out: Mutex<Out>,
        kept: Mutex<u8>,
    }

    impl Compress for Fake {
        fn new(codec: Codec, make: Make, out: Out) -> Result<Self, Error> {
            if codec == Codec::H265 && make.size.0 <= 640 {
                return Err(Error::System(-1));
            }
            Ok(Self {
                make,
                out: Mutex::new(out),
                kept: Mutex::default(),
            })
        }

        fn again(&self) {
            let frame = Frame {
                codec: Codec::H264,
                keyframe: false,
                data: vec![*self.kept.lock().unwrap()],
            };
            self.out.lock().unwrap()(Ok(frame));
        }

        fn keyframe(&self) {}

        fn bitrate(&self, _: u32) {}
    }

    impl Fake {
        fn picture(&self, number: u8, goes: bool) {
            *self.kept.lock().unwrap() = number;
            if goes {
                self.again();
            }
        }
    }

    #[test]
    #[cfg_attr(target_os = "android", ignore = "Android sends one layer")]
    fn a_lower_layer_that_does_not_start_is_left_out_with_those_below() {
        let (tx, rx) = channel();
        let chosen = Layout {
            fps: 30,
            bitrate: Some(16_000_000),
            boxes: vec![None, P720, P360],
        };
        let layers = Layers::<Fake>::new((1920, 1080), Codec::H265, &chosen, move |f| {
            let _ = tx.send(f.map(|f| f.layer).ok());
        })
        .unwrap();
        let mut made = Vec::new();
        layers.picture(None, |c, on| {
            c.picture(1, on);
            made.push((c.make.size, c.make.most, on));
        });
        let p720 = ((1280, 720), 7_111_111, true);
        assert_eq!(made, [((1920, 1080), 16_000_000, true), p720]);
        let said: Vec<_> = rx.try_iter().collect();
        assert_eq!(said, [Some(0), Some(1)], "each says its layer");
        layers.pause(1, true);
        let mut on = Vec::new();
        layers.picture(None, |_, running| on.push(running));
        assert_eq!(on, [true, false]);
    }

    /// A share at 10 pictures a second of a screen that gave pictures at
    /// `times`, in ms, and then stands still: what its top layer encodes,
    /// and what its lower one does, which no one watches.
    fn encoded(times: &[u8]) -> [Vec<u8>; 2] {
        let layout = Layout {
            fps: 10,
            ..layout(&[Some((1920, 1080)), P360])
        };
        let (tx, rx) = channel();
        let layers = Layers::<Fake>::new((1920, 1080), Codec::H264, &layout, move |f| {
            let _ = tx.send(f.unwrap());
        })
        .unwrap();
        layers.pause(1, true);
        for &time in times {
            let at = Duration::from_millis(time.into());
            layers.picture(Some(at), |c, goes| c.picture(time, goes));
        }
        let got: Vec<_> =
            std::iter::from_fn(|| rx.recv_timeout(Duration::from_millis(500)).ok()).collect();
        let of = |layer| (got.iter().filter(move |g| g.layer == layer)).map(|g| g.frame.data[0]);
        [of(0).collect(), of(1).collect()]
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
        let made = Layers::<Fake>::new((640, 360), Codec::H265, &layout(&[None]), |_| {});
        assert!(matches!(made, Err(Error::System(-1))));
    }
}
