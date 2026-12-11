//! Self-update for the Linux `howl-server` binary from signed release manifests.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use howl_proto::update::{
    MANIFEST_URL, UpdateTarget, download_verified, extract_tar_gz_file, fetch_manifest,
    update_public_key,
};
use howl_proto::{VERSION, Version};
use tempfile::NamedTempFile;

/// Options controlling one [`run_update`] invocation.
pub struct UpdateArgs<'a> {
    pub target: UpdateTarget,
    pub check_only: bool,
    pub manifest_url: &'a str,
    pub pubkey: [u8; 32],
    pub allow_local_http: bool,
    pub exe_path: &'a Path,
    pub verify_elf: bool,
    pub prepare_stage: fn(&Path) -> io::Result<()>,
}

impl<'a> UpdateArgs<'a> {
    pub fn production(
        target: UpdateTarget,
        check_only: bool,
        url_override: Option<&'a str>,
        exe_path: &'a Path,
        prepare_stage: fn(&Path) -> io::Result<()>,
    ) -> Self {
        Self {
            target,
            check_only,
            manifest_url: url_override.unwrap_or(MANIFEST_URL),
            pubkey: update_public_key(),
            allow_local_http: false,
            exe_path,
            verify_elf: true,
            prepare_stage,
        }
    }
}

/// Outcome of a `howl-server update` run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateOutcome {
    UpToDate(Version),
    Available {
        current: Version,
        next: Version,
        notes_url: String,
    },
    Updated {
        previous: Version,
        next: Version,
        path: PathBuf,
    },
}

/// Fetches the signed manifest, compares versions, and (unless `check_only`)
/// downloads, verifies, extracts, and atomically replaces `args.exe_path`.
pub fn run_update(args: UpdateArgs<'_>) -> io::Result<UpdateOutcome> {
    let manifest = fetch_manifest(args.manifest_url, &args.pubkey, None, args.allow_local_http)
        .map_err(|e| io::Error::other(e.to_string()))?;

    let Some(avail) = manifest
        .available_for(VERSION, args.target)
        .map_err(|e| io::Error::other(e.to_string()))?
    else {
        return Ok(UpdateOutcome::UpToDate(VERSION));
    };

    if args.check_only {
        return Ok(UpdateOutcome::Available {
            current: VERSION,
            next: avail.version,
            notes_url: avail.notes_url,
        });
    }

    let canonical = fs::canonicalize(args.exe_path)?;
    let exe_dir = canonical
        .parent()
        .ok_or_else(|| io::Error::other("cannot resolve server executable directory"))?;

    let download_dir = tempfile::tempdir()?;
    let archive_path = download_dir.path().join(&avail.asset.name);
    download_verified(
        &avail.asset.url,
        &archive_path,
        &avail.asset.sha256,
        Some(avail.asset.size),
        None,
        args.allow_local_http,
        &mut |_, _| {},
    )
    .map_err(|e| io::Error::other(e.to_string()))?;

    let mut staged = NamedTempFile::new_in(exe_dir)?;
    extract_tar_gz_file(&archive_path, "howl-server", staged.as_file_mut())
        .map_err(|e| io::Error::other(e.to_string()))?;

    if args.verify_elf {
        check_elf_magic(staged.as_file_mut())?;
    }
    staged.as_file().sync_all()?;
    (args.prepare_stage)(staged.path())?;
    staged.persist(&canonical).map_err(|e| e.error)?;

    Ok(UpdateOutcome::Updated {
        previous: VERSION,
        next: avail.version,
        path: canonical,
    })
}

fn check_elf_magic(file: &mut File) -> io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)?;
    if &magic != b"\x7fELF" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "extracted howl-server binary is not an ELF executable",
        ));
    }
    Ok(())
}
