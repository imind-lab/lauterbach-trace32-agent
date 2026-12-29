//! 从 `config.json` 解析出的模型/MCP 设置（Backend Modularization Task 4：从
//! `config_json.rs` 搬出，逻辑逐字不变）。
//!
//! - `model_settings_from_config` —— 顶层 `model`（`"<pid>/<mid>"`，`#variant`
//!   剥离；裸模型名 + 唯一 provider 段自动选中）、可选 `providerName`、
//!   `provider.<pid>.{name,options,models}`。只采用选中 provider 的 options；
//!   旧扁平键仍兼容。
//! - `mcp_servers_from_config` —— `mcp` 段（`type: "local"` / `"remote"`）。

use std::collections::BTreeMap;

use serde_json::{Map, Value};

/// 从 `config.json` 解析出的模型相关设置。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelSettings {
    pub provider_id: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub provider_display_name: Option<String>,
    pub model_display_name: Option<String>,
}

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub fn model_settings_from_config(cfg: &Map<String, Value>) -> ModelSettings {
    let mut out = ModelSettings::default();
    if let Some(raw) = cfg.get("model").and_then(Value::as_str) {
        let base = raw.split('#').next().unwrap_or("");
        match base.split_once('/') {
            Some((pid, mid)) => {
                if !pid.is_empty() {
                    out.provider_id = Some(pid.to_string());
                }
                out.model = Some(mid.to_string());
            }
            None => out.model = Some(base.to_string()),
        }
    }

    let providers = cfg.get("provider").and_then(Value::as_object);
    if out.provider_id.is_none()
        && let Some(providers) = providers
        && providers.len() == 1
    {
        out.provider_id = providers.keys().next().cloned();
    }

    let selected = out
        .provider_id
        .as_ref()
        .and_then(|pid| providers.and_then(|p| p.get(pid)))
        .and_then(Value::as_object);

    if let Some(options) = selected
        .and_then(|e| e.get("options"))
        .and_then(Value::as_object)
    {
        out.base_url = non_empty_str(options.get("baseURL"));
        out.api_key = non_empty_str(options.get("apiKey"));
    }

    out.provider_display_name = non_empty_str(cfg.get("providerName")).or_else(|| {
        non_empty_str(selected.and_then(|e| e.get("name"))).or_else(|| out.provider_id.clone())
    });

    if let (Some(pid), Some(mid)) = (out.provider_id.as_deref(), out.model.as_deref()) {
        if !mid.is_empty() {
            out.model_display_name = selected
                .and_then(|e| e.get("models"))
                .and_then(Value::as_object)
                .and_then(|m| m.get(mid))
                .and_then(Value::as_object)
                .and_then(|m| non_empty_str(m.get("name")));
        }
        let _ = pid;
    }

    out
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConfigMcpEntry {
    Stdio {
        name: String,
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Remote {
        name: String,
        url: String,
        headers: BTreeMap<String, String>,
    },
}

/// 把 `config.json` 的 `mcp` 段转为 server 列表。
/// 顶层 `mcp` 不是对象时返回 `None`（表示未配置，应继续回退）。
pub fn mcp_servers_from_config(cfg: &Map<String, Value>) -> Option<Vec<ConfigMcpEntry>> {
    let servers = cfg.get("mcp")?.as_object()?;
    let mut out = Vec::new();
    for (name, raw) in servers {
        let Some(obj) = raw.as_object() else {
            continue;
        };
        if obj.get("disabled").and_then(Value::as_bool) == Some(true)
            || obj.get("enabled").and_then(Value::as_bool) == Some(false)
        {
            continue;
        }
        match obj.get("type").and_then(Value::as_str) {
            Some("local") => {
                let Some(cmd) = obj.get("command").and_then(Value::as_array) else {
                    continue;
                };
                let parts: Option<Vec<String>> = cmd
                    .iter()
                    .map(|v| v.as_str().map(ToOwned::to_owned))
                    .collect();
                let Some(parts) = parts.filter(|p| !p.is_empty()) else {
                    continue;
                };
                let env = obj
                    .get("environment")
                    .and_then(Value::as_object)
                    .map(|e| {
                        e.iter()
                            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                            .collect()
                    })
                    .unwrap_or_default();
                out.push(ConfigMcpEntry::Stdio {
                    name: name.clone(),
                    command: parts[0].clone(),
                    args: parts[1..].to_vec(),
                    env,
                });
            }
            Some("remote") => {
                let Some(url) = non_empty_str(obj.get("url")) else {
                    continue;
                };
                let headers = obj
                    .get("headers")
                    .and_then(Value::as_object)
                    .map(|h| {
                        h.iter()
                            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                            .collect()
                    })
                    .unwrap_or_default();
                out.push(ConfigMcpEntry::Remote {
                    name: name.clone(),
                    url,
                    headers,
                });
            }
            _ => {}
        }
    }
    Some(out)
}
