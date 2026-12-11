//! Where a source's frames go: each frame, then at most one error that
//! ends them, then nothing. The encoders and the Windows capture all
//! hand them over on the system's threads.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, MutexGuard};

use crate::Error;

type Out<T> = Box<dyn FnMut(Result<T, Error>) + Send>;

pub(crate) struct Sink<T> {
    /// `None` once ended. Held through each call, so `close` returns after
    /// a call in flight.
    out: Mutex<Option<Out<T>>>,
}

impl<T> Sink<T> {
    pub(crate) fn new(out: impl FnMut(Result<T, Error>) + Send + 'static) -> Self {
        Self {
            out: Mutex::new(Some(Box::new(out))),
        }
    }

    /// A sink that panicked keeps taking frames: the panic stopped at its
    /// call, and the frames after it are whole.
    fn out(&self) -> MutexGuard<'_, Option<Out<T>>> {
        crate::lock(&self.out)
    }

    /// Whether the sink still takes frames, so a source can skip making one.
    #[allow(dead_code, reason = "only the Windows capture asks")]
    pub(crate) fn is_open(&self) -> bool {
        self.out().is_some()
    }

    pub(crate) fn send(&self, frame: T) {
        if let Some(out) = self.out().as_mut() {
            out(Ok(frame));
        }
    }

    /// Gives `error`, the last thing the sink takes. A panic there stops
    /// at the call: it must not unwind into the system's thread.
    pub(crate) fn fail(&self, error: Error) {
        let mut out = self.out();
        if let Some(mut last) = out.take() {
            let _ = catch_unwind(AssertUnwindSafe(|| last(Err(error))));
        }
    }

    /// Ends the frames with no word to the sink.
    pub(crate) fn close(&self) {
        self.out().take();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_sink_takes_frames_then_one_error_then_nothing() {
        let (tx, rx) = channel();
        let sink = Sink::new(move |r: Result<u32, Error>| {
            let _ = tx.send(r.map_err(|e| e.to_string()));
        });
        sink.send(1);
        sink.fail(Error::NoWindow);
        sink.send(2);
        sink.fail(Error::Stopped);
        let got: Vec<_> = rx.try_iter().collect();
        assert_eq!(got, [Ok(1), Err(Error::NoWindow.to_string())]);
    }

    #[test]
    fn a_closed_sink_waits_for_the_call_in_flight_and_then_takes_nothing() {
        let (entered, inside) = channel();
        let (tx, rx) = channel();
        let sink = Arc::new(Sink::new(move |r: Result<u32, Error>| {
            entered.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(50));
            let _ = tx.send(r.is_ok());
        }));
        let busy = sink.clone();
        let call = std::thread::spawn(move || busy.send(1));
        inside.recv_timeout(Duration::from_secs(5)).unwrap();
        sink.close();
        assert_eq!(rx.try_recv(), Ok(true), "close waited for the call");
        call.join().unwrap();
        sink.send(2);
        sink.fail(Error::NoWindow);
        assert!(rx.try_recv().is_err(), "nothing reaches a closed sink");
    }

    /// The system's thread that reports a stopped source calls `fail`.
    #[test]
    fn a_sink_that_panics_at_the_end_stops_there() {
        let sink = Sink::<u32>::new(|_| panic!("the sink"));
        let failed = catch_unwind(AssertUnwindSafe(|| sink.fail(Error::Stopped)));
        assert!(failed.is_ok());
    }
}
