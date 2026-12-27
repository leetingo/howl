//! Signed release manifest (`latest.json`), Ed25519 signature verification,
//! and verified HTTPS/archive helpers shared across clients and the server.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

use data_encoding::{HEXLOWER, HEXLOWER_PERMISSIVE};
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::rev::Version;

/// Public repository hosting Howl releases.
pub const REPO: &str = "leetingo/howl";
/// Canonical signed manifest URL for the latest release.
pub const MANIFEST_URL: &str =
    "https://github.com/leetingo/howl/releases/latest/download/latest.json";
/// The page of the newest release, where a user downloads it themselves.
pub const RELEASES_URL: &str = "https://github.com/leetingo/howl/releases/latest";
/// Hex-encoded 32-byte Ed25519 public key verifying `latest.json` signatures.
pub const UPDATE_PUBLIC_KEY_HEX: &str =
    "f7c5c2fae7a0af1d384cc3354b44fdb2b0d06c8c2e68ce3032d554f5a219844c";

/// Maximum accepted size of `latest.json` (64 KiB).
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// Maximum accepted size of a release artifact (256 MiB).
pub const MAX_PACKAGE_BYTES: u64 = 256 * 1024 * 1024;

/// A distributable platform target in `latest.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UpdateTarget {
    WindowsX64,
    MacosArm64,
    AndroidArm64,
    IosArm64,
    ServerLinuxX86_64,
    ServerLinuxAarch64,
}

impl UpdateTarget {
    pub const ALL: [Self; 6] = [
        Self::WindowsX64,
        Self::MacosArm64,
        Self::AndroidArm64,
        Self::IosArm64,
        Self::ServerLinuxX86_64,
        Self::ServerLinuxAarch64,
    ];

    /// Target key in `Manifest::assets`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WindowsX64 => "windows-x64",
            Self::MacosArm64 => "macos-arm64",
            Self::AndroidArm64 => "android-arm64",
            Self::IosArm64 => "ios-arm64",
            Self::ServerLinuxX86_64 => "server-linux-x86_64",
            Self::ServerLinuxAarch64 => "server-linux-aarch64",
        }
    }

    /// Release file basename produced by `scripts/package.sh` for `version`.
    pub fn asset_name(self, version: &str) -> String {
        match self {
            Self::WindowsX64 => format!("Howl-{version}-windows-x64-setup.exe"),
            Self::MacosArm64 => format!("Howl-{version}.dmg"),
            Self::AndroidArm64 => format!("Howl-{version}.apk"),
            Self::IosArm64 => format!("Howl-{version}.ipa"),
            Self::ServerLinuxX86_64 => format!("howl-server-{version}-linux-x86_64.tar.gz"),
            Self::ServerLinuxAarch64 => format!("howl-server-{version}-linux-aarch64.tar.gz"),
        }
    }
}

/// One downloadable release artifact entry inside [`Manifest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

/// Signed release metadata stored in `latest.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: String,
    pub notes_url: String,
    pub assets: BTreeMap<String, Asset>,
    pub signature: String,
}

/// A verified update newer than the running version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub version: Version,
    pub notes_url: String,
    pub asset: Asset,
}

/// Failure during update check, verification, download, or extraction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateError {
    Network(String),
    HttpStatus(u16),
    TooLarge,
    InvalidManifest(String),
    InvalidSignature,
    ChecksumMismatch,
    MissingAsset,
    Io(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(msg) => write!(f, "network error: {msg}"),
            Self::HttpStatus(code) => write!(f, "unexpected HTTP status {code}"),
            Self::TooLarge => write!(f, "release response exceeds size limit"),
            Self::InvalidManifest(msg) => write!(f, "invalid update manifest: {msg}"),
            Self::InvalidSignature => write!(f, "update manifest signature verification failed"),
            Self::ChecksumMismatch => write!(f, "downloaded file SHA-256 verification failed"),
            Self::MissingAsset => write!(f, "no update package published for this platform"),
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

impl std::error::Error for UpdateError {}

impl From<io::Error> for UpdateError {
    fn from(err: io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// Returns the embedded 32-byte release verification public key.
pub fn update_public_key() -> [u8; 32] {
    parse_hex_32(UPDATE_PUBLIC_KEY_HEX).expect("UPDATE_PUBLIC_KEY_HEX holds 32 hex bytes")
}

/// Parses 64 hex chars (case-insensitive) into 32 bytes.
pub fn parse_hex_32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    HEXLOWER_PERMISSIVE
        .decode(text.as_bytes())
        .ok()?
        .try_into()
        .ok()
}

/// The Ed25519 key pair of a 32-byte RFC 8032 private seed.
fn key_pair(seed: &[u8; 32]) -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(seed).expect("a seed is 32 bytes")
}

/// The Ed25519 public key of a 32-byte RFC 8032 private seed.
pub fn ed25519_public_key(seed: &[u8; 32]) -> [u8; 32] {
    let public = *key_pair(seed).public_key();
    public
        .as_ref()
        .try_into()
        .expect("a public key is 32 bytes")
}

/// Validates an update URL: `https://` everywhere, or local `http://127.0.0.1` /
/// `http://localhost` when `allow_local_http` is set for tests.
pub fn is_valid_update_url(url: &str, allow_local_http: bool) -> bool {
    if url.is_empty() || url.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return false;
    }
    if url.starts_with("https://") {
        return url.len() > "https://".len();
    }
    allow_local_http && url.starts_with("http://") && is_loopback_url(url)
}

/// Whether `url` points to localhost / loopback (`http` or `https`).
pub fn is_loopback_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    host == "127.0.0.1" || host == "::1" || host.eq_ignore_ascii_case("localhost")
}

fn valid_asset_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', '\0'])
        && !name.bytes().any(|b| b < 0x20 || b == 0x7f)
}

fn valid_field(text: &str) -> bool {
    !text.contains(['\r', '\n', '\t', '\0'])
}

impl Manifest {
    /// Produces the canonical byte representation covered by [`Manifest::signature`].
    pub fn signing_bytes(&self, allow_local_http: bool) -> Result<Vec<u8>, UpdateError> {
        if Version::parse(&self.version).is_none() {
            return Err(UpdateError::InvalidManifest(format!(
                "invalid version {:?}",
                self.version
            )));
        }
        if !valid_field(&self.notes_url) || !is_valid_update_url(&self.notes_url, allow_local_http)
        {
            return Err(UpdateError::InvalidManifest(format!(
                "invalid notes_url {:?}",
                self.notes_url
            )));
        }
        let mut out = Vec::new();
        writeln!(out, "howl-update-v1").ok();
        writeln!(out, "version={}", self.version).ok();
        writeln!(out, "notes_url={}", self.notes_url).ok();
        for (target, asset) in &self.assets {
            if !valid_field(target) || target.is_empty() {
                return Err(UpdateError::InvalidManifest(format!(
                    "invalid asset target {target:?}"
                )));
            }
            if !valid_asset_name(&asset.name) {
                return Err(UpdateError::InvalidManifest(format!(
                    "invalid asset name {:?}",
                    asset.name
                )));
            }
            if !valid_field(&asset.url) || !is_valid_update_url(&asset.url, allow_local_http) {
                return Err(UpdateError::InvalidManifest(format!(
                    "invalid asset url {:?}",
                    asset.url
                )));
            }
            if parse_hex_32(&asset.sha256).is_none()
                || asset.sha256.bytes().any(|b| b.is_ascii_uppercase())
            {
                return Err(UpdateError::InvalidManifest(format!(
                    "invalid sha256 for {target}"
                )));
            }
            if asset.size == 0 || asset.size > MAX_PACKAGE_BYTES {
                return Err(UpdateError::InvalidManifest(format!(
                    "invalid size {} for {target}",
                    asset.size
                )));
            }
            writeln!(
                out,
                "asset={}\t{}\t{}\t{}\t{}",
                target, asset.name, asset.size, asset.sha256, asset.url
            )
            .ok();
        }
        Ok(out)
    }

    /// Signs the canonical manifest representation using `seed`.
    pub fn sign(&mut self, seed: &[u8; 32], allow_local_http: bool) -> Result<(), UpdateError> {
        let msg = self.signing_bytes(allow_local_http)?;
        self.signature = HEXLOWER.encode(key_pair(seed).sign(&msg).as_ref());
        Ok(())
    }

    /// Parses JSON bytes and verifies its Ed25519 signature against `pubkey`.
    pub fn parse_and_verify(
        bytes: &[u8],
        pubkey: &[u8; 32],
        allow_local_http: bool,
    ) -> Result<Self, UpdateError> {
        let manifest: Self = serde_json::from_slice(bytes)
            .map_err(|e| UpdateError::InvalidManifest(e.to_string()))?;
        let msg = manifest.signing_bytes(allow_local_http)?;
        let sig = HEXLOWER_PERMISSIVE
            .decode(manifest.signature.as_bytes())
            .map_err(|_| UpdateError::InvalidSignature)?;
        UnparsedPublicKey::new(&ED25519, pubkey)
            .verify(&msg, &sig)
            .map_err(|_| UpdateError::InvalidSignature)?;
        Ok(manifest)
    }

    /// Returns `Some(AvailableUpdate)` when this manifest advertises a newer
    /// version for `target`, or `None` when `current` is already up to date.
    pub fn available_for(
        &self,
        current: Version,
        target: UpdateTarget,
    ) -> Result<Option<AvailableUpdate>, UpdateError> {
        let version = Version::parse(&self.version).ok_or_else(|| {
            UpdateError::InvalidManifest(format!("invalid version {:?}", self.version))
        })?;
        if version <= current {
            return Ok(None);
        }
        let asset = self
            .assets
            .get(target.as_str())
            .cloned()
            .ok_or(UpdateError::MissingAsset)?;
        Ok(Some(AvailableUpdate {
            version,
            notes_url: self.notes_url.clone(),
            asset,
        }))
    }
}

/// Computes the SHA-256 of the file at `path`.
pub fn sha256_file(path: &Path) -> io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

/// Builds a signed `latest.json` byte vector for a single artifact under
/// `base_url` (used by integration tests), returning `(manifest_json, public_key)`.
pub fn signed_manifest_bytes(
    seed: &[u8; 32],
    version: &str,
    target: UpdateTarget,
    base_url: &str,
    payload: &[u8],
    allow_local_http: bool,
) -> (Vec<u8>, [u8; 32]) {
    let base = base_url.trim_end_matches('/');
    let name = target.asset_name(version);
    let url = format!("{base}/{name}");
    let notes_url = format!("{base}/notes");
    let digest: [u8; 32] = Sha256::digest(payload).into();
    let mut assets = BTreeMap::new();
    assets.insert(
        target.as_str().to_owned(),
        Asset {
            name,
            url,
            sha256: HEXLOWER.encode(&digest),
            size: payload.len() as u64,
        },
    );
    let mut manifest = Manifest {
        version: version.to_owned(),
        notes_url,
        assets,
        signature: String::new(),
    };
    manifest
        .sign(seed, allow_local_http)
        .expect("valid test manifest");
    let json = serde_json::to_vec(&manifest).expect("manifest serializes");
    (json, ed25519_public_key(seed))
}

#[cfg(feature = "update-http")]
mod http {
    use std::fs::{self, File};
    use std::io::{Read, Write};
    use std::path::Path;
    use std::time::{Duration, Instant};

    use sha2::{Digest, Sha256};

    use super::{
        MAX_MANIFEST_BYTES, MAX_PACKAGE_BYTES, Manifest, UpdateError, is_loopback_url,
        is_valid_update_url, parse_hex_32,
    };

    const MAX_REDIRECTS: usize = 10;

    /// `silence` ends a body that stops coming. Only `global` limits the
    /// whole time: a slow link that still delivers takes as long as it needs.
    fn make_agent(
        url: &str,
        proxy: Option<&str>,
        connect: Duration,
        recv_resp: Duration,
        silence: Duration,
        global: Option<Duration>,
    ) -> Result<ureq::Agent, UpdateError> {
        let mut cfg = ureq::Agent::config_builder()
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::WebPki)
                    .build(),
            )
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .timeout_connect(Some(connect))
            .timeout_recv_response(Some(recv_resp))
            .timeout_per_read(Some(silence));
        if let Some(d) = global {
            cfg = cfg.timeout_global(Some(d));
        }
        if is_loopback_url(url) {
            cfg = cfg.proxy(None);
        } else if let Some(p) = proxy {
            let p = ureq::Proxy::new(p)
                .map_err(|e| UpdateError::Network(format!("invalid proxy {p:?}: {e}")))?;
            cfg = cfg.proxy(Some(p));
        }
        Ok(cfg.build().into())
    }

    fn resolve_redirect(current: &str, location: &str) -> Option<String> {
        if location.starts_with("https://") || location.starts_with("http://") {
            return Some(location.to_owned());
        }
        if location.starts_with("//") {
            let scheme = current.split("://").next()?;
            return Some(format!("{scheme}:{location}"));
        }
        if location.starts_with('/') {
            let (scheme, rest) = current.split_once("://")?;
            let authority = rest.split(['/', '?', '#']).next()?;
            return Some(format!("{scheme}://{authority}{location}"));
        }
        None
    }

    fn get_following(
        initial_url: &str,
        proxy: Option<&str>,
        allow_local_http: bool,
        connect: Duration,
        recv_resp: Duration,
        silence: Duration,
        global: Option<Duration>,
    ) -> Result<ureq::http::Response<ureq::Body>, UpdateError> {
        let mut url = initial_url.to_owned();
        for _ in 0..=MAX_REDIRECTS {
            if !is_valid_update_url(&url, allow_local_http) {
                return Err(UpdateError::Network(format!(
                    "disallowed update URL: {url}"
                )));
            }
            let agent = make_agent(&url, proxy, connect, recv_resp, silence, global)?;
            let resp = agent
                .get(&url)
                .header("User-Agent", concat!("Howl/", env!("CARGO_PKG_VERSION")))
                .call()
                .map_err(|e| UpdateError::Network(e.to_string()))?;
            let code = resp.status().as_u16();
            if matches!(code, 301 | 302 | 303 | 307 | 308) {
                let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) else {
                    return Err(UpdateError::HttpStatus(code));
                };
                let next = resolve_redirect(&url, loc)
                    .ok_or_else(|| UpdateError::Network(format!("bad redirect {loc:?}")))?;
                url = next;
                continue;
            }
            if code != 200 {
                return Err(UpdateError::HttpStatus(code));
            }
            return Ok(resp);
        }
        Err(UpdateError::Network("too many redirects".to_owned()))
    }

    /// Downloads and verifies `latest.json` from `url`.
    pub fn fetch_manifest(
        url: &str,
        pubkey: &[u8; 32],
        proxy: Option<&str>,
        allow_local_http: bool,
    ) -> Result<Manifest, UpdateError> {
        let mut resp = get_following(
            url,
            proxy,
            allow_local_http,
            Duration::from_secs(10),
            Duration::from_secs(15),
            Duration::from_secs(15),
            Some(Duration::from_secs(20)),
        )?;
        let mut reader = resp
            .body_mut()
            .as_reader()
            .take((MAX_MANIFEST_BYTES + 1) as u64);
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .map_err(|e| UpdateError::Network(e.to_string()))?;
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(UpdateError::TooLarge);
        }
        Manifest::parse_and_verify(&bytes, pubkey, allow_local_http)
    }

    /// Streams an artifact from `url` to `dest`, reporting progress and verifying
    /// `expected_sha256` before committing `dest`.
    pub fn download_verified(
        url: &str,
        dest: &Path,
        expected_sha256: &str,
        expected_size: u64,
        proxy: Option<&str>,
        allow_local_http: bool,
        on_progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), UpdateError> {
        let want_hash = parse_hex_32(expected_sha256).ok_or_else(|| {
            UpdateError::InvalidManifest(format!("invalid sha256 {expected_sha256:?}"))
        })?;
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let mut part_name = dest
            .file_name()
            .ok_or_else(|| UpdateError::Io("missing destination file name".to_owned()))?
            .to_os_string();
        part_name.push(".part");
        let part = dest.with_file_name(part_name);
        let _ = fs::remove_file(&part);

        let result = (|| -> Result<(), UpdateError> {
            let mut resp = get_following(
                url,
                proxy,
                allow_local_http,
                Duration::from_secs(15),
                Duration::from_secs(20),
                Duration::from_secs(30),
                None,
            )?;
            let total = resp.body().content_length().unwrap_or(expected_size);
            if total > MAX_PACKAGE_BYTES {
                return Err(UpdateError::TooLarge);
            }
            let mut file = File::create(&part)?;
            let mut reader = resp.body_mut().as_reader();
            let mut hasher = Sha256::new();
            let mut buf = [0u8; 32 * 1024];
            let mut received = 0u64;
            let mut last_tick = Instant::now();
            on_progress(0, total);
            loop {
                let n = reader
                    .read(&mut buf)
                    .map_err(|e| UpdateError::Network(e.to_string()))?;
                if n == 0 {
                    break;
                }
                received = received
                    .checked_add(n as u64)
                    .ok_or(UpdateError::TooLarge)?;
                if received > MAX_PACKAGE_BYTES {
                    return Err(UpdateError::TooLarge);
                }
                file.write_all(&buf[..n])?;
                hasher.update(&buf[..n]);
                if last_tick.elapsed() >= Duration::from_millis(100) {
                    on_progress(received, total);
                    last_tick = Instant::now();
                }
            }
            file.flush()?;
            drop(file);
            on_progress(received, total);
            if received != expected_size {
                return Err(UpdateError::ChecksumMismatch);
            }
            let actual: [u8; 32] = hasher.finalize().into();
            if actual != want_hash {
                return Err(UpdateError::ChecksumMismatch);
            }
            fs::rename(&part, dest)?;
            Ok(())
        })();

        if result.is_err() {
            let _ = fs::remove_file(&part);
        }
        result
    }

    #[cfg(test)]
    mod tests {
        use std::io;
        use std::net::{TcpListener, TcpStream};
        use std::sync::mpsc;
        use std::thread;

        use super::*;

        const SILENCE: Duration = Duration::from_secs(1);

        /// Reads the 8 bytes that `send` writes on a loopback connection.
        fn body(send: impl FnOnce(&mut TcpStream) + Send + 'static) -> io::Result<Vec<u8>> {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/howl", listener.local_addr().unwrap());
            thread::spawn(move || {
                let mut stream = listener.accept().unwrap().0;
                let _ = stream.read(&mut [0; 4096]);
                let head = "HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\n";
                stream.write_all(head.as_bytes()).unwrap();
                send(&mut stream);
            });
            let wait = Duration::from_secs(30);
            let mut got = get_following(&url, None, true, wait, wait, SILENCE, None).unwrap();
            let mut bytes = Vec::new();
            got.body_mut().as_reader().read_to_end(&mut bytes)?;
            Ok(bytes)
        }

        #[test]
        fn a_download_may_take_long_but_not_stop() {
            let slow = body(|stream| {
                for n in 0..8 {
                    thread::sleep(SILENCE / 5);
                    stream.write_all(&[n]).unwrap();
                }
            });
            assert_eq!(slow.unwrap(), [0, 1, 2, 3, 4, 5, 6, 7]);

            let (done, wait) = mpsc::channel::<()>();
            let stopped = body(move |stream| {
                stream.write_all(&[0; 7]).unwrap();
                let _ = wait.recv();
            });
            assert!(stopped.is_err(), "the other end still holds the link");
            drop(done);
        }
    }
}

#[cfg(feature = "update-http")]
pub use http::{download_verified, fetch_manifest};

#[cfg(feature = "update-tar")]
mod archive {
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::path::Path;

    use flate2::Compression;
    use flate2::read::GzDecoder;
    use flate2::write::GzEncoder;

    use super::UpdateError;

    /// Builds a `.tar.gz` byte vector holding one regular file `entry_name`
    /// with `payload` (for archive extraction and self-update tests).
    pub fn pack_tar_gz_bytes(entry_name: &str, payload: &[u8]) -> Vec<u8> {
        let mut header = [0u8; 512];
        let name = entry_name.as_bytes();
        assert!(name.len() <= 100);
        header[..name.len()].copy_from_slice(name);
        header[100..108].copy_from_slice(b"0000755\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size_oct = format!("{:011o}\0", payload.len());
        header[124..136].copy_from_slice(size_oct.as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        let sum_oct = format!("{sum:06o}\0 ");
        header[148..156].copy_from_slice(sum_oct.as_bytes());

        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(&header).unwrap();
        gz.write_all(payload).unwrap();
        let pad = (512 - (payload.len() % 512)) % 512;
        if pad > 0 {
            gz.write_all(&vec![0u8; pad]).unwrap();
        }
        gz.write_all(&[0u8; 1024]).unwrap();
        gz.finish().unwrap()
    }

    /// Extracts the regular file whose basename matches `entry_basename` from a
    /// `.tar.gz` archive into `out_file`, returning its byte size.
    pub fn extract_tar_gz_file(
        archive: &Path,
        entry_basename: &str,
        out_file: &mut File,
    ) -> Result<u64, UpdateError> {
        let file = File::open(archive)?;
        let mut gz = GzDecoder::new(file);
        let mut header = [0u8; 512];
        let mut pax_path: Option<String> = None;

        loop {
            if !read_exact_or_eof(&mut gz, &mut header)? {
                break;
            }
            if header.iter().all(|&b| b == 0) {
                break;
            }
            if !valid_tar_checksum(&header) {
                return Err(UpdateError::InvalidManifest(
                    "invalid tar header checksum".to_owned(),
                ));
            }
            let raw_name = c_string(&header[..100]);
            let prefix = c_string(&header[345..500]);
            let size = parse_tar_octal(&header[124..136])
                .ok_or_else(|| UpdateError::InvalidManifest("invalid tar size".to_owned()))?;
            let kind = header[156];
            let full_name = if let Some(p) = pax_path.take() {
                p
            } else if prefix.is_empty() {
                raw_name
            } else {
                format!("{prefix}/{raw_name}")
            };

            let pad = (512 - (size % 512)) % 512;
            match kind {
                // A GNU long name, which names the next entry. A PAX header is skipped.
                b'L' if size <= 4096 => {
                    let mut buf = vec![0u8; size as usize];
                    gz.read_exact(&mut buf)?;
                    skip_exact(&mut gz, pad)?;
                    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                    pax_path = Some(String::from_utf8_lossy(&buf[..end]).into_owned());
                    continue;
                }
                b'0' | 0 if matches_basename(&full_name, entry_basename) => {
                    if size == 0 {
                        return Err(UpdateError::InvalidManifest(format!(
                            "empty {entry_basename} in archive"
                        )));
                    }
                    let mut limited = (&mut gz).take(size);
                    let copied = io::copy(&mut limited, out_file)?;
                    if copied != size {
                        return Err(UpdateError::Io("truncated tar entry".to_owned()));
                    }
                    out_file.flush()?;
                    return Ok(size);
                }
                _ => {
                    skip_exact(&mut gz, size + pad)?;
                }
            }
        }
        Err(UpdateError::MissingAsset)
    }

    fn matches_basename(path: &str, basename: &str) -> bool {
        let trimmed = path.trim_start_matches("./");
        if trimmed.contains("..") || trimmed.starts_with('/') {
            return false;
        }
        trimmed == basename
            || trimmed
                .rsplit_once('/')
                .is_some_and(|(_, tail)| tail == basename)
    }

    fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<bool> {
        let mut filled = 0;
        while filled < buf.len() {
            let n = reader.read(&mut buf[filled..])?;
            if n == 0 {
                return if filled == 0 {
                    Ok(false)
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated tar header",
                    ))
                };
            }
            filled += n;
        }
        Ok(true)
    }

    fn skip_exact<R: Read>(reader: &mut R, len: u64) -> io::Result<()> {
        let skipped = io::copy(&mut reader.take(len), &mut io::sink())?;
        if skipped != len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated tar archive",
            ));
        }
        Ok(())
    }

    fn c_string(bytes: &[u8]) -> String {
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    }

    fn parse_tar_octal(bytes: &[u8]) -> Option<u64> {
        let text = std::str::from_utf8(bytes).ok()?;
        let digits = text.trim_matches(|c: char| c == '\0' || c == ' ');
        if digits.is_empty() {
            return Some(0);
        }
        u64::from_str_radix(digits, 8).ok()
    }

    fn valid_tar_checksum(header: &[u8; 512]) -> bool {
        let Some(recorded) = parse_tar_octal(&header[148..156]) else {
            return false;
        };
        let unsigned: u64 = header[..148]
            .iter()
            .chain(std::iter::repeat_n(&b' ', 8))
            .chain(&header[156..])
            .map(|&b| u64::from(b))
            .sum();
        let signed: i64 = header[..148]
            .iter()
            .chain(std::iter::repeat_n(&b' ', 8))
            .chain(&header[156..])
            .map(|&b| i64::from(b as i8))
            .sum();
        recorded == unsigned || i64::try_from(recorded).is_ok_and(|r| r == signed)
    }
}

#[cfg(feature = "update-tar")]
pub use archive::{extract_tar_gz_file, pack_tar_gz_bytes};

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 8032 §7.1, test 3.
    #[test]
    fn a_seed_signs_as_rfc_8032_says() {
        let seed = "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7";
        let public = "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025";
        let signature = "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac\
                         18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a";
        let seed = parse_hex_32(seed).unwrap();
        assert_eq!(HEXLOWER.encode(&ed25519_public_key(&seed)), public);
        let signed = key_pair(&seed).sign(&[0xaf, 0x82]);
        assert_eq!(HEXLOWER.encode(signed.as_ref()), signature);
    }

    const SEED: [u8; 32] = [7; 32];

    fn sample_manifest() -> Manifest {
        let mut assets = BTreeMap::new();
        assets.insert(
            UpdateTarget::MacosArm64.as_str().to_owned(),
            Asset {
                name: "Howl-0.3.0.dmg".to_owned(),
                url: "https://github.com/leetingo/howl/releases/download/v0.3.0/Howl-0.3.0.dmg"
                    .to_owned(),
                sha256: "a".repeat(64),
                size: 12_345_678,
            },
        );
        Manifest {
            version: "0.3.0".to_owned(),
            notes_url: "https://github.com/leetingo/howl/releases/tag/v0.3.0".to_owned(),
            assets,
            signature: String::new(),
        }
    }

    #[test]
    fn manifest_sign_verify_and_version_comparison() {
        let pubkey = ed25519_public_key(&SEED);
        let mut m = sample_manifest();
        m.sign(&SEED, false).unwrap();
        let json = serde_json::to_vec(&m).unwrap();
        let parsed = Manifest::parse_and_verify(&json, &pubkey, false).unwrap();
        assert_eq!(parsed, m);

        let cur = Version::parse("0.2.2").unwrap();
        let avail = parsed
            .available_for(cur, UpdateTarget::MacosArm64)
            .unwrap()
            .expect("0.3.0 > 0.2.2");
        assert_eq!(avail.version, Version::parse("0.3.0").unwrap());
        assert_eq!(
            parsed
                .available_for(Version::parse("0.3.0").unwrap(), UpdateTarget::MacosArm64)
                .unwrap(),
            None
        );
        assert_eq!(
            parsed.available_for(cur, UpdateTarget::WindowsX64),
            Err(UpdateError::MissingAsset)
        );

        let refused = Err(UpdateError::InvalidSignature);
        let other = ed25519_public_key(&[8; 32]);
        assert_eq!(Manifest::parse_and_verify(&json, &other, false), refused);
        for signature in ["", "00", "no hex", &"0".repeat(128)] {
            let unsigned = Manifest {
                signature: signature.into(),
                ..parsed.clone()
            };
            let json = serde_json::to_vec(&unsigned).unwrap();
            assert_eq!(Manifest::parse_and_verify(&json, &pubkey, false), refused);
        }

        // Each change alone, to a value that is valid, so that only the
        // signature can refuse it. The patterns name every field, so a new
        // one stops the build here: give it a change below.
        let Manifest {
            version: _,
            notes_url: _,
            assets: _,
            signature: _,
        } = &parsed;
        let Asset {
            name: _,
            url: _,
            size: _,
            sha256: _,
        } = &parsed.assets["macos-arm64"];
        fn mac(m: &mut Manifest) -> &mut Asset {
            m.assets.get_mut("macos-arm64").unwrap()
        }
        type Change = fn(&mut Manifest);
        let changes: [(&str, Change); 7] = [
            ("version", |m| m.version = "9.9.9".into()),
            ("notes_url", |m| m.notes_url.push('x')),
            ("name", |m| mac(m).name.insert(0, 'x')),
            ("url", |m| mac(m).url.push('x')),
            ("size", |m| mac(m).size += 1),
            ("sha256", |m| mac(m).sha256 = "ab".repeat(32)),
            ("target", |m| {
                let asset = m.assets.remove("macos-arm64").unwrap();
                m.assets.insert("macos-other".into(), asset);
            }),
        ];
        for (field, change) in changes {
            let mut tampered = parsed.clone();
            change(&mut tampered);
            assert_ne!(tampered, parsed, "{field}");
            assert!(tampered.signing_bytes(false).is_ok(), "{field} is valid");
            let json = serde_json::to_vec(&tampered).unwrap();
            let read = Manifest::parse_and_verify(&json, &pubkey, false);
            assert_eq!(read, refused, "{field}");
        }
    }

    #[test]
    fn manifest_rejects_unsafe_urls_and_paths() {
        let mut m = sample_manifest();
        m.assets.get_mut("macos-arm64").unwrap().url =
            "http://example.com/Howl-0.3.0.dmg".to_owned();
        assert!(matches!(
            m.sign(&SEED, false),
            Err(UpdateError::InvalidManifest(_))
        ));

        let mut m = sample_manifest();
        m.assets.get_mut("macos-arm64").unwrap().name = "../Howl.dmg".to_owned();
        assert!(matches!(
            m.sign(&SEED, false),
            Err(UpdateError::InvalidManifest(_))
        ));

        let mut m = sample_manifest();
        m.notes_url = "https://github.com/leetingo/howl\nasset=evil".to_owned();
        assert!(matches!(
            m.sign(&SEED, false),
            Err(UpdateError::InvalidManifest(_))
        ));
    }

    #[cfg(feature = "update-tar")]
    #[test]
    fn extracts_binary_from_tar_gz() {
        use std::fs;

        let dir = tempfile::tempdir().unwrap();
        let tgz_path = dir.path().join("howl-server.tar.gz");
        let payload = b"\x7fELFhello-howl-server-binary";
        let archive = pack_tar_gz_bytes("howl-server-0.3.0-linux-x86_64/howl-server", payload);
        fs::write(&tgz_path, archive).unwrap();

        let out_path = dir.path().join("howl-server");
        let mut out_file = File::create(&out_path).unwrap();
        let extracted = extract_tar_gz_file(&tgz_path, "howl-server", &mut out_file).unwrap();
        assert_eq!(extracted, payload.len() as u64);
        assert_eq!(fs::read(&out_path).unwrap(), payload);
    }
}
