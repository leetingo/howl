//! Rule 6: one source of behavior. howl-ui re-exports no core handle
//! (`Action`, `Client`) and not the whole `howl-client` crate.

use std::collections::BTreeSet;

use syn::visit::{self, Visit};
use syn::{Item, Path};

use crate::source::{LIB_BIN, is_pub, path_segments, report, span_line, use_leaves, workspace};

const HANDLES: &[&str] = &["Action", "Client"];
const CORE: &str = "howl_client";

/// Whether a re-exported path is a handle, the core crate, or a glob of it.
/// A howl-ui item that shares a handle's name is not a handle.
fn leaks(path: &[String]) -> bool {
    path.first().is_some_and(|s| s == CORE)
        && (path.iter().any(|s| HANDLES.contains(&s.as_str()))
            || path.last().is_some_and(|s| s == CORE || s == "*"))
}

struct Paths(Vec<Vec<String>>);

impl<'ast> Visit<'ast> for Paths {
    fn visit_path(&mut self, p: &'ast Path) {
        self.0.push(path_segments(p));
        visit::visit_path(self, p);
    }
}

#[test]
fn howl_ui_hands_apps_no_core_handle() {
    let Some(ui) = workspace().package("howl-ui") else {
        return;
    };
    let mut found = BTreeSet::new();
    for m in ui.modules(LIB_BIN).into_iter().filter(|m| !m.is_test) {
        let f = m.file.display();
        // The names this module's imports bind to a handle.
        let mut bound = BTreeSet::new();
        for item in &m.items {
            let Item::Use(u) = item else { continue };
            for (s, alias) in use_leaves(&u.tree)
                .into_iter()
                .filter(|(s, _)| s[0] == CORE)
            {
                let last = s.last().unwrap();
                for h in HANDLES.iter().filter(|h| last == "*" || last == *h) {
                    bound.insert(alias.clone().unwrap_or(h.to_string()));
                }
            }
        }
        for item in &m.items {
            match item {
                Item::ExternCrate(ec) if is_pub(&ec.vis) && ec.ident == CORE => {
                    let l = span_line(ec.ident.span());
                    found.insert(format!("{f}:{l} pub extern crate {CORE}"));
                }
                Item::Use(u) if is_pub(&u.vis) => {
                    let l = span_line(u.use_token.span);
                    for (s, _) in use_leaves(&u.tree).into_iter().filter(|(s, _)| leaks(s)) {
                        found.insert(format!("{f}:{l} pub use {}", s.join("::")));
                    }
                }
                Item::Type(ty) if is_pub(&ty.vis) => {
                    let mut paths = Paths(Vec::new());
                    paths.visit_type(&ty.ty);
                    if let Some(h) = paths.0.iter().find_map(|s| {
                        if s[0] == CORE {
                            s.iter().find(|n| HANDLES.contains(&n.as_str()))
                        } else {
                            bound.get(&s[0])
                        }
                    }) {
                        let l = span_line(ty.ident.span());
                        found.insert(format!("{f}:{l} pub type naming {h}"));
                    }
                }
                _ => {}
            }
        }
    }
    report(
        "6",
        "one source of behavior: howl-ui re-exports no howl-client handle (Action, Client) \
         and not the whole crate, so an app sends the core requests only through howl-ui's \
         intent functions",
        "Fix: keep the handle private to howl-ui and give the app an intent function that sends the request.",
        found,
    );
}
