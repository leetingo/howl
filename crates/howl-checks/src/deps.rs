//! Rule 1: the crate graph follows the layers.

use std::collections::BTreeSet;

use crate::source::{Kind, report, workspace};

/// The Howl crates each crate may depend on. A crate missing here fails
/// until it gets a layer.
const LAYERS: &[(&str, &[&str])] = &[
    // L0
    ("howl-wire-derive", &[]),
    ("howl-proto", &["howl-wire-derive"]),
    ("howl-audio", &[]),
    ("howl-video", &[]),
    // L1
    ("howl-server", &["howl-proto"]),
    ("howl-client", &["howl-proto", "howl-audio", "howl-video"]),
    // `howl-bot dev` runs a server in its own process.
    ("howl-bot", &["howl-proto", "howl-server"]),
    // L2
    ("howl-ui", &["howl-client"]),
    ("howl-checks", &[]),
];

/// L3, every package under `apps/`. An app reaches the core only through
/// howl-ui, so it cannot send the core a request of its own (rule 6).
const APP: &str = "app";
const APP_DEPS: &[&str] = &["howl-ui"];

/// Test fixtures: integration tests run a real server and real peers.
const DEV: &[(&str, &str)] = &[
    ("howl-client", "howl-server"),
    (APP, "howl-server"),
    (APP, "howl-client"),
];

/// Features that hold what tests use: only a dev-dependency turns one on.
const TEST_FEATURES: &[&str] = &["testing", "test-support"];

/// Platform crate families, by name or by name and a `-` suffix, and the
/// crates that may use them. A path into one is platform code (rule 3).
pub const PLATFORM_CRATES: &[(&str, &[&str])] = &[
    ("nsh-platform", &[APP]),
    ("objc2", &["howl-audio", "howl-video", APP]),
    ("block2", &["howl-audio", "howl-video", APP]),
    ("core-foundation", &["howl-audio", APP]),
    ("windows", &["howl-audio", "howl-video", APP]),
    ("ndk", &["howl-audio", "howl-video", APP]),
    ("jni", &["howl-audio", "howl-video", APP]),
    (
        "libc",
        &[
            "howl-server",
            "howl-client",
            "howl-audio",
            "howl-video",
            APP,
        ],
    ),
];

/// UI crate families. The first match counts, so `nsh-core` comes before
/// the rest of `nsh`.
const UI_CRATES: &[(&str, &[&str])] = &[("nsh-core", &["howl-ui", APP]), ("nsh", &[APP])];

pub fn in_family(name: &str, family: &str) -> bool {
    name.strip_prefix(family)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
}

fn external_family(name: &str) -> Option<(&'static str, &'static [&'static str])> {
    PLATFORM_CRATES
        .iter()
        .chain(UI_CRATES)
        .find(|(f, _)| in_family(name, f))
        .copied()
}

#[test]
fn the_crate_graph_follows_the_layers() {
    let ws = workspace();
    let mut found = BTreeSet::new();
    for p in &ws.packages {
        let role = if p.is_app() { APP } else { &p.name };
        let allowed = match LAYERS.iter().find(|(name, _)| *name == role) {
            Some((_, deps)) => *deps,
            None if p.is_app() => APP_DEPS,
            None => {
                found.insert(format!("{}: has no layer in LAYERS", p.name));
                continue;
            }
        };
        let tests_only =
            |feature: &str| TEST_FEATURES.contains(&feature.rsplit('/').next().unwrap_or(feature));
        for (feature, on) in &p.features {
            if !tests_only(feature) && on.iter().any(|f| tests_only(f)) {
                found.insert(format!(
                    "{}: `{feature}` turns on {on:?}, which is for tests",
                    p.name
                ));
            }
        }
        for d in &p.deps {
            let edge = format!("{} -> {} ({:?})", p.name, d.name, d.kind);
            if d.kind != Kind::Dev && d.features.iter().any(|f| tests_only(f)) {
                found.insert(format!(
                    "{edge}: turns on {:?}, which is for tests",
                    d.features
                ));
            }
            let app = ws.package(&d.name).is_some_and(|p| p.is_app());
            if app || d.path.as_ref().is_some_and(|path| path.starts_with("apps")) {
                found.insert(format!("{edge}: nothing depends on an app"));
            } else if let Some((family, users)) = external_family(&d.name) {
                if !users.contains(&role) {
                    found.insert(format!("{edge}: only {users:?} may use {family}"));
                }
            } else if d.name.starts_with("howl-") || ws.package(&d.name).is_some() {
                // A Howl crate is one by name, in the workspace or not.
                let ok = match d.kind {
                    Kind::Normal => allowed.contains(&d.name.as_str()),
                    // A crate's dev-dependency on itself turns on its own
                    // features for its tests.
                    Kind::Dev => {
                        allowed.contains(&d.name.as_str())
                            || DEV.contains(&(role, &d.name))
                            || d.name == p.name
                    }
                    Kind::Build => false,
                };
                if !ok {
                    found.insert(format!("{edge}: {role} may use only {allowed:?}"));
                }
            }
        }
    }
    report(
        "1",
        "crate graph: a crate depends only on the crates its layer allows",
        "Fix: route the use through the allowed crate, and turn on a feature for tests in \
         dev-dependencies. A new edge needs a decision in docs/architecture.md and a line in \
         crates/howl-checks/src/deps.rs.",
        found,
    );
}
