//! The release's inputs hold: scripts/package-test.sh runs the release
//! script's checks on stub tools and small files, without building a
//! package, scripts/build-jars.sh --check finds each committed jar
//! built from its Java, and the phone's manifest allows the foreground
//! services that this Java starts. A check whose tool this machine lacks
//! passes and says NOT RUN, which scripts/gate.sh repeats at its end.

use std::fs;
use std::io::{Write, stderr};
use std::process::Command;

use crate::source::workspace;

/// Past the test harness, which shows what a test prints only if it fails.
fn not_run(line: &str) {
    let _ = writeln!(stderr(), "{line}");
}

fn holds(shell: &str, script: &str, args: &[&str]) {
    let out = Command::new(shell)
        .arg(script)
        .args(args)
        .current_dir(&workspace().root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (String::from_utf8_lossy(&out.stdout).lines())
        .filter(|line| line.starts_with("NOT RUN"))
        .for_each(not_run);
}

#[test]
fn the_release_script_checks_hold() {
    holds("bash", "scripts/package-test.sh", &[]);
}

#[test]
fn the_committed_jars_match_their_java() {
    holds("sh", "scripts/build-jars.sh", &["--check"]);
}

/// Android refuses a foreground service a type that the manifest does not
/// give it with the type's permission. The Java then runs no service, and
/// nothing else tells.
#[test]
fn the_manifest_allows_each_foreground_service_type_the_java_uses() {
    let root = &workspace().root;
    let manifest = fs::read_to_string(root.join("apps/mobile/nsh.json")).unwrap();
    for (service, java) in [
        ("app.howl.audio.CallService", "crates/howl-audio"),
        ("app.howl.video.Projection", "crates/howl-video"),
    ] {
        let file = format!("{java}/android/src/{}.java", service.replace('.', "/"));
        let source = fs::read_to_string(root.join(&file)).unwrap();
        let entry = manifest
            .lines()
            .find(|line| line.contains("<service") && line.contains(service))
            .unwrap_or_else(|| panic!("{service} is not in the manifest"));
        let declared = entry
            .split_once("android:foregroundServiceType=\\\"")
            .and_then(|(_, rest)| rest.split_once("\\\""))
            .unwrap_or_else(|| panic!("{service} has no foregroundServiceType"))
            .0
            .to_lowercase();
        let used: Vec<&str> = source
            .split("FOREGROUND_SERVICE_TYPE_")
            .skip(1)
            .map(|rest| {
                let end = rest.find(|c: char| c != '_' && !c.is_ascii_uppercase());
                &rest[..end.unwrap_or(rest.len())]
            })
            .collect();
        assert!(!used.is_empty(), "{file} names no type");
        for name in used {
            let attribute = name.replace('_', "").to_lowercase();
            assert!(
                declared.split('|').any(|t| t == attribute),
                "{service} is started as {name}, but declared as {declared}"
            );
            let permission = format!("\"android.permission.FOREGROUND_SERVICE_{name}\"");
            assert!(manifest.contains(&permission), "no {permission}");
        }
    }
}
