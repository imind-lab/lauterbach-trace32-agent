//! Configuration loading with env/file precedence (FR-1).
//!
//! Resolution order (high -> low):
//! 1. real environment variable (`get_env`)
//! 2. file pointed to by `TRACE32_ENV_FILE`
//! 3. `<cwd>/.env`
//! 4. `<home>/.trace32-agent/config.json`（模型/provider 段优先，兼容旧扁平键）
//! 5. `<home>/.trace32-agent/.env`

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde_json::Value;

use crate::config_json::{self, ModelSettings};
use crate::safety::SafetyProfile;
use crate::safety::regions::{ProtectedRegions, RegionConfigEntry};

/// `config` 模块的分层错误（Backend Modularization Task 5）。
///
/// **`Display` 输出逐字节复现旧 `String`**：`config::load` 的 `Err` 会经
/// `direct/server.rs:226` 的 `[direct] config load failed: {msg}` 与
/// `direct/rest/state.rs:479` 的 `[direct] 重新加载配置失败: {e}` 进 stderr
/// 审计通道。两处都是 `{e}` 直接插值，所以枚举的 `Display` 必须等于旧串。
/// 冻结判据见本文件 `mod tests::error_text_*`。
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `TRACE32_PROFILE` / `access` / 区间构造的错误（`safety` 模块的错误原样
    /// 上抬，不重新包装 —— 包装会多一层前缀，改 Display 输出）。
    #[error(transparent)]
    Safety(#[from] crate::safety::Error),

    /// `TRACE32_REGIONS` 不是合法 JSON。旧串：`invalid TRACE32_REGIONS: {e}`。
    #[error("invalid TRACE32_REGIONS: {0}")]
    InvalidRegions(serde_json::Error),

    /// `TRACE32_REGIONS` 不是 JSON 数组。
    /// 旧串：`TRACE32_REGIONS must be a JSON array`。
    #[error("TRACE32_REGIONS must be a JSON array")]
    RegionsNotArray,

    /// `T32_PORT` 解析不成 u16。旧串：`invalid T32_PORT '{port_str}': {e}`。
    #[error("invalid T32_PORT '{port}': {source}")]
    InvalidPort {
        port: String,
        source: std::num::ParseIntError,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub profile: SafetyProfile,
    pub regions: ProtectedRegions,
    pub host: String,
    pub port: u16,
    pub protocol: String,
    pub t32sys: PathBuf,
    pub hints: Option<PathBuf>,
    pub log_dir: Option<PathBuf>,
    pub model: Option<String>,
    pub model_provider: String,
    pub openai_base_url: String,
    pub openai_api_key: String,
    pub provider_display_name: Option<String>,
    pub model_display_name: Option<String>,
    pub servers: PathBuf,
    pub cwd: PathBuf,
    pub home: PathBuf,
}

impl Config {
    /// True when `TRACE32_MODEL` is set and non-empty (M3: agent turn / prompt
    /// guide branch).
    pub fn model_configured(&self) -> bool {
        self.model.as_deref().is_some_and(|s| !s.is_empty())
    }
}

enum Src {
    Str(String),
    Json(Value),
}

impl Src {
    fn into_string(self) -> String {
        match self {
            Src::Str(s) => s,
            Src::Json(Value::String(s)) => s,
            Src::Json(Value::Number(n)) => n.to_string(),
            Src::Json(Value::Bool(b)) => b.to_string(),
            Src::Json(other) => other.to_string(),
        }
    }
}

/// Map an env var name to the corresponding `config.json` key.
fn config_key(env_key: &str) -> Option<&'static str> {
    match env_key {
        "TRACE32_PROFILE" => Some("profile"),
        "TRACE32_REGIONS" => Some("regions"),
        "T32_HOST" => Some("host"),
        "T32_PORT" => Some("port"),
        "T32_PROTOCOL" => Some("protocol"),
        "T32SYS" => Some("t32sys"),
        "T32_HINTS" => Some("hints"),
        "TRACE32_LOG_DIR" => Some("log_dir"),
        "TRACE32_MODEL" => Some("model"),
        "TRACE32_MODEL_PROVIDER" => Some("model_provider"),
        "TRACE32_OPENAI_BASE_URL" => Some("openai_base_url"),
        "TRACE32_OPENAI_API_KEY" => Some("openai_api_key"),
        "T32_SERVERS" => Some("servers"),
        _ => None,
    }
}

struct Resolver<'a> {
    get_env: &'a dyn Fn(&str) -> Option<String>,
    env_file: BTreeMap<String, String>,
    cwd_env: BTreeMap<String, String>,
    home_config: BTreeMap<String, Value>,
    model_settings: ModelSettings,
    home_env: BTreeMap<String, String>,
}

impl<'a> Resolver<'a> {
    fn config_model_value(&self, env_key: &str) -> Option<Src> {
        let ms = &self.model_settings;
        match env_key {
            "TRACE32_MODEL" => ms
                .model
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| Src::Str(s.to_string()))
                .or_else(|| self.home_config.get("model").cloned().map(Src::Json)),
            "TRACE32_MODEL_PROVIDER" => ms.provider_id.clone().map(Src::Str).or_else(|| {
                self.home_config
                    .get("model_provider")
                    .cloned()
                    .map(Src::Json)
            }),
            "TRACE32_OPENAI_BASE_URL" => ms.base_url.clone().map(Src::Str).or_else(|| {
                self.home_config
                    .get("openai_base_url")
                    .cloned()
                    .map(Src::Json)
            }),
            "TRACE32_OPENAI_API_KEY" => ms.api_key.clone().map(Src::Str).or_else(|| {
                self.home_config
                    .get("openai_api_key")
                    .cloned()
                    .map(Src::Json)
            }),
            "TRACE32_PROVIDER_NAME" => ms.provider_display_name.clone().map(Src::Str),
            "TRACE32_MODEL_NAME" => ms.model_display_name.clone().map(Src::Str),
            _ => None,
        }
    }

    fn resolve(&self, env_key: &str) -> Option<Src> {
        if let Some(v) = (self.get_env)(env_key) {
            return Some(Src::Str(v));
        }
        if let Some(v) = self.env_file.get(env_key) {
            return Some(Src::Str(v.clone()));
        }
        if let Some(v) = self.cwd_env.get(env_key) {
            return Some(Src::Str(v.clone()));
        }
        if let Some(v) = self.config_model_value(env_key) {
            return Some(v);
        }
        if let Some(ck) = config_key(env_key)
            && let Some(v) = self.home_config.get(ck)
        {
            return Some(Src::Json(v.clone()));
        }
        if let Some(v) = self.home_env.get(env_key) {
            return Some(Src::Str(v.clone()));
        }
        None
    }

    fn string(&self, env_key: &str) -> Option<String> {
        self.resolve(env_key).map(Src::into_string)
    }
}

/// Parse a `KEY=VALUE` dotenv file. Missing/unreadable files yield an empty map.
fn parse_env_file(path: &Path) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Ok(contents) = std::fs::read_to_string(path) else {
        return map;
    };
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    map
}

fn parse_regions(value: Option<Src>) -> Result<ProtectedRegions, Error> {
    let Some(src) = value else {
        return Ok(ProtectedRegions::defaults());
    };
    let json = match src {
        Src::Json(v) => v,
        Src::Str(s) => serde_json::from_str(&s).map_err(Error::InvalidRegions)?,
    };
    let arr = json.as_array().ok_or(Error::RegionsNotArray)?;
    let mut entries = Vec::with_capacity(arr.len());
    for item in arr {
        entries.push(RegionConfigEntry {
            start: item.get("start").cloned().unwrap_or(Value::Null),
            end: item.get("end").cloned().unwrap_or(Value::Null),
            name: item
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            access: item
                .get("access")
                .and_then(|v| v.as_str())
                .map(str::to_string),
        });
    }
    ProtectedRegions::from_config(&entries).map_err(Error::Safety)
}

/// Load configuration applying the precedence chain (FR-1.1).
pub fn load(
    get_env: &dyn Fn(&str) -> Option<String>,
    cwd: &Path,
    home: &Path,
) -> Result<Config, Error> {
    let cfg_map = config_json::load_config_json(home);
    let model_settings = config_json::model_settings_from_config(&cfg_map);
    let home_config: BTreeMap<String, Value> = cfg_map.into_iter().collect();

    let env_file_map = match get_env("TRACE32_ENV_FILE") {
        Some(p) if !p.is_empty() => parse_env_file(Path::new(&p)),
        _ => BTreeMap::new(),
    };

    let resolver = Resolver {
        get_env,
        env_file: env_file_map,
        cwd_env: parse_env_file(&cwd.join(".env")),
        home_config,
        model_settings,
        home_env: parse_env_file(&home.join(".trace32-agent").join(".env")),
    };

    let profile_str = resolver
        .string("TRACE32_PROFILE")
        .unwrap_or_else(|| "readonly".into());
    let profile = SafetyProfile::from_str(&profile_str)?;

    let regions = parse_regions(resolver.resolve("TRACE32_REGIONS"))?;

    let host = resolver
        .string("T32_HOST")
        .unwrap_or_else(|| "localhost".into());

    let port_str = resolver
        .string("T32_PORT")
        .unwrap_or_else(|| "20000".into());
    let port = port_str
        .parse::<u16>()
        .map_err(|source| Error::InvalidPort {
            port: port_str.clone(),
            source,
        })?;

    let protocol = resolver
        .string("T32_PROTOCOL")
        .unwrap_or_else(|| "TCP".into());

    let t32sys = resolver
        .string("T32SYS")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("t32"));

    let hints = resolver
        .string("T32_HINTS")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let log_dir = resolver
        .string("TRACE32_LOG_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let model = resolver.string("TRACE32_MODEL").filter(|s| !s.is_empty());
    let model_provider = resolver
        .string("TRACE32_MODEL_PROVIDER")
        .unwrap_or_default();
    let openai_base_url = resolver
        .string("TRACE32_OPENAI_BASE_URL")
        .unwrap_or_else(|| "http://localhost:8000/v1".into());
    let openai_api_key = resolver
        .string("TRACE32_OPENAI_API_KEY")
        .unwrap_or_else(|| "local".into());
    let provider_display_name = resolver
        .string("TRACE32_PROVIDER_NAME")
        .filter(|s| !s.is_empty());
    let model_display_name = resolver
        .string("TRACE32_MODEL_NAME")
        .filter(|s| !s.is_empty());
    let servers = resolver
        .string("T32_SERVERS")
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.join("mcpServers.json"));

    Ok(Config {
        profile,
        regions,
        host,
        port,
        protocol,
        t32sys,
        hints,
        log_dir,
        model,
        model_provider,
        openai_base_url,
        openai_api_key,
        provider_display_name,
        model_display_name,
        servers,
        cwd: cwd.to_path_buf(),
        home: home.to_path_buf(),
    })
}

#[cfg(test)]
mod tests;
