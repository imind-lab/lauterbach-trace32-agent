//! 工具入参/输出的纯函数（Backend Modularization Task 4：从 `translate/mod.rs`
//! 搬出，逻辑逐字不变）。
//!
//! - `tool_input` —— v1 `state.input` 必须是对象；宿主给的是短标签、JSON 串或
//!   任意文本，空/坏形状 → `{}` / `{"raw": args}`。
//! - `clean_output` —— 剥掉 LangChain ToolMessage 的 repr 外壳，只留正文。
//! - `fence_for` —— 输出块的围栏：比正文里最长反引号串长一个，且不少于三个。

use serde_json::{Value, json};

/// v1 `state.input` must be an object; hosts hand over short labels, JSON
/// strings, or arbitrary text. Empty/malformed → `{}`/`{"raw": args}`.
pub fn tool_input(args: &str) -> Value {
    if args.is_empty() {
        return json!({});
    }
    match serde_json::from_str::<Value>(args) {
        Ok(v) if v.is_object() => v,
        _ => json!({ "raw": args }),
    }
}

/// Strip the LangChain ToolMessage repr shell, keeping only the body text.
///
/// `content=` prefix, quote-scan for a
/// plausible boundary (quote at end of line, or whitespace then `name=`),
/// then decode the quoted literal. Double quotes go through `serde_json`
/// (a JSON string literal); single quotes are decoded by hand — serde_json
/// rejects `'...'` but LangChain reprs are usually single-quoted.
pub fn clean_output(raw: &str) -> String {
    let text = raw;
    if !text.starts_with("content=") {
        return text.to_string();
    }
    let rest = &text["content=".len()..];
    if rest.is_empty() {
        return text.to_string();
    }
    let quote = rest.chars().next().unwrap();
    if quote != '\'' && quote != '"' {
        return text.to_string();
    }
    let mut idx = 1usize;
    loop {
        let Some(rel) = rest[idx..].find(quote) else {
            return text.to_string();
        };
        idx += rel;
        // Boundary check before slicing (port of the免切片筛选 optimization):
        // only a quote followed by line end or (whitespace then) `name=` can
        // be the closing boundary.
        let tail_is_name = if idx + 1 == rest.len() {
            true
        } else {
            let mut j = idx + 1;
            while j < rest.len() && rest.as_bytes()[j].is_ascii_whitespace() {
                j += 1;
            }
            rest[j..].starts_with("name=")
        };
        if tail_is_name {
            let lit = &rest[..=idx];
            let value = if quote == '"' {
                serde_json::from_str::<String>(lit).ok()
            } else {
                unquote_single(lit)
            };
            if let Some(v) = value {
                return v;
            }
        }
        idx += 1;
    }
}

/// Decode a single-quoted Python literal `'...'`, unescaping `\'` and `\\`.
fn unquote_single(lit: &str) -> Option<String> {
    let inner = lit.strip_prefix('\'')?.strip_suffix('\'')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('\'') => out.push('\''),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => return None,
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// Fence for an output block: at least one backtick longer than the longest
/// backtick run in the body, never shorter than three.
pub fn fence_for(text: &str) -> String {
    let mut longest = 0usize;
    let mut run = 0usize;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat(3.max(longest + 1))
}
