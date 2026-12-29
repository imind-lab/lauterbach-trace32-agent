//! REST 分派表与请求路由（Backend Modularization Task 4：从 `rest/mod.rs` 搬入）。
//!
//! 本模块是「路径 → handler」这条链的唯一事实来源：`ROUTES` 是元数据表（红线
//! 名单可被测试遍历），`match_route` 决定命中与否，`handle_rest` 的 `match` 把
//! 命中的路由翻译成 handler 调用。三者必须不分家 ——
//! `match_route_agrees_with_handle_rest` 逐条钉住。

use std::sync::Arc;

use serde_json::{Value, json};

use super::{Core, misc, permission, providers, sessions, write};

/// 一条路由的响应契约。`MustBeValidV1` 是 CLAUDE.md「REST 形状红线」：TUI
/// bootstrap 用 `throwOnError` 调这些端点，任一非 2xx 直接致命退出，所以它们
/// 必须回 200 且 body 是合法 v1 形状。`Free` 表示形状不受红线约束。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contract {
    MustBeValidV1,
    Free,
}

/// 一条路由的元数据。**只放元数据，不放 handler 函数指针**：sync handler 回
/// `(u16, Value)`、async handler 回 future，函数指针类型不同，混进一张
/// `&[Route]` 要么装箱要么泛型化。分派仍在 `handle_rest` 的 `match` 里；这张
/// 表的目的是让红线名单可被测试遍历。
#[derive(Debug, Clone, Copy)]
pub struct Route {
    pub method: &'static str,
    /// 路径段（已剥空段）。`"_"` 是通配段，匹配任意单段（对应原 `match` 里的
    /// `sid` / `pid` / `rid` 绑定与 `_` 丢弃绑定）。
    pub pattern: &'static [&'static str],
    /// `true` 表示 `pattern` 最后一段是多值尾段，实际匹配
    /// `todo` / `diff` / `children` 三者之一（取值清单见 `match_route`）。
    pub multi: bool,
    pub contract: Contract,
}

/// 分派表。顺序即 `match` 的 arm 顺序；`match_route` 在此基础上保证
/// **字面量段优先于通配段**（`GET /session/status` 命中
/// `["session","status"]` 而不是 `["session","_"]`）。
pub const ROUTES: &[Route] = &[
    Route {
        method: "GET",
        pattern: &["path"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "GET",
        pattern: &["project", "current"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "GET",
        pattern: &["config", "providers"],
        multi: false,
        contract: Contract::MustBeValidV1,
    },
    Route {
        method: "GET",
        pattern: &["provider"],
        multi: false,
        contract: Contract::MustBeValidV1,
    },
    Route {
        method: "GET",
        pattern: &["provider", "auth"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "GET",
        pattern: &["model", "default"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "GET",
        pattern: &["model"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "GET",
        pattern: &["experimental", "capabilities"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "GET",
        pattern: &["experimental", "console"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "GET",
        pattern: &["agent"],
        multi: false,
        contract: Contract::MustBeValidV1,
    },
    Route {
        method: "GET",
        pattern: &["config"],
        multi: false,
        contract: Contract::MustBeValidV1,
    },
    Route {
        method: "GET",
        pattern: &["mcp"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "PUT",
        pattern: &["auth", "_"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "DELETE",
        pattern: &["auth", "_"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "PUT",
        pattern: &["provider", "_", "models", "_"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "GET",
        pattern: &["session"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "POST",
        pattern: &["session"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "GET",
        pattern: &["session", "status"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "GET",
        pattern: &["session", "_"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "PATCH",
        pattern: &["session", "_"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "GET",
        pattern: &["session", "_", "message"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "POST",
        pattern: &["session", "_", "model"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "POST",
        pattern: &["session", "_", "message"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "POST",
        pattern: &["session", "_", "prompt"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "POST",
        pattern: &["session", "_", "abort"],
        multi: false,
        contract: Contract::Free,
    },
    // 一条 arm 三个尾段：`todo` / `diff` / `children` 都回空列表。
    Route {
        method: "GET",
        pattern: &["session", "_", "_"],
        multi: true,
        contract: Contract::Free,
    },
    Route {
        method: "GET",
        pattern: &["permission"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "POST",
        pattern: &["permission", "_"],
        multi: false,
        contract: Contract::Free,
    },
    Route {
        method: "POST",
        pattern: &["permission", "_", "reply"],
        multi: false,
        contract: Contract::Free,
    },
];

/// 多值尾段的取值清单（`Route::multi` 为真时最后一段匹配其中之一）。
const MULTI_TAIL: &[&str] = &["todo", "diff", "children"];

/// 一段能否匹配 pattern 里的某段：`_` 是通配段，其余按字面量比较。
fn seg_matches(pat: &str, seg: &str) -> bool {
    pat == "_" || pat == seg
}

/// 命中返回 `ROUTES` 下标，未命中返回 `None`。
///
/// 规则：段数必须相等；`_` 匹配任意单段；多值尾段匹配 `MULTI_TAIL` 之一；
/// **字面量段优先于通配段** —— 字面量段更多的条目胜出（`GET /session/status`
/// 命中 `["session","status"]` 而不是 `["session","_"]`），同分时表序靠前的
/// 胜出，与 `match` 的 arm 顺序一致。
fn match_route(method: &str, segs: &[&str]) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None; // (下标, 字面量段数)
    for (i, r) in ROUTES.iter().enumerate() {
        if r.method != method || r.pattern.len() != segs.len() || r.pattern.is_empty() {
            continue;
        }
        let last = r.pattern.len() - 1;
        let matched = r.pattern.iter().enumerate().all(|(j, pat)| {
            if j == last && r.multi {
                MULTI_TAIL.contains(&segs[j])
            } else {
                seg_matches(pat, segs[j])
            }
        });
        if !matched {
            continue;
        }
        let literals = r.pattern.iter().filter(|p| **p != "_").count();
        // `>` 严格大于：同分时保留表序靠前的条目。
        if best.is_none_or(|(_, best_lits)| literals > best_lits) {
            best = Some((i, literals));
        }
    }
    best.map(|(i, _)| i)
}

/// Route a REST request. Returns `(status, body)`.
///
/// 分派表 `ROUTES` 是路由的事实来源（`match_route` 决定命中与否、字面量段优先）；
/// 下面的 `match` 只负责把命中的路由翻译成 handler 调用 —— 元数据表放不了函数
/// 指针（sync 回 `(u16, Value)`、async 回 future，类型不同），所以分派保留在
/// 这里。`match_route_agrees_with_handle_rest` 钉住两者不分家。
pub async fn handle_rest(
    core: &Arc<Core>,
    method: &str,
    path: &str,
    _query: &Value,
    body: &Value,
) -> (u16, Value) {
    let method = method.to_ascii_uppercase();
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if match_route(&method, &segs).is_none() {
        return (
            404,
            json!({ "error": format!("no route: {method} {path}") }),
        );
    }
    match (method.as_str(), segs.as_slice()) {
        ("GET", ["path"]) => misc::path_info(),
        ("GET", ["project", "current"]) => misc::project_current(),
        ("GET", ["config", "providers"]) => providers::config_providers(core),
        ("GET", ["provider"]) => providers::provider_root(core),
        ("GET", ["provider", "auth"]) => providers::provider_auth(),
        ("GET", ["model", "default"]) => providers::model_default(core),
        ("GET", ["model"]) => providers::model_list(core),
        ("GET", ["experimental", "capabilities"]) => misc::capabilities(),
        ("GET", ["experimental", "console"]) => misc::experimental_console(),
        ("GET", ["agent"]) => providers::agent_list(core),
        ("GET", ["config"]) => misc::config_root(core),
        ("GET", ["mcp"]) => misc::mcp_list(),
        ("PUT", ["auth", pid]) => write::auth_set(core, pid, body).await,
        ("DELETE", ["auth", pid]) => write::auth_remove(core, pid),
        ("PUT", ["provider", pid, "models", mid]) => {
            write::provider_model_add(core, pid, mid, body)
        }
        ("GET", ["session"]) => sessions::session_list(core),
        ("POST", ["session"]) => sessions::session_create(core, body).await,
        ("GET", ["session", "status"]) => sessions::session_status(core),
        ("GET", ["session", sid]) => sessions::session_get(core, sid),
        ("PATCH", ["session", sid]) => sessions::session_update(core, sid, body).await,
        ("GET", ["session", sid, "message"]) => sessions::session_messages(core, sid),
        ("POST", ["session", sid, "model"]) => {
            sessions::session_switch_model(core, sid, body).await
        }
        ("POST", ["session", sid, "message"]) => sessions::session_prompt(core, sid, body).await,
        ("POST", ["session", sid, "prompt"]) => sessions::session_prompt(core, sid, body).await,
        ("POST", ["session", sid, "abort"]) => sessions::session_abort(core, sid),
        ("GET", ["session", _, "todo" | "diff" | "children"]) => sessions::empty_list(),
        ("GET", ["permission"]) => permission::permission_list(core),
        ("POST", ["permission", rid]) => permission::permission_reply(core, rid, body),
        ("POST", ["permission", rid, "reply"]) => permission::permission_reply(core, rid, body),
        _ => (
            404,
            json!({ "error": format!("no route: {method} {path}") }),
        ),
    }
}

#[cfg(test)]
mod tests;
