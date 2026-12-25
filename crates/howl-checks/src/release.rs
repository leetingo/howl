//! The release's inputs hold: scripts/package-test.sh runs the release
//! script's checks on stub tools and small files, without building a
//! package, scripts/build-jars.sh --check finds each committed jar
//! built from its Java, the Rust names each jar's methods as they are, and
//! the phone's manifest allows the foreground services that this Java
//! starts. A check whose tool this machine lacks passes and says NOT RUN,
//! which scripts/gate.sh repeats at its end.

use std::collections::BTreeSet;
use std::io::{Write, stderr};
use std::process::Command;
use std::{env, fs};

use proc_macro2::{TokenStream, TokenTree};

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

/// The methods of Android's own classes that the files below call.
const ANDROIDS: &[&str] = &[
    "checkSelfPermission",
    "getClassLoader",
    "getEnabled",
    "isAvailable",
    "loadClass",
    "release",
];

/// Appends the string literals of `tokens` in their order.
fn strings(tokens: TokenStream, out: &mut Vec<String>) {
    for token in tokens {
        match token {
            TokenTree::Group(group) => strings(group.stream(), out),
            TokenTree::Literal(literal) => {
                if let syn::Lit::Str(s) = syn::Lit::new(literal) {
                    out.push(s.value());
                }
            }
            _ => {}
        }
    }
}

/// JNI finds a method by its name and its descriptor, `(I)V` and the like.
/// A wrong one fails on a phone alone, where the feature is then not there.
#[test]
fn the_rust_names_the_java_methods_as_they_are() {
    // The JDK of scripts/build-jars.sh.
    let jdk = env::var("JAVA_HOME")
        .unwrap_or_else(|_| env::var("HOME").unwrap() + "/android-tools/jdk/Contents/Home");
    let javap = jdk + "/bin/javap";
    let version = Command::new(&javap).arg("-version").output();
    if !version.is_ok_and(|out| out.status.success()) {
        return not_run(&format!("NOT RUN: the Rust's Java methods: no {javap}"));
    }
    let (mut jars, mut classes, mut used) = (Vec::new(), Vec::new(), BTreeSet::new());
    for (part, files) in [
        ("audio", &["android.rs"][..]),
        ("video", &["record.rs", "surface.rs"]),
    ] {
        let dir = workspace().root.join(format!("crates/howl-{part}"));
        jars.push(dir.join(format!("android/howl-{part}.jar")));
        for java in fs::read_dir(dir.join(format!("android/src/app/howl/{part}"))).unwrap() {
            let java = java.unwrap().file_name().into_string().unwrap();
            classes.push(format!(
                "app.howl.{part}.{}",
                java.trim_end_matches(".java")
            ));
        }
        for file in files {
            let source = fs::read_to_string(dir.join("src").join(file)).unwrap();
            let mut all = Vec::new();
            strings(source.parse().unwrap(), &mut all);
            for (name, descriptor) in all.iter().zip(&all[1..]) {
                let named = name.chars().all(char::is_alphanumeric);
                if named && descriptor.starts_with('(') && descriptor.contains(')') {
                    used.insert((name.clone(), descriptor.clone()));
                }
            }
        }
    }
    let out = Command::new(javap)
        .args(["-s", "-p", "-cp"])
        .arg(env::join_paths(jars).unwrap())
        .args(&classes)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Each method's Java stands on one line, and its descriptor on the next.
    let listing = String::from_utf8(out.stdout).unwrap();
    let (mut methods, mut natives) = (BTreeSet::new(), BTreeSet::new());
    for (java, descriptor) in listing.lines().zip(listing.lines().skip(1)) {
        let descriptor = descriptor.trim().strip_prefix("descriptor: ");
        if let (Some(descriptor), Some((java, _))) = (descriptor, java.split_once('(')) {
            let name = java.rsplit(' ').next().unwrap();
            let method = (name.to_owned(), descriptor.to_owned());
            if java.contains(" native ") {
                natives.insert(method.clone());
            }
            methods.insert(method);
        }
    }
    let wrong: Vec<_> = (used.difference(&methods))
        .filter(|(name, _)| !ANDROIDS.contains(&name.as_str()))
        .collect();
    assert!(wrong.is_empty(), "no jar has {wrong:?}");
    let missing: Vec<_> = natives.difference(&used).collect();
    assert!(missing.is_empty(), "no Rust stands behind {missing:?}");
    assert!(!natives.is_empty(), "javap named no native method");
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
