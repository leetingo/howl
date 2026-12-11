//! Generates the theme from `tokens.json`, the design system's one source,
//! so no value is copied by hand: a palette per theme, the shadows, and the
//! sizes, spacing, radii, text styles, durations, opacities and factors
//! shared by every theme, and the phone's metrics.

use std::fmt::Write;

use serde_json::Value;

const THEMES: [&str; 3] = ["light", "dark", "warm"];

fn main() {
    println!("cargo::rerun-if-changed=tokens.json");
    let tokens: Value = serde_json::from_str(&std::fs::read_to_string("tokens.json").unwrap())
        .expect("tokens.json is JSON");
    let mut out = String::new();
    palettes(&tokens, &mut out);
    shadows(&tokens, &mut out);
    for group in ["size", "spacing", "radius", "duration", "opacity", "factor"] {
        numbers(&tokens[group]["tokens"], &mut out);
    }
    fonts(&tokens, &mut out);
    phone(&tokens["phone"]["tokens"], &mut out);
    let path = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("tokens.rs");
    std::fs::write(path, out).unwrap();
}

fn list(v: &Value) -> &Vec<Value> {
    v.as_array().expect("a token list")
}

fn ident(name: &str) -> String {
    name.replace('-', "_")
}

fn constant(name: &str) -> String {
    ident(name).to_uppercase()
}

/// A token's value in one theme: themed values are objects, shared ones
/// strings, and `{name}` refers to another color token.
fn color_in<'a>(colors: &'a [Value], value: &'a Value, theme: &str) -> &'a str {
    let s = match value {
        Value::Object(by_theme) => by_theme[theme].as_str().unwrap(),
        v => v.as_str().unwrap(),
    };
    match s.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        Some(other) => {
            let t = colors.iter().find(|t| t["name"] == other).unwrap();
            color_in(colors, &t["value"], theme)
        }
        None => s,
    }
}

/// `#RRGGBB` or `rgba(r,g,b,a)` as `0xRRGGBBAA`.
fn packed(css: &str) -> u32 {
    if let Some(hex) = css.strip_prefix('#') {
        return u32::from_str_radix(hex, 16).unwrap() << 8 | 0xff;
    }
    let inner = css
        .strip_prefix("rgba(")
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or_else(|| panic!("unknown color {css}"));
    let parts: Vec<f32> = inner
        .split(',')
        .map(|p| p.trim().parse().unwrap())
        .collect();
    let [r, g, b, a] = parts[..] else {
        panic!("rgba needs four parts: {css}")
    };
    (r as u32) << 24 | (g as u32) << 16 | (b as u32) << 8 | (a * 255.0).round() as u32
}

fn palettes(tokens: &Value, out: &mut String) {
    let colors = list(&tokens["color"]["tokens"]);
    out.push_str("#[derive(Clone, Copy)]\npub struct Palette {\n");
    for t in colors {
        writeln!(out, "    pub {}: Rgba,", ident(t["name"].as_str().unwrap())).unwrap();
    }
    out.push_str("}\n");
    for theme in THEMES {
        writeln!(
            out,
            "pub const {}: Palette = Palette {{",
            theme.to_uppercase()
        )
        .unwrap();
        for t in colors {
            let css = color_in(colors, &t["value"], theme);
            let name = ident(t["name"].as_str().unwrap());
            writeln!(out, "    {name}: rgba({:#010x}),", packed(css)).unwrap();
        }
        out.push_str("};\n");
    }
}

/// Splits a CSS shadow list at the commas outside parentheses.
fn layers(css: &str) -> Vec<&str> {
    let (mut depth, mut start, mut parts) = (0, 0, Vec::new());
    for (i, c) in css.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(css[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(css[start..].trim());
    parts
}

fn shadows(tokens: &Value, out: &mut String) {
    let all = list(&tokens["shadow"]["tokens"]);
    out.push_str("#[derive(Clone, Copy)]\npub struct Shadows {\n");
    for t in all {
        let name = ident(t["name"].as_str().unwrap());
        writeln!(out, "    pub {name}: &'static [Layer],").unwrap();
    }
    out.push_str("}\n");
    for theme in THEMES {
        writeln!(
            out,
            "pub const {}_SHADOWS: Shadows = Shadows {{",
            theme.to_uppercase()
        )
        .unwrap();
        for t in all {
            let css = t["value"][theme].as_str().unwrap();
            let mut items = Vec::new();
            for layer in layers(css) {
                // `[inset] x y blur [spread] color`, lengths in px.
                let (inset, layer) = match layer.strip_prefix("inset ") {
                    Some(rest) => (true, rest),
                    None => (false, layer),
                };
                let color_at = layer.find(['#', 'r']).unwrap();
                let lengths: Vec<f32> = layer[..color_at]
                    .split_whitespace()
                    .map(|n| n.trim_end_matches("px").parse().unwrap())
                    .collect();
                let spread = lengths.get(3).copied().unwrap_or(0.0);
                items.push(format!(
                    "Layer {{ x: {:?}, y: {:?}, blur: {:?}, spread: {spread:?}, color: rgba({:#010x}), inset: {inset} }}",
                    lengths[0],
                    lengths[1],
                    lengths[2],
                    packed(layer[color_at..].trim())
                ));
            }
            let name = ident(t["name"].as_str().unwrap());
            writeln!(out, "    {name}: &[{}],", items.join(", ")).unwrap();
        }
        out.push_str("};\n");
    }
}

/// Lengths in pt, durations in ms, opacities and factors, as `f32`
/// constants.
fn numbers(group: &Value, out: &mut String) {
    for t in list(group) {
        let raw = t["value"].as_str().unwrap();
        let n: f32 = raw
            .trim_end_matches("px")
            .trim_end_matches("ms")
            .parse()
            .unwrap();
        let name = constant(t["name"].as_str().unwrap());
        writeln!(out, "pub const {name}: f32 = {n:?};").unwrap();
    }
}

fn fonts(tokens: &Value, out: &mut String) {
    for group in list(&tokens["type"]["groups"]) {
        for s in list(&group["styles"]) {
            let px = |k: &str| -> f32 {
                s[k].as_str()
                    .unwrap()
                    .trim_end_matches("px")
                    .parse()
                    .unwrap()
            };
            let size = px("fontSize");
            // A unitless line height is a factor of the size.
            let line = match &s["lineHeight"] {
                Value::Number(f) => f.as_f64().unwrap() as f32 * size,
                _ => px("lineHeight"),
            };
            writeln!(
                out,
                "pub const {}: Font = Font {{ size: {size:?}, line: {line:?}, weight: {}, tracking: {:?} }};",
                constant(&format!("font-{}", s["name"].as_str().unwrap())),
                s["fontWeight"],
                px("letterSpacing"),
            )
            .unwrap();
        }
    }
}

/// The phone's metrics, the same on iPhone and Android: one field per
/// token. Lengths are in pt; weights, ratios and opacities have no unit.
fn phone(group: &Value, out: &mut String) {
    let all = list(group);
    out.push_str("/// The phone's metrics.\n#[derive(Clone, Copy, Debug)]\npub struct Phone {\n");
    for t in all {
        writeln!(out, "    pub {}: f32,", ident(t["name"].as_str().unwrap())).unwrap();
    }
    out.push_str("}\npub const PHONE: Phone = Phone {\n");
    for t in all {
        let n: f32 = t["value"]
            .as_str()
            .unwrap()
            .trim_end_matches("px")
            .parse()
            .unwrap();
        writeln!(out, "    {}: {n:?},", ident(t["name"].as_str().unwrap())).unwrap();
    }
    out.push_str("};\n");
}
