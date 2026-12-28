//! Provider / model / agent / auth domain (FR-7.2, IF-4).
//!
//! 数据源统一为 `~/.trace32-agent/config.json`：虚拟 provider `t32` 永远在
//! `/config/providers` 首位，真实 provider 来自 `provider.*` 段（有
//! baseURL 且 models 非空才进 v1 列表；有 baseURL 即可进 `/provider`）。
//! `/auth` 与 Add model 等写入流程真实落盘 config.json 并刷新 `Core.settings`。

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use crate::config::Config;
use crate::config_json::load_config_json;
use crate::direct::shape::{AGENT_ID, MODEL_ID, PROVIDER_DISPLAY_NAME, PROVIDER_ID, now_ms};

use super::{Core, SettingsView};

pub(crate) fn non_empty_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty())
}

pub(crate) fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn valid_provider_id(pid: &str) -> bool {
    let mut chars = pid.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn model_capabilities() -> Value {
    json!({
        "temperature": false,
        "reasoning": false,
        "attachment": false,
        "toolcall": true,
        "input": { "text": true, "audio": false, "image": false, "video": false, "pdf": false },
        "output": { "text": true, "audio": false, "image": false, "video": false, "pdf": false },
        "interleaved": false,
    })
}

fn model_cost_v1() -> Value {
    json!({ "input": 0, "output": 0, "cache": { "read": 0, "write": 0 } })
}

/// `model_display_name`: config/env 显式显示名 > 模型 id（已配置时）> 「未配置模型」。
pub fn model_display_name(settings: &Config) -> String {
    if let Some(name) = settings
        .model_display_name
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        return name.to_string();
    }
    if settings.model_configured() {
        return settings
            .model
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "TRACE32".to_string());
    }
    "未配置模型".to_string()
}

/// `provider_display_name`: 配置名 > 已配置模型时缺省 `sudo` > 空串。
pub fn provider_display_name(settings: &Config) -> String {
    if let Some(name) = settings
        .provider_display_name
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        return name.to_string();
    }
    if settings.model_configured() {
        return PROVIDER_DISPLAY_NAME.to_string();
    }
    String::new()
}

/// 默认模型（虚拟 `t32/trace32`）背后指向的真实 `{providerID, modelID}`；
/// 仅当目标真实 provider 可用（有 baseURL 且在 `models` 中）才返回。
pub fn default_real_model(cfg: &Map<String, Value>, settings: &Config) -> Option<(String, String)> {
    let mut pid = settings.model_provider.trim().to_string();
    let mut mid = settings.model.as_deref().unwrap_or("").trim().to_string();
    if pid.is_empty()
        && let Some((p, m)) = mid.split_once('/')
    {
        pid = p.trim().to_string();
        mid = m.trim().to_string();
    }
    if pid.is_empty() || mid.is_empty() || pid == PROVIDER_ID {
        return None;
    }
    let providers = real_providers_v1(cfg);
    for p in providers {
        if p.get("id").and_then(Value::as_str) == Some(pid.as_str())
            && p.get("models")
                .and_then(Value::as_object)
                .is_some_and(|m| m.contains_key(&mid))
        {
            return Some((pid, mid));
        }
    }
    None
}

pub fn default_selection_with(cfg: &Map<String, Value>, settings: &Config) -> Value {
    match default_real_model(cfg, settings) {
        Some((pid, mid)) => json!({ pid: mid }),
        None => json!({ PROVIDER_ID: MODEL_ID }),
    }
}

pub fn default_model_pair_with(cfg: &Map<String, Value>, settings: &Config) -> Value {
    match default_real_model(cfg, settings) {
        Some((pid, mid)) => json!({ "providerID": pid, "modelID": mid }),
        None => json!({ "providerID": PROVIDER_ID, "modelID": MODEL_ID }),
    }
}

pub fn default_model_ref_with(cfg: &Map<String, Value>, settings: &Config) -> String {
    match default_real_model(cfg, settings) {
        Some((pid, mid)) => format!("{pid}/{mid}"),
        None => format!("{PROVIDER_ID}/{MODEL_ID}"),
    }
}

fn make_model_v1_fields(
    id: &str,
    provider_id: &str,
    api_id: &str,
    name: &str,
    family: &str,
) -> Value {
    json!({
        "id": id,
        "providerID": provider_id,
        "api": { "id": api_id, "url": "", "npm": "@ai-sdk/openai-compatible" },
        "name": name,
        "family": family,
        "capabilities": model_capabilities(),
        "cost": model_cost_v1(),
        "limit": { "context": 128000, "output": 8192 },
        "status": "active",
        "options": {},
        "headers": {},
        "release_date": "2025-01-01",
    })
}

/// 虚拟默认模型 v1（ID=trace32，携带可选 `realModel` 指向真实默认）。
pub fn make_model_v1(
    cfg: &Map<String, Value>,
    settings: &Config,
    real_model: Option<(String, String)>,
) -> Value {
    let real = real_model.or_else(|| default_real_model(cfg, settings));
    let mut out = make_model_v1_fields(
        MODEL_ID,
        PROVIDER_ID,
        MODEL_ID,
        &model_display_name(settings),
        "t32",
    );
    if let Some((pid, mid)) = real {
        out["realModel"] = json!({ "providerID": pid, "modelID": mid });
    }
    out
}

/// v2 虚拟模型（`GET /model`、`/model/default`）。
pub fn make_model_v2(settings: &Config) -> Value {
    json!({
        "id": MODEL_ID,
        "providerID": PROVIDER_ID,
        "name": model_display_name(settings),
        "family": "t32",
        "api": { "id": MODEL_ID, "type": "aisdk", "package": "@ai-sdk/openai-compatible" },
        "capabilities": { "tools": true, "input": ["text"], "output": ["text"] },
        "request": { "headers": {}, "body": {} },
        "variants": [],
        "time": { "released": now_ms() },
        "cost": [{ "input": 0, "output": 0, "cache": { "read": 0, "write": 0 } }],
        "status": "active",
        "enabled": true,
        "limit": { "context": 128000, "output": 8192 },
    })
}

pub fn make_provider_v1(cfg: &Map<String, Value>, settings: &Config) -> Value {
    json!({
        "id": PROVIDER_ID,
        "name": provider_display_name(settings),
        "source": "config",
        "env": [],
        "options": {},
        "models": { MODEL_ID: make_model_v1(cfg, settings, None) },
    })
}

/// `config.json` 里可用的真实 provider v1 列表（有 baseURL 且 models 非空）。
pub fn real_providers_v1(cfg: &Map<String, Value>) -> Vec<Value> {
    let Some(providers) = cfg.get("provider").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (pid, entry) in providers {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let base_url = entry
            .get("options")
            .and_then(Value::as_object)
            .and_then(|o| non_empty_str(o.get("baseURL")));
        if base_url.is_none() {
            continue;
        }
        let Some(raw_models) = entry.get("models").and_then(Value::as_object) else {
            continue;
        };
        if raw_models.is_empty() {
            continue;
        }
        let mut models = Map::new();
        for (mid, mentry) in raw_models {
            if mid.is_empty() {
                continue;
            }
            let mname = mentry
                .as_object()
                .and_then(|m| non_empty_str(m.get("name")))
                .unwrap_or(mid.as_str());
            models.insert(mid.clone(), make_model_v1_fields(mid, pid, mid, mname, pid));
        }
        if models.is_empty() {
            continue;
        }
        let name = non_empty_str(entry.get("name")).unwrap_or(pid.as_str());
        out.push(json!({
            "id": pid,
            "name": name,
            "source": "config",
            "env": [],
            "options": {},
            "models": models,
        }));
    }
    out
}

/// `GET /provider` 的 `all`：有 baseURL 的真实段（不要求有 models）。
pub fn connectable_providers_v2(cfg: &Map<String, Value>) -> Vec<Value> {
    let Some(providers) = cfg.get("provider").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (pid, entry) in providers {
        if pid.is_empty() {
            continue;
        }
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let base = entry
            .get("options")
            .and_then(Value::as_object)
            .and_then(|o| non_empty_str(o.get("baseURL")));
        if base.is_none() {
            continue;
        }
        let name = non_empty_str(entry.get("name")).unwrap_or(pid.as_str());
        out.push(json!({ "id": pid, "name": name }));
    }
    out
}

fn cfg_and_settings(core: &Core) -> (Config, Map<String, Value>) {
    let settings = core.settings();
    let cfg = load_config_json(&settings.home);
    (settings, cfg)
}

/// 当前默认模型对（`{providerID, modelID}`），供会话创建/未知会话壳使用。
pub fn default_model_pair_for(core: &Core) -> Value {
    let (settings, cfg) = cfg_and_settings(core);
    default_model_pair_with(&cfg, &settings)
}

/// `GET /config/providers` — `/models` 弹窗数据源。
pub fn config_providers(core: &Core) -> (u16, Value) {
    let (settings, cfg) = cfg_and_settings(core);
    let real = real_providers_v1(&cfg);
    let mut virt = make_provider_v1(&cfg, &settings);
    let taken: BTreeSet<String> = real
        .iter()
        .flat_map(|p| {
            [
                p.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_lowercase(),
                p.get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_lowercase(),
            ]
        })
        .collect();
    let vname = virt
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    if taken.contains(&vname) {
        virt["name"] = json!("TRACE32");
    }
    let mut providers = Vec::with_capacity(real.len() + 1);
    providers.push(virt);
    providers.extend(real);
    (
        200,
        json!({
            "providers": providers,
            "default": default_selection_with(&cfg, &settings),
        }),
    )
}

/// `GET /provider` — `/connect` 弹窗数据源。
pub fn provider_root(core: &Core) -> (u16, Value) {
    let (settings, cfg) = cfg_and_settings(core);
    let all = connectable_providers_v2(&cfg);
    let connected: Vec<Value> = all.iter().filter_map(|p| p.get("id").cloned()).collect();
    (
        200,
        json!({
            "all": all,
            "default": default_selection_with(&cfg, &settings),
            "connected": connected,
        }),
    )
}

/// `GET /provider/auth` — 空对象（TUI 探测可选端点）。
pub fn provider_auth() -> (u16, Value) {
    (200, json!({}))
}

/// `GET /model` — v2 envelope 携带虚拟模型。
pub fn model_list(core: &Core) -> (u16, Value) {
    let settings = core.settings();
    (
        200,
        crate::direct::shape::envelope(json!([make_model_v2(&settings)])),
    )
}

/// `GET /model/default` — v2 envelope 携带虚拟模型。
pub fn model_default(core: &Core) -> (u16, Value) {
    let settings = core.settings();
    (
        200,
        crate::direct::shape::envelope(make_model_v2(&settings)),
    )
}

/// `GET /agent` — v1 agent 数组（model 为动态默认模型对）。
pub fn agent_list(core: &Core) -> (u16, Value) {
    let (settings, cfg) = cfg_and_settings(core);
    let pair = default_model_pair_with(&cfg, &settings);
    (
        200,
        json!([{
            "name": AGENT_ID,
            "description": "TRACE32 调试智能体",
            "mode": "primary",
            "hidden": false,
            "native": true,
            "model": pair,
            "permission": [],
            "options": {},
            "prompt": "你是 TRACE32 调试智能体",
        }]),
    )
}

#[cfg(test)]
mod tests;
