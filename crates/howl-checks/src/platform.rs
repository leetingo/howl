//! Rules 3 and 4: platform code lives only in listed files, and unsafe code
//! only where a listed place lets rustc's `unsafe_code` lint pass it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use syn::visit::{self, Visit};
use syn::{Attribute, File, Item, ItemMod, ItemUse, Macro, Meta, MetaList, Path as SynPath};

use crate::deps::{PLATFORM_CRATES, in_family};
use crate::source::{
    cfg_attr_parts, cfg_meta, meta_list, path_segments, report, span_line, target_modules, unraw,
    use_leaves, visit_macro_args, workspace,
};

/// Files that may hold platform code.
const PLATFORM: &[&str] = &[
    "apps/desktop/src/mac.rs",
    "apps/desktop/src/mac/awake.rs",
    "apps/desktop/src/mac/idle.rs",
    "apps/desktop/src/mac/login.rs",
    "apps/desktop/src/mac/reopen.rs",
    "apps/desktop/src/main.rs",
    "apps/desktop/src/win.rs",
    "apps/desktop/src/win/awake.rs",
    "apps/desktop/src/win/idle.rs",
    "apps/desktop/src/win/login.rs",
    "apps/desktop/src/win/os.rs",
    "apps/desktop/src/win/registry.rs",
    "apps/desktop/src/win/steam.rs",
    "apps/desktop/tests/appkit.rs",
    "apps/mobile/src/android.rs",
    "apps/mobile/src/ios.rs",
    "apps/mobile/src/ios/menu.rs",
    "apps/mobile/src/platform.rs",
    "crates/howl-audio/src/android.rs",
    "crates/howl-audio/src/ios.rs",
    "crates/howl-audio/src/mac.rs",
    "crates/howl-audio/src/network.rs",
    "crates/howl-audio/src/network/win.rs",
    "crates/howl-audio/src/trigger/mac.rs",
    "crates/howl-audio/src/trigger/win.rs",
    "crates/howl-audio/src/vpio.rs",
    "crates/howl-audio/src/wasapi.rs",
    "crates/howl-audio/tests/android.rs",
    "crates/howl-audio/tests/ios.rs",
    "crates/howl-audio/tests/mac.rs",
    "crates/howl-audio/tests/trigger_mac.rs",
    "crates/howl-audio/tests/trigger_win.rs",
    "crates/howl-audio/tests/wasapi.rs",
    "crates/howl-bot/src/platform.rs",
    "crates/howl-client/src/platform.rs",
    "crates/howl-client/src/screen.rs",
    "crates/howl-server/src/main.rs",
    "crates/howl-server/src/store.rs",
    "crates/howl-server/tests/process.rs",
    "crates/howl-ui/src/scene/talk.rs",
    "crates/howl-video/src/buffer.rs",
    "crates/howl-video/src/camera.rs",
    "crates/howl-video/src/capture.rs",
    "crates/howl-video/src/dcomp.rs",
    "crates/howl-video/src/decode.rs",
    "crates/howl-video/src/display.rs",
    "crates/howl-video/src/encode.rs",
    "crates/howl-video/src/held.rs",
    "crates/howl-video/src/loopback.rs",
    "crates/howl-video/src/mediacodec.rs",
    "crates/howl-video/src/mediacodec/encoder.rs",
    "crates/howl-video/src/mediacodec/still.rs",
    "crates/howl-video/src/mediacodec/tests.rs",
    "crates/howl-video/src/meter.rs",
    "crates/howl-video/src/mf.rs",
    "crates/howl-video/src/mf_encode.rs",
    "crates/howl-video/src/pip.rs",
    "crates/howl-video/src/record.rs",
    "crates/howl-video/src/screen.rs",
    "crates/howl-video/src/sound.rs",
    "crates/howl-video/src/surface.rs",
    "crates/howl-video/src/synthetic.rs",
    "crates/howl-video/src/synthetic_win.rs",
    "crates/howl-video/src/upright.rs",
    "crates/howl-video/src/wgc.rs",
    "crates/howl-video/tests/codec.rs",
    "crates/howl-video/tests/common/window_win.rs",
    "crates/howl-video/tests/loopback.rs",
    "crates/howl-video/tests/share_win.rs",
    "crates/howl-video/tests/stream.rs",
    "crates/howl-video/tests/window.rs",
];

/// Places that may lower `unsafe_code`: a manifest that denies it where
/// the workspace forbids it, a file, or the module file that `mod NAME;` in
/// a file loads, with an `#[allow(unsafe_code)]` there or on a module above.
const UNSAFE: &[&str] = &[
    "apps/desktop/Cargo.toml",
    "apps/desktop/src/mac.rs mod awake",
    "apps/desktop/src/mac.rs mod login",
    "apps/desktop/src/mac.rs mod reopen",
    "apps/desktop/src/win.rs mod awake",
    "apps/desktop/src/win.rs mod idle",
    "apps/desktop/src/win.rs mod login",
    "apps/desktop/src/win.rs mod os",
    "apps/desktop/src/win.rs mod registry",
    "apps/desktop/src/win.rs mod steam",
    "apps/mobile/Cargo.toml",
    "apps/mobile/src/ios.rs mod menu",
    "crates/howl-audio/Cargo.toml",
    "crates/howl-audio/src/lib.rs mod android",
    "crates/howl-audio/src/lib.rs mod callback",
    "crates/howl-audio/src/lib.rs mod denoise",
    "crates/howl-audio/src/lib.rs mod ios",
    "crates/howl-audio/src/lib.rs mod ios_notice",
    "crates/howl-audio/src/lib.rs mod mac",
    "crates/howl-audio/src/lib.rs mod opus",
    "crates/howl-audio/src/lib.rs mod vpio",
    "crates/howl-audio/src/lib.rs mod wasapi",
    "crates/howl-audio/src/network.rs mod win",
    "crates/howl-audio/src/trigger.rs mod mac",
    "crates/howl-audio/src/trigger.rs mod win",
    "crates/howl-audio/tests/common/mod.rs",
    "crates/howl-audio/tests/denoise.rs",
    "crates/howl-audio/tests/mac.rs",
    "crates/howl-audio/tests/trigger_win.rs",
    "crates/howl-audio/tests/wasapi.rs",
    "crates/howl-video/Cargo.toml",
    "crates/howl-video/src/lib.rs mod buffer",
    "crates/howl-video/src/lib.rs mod camera",
    "crates/howl-video/src/lib.rs mod capture",
    "crates/howl-video/src/lib.rs mod dcomp",
    "crates/howl-video/src/lib.rs mod decode",
    "crates/howl-video/src/lib.rs mod display",
    "crates/howl-video/src/lib.rs mod encode",
    "crates/howl-video/src/lib.rs mod held",
    "crates/howl-video/src/lib.rs mod loopback",
    "crates/howl-video/src/lib.rs mod mediacodec",
    "crates/howl-video/src/lib.rs mod meter",
    "crates/howl-video/src/lib.rs mod mf",
    "crates/howl-video/src/lib.rs mod mf_encode",
    "crates/howl-video/src/lib.rs mod pip",
    "crates/howl-video/src/lib.rs mod record",
    "crates/howl-video/src/lib.rs mod screen",
    "crates/howl-video/src/lib.rs mod sound",
    "crates/howl-video/src/lib.rs mod surface",
    "crates/howl-video/src/lib.rs mod synthetic",
    "crates/howl-video/src/lib.rs mod synthetic_win",
    "crates/howl-video/src/lib.rs mod upright",
    "crates/howl-video/src/lib.rs mod webp",
    "crates/howl-video/src/lib.rs mod wgc",
    "crates/howl-video/src/mediacodec.rs mod encoder",
    "crates/howl-video/src/mediacodec.rs mod still",
    "crates/howl-video/src/mediacodec.rs mod tests",
    "crates/howl-video/tests/share_win.rs mod window",
];

const PREDICATES: &[&str] = &[
    "target_os",
    "target_family",
    "target_vendor",
    "target_env",
    "windows",
    "unix",
];
const OSES: &[&str] = &["unix", "windows", "macos", "ios", "android", "linux", "fd"];

fn is_os_parent(a: &str, b: &str) -> bool {
    (matches!(a, "std" | "core") && b == "os") || (a == "tokio" && b == "signal")
}

fn cfg_has_pred(meta: &Meta, preds: &[&str]) -> bool {
    let has = |p: &SynPath| {
        p.get_ident()
            .is_some_and(|i| preds.contains(&unraw(i).as_str()))
    };
    match meta {
        Meta::Path(p) => has(p),
        Meta::NameValue(nv) => has(&nv.path),
        Meta::List(l) => meta_list(l).iter().any(|m| cfg_has_pred(m, preds)),
    }
}

struct PlatformVisitor {
    aliases: BTreeMap<String, Vec<String>>,
    found: Vec<(usize, String)>,
}

impl PlatformVisitor {
    fn run(file: &File) -> Vec<(usize, String)> {
        let mut v = Self {
            aliases: BTreeMap::new(),
            found: Vec::new(),
        };
        for item in &file.items {
            if let Item::Use(u) = item {
                v.record_aliases(u);
            }
        }
        file.attrs.iter().for_each(|a| v.visit_attribute(a));
        for item in &file.items {
            match item {
                Item::Mod(m) if m.content.is_none() => {}
                Item::Use(u) => v.check_use(u),
                other => v.visit_item(other),
            }
        }
        v.found
    }

    fn expand(&self, s: &[String]) -> Vec<String> {
        let Some(p) = s.first().and_then(|f| self.aliases.get(f)) else {
            return s.to_vec();
        };
        [p.as_slice(), &s[1..]].concat()
    }

    fn record_aliases(&mut self, u: &ItemUse) {
        for (raw, alias) in use_leaves(&u.tree) {
            let s = self.expand(&raw);
            let name = alias.unwrap_or_else(|| s.last().cloned().unwrap_or_default());
            let keep = match s.as_slice() {
                [a] => matches!(a.as_str(), "std" | "core" | "tokio"),
                [a, b] => is_os_parent(a, b),
                _ => false,
            };
            if keep {
                self.aliases.insert(name, s);
            }
        }
    }

    fn check_path(&mut self, line: usize, raw: &[String]) {
        let s = self.expand(raw);
        let Some(first) = s.first() else { return };
        let name = first.replace('_', "-");
        let krate = PLATFORM_CRATES.iter().any(|(f, _)| in_family(&name, f));
        let os = matches!(s.as_slice(), [a, b, c, ..] if is_os_parent(a, b) && (OSES.contains(&c.as_str()) || c == "*"));
        if os || krate {
            self.found.push((line, raw.join("::")));
        }
    }

    fn check_use(&mut self, u: &ItemUse) {
        self.record_aliases(u);
        let line = span_line(u.use_token.span);
        for (s, _) in use_leaves(&u.tree) {
            self.check_path(line, &s);
        }
    }
}

impl<'ast> Visit<'ast> for PlatformVisitor {
    fn visit_attribute(&mut self, attr: &'ast Attribute) {
        let hit = cfg_meta(attr).is_some_and(|m| cfg_has_pred(&m, PREDICATES))
            || cfg_attr_parts(attr).is_some_and(|(pred, _)| cfg_has_pred(&pred, PREDICATES));
        if hit {
            let name = path_segments(attr.path()).join("::");
            self.found
                .push((span_line(attr.pound_token.span), format!("#[{name}]")));
        }
    }
    fn visit_item_use(&mut self, u: &'ast ItemUse) {
        u.attrs.iter().for_each(|a| self.visit_attribute(a));
        self.check_use(u);
    }
    fn visit_path(&mut self, p: &'ast SynPath) {
        let s = path_segments(p);
        if s.len() >= 2 {
            self.check_path(
                p.segments.first().map_or(0, |x| span_line(x.ident.span())),
                &s,
            );
        }
        visit::visit_path(self, p);
    }
    fn visit_macro(&mut self, mac: &'ast Macro) {
        if mac.path.is_ident("cfg") {
            if mac
                .parse_body::<Meta>()
                .is_ok_and(|m| cfg_has_pred(&m, PREDICATES))
            {
                self.found.push((
                    span_line(mac.bang_token.span),
                    format!("cfg!({})", mac.tokens),
                ));
            }
            return;
        }
        visit_macro_args(mac, self);
    }
}

#[test]
fn platform_code_stays_in_platform_files() {
    let mut found = BTreeSet::new();
    for p in &workspace().packages {
        for (file, ast) in p.files() {
            let name = file.to_str().unwrap();
            if PLATFORM.contains(&name) {
                continue;
            }
            for (at, w) in PlatformVisitor::run(&ast) {
                found.insert(format!("{name}:{at} {w}"));
            }
        }
    }
    report(
        "3",
        "platform code: a target-OS cfg or a platform API appears only in a file in PLATFORM \
         (crates/howl-checks/src/platform.rs); elsewhere a cfg may only pick a module file or an import",
        "Fix: move the platform code into its platform's module and keep the caller neutral; \
         a new platform file needs a line in PLATFORM.",
        found,
    );
}

fn manifest_value(text: &str, section: &str, key: &str) -> Option<String> {
    let mut cur = "";
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap().trim();
        if line.starts_with('[') {
            cur = line;
        } else if cur == section
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == key
        {
            return Some(v.trim().trim_matches('"').to_owned());
        }
    }
    None
}

fn names_unsafe(l: &MetaList) -> bool {
    meta_list(l).iter().any(|m| {
        m.path()
            .segments
            .last()
            .is_some_and(|s| s.ident == "unsafe_code")
    })
}

fn meta_lowers_unsafe(meta: &Meta) -> bool {
    let Meta::List(l) = meta else { return false };
    let last = l.path.segments.last().map(|s| unraw(&s.ident));
    match last.as_deref() {
        Some("allow" | "expect" | "warn") => names_unsafe(l),
        Some("cfg_attr") => meta_list(l).iter().skip(1).any(meta_lowers_unsafe),
        _ => false,
    }
}

/// A plain `forbid` or `deny` of `unsafe_code`. Under `cfg_attr` it holds
/// only on some targets, so it does not count.
fn attr_restores_unsafe(attr: &Attribute) -> bool {
    let Meta::List(l) = &attr.meta else {
        return false;
    };
    (l.path.is_ident("forbid") || l.path.is_ident("deny")) && names_unsafe(l)
}

fn attr_lowers_unsafe(attr: &Attribute) -> bool {
    match cfg_attr_parts(attr) {
        Some((_, ms)) => ms.iter().any(meta_lowers_unsafe),
        None => meta_lowers_unsafe(&attr.meta),
    }
}

/// Finds each attribute that lowers `unsafe_code` in a place UNSAFE does
/// not list. rustc's lint finds the unsafe code itself.
struct UnsafeVisitor<'a>(&'a str, &'a mut BTreeSet<String>);

impl UnsafeVisitor<'_> {
    fn check_attr(&mut self, attr: &Attribute, place: &str) {
        if attr_lowers_unsafe(attr) && !UNSAFE.contains(&place) {
            self.1.insert(format!(
                "{place}:{} lowers unsafe_code",
                span_line(attr.pound_token.span)
            ));
        }
    }
}

impl<'ast> Visit<'ast> for UnsafeVisitor<'_> {
    fn visit_item_mod(&mut self, m: &'ast ItemMod) {
        let place = if m.content.is_none() {
            format!("{} mod {}", self.0, unraw(&m.ident))
        } else {
            self.0.to_owned()
        };
        m.attrs.iter().for_each(|a| self.check_attr(a, &place));
        if let Some((_, items)) = &m.content {
            items.iter().for_each(|i| self.visit_item(i));
        }
    }
    fn visit_attribute(&mut self, a: &'ast Attribute) {
        self.check_attr(a, self.0);
    }
    fn visit_macro(&mut self, mac: &'ast Macro) {
        visit_macro_args(mac, self);
    }
}

#[test]
fn unsafe_stays_in_listed_places() {
    let ws = workspace();
    let mut found = BTreeSet::new();
    let read = |p: &Path| std::fs::read_to_string(ws.root.join(p)).unwrap();
    if manifest_value(
        &read(Path::new("Cargo.toml")),
        "[workspace.lints.rust]",
        "unsafe_code",
    )
    .as_deref()
        != Some("forbid")
    {
        found.insert(
            "Cargo.toml: [workspace.lints.rust] must set unsafe_code = \"forbid\"".to_owned(),
        );
    }
    // A module's lint level passes to its child modules, until a child
    // forbids or denies the lint again. So below a module file that a `mod`
    // entry lowers, or a file whose inner attribute lowers the lint, each
    // module file needs its own entry, or a module above it that takes the
    // lint back.
    let (mut allowed, mut whole) = (BTreeSet::new(), BTreeSet::new());
    for &place in UNSAFE {
        if let Some((parent, name)) = place.split_once(" mod ") {
            if ws.root.join(parent).exists() {
                for m in target_modules(Path::new(parent)) {
                    if m.path == [name] {
                        whole.insert(m.file.clone());
                        allowed.insert(m.file);
                    }
                }
            }
        } else if !place.ends_with("Cargo.toml") {
            allowed.insert(PathBuf::from(place));
        }
    }
    for p in &ws.packages {
        let manifest = p.dir.join("Cargo.toml");
        let (text, place) = (read(&manifest), manifest.to_str().unwrap().to_owned());
        let ws_lints = manifest_value(&text, "[lints]", "workspace").as_deref() == Some("true");
        match manifest_value(&text, "[lints.rust]", "unsafe_code").as_deref() {
            None if ws_lints => {}
            Some("forbid") => {}
            Some("deny") if UNSAFE.contains(&place.as_str()) => {}
            Some("deny") => {
                found.insert(format!(
                    "{place}: denies unsafe_code where the workspace forbids it"
                ));
            }
            _ => {
                found.insert(format!("{place}: takes no [lints] workspace = true"));
            }
        }
        for (file, ast) in p.files() {
            let name = file.to_str().unwrap();
            if whole.contains(&file) || ast.attrs.iter().any(attr_lowers_unsafe) {
                let mods = target_modules(&file);
                let mut back = Vec::new();
                for m in &mods {
                    if m.file != file && ws.parse(&m.file).attrs.iter().any(attr_restores_unsafe) {
                        back.push(m.path.clone());
                    }
                    for item in &m.items {
                        if let Item::Mod(c) = item
                            && c.attrs.iter().any(attr_restores_unsafe)
                        {
                            back.push([&m.path[..], &[unraw(&c.ident)]].concat());
                        }
                    }
                }
                for m in mods.iter().filter(|m| {
                    m.file != file
                        && !allowed.contains(&m.file)
                        && !back.iter().any(|b| m.path.starts_with(b))
                }) {
                    found.insert(format!(
                        "{name}: its lowered unsafe_code lint reaches unlisted {}",
                        m.file.display()
                    ));
                }
            }
            UnsafeVisitor(name, &mut found).visit_file(&ast);
        }
    }
    report(
        "4",
        "unsafe code: the workspace forbids it, and only a place in UNSAFE \
         (crates/howl-checks/src/platform.rs) lowers the unsafe_code lint",
        "Fix: use a safe API, or move the unsafe call into a listed place behind a safe \
         function; a new place needs a line in UNSAFE.",
        found,
    );
}
