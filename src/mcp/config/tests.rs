//! `mcp::config` 的测试（Backend Modularization Task 5：从 `mcp/config.rs` 的
//! `mod tests` 搬出，断言逐字不变）。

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
