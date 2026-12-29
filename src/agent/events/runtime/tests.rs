//! `runtime` 的测试（Backend Modularization Task 4：从 `agent/events.rs` 的
//! `mod tests` 搬出，断言逐字不变）。
//!
//! 钉的是「会话选真实 provider 时按 config.json 的 baseURL/apiKey 构建有效模型，
//! 否则回落全局设置」与「模型切换 / key 变化时 runtime 重建」。

use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::direct::rest::SessionStore;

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
