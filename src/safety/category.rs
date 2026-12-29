//! Tool classification (FR-3, IF-6).
//!
//! Classification is driven by a hardcoded name table, with a fail-closed
//! schema heuristic as a fallback. The
//! paused-execution tool is `break_`, never `break`.
//!
//! The table is reconciled against the broker's own class table —
//! `lauterbach-trace32-mcp` `src/catalog/*.rs` (`PolicyClass`) and
//! `docs/tool-spec.md` §工具分类 — because that is the authority on what a tool
//! actually does. A name prefix alone cannot decide the class: the broker lists
//! `get_window_content` as **Practice** (its `command` argument is an arbitrary
//! PRACTICE command), so a `get_` → Read rule would hand the model arbitrary
//! PRACTICE execution under the default `readonly` profile with no denial and
//! no HITL prompt. Exact-name membership is therefore checked **before** every
//! prefix rule (see `classify_tool`).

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
    "stop_practice_script",
    "evaluate_function",
    "evaluate_expression",
    "run_lua_script",
    "run_skill_script",
    "get_window_content",
    "snoop_pc",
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
    // Broker Control 类的真名。`reset` 是本仓既有约定名，`reset_cpu` 才是
    // broker catalog 里的名字（`src/catalog/control.rs`）；两个都留着，多一个
    // Exec 名不放宽任何档位。`manage_instances` 此前落 Unknown → 被硬拒。
    "reset_cpu",
    "manage_instances",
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

    // ---------------------------------------------------------------------
    // F3：broker 的分类表是唯一事实来源，名字前缀不能单独定类。
    //
    //  broker `src/catalog/*.rs` 的 `PolicyClass` + tool-spec.md §工具分类。
    //  Practice 类共 9 个：
    //    run_command run_practice_script stop_practice_script
    //    evaluate_function evaluate_expression run_lua_script run_skill_script
    //    get_window_content snoop_pc
    // ---------------------------------------------------------------------

    /// broker Practice 类的**全量**表，逐字照抄
    /// `lauterbach-trace32-mcp/docs/tool-spec.md` §工具分类（`Practice` 行）。
    ///
    /// 这是防漂移的锚：新增 Practice 工具时 broker 的表会变，这条测试的
    /// 断言（「一个都不许是 Read」）会跟着它一起被审。
    const BROKER_PRACTICE: &[&str] = &[
        "run_command",
        "run_practice_script",
        "stop_practice_script",
        "evaluate_function",
        "evaluate_expression",
        "run_lua_script",
        "run_skill_script",
        "get_window_content",
        "snoop_pc",
    ];

    /// `get_` 前缀此前把 `get_window_content` 判成 Read —— broker 那边它是
    /// Practice（`command` 参数是任意 PRACTICE 命令）。默认 readonly 档下
    /// 于是可以无策略拒绝、无 HITL 弹窗地跑任意 PRACTICE 代码。
    #[test]
    fn get_window_content_is_not_read() {
        assert_ne!(
            classify_tool("get_window_content", None),
            Category::Read,
            "get_window_content 跑任意 PRACTICE，绝不能是 Read（F3）"
        );
        assert_eq!(
            classify_tool("get_window_content", None),
            Category::Practice
        );
    }

    /// broker Practice 全量表：一个都不许落到 Read，也不许落到 Unknown
    /// （Unknown 在 `policy.rs` 被硬拒，四个合法 Lua/skill 工具此前不可达）。
    #[test]
    fn no_broker_practice_tool_is_read_or_unknown() {
        for name in BROKER_PRACTICE {
            let c = classify_tool(name, None);
            assert_ne!(
                c,
                Category::Read,
                "{name} 是 broker Practice 类，绝不能是 Read（F3 回归闸）"
            );
            assert_ne!(
                c,
                Category::Unknown,
                "{name} 是 broker Practice 类，不能落 Unknown（Unknown 被硬拒）"
            );
            assert_eq!(c, Category::Practice, "{name} 应为 Practice");
        }
    }

    /// 改前落进 `Unknown` 的四个合法 Practice 工具（brief 点名的四个）：
    /// `run_lua_script` / `run_skill_script` / `snoop_pc` /
    /// `stop_practice_script`。名字里没有 exec token，也没有 read 前缀，
    /// 所以此前整表无命中 → Unknown → `policy.rs:37` 硬拒，
    /// 任何档位都用不了 Lua / skill 工作流。
    #[test]
    fn previously_unreachable_practice_tools_are_now_practice() {
        for name in [
            "run_lua_script",
            "run_skill_script",
            "snoop_pc",
            "stop_practice_script",
        ] {
            assert_eq!(
                classify_tool(name, None),
                Category::Practice,
                "{name} 此前落 Unknown，任何档位都不可达"
            );
        }
    }

    /// broker Control 类里此前整表无命中的两个：`reset_cpu` 与
    /// `manage_instances`。前者落 Unknown（被硬拒 → 复位不可达），后者
    /// 落 Unknown 但名字里没 exec token；两者都该是 Exec。
    ///
    /// 注意：broker 的 `reset` 工具名是 `reset_cpu`（catalog `control.rs`），
    /// 本仓 `EXEC` 表里的 `reset` 不是 broker 的名字。两个都留着 —— 前者对齐
    /// broker，后者是既有约定名，多一个 Exec 类名不会放宽任何档位。
    #[test]
    fn broker_control_tools_classify_as_exec() {
        for name in ["reset_cpu", "manage_instances"] {
            assert_eq!(
                classify_tool(name, None),
                Category::Exec,
                "{name} 是 broker Control 类"
            );
        }
        // 既有名仍在（不删旧项，只补 broker 的名字）。
        assert_eq!(classify_tool("reset", None), Category::Exec);
    }

    /// `read_` / `get_` / `list_` 等前缀**不能**压过精确表：Read 前缀规则
    /// 必须只在精确表全部未命中时才生效。用一个「前缀像 Read、精确表说是
    /// Practice/Write」的名字钉住这个优先级。
    #[test]
    fn exact_table_beats_read_prefix() {
        // Practice 命中前缀 `get_`
        assert_eq!(
            classify_tool("get_window_content", None),
            Category::Practice
        );
        // Connect 命中前缀 `get_`
        assert_eq!(classify_tool("get_state", None), Category::Connect);
        // Breakpoint 命中前缀 `list_`
        assert_eq!(
            classify_tool("list_breakpoints", None),
            Category::Breakpoint
        );
        // Periph 命中前缀 `per_`/`get_`
        assert_eq!(classify_tool("get_practice_macro", None), Category::Periph);
        // 真正的前缀 Read 仍然是 Read
        assert_eq!(classify_tool("read_memory", None), Category::Read);
        assert_eq!(classify_tool("list_functions", None), Category::Read);
        assert_eq!(classify_tool("query_symbol_by_name", None), Category::Read);
    }
}
