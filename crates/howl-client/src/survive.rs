//! Work that something waits for answers also when it panics. A task's
//! panic is otherwise only a line in the log, and whoever waits, waits on.

use std::future::poll_fn;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::task::Poll;

/// What `work` gives, or `None` once it panicked: the log has the panic,
/// and nothing of `work` runs on.
pub async fn survive<T>(work: impl Future<Output = T>) -> Option<T> {
    let mut work = pin!(work);
    // What `work` borrowed may be left half changed: the caller drops it.
    poll_fn(
        |cx| match catch_unwind(AssertUnwindSafe(|| work.as_mut().poll(cx))) {
            Ok(poll) => poll.map(Some),
            Err(_) => Poll::Ready(None),
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use tokio::task::yield_now;

    use super::*;

    #[tokio::test]
    async fn work_that_panics_gives_none_and_other_work_its_value() {
        let done = survive(async {
            yield_now().await;
            7
        });
        assert_eq!(done.await, Some(7));
        let dies = survive(async {
            yield_now().await;
            panic!("the test's own panic");
        });
        assert_eq!(dies.await, None::<()>);
    }
}
