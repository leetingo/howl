//! Where a watched share's pictures go on macOS and Windows: on macOS a
//! window, and a meter that reads each picture's stamp; on both, a tally
//! of the stamps of what was decoded, one for each screen. The window is
//! one screen: the watch and the preview both show on it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use howl_client::{DeviceVideo, Shows};
use howl_video::{Picture, Report, Source, Stamp, Tally, sources};

/// Runs `client` with a device whose pictures show in a window, when
/// `window`, else nowhere. Every `report`, prints what the window showed,
/// or else what each screen's decoder gave. The window runs on this, the main thread,
/// and `client` on a thread of its own, until it returns and ends the
/// process. Only macOS has the window.
pub fn run(
    window: bool,
    report: Option<Duration>,
    client: impl FnOnce(DeviceVideo) + Send + 'static,
) -> Result<(), Box<dyn std::error::Error>> {
    if !window {
        // One tally and one size for each screen, so a report shows that
        // the watch and the preview decode at once.
        let decoded = Arc::new(Shows::ALL.map(|_| Mutex::new(Tally::default())));
        if let Some(every) = report {
            let read = decoded.clone();
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(every);
                    for (shows, tally) in Shows::ALL.iter().zip(read.iter()) {
                        let report = tally.lock().unwrap().take();
                        if *shows == Shows::Watch || report.shown > 0 {
                            print(name(*shows), &report);
                        }
                    }
                }
            });
        }
        let sizes = Shows::ALL.map(|_| Mutex::new((0, 0)));
        let count = move |shows: Shows, picture: Picture| {
            let at = Stamp::now(0).micros;
            let i = index(shows);
            decoded[i].lock().unwrap().shown(picture.stamp(), at);
            let now = (picture.width(), picture.height());
            if std::mem::replace(&mut *sizes[i].lock().unwrap(), now) != now {
                println!("video{}: pictures {}x{}", name(shows), now.0, now.1);
            }
        };
        client(DeviceVideo::new(count, |_| {}));
        return Ok(());
    }
    window_run(report, client)
}

#[cfg(not(target_os = "macos"))]
fn window_run(
    _: Option<Duration>,
    _: impl FnOnce(DeviceVideo) + Send + 'static,
) -> Result<(), Box<dyn std::error::Error>> {
    Err("only macOS shows a watched share in a window".into())
}

#[cfg(target_os = "macos")]
fn window_run(
    report: Option<Duration>,
    client: impl FnOnce(DeviceVideo) + Send + 'static,
) -> Result<(), Box<dyn std::error::Error>> {
    use howl_video::{Meter, run_window};

    run_window("Howl", 1280.0, 720.0, move |screen, number| {
        // A share of this window passes on the stamps it shows.
        println!("video: this window is window:{number}");
        let feed = screen.feed();
        if let Some(every) = report {
            let meter = Meter::start(&feed);
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(every);
                    print("", &meter.take());
                }
            });
        }
        let cleared = feed.clone();
        std::thread::spawn(move || {
            let video = DeviceVideo::new(
                move |_, picture| feed.show(&picture),
                move |_| cleared.clear(),
            );
            client(video);
            std::process::exit(0);
        });
    });
    Ok(())
}

/// Prints the displays and windows a share may show, as --share names
/// them, each window with its app and title.
pub fn list() -> Result<(), Box<dyn std::error::Error>> {
    for s in sources()? {
        match s.source {
            Source::Screen(number) => println!("screen:{number}"),
            Source::Window(number) => println!("window:{number} {} {}", s.app, s.title),
            Source::Camera(_) | Source::Synthetic { .. } => {}
        }
    }
    Ok(())
}

fn index(shows: Shows) -> usize {
    Shows::ALL.iter().position(|&s| s == shows).unwrap_or(0)
}

/// What a line of a screen starts with after `video`: nothing for the
/// watch, so its lines read as before.
fn name(shows: Shows) -> &'static str {
    match shows {
        Shows::Watch => "",
        Shows::Preview => " preview",
    }
}

fn print(name: &str, r: &Report) {
    println!(
        "video{name}: {:.1} s, pictures {} ({:.1} fps), skipped {}, unstamped {}, \
         from stamp ms p50 {:.1} p95 {:.1} max {:.1}",
        r.seconds,
        r.shown,
        r.fps(),
        r.skipped,
        r.unstamped,
        r.latency(0.5),
        r.latency(0.95),
        r.latency(1.0),
    );
}
