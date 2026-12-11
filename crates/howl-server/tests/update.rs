use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use howl_proto::Version;
use howl_proto::update::{UpdateTarget, pack_tar_gz_bytes, signed_manifest_bytes};
use howl_server::update::{UpdateArgs, UpdateOutcome, run_update};

static PREPARED: AtomicBool = AtomicBool::new(false);

fn mark_prepared(_: &Path) -> std::io::Result<()> {
    PREPARED.store(true, Ordering::SeqCst);
    Ok(())
}

fn spawn_http_raw(
    manifest: Vec<u8>,
    asset_path: String,
    asset_bytes: Vec<u8>,
    listener: TcpListener,
) {
    let manifest = Arc::new(manifest);
    let asset = Arc::new(asset_bytes);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let manifest = Arc::clone(&manifest);
            let asset = Arc::clone(&asset);
            let asset_path = asset_path.clone();
            thread::spawn(move || {
                let mut stream = stream;
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("");
                let (status, ctype, body): (&str, &str, &[u8]) = if path == "/latest.json" {
                    ("200 OK", "application/json", &manifest)
                } else if path == asset_path {
                    ("200 OK", "application/octet-stream", &asset)
                } else {
                    ("404 Not Found", "text/plain", b"not found")
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: {ctype}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            });
        }
    });
}

#[test]
fn server_update_checks_verifies_and_replaces_atomically() {
    let seed = [0x42u8; 32];
    let target = UpdateTarget::ServerLinuxX86_64;
    let new_binary = b"\x7fELFhowl-server-9.9.9-updated-payload";
    let tarball = pack_tar_gz_bytes("howl-server-9.9.9-linux-x86_64/howl-server", new_binary);

    let listener_probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let _ = listener_probe;
    // Start server once so we know the exact URL for signing.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let asset_name = target.asset_name("9.9.9");
    let notes_url = format!("{base}/notes");
    let (manifest_json, pubkey) =
        signed_manifest_bytes(&seed, "9.9.9", target, &base, &tarball, true);

    let asset_path = format!("/{asset_name}");
    let tarball_arc = Arc::new(tarball.clone());
    let manifest_arc = Arc::new(manifest_json);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let manifest = Arc::clone(&manifest_arc);
            let asset = Arc::clone(&tarball_arc);
            let asset_path = asset_path.clone();
            thread::spawn(move || {
                let mut stream = stream;
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("");
                let (status, body): (&str, &[u8]) = if path == "/latest.json" {
                    ("200 OK", &manifest)
                } else if path == asset_path {
                    ("200 OK", &asset)
                } else {
                    ("404 Not Found", b"not found")
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("howl-server");
    fs::write(&exe, b"old-howl-server").unwrap();

    // 1. Wrong public key is rejected before downloading or touching exe.
    let wrong_key = [0x99u8; 32];
    let err = run_update(UpdateArgs {
        target,
        check_only: false,
        manifest_url: &format!("{base}/latest.json"),
        pubkey: wrong_key,
        allow_local_http: true,
        exe_path: &exe,
        verify_elf: true,
        prepare_stage: mark_prepared,
    })
    .unwrap_err();
    assert!(err.to_string().contains("signature"), "{err}");
    assert_eq!(fs::read(&exe).unwrap(), b"old-howl-server");

    // 2. --check reports availability without touching exe.
    let outcome = run_update(UpdateArgs {
        target,
        check_only: true,
        manifest_url: &format!("{base}/latest.json"),
        pubkey,
        allow_local_http: true,
        exe_path: &exe,
        verify_elf: true,
        prepare_stage: mark_prepared,
    })
    .unwrap();
    assert_eq!(
        outcome,
        UpdateOutcome::Available {
            current: howl_proto::VERSION,
            next: Version::parse("9.9.9").unwrap(),
            notes_url,
        }
    );
    assert_eq!(fs::read(&exe).unwrap(), b"old-howl-server");

    // 3. Corrupt SHA-256 server response is rejected without touching exe.
    let bad_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let bad_base = format!("http://{}", bad_listener.local_addr().unwrap());
    let (bad_manifest, _) =
        signed_manifest_bytes(&seed, "9.9.9", target, &bad_base, &tarball, true);
    spawn_http_raw(
        bad_manifest,
        format!("/{asset_name}"),
        b"corrupted-tarball-bytes".to_vec(),
        bad_listener,
    );
    let err = run_update(UpdateArgs {
        target,
        check_only: false,
        manifest_url: &format!("{bad_base}/latest.json"),
        pubkey,
        allow_local_http: true,
        exe_path: &exe,
        verify_elf: true,
        prepare_stage: mark_prepared,
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("SHA-256"),
        "expected checksum failure, got: {err}"
    );
    assert_eq!(fs::read(&exe).unwrap(), b"old-howl-server");

    // 4. Valid check + download + ELF verification atomically replaces exe.
    PREPARED.store(false, Ordering::SeqCst);
    let outcome = run_update(UpdateArgs {
        target,
        check_only: false,
        manifest_url: &format!("{base}/latest.json"),
        pubkey,
        allow_local_http: true,
        exe_path: &exe,
        verify_elf: true,
        prepare_stage: mark_prepared,
    })
    .unwrap();
    assert!(
        matches!(outcome, UpdateOutcome::Updated { .. }),
        "{outcome:?}"
    );
    assert!(PREPARED.load(Ordering::SeqCst));
    assert_eq!(fs::read(&exe).unwrap(), new_binary);
}
