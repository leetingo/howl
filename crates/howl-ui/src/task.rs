//! The two kinds of task a view starts. `nsh_core::spawn` ties a task to
//! the owner current as it starts: the view of a press, a bar item's
//! binding, an effect's run. A press that closes its own view, or a change
//! that runs the binding or the effect again, ends such a task before its
//! await returns. howl-checks keeps `spawn` and `set_timeout` out of the
//! apps and of howl-ui, so each task names its kind here.

use std::future::Future;

use nsh_core::prelude::*;

/// Runs `task` to its end, whatever view or effect starts it: work that
/// ends in the core or in the app's own state, such as the answer to a
/// question or a system prompt, or a notice's timer.
pub fn outlive<T: 'static>(task: impl Future<Output = T> + 'static) -> Spawned<T> {
    Owner::detached().run(|| spawn(task))
}

/// Runs `task` while the current owner lives: work that writes only
/// signals of the view that starts it, which go with that view.
pub fn owned<T: 'static>(task: impl Future<Output = T> + 'static) -> Spawned<T> {
    spawn(task)
}
