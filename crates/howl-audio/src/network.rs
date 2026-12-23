//! Changes of the device's network that the shell does not report: on
//! Windows, NSH reports only the kind of the internet connection, so a new
//! address on the same kind, or a network with no internet, comes from the
//! system.

/// Watches the network until dropped.
pub struct NetworkWatch {
    #[cfg(windows)]
    _watch: win::Watch,
}

/// Calls `changed`, on a thread of the system's, each time an interface
/// comes, goes or gets a new address, until the watch drops. `None` where
/// the shell reports the network itself, or the system refused.
pub fn watch_network(changed: impl Fn() + Send + Sync + 'static) -> Option<NetworkWatch> {
    #[cfg(windows)]
    return win::Watch::start(Box::new(changed)).map(|w| NetworkWatch { _watch: w });
    #[cfg(not(windows))]
    {
        let _ = changed;
        None
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win;
