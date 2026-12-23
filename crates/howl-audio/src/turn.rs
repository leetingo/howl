//! The right to have an audio unit, which one Duplex in the process holds
//! at a time.

use std::sync::{Condvar, Mutex, PoisonError};

use crate::lock;

/// The tests that take the Turn, run a unit, open a Duplex or set a fault
/// switch take turns, so none waits for a Turn that another test holds.
#[cfg(test)]
pub(crate) static TESTS: Mutex<()> = Mutex::new(());

/// Whether a follower holds the Turn.
static TAKEN: Mutex<bool> = Mutex::new(false);
/// Wakes followers that wait for the Turn.
static WAITING: Condvar = Condvar::new();

/// The right to have a unit, which one follower in the process holds from
/// before its unit opens until it has no unit. On a Mac, a VPIO started
/// beside another processed the mic differently in probes, even after the
/// other went, and an iPhone's microphone took up to 10 s to stop. On an
/// iPhone, when one of two units dropped, the other lost some 0.46 s of
/// audio and was built again. So a unit never starts while another runs or
/// stops, but for a Mac's VPIO that takes over from a unit on the speaker
/// alone, which reads no microphone. Windows keeps the rule too, so a
/// client sees one Duplex on every platform.
pub(crate) struct Turn(());

impl Turn {
    /// Waits for the Turn. None once `stopped` returns true: whoever makes
    /// it true calls `wake` after.
    pub(crate) fn take(stopped: impl Fn() -> bool) -> Option<Self> {
        let mut taken = lock(&TAKEN);
        loop {
            if stopped() {
                return None;
            }
            if !*taken {
                *taken = true;
                return Some(Self(()));
            }
            taken = WAITING.wait(taken).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Makes each follower that waits check whether it stopped.
    pub(crate) fn wake() {
        // Under the lock, so a follower between its check and its wait
        // still gets the wake.
        let _taken = lock(&TAKEN);
        WAITING.notify_all();
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        *lock(&TAKEN) = false;
        WAITING.notify_all();
    }
}
