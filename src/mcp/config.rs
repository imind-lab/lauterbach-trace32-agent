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

fn parse_servers_file(path: &Path) -> Result<Vec<ServerConfig>, String> {
    let raw =
        std::fs::read_to_string(path).map_err(|e| format!("{}: 读取失败: {e}", path.display()))?;
    let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let root: Value =
        serde_json::from_str(text).map_err(|e| format!("{}: 无效 JSON: {e}", path.display()))?;
    let root_obj = root
        .as_object()
        .ok_or_else(|| format!("{}: 顶层必须是对象", path.display()))?;
    let obj = match root_obj.get("mcpServers") {
        Some(Value::Object(inner)) => inner,
        Some(_) => return Err(format!("{}: 顶层必须是对象", path.display())),
        None => root_obj,
    };

    let mut out = Vec::new();
    for (name, value) in obj {
        let entry = value
            .as_object()
            .ok_or_else(|| format!("{}: 条目 {name} 必须是对象", path.display()))?;
        let name = name.clone();
        match entry.get("transport").and_then(|t| t.as_str()) {
            Some("stdio") => {
                let cmd = entry
                    .get("command")
                    .and_then(|c| c.as_array())
                    .ok_or_else(|| {
                        format!(
                            "{}: 条目 {name}: stdio 需要 command 字符串数组",
                            path.display()
                        )
                    })?;
                let command = cmd
                    .iter()
                    .map(|c| c.as_str().map(str::to_string))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| {
                        format!("{}: 条目 {name}: command 元素必须是字符串", path.display())
                    })?;
                if command.is_empty() {
                    return Err(format!("{}: 条目 {name}: command 不能为空", path.display()));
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
                    .ok_or_else(|| {
                        format!(
                            "{}: 条目 {name}: streamable_http 需要非空 url",
                            path.display()
                        )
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
                return Err(format!(
                    "{}: 条目 {name}: 未知 transport {other}",
                    path.display()
                ));
            }
            None => {
                return Err(format!(
                    "{}: 条目 {name}: 缺 transport 字段",
                    path.display()
                ));
            }
        }
    }
    Ok(out)
}

/// Parse `mcpServers.json`（不注入 home 回退；`HOME` 不存在视为无用户配置）。
pub fn parse_servers(path: &Path) -> Result<Vec<ServerConfig>, String> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| Path::new("").to_path_buf());
    parse_servers_with_home(path, &home)
}

/// Parse `mcpServers.json`，按回退链：给定文件存在则用它；否则仅当文件名是
/// 默认 `mcpServers.json` 时尝试 config.json `mcp` 段、再试
/// `~/.trace32-agent/mcpServers.json`；否则报原路径读取失败。
pub fn parse_servers_with_home(path: &Path, home: &Path) -> Result<Vec<ServerConfig>, String> {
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
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::fs;

    #[test]
    fn parse_both_transports() {
        let tmp = std::env::temp_dir().join(format!("mcp1_{}", std::process::id()));
        fs::create_dir_all(&tmp).unwrap();
        let p = tmp.join("mcpServers.json");
        fs::write(
            &p,
            r#"{
              "broker-stdio": { "transport": "stdio", "command": ["t32-mcp", "--serve"] },
              "broker-http": { "transport": "streamable_http", "url": "http://127.0.0.1:8931/mcp" }
            }"#,
        )
        .unwrap();
        let s = parse_servers(&p).unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].name, "broker-stdio");
        assert!(matches!(s[0].transport, Transport::Stdio));
        assert_eq!(s[0].command, vec!["t32-mcp", "--serve"]);
        assert!(matches!(s[1].transport, Transport::StreamableHttp));
        assert_eq!(s[1].url.as_deref(), Some("http://127.0.0.1:8931/mcp"));
        fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn parse_rejects_bad_configs() {
        let tmp = std::env::temp_dir().join(format!("mcp2_{}", std::process::id()));
        fs::create_dir_all(&tmp).unwrap();

        // 文件缺失 → Err 消息含路径
        let e = parse_servers(&tmp.join("nope.json")).unwrap_err();
        assert!(e.contains("nope.json"), "缺路径名: {e}");

        // JSON 坏
        let bad = tmp.join("bad.json");
        fs::write(&bad, "{ not json").unwrap();
        let e = parse_servers(&bad).unwrap_err();
        assert!(e.contains("bad.json") && e.contains("JSON"), "坏 JSON: {e}");

        // 顶层非对象
        let arr = tmp.join("arr.json");
        fs::write(&arr, "[1,2]").unwrap();
        let e = parse_servers(&arr).unwrap_err();
        assert!(e.contains("对象"), "顶层类型: {e}");

        // transport 未知
        let unk = tmp.join("unk.json");
        fs::write(&unk, r#"{"s": {"transport": "carrier_pigeon"}}"#).unwrap();
        let e = parse_servers(&unk).unwrap_err();
        assert!(e.contains("carrier_pigeon"), "未知 transport: {e}");

        // stdio 缺 command
        let nc = tmp.join("nocommand.json");
        fs::write(&nc, r#"{"s": {"transport": "stdio"}}"#).unwrap();
        let e = parse_servers(&nc).unwrap_err();
        assert!(e.contains("command"), "缺 command: {e}");

        // stdio command 空数组
        let ec = tmp.join("emptycmd.json");
        fs::write(&ec, r#"{"s": {"transport": "stdio", "command": []}}"#).unwrap();
        let e = parse_servers(&ec).unwrap_err();
        assert!(e.contains("command"), "空 command: {e}");

        // streamable_http 缺 url
        let nu = tmp.join("nourl.json");
        fs::write(&nu, r#"{"s": {"transport": "streamable_http"}}"#).unwrap();
        let e = parse_servers(&nu).unwrap_err();
        assert!(e.contains("url"), "缺 url: {e}");

        fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn fallback_chain_config_json_then_home_file() {
        let base = std::env::temp_dir().join(format!(
            "mcp3_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cwd = base.join("cwd");
        let home = base.join("home");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(home.join(".trace32-agent")).unwrap();
        let path = cwd.join("mcpServers.json");

        // 1) config.json mcp 段优先
        fs::write(
            home.join(".trace32-agent/config.json"),
            r#"{
              "mcp": {
                "fromcfg": {"type": "local", "command": ["broker", "--a"], "environment": {"K": "V"}}
              }
            }"#,
        )
        .unwrap();
        fs::write(
            home.join(".trace32-agent/mcpServers.json"),
            r#"{"fromhome": {"transport": "stdio", "command": ["other"]}}"#,
        )
        .unwrap();
        let s = parse_servers_with_home(&path, &home).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].name, "fromcfg");
        assert_eq!(s[0].command, vec!["broker", "--a"]);
        assert_eq!(s[0].env.get("K").map(String::as_str), Some("V"));

        // 2) config.json 空 mcp 段也停止回退
        fs::write(home.join(".trace32-agent/config.json"), r#"{"mcp": {}}"#).unwrap();
        assert!(parse_servers_with_home(&path, &home).unwrap().is_empty());

        // 3) config.json 无 mcp → ~/.trace32-agent/mcpServers.json（含 BOM 与 mcpServers 包装）
        fs::write(home.join(".trace32-agent/config.json"), r#"{}"#).unwrap();
        fs::write(
            home.join(".trace32-agent/mcpServers.json"),
            "\u{feff}{\"mcpServers\":{\"fromhome\":{\"transport\":\"stdio\",\"command\":[\"other\"],\"env\":{\"X\":\"1\"}}}}",
        )
        .unwrap();
        let s = parse_servers_with_home(&path, &home).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].name, "fromhome");
        assert_eq!(s[0].env.get("X").map(String::as_str), Some("1"));

        // 4) 两者都无 → 原路径错误；非默认文件名缺文件不回退
        fs::remove_file(home.join(".trace32-agent/mcpServers.json")).unwrap();
        let e = parse_servers_with_home(&path, &home).unwrap_err();
        assert!(e.contains(&path.display().to_string()), "{e}");
        fs::write(
            home.join(".trace32-agent/mcpServers.json"),
            r#"{"fromhome": {"transport": "stdio", "command": ["other"]}}"#,
        )
        .unwrap();
        let other = cwd.join("custom.json");
        let e2 = parse_servers_with_home(&other, &home).unwrap_err();
        assert!(e2.contains("custom.json"), "{e2}");

        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn connection_env_defaults_do_not_override_explicit() {
        let tmp = std::env::temp_dir().join(format!("mcp4_{}", std::process::id()));
        fs::create_dir_all(&tmp).unwrap();
        let mut settings = crate::config::load(&|_| None, &tmp, &tmp).unwrap();
        settings.host = "1.2.3.4".into();
        settings.port = 23456;
        settings.t32sys = std::path::PathBuf::from("/opt/t32");
        settings.hints = Some(std::path::PathBuf::from("/hints"));
        let mut servers = vec![ServerConfig {
            name: "s".into(),
            transport: Transport::Stdio,
            command: vec!["x".into()],
            url: None,
            env: BTreeMap::from([("T32_HOST".into(), "explicit".into())]),
            headers: BTreeMap::new(),
        }];
        apply_connection_env_defaults(&mut servers, &settings);
        assert_eq!(
            servers[0].env.get("T32_HOST").map(String::as_str),
            Some("explicit")
        );
        assert_eq!(
            servers[0].env.get("T32_PORT").map(String::as_str),
            Some("23456")
        );
        assert_eq!(
            servers[0].env.get("T32SYS").map(String::as_str),
            Some("/opt/t32")
        );
        assert_eq!(
            servers[0].env.get("T32_SYS").map(String::as_str),
            Some("/opt/t32")
        );
        assert_eq!(
            servers[0].env.get("T32_HINTS").map(String::as_str),
            Some("/hints")
        );
        fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn overlap_report_lists_shared_tools() {
        let mut m = BTreeMap::new();
        m.insert("A".into(), vec!["get_state".into(), "read_memory".into()]);
        m.insert(
            "B".into(),
            vec!["get_state".into(), "write_register".into()],
        );
        let r = overlap_report(&m);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, "get_state");
        assert_eq!(r[0].1, vec!["A", "B"]); // 排序稳定

        // 仅一个 server → 无重叠
        let mut one = BTreeMap::new();
        one.insert("A".into(), vec!["get_state".into()]);
        assert!(overlap_report(&one).is_empty());

        // 零重叠 → 空
        let mut none = BTreeMap::new();
        none.insert("A".into(), vec!["a".into()]);
        none.insert("B".into(), vec!["b".into()]);
        assert!(overlap_report(&none).is_empty());
    }
}
