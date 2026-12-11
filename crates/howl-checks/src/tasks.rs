//! Rule 8: every task of the apps and of howl-ui names its kind through
//! `howl_ui::task`. A bare `spawn` or `set_timeout` ends with the owner
//! current as it starts, which a press that closes its view, or an effect
//! or a bar's binding that runs again, disposes before the task's await
//! returns.

use std::collections::BTreeSet;
use std::path::Path;

use syn::visit::{self, Visit};
use syn::{Expr, ExprCall, Macro};

use crate::source::{LIB_BIN, report, span_line, unraw, visit_macro_args, workspace};

const BARE: &[&str] = &["spawn", "set_timeout"];
const HOME: &str = "crates/howl-ui/src/task.rs";

struct Bare(Vec<(usize, String)>);

impl<'ast> Visit<'ast> for Bare {
    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if let Expr::Path(p) = &*call.func {
            let segs: Vec<_> = p.path.segments.iter().map(|s| unraw(&s.ident)).collect();
            let last = segs.last().unwrap();
            // `std::thread::spawn` and the like are no tasks of a view.
            if BARE.contains(&last.as_str()) && (segs.len() == 1 || segs[0] == "nsh_core") {
                let l = span_line(p.path.segments.last().unwrap().ident.span());
                self.0.push((l, last.clone()));
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_macro(&mut self, m: &'ast Macro) {
        visit_macro_args(m, self);
    }
}

#[test]
fn every_task_names_its_kind() {
    let ws = workspace();
    let mut found = BTreeSet::new();
    let packages = ws
        .packages
        .iter()
        .filter(|p| p.is_app() || p.name == "howl-ui");
    for package in packages {
        for m in package.modules(LIB_BIN).into_iter().filter(|m| !m.is_test) {
            if m.file == Path::new(HOME) {
                continue;
            }
            let mut bare = Bare(Vec::new());
            m.items.iter().for_each(|i| bare.visit_item(i));
            for (l, name) in bare.0 {
                found.insert(format!("{}:{l} {name}(..)", m.file.display()));
            }
        }
    }
    report(
        "8",
        "Tasks name their kind: no bare spawn or set_timeout in the apps or howl-ui",
        "Fix: start work that ends in the core or the app's state (a question's answer, a \
         system prompt, a notice's timer) with howl_ui::task::outlive, and work that writes \
         only its own view's signals with howl_ui::task::owned.",
        found,
    );
}
