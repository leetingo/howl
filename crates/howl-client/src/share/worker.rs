//! The share's encoder runs on a thread of its own: a device takes tens
//! of milliseconds to start or stop a capture, at worst seconds, and the
//! link's task must not wait for it. So does the capture of the share's
//! sound, which lives as long as the encoder while the user shares with
//! sound. Frames and sound come back on a queue that belongs to that one
//! encoder.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc as std_mpsc};
use std::time::Instant;

use howl_audio::{Encoder, FRAME, MAX_PACKET};
use howl_proto::{Codec, MAX_LAYERS};
use tokio::sync::mpsc;

use crate::video::{Encoding, LayerFrame, Layout, Made, Video};
use crate::view::{ShareProblem, ShareSource};

/// Encoded frames of one layer waiting for the link's task: some 130 ms
/// at 60 fps. A frame that finds its layer's queue full is dropped. It
/// has its number, so the watchers see the gap and ask for a keyframe.
pub const FRAME_QUEUE: usize = 8;
/// Sound packets waiting for the link's task: 160 ms. A packet that finds
/// the queue full is dropped, and the watcher conceals its gap.
pub const SOUND_QUEUE: usize = 8;

/// What an encoder sends the link's task: as `Made` says, with each
/// frame its number, which counts in its layer.
#[derive(Debug, PartialEq, Eq)]
pub enum Item {
    Layers(usize),
    Again,
    Frame(u32, LayerFrame),
    /// One 20 ms Opus packet of the share's sound.
    Sound(u32, Vec<u8>),
}

/// What the encoder made, or the problem that ended the share.
pub type Captured = Result<Item, ShareProblem>;

enum Job {
    Start {
        source: ShareSource,
        layout: Layout,
        codec: Codec,
        queue: Queue,
        sound: bool,
    },
    /// The share's sound on or off, for the encoder that runs.
    Sound(bool),
    Keyframe(u8),
    Bitrate(u8, u32),
    Pause(u8, bool),
    Stop,
}

/// Runs one encoder at a time, in the order asked. It ends, stopping its
/// encoder, when dropped.
pub struct Worker {
    jobs: std_mpsc::Sender<Job>,
}

impl Worker {
    pub fn spawn(video: Arc<dyn Video>) -> Self {
        let (jobs, rx) = std_mpsc::channel::<Job>();
        // A worker that did not spawn drops `rx`; `start` then ends each
        // share it is given.
        let _ = std::thread::Builder::new()
            .name("howl-media".into())
            .spawn(move || {
                // The encoder, the capture of its sound, held for its
                // drop, and what the encoder shows and sends to.
                let mut encoding: Option<Box<dyn Encoding>> = None;
                let mut _hearing: Option<Box<dyn Send>> = None;
                let mut running: Option<(ShareSource, Queue)> = None;
                let hear = |(source, queue): &(ShareSource, Queue)| {
                    let mut ear = Ear::new(queue.clone())?;
                    video.hear(source, Box::new(move |pcm: &[f32]| ear.hear(pcm)))
                };
                for job in rx {
                    match job {
                        Job::Start {
                            source,
                            layout,
                            codec,
                            queue,
                            sound,
                        } => {
                            // The old ones stop first, as a device may
                            // capture one source at a time.
                            (_hearing, encoding, running) = (None, None, None);
                            let out = queue.clone();
                            let out = Box::new(move |f| match f {
                                Ok(Made::Frame(frame)) => out.frame(frame),
                                Ok(Made::Layers(n)) => out.send(Item::Layers(n)),
                                Ok(Made::Again) => out.send(Item::Again),
                                Err(problem) => out.end(problem),
                            });
                            match video.share(&source, &layout, codec, out) {
                                Ok(started) => {
                                    encoding = Some(started);
                                    let now = (source, queue);
                                    _hearing = sound.then(|| hear(&now)).flatten();
                                    running = Some(now);
                                }
                                Err(problem) => queue.end(problem),
                            }
                        }
                        Job::Sound(on) => {
                            // Stopped before another starts, as above.
                            _hearing = None;
                            _hearing = running.as_ref().filter(|_| on).and_then(hear);
                        }
                        Job::Keyframe(layer) => {
                            if let Some(encoding) = &encoding {
                                encoding.keyframe(layer);
                            }
                        }
                        Job::Bitrate(layer, bps) => {
                            if let Some(encoding) = &encoding {
                                encoding.bitrate(layer, bps);
                            }
                        }
                        Job::Pause(layer, paused) => {
                            if let Some(encoding) = &encoding {
                                encoding.pause(layer, paused);
                            }
                        }
                        Job::Stop => (_hearing, encoding, running) = (None, None, None),
                    }
                }
            });
        Self { jobs }
    }

    /// Starts an encoder whose frames go to `queue`, in place of any, and
    /// with `sound`, the capture of the share's sound.
    pub fn start(
        &self,
        source: ShareSource,
        layout: Layout,
        codec: Codec,
        queue: Queue,
        sound: bool,
    ) {
        let job = Job::Start {
            source,
            layout,
            codec,
            queue,
            sound,
        };
        if let Err(std_mpsc::SendError(Job::Start { queue, .. })) = self.jobs.send(job) {
            queue.end(ShareProblem::Failed);
        }
    }

    pub fn sound(&self, on: bool) {
        let _ = self.jobs.send(Job::Sound(on));
    }

    pub fn keyframe(&self, layer: u8) {
        let _ = self.jobs.send(Job::Keyframe(layer));
    }

    pub fn bitrate(&self, layer: u8, bps: u32) {
        let _ = self.jobs.send(Job::Bitrate(layer, bps));
    }

    pub fn pause(&self, layer: u8, paused: bool) {
        let _ = self.jobs.send(Job::Pause(layer, paused));
    }

    pub fn stop(&self) {
        let _ = self.jobs.send(Job::Stop);
    }
}

/// How a share numbers each layer's frames and its sound. Every encoder
/// of the share counts on from where the last one stopped.
#[derive(Clone)]
pub struct Numbers {
    frames: Arc<[AtomicU32; MAX_LAYERS]>,
    sound: Arc<SoundClock>,
}

impl Default for Numbers {
    fn default() -> Self {
        Self {
            frames: Arc::default(),
            sound: Arc::new(SoundClock {
                since: Instant::now(),
                next: AtomicU32::new(0),
            }),
        }
    }
}

/// Numbers the sound in 20 ms of time since the plane began, so a watcher
/// plays a capture's first packet at its time after the silence before
/// it, and never numbers back.
struct SoundClock {
    since: Instant,
    /// After the last packet any capture made.
    next: AtomicU32,
}

impl SoundClock {
    fn first(&self) -> u32 {
        let now = (self.since.elapsed().as_millis() / 20) as u32;
        now.max(self.next.load(Ordering::Relaxed))
    }
}

/// One encoder's way to the link's task.
#[derive(Clone)]
pub struct Queue {
    tx: mpsc::UnboundedSender<Captured>,
    /// By layer.
    frames: Arc<[AtomicUsize; MAX_LAYERS]>,
    sounds: Arc<AtomicUsize>,
    numbers: Numbers,
}

/// The link's end of one encoder's queue. Dropped, it discards what that
/// encoder sends later.
pub struct Frames {
    rx: mpsc::UnboundedReceiver<Captured>,
    frames: Arc<[AtomicUsize; MAX_LAYERS]>,
    sounds: Arc<AtomicUsize>,
}

/// A queue whose frames and sound take their numbers from `numbers`.
pub fn queue(numbers: &Numbers) -> (Queue, Frames) {
    let (tx, rx) = mpsc::unbounded_channel();
    let frames = Arc::<[AtomicUsize; MAX_LAYERS]>::default();
    let sounds = Arc::<AtomicUsize>::default();
    let queue = Queue {
        tx,
        frames: Arc::clone(&frames),
        sounds: Arc::clone(&sounds),
        numbers: numbers.clone(),
    };
    (queue, Frames { rx, frames, sounds })
}

/// Counts one more into a queue part that holds at most `most`; `false`,
/// counting nothing, when it is full.
fn room(waiting: &AtomicUsize, most: usize) -> bool {
    if waiting.fetch_add(1, Ordering::Relaxed) >= most {
        waiting.fetch_sub(1, Ordering::Relaxed);
        return false;
    }
    true
}

impl Queue {
    fn frame(&self, frame: LayerFrame) {
        let layer = usize::from(frame.layer);
        let (Some(numbers), Some(waiting)) =
            (self.numbers.frames.get(layer), self.frames.get(layer))
        else {
            return;
        };
        // Numbered before it may be dropped, so the gap shows.
        let number = numbers.fetch_add(1, Ordering::Relaxed);
        if room(waiting, FRAME_QUEUE) {
            let _ = self.tx.send(Ok(Item::Frame(number, frame)));
        }
    }

    fn sound(&self, number: u32, packet: Vec<u8>) {
        let next = number.wrapping_add(1);
        self.numbers.sound.next.fetch_max(next, Ordering::Relaxed);
        if room(&self.sounds, SOUND_QUEUE) {
            let _ = self.tx.send(Ok(Item::Sound(number, packet)));
        }
    }

    /// Always queued: it changes what the frames after it are.
    fn send(&self, item: Item) {
        let _ = self.tx.send(Ok(item));
    }

    /// Always queued: it ends the share.
    fn end(&self, problem: ShareProblem) {
        let _ = self.tx.send(Err(problem));
    }
}

impl Frames {
    /// The next item. An encoder sends only while the link holds its
    /// `Frames`, so senders gone with no end mean the worker died.
    pub async fn next(&mut self) -> Captured {
        let item = self.rx.recv().await.unwrap_or(Err(ShareProblem::Failed));
        let waiting = match &item {
            Ok(Item::Frame(_, f)) => self.frames.get(usize::from(f.layer)),
            Ok(Item::Sound(..)) => Some(&*self.sounds),
            Ok(Item::Layers(_) | Item::Again) | Err(_) => None,
        };
        if let Some(waiting) = waiting {
            waiting.fetch_sub(1, Ordering::Relaxed);
        }
        item
    }
}

/// Makes 20 ms Opus packets of what a capture of the share's sound hears,
/// on the capture's thread.
struct Ear {
    encoder: Encoder,
    /// One stereo frame, interleaved.
    pcm: Vec<f32>,
    filled: usize,
    next: u32,
    queue: Queue,
}

impl Ear {
    fn new(queue: Queue) -> Option<Self> {
        Some(Self {
            encoder: Encoder::share().ok()?,
            pcm: vec![0.0; 2 * FRAME],
            filled: 0,
            next: queue.numbers.sound.first(),
            queue,
        })
    }

    fn hear(&mut self, samples: &[f32]) {
        for &sample in samples {
            // libopus mutes a whole frame for one non-finite sample.
            self.pcm[self.filled] = if sample.is_finite() { sample } else { 0.0 };
            self.filled += 1;
            if self.filled == self.pcm.len() {
                self.filled = 0;
                let mut packet = [0; MAX_PACKET];
                if let Ok(len) = self.encoder.encode(&self.pcm, &mut packet) {
                    self.queue.sound(self.next, packet[..len].to_vec());
                }
                self.next = self.next.wrapping_add(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::timeout;

    use super::*;
    use crate::video::Captured as Out;

    fn frame(n: u8) -> LayerFrame {
        layered(0, n)
    }

    fn layered(layer: u8, n: u8) -> LayerFrame {
        LayerFrame {
            layer,
            size: (2, 2),
            frame: crate::video::VideoFrame {
                codec: Codec::H264,
                keyframe: false,
                data: vec![n],
            },
        }
    }

    fn number(item: Captured) -> u32 {
        match item {
            Ok(Item::Frame(n, _) | Item::Sound(n, _)) => n,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_frame_the_full_queue_drops_still_takes_its_number() {
        let (queue, mut frames) = queue(&Numbers::default());
        for n in 0..10 {
            queue.frame(frame(n));
        }
        let mut next = async || {
            let next = timeout(Duration::from_secs(1), frames.next());
            next.await.expect("a frame waits")
        };
        let mut got = Vec::new();
        for _ in 0..8 {
            got.push(number(next().await));
        }
        assert_eq!(got, (0..8).collect::<Vec<_>>(), "eight wait, two drop");
        queue.frame(frame(10));
        assert_eq!(number(next().await), 10, "after the gap");
        queue.frame(layered(2, 0));
        assert_eq!(number(next().await), 0, "each layer counts its own");
        queue.end(ShareProblem::NoWindow);
        assert_eq!(next().await, Err(ShareProblem::NoWindow));
    }

    #[tokio::test]
    async fn sound_waits_apart_from_frames_and_counts_on_across_captures() {
        let (queue, mut frames) = queue(&Numbers::default());
        for n in 0..FRAME_QUEUE as u8 {
            queue.frame(frame(n));
        }
        let mut ear = Ear::new(queue.clone()).unwrap();
        // Three frames and a half, in chunks that end mid frame.
        let heard = vec![0.1; 7 * FRAME];
        for chunk in heard.chunks(334) {
            ear.hear(chunk);
        }
        let mut sounds = Vec::new();
        while let Ok(item) = timeout(Duration::from_millis(50), frames.next()).await {
            if let Ok(Item::Sound(n, packet)) = item {
                assert!(!packet.is_empty());
                sounds.push(n);
            }
        }
        assert_eq!(sounds, [0, 1, 2], "a full frame queue drops no sound");
        drop(ear);
        let mut again = Ear::new(queue).unwrap();
        again.hear(&[0.1; 2 * FRAME]);
        let next = timeout(Duration::from_secs(1), frames.next())
            .await
            .unwrap();
        assert_eq!(number(next), 3, "the next capture goes on, not back");
    }

    /// A device that panics as it starts a share.
    struct Panics;

    impl Video for Panics {
        fn share(
            &self,
            _: &ShareSource,
            _: &Layout,
            _: Codec,
            _: Out,
        ) -> Result<Box<dyn Encoding>, ShareProblem> {
            panic!("the device")
        }
    }

    #[tokio::test]
    async fn a_worker_that_dies_ends_the_share() {
        let worker = Worker::spawn(Arc::new(Panics));
        let (queue, mut frames) = queue(&Numbers::default());
        let layout = Layout {
            fps: 60,
            bitrate: None,
            boxes: vec![None],
        };
        worker.start(ShareSource::Window(7), layout, Codec::H264, queue, true);
        let end = timeout(Duration::from_secs(5), frames.next()).await;
        assert_eq!(end.expect("an end"), Err(ShareProblem::Failed));
    }
}
