//! Fake video device wrapper over `howl_client::harness::FakeVideo`.

use std::sync::Arc;

#[allow(unused_imports)]
pub use howl_client::harness::{FakeVideo, PICKED, Rates};

/// The app as `林舟`, joining the server at `addr` with `video`, in
/// `dir/me`.
pub fn config(
    dir: &std::path::Path,
    addr: std::net::SocketAddr,
    key: howl_client::ServerKey,
    video: &FakeVideo,
) -> howl_desktop::Config {
    howl_desktop::Config {
        video: Some(Arc::new(video.clone())),
        ..super::config(dir.join("me"), addr, key, Some(super::invite(addr)))
    }
}
