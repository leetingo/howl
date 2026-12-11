//! A window share in a process with no NSApplication, as the command-line
//! client is. Alone in its own test binary, as anything else that opens a
//! window server connection first would hide the failure.
#![cfg(target_os = "macos")]

use howl_video::{Codec, Encoder, Layout, Source, sources};

#[test]
fn a_window_share_starts_in_a_process_with_no_app() {
    let sources = sources().expect("this process may record the screen");
    let window = (sources.into_iter())
        .find(|s| matches!(s.source, Source::Window(_)))
        .expect("a window on screen");
    let layout = Layout {
        fps: 60,
        bitrate: None,
        boxes: vec![None],
    };
    let encoder = Encoder::start(&window.source, Codec::H264, &layout, |_| {});
    assert!(encoder.is_ok(), "{:?}", encoder.err());
}
