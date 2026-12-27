//! Rule 2: no cyclic module dependencies inside a crate. A module may use
//! the modules above it and the crate root.

use std::collections::{BTreeMap, BTreeSet};

use syn::Item;

use crate::source::{
    LIB_BIN, Module, collect_paths, is_pub, report, target_modules, unraw, use_leaves, workspace,
};

type ModPath = Vec<String>;

struct Crate {
    known: BTreeSet<ModPath>,
    root_names: BTreeMap<String, ModPath>,
}

impl Crate {
    fn absolute(cur: &[String], raw: &[String]) -> Option<ModPath> {
        let (mut base, rest) = match raw.first()?.as_str() {
            "crate" => (Vec::new(), &raw[1..]),
            "self" => (cur.to_vec(), &raw[1..]),
            "super" => {
                let ups = raw.iter().take_while(|s| *s == "super").count();
                (
                    cur.get(..cur.len().checked_sub(ups)?)?.to_vec(),
                    &raw[ups..],
                )
            }
            _ => return None,
        };
        base.extend(rest.iter().cloned());
        Some(base)
    }

    fn resolve(&self, cur: &[String], raw: &[String], globs: &[ModPath]) -> Option<ModPath> {
        let full = Self::absolute(cur, raw).or_else(|| {
            let first = raw.first()?;
            let base = std::iter::once(cur)
                .chain(globs.iter().map(Vec::as_slice))
                .find(|b| {
                    self.known
                        .contains(&[b, std::slice::from_ref(first)].concat())
                })?;
            Some([base, raw].concat())
        })?;
        if let Some(first) = full.first()
            && !self.known.contains(&vec![first.clone()])
        {
            return self.root_names.get(first).cloned();
        }
        (1..=full.len())
            .rev()
            .map(|n| full[..n].to_vec())
            .find(|m| self.known.contains(m))
    }

    fn edges(&self, m: &Module) -> BTreeSet<ModPath> {
        let all = collect_paths(&m.items);
        let globs: Vec<ModPath> = all
            .iter()
            .filter_map(|p| p.strip_suffix(&["*".to_owned()]))
            .filter_map(|p| Self::absolute(&m.path, p).or_else(|| self.resolve(&m.path, p, &[])))
            .collect();
        all.iter()
            .filter_map(|s| self.resolve(&m.path, s, &globs))
            .filter(|to| !m.path.starts_with(to))
            .collect()
    }
}

fn item_names(items: &[Item], pub_only: bool, include_uses: bool) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        let pair = match item {
            Item::Struct(i) => Some((&i.vis, &i.ident)),
            Item::Enum(i) => Some((&i.vis, &i.ident)),
            Item::Trait(i) => Some((&i.vis, &i.ident)),
            Item::Fn(i) => Some((&i.vis, &i.sig.ident)),
            Item::Const(i) => Some((&i.vis, &i.ident)),
            Item::Static(i) => Some((&i.vis, &i.ident)),
            Item::Type(i) => Some((&i.vis, &i.ident)),
            Item::Union(i) => Some((&i.vis, &i.ident)),
            Item::Mod(i) => Some((&i.vis, &i.ident)),
            Item::Use(u) if include_uses && (!pub_only || is_pub(&u.vis)) => {
                for (s, a) in use_leaves(&u.tree) {
                    if let Some(n) = a.or_else(|| s.last().cloned())
                        && n != "*"
                    {
                        out.push(n);
                    }
                }
                None
            }
            _ => None,
        };
        if let Some((v, id)) = pair
            && (!pub_only || is_pub(v))
        {
            out.push(unraw(id));
        }
    }
    out
}

fn cycles(graph: &BTreeMap<ModPath, BTreeSet<ModPath>>) -> BTreeSet<String> {
    fn visit<'a>(
        n: &'a ModPath,
        g: &'a BTreeMap<ModPath, BTreeSet<ModPath>>,
        done: &mut BTreeSet<&'a ModPath>,
        stack: &mut Vec<&'a ModPath>,
        out: &mut BTreeSet<String>,
    ) {
        stack.push(n);
        for next in g.get(n).into_iter().flatten() {
            if let Some(at) = stack.iter().position(|x| *x == next) {
                let mut cycle: Vec<_> = stack[at..].iter().map(|p| p.join("::")).collect();
                let min = (0..cycle.len()).min_by_key(|&i| &cycle[i]).unwrap();
                cycle.rotate_left(min);
                cycle.push(cycle[0].clone());
                out.insert(cycle.join(" -> "));
            } else if !done.contains(next) {
                visit(next, g, done, stack, out);
            }
        }
        stack.pop();
        done.insert(n);
    }
    let (mut done, mut out) = (BTreeSet::new(), BTreeSet::new());
    for node in graph.keys() {
        if !done.contains(node) {
            visit(node, graph, &mut done, &mut Vec::new(), &mut out);
        }
    }
    out
}

#[test]
fn no_module_cycles_inside_a_crate() {
    let mut found = BTreeSet::new();
    for p in &workspace().packages {
        for (kind, src) in p
            .targets
            .iter()
            .filter(|(k, ..)| LIB_BIN.contains(&k.as_str()))
        {
            let modules = target_modules(src);
            let inner = || modules.iter().filter(|m| !m.path.is_empty() && !m.is_test);
            let mut krate = Crate {
                known: inner().map(|m| m.path.clone()).collect(),
                root_names: BTreeMap::new(),
            };
            if let Some(root) = modules.iter().find(|m| m.path.is_empty()) {
                let own: BTreeSet<_> = item_names(&root.items, false, false).into_iter().collect();
                for item in &root.items {
                    let Item::Use(u) = item else { continue };
                    for (segs, alias) in use_leaves(&u.tree) {
                        if let Some(pfx) = segs.strip_suffix(&["*".to_owned()]) {
                            if let Some(from) = krate.resolve(&[], pfx, &[])
                                && let Some(tm) = modules.iter().find(|m| m.path == from)
                            {
                                for exp in item_names(&tm.items, true, true) {
                                    if !own.contains(&exp) {
                                        krate.root_names.insert(exp, from.clone());
                                    }
                                }
                            }
                        } else if let Some(from) = krate.resolve(&[], &segs, &[]) {
                            let name = alias.unwrap_or_else(|| segs.last().unwrap().clone());
                            if !own.contains(&name) {
                                krate.root_names.insert(name, from);
                            }
                        }
                    }
                }
            }
            let graph = inner().map(|m| (m.path.clone(), krate.edges(m))).collect();
            for cycle in cycles(&graph) {
                found.insert(format!("{} ({kind}): {cycle}", p.name));
            }
        }
    }
    report(
        "2",
        "module cycles: the modules inside a crate form an acyclic graph",
        "Fix: break the cycle: move the shared types into a lower module, or pass data or \
         callbacks down instead of importing back up.",
        found,
    );
}
