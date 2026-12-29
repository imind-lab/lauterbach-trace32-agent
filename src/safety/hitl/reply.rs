//! TUI 审批回执的同义词表与 standing rule 的键（源码行数门禁拆分时从
//! `hitl.rs` 搬出，逐字不变）。
//!
//! 这两件事是同一条职责：**把 TUI 的回执/参数变成可比较的值**。
//! `parse_reply` 把用户的词变成 [`Reply`]，`standing_key` 把 (工具, 参数) 变成
//! 一张表的键。分开的理由只是行数门禁，不是为了切语义 —— 一个搬进
//! `handler.rs`，一个留在这里，读起来反而断。
//!
//! F5 的纠正就落在这条职责上：`standing_key` 从「裸工具名」变成
//! 「工具 + 规范化参数」，见 [`standing_key`] 的文档与
//! [`super::tests::always_scopes_to_tool_and_args_not_just_tool`]。

/// Normalized TUI approval answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    Once,
    Always,
    Reject,
}

/// Synonym table shared with the REST layer — reply synonyms:
/// once/allow/approve/approved → Once;
/// always/allow_always/allowed → Always; everything else (reject/deny/
/// rejected/unknown) → Reject.
pub fn parse_reply(raw: &str) -> Reply {
    match raw {
        "once" | "allow" | "approve" | "approved" => Reply::Once,
        "always" | "allow_always" | "allowed" => Reply::Always,
        _ => Reply::Reject,
    }
}

/// Canonical key for a (tool, args) pair — the unit a standing "always" rule
/// and a same-turn dedupe entry are both scoped to.
///
/// CLAUDE.md: 「同一轮内『同工具 + 同参数』复用上一次决策，不重复弹窗；不同参数
/// 仍需确认」. Keying on the bare tool name (the previous behavior) meant one
/// "always" click auto-approved **every** argument set for that tool, for the
/// rest of the process, in every session.
///
/// The args are serialized canonically, not with `Value::to_string()`: object
/// keys are sorted recursively so two semantically identical argument sets that
/// differ only in key order produce the same key. (`serde_json::Map` is a
/// `BTreeMap` today, so `to_string()` happens to be sorted — but that is an
/// implementation detail of one serde feature, and the standing-rule table is
/// persisted state a future representation change would silently fork.)
pub fn standing_key(tool: &str, args: &serde_json::Value) -> String {
    format!("{tool}\u{1f}{}", canonical(args))
}

fn canonical(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", k, canonical(&map[k])))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        serde_json::Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical).collect();
            format!("[{}]", parts.join(","))
        }
        // Scalars: `to_string()` is already canonical for numbers/bools/null,
        // and JSON string escaping is deterministic.
        other => other.to_string(),
    }
}
