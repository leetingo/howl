//! Rule 7: every app's non-ignored tests reference every flow that howl-ui defines.

use std::collections::BTreeSet;
use std::path::Path;

use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{Attribute, ExprPath, File, Ident, Item, ItemFn, LitStr, Macro, Token};

use crate::source::{report, rust_files_under, unraw, visit_macro_args, workspace};

const FLOWS_FILE: &str = "crates/howl-ui/src/flows.rs";

struct FlowDef {
    ident: Ident,
}

impl syn::parse::Parse for FlowDef {
    fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
        let _attrs = input.call(Attribute::parse_outer)?;
        let ident: Ident = input.parse()?;
        let _: Token![=] = input.parse()?;
        let _: LitStr = input.parse()?;
        Ok(Self { ident })
    }
}

fn declared_flows(file: &File) -> BTreeSet<String> {
    let mut flows = BTreeSet::new();
    let mut macros = 0;
    for item in &file.items {
        match item {
            Item::Macro(m) if m.mac.path.is_ident("define_flows") => {
                macros += 1;
                let parsed = m
                    .mac
                    .parse_body_with(Punctuated::<FlowDef, Token![,]>::parse_terminated)
                    .expect("parse define_flows! in flows.rs");
                flows.extend(parsed.into_iter().map(|d| unraw(&d.ident)));
            }
            Item::Const(c) => {
                panic!(
                    "{FLOWS_FILE}: declare {} inside define_flows! so FLOWS stays in sync",
                    unraw(&c.ident)
                );
            }
            _ => {}
        }
    }
    assert_eq!(macros, 1, "{FLOWS_FILE}: expected one define_flows! block");
    flows
}

struct FlowRefs(BTreeSet<String>);

impl<'ast> Visit<'ast> for FlowRefs {
    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        if node.attrs.iter().any(|a| a.path().is_ident("ignore")) {
            return;
        }
        visit::visit_item_fn(self, node);
    }

    fn visit_expr_path(&mut self, node: &'ast ExprPath) {
        let mut segs = node.path.segments.iter().rev();
        if let (Some(flow), Some(module)) = (segs.next(), segs.next())
            && unraw(&module.ident) == "flows"
        {
            self.0.insert(unraw(&flow.ident));
        }
        visit::visit_expr_path(self, node);
    }

    fn visit_macro(&mut self, m: &'ast Macro) {
        visit_macro_args(m, self);
    }
}

/// Collects `flows::<IDENT>` expression references in non-ignored test code,
/// ignoring comments, strings, `use` imports, and `#[ignore]` functions.
fn flow_refs(file: &File) -> BTreeSet<String> {
    let mut visitor = FlowRefs(BTreeSet::new());
    visitor.visit_file(file);
    visitor.0
}

#[test]
fn every_app_drives_every_ui_flow() {
    let ws = workspace();
    let flows = declared_flows(&ws.parse(Path::new(FLOWS_FILE)));
    let mut found = BTreeSet::new();
    for app in ws.packages.iter().filter(|p| p.is_app()) {
        let tests = app.dir.join("tests");
        let mut named = BTreeSet::new();
        let files = if ws.root.join(&tests).is_dir() {
            rust_files_under(&ws.root, &tests)
        } else {
            Vec::new()
        };
        for file in files {
            named.extend(flow_refs(&ws.parse(&file)));
        }
        for flow in flows.difference(&named) {
            found.insert(format!("{}: no test drives flows::{flow}", app.name));
        }
    }
    report(
        "7",
        "UI flow parity: every app's non-ignored tests reference every flow in crates/howl-ui/src/flows.rs",
        "Fix: drive the flow in a non-ignored test under apps/<app>/tests/ that asserts what the \
         user sees, and reference howl_ui::flows::<FLOW> there.",
        found,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_strings_imports_and_ignored_tests_do_not_satisfy_flow_refs() {
        let src = r#"
            /// Drives `flows::JOIN`.
            use howl_ui::flows::MUTE;

            fn helper() {
                let _ = howl_ui::flows::BAN;
            }

            #[test]
            #[ignore]
            fn ignored_test() {
                let _ = flows::PICTURE;
            }

            #[test]
            fn sample() {
                // flows::LEAVE
                let _ = "flows::CHAT_SEND";
                let _ = flows::FLOWS;
                helper();
                vec![flows::SHARE];
            }
        "#;
        let file = syn::parse_file(src).unwrap();
        let refs = flow_refs(&file);
        assert!(refs.contains("BAN"));
        assert!(refs.contains("SHARE"));
        for rejected in ["JOIN", "MUTE", "PICTURE", "LEAVE", "CHAT_SEND"] {
            assert!(!refs.contains(rejected), "{rejected} should not count");
        }
    }
}
