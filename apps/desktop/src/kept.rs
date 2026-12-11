//! The window's own choices the app keeps across launches, each in a file
//! of its own beside the client's: the core keeps no window state.

use std::path::Path;

use nsh_core::prelude::*;

/// The chat panel's open or closed, as the user last left it, kept in
/// `dir`; closed until the user opens it once.
pub fn chat_open(dir: &Path) -> Signal<bool> {
    kept(dir, "chat-panel", ["open", "closed"], false)
}

/// 关闭窗口后继续在后台运行, on until the user turns it off.
pub fn keep_running(dir: &Path) -> Signal<bool> {
    kept(dir, "keep-running", ["on", "off"], true)
}

/// A choice kept in `dir`'s file `name` as one of `words` (on, then off),
/// `default` until the user makes one. A change that fails to save still
/// shows; the next launch shows the old one.
fn kept(dir: &Path, name: &str, [on, off]: [&'static str; 2], default: bool) -> Signal<bool> {
    let file = dir.join(name);
    let kept = std::fs::read_to_string(&file).map_or(default, |k| k.trim() == on);
    let now = signal(kept);
    // Every change after the first read saves, also one back to how it
    // started.
    let read = std::cell::Cell::new(false);
    effect(move || {
        let value = now.get();
        if read.replace(true) {
            let _ = std::fs::write(&file, if value { on } else { off });
        }
    });
    now
}
