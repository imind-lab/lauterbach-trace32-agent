//! 用户级 `~/.trace32-agent/config.json` 的读写与解析。
//!
//! 结构为 opencode 风格 JSON：`model`、`provider`、`providerName`、`mcp` 等。
//! 未知键原样保留；缺失/损坏一律按空对象处理（不崩溃）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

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

    /// 写暂存文件失败。旧串：`write {tmp}: {e}`（模板不变，`tmp` 现在是
    /// **唯一**暂存名，见 [`stage_path`]）。
    #[error("write {path}: {source}")]
    Write {
        path: String,
        source: std::io::Error,
    },

    /// `sync_all` 失败。旧实现没有这一步（它不做 fsync），所以**没有**需要
    /// 复现的旧串 —— 这是新增变体，只在「暂存写成功但落盘刷写失败」时出现。
    #[error("sync {path}: {source}")]
    Sync {
        path: String,
        source: std::io::Error,
    },

    /// **已废弃（F10）**：旧实现「删旧 `config.json` 再 rename」的兜底路径。
    ///
    /// 那条路径在 rename 失败时**先删掉用户的 config**再重试，一次瞬时
    /// rename 失败就是不可恢复的数据丢失。现在没有任何代码产生这个变体
    /// （见 [`write_config_json`]）；保留只为不动 `Display` 冻结面。
    #[error("remove {path}: {source}")]
    Remove {
        path: String,
        source: std::io::Error,
    },

    /// 原子 rename 失败。旧串：`rename {tmp} -> {path}: {e}`。
    ///
    /// **失败时目标原样完好**：我们不再删目标，所以这条错误意味着「这次没写成」，
    /// 而不是「config 没了」。
    #[error("rename {from} -> {to}: {source}")]
    Rename {
        from: String,
        to: String,
        source: std::io::Error,
    },
}

pub fn config_json_path(home: &Path) -> PathBuf {
    home.join(".trace32-agent").join("config.json")
}

/// 把整条 load-modify-write 串起来的那把**进程内**互斥锁。
///
/// **为什么需要**：每个 mutator 都是「读 → 改内存 map → 整体写回」。两个写者
/// 交错时，后写的那个会把前一个的改动**整段回退**（它写的是自己读到的旧快照）。
/// 这不是暂存文件名能解决的 —— 就算暂存唯一，两份快照互相覆盖照样丢数据。
///
/// **覆盖范围（明确写出边界，见 F10 报告）**：
/// - ✅ 同一进程内的并发 mutator（`PUT /auth/{pid}` 的 1.5 s 应答 + 之后 detached
///   发现任务的 4 s 窗口，正是这条路径）。
/// - ❌ **跨进程**。`config_json_path` 是 `home/.trace32-agent/config.json`，
///   `T32_DIRECT_CWD` 只隔离 workspace 状态、**不**隔离这份用户级配置 —— 两个
///   后端实例（两个 TUI 窗口）仍然共享同一个文件、同一把逻辑上的锁不存在。
///   跨进程需要文件锁（`flock`/`LockFileEx`），本仓不引入新依赖，留作已知限制。
/// - ❌ 外部编辑器对 `config.json` 的直接改动（无协调）。
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 暂存文件序号：与 pid 一起构成唯一名（同进程内单调递增）。
static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

/// 取一把持锁守卫。中毒（前一个写者 panic）时照常继续 —— 锁保护的是
/// 「读-改-写」的原子性，panic 之后状态仍是自洽的（写失败就是没写）。
fn lock() -> std::sync::MutexGuard<'static, ()> {
    WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 本次写用的**唯一**暂存路径：`<config>.json.tmp-<pid>-<seq>`。
///
/// F10：固定名 `config.json.tmp` 让所有并发写者挤在同一个文件上暂存，
/// 两个 `fs::write` 交错出的撕裂中间态会被 rename 发布出去，而
/// `load_config_json` 把不可解析的 body 一律映射成空 map —— 下一次写就把
/// 用户的 `model` / `provider` / `mcp` 全清掉。
///
/// 唯一性来源：pid（跨进程）+ 单调序号（同进程）。序号是 `AtomicU64`，
/// 回绕需要 2^64 次写，实际不可达。
fn stage_path(path: &Path) -> PathBuf {
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!(
        "{}.tmp-{}-{seq}",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "config.json".to_string()),
        std::process::id()
    );
    path.with_file_name(name)
}

/// 读 → 改 → 写回，全程持 [`WRITE_LOCK`]。
///
/// 锁的范围**必须**盖住整条 load-modify-write，不能只盖写盘那一段：只锁写的
/// 话，两个写者仍会各自读到同一份旧快照、再先后写回，后写的把前写的整段
/// 回退掉 —— 暂存名唯一也救不了这个。
///
/// `edit` 返回 `Ok(false)` 表示「没什么要写的」，此时不落盘（保持旧行为：
/// `remove_provider_api_key` 找不到 key 时不写文件）。
fn update_config<F>(home: &Path, edit: F) -> Result<bool, Error>
where
    F: FnOnce(&mut Map<String, Value>) -> Result<bool, Error>,
{
    let _guard = lock();
    let path = config_json_path(home);
    let mut cfg = load_config_json(home);
    if !edit(&mut cfg)? {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| Error::CreateDir {
            path: parent.display().to_string(),
            source,
        })?;
    }
    let text = serde_json::to_string_pretty(&cfg)?;
    stage_and_publish(&path, text.as_bytes())?;
    Ok(true)
}

/// 原子写盘：**写唯一暂存 → fsync → 原子 rename**，全程持 [`WRITE_LOCK`]。
///
/// rename 失败时**不删目标**：目标原样完好，报错给调用方。只清暂存文件。
///
/// 直接调这个函数的人负责自己持锁做 load-modify-write；走
/// [`update_config`] 的 mutator 已经持锁，`WRITE_LOCK` 是可重入语义之外
/// 的第二道保险（`Mutex` 不可重入，所以 mutator 一律走 `update_config`，
/// 不在持锁状态下再调这个函数）。
pub fn write_config_json(home: &Path, cfg: &Map<String, Value>) -> Result<(), Error> {
    let _guard = lock();
    let path = config_json_path(home);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| Error::CreateDir {
            path: parent.display().to_string(),
            source,
        })?;
    }
    let text = serde_json::to_string_pretty(cfg)?;
    stage_and_publish(&path, text.as_bytes())
}

/// 暂存 → 刷盘 → 原子替换。失败时清暂存、**绝不动 `path`**。
fn stage_and_publish(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let tmp = stage_path(path);
    // 暂存写失败：目标从未被碰过，直接报。
    std::fs::write(&tmp, bytes).map_err(|source| Error::Write {
        path: tmp.display().to_string(),
        source,
    })?;
    // fsync 让 rename 之前内容真的在盘上 —— 否则崩溃/断电后 rename 出来的
    // 可能是零长文件，那正是「配置全丢」的形状。失败不致命：继续 rename，
    // 但把原因报出去（宁可让用户看到一条 sync 错误，也不要静默发布没落盘的字节）。
    match std::fs::File::open(&tmp).and_then(|f| f.sync_all()) {
        Ok(()) => {}
        Err(source) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::Sync {
                path: tmp.display().to_string(),
                source,
            });
        }
    }
    // 原子替换。失败时**只删暂存**，目标一个字节不动 —— 这是 F10 的核心：
    // 旧实现在这里 `remove_file(&path)` 再重试，一次瞬时失败就删掉用户配置。
    if let Err(source) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::Rename {
            from: tmp.display().to_string(),
            to: path.display().to_string(),
            source,
        });
    }
    Ok(())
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
    update_config(home, |cfg| {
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
        Ok(true)
    })?;
    Ok(())
}

pub fn save_provider_models(
    home: &Path,
    provider_id: &str,
    models: &BTreeMap<String, Value>,
) -> Result<bool, Error> {
    update_config(home, |cfg| {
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
        Ok(true)
    })
}

pub fn ensure_model_level_defaults(home: &Path) -> Result<bool, Error> {
    update_config(home, |cfg| {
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
        Ok(changed)
    })
}

pub fn remove_provider_api_key(home: &Path, provider_id: &str) -> Result<bool, Error> {
    update_config(home, |cfg| {
        Ok(cfg
            .get_mut("provider")
            .and_then(Value::as_object_mut)
            .and_then(|p| p.get_mut(provider_id))
            .and_then(Value::as_object_mut)
            .and_then(|e| e.get_mut("options"))
            .and_then(Value::as_object_mut)
            .and_then(|o| o.remove("apiKey"))
            .is_some())
    })
}

pub fn set_default_model(home: &Path, provider_id: &str, model_id: &str) -> Result<bool, Error> {
    if provider_id.trim().is_empty() || model_id.trim().is_empty() {
        return Ok(false);
    }
    update_config(home, |cfg| {
        cfg.insert(
            "model".to_string(),
            Value::from(format!("{provider_id}/{model_id}")),
        );
        Ok(true)
    })
}
