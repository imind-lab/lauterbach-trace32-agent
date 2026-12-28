//! REST dispatch and v1 shape (FR-7, IF-4, IF-9).
//!
//! Handlers take `(&Arc<Core>, params, query, body)` but dispatch is
//! segment-based (no regex): the path is split on `/`, empty segments dropped,
//! then matched against a static arm table. Unmatched routes return `404` with
//! an `error` string — never a `200` empty body (FR-7.3).
//!
//! M3 Task 6: `Core` is now shared (Arc) across the stdin pump and spawned
//! turn tasks. Event emission goes through one `mpsc` channel (`Core::publish`
//! → `tx.try_send` of the full wire frame); `rest_reply` frames use the same
//! channel, so a single FIFO guarantees events land before the reply that
//! caused them. std Mutexes guard the tables with short critical sections —
//! never held across an await.

pub mod misc;
pub mod permission;
pub mod providers;
pub mod sessions;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use tokio_util::sync::CancellationToken;

use crate::direct::shape;

/// Shared in-memory backend state (M1: no persistence; M3: settings-driven
/// agent). `parts` is the M3 part table (Task 7/10 populate it; no disk
/// persistence in M3) — keyed by message id, each message owning an
/// inner `Arc<Mutex<Vec>>` cell so a `PartStream` can hold it by handle.
/// `tx` carries every wire frame the pump writes. `agents` caches one
/// `AgentRuntime` per sid; `running` tracks the in-flight turn per sid with
/// its cancellation token (both Task 10).
pub struct Core {
    settings: std::sync::RwLock<crate::config::Config>,
    pub sessions: Mutex<BTreeMap<String, Value>>,
    pub messages: Mutex<BTreeMap<String, Vec<Value>>>,
    pub parts: Mutex<BTreeMap<String, Arc<Mutex<Vec<Value>>>>>,
    pub tx: tokio::sync::mpsc::Sender<Value>,
    /// Pending HITL approvals: rid → oneshot the TUI reply lands on (Task 8).
    pub pending_perm: Mutex<HashMap<String, tokio::sync::oneshot::Sender<String>>>,
    /// rid → the `permission.asked` payload (for the reply envelope/list).
    pub pending_perm_meta: Mutex<HashMap<String, Value>>,
    /// Tool names the user "always" approved (session-lifetime memory).
    pub always_allowed: Mutex<BTreeSet<String>>,
    /// Lazily assembled agent runtimes, cached per session (Task 10).
    pub agents: Mutex<BTreeMap<String, Arc<crate::agent::AgentRuntime>>>,
    /// In-flight turns: sid → cancellation token (Task 10).
    pub running: Mutex<BTreeMap<String, CancellationToken>>,
}

impl Core {
    pub fn new(settings: crate::config::Config, tx: tokio::sync::mpsc::Sender<Value>) -> Self {
        Self {
            pending_perm: Mutex::new(HashMap::new()),
            pending_perm_meta: Mutex::new(HashMap::new()),
            always_allowed: Mutex::new(BTreeSet::new()),
            settings: std::sync::RwLock::new(settings),
            sessions: Mutex::new(BTreeMap::new()),
            messages: Mutex::new(BTreeMap::new()),
            parts: Mutex::new(BTreeMap::new()),
            agents: Mutex::new(BTreeMap::new()),
            running: Mutex::new(BTreeMap::new()),
            tx,
        }
    }

    /// 当前设置快照（`/connect` 等写盘后由 `reload_settings` 更新）。
    pub fn settings(&self) -> crate::config::Config {
        self.settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 重新按当前环境变量/文件链加载配置（写 config.json 后调用）。
    pub fn reload_settings(&self) {
        let cur = self.settings();
        match crate::config::load(&|k| std::env::var(k).ok(), &cur.cwd, &cur.home) {
            Ok(next) => {
                *self.settings.write().unwrap_or_else(|e| e.into_inner()) = next;
            }
            Err(e) => eprintln!("[direct] 重新加载配置失败: {e}"),
        }
    }

    /// Queue a v1 event as a full wire frame (`{"kind":"event","frame":…}`).
    /// Failed sends are ignored: after the pump exits there is no consumer and
    /// the process shuts down anyway.
    pub fn publish(&self, etype: &str, data: Value) {
        let frame = json!({ "kind": "event", "frame": shape::legacy_frame(etype, data) });
        let _ = self.tx.try_send(frame);
    }
}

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
        ("PUT", ["auth", pid]) => providers::auth_set(core, pid, body).await,
        ("DELETE", ["auth", pid]) => providers::auth_remove(core, pid),
        ("PUT", ["provider", pid, "models", mid]) => {
            providers::provider_model_add(core, pid, mid, body)
        }
        ("GET", ["session"]) => sessions::session_list(core),
        ("POST", ["session"]) => sessions::session_create(core, body),
        ("GET", ["session", "status"]) => sessions::session_status(core),
        ("GET", ["session", sid]) => sessions::session_get(core, sid),
        ("PATCH", ["session", sid]) => sessions::session_update(core, sid, body),
        ("GET", ["session", sid, "message"]) => sessions::session_messages(core, sid),
        ("POST", ["session", sid, "model"]) => sessions::session_switch_model(core, sid, body),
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
mod tests {
    use super::*;
    use serde_json::json;

    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::config::Config;
    use crate::safety::SafetyProfile;
    use crate::safety::regions::ProtectedRegions;

    static NEXT_HOME: AtomicU64 = AtomicU64::new(0);

    fn tmp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "t32-rest-{}-{}-{}-{}",
            tag,
            std::process::id(),
            NEXT_HOME.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join(".trace32-agent")).unwrap();
        dir
    }

    fn cfg_with_home(home: PathBuf, model: Option<&str>, provider: &str) -> Config {
        Config {
            profile: SafetyProfile::Readonly,
            regions: ProtectedRegions::defaults(),
            host: "localhost".into(),
            port: 20000,
            protocol: "TCP".into(),
            t32sys: PathBuf::from("/tmp/t32"),
            hints: None,
            log_dir: None,
            model: model.map(str::to_string),
            model_provider: provider.into(),
            openai_base_url: "http://localhost:8000/v1".into(),
            openai_api_key: "local".into(),
            provider_display_name: None,
            model_display_name: None,
            servers: PathBuf::from("/tmp/mcpServers.json"),
            cwd: PathBuf::from("/tmp"),
            home,
        }
    }

    /// Minimal config with only the model/provider-related fields varying.
    fn cfg(model: Option<&str>, provider: &str) -> Config {
        cfg_with_home(tmp_home("cfg"), model, provider)
    }

    fn write_cfg(home: &Path, value: &Value) {
        std::fs::write(
            home.join(".trace32-agent/config.json"),
            serde_json::to_string_pretty(value).unwrap(),
        )
        .unwrap();
    }

    fn read_cfg(home: &Path) -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(home.join(".trace32-agent/config.json")).unwrap(),
        )
        .unwrap()
    }

    fn loaded_cfg(home: &Path) -> Config {
        crate::config::load(&|_| None, home, home).unwrap()
    }

    fn core(settings: Config) -> Arc<Core> {
        let (tx, _rx) = tokio::sync::mpsc::channel(1024);
        Arc::new(Core::new(settings, tx))
    }

    /// Core with the event channel kept so tests can assert the published
    /// frame sequence.
    fn core_with_rx(settings: Config) -> (Arc<Core>, tokio::sync::mpsc::Receiver<Value>) {
        let (tx, rx) = tokio::sync::mpsc::channel(1024);
        (Arc::new(Core::new(settings, tx)), rx)
    }

    #[tokio::test]
    async fn providers_route_config_driven() {
        let home = tmp_home("providers");
        write_cfg(
            &home,
            &json!({
                "model": "sglang/DeepSeek-V4",
                "provider": {
                    "sglang": {
                        "name": "SGLang",
                        "options": {"baseURL": "http://127.0.0.1:30000/v1", "apiKey": "sk-x"},
                        "models": {"DeepSeek-V4": {"name": "DeepSeek V4"}}
                    }
                }
            }),
        );
        let c = core(loaded_cfg(&home));
        let q = json!({});
        let (st, b) = handle_rest(&c, "GET", "/config/providers", &q, &json!({})).await;
        assert_eq!(st, 200);
        let providers = b["providers"].as_array().unwrap();
        assert_eq!(providers.len(), 2);
        // 虚拟 t32 永远第一；显示名与真实 provider 同名时改为 TRACE32
        let virt = &providers[0];
        assert_eq!(virt["id"], "t32");
        assert_eq!(virt["name"], "TRACE32");
        assert_eq!(virt["models"]["trace32"]["id"], "trace32");
        assert_eq!(virt["models"]["trace32"]["name"], "DeepSeek V4");
        assert_eq!(
            virt["models"]["trace32"]["realModel"],
            json!({"providerID": "sglang", "modelID": "DeepSeek-V4"})
        );
        let real = &providers[1];
        assert_eq!(real["id"], "sglang");
        assert_eq!(real["name"], "SGLang");
        assert_eq!(real["source"], "config");
        assert_eq!(real["models"]["DeepSeek-V4"]["providerID"], "sglang");
        assert_eq!(real["models"]["DeepSeek-V4"]["name"], "DeepSeek V4");
        assert_eq!(real["models"]["DeepSeek-V4"]["family"], "sglang");
        assert_eq!(real["models"]["DeepSeek-V4"]["api"]["url"], "");
        assert_eq!(
            real["models"]["DeepSeek-V4"]["api"]["npm"],
            "@ai-sdk/openai-compatible"
        );
        assert_eq!(b["default"], json!({"sglang": "DeepSeek-V4"}));

        let (st, b2) = handle_rest(&c, "GET", "/provider", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b2["default"], json!({"sglang": "DeepSeek-V4"}));
        assert_eq!(b2["all"], json!([{"id": "sglang", "name": "SGLang"}]));
        assert_eq!(b2["connected"], json!(["sglang"]));

        let (st, b3) = handle_rest(&c, "GET", "/model", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b3["data"][0]["id"], "trace32");
        assert_eq!(b3["data"][0]["providerID"], "t32");
        assert_eq!(b3["data"][0]["name"], "DeepSeek V4");
        let (st, b4) = handle_rest(&c, "GET", "/model/default", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b4["data"]["id"], "trace32");

        let (st, b5) = handle_rest(&c, "GET", "/agent", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(
            b5[0]["model"],
            json!({"providerID": "sglang", "modelID": "DeepSeek-V4"})
        );
        let (st, b6) = handle_rest(&c, "GET", "/config", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b6["model"], "sglang/DeepSeek-V4");
    }

    #[tokio::test]
    async fn providers_route_virtual_default_when_no_model() {
        let c = core(cfg(None, ""));
        let q = json!({});
        let (st, b) = handle_rest(&c, "GET", "/config/providers", &q, &json!({})).await;
        assert_eq!(st, 200);
        let providers = b["providers"].as_array().unwrap();
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0]["id"], "t32");
        assert_eq!(providers[0]["name"], "");
        assert_eq!(providers[0]["models"]["trace32"]["name"], "未配置模型");
        assert!(providers[0]["models"]["trace32"].get("realModel").is_none());
        assert_eq!(b["default"], json!({"t32": "trace32"}));

        let (st, b2) = handle_rest(&c, "GET", "/config", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b2["model"], "t32/trace32");
        let (st, b3) = handle_rest(&c, "GET", "/agent", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(
            b3[0]["model"],
            json!({"providerID": "t32", "modelID": "trace32"})
        );
    }

    #[tokio::test]
    async fn bootstrap_routes_200_correct_types() {
        let c = core(cfg(None, "openai"));
        let q = json!({});
        let (st, b) = handle_rest(&c, "GET", "/config/providers", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert!(b["providers"].is_array(), "providers must be array");
        assert!(b["default"].is_object());

        let (st, b) = handle_rest(&c, "GET", "/agent", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert!(b.is_array(), "agent must be array");

        let (st, b) = handle_rest(&c, "GET", "/config", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert!(b["agent"].is_object());

        let (st, b) = handle_rest(&c, "GET", "/provider", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert!(b["all"].is_array());
        assert!(b["default"].is_object());
        assert!(b["connected"].is_array());
    }

    #[tokio::test]
    async fn unknown_route_is_404_not_200() {
        let c = core(cfg(None, "openai"));
        let (st, b) = handle_rest(&c, "GET", "/nope/xyz", &json!({}), &json!({})).await;
        assert_eq!(st, 404);
        assert!(b["error"].is_string());
    }

    #[tokio::test]
    async fn session_lifecycle() {
        let c = core(cfg(None, "openai"));
        let (st, s) = handle_rest(
            &c,
            "POST",
            "/session",
            &json!({}),
            &json!({"id":"ses_a","title":"T"}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(s["id"], "ses_a");

        let (st, _) = handle_rest(&c, "POST", "/session", &json!({}), &json!({"id":"ses_a"})).await;
        assert_eq!(st, 400); // duplicate

        let (st, list) = handle_rest(&c, "GET", "/session", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(list.as_array().unwrap().len(), 1);

        let (st, _) = handle_rest(
            &c,
            "PATCH",
            "/session/ses_a",
            &json!({}),
            &json!({"title":"新名"}),
        )
        .await;
        assert_eq!(st, 200);

        let (st, _) = handle_rest(
            &c,
            "PATCH",
            "/session/missing",
            &json!({}),
            &json!({"title":"x"}),
        )
        .await;
        assert_eq!(st, 404);

        let (st, _) = handle_rest(
            &c,
            "POST",
            "/session/ses_a/prompt",
            &json!({}),
            &json!({"text":"hi"}),
        )
        .await;
        assert_eq!(st, 200);

        let (st, _) = handle_rest(
            &c,
            "POST",
            "/session/ses_a/prompt",
            &json!({}),
            &json!({"text":"  "}),
        )
        .await;
        assert_eq!(st, 400);
    }

    #[tokio::test]
    async fn session_message_and_permission_shapes() {
        let c = core(cfg(None, "openai"));
        handle_rest(&c, "POST", "/session", &json!({}), &json!({"id":"ses_b"})).await;
        // 无模型：post message 走未配置引导（{ok:true}），不落消息。
        let (st, reply) = handle_rest(
            &c,
            "POST",
            "/session/ses_b/message",
            &json!({}),
            &json!({"parts":[{"type":"text","text":"hello"}]}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(reply["ok"], true);

        let (st, msgs) =
            handle_rest(&c, "GET", "/session/ses_b/message", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        let arr = msgs.as_array().unwrap();
        assert_eq!(arr.len(), 0, "未配置模型不得落任何消息");

        let (st, status) = handle_rest(&c, "GET", "/session/status", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(status["ses_b"]["type"], "idle");

        let (st, list) =
            handle_rest(&c, "GET", "/session/ses_b/todo", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        assert!(list.is_array());

        let (st, perm) = handle_rest(&c, "GET", "/permission", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        assert!(perm["data"].is_array());

        let (st, rep) = handle_rest(
            &c,
            "POST",
            "/permission/per_1/reply",
            &json!({}),
            &json!({"reply":"always"}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(rep["reply"], "always");
    }

    // ---- Task 10: 模型未配置引导 / busy 防重入 / abort ----

    /// 未配置模型：不落任何消息，弹 /connect 引导后立即 idle
    /// —— 未配置只是还没配置，不是错误。
    #[tokio::test]
    async fn prompt_without_model_emits_connect_guide_idle() {
        let (c, mut rx) = core_with_rx(cfg(None, "openai"));
        let (st, b) = handle_rest(
            &c,
            "POST",
            "/session/ses_m/message",
            &json!({}),
            &json!({"text":"hi"}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(b["ok"], true);

        let mut saw_connect = false;
        let mut saw_status_idle = false;
        let mut saw_idle = false;
        while let Ok(f) = rx.try_recv() {
            match f["frame"]["payload"]["type"].as_str() {
                Some("tui.command.execute") => {
                    assert_eq!(
                        f["frame"]["payload"]["properties"]["command"],
                        "provider.connect"
                    );
                    saw_connect = true;
                }
                Some("session.status") => {
                    assert_eq!(
                        f["frame"]["payload"]["properties"]["status"]["type"],
                        "idle"
                    );
                    saw_status_idle = true;
                }
                Some("session.idle") => {
                    assert_eq!(f["frame"]["payload"]["properties"]["sessionID"], "ses_m");
                    saw_idle = true;
                }
                _ => {}
            }
        }
        assert!(saw_connect, "必须发布 tui.command.execute provider.connect");
        assert!(saw_status_idle && saw_idle, "必须立即回到 idle");

        // 不落 user/assistant 消息、不建 agent。
        let (_, msgs) =
            handle_rest(&c, "GET", "/session/ses_m/message", &json!({}), &json!({})).await;
        assert_eq!(msgs.as_array().unwrap().len(), 0);
        assert!(c.agents.lock().unwrap().is_empty(), "不得建 agent");
        assert!(c.running.lock().unwrap().is_empty(), "不得 spawn 回合");
    }

    /// 同一会话已有在飞回合：仍回显 user 消息，但不再 spawn 第二个回合
    /// （stderr 审计行 `[direct] turn busy {sid}`，TUI 侧可见于 direct.log）。
    #[tokio::test]
    async fn prompt_twice_busy_does_not_spawn_second_turn() {
        let (c, _rx) = core_with_rx(cfg(Some("probe-model"), "openai"));
        c.running
            .lock()
            .unwrap()
            .insert("ses_b".to_string(), CancellationToken::new());
        for _ in 0..2 {
            let (st, b) = handle_rest(
                &c,
                "POST",
                "/session/ses_b/message",
                &json!({}),
                &json!({"text":"hi"}),
            )
            .await;
            assert_eq!(st, 200);
            assert_eq!(b["role"], "user", "busy 时仍回显 user 消息");
        }
        assert_eq!(
            c.running.lock().unwrap().len(),
            1,
            "busy 时不得 spawn 第二个回合"
        );
        let (_, msgs) =
            handle_rest(&c, "GET", "/session/ses_b/message", &json!({}), &json!({})).await;
        let arr = msgs.as_array().unwrap();
        assert_eq!(arr.len(), 2, "每次 prompt 都回显一条");
        // 回显 wire 形状：info 是 v1 消息、parts 走 part 表。
        assert_eq!(arr[0]["info"]["role"], "user");
        assert_eq!(arr[0]["parts"][0]["text"], "hi");
    }

    /// abort：无在飞回合 → aborted=false；有 → cancel 并回 true。
    #[tokio::test]
    async fn abort_without_turn_reports_false() {
        let c = core(cfg(None, "openai"));
        let (st, b) = handle_rest(&c, "POST", "/session/ses_x/abort", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b["ok"], true);
        assert_eq!(b["aborted"], false);

        let tok = CancellationToken::new();
        c.running
            .lock()
            .unwrap()
            .insert("ses_y".to_string(), tok.clone());
        let (st, b) = handle_rest(&c, "POST", "/session/ses_y/abort", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b["aborted"], true);
        assert!(tok.is_cancelled(), "abort 必须取消在飞回合的 token");
    }

    // ---- 统一 config.json：provider / auth / models / session model ----

    /// 本地 OpenAI 兼容 `/models` 桩：记录请求原文，返回给定状态与 body。
    fn spawn_models_server(
        status: &'static str,
        body: &'static str,
        seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    ) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut data = Vec::new();
                let mut buf = [0u8; 4096];
                while !data.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => data.extend_from_slice(&buf[..n]),
                    }
                }
                seen.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&data).to_string());
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}/v1"), handle)
    }

    #[tokio::test]
    async fn auth_set_validates_and_persists_key() {
        let c = core(cfg(None, ""));
        let q = json!({});
        let (st, b) = handle_rest(&c, "PUT", "/auth/t32", &q, &json!({"key": "k"})).await;
        assert_eq!(st, 400);
        assert_eq!(b["error"], "virtual provider t32 takes no api key");

        let (st, b) = handle_rest(&c, "PUT", "/auth/Bad!", &q, &json!({"key": "k"})).await;
        assert_eq!(st, 400);
        assert_eq!(b["error"], "invalid provider id: 'Bad!'");

        for bad in [
            json!({"type": "oauth", "key": "k"}),
            json!({"type": null, "key": "k"}),
            json!({"key": ""}),
            json!({"type": "api"}),
        ] {
            let (st, b) = handle_rest(&c, "PUT", "/auth/myprov", &q, &bad).await;
            assert_eq!(st, 400, "bad body {bad}");
            assert_eq!(b["error"], "expected {type: 'api', key: <non-empty str>}");
        }

        let (st, b) = handle_rest(&c, "PUT", "/auth/myprov", &q, &json!({"key": "sk-1"})).await;
        assert_eq!(st, 200);
        assert_eq!(b, json!(true));
        let cfg = read_cfg(&c.settings().home);
        assert_eq!(cfg["provider"]["myprov"]["name"], "myprov");
        assert_eq!(cfg["provider"]["myprov"]["options"]["apiKey"], "sk-1");
        assert!(
            cfg["provider"]["myprov"]["options"]
                .get("baseURL")
                .is_none()
        );
        assert!(cfg.get("model").is_none());
    }

    #[tokio::test]
    async fn auth_set_discovers_models_and_sets_default() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (base, handle) = spawn_models_server(
            "200 OK",
            r#"{"data":[{"id":"m-one"},{"id":"m-two"}]}"#,
            seen.clone(),
        );
        let home = tmp_home("discover");
        let c = core(loaded_cfg(&home));
        let (st, b) = handle_rest(
            &c,
            "PUT",
            "/auth/local",
            &json!({}),
            &json!({
                "type": "api",
                "key": "sk-test",
                "metadata": {"baseURL": base}
            }),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(b, json!(true));
        handle.join().unwrap();

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let req = seen[0].to_ascii_lowercase();
        assert!(req.contains("get /v1/models "), "{req}");
        assert!(req.contains("authorization: bearer sk-test"), "{req}");

        let cfg = read_cfg(&home);
        let entry = &cfg["provider"]["local"];
        assert_eq!(entry["options"]["apiKey"], "sk-test");
        assert_eq!(entry["options"]["baseURL"], base);
        let models = entry["models"].as_object().unwrap();
        assert!(models.contains_key("m-one") && models.contains_key("m-two"));
        let m1 = &entry["models"]["m-one"];
        assert_eq!(m1["name"], "m-one");
        assert_eq!(m1["temperature"], json!(0.6));
        assert_eq!(m1["topP"], json!(0.95));
        assert_eq!(m1["topK"], Value::Null);
        assert_eq!(m1["reasoning"], json!(true));
        assert_eq!(m1["reasoningEffort"], json!("medium"));
        assert_eq!(cfg["model"], "local/m-one");
        assert_eq!(c.settings().model.as_deref(), Some("m-one"));
        assert_eq!(c.settings().model_provider, "local");
    }

    #[tokio::test]
    async fn auth_set_existing_models_skips_discovery_and_sets_first_default() {
        let home = tmp_home("existing-models");
        write_cfg(
            &home,
            &json!({
                "provider": {
                    "existing": {
                        "name": "Existing",
                        "options": {"baseURL": "http://127.0.0.1:1/v1"},
                        "models": {"m1": {"name": "M1", "temperature": 0.2}}
                    }
                }
            }),
        );
        let c = core(loaded_cfg(&home));
        let (st, b) = handle_rest(
            &c,
            "PUT",
            "/auth/existing",
            &json!({}),
            &json!({"key": "sk-new"}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(b, json!(true));
        let cfg = read_cfg(&home);
        assert_eq!(cfg["provider"]["existing"]["options"]["apiKey"], "sk-new");
        assert_eq!(
            cfg["provider"]["existing"]["models"]["m1"]["temperature"],
            0.2
        );
        assert_eq!(cfg["model"], "existing/m1");
    }

    #[tokio::test]
    async fn auth_set_discovery_http_error_is_silent() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (base, handle) = spawn_models_server(
            "500 Internal Server Error",
            r#"{"error":"x"}"#,
            seen.clone(),
        );
        let home = tmp_home("discover-fail");
        let c = core(loaded_cfg(&home));
        let (st, b) = handle_rest(
            &c,
            "PUT",
            "/auth/lo",
            &json!({}),
            &json!({"key": "none", "metadata": {"baseURL": base}}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(b, json!(true));
        handle.join().unwrap();
        let seen = seen.lock().unwrap();
        assert!(!seen[0].to_ascii_lowercase().contains("authorization:"));
        let cfg = read_cfg(&home);
        assert_eq!(cfg["provider"]["lo"]["options"]["apiKey"], "none");
        assert!(cfg["provider"]["lo"].get("models").is_none());
        assert!(cfg.get("model").is_none());
    }

    #[tokio::test]
    async fn auth_remove_removes_only_api_key() {
        let c = core(cfg(None, ""));
        let q = json!({});
        let (st, b) = handle_rest(&c, "DELETE", "/auth/t32", &q, &json!({})).await;
        assert_eq!(st, 400);
        assert_eq!(b["error"], "invalid provider id: 't32'");
        let (st, b) = handle_rest(&c, "DELETE", "/auth/Bad!", &q, &json!({})).await;
        assert_eq!(st, 400);
        assert_eq!(b["error"], "invalid provider id: 'Bad!'");
        let (st, b) = handle_rest(&c, "DELETE", "/auth/nope", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b, json!(false));

        handle_rest(&c, "PUT", "/auth/openai", &q, &json!({"key": "sk"})).await;
        let (st, b) = handle_rest(&c, "DELETE", "/auth/openai", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b, json!(true));
        let cfg = read_cfg(&c.settings().home);
        assert!(cfg["provider"]["openai"]["options"].get("apiKey").is_none());
        assert_eq!(cfg["provider"]["openai"]["name"], "openai");
        let (st, b) = handle_rest(&c, "DELETE", "/auth/openai", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b, json!(false));
    }

    #[tokio::test]
    async fn provider_model_add_validates_and_merges() {
        let home = tmp_home("model-add");
        write_cfg(
            &home,
            &json!({
                "provider": {
                    "p": {
                        "options": {"baseURL": "http://127.0.0.1:30000/v1"},
                        "models": {"old": {"name": "Old", "temperature": 0.1}}
                    },
                    "nobase": {"options": {}}
                }
            }),
        );
        let c = core(loaded_cfg(&home));
        let q = json!({});

        let (st, b) = handle_rest(&c, "PUT", "/provider/t32/models/m", &q, &json!({})).await;
        assert_eq!(st, 400);
        assert_eq!(b["error"], "virtual provider t32 takes no models");
        let (st, b) = handle_rest(&c, "PUT", "/provider/Bad/models/m", &q, &json!({})).await;
        assert_eq!(st, 400);
        assert_eq!(b["error"], "invalid provider id: 'Bad'");
        let (st, b) = handle_rest(&c, "PUT", "/provider/p/models/%20", &q, &json!({})).await;
        assert_eq!(st, 400);
        assert_eq!(b["error"], "invalid model id");
        let long = "a".repeat(201);
        let (st, b) = handle_rest(
            &c,
            "PUT",
            &format!("/provider/p/models/{long}"),
            &q,
            &json!({}),
        )
        .await;
        assert_eq!(st, 400);
        assert_eq!(b["error"], "invalid model id");
        for bad_name in [
            json!({"name": ""}),
            json!({"name": "   "}),
            json!({"name": 5}),
        ] {
            let (st, b) = handle_rest(&c, "PUT", "/provider/p/models/m", &q, &bad_name).await;
            assert_eq!(st, 400, "bad name {bad_name}");
            assert_eq!(b["error"], "name must be a non-empty string or omitted");
        }
        let (st, b) = handle_rest(&c, "PUT", "/provider/missing/models/m", &q, &json!({})).await;
        assert_eq!(st, 404);
        assert_eq!(
            b["error"],
            "provider 'missing' not found (connect it and set baseURL first)"
        );
        let (st, b) = handle_rest(&c, "PUT", "/provider/nobase/models/m", &q, &json!({})).await;
        assert_eq!(st, 400);
        assert_eq!(
            b["error"],
            "provider 'nobase' has no baseURL (set it in /connect custom flow)"
        );

        let (st, b) = handle_rest(
            &c,
            "PUT",
            "/provider/p/models/m-new",
            &q,
            &json!({"name": "  Nice  "}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(
            b,
            json!({"providerID": "p", "modelID": "m-new", "name": "Nice"})
        );
        let mut cfg = read_cfg(&home);
        assert_eq!(cfg["model"], "p/m-new");
        assert_eq!(cfg["provider"]["p"]["models"]["m-new"]["name"], "Nice");
        assert_eq!(cfg["provider"]["p"]["models"]["m-new"]["topP"], 0.95);
        // 改名走键级合并：保留旧模型已配的采样键
        cfg["provider"]["p"]["models"]["old"]["temperature"] = json!(0.33);
        write_cfg(&home, &cfg);
        let (st, b) = handle_rest(
            &c,
            "PUT",
            "/provider/p/models/old",
            &q,
            &json!({"name": "Old Renamed"}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(b["name"], "Old Renamed");
        let cfg = read_cfg(&home);
        assert_eq!(cfg["provider"]["p"]["models"]["old"]["name"], "Old Renamed");
        assert_eq!(cfg["provider"]["p"]["models"]["old"]["temperature"], 0.33);
        // 已配置默认不被后续 Add model 覆盖
        assert_eq!(cfg["model"], "p/m-new");
        // name 省略 / null 合法，返回 null
        for body in [json!({}), json!({"name": null})] {
            let mid = if body.get("name").is_some() {
                "m-null"
            } else {
                "m-omit"
            };
            let (st, b) =
                handle_rest(&c, "PUT", &format!("/provider/p/models/{mid}"), &q, &body).await;
            assert_eq!(st, 200);
            assert_eq!(b, json!({"providerID": "p", "modelID": mid, "name": null}));
        }
    }

    #[tokio::test]
    async fn session_switch_model_persists_and_publishes() {
        let home = tmp_home("switch");
        write_cfg(
            &home,
            &json!({
                "provider": {
                    "p": {
                        "options": {"baseURL": "http://127.0.0.1:30000/v1"},
                        "models": {"m": {"name": "M"}}
                    }
                }
            }),
        );
        let (c, mut rx) = core_with_rx(loaded_cfg(&home));
        let q = json!({});
        let (st, _) = handle_rest(&c, "POST", "/session", &q, &json!({"id": "ses_z"})).await;
        assert_eq!(st, 200);
        while rx.try_recv().is_ok() {}

        let (st, b) = handle_rest(
            &c,
            "POST",
            "/session/ses_z/model",
            &q,
            &json!({"model": {"providerID": "p", "id": "m"}}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(b["model"], json!({"providerID": "p", "modelID": "m"}));
        assert_eq!(read_cfg(&home)["model"], "p/m");
        assert_eq!(c.settings().model.as_deref(), Some("m"));
        assert_eq!(c.settings().model_provider, "p");
        let mut saw_updated = false;
        while let Ok(frame) = rx.try_recv() {
            if frame["frame"]["payload"]["type"] == "session.updated" {
                let info = &frame["frame"]["payload"]["properties"]["info"];
                if info["id"] == "ses_z" && info["model"]["modelID"] == "m" {
                    saw_updated = true;
                }
            }
        }
        assert!(saw_updated, "切换已有会话模型必须发布 session.updated");

        // 未知会话：返回壳 {id, model}；已配置默认不被覆盖
        let (st, b) = handle_rest(
            &c,
            "POST",
            "/session/ghost/model",
            &q,
            &json!({"model": {"providerID": "other", "modelID": "x"}}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(
            b,
            json!({"id": "ghost", "model": {"providerID": "other", "modelID": "x"}})
        );
        assert_eq!(read_cfg(&home)["model"], "p/m");

        // 非 dict / 缺 model → 虚拟默认
        let (st, b) = handle_rest(
            &c,
            "POST",
            "/session/ses_z/model",
            &q,
            &json!({"model": "bad"}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(
            b["model"],
            json!({"providerID": "t32", "modelID": "trace32"})
        );
        assert_eq!(read_cfg(&home)["model"], "p/m");
    }

    #[tokio::test]
    async fn session_prompt_model_updates_session_and_persists_default() {
        let home = tmp_home("prompt-model");
        write_cfg(
            &home,
            &json!({
                "provider": {
                    "p": {
                        "options": {"baseURL": "http://127.0.0.1:30000/v1"},
                        "models": {"m": {"name": "M"}}
                    }
                }
            }),
        );
        let (c, mut rx) = core_with_rx(loaded_cfg(&home));
        let q = json!({});
        let (st, _) = handle_rest(&c, "POST", "/session", &q, &json!({"id": "ses_p"})).await;
        assert_eq!(st, 200);
        while rx.try_recv().is_ok() {}

        // 阻止真正 spawn 回合（busy guard）：只验证模型落盘/更新/事件与回显。
        let tok = CancellationToken::new();
        c.running.lock().unwrap().insert("ses_p".to_string(), tok);
        let (st, b) = handle_rest(
            &c,
            "POST",
            "/session/ses_p/message",
            &q,
            &json!({"text": "hi", "model": {"providerID": "p", "modelID": "m"}}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(b["role"], "user");
        assert_eq!(b["model"], json!({"providerID": "p", "modelID": "m"}));
        assert_eq!(read_cfg(&home)["model"], "p/m");
        let sess = c.sessions.lock().unwrap().get("ses_p").cloned().unwrap();
        assert_eq!(sess["model"], json!({"providerID": "p", "modelID": "m"}));
        let mut saw_updated = false;
        while let Ok(frame) = rx.try_recv() {
            if frame["frame"]["payload"]["type"] == "session.updated" {
                let info = &frame["frame"]["payload"]["properties"]["info"];
                if info["id"] == "ses_p" && info["model"]["modelID"] == "m" {
                    saw_updated = true;
                }
            }
        }
        assert!(saw_updated, "prompt 携带模型变更必须发布 session.updated");
    }

    #[tokio::test]
    async fn session_create_defaults_to_configured_real_model_pair() {
        let home = tmp_home("create-pair");
        write_cfg(
            &home,
            &json!({
                "model": "p/m",
                "provider": {
                    "p": {
                        "options": {"baseURL": "http://127.0.0.1:30000/v1"},
                        "models": {"m": {"name": "M"}}
                    }
                }
            }),
        );
        let c = core(loaded_cfg(&home));
        let (st, s) =
            handle_rest(&c, "POST", "/session", &json!({}), &json!({"id": "ses_c"})).await;
        assert_eq!(st, 200);
        assert_eq!(s["model"], json!({"providerID": "p", "modelID": "m"}));
        let (st, s2) = handle_rest(
            &c,
            "POST",
            "/session",
            &json!({}),
            &json!({"id": "ses_c2", "model": {"providerID": "p", "id": "m"}}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(s2["model"], json!({"providerID": "p", "modelID": "m"}));
    }

    // ---- 路由表元数据（Backend Modularization Task 1）----

    /// 把一条路由转成人类可读串，断言失败时直接指出是哪条。
    /// `multi: true` 表示 pattern 最后一段是多值尾段（`todo|diff|children`）。
    fn describe_route(r: &Route) -> String {
        let last = r.pattern.len() - 1;
        let segs: Vec<String> = r
            .pattern
            .iter()
            .enumerate()
            .map(|(i, s)| {
                if i == last && r.multi {
                    "todo|diff|children".to_string()
                } else {
                    (*s).to_string()
                }
            })
            .collect();
        format!("{} /{}", r.method, segs.join("/"))
    }

    /// 路由表是 `handle_rest` 分派表的完整转录：逐条 `(method, pattern)` 一致，
    /// 顺序一致。`_` 表示通配段（对应原 match 里的 sid/pid/rid 绑定），
    /// `todo|diff|children` 表示多值尾段（一条 arm，`multi: true`）。
    #[test]
    fn route_table_is_complete() {
        // 转录自 handle_rest 的分派表（原 match 的 29 个 arm）。
        let want: Vec<(&str, &[&str], bool)> = vec![
            ("GET", &["path"], false),
            ("GET", &["project", "current"], false),
            ("GET", &["config", "providers"], false),
            ("GET", &["provider"], false),
            ("GET", &["provider", "auth"], false),
            ("GET", &["model", "default"], false),
            ("GET", &["model"], false),
            ("GET", &["experimental", "capabilities"], false),
            ("GET", &["experimental", "console"], false),
            ("GET", &["agent"], false),
            ("GET", &["config"], false),
            ("GET", &["mcp"], false),
            ("PUT", &["auth", "_"], false),
            ("DELETE", &["auth", "_"], false),
            ("PUT", &["provider", "_", "models", "_"], false),
            ("GET", &["session"], false),
            ("POST", &["session"], false),
            ("GET", &["session", "status"], false),
            ("GET", &["session", "_"], false),
            ("PATCH", &["session", "_"], false),
            ("GET", &["session", "_", "message"], false),
            ("POST", &["session", "_", "model"], false),
            ("POST", &["session", "_", "message"], false),
            ("POST", &["session", "_", "prompt"], false),
            ("POST", &["session", "_", "abort"], false),
            ("GET", &["session", "_", "_"], true),
            ("GET", &["permission"], false),
            ("POST", &["permission", "_"], false),
            ("POST", &["permission", "_", "reply"], false),
        ];

        let got: Vec<String> = ROUTES.iter().map(describe_route).collect();
        let want_str: Vec<String> = want
            .iter()
            .map(|(m, p, multi)| {
                format!(
                    "{m} /{}",
                    p.iter()
                        .enumerate()
                        .map(|(i, s)| {
                            if i == p.len() - 1 && *multi {
                                "todo|diff|children"
                            } else {
                                s
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("/")
                )
            })
            .collect();

        assert_eq!(
            got.len(),
            want_str.len(),
            "ROUTES 条数与转录表不符（条数变化即行为变更）: {got:?}"
        );
        for (i, (g, w)) in got.iter().zip(&want_str).enumerate() {
            assert_eq!(g, w, "第 {i} 条路由不符");
        }
        for (r, (_, _, multi)) in ROUTES.iter().zip(&want) {
            assert_eq!(r.multi, *multi, "{} 的 multi 标记不符", describe_route(r));
        }
    }

    /// 字面量段优先于通配段：`GET /session/status` 必须命中
    /// `["session","status"]`（会话计数），不能命中 `["session","_"]`
    /// （那会回单个会话壳，`sid` 变成字符串 `"status"`）。
    #[test]
    fn literal_segment_wins_over_wildcard() {
        let hit = match_route("GET", &["session", "status"]);
        assert!(hit.is_some(), "/session/status 必须命中一条路由");
        assert_eq!(
            ROUTES[hit.unwrap()].pattern,
            ["session", "status"],
            "必须命中字面量条目，而不是通配条目"
        );

        // 通配条目仍然存在，且只在没有字面量条目竞争时命中。
        let wild = match_route("GET", &["session", "ses_1"]);
        assert!(wild.is_some());
        assert_eq!(ROUTES[wild.unwrap()].pattern, ["session", "_"]);
    }

    /// 同上，从 `handle_rest` 端到端看：`/session/status` 回会话计数映射
    /// `{sid: {"type":"idle"}}`，不是某个不存在会话的壳。
    #[tokio::test]
    async fn session_status_route_returns_counts_not_session_shell() {
        let c = core(cfg(None, "openai"));
        handle_rest(
            &c,
            "POST",
            "/session",
            &json!({}),
            &json!({"id": "ses_lit"}),
        )
        .await;

        let (st, b) = handle_rest(&c, "GET", "/session/status", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        // 会话计数形状：key 是 sid，值是 {"type": "idle"}。
        assert_eq!(b["ses_lit"]["type"], "idle");
        assert!(b.get("id").is_none(), "不得是单个会话壳");
        assert!(b.get("model").is_none(), "不得是单个会话壳");

        // 通配条目仍服务真实 sid。
        let (st, b2) = handle_rest(&c, "GET", "/session/ses_lit", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b2["id"], "ses_lit");
    }

    /// REST 形状红线（CLAUDE.md 钉死）：`Contract::MustBeValidV1` 的条目集合
    /// **恰好**是这四条 —— TUI bootstrap 用 `throwOnError` 调它们，任一非 2xx
    /// 直接致命退出。其余全部条目必须是 `Contract::Free`。
    ///
    /// 注意 `/experimental/*` 不在此列（TUI 侧有 catch，404/缺省均可）。
    #[test]
    fn contract_redline_set_is_exactly_four() {
        let expected: Vec<(&str, &[&str])> = vec![
            ("GET", &["config", "providers"]),
            ("GET", &["provider"]),
            ("GET", &["agent"]),
            ("GET", &["config"]),
        ];

        let marked: Vec<(&str, &[&str])> = ROUTES
            .iter()
            .filter(|r| r.contract == Contract::MustBeValidV1)
            .map(|r| (r.method, r.pattern))
            .collect();

        assert_eq!(
            marked, expected,
            "红线名单必须是且仅是这四条，多一条少一条都要改 CLAUDE.md"
        );
        // 其余条目一律 Free（上面已钉死 MustBeValidV1 的集合，这条确保没有
        // 第三种契约值悄悄混进来）。
        assert_eq!(
            ROUTES
                .iter()
                .filter(|r| r.contract == Contract::Free)
                .count(),
            ROUTES.len() - expected.len(),
            "除四条红线外必须全部是 Contract::Free"
        );
    }

    /// 红线不只是表上的标记：**未配置模型**（`model: None`）时四条红线仍必须
    /// 回 200 且 body 是合法 v1 形状。缺配置只是还没配置，不是错误 —— 回 404
    /// 会让 TUI bootstrap 致命退出。
    ///
    /// 回归保护：现有 handler 恰好已经正确，本条把它变成显式断言，未来有人
    /// 改成 404 时会红。
    #[tokio::test]
    async fn redline_routes_are_200_when_model_unconfigured() {
        let c = core(cfg_with_home(tmp_home("redline"), None, "t32"));
        let q = json!({});

        // GET /config/providers —— {providers: [...], default: {...}}
        let (st, b) = handle_rest(&c, "GET", "/config/providers", &q, &json!({})).await;
        assert_eq!(st, 200, "/config/providers 缺模型时必须 200");
        assert!(
            b["providers"].is_array(),
            "providers 必须是数组，不能是 null"
        );
        assert!(
            !b["providers"].as_array().unwrap().is_empty(),
            "虚拟 t32 至少一条"
        );
        assert!(b["default"].is_object(), "default 必须是对象");

        // GET /provider —— {all: [...], default: {...}, connected: [...]}
        let (st, b) = handle_rest(&c, "GET", "/provider", &q, &json!({})).await;
        assert_eq!(st, 200, "/provider 缺模型时必须 200");
        assert!(b["all"].is_array(), "all 必须是数组，不能是 null");
        assert!(b["default"].is_object(), "default 必须是对象");
        assert!(b["connected"].is_array(), "connected 必须是数组");

        // GET /agent —— v1 agent 数组
        let (st, b) = handle_rest(&c, "GET", "/agent", &q, &json!({})).await;
        assert_eq!(st, 200, "/agent 缺模型时必须 200");
        assert!(b.is_array(), "agent 必须是数组，不能是对象");
        assert!(!b.as_array().unwrap().is_empty());
        for a in b.as_array().unwrap() {
            assert!(a["name"].is_string(), "agent 必须有 name");
            assert!(a["model"]["providerID"].is_string(), "agent 必须有 model");
        }

        // GET /config —— 配置壳
        let (st, b) = handle_rest(&c, "GET", "/config", &q, &json!({})).await;
        assert_eq!(st, 200, "/config 缺模型时必须 200");
        assert!(b["theme"].is_string(), "config 必须有 theme");
        assert!(b["model"].is_string(), "config 必须有 model");
        assert!(b["agent"].is_object(), "config 必须有 agent 对象");

        // 反向对照：非红线路由缺配置时同样 200，但它们不受红线约束，
        // 这里只断言红线四条不因缺配置退化成 404。
        let (st, _) = handle_rest(&c, "GET", "/nope/xyz", &q, &json!({})).await;
        assert_eq!(st, 404, "未实现路由仍是 404");
    }

    /// 未命中路由的 404 文本逐字节冻结，且**方法大小写混合**输入也回大写
    /// `GET`（`method.to_ascii_uppercase()` 预处理保持不变）。
    #[tokio::test]
    async fn unknown_route_404_text_is_frozen_and_method_is_uppercased() {
        let c = core(cfg(None, "openai"));
        let q = json!({});

        let (st, b) = handle_rest(&c, "GET", "/nope/xyz", &q, &json!({})).await;
        assert_eq!(st, 404);
        assert_eq!(b, json!({"error": "no route: GET /nope/xyz"}));

        // 小写方法输入 → 404 文本里是大写 GET。
        let (st, b) = handle_rest(&c, "get", "/nope/xyz", &q, &json!({})).await;
        assert_eq!(st, 404);
        assert_eq!(b, json!({"error": "no route: GET /nope/xyz"}));

        // 混合大小写同样归一。
        let (st, b) = handle_rest(&c, "PoSt", "/nope", &q, &json!({})).await;
        assert_eq!(st, 404);
        assert_eq!(b, json!({"error": "no route: POST /nope"}));

        // 方法对了但路径不存在：仍 404，不是 200 空对象（FR-7.3 红线）。
        let (st, b) = handle_rest(&c, "GET", "/session/nope/deeply/unknown", &q, &json!({})).await;
        assert_eq!(st, 404);
        assert_eq!(
            b,
            json!({"error": "no route: GET /session/nope/deeply/unknown"})
        );
    }

    /// `match_route` 必须与 `handle_rest` 的实际分派一致：表说命中，`handle_rest`
    /// 就不能回 404；表说未命中，`handle_rest` 就必须回 404。这条把元数据表
    /// 钉成分派的事实来源 —— 否则表会悄悄漂移，Task 2 拆文件时就分家了。
    #[tokio::test]
    async fn match_route_agrees_with_handle_rest() {
        let c = core(cfg(None, "openai"));
        let q = json!({});

        // 每条路由各取一个代表性路径（字面量段用字面量，通配段用具体值）。
        let probes: &[(&str, &str)] = &[
            ("GET", "/path"),
            ("GET", "/project/current"),
            ("GET", "/config/providers"),
            ("GET", "/provider"),
            ("GET", "/provider/auth"),
            ("GET", "/model/default"),
            ("GET", "/model"),
            ("GET", "/experimental/capabilities"),
            ("GET", "/experimental/console"),
            ("GET", "/agent"),
            ("GET", "/config"),
            ("GET", "/mcp"),
            ("PUT", "/auth/prov"),
            ("DELETE", "/auth/prov"),
            ("PUT", "/provider/prov/models/m"),
            ("GET", "/session"),
            ("POST", "/session"),
            ("GET", "/session/status"),
            ("GET", "/session/ses_1"),
            ("PATCH", "/session/ses_1"),
            ("GET", "/session/ses_1/message"),
            ("POST", "/session/ses_1/model"),
            ("POST", "/session/ses_1/message"),
            ("POST", "/session/ses_1/prompt"),
            ("POST", "/session/ses_1/abort"),
            ("GET", "/session/ses_1/todo"),
            ("GET", "/session/ses_1/diff"),
            ("GET", "/session/ses_1/children"),
            ("GET", "/permission"),
            ("POST", "/permission/per_1"),
            ("POST", "/permission/per_1/reply"),
            // 未命中探针
            ("GET", "/nope"),
            ("PUT", "/session"),
            ("GET", "/session/ses_1/nope"),
            ("GET", "/config/providers/extra"),
            ("GET", ""),
            ("GET", "/session/status/extra"),
        ];

        for (method, path) in probes {
            let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
            let hit = match_route(method, &segs);
            let (st, b) = handle_rest(&c, method, path, &q, &json!({})).await;
            // 只看「未命中路由」这一种 404：handler 自己的领域 404（如
            // `PUT /provider/<未知>/models/<m>` 回 provider not found）不算。
            let no_route = b
                .get("error")
                .and_then(Value::as_str)
                .is_some_and(|e| e.starts_with("no route: "));
            if hit.is_some() {
                assert!(
                    !no_route,
                    "{method} {path} 在路由表里命中第 {} 条，handle_rest 却回 no-route 404",
                    hit.unwrap()
                );
            } else {
                assert!(
                    no_route && st == 404,
                    "{method} {path} 在路由表里未命中，handle_rest 必须回 no-route 404，实得 ({st}, {b})"
                );
            }
        }
    }
}
