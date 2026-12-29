//! 用户级 `~/.trace32-agent/config.json` 的读写与解析。
//!
//! 结构为 opencode 风格 JSON：`model`、`provider`、`providerName`、`mcp` 等。
//! 未知键原样保留；缺失/损坏一律按空对象处理（不崩溃）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// `config_json::write` 的分层错误（Backend Modularization Task 5）。
///
/// **`Display` 输出逐字节复现旧 `String`，而且这条串会直接进 wire**：
/// `direct/rest/write.rs:122/170/298` 把它原样塞进 `rest_reply` 的
/// `{"error": e}` body（TUI 显示给用户），所以模板里的路径、箭头、冒号、空格
/// 都不能动。冻结判据：
/// `src/direct/rest/providers/tests/config_json_tests.rs::error_text_config_json_write_failure_freezes_rest_error_field`。
///
/// `std::io::Error` 的 `Display` 就是旧代码 `{e}` 插值的那个（`Os { code: .. }`
/// 的 Debug 不是，Display 是 `No such file or directory (os error 2)` 一类），
/// 所以 `#[from]` + `{0}` 与旧串逐字节等价。
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `create_dir_all(parent)` 失败。旧串：`create {parent}: {e}`。
    #[error("create {path}: {source}")]
    CreateDir {
        path: String,
        source: std::io::Error,
    },

    /// `serde_json::to_string_pretty` 失败。旧串：`serialize config.json: {e}`。
    #[error("serialize config.json: {0}")]
    Serialize(#[from] serde_json::Error),

    /// 写 `config.json.tmp` 失败。旧串：`write {tmp}: {e}`。
    #[error("write {path}: {source}")]
    Write {
        path: String,
        source: std::io::Error,
    },

    /// 删旧 `config.json` 失败（Windows rename 不能覆盖的兜底路径）。
    /// 旧串：`remove {path}: {e}`。
    #[error("remove {path}: {source}")]
    Remove {
        path: String,
        source: std::io::Error,
    },

    /// 原子 rename 失败。旧串：`rename {tmp} -> {path}: {e}`。
    #[error("rename {from} -> {to}: {source}")]
    Rename {
        from: String,
        to: String,
        source: std::io::Error,
    },
}

impl Error {
    /// 旧代码的 `rename {tmp} -> {path}: {first}`（rename 失败且目标不存在时
    /// 直接返回第一个错误，不走 remove-then-rename 兜底）。
    fn rename_no_fallback(from: String, to: String, source: std::io::Error) -> Self {
        Error::Rename { from, to, source }
    }
}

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

pub fn write_config_json(home: &Path, cfg: &Map<String, Value>) -> Result<(), Error> {
    let path = config_json_path(home);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| Error::CreateDir {
            path: parent.display().to_string(),
            source,
        })?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(cfg)?;
    std::fs::write(&tmp, text.as_bytes()).map_err(|source| Error::Write {
        path: tmp.display().to_string(),
        source,
    })?;
    if let Err(first) = std::fs::rename(&tmp, &path) {
        // Windows 上 rename 不能覆盖已存在文件
        if path.exists() {
            std::fs::remove_file(&path).map_err(|source| Error::Remove {
                path: path.display().to_string(),
                source,
            })?;
            std::fs::rename(&tmp, &path).map_err(|source| Error::Rename {
                from: tmp.display().to_string(),
                to: path.display().to_string(),
                source,
            })?;
        } else {
            return Err(Error::rename_no_fallback(
                tmp.display().to_string(),
                path.display().to_string(),
                first,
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
) -> Result<(), Error> {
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
) -> Result<bool, Error> {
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

pub fn ensure_model_level_defaults(home: &Path) -> Result<bool, Error> {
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

pub fn remove_provider_api_key(home: &Path, provider_id: &str) -> Result<bool, Error> {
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

pub fn set_default_model(home: &Path, provider_id: &str, model_id: &str) -> Result<bool, Error> {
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
