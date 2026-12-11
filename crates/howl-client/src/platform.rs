//! What differs by platform, and only that.

use std::io;
use std::net::{IpAddr, Ipv6Addr};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

/// Leaves the directory and the key in it to their owner alone: on Unix
/// the directory is 0700 and the key 0600; on Windows the directory is in
/// the user's profile, whose ACL already admits only them.
pub(crate) fn keep_private(dir: &Path, key: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let only = |mode| std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(dir, only(0o700))?;
        std::fs::set_permissions(key, only(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = (dir, key);
    Ok(())
}

/// Where the platform keeps a user's app settings, for a client of its own.
pub fn config_dir() -> PathBuf {
    let var = |name| std::env::var_os(name).map(PathBuf::from);
    if cfg!(windows) {
        return var("APPDATA").unwrap_or_default().join("Howl");
    }
    let home = var("HOME").unwrap_or_default();
    if cfg!(target_os = "macos") {
        return home.join("Library/Application Support/Howl");
    }
    var("XDG_CONFIG_HOME")
        .unwrap_or_else(|| home.join(".config"))
        .join("howl")
}

/// Scopes an IPv6 UDP socket to a specific interface index on platforms
/// whose socket options support it without privileges.
pub(crate) fn bind_v6_interface(
    socket: &socket2::Socket,
    iface: Option<NonZeroU32>,
) -> io::Result<()> {
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    {
        socket.bind_device_by_index_v6(iface)
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
    {
        let _ = (socket, iface);
        Ok(())
    }
}

/// Probes outbound IPv6 reachability on physical interface `iface` (`addr`),
/// returning the selected global address and the interface index to keep on
/// the media socket when interface binding was used.
pub(crate) fn probe_v6_iface(
    iface: NonZeroU32,
    addr: Ipv6Addr,
    probe_scoped: impl Fn(Option<NonZeroU32>) -> io::Result<Option<IpAddr>>,
) -> Option<(IpAddr, Option<NonZeroU32>)> {
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    {
        match probe_scoped(Some(iface)) {
            Ok(Some(ip)) => return Some((ip, Some(iface))),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                if let Some(ip) = probe_v6_bound_ip(addr) {
                    return Some((ip, None));
                }
            }
            _ => {}
        }
        let _ = addr;
        None
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
    {
        let _ = (iface, probe_scoped);
        probe_v6_bound_ip(addr).map(|ip| (ip, None))
    }
}

#[cfg(not(target_vendor = "apple"))]
fn probe_v6_bound_ip(addr: Ipv6Addr) -> Option<IpAddr> {
    let socket = std::net::UdpSocket::bind(std::net::SocketAddr::new(addr.into(), 0)).ok()?;
    let far: std::net::SocketAddr = (Ipv6Addr::new(0x2000, 0, 0, 0, 0, 0, 0, 1), 9).into();
    socket.connect(far).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    howl_proto::global_v6(ip).then_some(ip)
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use crate::client::{IDENTITY_FILE, identity};

    #[test]
    fn only_the_owner_may_read_the_identity() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("howl");
        let first = identity(&config).unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let key = config.join(IDENTITY_FILE);
        assert_eq!(mode(&config), 0o700);
        assert_eq!(mode(&key), 0o600);
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
        let again = identity(&config).unwrap();
        assert_eq!(again.public(), first.public(), "one identity across starts");
        assert_eq!(mode(&key), 0o600);
    }
}
