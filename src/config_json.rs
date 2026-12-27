//! 用户级 `~/.trace32-agent/config.json` 的读写与解析。
//!
//! 结构为 opencode 风格 JSON：`model`、`provider`、`providerName`、`mcp` 等。
//! 未知键原样保留；缺失/损坏一律按空对象处理（不崩溃）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

pub fn config_json_path(home: &Path) -> PathBuf {
    home.join(".trace32-agent").join("config.json")
}

pub fn load_config_json(home: &Path) -> Map<String, Value> {
    let Ok(text) = std::fs::read_to_string(config_json_path(home)) else {
        return Map::new();
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

pub fn write_config_json(home: &Path, cfg: &Map<String, Value>) -> Result<(), String> {
    let path = config_json_path(home);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    let text =
        serde_json::to_string_pretty(cfg).map_err(|e| format!("serialize config.json: {e}"))?;
    std::fs::write(&tmp, text).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    if let Err(first) = std::fs::rename(&tmp, &path) {
        // Windows 上 rename 不能覆盖已存在文件
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| format!("remove {}: {e}", path.display()))?;
            std::fs::rename(&tmp, &path)
                .map_err(|e| format!("rename {} -> {}: {e}", tmp.display(), path.display()))?;
        } else {
            return Err(format!(
                "rename {} -> {}: {first}",
                tmp.display(),
                path.display()
            ));
        }
    }
    Ok(())
}

type DefaultFactory = fn() -> Value;

const MODEL_LEVEL_DEFAULTS: [(&str, DefaultFactory); 5] = [
    ("temperature", || Value::from(0.6)),
    ("topP", || Value::from(0.95)),
    ("topK", || Value::Null),
    ("reasoning", || Value::from(true)),
    ("reasoningEffort", || Value::from("medium")),
];

fn seed_model_level_defaults(entry: &mut Map<String, Value>) {
    for (key, make) in MODEL_LEVEL_DEFAULTS {
        if !entry.contains_key(key) {
            entry.insert(key.to_string(), make());
        }
    }
}

pub fn save_provider_api_key(
    home: &Path,
    provider_id: &str,
    key: &str,
    base_url: Option<&str>,
) -> Result<(), String> {
    let mut cfg = load_config_json(home);
    let provider = cfg
        .entry("provider".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !provider.is_object() {
        *provider = Value::Object(Map::new());
    }
    let provider = provider.as_object_mut().expect("object");
    let entry = provider
        .entry(provider_id.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    let entry = entry.as_object_mut().expect("object");
    if !entry.contains_key("name") {
        entry.insert("name".to_string(), Value::from(provider_id));
    }
    let options = entry
        .entry("options".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !options.is_object() {
        *options = Value::Object(Map::new());
    }
    let options = options.as_object_mut().expect("object");
    options.insert("apiKey".to_string(), Value::from(key));
    if let Some(url) = base_url.filter(|u| !u.is_empty()) {
        options.insert("baseURL".to_string(), Value::from(url));
    }
    write_config_json(home, &cfg)
}

pub fn save_provider_models(
    home: &Path,
    provider_id: &str,
    models: &BTreeMap<String, Value>,
) -> Result<bool, String> {
    let mut cfg = load_config_json(home);
    let Some(entry) = cfg
        .get_mut("provider")
        .and_then(Value::as_object_mut)
        .and_then(|p| p.get_mut(provider_id))
        .and_then(Value::as_object_mut)
    else {
        return Ok(false);
    };
    let models_val = entry
        .entry("models".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !models_val.is_object() {
        *models_val = Value::Object(Map::new());
    }
    let models_map = models_val.as_object_mut().expect("object");
    for (model_id, new_value) in models {
        let mut merged = match models_map.get(model_id).and_then(Value::as_object) {
            Some(existing) => existing.clone(),
            None => Map::new(),
        };
        match new_value.as_object() {
            Some(new_obj) => {
                for (k, v) in new_obj {
                    merged.insert(k.clone(), v.clone());
                }
            }
            None => {
                merged.insert("name".to_string(), Value::from(model_id.as_str()));
            }
        }
        seed_model_level_defaults(&mut merged);
        models_map.insert(model_id.clone(), Value::Object(merged));
    }
    write_config_json(home, &cfg)?;
    Ok(true)
}

pub fn ensure_model_level_defaults(home: &Path) -> Result<bool, String> {
    let mut cfg = load_config_json(home);
    let mut changed = false;
    if let Some(providers) = cfg.get_mut("provider").and_then(Value::as_object_mut) {
        for entry in providers.values_mut() {
            let Some(models) = entry
                .as_object_mut()
                .and_then(|e| e.get_mut("models"))
                .and_then(Value::as_object_mut)
            else {
                continue;
            };
            for model in models.values_mut() {
                let Some(obj) = model.as_object_mut() else {
                    continue;
                };
                let before = obj.len();
                seed_model_level_defaults(obj);
                if obj.len() != before {
                    changed = true;
                }
            }
        }
    }
    if changed {
        write_config_json(home, &cfg)?;
    }
    Ok(changed)
}

pub fn remove_provider_api_key(home: &Path, provider_id: &str) -> Result<bool, String> {
    let mut cfg = load_config_json(home);
    let removed = cfg
        .get_mut("provider")
        .and_then(Value::as_object_mut)
        .and_then(|p| p.get_mut(provider_id))
        .and_then(Value::as_object_mut)
        .and_then(|e| e.get_mut("options"))
        .and_then(Value::as_object_mut)
        .and_then(|o| o.remove("apiKey"))
        .is_some();
    if removed {
        write_config_json(home, &cfg)?;
    }
    Ok(removed)
}

pub fn set_default_model(home: &Path, provider_id: &str, model_id: &str) -> Result<bool, String> {
    if provider_id.trim().is_empty() || model_id.trim().is_empty() {
        return Ok(false);
    }
    let mut cfg = load_config_json(home);
    cfg.insert(
        "model".to_string(),
        Value::from(format!("{provider_id}/{model_id}")),
    );
    write_config_json(home, &cfg)?;
    Ok(true)
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tmp_home(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "t32-config-json-{}-{}-{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_and_corrupt_return_empty() {
        let home = tmp_home("missing");
        assert_eq!(load_config_json(&home), Map::new());
        std::fs::create_dir_all(home.join(".trace32-agent")).unwrap();
        std::fs::write(home.join(".trace32-agent/config.json"), "{ bad").unwrap();
        assert_eq!(load_config_json(&home), Map::new());
        std::fs::write(home.join(".trace32-agent/config.json"), "[1,2]").unwrap();
        assert_eq!(load_config_json(&home), Map::new());
        // BOM 容忍
        std::fs::write(
            home.join(".trace32-agent/config.json"),
            "\u{feff}{\"model\":\"a/b\"}",
        )
        .unwrap();
        assert_eq!(load_config_json(&home)["model"], json!("a/b"));
    }

    #[test]
    fn write_creates_parent_preserves_unknown_and_utf8() {
        let home = tmp_home("write");
        let mut cfg = Map::new();
        cfg.insert("$schema".into(), json!("https://opencode.ai/config.json"));
        cfg.insert("说明".into(), json!("中文原样"));
        write_config_json(&home, &cfg).unwrap();
        let text = std::fs::read_to_string(config_json_path(&home)).unwrap();
        assert!(text.contains("中文原样"), "中文不应被转义: {text}");
        assert!(!text.ends_with('\n'), "与现有格式一致：无尾换行");
        assert!(text.contains("\n  "), "应 2 空格缩进: {text}");
        assert!(!home.join(".trace32-agent/config.json.tmp").exists());
        assert_eq!(load_config_json(&home), cfg);
    }

    #[test]
    fn save_api_key_creates_provider_and_merges_options() {
        let home = tmp_home("apikey");
        save_provider_api_key(&home, "openai", "sk-1", Some("http://x/v1")).unwrap();
        let cfg = load_config_json(&home);
        assert_eq!(cfg["provider"]["openai"]["name"], json!("openai"));
        assert_eq!(
            cfg["provider"]["openai"]["options"]["apiKey"],
            json!("sk-1")
        );
        assert_eq!(
            cfg["provider"]["openai"]["options"]["baseURL"],
            json!("http://x/v1")
        );
        // 既有 option 保留，base_url 缺省不覆盖
        let mut cur = cfg;
        cur["provider"]["openai"]["options"]["custom"] = json!("keep");
        cur["provider"]["openai"]["models"] = json!({"m": {"name": "M"}});
        write_config_json(&home, &cur).unwrap();
        save_provider_api_key(&home, "openai", "sk-2", None).unwrap();
        let cfg2 = load_config_json(&home);
        assert_eq!(
            cfg2["provider"]["openai"]["options"]["apiKey"],
            json!("sk-2")
        );
        assert_eq!(
            cfg2["provider"]["openai"]["options"]["baseURL"],
            json!("http://x/v1")
        );
        assert_eq!(
            cfg2["provider"]["openai"]["options"]["custom"],
            json!("keep")
        );
        assert_eq!(
            cfg2["provider"]["openai"]["models"]["m"]["name"],
            json!("M")
        );
    }

    #[test]
    fn save_models_merges_key_level_and_seeds_defaults() {
        let home = tmp_home("models");
        let mut models = BTreeMap::new();
        models.insert("m1".into(), json!({"name": "M1"}));
        // provider 不存在：不写，false
        assert!(!save_provider_models(&home, "openai", &models).unwrap());
        assert!(!config_json_path(&home).exists());

        save_provider_api_key(&home, "openai", "k", None).unwrap();
        let mut cfg = load_config_json(&home);
        cfg["provider"]["openai"]["models"] = json!({
            "m1": {"name": "Old", "temperature": 0.1, "extra": 7}
        });
        write_config_json(&home, &cfg).unwrap();

        assert!(save_provider_models(&home, "openai", &models).unwrap());
        let cfg2 = load_config_json(&home);
        let m1 = &cfg2["provider"]["openai"]["models"]["m1"];
        assert_eq!(m1["name"], json!("M1"));
        assert_eq!(m1["temperature"], json!(0.1), "键级合并保留旧值");
        assert_eq!(m1["extra"], json!(7));
        assert_eq!(m1["topP"], json!(0.95));
        assert_eq!(m1["topK"], Value::Null);
        assert_eq!(m1["reasoning"], json!(true));
        assert_eq!(m1["reasoningEffort"], json!("medium"));

        // 非对象 model 入参按 {"name": mid} 处理并补默认
        let mut bad = BTreeMap::new();
        bad.insert("m2".into(), json!("raw"));
        assert!(save_provider_models(&home, "openai", &bad).unwrap());
        let cfg3 = load_config_json(&home);
        assert_eq!(
            cfg3["provider"]["openai"]["models"]["m2"]["name"],
            json!("m2")
        );
        assert_eq!(
            cfg3["provider"]["openai"]["models"]["m2"]["topP"],
            json!(0.95)
        );
    }

    #[test]
    fn ensure_defaults_idempotent_and_skips_bad_shapes() {
        let home = tmp_home("ensure");
        std::fs::create_dir_all(home.join(".trace32-agent")).unwrap();
        let original = json!({
            "provider": {
                "p": {
                    "models": {
                        "m": {"name": "M", "temperature": 0.2},
                        "bad": 5
                    }
                }
            },
            "other": true
        });
        std::fs::write(
            home.join(".trace32-agent/config.json"),
            serde_json::to_string(&original).unwrap(),
        )
        .unwrap();
        assert!(ensure_model_level_defaults(&home).unwrap());
        let cfg = load_config_json(&home);
        let m = &cfg["provider"]["p"]["models"]["m"];
        assert_eq!(m["temperature"], json!(0.2));
        assert_eq!(m["topP"], json!(0.95));
        assert_eq!(m["reasoningEffort"], json!("medium"));
        assert_eq!(cfg["provider"]["p"]["models"]["bad"], json!(5));
        assert_eq!(cfg["other"], json!(true));
        // 幂等：第二次无写入
        assert!(!ensure_model_level_defaults(&home).unwrap());
    }

    #[test]
    fn remove_api_key_only_removes_key() {
        let home = tmp_home("remove");
        assert!(!remove_provider_api_key(&home, "openai").unwrap());
        save_provider_api_key(&home, "openai", "k", Some("http://x")).unwrap();
        assert!(remove_provider_api_key(&home, "openai").unwrap());
        let cfg = load_config_json(&home);
        assert!(cfg["provider"]["openai"]["options"].get("apiKey").is_none());
        assert_eq!(
            cfg["provider"]["openai"]["options"]["baseURL"],
            json!("http://x")
        );
        assert!(!remove_provider_api_key(&home, "openai").unwrap());
    }

    #[test]
    fn set_default_model_requires_non_empty() {
        let home = tmp_home("default");
        assert!(!set_default_model(&home, "", "m").unwrap());
        assert!(!set_default_model(&home, "p", " ").unwrap());
        assert!(!config_json_path(&home).exists());
        assert!(set_default_model(&home, "p", "m").unwrap());
        assert_eq!(load_config_json(&home)["model"], json!("p/m"));
    }

    #[test]
    fn model_settings_from_config_structured_and_display_names() {
        let cfg: Map<String, Value> = serde_json::from_value(json!({
            "model": "sglang/DeepSeek-V4#variant",
            "providerName": "我的端点",
            "provider": {
                "sglang": {
                    "name": "SGLang 服务",
                    "options": {"baseURL": "http://127.0.0.1:30000/v1", "apiKey": "sk"},
                    "models": {"DeepSeek-V4": {"name": "DeepSeek V4", "temperature": 0.1}}
                },
                "other": {"options": {"baseURL": "http://other", "apiKey": "k2"}}
            }
        }))
        .unwrap();
        let s = model_settings_from_config(&cfg);
        assert_eq!(s.provider_id.as_deref(), Some("sglang"));
        assert_eq!(s.model.as_deref(), Some("DeepSeek-V4"));
        assert_eq!(s.base_url.as_deref(), Some("http://127.0.0.1:30000/v1"));
        assert_eq!(s.api_key.as_deref(), Some("sk"));
        assert_eq!(s.provider_display_name.as_deref(), Some("我的端点"));
        assert_eq!(s.model_display_name.as_deref(), Some("DeepSeek V4"));

        // 无 providerName 时用段 name；裸模型 + 单 provider 自动选段
        let cfg2: Map<String, Value> = serde_json::from_value(json!({
            "model": "only-model",
            "provider": {"solo": {"name": "Solo", "options": {"baseURL": "http://s"}}}
        }))
        .unwrap();
        let s2 = model_settings_from_config(&cfg2);
        assert_eq!(s2.provider_id.as_deref(), Some("solo"));
        assert_eq!(s2.model.as_deref(), Some("only-model"));
        assert_eq!(s2.provider_display_name.as_deref(), Some("Solo"));
        assert_eq!(s2.model_display_name, None);

        // 前缀 provider 在 provider 表中不存在：显示名回落 pid
        let cfg3: Map<String, Value> = serde_json::from_value(json!({"model": "ghost/m"})).unwrap();
        let s3 = model_settings_from_config(&cfg3);
        assert_eq!(s3.provider_id.as_deref(), Some("ghost"));
        assert_eq!(s3.model.as_deref(), Some("m"));
        assert_eq!(s3.provider_display_name.as_deref(), Some("ghost"));

        // 空前缀归一为未指定
        let cfg4: Map<String, Value> = serde_json::from_value(json!({"model": "/m"})).unwrap();
        let s4 = model_settings_from_config(&cfg4);
        assert_eq!(s4.provider_id, None);
        assert_eq!(s4.model.as_deref(), Some("m"));
    }

    #[test]
    fn mcp_servers_from_config_converts_and_filters() {
        let cfg: Map<String, Value> = serde_json::from_value(json!({
            "mcp": {
                "local1": {
                    "type": "local",
                    "command": ["broker", "--flag"],
                    "environment": {"A": "1", "B": 2},
                    "enabled": true
                },
                "remote1": {
                    "type": "remote",
                    "url": "http://127.0.0.1:9000/mcp",
                    "headers": {"X-Token": "t", "Bad": 1}
                },
                "off1": {"type": "local", "command": ["x"], "disabled": true},
                "off2": {"type": "remote", "url": "http://x", "enabled": false},
                "bad1": {"type": "local", "command": []},
                "bad2": {"type": "remote", "url": ""},
                "bad3": {"type": "local", "command": ["ok", 1]},
                "bad4": "not object"
            }
        }))
        .unwrap();
        let list = mcp_servers_from_config(&cfg).unwrap();
        assert_eq!(
            list,
            vec![
                ConfigMcpEntry::Stdio {
                    name: "local1".into(),
                    command: "broker".into(),
                    args: vec!["--flag".into()],
                    env: BTreeMap::from([("A".into(), "1".into())]),
                },
                ConfigMcpEntry::Remote {
                    name: "remote1".into(),
                    url: "http://127.0.0.1:9000/mcp".into(),
                    headers: BTreeMap::from([("X-Token".into(), "t".into())]),
                },
            ]
        );
        // 无 mcp 段 → None；有 mcp 但全坏 → Some(空)
        assert_eq!(mcp_servers_from_config(&Map::new()), None);
        let empty: Map<String, Value> = serde_json::from_value(json!({"mcp": {}})).unwrap();
        assert_eq!(mcp_servers_from_config(&empty), Some(vec![]));
        let badtop: Map<String, Value> = serde_json::from_value(json!({"mcp": []})).unwrap();
        assert_eq!(mcp_servers_from_config(&badtop), None);
    }
}
