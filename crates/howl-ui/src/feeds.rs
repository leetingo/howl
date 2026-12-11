//! What the core gathers only for a view on the screen: the preview of
//! this user's own share, which decodes what the share sends; 统计信息,
//! a sample a second; and the microphone's level for 激活阈值, which keeps
//! the microphone open. Each runs while at least one mounted view that
//! shows it is seen, as its app says what seen is. So a hidden or
//! minimized window, a page the user went back from, or an app in the
//! background stops it, and the user's choices stay as they were. A view
//! that moves to another place in one change does not stop it, which
//! would restart the decoder or the minute of stats.

use std::cell::Cell;
use std::rc::Rc;

use nsh_core::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feed {
    Preview,
    Stats,
    Meter,
}

impl Feed {
    const ALL: [Feed; 3] = [Feed::Preview, Feed::Stats, Feed::Meter];

    fn at(self) -> usize {
        self as usize
    }
}

/// How many seen views show each feed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Shown([u32; 3]);

impl Shown {
    fn count(&mut self, feed: Feed, on: bool) {
        let n = &mut self.0[feed.at()];
        *n = if on { *n + 1 } else { n.saturating_sub(1) };
    }

    fn any(self, feed: Feed) -> bool {
        self.0[feed.at()] > 0
    }
}

/// The views that show each feed, counted.
#[derive(Clone, Copy)]
pub(crate) struct Feeds(Signal<Shown>);

impl Feeds {
    pub(crate) fn new() -> Self {
        Self(signal(Shown::default()))
    }

    /// While the calling view is mounted, it shows `feed` whenever `seen`
    /// holds.
    pub(crate) fn shows(self, feed: Feed, seen: impl Fn() -> bool + 'static) {
        let counted = Rc::new(Cell::new(false));
        effect({
            let counted = counted.clone();
            move || {
                let on = seen();
                if counted.replace(on) != on {
                    self.0.update(|f| f.count(feed, on));
                }
            }
        });
        cleanup(move || {
            // The app's root may go first, with its signals.
            if counted.get()
                && let Some(mut f) = self.0.try_get()
            {
                f.count(feed, false);
                self.0.try_set(f);
            }
        });
    }

    /// Calls `run` to start or stop each feed as the views that show it
    /// come and go. Each feed starts off.
    pub(crate) fn follow(self, run: impl Fn(Feed, bool) + 'static) {
        let running = Cell::new([false; 3]);
        effect(move || {
            let shown = self.0.get();
            let mut runs = running.get();
            for feed in Feed::ALL {
                let on = shown.any(feed);
                if runs[feed.at()] != on {
                    runs[feed.at()] = on;
                    run(feed, on);
                }
            }
            running.set(runs);
        });
    }
}
