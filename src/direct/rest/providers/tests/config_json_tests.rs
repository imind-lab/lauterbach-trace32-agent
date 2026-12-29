//! `config.json` 读写路径的测试（Backend Modularization Task 4：从
//! `rest/mod.rs` 的 `mod tests` 搬入，断言逐字不变）。
//!
//! 钉的是 `~/.trace32-agent/config.json` 的读写语义：键级合并、模型级默认五键
//! （`temperature` / `topP` / `topK` / `reasoning` / `reasoningEffort`）、自动发现
//! `{baseURL}/models`、已配置默认不被后续调用覆盖。

use serde_json::{Value, json};

use crate::direct::rest::handle_rest;
use crate::direct::rest::testkit::{
    cfg, core, loaded_cfg, read_cfg, spawn_models_server, tmp_home, write_cfg,
};

use super::*;

// ---- 统一 config.json：provider / auth / models / session model ----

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
        let (st, b) = handle_rest(&c, "PUT", &format!("/provider/p/models/{mid}"), &q, &body).await;
        assert_eq!(st, 200);
        assert_eq!(b, json!({"providerID": "p", "modelID": mid, "name": null}));
    }
}

// ---------------------------------------------------------- 冻结文本

/// **回归保护（Task 5 Step 1）**：`config.json` 写盘失败 → `rest_reply` body 的
/// `error` 字段逐字节冻结。
///
/// 这条钉的是 `direct/rest/write.rs:168-171`（`save_provider_api_key` 失败 →
/// `(500, {"error": e})`）与 `:298`（`remove_provider_api_key` 同形）——错误串
/// **原样**进 body，不再包一层。Task 5 把 `config_json` 的 `Result<_, String>`
/// 换成 `thiserror` 枚举后，`e` 变成枚举的 `Display`，模板必须逐字节复现旧的
/// `format!` 串（`create {路径}: {原因}` / `write {路径}: {原因}` /
/// `rename {tmp} -> {路径}: {原因}` / `remove {路径}: {原因}`）。
///
/// 失败注入方式：把 `.trace32-agent` 换成**文件**，`create_dir_all` 必失败。
/// OS 原因文本随平台而变，所以逐字节断言到「`create <路径>: `」为止，尾巴用
/// `starts_with` + 非空收尾。
#[tokio::test]
async fn error_text_config_json_write_failure_freezes_rest_error_field() {
    let home = tmp_home("frozen-write-fail");
    // 把 `.trace32-agent` 换成**普通文件**：`write_config_json` 的
    // `create_dir_all(<home>/.trace32-agent)` 必失败（`NotADirectory`）。
    // `tmp_home` 已经建好了这个目录，所以先删再建文件。
    std::fs::remove_dir(home.join(".trace32-agent")).unwrap();
    std::fs::write(home.join(".trace32-agent"), "not a dir").unwrap();
    let c = core(loaded_cfg(&home));
    let q = json!({});

    let (st, b) = handle_rest(&c, "PUT", "/auth/frozen", &q, &json!({"key": "sk-1"})).await;
    assert_eq!(st, 500, "写盘失败必须是 500：{b}");
    let err = b["error"]
        .as_str()
        .unwrap_or_else(|| panic!("error 字段缺失：{b}"));

    // `create <home>/.trace32-agent: <OS 原因>` —— 前缀逐字节，含冒号与空格。
    let want_prefix = format!("create {}/.trace32-agent: ", home.display());
    assert!(
        err.starts_with(&want_prefix),
        "前缀不匹配（期望 `{want_prefix}`）：完整串 = {err:?}"
    );
    // 完整串 = 前缀 + 非空 OS 原因（平台相关，只钉非空）。
    assert!(err.len() > want_prefix.len(), "OS 原因不可为空：{err:?}");

    // 同一失败注入下重试一次：串必须稳定（不是一次性错误）。
    let (st_again, b_again) =
        handle_rest(&c, "PUT", "/auth/frozen", &q, &json!({"key": "sk-2"})).await;
    assert_eq!(st_again, 500);
    assert_eq!(b_again["error"], b["error"], "失败串必须可复现");
}
