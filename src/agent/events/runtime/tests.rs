//! `runtime` 的测试（Backend Modularization Task 4：从 `agent/events.rs` 的
//! `mod tests` 搬出，断言逐字不变）。
//!
//! 钉的是「会话选真实 provider 时按 config.json 的 baseURL/apiKey 构建有效模型，
//! 否则回落全局设置」与「模型切换 / key 变化时 runtime 重建」。

use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::direct::rest::SessionStore;
use tokio_util::sync::CancellationToken;

// ---- 有效模型解析与 runtime 重建 ----

fn core_with_config(tag: &str, config: &Value) -> (Arc<Core>, std::path::PathBuf) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let home =
        std::env::temp_dir().join(format!("t32-events-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(home.join(".trace32-agent")).unwrap();
    std::fs::write(
        home.join(".trace32-agent").join("config.json"),
        serde_json::to_string_pretty(config).unwrap(),
    )
    .unwrap();
    // 空 MCP 配置：装配路径要真解析 `mcpServers.json`，缺文件会红在
    // 「MCP 配置加载失败」而不是被测的取消语义上。
    std::fs::write(home.join("mcpServers.json"), "{}").unwrap();
    let cfg = crate::config::load(&|_| None, &home, &home).unwrap();
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    (Arc::new(Core::new(cfg, tx)), home)
}

fn set_session_model(core: &Core, sid: &str, model: Value) {
    core.session_insert(sid, &json!({"id": sid, "model": model}));
}

fn config_with_providers() -> Value {
    json!({
        "model": "g/x",
        "mcp": {},
        "provider": {
            "g": {"options": {"baseURL": "http://g/v1", "apiKey": "gk"}},
            "p": {
                "options": {"baseURL": " http://p/v1 ", "apiKey": " pk "},
                "models": {"m": {}}
            },
            "nokey": {"options": {"baseURL": "http://nk/v1"}},
            "nobase": {"options": {"apiKey": "nb"}}
        }
    })
}

#[test]
fn resolve_effective_model_prefers_session_provider_and_falls_back() {
    let (core, _home) = core_with_config("effective", &config_with_providers());
    let settings = core.settings();

    let eff = resolve_effective_model(&core, "missing", &settings);
    assert_eq!(eff.label, "x");
    assert_eq!(eff.model, "x");
    assert_eq!(eff.base_url, "http://g/v1");
    assert_eq!(eff.api_key, "gk");

    set_session_model(
        &core,
        "sess-p",
        json!({"providerID": " p ", "modelID": " m "}),
    );
    let eff = resolve_effective_model(&core, "sess-p", &settings);
    assert_eq!(eff.label, "p/m");
    assert_eq!(eff.model, "m");
    assert_eq!(eff.base_url, "http://p/v1");
    assert_eq!(eff.api_key, "pk");

    set_session_model(
        &core,
        "sess-nokey",
        json!({"providerID": "nokey", "modelID": "m"}),
    );
    let eff = resolve_effective_model(&core, "sess-nokey", &settings);
    assert_eq!(eff.api_key, "none");
    assert_eq!(eff.base_url, "http://nk/v1");

    for (sid, model) in [
        ("s-nobase", json!({"providerID": "nobase", "modelID": "m"})),
        ("s-missing", json!({"providerID": "absent", "modelID": "m"})),
        ("s-t32", json!({"providerID": "t32", "modelID": "trace32"})),
        ("s-nomid", json!({"providerID": "p", "modelID": ""})),
        ("s-badtypes", json!({"providerID": 5, "modelID": "m"})),
    ] {
        set_session_model(&core, sid, model);
        let eff = resolve_effective_model(&core, sid, &settings);
        assert_eq!(eff.model, "x", "{sid}");
        assert_eq!(eff.base_url, "http://g/v1", "{sid}");
        assert_eq!(eff.api_key, "gk", "{sid}");
    }
}

#[tokio::test]
async fn ensure_runtime_rebuilds_on_model_switch_and_key_change() {
    let (core, home) = core_with_config("runtime-rebuild", &config_with_providers());
    set_session_model(&core, "s1", json!({"providerID": "g", "modelID": "x"}));
    let r1 = ensure_runtime(&core, "s1").await.unwrap();
    assert_eq!(
        r1.model_key,
        crate::agent::model_key("x", "http://g/v1", "gk")
    );
    let r1_again = ensure_runtime(&core, "s1").await.unwrap();
    assert!(Arc::ptr_eq(&r1, &r1_again), "模型未变应复用缓存 runtime");

    set_session_model(&core, "s1", json!({"providerID": "p", "modelID": "m"}));
    let r2 = ensure_runtime(&core, "s1").await.unwrap();
    assert_ne!(r2.model_key, r1.model_key);
    assert_eq!(
        r2.model_key,
        crate::agent::model_key("m", "http://p/v1", "pk")
    );
    assert!(!Arc::ptr_eq(&r2, &r1));

    let mut cfg = crate::config_json::load_config_json(&home);
    cfg.get_mut("provider").unwrap()["p"]["options"]["apiKey"] = json!("pk2");
    crate::config_json::write_config_json(&home, &cfg).unwrap();
    let r3 = ensure_runtime(&core, "s1").await.unwrap();
    assert_eq!(
        r3.model_key,
        crate::agent::model_key("m", "http://p/v1", "pk2")
    );
    assert!(!Arc::ptr_eq(&r3, &r2));

    set_session_model(
        &core,
        "s1",
        json!({"providerID": "t32", "modelID": "trace32"}),
    );
    let r4 = ensure_runtime(&core, "s1").await.unwrap();
    assert_eq!(
        r4.model_key,
        crate::agent::model_key("x", "http://g/v1", "gk")
    );
}

// ---- F2：缓存命中的回合必须拿到「每轮都有效」的取消语义 ----

/// 缓存命中的回合不得携带**建 runtime 那一轮**的令牌。
///
/// adk 在 `Runner::build` 时把 `RunnerConfig::cancellation_token` 快照下来，而
/// `ensure_runtime` 的 `AgentSlot::Hit` 分支在 `assemble` 之前就返回 —— 若把
/// 在飞回合的令牌直接交给 adk（改前 `running_token(sid).unwrap_or_default()`），
/// 第二轮起 runtime 里是**第一轮**的令牌：第二轮的 `running_insert` 新令牌没人
/// 交给 adk，Esc 取消的是 adk 再也看不到的令牌，MCP 调用照跑到底。
///
/// 装配路径会起 OpenAI 客户端与 MCP 工具集，单元测试里不复现整条链路（端到端
/// 的取消语义由 `tests/e2e_m3.rs::cancel_during_cached_turn_stops_run` 用真实
/// 桩钉住）。这里钉的是最接近的可达成不变量，三条：
///
/// 1. **根令牌按会话存活且从不被取消**：`agent_root_token` 两次返回同一个；
///    在飞回合令牌取消不影响它 —— 否则下一轮派生的 child 一出生就是死的。
/// 2. **缓存命中返回同一个 `Arc`**：根令牌方案的前提是 runtime 不重建
///    （重建 = 每轮重开 MCP 连接，正是缓存要避开的）。
/// 3. **abort 语义**：取消在飞回合令牌即 abort；根令牌不受影响（它是
///    `Runner::interrupt` 的父级，adk 每轮派生 child 去取消）。
#[tokio::test]
async fn cached_turn_cancel_semantics_use_session_root_token() {
    let config = json!({
        "model": "g/x",
        "provider": { "g": { "options": { "baseURL": "http://g/v1", "apiKey": "gk" },
                              "models": { "x": { "name": "X" } } } }
    });
    let (core, _home) = core_with_config("f2", &config);
    let sid = "s-f2";

    // 1. 根令牌按会话存活：同一个令牌、从不被取消 —— 它是每轮 run 派生
    //    child 的父级，取消一次就毒死了之后所有轮。
    //    `CancellationToken` 没有 PartialEq/指针比较，身份只能间接验证：
    //    从第一次拿到的令牌派生哨兵，若第二次拿到的是**另一个**令牌，
    //    取消哨兵不会影响它 —— 哨兵取消而「第二次拿到的」未取消，就证明
    //    两次是同一个。
    let root_a = core.agent_root_token(sid);
    let sentinel = root_a.child_token();
    assert!(!sentinel.is_cancelled());
    let turn1 = CancellationToken::new();
    core.running_insert(sid, turn1.clone());
    core.running_cancel(sid).expect("abort 必须有在飞回合");
    assert!(turn1.is_cancelled(), "abort 取消的是在飞回合令牌");
    let root_after = core.agent_root_token(sid);
    assert!(
        !root_after.is_cancelled(),
        "根令牌不得被回合取消波及：它是后续每轮 child 的父级，\
         取消一次就毒死了之后所有轮"
    );
    // 哨兵取消根 → 同一令牌的第二次取用也能看到取消。
    root_a.cancel(); // 只发生在测试里；生产路径从不取消根令牌
    assert!(
        sentinel.is_cancelled() && root_after.is_cancelled(),
        "agent_root_token 两次必须返回同一个令牌（哨兵随根取消）"
    );
    core.running_remove(sid);

    // 2. 装配一次；第二轮命中缓存，拿到同一个 Arc（不重建）。
    let rt1 = ensure_runtime(&core, sid).await.expect("装配必须成功");
    let rt2 = ensure_runtime(&core, sid).await.expect("缓存命中不得失败");
    assert!(
        Arc::ptr_eq(&rt1, &rt2),
        "缓存命中必须返回同一个 Arc —— 重建会每轮重开 MCP 连接"
    );
}
