//! Provider / model 写入路径：`PUT /auth/{pid}`、`DELETE /auth/{pid}`、
//! `PUT /provider/{pid}/models/{mid}`，以及「会话选模型 → 落盘为全局默认」
//! （Backend Modularization Task 4：从 `providers.rs` 搬出，逻辑逐字不变）。
//!
//! 读侧（v1 形状组装）留在 `providers.rs`；本模块只负责**改** `config.json`
//! 并刷新 `Core.settings`。三个共享小工具（`non_empty_str` / `percent_decode`
//! / `valid_provider_id`）在 `providers` 里是私有的，这里经 `super::` 取用。

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};

use crate::config_json::{self, load_config_json};
use crate::direct::shape::PROVIDER_ID;

use super::{
    Core, SettingsView,
    providers::{non_empty_str, percent_decode, valid_provider_id},
};

pub fn default_model_if_unconfigured(core: &Core, pid: &str, mid: &str) {
    let settings = core.settings();
    let configured = crate::config::load(&|k| std::env::var(k).ok(), &settings.cwd, &settings.home)
        .map(|c| c.model_configured())
        .unwrap_or_else(|_| settings.model_configured());
    if configured {
        return;
    }
    match config_json::set_default_model(&settings.home, pid, mid) {
        Ok(true) => core.reload_settings(),
        Ok(false) => {}
        Err(e) => eprintln!("[direct] 写默认模型失败: {e}"),
    }
}

/// 会话选择的真实模型若尚未配置全局默认，落盘为默认。
///
/// F14：provider 必须真实存在才落盘 —— 与兄弟写路径（`provider_model_add` /
/// `auth_set` / `auth_remove`）同一道门。改前不查：`{"providerID":"../evil",
/// "modelID":"x"}` 会把 `"model": "../evil/x"` 写进 `config.json` 当**全局**
/// 默认（config 损坏 + 静默错模型，**不是**路径穿越 —— `provider_id` 只进
/// config-map key 与 LLM 请求字段，从不进 `Path::join`）。`model_settings_from_config`
/// 按 `/` 切出 provider `..`，`providers.get("..")` 是 None，baseURL/apiKey
/// 落回 env 缺省而 `model_configured()` 为真 —— 后端为一个不存在的模型建好
/// 客户端，损坏的默认活过每次重启并被 `GET /config` 回显。
pub fn persist_default_if_unconfigured(core: &Core, model: &Value) {
    let pid = model
        .get("providerID")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mid = model.get("modelID").and_then(Value::as_str).unwrap_or("");
    if pid.is_empty() || mid.is_empty() || pid == PROVIDER_ID {
        return;
    }
    if !valid_provider_id(pid) || !provider_configured(core, pid) {
        eprintln!("[direct] 拒绝落盘默认模型：provider '{pid}' 不存在");
        return;
    }
    default_model_if_unconfigured(core, pid, mid);
}

/// config.json 的 `provider` 段里是否有这个 id（F14 的存在性门）。
fn provider_configured(core: &Core, pid: &str) -> bool {
    let settings = core.settings();
    load_config_json(&settings.home)
        .get("provider")
        .and_then(Value::as_object)
        .is_some_and(|p| p.contains_key(pid))
}

/// `PUT /provider/{pid}/models/{mid}` — `/models` 弹窗 Add model。
pub fn provider_model_add(core: &Core, pid_raw: &str, mid_raw: &str, body: &Value) -> (u16, Value) {
    let pid = percent_decode(pid_raw);
    let mid = percent_decode(mid_raw);
    if pid == PROVIDER_ID {
        return (
            400,
            json!({ "error": "virtual provider t32 takes no models" }),
        );
    }
    if !valid_provider_id(&pid) {
        return (
            400,
            json!({ "error": format!("invalid provider id: '{pid}'") }),
        );
    }
    if mid.trim().is_empty() || mid.chars().count() > 200 {
        return (400, json!({ "error": "invalid model id" }));
    }
    let body_obj = body.as_object();
    let name_val = body_obj.and_then(|b| b.get("name"));
    let display = match name_val {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(_) => {
            return (
                400,
                json!({ "error": "name must be a non-empty string or omitted" }),
            );
        }
    };
    let settings = core.settings();
    let cfg = load_config_json(&settings.home);
    let entry = cfg
        .get("provider")
        .and_then(Value::as_object)
        .and_then(|p| p.get(&pid))
        .and_then(Value::as_object);
    let Some(entry) = entry else {
        return (
            404,
            json!({
                "error": format!("provider '{pid}' not found (connect it and set baseURL first)")
            }),
        );
    };
    let base = entry
        .get("options")
        .and_then(Value::as_object)
        .and_then(|o| non_empty_str(o.get("baseURL")));
    if base.is_none() {
        return (
            400,
            json!({
                "error": format!("provider '{pid}' has no baseURL (set it in /connect custom flow)")
            }),
        );
    }
    let mut models = BTreeMap::new();
    let entry_val = match &display {
        Some(name) => json!({ "name": name }),
        None => json!({}),
    };
    models.insert(mid.clone(), entry_val);
    match config_json::save_provider_models(&settings.home, &pid, &models) {
        Ok(_) => {
            default_model_if_unconfigured(core, &pid, &mid);
            core.reload_settings();
            (
                200,
                json!({ "providerID": pid, "modelID": mid, "name": display }),
            )
        }
        Err(e) => (500, json!({ "error": e.to_string() })),
    }
}

/// `PUT /auth/{pid}` — `/connect` 保存 API key + 可选 baseURL，并做模型发现。
pub async fn auth_set(core: &std::sync::Arc<Core>, pid_raw: &str, body: &Value) -> (u16, Value) {
    let pid = percent_decode(pid_raw);
    if pid == PROVIDER_ID {
        return (
            400,
            json!({ "error": "virtual provider t32 takes no api key" }),
        );
    }
    if !valid_provider_id(&pid) {
        return (
            400,
            json!({ "error": format!("invalid provider id: '{pid}'") }),
        );
    }
    let body_obj = body.as_object();
    let key = body_obj.and_then(|b| b.get("key"));
    let btype_ok = match body_obj.and_then(|b| b.get("type")) {
        None => true,
        Some(Value::String(s)) => s == "api",
        Some(_) => false,
    };
    let key = match (btype_ok, key) {
        (true, Some(Value::String(s))) if !s.is_empty() => s.clone(),
        _ => {
            return (
                400,
                json!({ "error": "expected {type: 'api', key: <non-empty str>}" }),
            );
        }
    };
    let base_url = body_obj
        .and_then(|b| b.get("metadata"))
        .and_then(Value::as_object)
        .and_then(|m| m.get("baseURL"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let settings = core.settings();
    if let Err(e) =
        config_json::save_provider_api_key(&settings.home, &pid, &key, base_url.as_deref())
    {
        return (500, json!({ "error": e.to_string() }));
    }
    core.reload_settings();
    // 用刚落盘内容判定是否需要发现
    let cfg = load_config_json(&settings.home);
    let entry = cfg
        .get("provider")
        .and_then(Value::as_object)
        .and_then(|p| p.get(&pid))
        .and_then(Value::as_object);
    if let Some(entry) = entry {
        let base = entry
            .get("options")
            .and_then(Value::as_object)
            .and_then(|o| non_empty_str(o.get("baseURL")))
            .map(ToOwned::to_owned);
        let models_nonempty = entry
            .get("models")
            .and_then(Value::as_object)
            .is_some_and(|m| !m.is_empty());
        if models_nonempty {
            if let Some(first) = entry
                .get("models")
                .and_then(Value::as_object)
                .and_then(|m| m.keys().next())
                .cloned()
            {
                default_model_if_unconfigured(core, &pid, &first);
            }
        } else if let Some(base) = base {
            discover_before_reply(core.clone(), pid.clone(), base, key.clone()).await;
            core.reload_settings();
        }
    }
    (200, json!(true))
}

async fn discover_provider_models(base_url: &str, api_key: &str) -> Vec<String> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(4))
        .build()
    else {
        return Vec::new();
    };
    let mut req = client.get(&url);
    if !api_key.is_empty() && api_key != "none" {
        req = req.header("Authorization", format!("Bearer {api_key}"));
    }
    let Ok(resp) = req.send().await else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(text) = resp.text().await else {
        return Vec::new();
    };
    let Ok(json) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let Some(data) = json.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    data.iter()
        .filter_map(|item| item.as_object())
        .filter_map(|o| o.get("id").and_then(Value::as_str))
        .filter(|id| !id.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn store_discovered_models(core: &Core, pid: &str, base: &str, ids: &[String]) {
    let home = core.settings().home;
    let mut models = BTreeMap::new();
    for id in ids {
        models.insert(id.clone(), json!({ "name": id }));
    }
    match config_json::save_provider_models(&home, pid, &models) {
        Ok(_) => {
            eprintln!(
                "[direct] {pid}: 自动发现 {} 个模型 ({}/models)",
                ids.len(),
                base.trim_end_matches('/')
            );
            if let Some(first) = ids.first() {
                default_model_if_unconfigured(core, pid, first);
            }
            core.reload_settings();
        }
        Err(e) => eprintln!("[direct] {pid}: 保存自动发现模型失败: {e}"),
    }
}

/// `PUT /auth/{pid}` 的模型发现：应答前最多等 1.5 s，但 `{baseURL}/models`
/// 的请求超时是 4 s —— 这个**不对齐**是 F10 点名的竞态窗口。
///
/// 慢端点下应答在 1.5 s 就发出去了，detached 任务还能再活 2.5 s 才写盘；那
/// 2.5 s 里 TUI 可能已经发起第二个 `PUT`（`dialog-provider.tsx`：`auth.set` →
/// `instance.dispose()` → `sync.bootstrap()`）。改前第二个写者的改动会被迟到
/// 的那份**旧快照整段回退**。
///
/// **裁决（2026-12-29，F10）**：不取消、不延长等待，而是让迟到的写**非破坏性**：
/// - 写盘本身已在 `config_json` 的进程内互斥下串行，且每次写都重读最新文件
///   （load-modify-write 全程持锁）—— 迟到的写看到的就是最新内容，不再回退别人。
/// - `save_provider_models` 是**键级合并**（不是整体替换 `models` 段），所以
///   两次发现即使重叠，也只是把同一批模型 id 再合并一遍。
/// - 1.5 s 这条上限**保持不变**：它是「不可达端点不卡 connect」的产品决策，
///   加长会把 `/connect` 的响应时间绑到端点的超时上。
///
/// 也就是说：窗口还在（这是刻意的），但窗口里的写不再是破坏性的。
async fn discover_before_reply(core: std::sync::Arc<Core>, pid: String, base: String, key: String) {
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let task_core = core.clone();
    let task_pid = pid.clone();
    let task_base = base.clone();
    tokio::spawn(async move {
        let ids = discover_provider_models(&task_base, &key).await;
        if !ids.is_empty() {
            store_discovered_models(&task_core, &task_pid, &task_base, &ids);
        }
        let _ = tx.send(());
    });
    // 应答前最多等 1.5s：快端点落盘后再回，不可达端点不卡 connect。
    let _ = tokio::time::timeout(Duration::from_millis(1500), rx).await;
    let _ = core;
}

/// `DELETE /auth/{pid}` — 摘除 apiKey。
pub fn auth_remove(core: &Core, pid_raw: &str) -> (u16, Value) {
    let pid = percent_decode(pid_raw);
    if pid == PROVIDER_ID || !valid_provider_id(&pid) {
        return (
            400,
            json!({ "error": format!("invalid provider id: '{pid}'") }),
        );
    }
    let settings = core.settings();
    match config_json::remove_provider_api_key(&settings.home, &pid) {
        Ok(removed) => {
            if removed {
                core.reload_settings();
            }
            (200, json!(removed))
        }
        Err(e) => (500, json!({ "error": e.to_string() })),
    }
}

#[cfg(test)]
mod tests_f14;
