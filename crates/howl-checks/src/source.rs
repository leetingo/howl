//! The workspace as the checks read it: packages from one `cargo metadata`
//! run, and Rust files parsed into `syn` ASTs.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use cargo_metadata::camino::Utf8Path;
use cargo_metadata::{DependencyKind, MetadataCommand};
use proc_macro2::{Span, TokenStream, TokenTree};
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{
    Attribute, Block, Expr, File, Ident, Item, ItemUse, Lit, LitBool, LitStr, Macro, Meta,
    MetaList, Path as SynPath, Token, UnOp, UseTree, Visibility,
};
use walkdir::WalkDir;

pub struct Workspace {
    pub root: PathBuf,
    pub packages: Vec<Package>,
}

pub struct Package {
    pub name: String,
    pub dir: PathBuf,
    pub deps: Vec<Dep>,
    /// Each of its features, with what it turns on.
    pub features: Vec<(String, Vec<String>)>,
    /// `(kind, src_path)` of each Cargo target.
    pub targets: Vec<(String, PathBuf)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Normal,
    Dev,
    Build,
}

pub struct Dep {
    pub name: String,
    pub kind: Kind,
    pub path: Option<PathBuf>,
    pub features: Vec<String>,
}

pub struct Module {
    pub path: Vec<String>,
    pub file: PathBuf,
    pub is_test: bool,
    pub items: Vec<Item>,
}

pub const LIB_BIN: &[&str] = &["lib", "rlib", "dylib", "cdylib", "staticlib", "bin"];

impl Workspace {
    pub fn package(&self, name: &str) -> Option<&Package> {
        self.packages.iter().find(|p| p.name == name)
    }

    pub fn parse(&self, file: &Path) -> File {
        let text = std::fs::read_to_string(self.root.join(file))
            .unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        syn::parse_file(&text)
            .or_else(|_| syn::parse_file(&format!("fn __inc__() {{ {text} }}")))
            .unwrap_or_else(|e| panic!("{}: {e}", file.display()))
    }
}

/// Generated build and tool folders skipped when scanning a package for Rust
/// files. Every other folder, including other dot folders, is scanned.
const SKIP_DIRS: &[&str] = &["target", ".nsh", ".git"];

pub fn rust_files_under(root: &Path, dir: &Path) -> Vec<PathBuf> {
    WalkDir::new(root.join(dir))
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !SKIP_DIRS.iter().any(|skip| e.file_name() == *skip))
        .map(Result::unwrap)
        .filter(|e| !e.file_type().is_dir() && e.path().extension().is_some_and(|x| x == "rs"))
        .map(|e| e.path().strip_prefix(root).unwrap().to_path_buf())
        .collect()
}

impl Package {
    pub fn is_app(&self) -> bool {
        self.dir.starts_with("apps")
    }

    pub fn modules(&self, kinds: &[&str]) -> Vec<Module> {
        let (mut seen, mut out) = (BTreeSet::new(), Vec::new());
        for (_, src) in self
            .targets
            .iter()
            .filter(|(k, _)| kinds.contains(&k.as_str()))
        {
            for m in target_modules(src) {
                if seen.insert((m.file.clone(), m.path.clone())) {
                    out.push(m);
                }
            }
        }
        out
    }

    /// Every `.rs` file under `self.dir` (skipping `target`, `.nsh`, and
    /// `.git`), plus files reached by `#[path]` or `include!`.
    pub fn files(&self) -> Vec<(PathBuf, File)> {
        let ws = workspace();
        let (mut seen, mut out) = (BTreeSet::new(), Vec::new());
        let mut add = |p: PathBuf, out: &mut Vec<(PathBuf, File)>| {
            let p = clean_path(&p);
            if seen.insert(p.clone()) {
                out.push((p.clone(), ws.parse(&p)));
            }
        };
        for p in rust_files_under(&ws.root, &self.dir) {
            add(p, &mut out);
        }
        for (_, src) in &self.targets {
            target_modules(src)
                .into_iter()
                .for_each(|m| add(m.file, &mut out));
        }
        struct Inc(Vec<String>);
        impl<'ast> Visit<'ast> for Inc {
            fn visit_macro(&mut self, m: &'ast Macro) {
                if m.path.is_ident("include")
                    && let Ok(e) = m.parse_body::<Expr>()
                    && let Some(s) = eval_str_expr(&e)
                {
                    self.0.push(s);
                } else {
                    visit_macro_args(m, self);
                }
            }
        }
        let mut i = 0;
        while i < out.len() {
            let mut inc = Inc(Vec::new());
            inc.visit_file(&out[i].1);
            let dir = out[i].0.parent().unwrap().to_path_buf();
            inc.0.into_iter().for_each(|n| add(dir.join(n), &mut out));
            i += 1;
        }
        out
    }
}

/// One `cargo metadata` run for every check.
pub fn workspace() -> &'static Workspace {
    static WORKSPACE: OnceLock<Workspace> = OnceLock::new();
    WORKSPACE.get_or_init(load)
}

fn load() -> Workspace {
    let meta = MetadataCommand::new()
        .no_deps()
        .other_options(["--offline".to_owned()])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .exec()
        .expect("cargo metadata");
    let root = meta.workspace_root.into_std_path_buf();
    let rel = |p: &Utf8Path| {
        p.as_std_path()
            .strip_prefix(&root)
            .unwrap_or(p.as_std_path())
            .to_path_buf()
    };
    let packages = meta
        .packages
        .iter()
        .map(|p| Package {
            name: p.name.to_string(),
            dir: rel(p.manifest_path.parent().unwrap()),
            deps: p
                .dependencies
                .iter()
                .map(|d| Dep {
                    name: d.name.clone(),
                    kind: match d.kind {
                        DependencyKind::Development => Kind::Dev,
                        DependencyKind::Build => Kind::Build,
                        _ => Kind::Normal,
                    },
                    path: d.path.as_deref().map(rel),
                    features: d.features.clone(),
                })
                .collect(),
            features: p.features.clone().into_iter().collect(),
            targets: p
                .targets
                .iter()
                .map(|t| (t.kind[0].to_string(), rel(&t.src_path)))
                .collect(),
        })
        .collect();
    Workspace { root, packages }
}

pub fn clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

pub fn unraw(id: &Ident) -> String {
    let s = id.to_string();
    s.strip_prefix("r#").unwrap_or(&s).to_owned()
}

pub fn span_line(span: Span) -> usize {
    span.start().line
}
pub fn is_pub(v: &Visibility) -> bool {
    matches!(v, Visibility::Public(_))
}

pub fn meta_list(l: &MetaList) -> Vec<Meta> {
    let p = l.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated);
    p.map(|p| p.into_iter().collect()).unwrap_or_default()
}

pub fn cfg_meta(attr: &Attribute) -> Option<Meta> {
    let Meta::List(l) = &attr.meta else {
        return None;
    };
    if !l.path.is_ident("cfg") {
        return None;
    }
    if let Ok(b) = syn::parse2::<LitBool>(l.tokens.clone()) {
        return syn::parse_str(if b.value { "all()" } else { "any()" }).ok();
    }
    syn::parse2(l.tokens.clone()).ok()
}

pub fn cfg_attr_parts(attr: &Attribute) -> Option<(Meta, Vec<Meta>)> {
    let Meta::List(l) = &attr.meta else {
        return None;
    };
    let mut ms = l.path.is_ident("cfg_attr").then(|| meta_list(l))?;
    (!ms.is_empty()).then(|| (ms.remove(0), ms))
}

/// Evaluates a `cfg` that holds on every target or on none, such as
/// `any()` or `not(all())`. Any other predicate gives `None`.
fn eval_cfg(meta: &Meta) -> Option<bool> {
    let Meta::List(l) = meta else { return None };
    let args = meta_list(l);
    match unraw(l.path.get_ident()?).as_str() {
        name @ ("all" | "any") => {
            let short = name == "any";
            let vals: Vec<_> = args.iter().map(eval_cfg).collect();
            if vals.contains(&Some(short)) {
                return Some(short);
            }
            vals.iter().all(Option::is_some).then_some(!short)
        }
        "not" if args.len() == 1 => eval_cfg(&args[0]).map(|b| !b),
        _ => None,
    }
}

/// Whether `attrs` hold a `cfg` that is false on every target.
fn cfg_off(attrs: &[Attribute]) -> bool {
    attrs
        .iter()
        .filter_map(cfg_meta)
        .any(|m| eval_cfg(&m) == Some(false))
}

pub fn eval_str_expr(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Lit(l) => match &l.lit {
            Lit::Str(s) => Some(s.value()),
            Lit::Char(c) => Some(c.value().to_string()),
            Lit::Int(i) => i.base10_parse::<u128>().ok().map(|n| n.to_string()),
            Lit::Float(f) => f.base10_parse::<f64>().ok().map(|n| n.to_string()),
            Lit::Bool(b) => Some(b.value().to_string()),
            _ => None,
        },
        Expr::Unary(u) if matches!(u.op, UnOp::Neg(_)) => {
            Some(format!("-{}", eval_str_expr(&u.expr)?))
        }
        Expr::Group(g) => eval_str_expr(&g.expr),
        Expr::Paren(p) => eval_str_expr(&p.expr),
        Expr::Macro(m) if m.mac.path.is_ident("concat") => eval_concat(&m.mac),
        _ => None,
    }
}

pub fn eval_concat(mac: &Macro) -> Option<String> {
    let args = mac
        .parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated)
        .ok()?;
    args.iter().map(eval_str_expr).collect()
}

pub type Leaf = (Vec<String>, Option<String>);

pub fn use_leaves(tree: &UseTree) -> Vec<Leaf> {
    fn go(tree: &UseTree, pfx: &mut Vec<String>, out: &mut Vec<Leaf>) {
        let mut emit = |s: String, alias| {
            let mut p = pfx.clone();
            if s != "self" || p.is_empty() {
                p.push(s);
            }
            out.push((p, alias));
        };
        match tree {
            UseTree::Path(p) => {
                pfx.push(unraw(&p.ident));
                go(&p.tree, pfx, out);
                pfx.pop();
            }
            UseTree::Name(n) => emit(unraw(&n.ident), None),
            UseTree::Rename(r) => emit(unraw(&r.ident), Some(unraw(&r.rename))),
            UseTree::Glob(_) => emit("*".to_owned(), None),
            UseTree::Group(g) => g.items.iter().for_each(|i| go(i, pfx, out)),
        }
    }
    let mut out = Vec::new();
    go(tree, &mut Vec::new(), &mut out);
    out
}

pub fn path_segments(path: &SynPath) -> Vec<String> {
    path.segments.iter().map(|s| unraw(&s.ident)).collect()
}

/// Visits what is in `mac` as Rust, or, where a macro's own grammar is no
/// Rust, each string in it but its attributes', which hold its doc comments:
/// a table of words must not pass unread.
pub fn visit_macro_args<V: for<'a> Visit<'a>>(mac: &Macro, v: &mut V) {
    if mac.path.is_ident("stringify") {
        return;
    }
    if let Ok(args) = mac.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated) {
        args.iter().for_each(|e| v.visit_expr(e));
    } else if let Ok(file) = syn::parse2::<File>(mac.tokens.clone()) {
        v.visit_file(&file);
    } else if let Ok(stmts) = mac.parse_body_with(Block::parse_within) {
        stmts.iter().for_each(|s| v.visit_stmt(s));
    } else {
        visit_strings(mac.tokens.clone(), v);
    }
}

fn visit_strings<V: for<'a> Visit<'a>>(tokens: TokenStream, v: &mut V) {
    let mut attribute = false;
    for token in tokens {
        let after_hash = std::mem::replace(
            &mut attribute,
            matches!(&token, TokenTree::Punct(p) if p.as_char() == '#'),
        );
        match token {
            TokenTree::Group(_) if after_hash => {}
            TokenTree::Group(g) => visit_strings(g.stream(), v),
            TokenTree::Literal(l) => {
                if let Ok(s) = syn::parse2::<LitStr>(TokenTree::from(l).into()) {
                    v.visit_lit_str(&s);
                }
            }
            TokenTree::Ident(_) | TokenTree::Punct(_) => {}
        }
    }
}

struct PathCollector(Vec<Vec<String>>);

impl<'ast> Visit<'ast> for PathCollector {
    fn visit_attribute(&mut self, _: &'ast Attribute) {}
    fn visit_item_use(&mut self, u: &'ast ItemUse) {
        self.0
            .extend(use_leaves(&u.tree).into_iter().map(|(s, _)| s));
    }
    fn visit_path(&mut self, p: &'ast SynPath) {
        let s = path_segments(p);
        if s.len() >= 2 {
            self.0.push(s);
        }
        visit::visit_path(self, p);
    }
    fn visit_macro(&mut self, m: &'ast Macro) {
        visit_macro_args(m, self);
    }
}

pub fn collect_paths(items: &[Item]) -> Vec<Vec<String>> {
    let mut c = PathCollector(Vec::new());
    items.iter().for_each(|i| c.visit_item(i));
    c.0
}

/// The modules of a crate root, or of any module file under it.
pub fn target_modules(src: &Path) -> Vec<Module> {
    let mut w = Walker(workspace(), Vec::new());
    let file = clean_path(src);
    let dir = file.parent().unwrap().to_path_buf();
    // A crate root's and a mod.rs's modules sit beside the file; any other
    // module file's sit in the folder of its name.
    let root = file.ends_with("mod.rs")
        || w.0.packages.iter().any(|p| {
            p.targets
                .iter()
                .any(|(_, target)| clean_path(target) == file)
        });
    let children = if root {
        dir.clone()
    } else {
        dir.join(file.file_stem().unwrap())
    };
    let parsed = w.0.parse(&file);
    let off = cfg_off(&parsed.attrs);
    w.go(Vec::new(), file, children, dir, false, off, parsed.items);
    w.1
}

fn path_attr(attrs: &[Attribute], file: &Path) -> Option<String> {
    fn has_path(meta: &Meta) -> bool {
        match meta {
            Meta::NameValue(nv) => nv.path.is_ident("path"),
            Meta::List(l) if l.path.is_ident("cfg_attr") => {
                meta_list(l).iter().skip(1).any(has_path)
            }
            _ => false,
        }
    }
    for attr in attrs {
        if attr.path().is_ident("path")
            && let Ok(nv) = attr.meta.require_name_value()
        {
            return eval_str_expr(&nv.value);
        }
        if let Some((_, ms)) = cfg_attr_parts(attr)
            && ms.iter().any(has_path)
        {
            panic!(
                "{}: a module's file in #[cfg_attr(.., path = ..)]; crates/howl-checks reads only a plain #[path]",
                file.display()
            );
        }
    }
    None
}

struct Walker<'a>(&'a Workspace, Vec<Module>);

impl Walker<'_> {
    #[allow(clippy::too_many_arguments)]
    fn go(
        &mut self,
        path: Vec<String>,
        file: PathBuf,
        ch: PathBuf,
        pa: PathBuf,
        is_test: bool,
        off: bool,
        mut items: Vec<Item>,
    ) {
        for item in &mut items {
            let Item::Mod(m) = item else { continue };
            let ov = path_attr(&m.attrs, &file);
            // A module that no target builds may name a file that is not there.
            let off = off || cfg_off(&m.attrs);
            let ctest = is_test
                || m.attrs
                    .iter()
                    .filter_map(cfg_meta)
                    .any(|m| matches!(m, Meta::Path(p) if p.is_ident("test")));
            let name = unraw(&m.ident);
            let mut child = path.clone();
            child.push(name.clone());
            if let Some((_, inner)) = &mut m.content {
                let dir = clean_path(&ov.map_or_else(|| ch.join(&name), |p| pa.join(p)));
                self.go(
                    child,
                    file.clone(),
                    dir.clone(),
                    dir,
                    ctest,
                    off,
                    std::mem::take(inner),
                );
                continue;
            }
            if off {
                continue;
            }
            let (f, d, np) = if let Some(p) = ov {
                let f = clean_path(&pa.join(p));
                let d = f.parent().unwrap().to_path_buf();
                (f, d.clone(), d)
            } else {
                let (own, d) = (
                    clean_path(&ch.join(format!("{name}.rs"))),
                    clean_path(&ch.join(&name)),
                );
                let f = if self.0.root.join(&own).exists() {
                    own
                } else {
                    clean_path(&d.join("mod.rs"))
                };
                (f.clone(), d, f.parent().unwrap().to_path_buf())
            };
            let parsed = self.0.parse(&f);
            let off = cfg_off(&parsed.attrs);
            self.go(child, f, d, np, ctest, off, parsed.items);
        }
        self.1.push(Module {
            path,
            file,
            is_test,
            items,
        });
    }
}

pub fn report(rule: &str, text: &str, fix: &str, found: BTreeSet<String>) {
    let list: Vec<String> = found.into_iter().map(|f| format!("  {f}")).collect();
    assert!(
        list.is_empty(),
        "Rule {rule} ({text})\n{fix}\n{}",
        list.join("\n")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn file_walk_scans_normal_and_unlisted_dot_folders_but_skips_generated_ones() {
        let root = std::env::temp_dir().join(format!("howl-checks-walk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _guard = Cleanup(root.clone());
        let pkg = Path::new("pkg");
        for rel in [
            "pkg/src/a.rs",
            "pkg/.extra/b.rs",
            "pkg/.nsh/generated.rs",
            "pkg/.git/hook.rs",
            "pkg/target/out.rs",
        ] {
            let full = root.join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, "").unwrap();
        }
        let mut found = rust_files_under(&root, pkg);
        found.sort();
        assert_eq!(
            found,
            vec![
                PathBuf::from("pkg/.extra/b.rs"),
                PathBuf::from("pkg/src/a.rs")
            ]
        );
    }
}
