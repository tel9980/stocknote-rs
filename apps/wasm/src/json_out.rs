//! Minimal JSON serializer for WASM output. Zero dependencies.

pub fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn json_num(n: f64) -> String {
    if n.is_finite() {
        format!("{}", n)
    } else {
        "null".into()
    }
}

pub fn json_opt_num(v: Option<f64>) -> String {
    v.map(json_num).unwrap_or_else(|| "null".into())
}
