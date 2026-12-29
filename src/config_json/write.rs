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
