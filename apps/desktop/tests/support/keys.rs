//! A fake talk key listener: the reports a test sends as the platform's
//! listener would, and what the core told it and the media.

use std::path::Path;
use std::sync::{Arc, Mutex};

use howl_client::trigger::{Busy, Report, Trigger};
use howl_client::{KeySink, TalkKeys};
use howl_desktop::Config;
use howl_ui::core::Media;
use nsh_core::platform::Os;

use super::drive::{Driver, named, start_on, until};
use super::{invite, server};

/// What the core told the fake listener and the media.
#[derive(Default)]
pub struct Told {
    pub sink: Option<KeySink>,
    pub captures: Vec<Option<u64>>,
    pub asked: usize,
    pub talk: Option<Option<bool>>,
}

#[derive(Clone, Default)]
pub struct Fake(Arc<Mutex<Told>>);

impl Fake {
    /// Reports as the platform's listener does.
    pub fn report(&self, report: Report) {
        let mut told = self.0.lock().unwrap();
        (told.sink.as_mut().expect("a listener runs"))(report);
    }

    pub fn told<T>(&self, read: impl FnOnce(&Told) -> T) -> T {
        read(&self.0.lock().unwrap())
    }

    pub fn capturing(&self) -> Option<u64> {
        self.told(|t| t.captures.last().copied().flatten())
    }
}

impl TalkKeys for Fake {
    fn bind(&self, _: Option<Trigger>) {}

    fn capture(&self, request: Option<u64>) {
        self.0.lock().unwrap().captures.push(request);
    }

    fn request_access(&self) {
        self.0.lock().unwrap().asked += 1;
    }
}

impl Media for Fake {
    fn set_talk(&mut self, key: Option<bool>) {
        self.0.lock().unwrap().talk = Some(key);
    }

    fn listen(&mut self, sink: KeySink) -> Result<Box<dyn TalkKeys>, Busy> {
        self.0.lock().unwrap().sink = Some(sink);
        Ok(Box::new(self.clone()))
    }
}

/// In the room on `os`, with the listener `fake`.
pub fn in_room(os: Os, dir: &Path, fake: &Fake) -> Driver {
    let (addr, key) = server();
    let config = Config {
        media: Some(Box::new(fake.clone())),
        ..super::config(dir.to_owned(), addr, key, Some(invite(addr)))
    };
    let mut app = start_on(os, config);
    until(&mut app, "the room", |a| named(a, "离开").is_some());
    app
}
