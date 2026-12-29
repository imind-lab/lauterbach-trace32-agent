//! `mcpServers.json` parsing + cross-server tool overlap reporting (M3 Q1)。
//!
//! 形状沿用 `mcpServers.json`：顶层对象，键为 server 名，值含
//! `transport`（`stdio` | `streamable_http`，也接受 `streamable-http`）与
//! `command`（stdio 字符串数组）或 `url`（http）。缺失/未知 → `Err` 消息含
//! 条目名与原因（fail-closed，CLAUDE.md MCP 集成契约）。
//!
//! 回退链（默认文件名 `mcpServers.json` 不存在时）：
//! `~/.trace32-agent/config.json` 的 `mcp` 段 → `~/.trace32-agent/mcpServers.json`。

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use crate::config::Config;
use crate::config_json::{self, ConfigMcpEntry};
use crate::mcp::Error;

/// MCP server transport kind。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    Stdio,
    StreamableHttp,
}

/// One parsed `mcpServers.json` entry。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub name: String,
    pub transport: Transport,
    /// `stdio`: spawn command（`command[0]` + 参数）。`streamable_http` 为空。
    pub command: Vec<String>,
    /// `streamable_http`: 已运行 server 的 URL。`stdio` 为 `None`。
    pub url: Option<String>,
    /// `stdio`: 追加/覆盖给子进程的环境变量。
    pub env: BTreeMap<String, String>,
    /// `streamable_http`: 请求头（当前 transport 未启用，保留解析）。
    pub headers: BTreeMap<String, String>,
}

fn string_map(entry: &serde_json::Map<String, Value>, key: &str) -> BTreeMap<String, String> {
    entry
        .get(key)
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_servers_file(path: &Path) -> Result<Vec<ServerConfig>, Error> {
    let raw = std::fs::read_to_string(path).map_err(|source| Error::Read {
        path: path.display().to_string(),
        source,
    })?;
    let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let root: Value = serde_json::from_str(text).map_err(|source| Error::InvalidJson {
        path: path.display().to_string(),
        source,
    })?;
    let root_obj = root.as_object().ok_or_else(|| Error::RootNotObject {
        path: path.display().to_string(),
    })?;
    let obj = match root_obj.get("mcpServers") {
        Some(Value::Object(inner)) => inner,
        Some(_) => {
            return Err(Error::RootNotObject {
                path: path.display().to_string(),
            });
        }
        None => root_obj,
    };

    let mut out = Vec::new();
    for (name, value) in obj {
        let entry = value.as_object().ok_or_else(|| Error::EntryNotObject {
            path: path.display().to_string(),
            name: name.clone(),
        })?;
        let name = name.clone();
        match entry.get("transport").and_then(|t| t.as_str()) {
            Some("stdio") => {
                let cmd = entry
                    .get("command")
                    .and_then(|c| c.as_array())
                    .ok_or_else(|| Error::StdioNeedsCommand {
                        path: path.display().to_string(),
                        name: name.clone(),
                    })?;
                let command = cmd
                    .iter()
                    .map(|c| c.as_str().map(str::to_string))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| Error::CommandNotStrings {
                        path: path.display().to_string(),
                        name: name.clone(),
                    })?;
                if command.is_empty() {
                    return Err(Error::CommandEmpty {
                        path: path.display().to_string(),
                        name: name.clone(),
                    });
                }
                let mut env = string_map(entry, "env");
                if env.is_empty() {
                    env = string_map(entry, "environment");
                }
                out.push(ServerConfig {
                    name,
                    transport: Transport::Stdio,
                    command,
                    url: None,
                    env,
                    headers: BTreeMap::new(),
                });
            }
            Some("streamable_http") | Some("streamable-http") => {
                let url = entry
                    .get("url")
                    .and_then(|u| u.as_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Error::HttpNeedsUrl {
                        path: path.display().to_string(),
                        name: name.clone(),
                    })?;
                out.push(ServerConfig {
                    name,
                    transport: Transport::StreamableHttp,
                    command: Vec::new(),
                    url: Some(url.to_string()),
                    env: BTreeMap::new(),
                    headers: string_map(entry, "headers"),
                });
            }
            Some(other) => {
                return Err(Error::UnknownTransport {
                    path: path.display().to_string(),
                    name: name.clone(),
                    transport: other.to_string(),
                });
            }
            None => {
                return Err(Error::MissingTransport {
                    path: path.display().to_string(),
                    name: name.clone(),
                });
            }
        }
    }
    Ok(out)
}

/// Parse `mcpServers.json`（不注入 home 回退；`HOME` 不存在视为无用户配置）。
pub fn parse_servers(path: &Path) -> Result<Vec<ServerConfig>, Error> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| Path::new("").to_path_buf());
    parse_servers_with_home(path, &home)
}

/// Parse `mcpServers.json`，按回退链：给定文件存在则用它；否则仅当文件名是
/// 默认 `mcpServers.json` 时尝试 config.json `mcp` 段、再试
/// `~/.trace32-agent/mcpServers.json`；否则报原路径读取失败。
pub fn parse_servers_with_home(path: &Path, home: &Path) -> Result<Vec<ServerConfig>, Error> {
    if path.exists() {
        return parse_servers_file(path);
    }
    if path.file_name().and_then(|n| n.to_str()) == Some("mcpServers.json") {
        let cfg = config_json::load_config_json(home);
        if let Some(entries) = config_json::mcp_servers_from_config(&cfg) {
            return Ok(entries.into_iter().map(server_from_config_entry).collect());
        }
        let user_path = home.join(".trace32-agent").join("mcpServers.json");
        if user_path.exists() {
            return parse_servers_file(&user_path);
        }
    }
    parse_servers_file(path)
}

fn server_from_config_entry(entry: ConfigMcpEntry) -> ServerConfig {
    match entry {
        ConfigMcpEntry::Stdio {
            name,
            command,
            args,
            env,
        } => {
            let mut cmd = Vec::with_capacity(args.len() + 1);
            cmd.push(command);
            cmd.extend(args);
            ServerConfig {
                name,
                transport: Transport::Stdio,
                command: cmd,
                url: None,
                env,
                headers: BTreeMap::new(),
            }
        }
        ConfigMcpEntry::Remote { name, url, headers } => ServerConfig {
            name,
            transport: Transport::StreamableHttp,
            command: Vec::new(),
            url: Some(url),
            env: BTreeMap::new(),
            headers,
        },
    }
}

/// 为 stdio server 合并连接默认环境变量（不覆盖显式配置）：
/// `T32_HOST`、`T32_PORT`、`T32SYS`、`T32_SYS`，以及可选的 `T32_HINTS`。
pub fn apply_connection_env_defaults(servers: &mut [ServerConfig], settings: &Config) {
    for server in servers {
        if !matches!(server.transport, Transport::Stdio) {
            continue;
        }
        let defaults = [
            ("T32_HOST", settings.host.clone()),
            ("T32_PORT", settings.port.to_string()),
            // F15: broker 也读 T32_PROTOCOL（缺省 TCP）；不注入则非 TCP
            // 链路静默回退，两端都无告警。显式 env 值优先（entry().or_insert）。
            ("T32_PROTOCOL", settings.protocol.clone()),
            ("T32SYS", settings.t32sys.display().to_string()),
            ("T32_SYS", settings.t32sys.display().to_string()),
        ];
        for (k, v) in defaults {
            server.env.entry(k.to_string()).or_insert(v);
        }
        if let Some(hints) = &settings.hints {
            server
                .env
                .entry("T32_HINTS".to_string())
                .or_insert_with(|| hints.display().to_string());
        }
    }
}

/// Cross-server tool overlap: (tool name, servers exposing it) for tools
/// exposed by **more than one** server, sorted by tool name then server name
/// (BTreeMap order). Empty = no overlap。
pub fn overlap_report(tool_lists: &BTreeMap<String, Vec<String>>) -> Vec<(String, Vec<String>)> {
    let mut tool_to_servers: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (server, tools) in tool_lists {
        for tool in tools {
            tool_to_servers
                .entry(tool.as_str())
                .or_default()
                .push(server.as_str());
        }
    }
    tool_to_servers
        .into_iter()
        .filter(|(_, servers)| servers.len() > 1)
        .map(|(tool, servers)| {
            (
                tool.to_string(),
                servers.into_iter().map(str::to_string).collect(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests;
