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
    pub settings: crate::config::Config,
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
            settings,
            sessions: Mutex::new(BTreeMap::new()),
            messages: Mutex::new(BTreeMap::new()),
            parts: Mutex::new(BTreeMap::new()),
            agents: Mutex::new(BTreeMap::new()),
            running: Mutex::new(BTreeMap::new()),
            tx,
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

/// Route a REST request. Returns `(status, body)`.
pub async fn handle_rest(
    core: &Arc<Core>,
    method: &str,
    path: &str,
    _query: &Value,
    body: &Value,
) -> (u16, Value) {
    let method = method.to_ascii_uppercase();
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match (method.as_str(), segs.as_slice()) {
        ("GET", ["path"]) => misc::path_info(),
        ("GET", ["project", "current"]) => misc::project_current(),
        ("GET", ["config", "providers"]) => providers::config_providers(core),
        ("GET", ["provider"]) => providers::provider_root(core),
        ("GET", ["model", "default"]) => providers::model_default(core),
        ("GET", ["model"]) => providers::model_list(core),
        ("GET", ["experimental", "capabilities"]) => misc::capabilities(),
        ("GET", ["experimental", "console"]) => misc::experimental_console(),
        ("GET", ["agent"]) => providers::agent_list(),
        ("GET", ["config"]) => misc::config_root(),
        ("GET", ["mcp"]) => misc::mcp_list(),
        ("GET", ["session"]) => sessions::session_list(core),
        ("POST", ["session"]) => sessions::session_create(core, body),
        ("GET", ["session", "status"]) => sessions::session_status(core),
        ("GET", ["session", sid]) => sessions::session_get(core, sid),
        ("PATCH", ["session", sid]) => sessions::session_update(core, sid, body),
        ("GET", ["session", sid, "message"]) => sessions::session_messages(core, sid),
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

    use crate::config::Config;
    use crate::safety::SafetyProfile;
    use crate::safety::regions::ProtectedRegions;

    /// Minimal config with only the model/provider-related fields varying.
    fn cfg(model: Option<&str>, provider: &str) -> Config {
        Config {
            profile: SafetyProfile::Readonly,
            regions: ProtectedRegions::defaults(),
            host: "localhost".into(),
            port: 20000,
            protocol: "TCP".into(),
            t32sys: std::path::PathBuf::from("/tmp/t32"),
            hints: None,
            log_dir: None,
            model: model.map(str::to_string),
            model_provider: provider.into(),
            openai_base_url: "http://localhost:8000/v1".into(),
            openai_api_key: "local".into(),
            servers: std::path::PathBuf::from("/tmp/mcpServers.json"),
        }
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
        let c = core(cfg(Some("Qwen3.5-4B-MLX-4bit"), "openai"));
        let q = json!({});
        let (st, b) = handle_rest(&c, "GET", "/config/providers", &q, &json!({})).await;
        assert_eq!(st, 200);
        // SDK 类型钉死: models 是 {modelID: Model} 对象、default 是 {providerID: modelID} 映射
        let p = &b["providers"][0];
        assert_eq!(p["id"], "openai");
        assert!(p["models"].get("Qwen3.5-4B-MLX-4bit").is_some());
        assert_eq!(
            p["models"]["Qwen3.5-4B-MLX-4bit"]["api"]["url"],
            "http://localhost:8000/v1"
        );
        assert_eq!(b["default"]["openai"], "Qwen3.5-4B-MLX-4bit");
        let (st, b2) = handle_rest(&c, "GET", "/provider", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b2["default"]["openai"], "Qwen3.5-4B-MLX-4bit");
        let (st, b3) = handle_rest(&c, "GET", "/model", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b3["data"][0]["id"], "Qwen3.5-4B-MLX-4bit");
    }

    #[tokio::test]
    async fn providers_route_empty_when_no_model() {
        let c = core(cfg(None, "openai"));
        let q = json!({});
        let (st, b) = handle_rest(&c, "GET", "/config/providers", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b["providers"].as_array().unwrap().len(), 0); // 空数组存活
        assert!(b["default"].is_object());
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

    /// 未配置模型：不落任何消息，弹 /connect 引导后立即 idle（对齐参考
    /// `_reject_no_model` —— 未配置只是还没配置，不是错误）。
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
}
