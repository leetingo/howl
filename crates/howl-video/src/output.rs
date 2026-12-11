//! What the Mac's and Windows' encoders of a share keep to: a keyframe
//! asked for that survives a lost frame, and how many failures in a row
//! end the share.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::sink::Sink;
use crate::{Codec, Error, Frame};

/// An encoder that loses this many frames in a row is broken, not busy:
/// the share ends.
pub(crate) const FAILURES: u32 = 10;

/// Where an encoder's frames go.
pub(crate) struct Output {
    pub codec: Codec,
    pub sink: Sink<Frame>,
    /// The next frame is to be a keyframe.
    pub force_key: AtomicBool,
    /// Frames the encoder failed in a row.
    failures: AtomicU32,
}

impl Output {
    pub(crate) fn new(
        codec: Codec,
        out: impl FnMut(Result<Frame, Error>) + Send + 'static,
    ) -> Self {
        Self {
            codec,
            sink: Sink::new(out),
            force_key: AtomicBool::new(false),
            failures: AtomicU32::new(0),
        }
    }

    pub(crate) fn send(&self, frame: Frame) {
        self.failures.store(0, Ordering::Relaxed);
        self.sink.send(frame);
    }

    /// Whether the next frame is to be a keyframe, which it is from now on
    /// to make.
    pub(crate) fn take_key(&self) -> bool {
        self.force_key.swap(false, Ordering::Relaxed)
    }

    /// A frame did not come out, as the encoder failed it with `status`
    /// or dropped it. A keyframe it was to be is the next frame's: the
    /// watcher waits for it.
    pub(crate) fn lost(&self, status: i32, forced: bool) {
        if forced {
            self.force_key.store(true, Ordering::Relaxed);
        }
        if status != 0 && self.failures.fetch_add(1, Ordering::Relaxed) + 1 >= FAILURES {
            self.sink.fail(Error::System(status));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    #[test]
    fn a_lost_keyframe_stays_asked_for_and_ten_failures_in_a_row_end_the_share() {
        let (tx, rx) = channel();
        let out = Output::new(Codec::H264, move |f| {
            let _ = tx.send(f);
        });
        out.lost(0, true);
        assert!(out.take_key(), "a dropped keyframe");
        assert!(!out.take_key(), "asked for once");
        for _ in 1..FAILURES {
            out.lost(-1, false);
        }
        let frame = Frame {
            codec: Codec::H264,
            keyframe: false,
            data: vec![1],
        };
        out.send(frame);
        assert!(matches!(rx.try_recv(), Ok(Ok(_))), "starts the count again");
        for _ in 1..FAILURES {
            out.lost(-1, false);
        }
        assert!(rx.try_recv().is_err(), "transient below limit");
        out.lost(-1, false);
        assert!(matches!(rx.try_recv(), Ok(Err(Error::System(-1)))));
        out.lost(-1, false);
        assert!(rx.try_recv().is_err(), "reported once");
    }
}
