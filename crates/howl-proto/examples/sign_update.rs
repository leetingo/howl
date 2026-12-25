//! Generates Ed25519 release signing keys and signs `latest.json`.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use howl_proto::update::{
    Asset, Manifest, REPO, UpdateTarget, ed25519_public_key, parse_hex_32, sha256_file,
    update_public_key,
};
use howl_proto::{Version, hex};

fn read_seed(path: &Path) -> Result<[u8; 32], String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    parse_hex_32(text.trim()).ok_or_else(|| format!("{}: expected 64 hex chars", path.display()))
}

fn cmd_keygen(args: &[String]) -> Result<(), String> {
    let [path] = args else {
        return Err("usage: sign_update keygen <key-path>".to_owned());
    };
    let path = Path::new(path);
    if path.exists() {
        return Err(format!("refusing to overwrite existing {}", path.display()));
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| format!("random: {e}"))?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("create {}: {e}", path.display()))?;
    writeln!(file, "{}", hex(&seed)).map_err(|e| format!("write {}: {e}", path.display()))?;
    println!("{}", hex(&ed25519_public_key(&seed)));
    Ok(())
}

fn cmd_pubkey(args: &[String]) -> Result<(), String> {
    let [path] = args else {
        return Err("usage: sign_update pubkey <key-path>".to_owned());
    };
    let seed = read_seed(Path::new(path))?;
    println!("{}", hex(&ed25519_public_key(&seed)));
    Ok(())
}

fn cmd_sign(args: &[String]) -> Result<(), String> {
    let (mut key, mut version, mut dist, mut out) = (None, None, None, None);
    let mut repo = REPO.to_owned();
    let mut base_url: Option<String> = None;
    let mut allow_other_key = false;
    let mut allow_local_http = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--key" => {
                i += 1;
                key = Some(PathBuf::from(args.get(i).ok_or("missing --key value")?));
            }
            "--version" => {
                i += 1;
                version = Some(args.get(i).ok_or("missing --version value")?.clone());
            }
            "--dist" => {
                i += 1;
                dist = Some(PathBuf::from(args.get(i).ok_or("missing --dist value")?));
            }
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(args.get(i).ok_or("missing --out value")?));
            }
            "--repo" => {
                i += 1;
                repo = args.get(i).ok_or("missing --repo value")?.clone();
            }
            "--base-url" => {
                i += 1;
                base_url = Some(args.get(i).ok_or("missing --base-url value")?.clone());
            }
            "--allow-other-key" => allow_other_key = true,
            "--allow-local-http" => allow_local_http = true,
            other => return Err(format!("unknown option {other:?}")),
        }
        i += 1;
    }
    let key = key.ok_or("missing --key")?;
    let version = version.ok_or("missing --version")?;
    if Version::parse(&version).is_none() {
        return Err(format!("invalid version {version:?}"));
    }
    let dist = dist.ok_or("missing --dist")?;
    let out = out.ok_or("missing --out")?;

    let seed = read_seed(&key)?;
    let pubkey = ed25519_public_key(&seed);
    if !allow_other_key && pubkey != update_public_key() {
        return Err(format!(
            "key {} public key {} does not match embedded UPDATE_PUBLIC_KEY_HEX {}",
            key.display(),
            hex(&pubkey),
            hex(&update_public_key())
        ));
    }

    let download_base = base_url
        .unwrap_or_else(|| format!("https://github.com/{repo}/releases/download/v{version}"));
    let notes_url = format!("https://github.com/{repo}/releases/tag/v{version}");

    let (mut assets, mut missing) = (BTreeMap::new(), Vec::new());
    for target in UpdateTarget::ALL {
        let name = target.asset_name(&version);
        let path = dist.join(&name);
        if !path.is_file() {
            missing.push(name);
            continue;
        }
        let size = fs::metadata(&path)
            .map_err(|e| format!("stat {}: {e}", path.display()))?
            .len();
        let digest = sha256_file(&path).map_err(|e| format!("hash {}: {e}", path.display()))?;
        assets.insert(
            target.as_str().to_owned(),
            Asset {
                url: format!("{}/{name}", download_base.trim_end_matches('/')),
                name,
                sha256: hex(&digest),
                size,
            },
        );
    }
    // An app whose platform the manifest leaves out says it is up to date.
    if !missing.is_empty() {
        return Err(format!("{} lacks {}", dist.display(), missing.join(", ")));
    }

    let mut manifest = Manifest {
        version,
        notes_url,
        assets,
        signature: String::new(),
    };
    manifest
        .sign(&seed, allow_local_http)
        .map_err(|e| e.to_string())?;
    let mut json = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    json.push(b'\n');
    Manifest::parse_and_verify(&json, &pubkey, allow_local_http).map_err(|e| e.to_string())?;

    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    fs::write(&out, json).map_err(|e| format!("write {}: {e}", out.display()))?;
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.split_first() {
        Some((cmd, rest)) if cmd == "keygen" => cmd_keygen(rest),
        Some((cmd, rest)) if cmd == "pubkey" => cmd_pubkey(rest),
        Some((cmd, rest)) if cmd == "sign" => cmd_sign(rest),
        _ => Err("usage: sign_update <keygen|pubkey|sign> ...".to_owned()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}
