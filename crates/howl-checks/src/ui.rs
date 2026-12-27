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
    (
        "静音",
        &["只对我静音", "共享静音"],
        "闭麦 / 已闭麦 / 取消闭麦",
    ),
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
fn the_words_of_a_table_macro_are_read() {
    let table = r#"words! { /** 静音 */ MUTE: "闭听", "Mute"; }
        formatters! { said(who: &str => "Ann") => "{who} 开麦", "{who}"; }"#;
    let read = UiVisitor::run(&syn::parse_file(table).unwrap().items).strings;
    let read: Vec<_> = read.iter().map(|(at, s, _)| (*at, s.as_str())).collect();
    let words = [
        (1, "闭听"),
        (1, "Mute"),
        (2, "Ann"),
        (2, "{who} 开麦"),
        (2, "{who}"),
    ];
    assert_eq!(read, words);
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
        // placeholder gray, and the system corrects a name typed in it.
        let mut v = Calls("input", Vec::new());
        m.items.iter().for_each(|i| v.visit_item(i));
        for at in v.1 {
            found.insert(format!("{}:{at} input()", m.file.display()));
        }
    }
    report(
        "5c",
        "UI fields: apps make every text field with howl_ui::theme::field, whose placeholder keeps 4.5:1 and which corrects nothing unless asked",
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

/// What takes the style of a state, or of a part of a component, from a
/// closure that runs once, as the view is made.
fn styles_once(method: &str) -> bool {
    const STATES: &[&str] = &[
        "hover",
        "active",
        "focus",
        "focus_within",
        "focus_visible",
        "group_hover",
        "group_active",
        "group_focus_visible",
    ];
    STATES.contains(&method) || method.ends_with("_style")
}

/// Finds a color read once in such a closure. An inner closure is bound:
/// it runs again as the theme changes.
#[derive(Default)]
struct StaleColors {
    once: bool,
    found: Vec<usize>,
}

impl<'ast> Visit<'ast> for StaleColors {
    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        self.visit_expr(&call.receiver);
        for arg in &call.args {
            match arg {
                Expr::Closure(c) if styles_once(&unraw(&call.method)) => {
                    let outer = std::mem::replace(&mut self.once, true);
                    self.visit_expr(&c.body);
                    self.once = outer;
                }
                _ => self.visit_expr(arg),
            }
        }
    }

    fn visit_expr_closure(&mut self, c: &'ast syn::ExprClosure) {
        let outer = std::mem::replace(&mut self.once, false);
        visit::visit_expr_closure(self, c);
        self.once = outer;
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if self.once
            && let Expr::Path(p) = &*call.func
            && let Some(last) = p.path.segments.last()
            && last.ident == "colors"
        {
            self.found.push(span_line(last.ident.span()));
        }
        visit::visit_expr_call(self, call);
    }
}

#[test]
fn a_state_style_follows_the_theme() {
    let mut found = BTreeSet::new();
    for m in ui_modules() {
        let mut v = StaleColors::default();
        m.items.iter().for_each(|i| v.visit_item(i));
        for at in v.found {
            found.insert(format!("{}:{at} colors()", m.file.display()));
        }
    }
    report(
        "5f",
        "UI theme: the color of a state or of a component's part follows the theme",
        "Fix: bind it, `.hover(|s| s.bg(|| colors().x))`: the outer closure runs once.",
        found,
    );
}

/// The desktop's popup module, which alone places a popup or sizes one.
const POPUPS: &str = "apps/desktop/src/popup.rs";
/// What places a popup by hand: only an overlay has these.
const PLACES: &[&str] = &[
    "anchor_to",
    "anchor_point",
    "anchor_bounds",
    "anchor_beside",
    "anchor_content",
    "on_press_outside",
];
/// The same in a chain that starts with `overlay()`: other views have
/// methods of these names.
const OVERLAY_PLACES: &[&str] = &["anchor", "placement", "on_position"];
/// The core's own menus of the system.
const SYSTEM_MENUS: &[&str] = &["popup_menu", "popup_menu_at"];
/// `nsh_base`'s popups, as components and as builders.
const BASE_POPUPS: &[&str] = &[
    "Menu",
    "MenuButton",
    "Select",
    "Popover",
    "menu",
    "menu_button",
    "select",
    "popover",
];
/// The views whose width the module's tables give.
const MENU_KEYS: &[&str] = &[
    "value_menu",
    "action_menu",
    "parted_menu",
    "device_button",
    "more_key",
];
const WIDTHS: &[&str] = &[
    "w",
    "min_w",
    "max_w",
    "w_full",
    "size",
    "flex_1",
    "flex_grow",
];

/// Finds what opens, places or sizes a popup outside [`POPUPS`].
#[derive(Default)]
struct Popups(Vec<(usize, String)>);

impl Popups {
    fn of(items: &[Item]) -> Vec<(usize, String)> {
        let mut v = Self::default();
        items.iter().for_each(|i| v.visit_item(i));
        v.0
    }

    /// `path`, as a `use` or an expression names it.
    fn named(&mut self, at: usize, path: &[String]) {
        for name in path {
            if SYSTEM_MENUS.contains(&name.as_str()) {
                self.0.push((at, format!("`{name}` (R3, R4)")));
            } else if name == "OverlayAnchor" {
                self.0.push((at, format!("`{name}` (R6)")));
            }
        }
        if let [base, .., name] = path
            && base == "nsh_base"
            && BASE_POPUPS.contains(&name.as_str())
        {
            self.0
                .push((at, format!("`nsh_base::{name}` (R1, R3, R5)")));
        }
    }
}

/// The function at the start of a chain of methods.
fn made_by(expr: &Expr) -> Option<String> {
    match expr {
        Expr::MethodCall(m) => made_by(&m.receiver),
        Expr::Call(c) => match &*c.func {
            Expr::Path(p) => p.path.segments.last().map(|s| unraw(&s.ident)),
            _ => None,
        },
        _ => None,
    }
}

impl<'ast> Visit<'ast> for Popups {
    fn visit_item_use(&mut self, u: &'ast syn::ItemUse) {
        for (path, _) in use_leaves(&u.tree) {
            self.named(span_line(u.use_token.span), &path);
        }
    }

    fn visit_path(&mut self, p: &'ast Path) {
        if let Some(first) = p.segments.first() {
            let path: Vec<_> = p.segments.iter().map(|s| unraw(&s.ident)).collect();
            self.named(span_line(first.ident.span()), &path);
        }
        visit::visit_path(self, p);
    }

    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        let (at, name) = (span_line(call.method.span()), unraw(&call.method));
        let of_overlay = OVERLAY_PLACES.contains(&name.as_str())
            && made_by(&call.receiver).as_deref() == Some("overlay");
        if of_overlay || PLACES.contains(&name.as_str()) {
            self.0.push((at, format!("`.{name}(..)` (R5, R6)")));
        }
        if WIDTHS.contains(&name.as_str())
            && let Some(key) = made_by(&call.receiver).filter(|k| MENU_KEYS.contains(&k.as_str()))
        {
            self.0
                .push((at, format!("`.{name}(..)` on `{key}` (R1, R2)")));
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_macro(&mut self, mac: &'ast Macro) {
        visit_macro_args(mac, self);
    }
}

#[test]
fn the_desktop_opens_every_popup_in_its_popup_module() {
    let mut found = BTreeSet::new();
    let modules: Vec<_> = ui_modules()
        .into_iter()
        .filter(|m| m.file.starts_with("apps/desktop"))
        .collect();
    assert!(
        modules.iter().any(|m| m.file.ends_with(POPUPS)),
        "{POPUPS} moved: name its new place here"
    );
    for m in modules.iter().filter(|m| !m.file.ends_with(POPUPS)) {
        for (at, what) in Popups::of(&m.items) {
            found.insert(format!("{}:{at} {what}", m.file.display()));
        }
    }
    report(
        "5e",
        "Desktop popups: R1 a value menu is its button's width, R2 the buttons share a column, R3 an action menu opens inward, R4 a context menu is the system's, R5 a popup stays in its window, R6 it hangs on its key",
        "Fix: open it with popup::{value_menu, action_menu, context_menu, popover}; add a new one to the tables there, which give its width and place.",
        found,
    );
}

#[test]
fn popups_opened_by_hand_are_found() {
    let bad = |body: &str| {
        let file = syn::parse_file(&format!("fn f() {{ {body} }}")).unwrap();
        Popups::of(&file.items).len()
    };
    for body in [
        "popup_menu(items);",
        "nsh_core::element::desktop::popup_menu_at(items, at);",
        "overlay().anchor(&key);",
        "overlay().anchor_to(move || at.get());",
        "overlay().margin(m).placement(Placement::Top);",
        "overlay().on_position(place);",
        "layer.anchor_point(at);",
        "layer.anchor_bounds(at);",
        "layer.anchor_beside(at);",
        "nsh_base::select().child(x);",
        "use nsh_base::{MenuButton, slider};",
        "use nsh_core::element::desktop::popup_menu;",
        "let at = OverlayAnchor::Point(p);",
        "value_menu(a, b, c, d).w(px(theme::X));",
        "device_button(a, b, c, d).test_id(\"x\").max_w(relative(1.0));",
        "vec![popup_menu(items)];",
    ] {
        assert!(bad(body) > 0, "{body}");
    }
    for body in [
        "guide.anchor(GuideTarget::Voice);",
        "overlay().left(Points::ZERO).child(chip);",
        "calendar.placement(day);",
        "other.on_position(callback);",
        "use crate::words::popup_menu_label;",
        "nsh_base::tooltip().placement(Placement::Right);",
        "use nsh_base::{SliderValue, alert_dialog};",
        "value_menu(a, b, c, d).test_id(\"x\");",
        "view().w(px(theme::X)).child(value_menu(a, b, c, d));",
    ] {
        assert_eq!(bad(body), 0, "{body}");
    }
}

/// Presses that only the pointer has, each by its app or crate, its test id and what
/// the keyboard and the screen reader have for it.
const POINTER_ONLY: &[(&str, &str, &str)] = &[
    ("desktop", "resend", "重新发送 in the message row's menu"),
    (
        "desktop",
        "cancel-reply",
        "Escape in the field, which keeps the focus",
    ),
    (
        "desktop",
        "menu-item",
        "the arrow keys and Return, as the key keeps the focus",
    ),
    ("desktop", "share-view", "the key 全屏"),
    ("desktop", "watch-lost", "the slider under it"),
    ("desktop", "avatar", "更换头像… under it"),
    ("howl-ui", "mute-label", "the switch beside it"),
    ("mobile", "note-bot", "the entry's action 打开机器人卡片"),
];

/// Finds `.on_press(..)` in a chain that takes the view from the keyboard
/// or the screen reader for good, or inside one that hides all it holds
/// from the screen reader, with the chain's test id.
#[derive(Default)]
struct PointerOnly {
    found: Vec<(usize, Option<String>)>,
    /// A chain around this one hides what it holds.
    hidden: bool,
}

impl PointerOnly {
    fn of(items: &[Item]) -> Vec<(usize, Option<String>)> {
        let mut v = Self::default();
        items.iter().for_each(|i| v.visit_item(i));
        v.found
    }
}

impl<'ast> Visit<'ast> for PointerOnly {
    fn visit_expr_method_call(&mut self, last: &'ast ExprMethodCall) {
        let (mut press, mut off, mut id) = (None, false, None);
        let around = self.hidden;
        let mut calls = vec![last];
        let start = loop {
            let call = calls[calls.len() - 1];
            let arg = call.args.first();
            let says = |value: bool| matches!(arg, Some(Expr::Lit(l)) if matches!(&l.lit, Lit::Bool(b) if b.value == value));
            match unraw(&call.method).as_str() {
                "on_press" => press = Some(span_line(call.method.span())),
                "focusable" | "accessible" => off |= says(false),
                "accessibility_elements_hidden" => self.hidden |= says(true),
                "test_id" => id = arg.and_then(eval_str_expr),
                _ => {}
            }
            match &*call.receiver {
                Expr::MethodCall(next) => calls.push(next),
                start => break start,
            }
        };
        if let Some(at) = press.filter(|_| off || self.hidden) {
            self.found.push((at, id));
        }
        for call in calls {
            call.args.iter().for_each(|a| self.visit_expr(a));
        }
        self.visit_expr(start);
        self.hidden = around;
    }

    fn visit_macro(&mut self, mac: &'ast Macro) {
        visit_macro_args(mac, self);
    }
}

#[test]
fn a_press_is_the_keyboards_and_the_screen_readers_too() {
    let mut found = BTreeSet::new();
    let mut used = BTreeSet::new();
    for m in ui_modules() {
        for (at, id) in PointerOnly::of(&m.items) {
            let known = POINTER_ONLY.iter().find(|(app, known, _)| {
                let at_home = ["apps", "crates"]
                    .iter()
                    .any(|d| m.file.starts_with(format!("{d}/{app}")));
                at_home && id.as_deref() == Some(known)
            });
            if let Some((app, known, _)) = known {
                used.insert((app, known));
            } else {
                let id = id.unwrap_or_default();
                found.insert(format!(
                    "{}:{at} `.on_press(..)` of {id:?}",
                    m.file.display()
                ));
            }
        }
    }
    for (app, id, _) in POINTER_ONLY {
        if !used.contains(&(app, id)) {
            found.insert(format!(
                "{app} has no {id:?} any more: take it off POINTER_ONLY"
            ));
        }
    }
    report(
        "5g",
        "UI: a press is a stop of the keyboard and an element of the screen reader",
        "Fix: drop `.focusable(false)`, `.accessible(false)` or the `.accessibility_elements_hidden(true)` around it, or, where another control does the same, name it in POINTER_ONLY.",
        found,
    );
}

#[test]
fn presses_of_the_pointer_alone_are_found() {
    let hits = |body: &str| {
        let file = syn::parse_file(&format!("fn f() {{ {body} }}")).unwrap();
        PointerOnly::of(&file.items)
    };
    for body in [
        "view().focusable(false).on_press(go);",
        "view().on_press(go).accessible(false);",
        "key().focusable(false).accessible(false).on_press(move || open());",
        "row().child(view().focusable(false).on_press(go));",
        "when(a, move || view().accessible(false).child(x).on_press(go));",
        "vec![view().focusable(false).on_press(go)];",
        "view().accessibility_elements_hidden(true).on_press(go);",
        "view().accessibility_elements_hidden(true).child(when(a, move || view().on_press(go)));",
        "view().child(view().on_press(go)).accessibility_elements_hidden(true);",
    ] {
        assert_eq!(hits(body).len(), 1, "{body}");
    }
    let named = hits("view().focusable(false).test_id(\"x\").on_press(go);");
    assert_eq!(named[0].1.as_deref(), Some("x"));
    for body in [
        "view().on_press(go);",
        "view().focusable(false).child(x);",
        "view().accessible(true).on_press(go);",
        "view().focusable(can).on_press(go);",
        "view().focusable(false).child(view().on_press(go));",
        "view().on_press(go).child(view().accessible(false));",
        "view().on_press(go).child(view().accessibility_elements_hidden(true));",
        "view().accessibility_elements_hidden(hides).on_press(go);",
    ] {
        assert!(hits(body).is_empty(), "{body}");
    }
}
