//! No screen and no meter where howl-video has no screen yet.

use std::time::Duration;

use howl_client::DeviceVideo;

pub fn list() -> Result<(), Box<dyn std::error::Error>> {
    Err("howl-video has no window capture on this platform yet".into())
}

pub fn run(
    _: bool,
    _: Option<Duration>,
    _: impl FnOnce(DeviceVideo) + Send + 'static,
) -> Result<(), Box<dyn std::error::Error>> {
    Err("howl-video has no screen on this platform yet".into())
}
