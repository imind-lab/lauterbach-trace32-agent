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
}
