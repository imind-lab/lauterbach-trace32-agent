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

use crate::direct::shape;

/// Shared in-memory backend state (M1: no persistence; M3: settings-driven
/// agent). `parts` is the M3 part table (Task 7/10 populate it; no disk
/// persistence in M3). `tx` carries every wire frame the pump writes.
pub struct Core {
    pub settings: crate::config::Config,
    pub sessions: Mutex<BTreeMap<String, Value>>,
    pub messages: Mutex<BTreeMap<String, Vec<Value>>>,
    pub parts: Mutex<BTreeMap<String, Vec<Value>>>,
    pub tx: tokio::sync::mpsc::Sender<Value>,
    /// Pending HITL approvals: rid → oneshot the TUI reply lands on (Task 8).
    pub pending_perm: Mutex<HashMap<String, tokio::sync::oneshot::Sender<String>>>,
    /// rid → the `permission.asked` payload (for the reply envelope/list).
    pub pending_perm_meta: Mutex<HashMap<String, Value>>,
    /// Tool names the user "always" approved (session-lifetime memory).
    pub always_allowed: Mutex<BTreeSet<String>>,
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
        ("POST", ["session", sid, "message"]) => sessions::session_prompt(core, sid, body),
        ("POST", ["session", sid, "prompt"]) => sessions::session_prompt(core, sid, body),
        ("POST", ["session", _, "abort"]) => sessions::session_abort(),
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
        let (st, reply) = handle_rest(
            &c,
            "POST",
            "/session/ses_b/message",
            &json!({}),
            &json!({"parts":[{"type":"text","text":"hello"}]}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(reply["role"], "user");

        let (st, msgs) =
            handle_rest(&c, "GET", "/session/ses_b/message", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        let arr = msgs.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert!(arr[0]["info"].is_object());
        assert!(arr[0]["parts"].is_array());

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
}
