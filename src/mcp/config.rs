//! `mcpServers.json` parsing + cross-server tool overlap reporting (M3 Q1)。
//!
//! 形状沿用参考项目的 `mcpServers.json`：顶层对象，键为 server 名，值含
//! `transport`（`stdio` | `streamable_http`，也接受 `streamable-http`）与
//! `command`（stdio 字符串数组）或 `url`（http）。缺失/未知 → `Err` 消息含
//! 条目名与原因（fail-closed，CLAUDE.md MCP 集成契约）。

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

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
}

/// Parse `mcpServers.json`. Entry order follows the file (serde_json
/// `preserve_order`), which the tests pin.
pub fn parse_servers(path: &Path) -> Result<Vec<ServerConfig>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("{}: 读取失败: {e}", path.display()))?;
    let root: Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: 无效 JSON: {e}", path.display()))?;
    let obj = root
        .as_object()
        .ok_or_else(|| format!("{}: 顶层必须是对象", path.display()))?;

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
                out.push(ServerConfig {
                    name,
                    transport: Transport::Stdio,
                    command,
                    url: None,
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
