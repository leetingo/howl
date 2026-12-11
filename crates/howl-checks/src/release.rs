//! The release's inputs hold: scripts/package-test.sh runs the release
//! script's checks on stub tools and small files, without building a
//! package, and scripts/build-jars.sh --check finds each committed jar
//! built from its Java.

use std::process::Command;

use crate::source::workspace;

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
}

#[test]
fn the_release_script_checks_hold() {
    holds("bash", "scripts/package-test.sh", &[]);
}

#[test]
fn the_committed_jars_match_their_java() {
    holds("sh", "scripts/build-jars.sh", &["--check"]);
}
