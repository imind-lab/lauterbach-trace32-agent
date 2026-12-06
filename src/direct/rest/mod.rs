//! REST dispatch and v1 shape (FR-7, IF-4, IF-9).
//!
//! Handlers take `(core, params, query, body)` but dispatch is segment-based (no
//! regex): the path is split on `/`, empty segments dropped, then matched against
//! a static arm table. Unmatched routes return `404` with an `error` string —
//! never a `200` empty body (FR-7.3).

pub mod misc;
pub mod permission;
pub mod providers;
pub mod sessions;

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::direct::shape;

/// In-memory backend state (M1: no persistence; M3: settings-driven agent).
pub struct Core {
    pub settings: crate::config::Config,
    pub sessions: BTreeMap<String, Value>,
    pub messages: BTreeMap<String, Vec<Value>>,
    /// Events produced while handling a REST request, as v1 legacy frames,
    /// drained by the server frame loop and written as `event` frames.
    pub events: Vec<Value>,
}

impl Core {
    pub fn new(settings: crate::config::Config) -> Self {
        Self {
            settings,
            sessions: BTreeMap::new(),
            messages: BTreeMap::new(),
            events: Vec::new(),
        }
    }

    /// Queue an event frame (v1 `{payload:{id,type,properties}}`).
    pub fn publish(&mut self, etype: &str, data: Value) {
        self.events.push(shape::legacy_frame(etype, data));
    }

    /// Drain queued event frames.
    pub fn take_events(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.events)
    }
}

/// Route a REST request. Returns `(status, body)`.
pub fn handle_rest(
    core: &mut Core,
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
        ("GET", ["permission"]) => permission::permission_list(),
        ("POST", ["permission", _]) => permission::permission_reply(body),
        ("POST", ["permission", _, "reply"]) => permission::permission_reply(body),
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

    #[test]
    fn providers_route_config_driven() {
        let mut c = Core::new(cfg(Some("Qwen3.5-4B-MLX-4bit"), "openai"));
        let q = json!({});
        let (st, b) = handle_rest(&mut c, "GET", "/config/providers", &q, &json!({}));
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
        let (st, b2) = handle_rest(&mut c, "GET", "/provider", &q, &json!({}));
        assert_eq!(st, 200);
        assert_eq!(b2["default"]["openai"], "Qwen3.5-4B-MLX-4bit");
        let (st, b3) = handle_rest(&mut c, "GET", "/model", &q, &json!({}));
        assert_eq!(st, 200);
        assert_eq!(b3["data"][0]["id"], "Qwen3.5-4B-MLX-4bit");
    }

    #[test]
    fn providers_route_empty_when_no_model() {
        let mut c = Core::new(cfg(None, "openai"));
        let q = json!({});
        let (st, b) = handle_rest(&mut c, "GET", "/config/providers", &q, &json!({}));
        assert_eq!(st, 200);
        assert_eq!(b["providers"].as_array().unwrap().len(), 0); // 空数组存活
        assert!(b["default"].is_object());
    }

    #[test]
    fn bootstrap_routes_200_correct_types() {
        let mut c = Core::new(cfg(None, "openai"));
        let q = json!({});
        let (st, b) = handle_rest(&mut c, "GET", "/config/providers", &q, &json!({}));
        assert_eq!(st, 200);
        assert!(b["providers"].is_array(), "providers must be array");
        assert!(b["default"].is_object());

        let (st, b) = handle_rest(&mut c, "GET", "/agent", &q, &json!({}));
        assert_eq!(st, 200);
        assert!(b.is_array(), "agent must be array");

        let (st, b) = handle_rest(&mut c, "GET", "/config", &q, &json!({}));
        assert_eq!(st, 200);
        assert!(b["agent"].is_object());

        let (st, b) = handle_rest(&mut c, "GET", "/provider", &q, &json!({}));
        assert_eq!(st, 200);
        assert!(b["all"].is_array());
        assert!(b["default"].is_object());
        assert!(b["connected"].is_array());
    }

    #[test]
    fn unknown_route_is_404_not_200() {
        let mut c = Core::new(cfg(None, "openai"));
        let (st, b) = handle_rest(&mut c, "GET", "/nope/xyz", &json!({}), &json!({}));
        assert_eq!(st, 404);
        assert!(b["error"].is_string());
    }

    #[test]
    fn session_lifecycle() {
        let mut c = Core::new(cfg(None, "openai"));
        let (st, s) = handle_rest(
            &mut c,
            "POST",
            "/session",
            &json!({}),
            &json!({"id":"ses_a","title":"T"}),
        );
        assert_eq!(st, 200);
        assert_eq!(s["id"], "ses_a");

        let (st, _) = handle_rest(
            &mut c,
            "POST",
            "/session",
            &json!({}),
            &json!({"id":"ses_a"}),
        );
        assert_eq!(st, 400); // duplicate

        let (st, list) = handle_rest(&mut c, "GET", "/session", &json!({}), &json!({}));
        assert_eq!(st, 200);
        assert_eq!(list.as_array().unwrap().len(), 1);

        let (st, _) = handle_rest(
            &mut c,
            "PATCH",
            "/session/ses_a",
            &json!({}),
            &json!({"title":"新名"}),
        );
        assert_eq!(st, 200);

        let (st, _) = handle_rest(
            &mut c,
            "PATCH",
            "/session/missing",
            &json!({}),
            &json!({"title":"x"}),
        );
        assert_eq!(st, 404);

        let (st, _) = handle_rest(
            &mut c,
            "POST",
            "/session/ses_a/prompt",
            &json!({}),
            &json!({"text":"hi"}),
        );
        assert_eq!(st, 200);

        let (st, _) = handle_rest(
            &mut c,
            "POST",
            "/session/ses_a/prompt",
            &json!({}),
            &json!({"text":"  "}),
        );
        assert_eq!(st, 400);
    }

    #[test]
    fn session_message_and_permission_shapes() {
        let mut c = Core::new(cfg(None, "openai"));
        handle_rest(
            &mut c,
            "POST",
            "/session",
            &json!({}),
            &json!({"id":"ses_b"}),
        );
        let (st, reply) = handle_rest(
            &mut c,
            "POST",
            "/session/ses_b/message",
            &json!({}),
            &json!({"parts":[{"type":"text","text":"hello"}]}),
        );
        assert_eq!(st, 200);
        assert_eq!(reply["role"], "user");

        let (st, msgs) = handle_rest(
            &mut c,
            "GET",
            "/session/ses_b/message",
            &json!({}),
            &json!({}),
        );
        assert_eq!(st, 200);
        let arr = msgs.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert!(arr[0]["info"].is_object());
        assert!(arr[0]["parts"].is_array());

        let (st, status) = handle_rest(&mut c, "GET", "/session/status", &json!({}), &json!({}));
        assert_eq!(st, 200);
        assert_eq!(status["ses_b"]["type"], "idle");

        let (st, list) = handle_rest(&mut c, "GET", "/session/ses_b/todo", &json!({}), &json!({}));
        assert_eq!(st, 200);
        assert!(list.is_array());

        let (st, perm) = handle_rest(&mut c, "GET", "/permission", &json!({}), &json!({}));
        assert_eq!(st, 200);
        assert!(perm["data"].is_array());

        let (st, rep) = handle_rest(
            &mut c,
            "POST",
            "/permission/per_1/reply",
            &json!({}),
            &json!({"reply":"always"}),
        );
        assert_eq!(st, 200);
        assert_eq!(rep["reply"], "always");
    }
}
