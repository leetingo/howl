//! Changes of the device's network that the shell does not report: on
//! Windows, NSH's network stays unknown, so the system tells the client.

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
