//! Configuration loading with env/file precedence (FR-1).
//!
//! Resolution order (high -> low):
//! 1. real environment variable (`get_env`)
//! 2. file pointed to by `TRACE32_ENV_FILE`
//! 3. `<cwd>/.env`
//! 4. `<home>/.trace32-agent/config.json`
//! 5. `<home>/.trace32-agent/.env`

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde_json::Value;

use crate::safety::SafetyProfile;
use crate::safety::regions::{ProtectedRegions, RegionConfigEntry};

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
    pub servers: PathBuf,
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
    home_env: BTreeMap<String, String>,
}

impl<'a> Resolver<'a> {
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

fn parse_regions(value: Option<Src>) -> Result<ProtectedRegions, String> {
    let Some(src) = value else {
        return Ok(ProtectedRegions::defaults());
    };
    let json = match src {
        Src::Json(v) => v,
        Src::Str(s) => {
            serde_json::from_str(&s).map_err(|e| format!("invalid TRACE32_REGIONS: {e}"))?
        }
    };
    let arr = json
        .as_array()
        .ok_or_else(|| "TRACE32_REGIONS must be a JSON array".to_string())?;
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
    ProtectedRegions::from_config(&entries)
}

/// Load configuration applying the precedence chain (FR-1.1).
pub fn load(
    get_env: &dyn Fn(&str) -> Option<String>,
    cwd: &Path,
    home: &Path,
) -> Result<Config, String> {
    let home_config_path = home.join(".trace32-agent").join("config.json");
    let home_config: BTreeMap<String, Value> = std::fs::read_to_string(&home_config_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .map(|o| o.into_iter().collect())
        .unwrap_or_default();

    let env_file_map = match get_env("TRACE32_ENV_FILE") {
        Some(p) if !p.is_empty() => parse_env_file(Path::new(&p)),
        _ => BTreeMap::new(),
    };

    let resolver = Resolver {
        get_env,
        env_file: env_file_map,
        cwd_env: parse_env_file(&cwd.join(".env")),
        home_config,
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
        .map_err(|e| format!("invalid T32_PORT '{port_str}': {e}"))?;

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
        .unwrap_or_else(|| "openai".into());
    let openai_base_url = resolver
        .string("TRACE32_OPENAI_BASE_URL")
        .unwrap_or_else(|| "http://localhost:8000/v1".into());
    let openai_api_key = resolver
        .string("TRACE32_OPENAI_API_KEY")
        .unwrap_or_else(|| "local".into());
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
        servers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_overrides_and_defaults() {
        let tmp = std::env::temp_dir().join(format!("cfg_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let env = |k: &str| match k {
            "TRACE32_PROFILE" => Some("control".into()),
            "T32_PORT" => Some("21000".into()),
            _ => None,
        };
        let c = load(&env, &tmp, &tmp).unwrap();
        assert_eq!(c.profile, SafetyProfile::Control);
        assert_eq!(c.port, 21000);
        assert_eq!(c.host, "localhost"); // default
        assert_eq!(c.protocol, "TCP");
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn dotenv_parsed_when_no_real_env() {
        let tmp = std::env::temp_dir().join(format!("cfg2_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join(".env"), "TRACE32_PROFILE=full\nT32_HOST=1.2.3.4\n").unwrap();
        let c = load(&|_k| None, &tmp, &tmp).unwrap();
        assert_eq!(c.profile, SafetyProfile::Full);
        assert_eq!(c.host, "1.2.3.4");
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn invalid_profile_and_port_err() {
        let tmp = std::env::temp_dir().join(format!("cfg3_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        assert!(
            load(
                &|k| (k == "TRACE32_PROFILE").then(|| "bogus".into()),
                &tmp,
                &tmp
            )
            .is_err()
        );
        assert!(
            load(
                &|k| (k == "T32_PORT").then(|| "notaport".into()),
                &tmp,
                &tmp
            )
            .is_err()
        );
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn model_keys_resolve_and_default() {
        let tmp = std::env::temp_dir().join(format!("cfg4_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let env = |k: &str| match k {
            "TRACE32_MODEL" => Some("Qwen3.5-4B-MLX-4bit".into()),
            "TRACE32_MODEL_PROVIDER" => Some("openai".into()),
            _ => None,
        };
        let c = load(&env, &tmp, &tmp).unwrap();
        assert_eq!(c.model.as_deref(), Some("Qwen3.5-4B-MLX-4bit"));
        assert_eq!(c.model_provider, "openai");
        assert!(c.model_configured());
        let c2 = load(&|_| None, &tmp, &tmp).unwrap();
        assert!(!c2.model_configured());
        assert_eq!(c2.model_provider, "openai"); // 缺省
        assert_eq!(c2.openai_base_url, "http://localhost:8000/v1"); // 缺省
        assert_eq!(c2.openai_api_key, "local"); // 缺省
        assert_eq!(c2.servers, tmp.join("mcpServers.json")); // T32_SERVERS 缺省
        std::fs::remove_dir_all(&tmp).ok();
    }
}
