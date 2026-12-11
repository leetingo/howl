//! The client's loop carries the voice, so it polls the media every 10 ms
//! however long an image takes to make. The test is alone in its binary,
//! so no other test loads the machine while it measures.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use howl_client::{Action, Client, Media, Update};
use image::codecs::jpeg::JpegEncoder;
use image::{Rgb, RgbImage};

/// Media that notes when the loop collects.
#[derive(Clone, Default)]
struct Polls(Arc<Mutex<Vec<Instant>>>);

impl Media for Polls {
    fn collect(&mut self, _: &mut dyn FnMut(u32, &[u8])) {
        self.0.lock().unwrap().push(Instant::now());
    }
}

/// A poll may come at most 5 ms after its 10 ms are up. Making the photo on
/// the loop's thread would hold one back 180 ms in a release build.
const MAX_GAP: Duration = Duration::from_millis(15);

/// The longest gap between ticks of a loop that does nothing else, every
/// 10 ms, until `stop`: what the machine itself holds meanwhile.
fn idle_loop(stop: Arc<AtomicBool>) -> std::thread::JoinHandle<Duration> {
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut tick = tokio::time::interval(Duration::from_millis(10));
            let (mut last, mut worst) = (Instant::now(), Duration::ZERO);
            while !stop.load(Ordering::Relaxed) {
                tick.tick().await;
                worst = worst.max(last.elapsed());
                last = Instant::now();
            }
            worst
        })
    })
}

#[test]
fn making_a_large_image_never_holds_back_a_poll_of_the_media() {
    let image = RgbImage::from_fn(6000, 6000, |x, y| Rgb([x as u8, y as u8, 128]));
    let mut photo = Vec::new();
    JpegEncoder::new_with_quality(&mut photo, 50)
        .encode_image(&image)
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let polls = Polls::default();
    let (tx, updates) = mpsc::channel::<Vec<Update>>();
    let client = Client::start(
        dir.path(),
        Box::new(polls.clone()),
        Arc::new(()),
        move |u| {
            let _ = tx.send(u);
        },
    )
    .unwrap();
    // The loop polls before the request, so the measure starts there.
    let up = Instant::now() + Duration::from_secs(10);
    while polls.0.lock().unwrap().is_empty() {
        assert!(Instant::now() < up, "the loop never polled");
        std::thread::yield_now();
    }
    let stop = Arc::new(AtomicBool::new(false));
    let idle = idle_loop(stop.clone());
    let start = Instant::now();
    client.act(Action::SetAvatar {
        server: None,
        image: Some(photo),
    });
    let has_avatar = |u: &Update| matches!(u, Update::Settings(s) if s.avatar.is_some());
    let wait = Duration::from_secs(60);
    while !updates.recv_timeout(wait).unwrap().iter().any(has_avatar) {}
    let made = start.elapsed();
    stop.store(true, Ordering::Relaxed);
    let machine = idle.join().unwrap();
    drop(client);
    let polls = polls.0.lock().unwrap().clone();
    // From the last poll before the request, so a stall that starts with
    // it counts too.
    let before = polls.iter().rposition(|at| *at < start).unwrap();
    let during = &polls[before..];
    let worst = during.windows(2).map(|w| w[1] - w[0]).max().unwrap();
    assert!(made > 10 * MAX_GAP, "made in {made:?}: too fast to tell");
    // A machine busy with other work holds back any thread now and then:
    // the loop may be late by 5 ms beyond what holds back a loop that does
    // nothing at the same time.
    let bound = MAX_GAP + machine.saturating_sub(Duration::from_millis(10));
    assert!(
        worst <= bound,
        "a poll came {worst:?} after the one before; an idle loop's worst was {machine:?}"
    );
}
