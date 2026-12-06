//! Tool classification (FR-3, IF-6).
//!
//! Classification is driven by a hardcoded name table (matching the reference
//! `mcp/category.py`), with a fail-closed schema heuristic as a fallback. The
//! paused-execution tool is `break_`, never `break`.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Read,
    Exec,
    Breakpoint,
    Write,
    Practice,
    Docs,
    Connect,
    Periph,
    Unknown,
}

const BREAKPOINT: &[&str] = &[
    "set_breakpoint",
    "delete_breakpoint",
    "list_breakpoints",
    "set_breakpoint_at_symbol",
    "clear_breakpoint",
];

const WRITE: &[&str] = &[
    "write_register",
    "write_memory_typed",
    "write_variable",
    "write_memory",
    "write_project_file",
    "record_experience",
];

const PRACTICE: &[&str] = &[
    "run_command",
    "run_practice_script",
    "evaluate_function",
    "evaluate_expression",
];

const CONNECT: &[&str] = &["connect", "disconnect", "ping", "get_state", "get_message"];

const DOCS: &[&str] = &[
    "list_trace32_docs",
    "search_trace32_docs",
    "trace32_read_doc",
    "trace32_read_hints",
];

const EXEC: &[&str] = &[
    "go",
    "break_",
    "step",
    "step_asm",
    "step_hll",
    "step_over",
    "go_up",
    "go_return",
    "run_until",
    "reset",
];

const PERIPH: &[&str] = &[
    "list_per_files",
    "load_per_file",
    "per_read_register",
    "get_practice_macro",
    "set_practice_macro",
];

const EXACT_READ: &[&str] = &["snapshot", "disassemble", "backtrace", "ping"];
const READ_PREFIXES: &[&str] = &[
    "read_", "get_", "list_", "query_", "search_", "glob_", "dump_",
];

const WRITE_FIELDS: &[&str] = &[
    "value",
    "new_value",
    "new_state",
    "data",
    "payload",
    "bytes",
];
const EXEC_TOKENS: &[&str] = &["go", "run", "step", "break", "reset", "trace", "halt"];

fn in_set(name: &str, set: &[&str]) -> bool {
    set.contains(&name)
}

/// Classify a tool by exact name, then by schema heuristic (fail-closed).
pub fn classify_tool(name: &str, schema: Option<&Value>) -> Category {
    // Hardcoded table, exact match, in priority order.
    if in_set(name, BREAKPOINT) {
        return Category::Breakpoint;
    }
    if in_set(name, WRITE) {
        return Category::Write;
    }
    if in_set(name, PRACTICE) {
        return Category::Practice;
    }
    if in_set(name, CONNECT) {
        return Category::Connect;
    }
    if in_set(name, DOCS) {
        return Category::Docs;
    }
    if in_set(name, EXEC) {
        return Category::Exec;
    }
    if in_set(name, PERIPH) {
        return Category::Periph;
    }
    // Exact-word reads, then underscore-family prefixes. Bare words must not be
    // prefix-matched.
    if in_set(name, EXACT_READ) {
        return Category::Read;
    }
    if READ_PREFIXES.iter().any(|p| name.starts_with(p)) {
        return Category::Read;
    }

    // Schema heuristic fallback (write before exec).
    if let Some(schema) = schema
        && schema_is_write(schema)
    {
        return Category::Write;
    }
    if has_exec_token(name) {
        return Category::Exec;
    }

    Category::Unknown
}

fn schema_is_write(schema: &Value) -> bool {
    let Some(props) = schema.get("properties").and_then(|p| p.as_object()) else {
        return false;
    };
    if WRITE_FIELDS.iter().any(|f| props.contains_key(*f)) {
        return true;
    }
    props.contains_key("address") && props.contains_key("value")
}

fn has_exec_token(name: &str) -> bool {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| EXEC_TOKENS.contains(&tok))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hardcoded_classes() {
        assert_eq!(classify_tool("read_memory", None), Category::Read);
        assert_eq!(classify_tool("get_state", None), Category::Connect); // connect before read
        assert_eq!(
            classify_tool("list_breakpoints", None),
            Category::Breakpoint
        );
        assert_eq!(classify_tool("break_", None), Category::Exec); // break_ not break
        assert_ne!(classify_tool("break", None), Category::Read); // never Read
        assert_eq!(classify_tool("write_register", None), Category::Write);
        assert_eq!(
            classify_tool("evaluate_expression", None),
            Category::Practice
        );
        assert_eq!(classify_tool("snapshot", None), Category::Read); // exact read
        assert_eq!(classify_tool("run_command", None), Category::Practice);
        assert_eq!(classify_tool("load_per_file", None), Category::Periph);
    }

    #[test]
    fn schema_fallback_fail_closed() {
        let w = json!({"properties":{"address":{"type":"string"},"value":{"type":"integer"}}});
        assert_eq!(classify_tool("frobnicate", Some(&w)), Category::Write);
        assert_eq!(classify_tool("totally_new", None), Category::Unknown); // fail-closed
    }
}
