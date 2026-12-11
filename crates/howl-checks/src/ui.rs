//! Rule 5: one source of truth for UI tokens, words and terminology.

use std::collections::{BTreeMap, BTreeSet};

use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{
    Attribute, Block, Expr, ExprCall, ExprMethodCall, ExprStruct, Item, Lit, LitStr, Macro, Path,
    Stmt, Token,
};

use crate::source::{
    LIB_BIN, Module, eval_concat, eval_str_expr, report, span_line, unraw, use_leaves,
    visit_macro_args, workspace,
};

const RETIRED: &[(&str, &[&str], &str)] = &[
    ("闭听", &[], "关闭声音 / 已关闭声音 / 打开声音"),
    ("开麦", &[], "取消闭麦"),
    ("离开语音", &[], "离开"),
    ("静音", &["只对我静音"], "闭麦 / 已闭麦 / 取消闭麦"),
];
const COLOR_FUNCS: &[&str] = &["rgba", "rgb", "hsla", "hsl"];
const UNITS: &[&str] = &["px", "pt", "points"];
const METRIC_METHODS: &[&str] = &[
    "p",
    "px",
    "py",
    "pt",
    "pb",
    "pl",
    "pr",
    "m",
    "mx",
    "my",
    "mt",
    "mb",
    "ml",
    "mr",
    "gap",
    "gap_x",
    "gap_y",
    "text_size",
    "font_size",
    "line_height",
    "letter_spacing",
];
const UI_TEXT_SINKS: &[&str] = &[
    "text",
    "label",
    "accessibility_label",
    "placeholder",
    "title",
    "tooltip",
];
const NON_UI_SINKS: &[&str] = &[
    "expect",
    "panic",
    "unreachable",
    "todo",
    "unimplemented",
    "assert",
    "assert_eq",
    "assert_ne",
    "debug_assert",
    "eprintln",
    "println",
    "font_family",
    "join",
    "replace",
    "fill_svg",
    "stroke_svg",
    "test_id",
    "id",
    "parent",
    "var",
    "env",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sink {
    Unknown,
    Ui,
    NotUi,
}

fn hex_color(s: &str) -> bool {
    let Some(h) = s.strip_prefix('#') else {
        return false;
    };
    matches!(h.len(), 3 | 4 | 6 | 8) && h.bytes().all(|b| b.is_ascii_hexdigit())
}

fn cjk(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '\u{3000}'..='\u{303F}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{FF01}'..='\u{FF5E}'))
}

fn sink_of(name: &str) -> Option<Sink> {
    if NON_UI_SINKS.contains(&name) {
        Some(Sink::NotUi)
    } else if UI_TEXT_SINKS.contains(&name) {
        Some(Sink::Ui)
    } else {
        None
    }
}

fn sink_of_path(path: &Path) -> Option<Sink> {
    let last = unraw(&path.segments.last()?.ident);
    let n = path.segments.len();
    let menu = last == "new" && n >= 2 && unraw(&path.segments[n - 2].ident) == "MenuItem";
    sink_of(&last).or(menu.then_some(Sink::Ui))
}

fn find_nonzero(expr: &Expr, consts: &BTreeSet<String>) -> Option<(usize, String)> {
    match expr {
        Expr::Lit(l) => match &l.lit {
            Lit::Int(i) if i.base10_parse::<u128>().map_or(true, |n| n != 0) => {
                Some((span_line(i.span()), i.to_string()))
            }
            Lit::Float(f) if f.base10_parse::<f64>().map_or(true, |n| n != 0.0) => {
                Some((span_line(f.span()), f.to_string()))
            }
            _ => None,
        },
        Expr::Path(p) if p.qself.is_none() && p.path.segments.len() == 1 => {
            let n = unraw(&p.path.segments[0].ident);
            consts
                .contains(&n)
                .then(|| (span_line(p.path.segments[0].ident.span()), n))
        }
        Expr::Unary(u) => find_nonzero(&u.expr, consts),
        Expr::Paren(p) => find_nonzero(&p.expr, consts),
        Expr::Group(g) => find_nonzero(&g.expr, consts),
        Expr::Cast(c) => find_nonzero(&c.expr, consts),
        Expr::Call(c) => c.args.iter().find_map(|a| find_nonzero(a, consts)),
        Expr::Binary(b) => find_nonzero(&b.left, consts).or_else(|| find_nonzero(&b.right, consts)),
        _ => None,
    }
}

struct UiVisitor {
    ctx: Sink,
    colors: BTreeSet<String>,
    num_consts: BTreeSet<String>,
    str_consts: BTreeMap<String, (usize, String)>,
    locals: BTreeMap<String, (usize, String, u8)>,
    strings: Vec<(usize, String, Sink)>,
    values: Vec<(usize, String)>,
}

impl UiVisitor {
    fn run(items: &[Item]) -> Self {
        let mut v = Self {
            ctx: Sink::Unknown,
            colors: COLOR_FUNCS.iter().map(|&s| s.to_owned()).collect(),
            num_consts: BTreeSet::new(),
            str_consts: BTreeMap::new(),
            locals: BTreeMap::new(),
            strings: Vec::new(),
            values: Vec::new(),
        };
        let empty = BTreeSet::new();
        for item in items {
            if let Item::Use(u) = item {
                for (s, alias) in use_leaves(&u.tree) {
                    if let Some(a) = alias
                        && s.last().is_some_and(|l| COLOR_FUNCS.contains(&l.as_str()))
                    {
                        v.colors.insert(a);
                    }
                }
            } else if let Item::Const(c) = item {
                let n = unraw(&c.ident);
                if let Some((l, lit)) = find_nonzero(&c.expr, &empty) {
                    // Another file reads a pub constant by path, past the
                    // per-file names, so a float constant counts where it
                    // is written.
                    if matches!(&*c.ty, syn::Type::Path(t) if t.path.is_ident("f32") || t.path.is_ident("f64"))
                    {
                        v.values
                            .push((l, format!("number `{lit}` in constant `{n}`")));
                    }
                    v.num_consts.insert(n);
                } else if let Some(s) = eval_str_expr(&c.expr) {
                    v.str_consts.insert(n, (span_line(c.ident.span()), s));
                }
            }
        }
        items.iter().for_each(|i| v.visit_item(i));
        v
    }

    fn record(&mut self, line: usize, s: String, ctx: Sink) {
        if hex_color(&s) {
            self.values.push((line, format!("hex color {s:?}")));
        } else if ctx != Sink::NotUi && cjk(&s)
            || ctx == Sink::Ui && s.chars().any(char::is_alphabetic)
        {
            self.values
                .push((line, format!("user-visible string {s:?}")));
        }
        self.strings.push((line, s, ctx));
    }

    fn visit_args(&mut self, next: Sink, args: &Punctuated<Expr, Token![,]>) {
        let prev = std::mem::replace(&mut self.ctx, next);
        for arg in args {
            if next == Sink::Ui
                && let Expr::Path(p) = arg
                && p.qself.is_none()
                && p.path.segments.len() == 1
                && let Some((l, s)) = self
                    .str_consts
                    .get(&unraw(&p.path.segments[0].ident))
                    .cloned()
            {
                self.record(l, s, Sink::Ui);
            }
            self.visit_expr(arg);
        }
        self.ctx = prev;
    }
}

impl<'ast> Visit<'ast> for UiVisitor {
    fn visit_attribute(&mut self, _: &'ast Attribute) {}

    fn visit_block(&mut self, block: &'ast Block) {
        let mut added = Vec::new();
        for stmt in &block.stmts {
            if let Stmt::Item(Item::Const(c)) = stmt
                && let Some(s) = eval_str_expr(&c.expr)
            {
                let n = unraw(&c.ident);
                self.locals
                    .insert(n.clone(), (span_line(c.ident.span()), s, 0));
                added.push(n);
            } else {
                self.visit_stmt(stmt);
            }
        }
        for n in added {
            if let Some((l, s, f)) = self.locals.remove(&n) {
                self.record(l, s, if f == 1 { Sink::NotUi } else { self.ctx });
            }
        }
    }

    fn visit_path(&mut self, p: &'ast Path) {
        if p.segments.len() == 1
            && let Some(e) = self.locals.get_mut(&unraw(&p.segments[0].ident))
        {
            e.2 |= if self.ctx == Sink::NotUi { 1 } else { 2 };
        }
        visit::visit_path(self, p);
    }

    fn visit_expr_struct(&mut self, s: &'ast ExprStruct) {
        if let Some(last) = s.path.segments.last() {
            let l = span_line(last.ident.span());
            match unraw(&last.ident).as_str() {
                "Rgba" => self.values.push((l, "color literal `Rgba`".to_owned())),
                "Font" => self
                    .values
                    .push((l, "font literal `Font { .. }`".to_owned())),
                _ => {}
            }
        }
        visit::visit_expr_struct(self, s);
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        let mut next = self.ctx;
        if let Expr::Path(p) = &*call.func {
            let segs: Vec<_> = p.path.segments.iter().map(|s| unraw(&s.ident)).collect();
            let l = p
                .path
                .segments
                .last()
                .map_or(0, |s| span_line(s.ident.span()));
            if let Some(last) = segs.last() {
                let rgba = segs.len() >= 2
                    && segs[segs.len() - 2] == "Rgba"
                    && (last == "new" || last.starts_with("from") || last.starts_with("rgb"));
                // A color function goes bare or through its module;
                // through a type, as `ImageSrc::rgba`, it makes no color.
                let typed = segs.len() >= 2 && segs[segs.len() - 2].starts_with(char::is_uppercase);
                if (self.colors.contains(last) && !typed) || rgba {
                    self.values.push((l, format!("color literal `{last}`")));
                }
                // A length reaches the layout through its unit, whichever
                // method takes it, so the unit is where a number shows.
                if UNITS.contains(&last.as_str())
                    && let Some((l, n)) = call
                        .args
                        .iter()
                        .find_map(|a| find_nonzero(a, &self.num_consts))
                {
                    self.values
                        .push((l, format!("number `{n}` in `{last}(..)`")));
                }
            }
            if let Some(s) = sink_of_path(&p.path) {
                next = s;
            }
        }
        self.visit_args(next, &call.args);
    }

    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        self.visit_expr(&call.receiver);
        let name = unraw(&call.method);
        if METRIC_METHODS.contains(&name.as_str())
            && let Some((l, n)) = call
                .args
                .iter()
                .find_map(|a| find_nonzero(a, &self.num_consts))
        {
            self.values
                .push((l, format!("number `{n}` in `.{name}(..)`")));
        }
        self.visit_args(sink_of(&name).unwrap_or(self.ctx), &call.args);
    }

    fn visit_macro(&mut self, mac: &'ast Macro) {
        if mac.path.is_ident("stringify") {
            return;
        }
        if mac.path.is_ident("concat")
            && let Some(s) = eval_concat(mac)
        {
            self.record(span_line(mac.bang_token.span), s, self.ctx);
            return;
        }
        let next = sink_of_path(&mac.path).unwrap_or(self.ctx);
        let prev = std::mem::replace(&mut self.ctx, next);
        visit_macro_args(mac, self);
        self.ctx = prev;
    }

    fn visit_lit_str(&mut self, lit: &'ast LitStr) {
        let val = lit.value();
        if self.ctx == Sink::NotUi {
            for (n, e) in &mut self.locals {
                if val.contains(&format!("{{{n}}}")) || val.contains(&format!("{{{n}:")) {
                    e.2 |= 1;
                }
            }
        }
        self.record(span_line(lit.span()), val, self.ctx);
    }
}

fn ui_modules() -> Vec<Module> {
    let pkgs = workspace()
        .packages
        .iter()
        .filter(|p| p.is_app() || p.name == "howl-ui");
    pkgs.flat_map(|p| p.modules(LIB_BIN))
        .filter(|m| !m.is_test)
        .collect()
}

#[test]
fn no_retired_words_in_ui_strings() {
    let mut found = BTreeSet::new();
    for m in ui_modules() {
        for (at, s, ctx) in UiVisitor::run(&m.items).strings {
            if ctx == Sink::NotUi {
                continue;
            }
            for (word, phrases, now) in RETIRED {
                if phrases
                    .iter()
                    .fold(s.clone(), |a, p| a.replace(p, ""))
                    .contains(word)
                {
                    found.insert(format!(
                        "{}:{at} {word:?} in {s:?}; now {now}",
                        m.file.display()
                    ));
                }
            }
        }
    }
    report(
        "5b",
        "UI terminology: no retired word in howl-ui or an app",
        "Fix: use the current word.",
        found,
    );
}

#[test]
fn apps_take_tokens_and_words_from_howl_ui() {
    let mut found = BTreeSet::new();
    for m in ui_modules()
        .into_iter()
        .filter(|m| m.file.starts_with("apps"))
    {
        for (at, w) in UiVisitor::run(&m.items).values {
            found.insert(format!("{}:{at} {w}", m.file.display()));
        }
    }
    report(
        "5a",
        "UI single source of truth: apps hold no color, length, font size or spacing value and no user-visible string",
        "Fix: move the value or the words into crates/howl-ui and use them from there.",
        found,
    );
}

#[test]
fn apps_make_text_fields_with_theme_field() {
    let mut found = BTreeSet::new();
    for m in ui_modules()
        .into_iter()
        .filter(|m| m.file.starts_with("apps"))
    {
        // A field made without `theme::field` keeps the platform's
        // placeholder gray.
        let mut v = Calls("input", Vec::new());
        m.items.iter().for_each(|i| v.visit_item(i));
        for at in v.1 {
            found.insert(format!("{}:{at} input()", m.file.display()));
        }
    }
    report(
        "5c",
        "UI fields: apps make every text field with howl_ui::theme::field, whose placeholder keeps 4.5:1",
        "Fix: call theme::field() in place of input().",
        found,
    );
}

/// Finds calls of a function named `name` with no arguments.
struct Calls(&'static str, Vec<usize>);

impl<'ast> Visit<'ast> for Calls {
    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if let Expr::Path(p) = &*call.func
            && call.args.is_empty()
            && p.path.segments.last().is_some_and(|s| s.ident == self.0)
        {
            self.1.push(span_line(p.path.segments[0].ident.span()));
        }
        visit::visit_expr_call(self, call);
    }
}

#[test]
fn the_phone_makes_menu_keys_with_parts_menu_key() {
    let mut found = BTreeSet::new();
    for m in ui_modules()
        .into_iter()
        .filter(|m| m.file.starts_with("apps/mobile"))
    {
        let mut v = Calls("menu_button", Vec::new());
        m.items.iter().for_each(|i| v.visit_item(i));
        for at in v.1 {
            found.insert(format!("{}:{at} menu_button()", m.file.display()));
        }
    }
    report(
        "5d",
        "Phone menus: every menu key opens its menu when the finger lifts; nsh_base::menu_button opens on touch-down on iOS",
        "Fix: call parts::menu_key() in place of menu_button().",
        found,
    );
}
