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

/// **冻结（Task 5 Step 1）**：`mcpServers.json` 解析错误的 `Display` 逐字节。
///
/// 这些串经 `agent/events/runtime.rs` 的 `MCP 配置加载失败：{e}` 包装后成为
/// `ensure_runtime` 的 `Err`，最终落在 `❌ agent 启动失败：{err}` part 文本上
/// （用户在 TUI 里看到的就是这串）。Task 5 把它们从 `format!` 搬进
/// `thiserror` 的 `#[error("...")]` 模板 —— 两处字面量，漂移无人察觉。
/// `parse_rejects_bad_configs` 只断言 `contains`，抓不到路径/冒号/空格的漂移。
#[test]
fn error_text_parse_failures_are_byte_frozen() {
    let tmp = std::env::temp_dir().join(format!(
        "mcp_frozen_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&tmp).unwrap();
    let p = |name: &str| tmp.join(name);

    // 文件缺失：`{path}: 读取失败: {io}`
    let e = parse_servers(&p("nope.json")).unwrap_err().to_string();
    assert!(
        e.starts_with(&format!("{}: 读取失败: ", p("nope.json").display())),
        "{e}"
    );

    // 坏 JSON：`{path}: 无效 JSON: {serde}`
    fs::write(p("bad.json"), "{ not json").unwrap();
    let e = parse_servers(&p("bad.json")).unwrap_err().to_string();
    assert!(
        e.starts_with(&format!("{}: 无效 JSON: ", p("bad.json").display())),
        "{e}"
    );

    // 顶层非对象：`{path}: 顶层必须是对象`（完整串，无后缀）
    fs::write(p("arr.json"), "[1,2]").unwrap();
    assert_eq!(
        parse_servers(&p("arr.json")).unwrap_err().to_string(),
        format!("{}: 顶层必须是对象", p("arr.json").display())
    );

    // 条目非对象
    fs::write(p("entry.json"), r#"{"s": 5}"#).unwrap();
    assert_eq!(
        parse_servers(&p("entry.json")).unwrap_err().to_string(),
        format!("{}: 条目 s 必须是对象", p("entry.json").display())
    );

    // 未知 transport
    fs::write(p("unk.json"), r#"{"s": {"transport": "carrier_pigeon"}}"#).unwrap();
    assert_eq!(
        parse_servers(&p("unk.json")).unwrap_err().to_string(),
        format!(
            "{}: 条目 s: 未知 transport carrier_pigeon",
            p("unk.json").display()
        )
    );

    // 缺 transport
    fs::write(p("notransport.json"), r#"{"s": {"command": ["x"]}}"#).unwrap();
    assert_eq!(
        parse_servers(&p("notransport.json"))
            .unwrap_err()
            .to_string(),
        format!(
            "{}: 条目 s: 缺 transport 字段",
            p("notransport.json").display()
        )
    );

    // stdio 缺 command
    fs::write(p("nocommand.json"), r#"{"s": {"transport": "stdio"}}"#).unwrap();
    assert_eq!(
        parse_servers(&p("nocommand.json")).unwrap_err().to_string(),
        format!(
            "{}: 条目 s: stdio 需要 command 字符串数组",
            p("nocommand.json").display()
        )
    );

    // command 元素非字符串
    fs::write(
        p("badcmd.json"),
        r#"{"s": {"transport": "stdio", "command": ["ok", 1]}}"#,
    )
    .unwrap();
    assert_eq!(
        parse_servers(&p("badcmd.json")).unwrap_err().to_string(),
        format!(
            "{}: 条目 s: command 元素必须是字符串",
            p("badcmd.json").display()
        )
    );

    // command 空数组
    fs::write(
        p("emptycmd.json"),
        r#"{"s": {"transport": "stdio", "command": []}}"#,
    )
    .unwrap();
    assert_eq!(
        parse_servers(&p("emptycmd.json")).unwrap_err().to_string(),
        format!("{}: 条目 s: command 不能为空", p("emptycmd.json").display())
    );

    // streamable_http 缺 url
    fs::write(
        p("nourl.json"),
        r#"{"s": {"transport": "streamable_http"}}"#,
    )
    .unwrap();
    assert_eq!(
        parse_servers(&p("nourl.json")).unwrap_err().to_string(),
        format!(
            "{}: 条目 s: streamable_http 需要非空 url",
            p("nourl.json").display()
        )
    );

    fs::remove_dir_all(&tmp).ok();
}

#[test]
fn parse_rejects_bad_configs() {
    let tmp = std::env::temp_dir().join(format!("mcp2_{}", std::process::id()));
    fs::create_dir_all(&tmp).unwrap();

    // 文件缺失 → Err 消息含路径
    let e = parse_servers(&tmp.join("nope.json"))
        .unwrap_err()
        .to_string();
    assert!(e.contains("nope.json"), "缺路径名: {e}");

    // JSON 坏
    let bad = tmp.join("bad.json");
    fs::write(&bad, "{ not json").unwrap();
    let e = parse_servers(&bad).unwrap_err().to_string();
    assert!(e.contains("bad.json") && e.contains("JSON"), "坏 JSON: {e}");

    // 顶层非对象
    let arr = tmp.join("arr.json");
    fs::write(&arr, "[1,2]").unwrap();
    let e = parse_servers(&arr).unwrap_err().to_string();
    assert!(e.contains("对象"), "顶层类型: {e}");

    // transport 未知
    let unk = tmp.join("unk.json");
    fs::write(&unk, r#"{"s": {"transport": "carrier_pigeon"}}"#).unwrap();
    let e = parse_servers(&unk).unwrap_err().to_string();
    assert!(e.contains("carrier_pigeon"), "未知 transport: {e}");

    // stdio 缺 command
    let nc = tmp.join("nocommand.json");
    fs::write(&nc, r#"{"s": {"transport": "stdio"}}"#).unwrap();
    let e = parse_servers(&nc).unwrap_err().to_string();
    assert!(e.contains("command"), "缺 command: {e}");

    // stdio command 空数组
    let ec = tmp.join("emptycmd.json");
    fs::write(&ec, r#"{"s": {"transport": "stdio", "command": []}}"#).unwrap();
    let e = parse_servers(&ec).unwrap_err().to_string();
    assert!(e.contains("command"), "空 command: {e}");

    // streamable_http 缺 url
    let nu = tmp.join("nourl.json");
    fs::write(&nu, r#"{"s": {"transport": "streamable_http"}}"#).unwrap();
    let e = parse_servers(&nu).unwrap_err().to_string();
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
    let e = parse_servers_with_home(&path, &home)
        .unwrap_err()
        .to_string();
    assert!(e.contains(&path.display().to_string()), "{e}");
    fs::write(
        home.join(".trace32-agent/mcpServers.json"),
        r#"{"fromhome": {"transport": "stdio", "command": ["other"]}}"#,
    )
    .unwrap();
    let other = cwd.join("custom.json");
    let e2 = parse_servers_with_home(&other, &home)
        .unwrap_err()
        .to_string();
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
    settings.protocol = "GPIB".into();
    settings.t32sys = std::path::PathBuf::from("/opt/t32");
    settings.hints = Some(std::path::PathBuf::from("/hints"));
    let mut servers = vec![ServerConfig {
        name: "s".into(),
        transport: Transport::Stdio,
        command: vec!["x".into()],
        url: None,
        env: BTreeMap::from([
            ("T32_HOST".into(), "explicit".into()),
            ("T32_PROTOCOL".into(), "explicit-proto".into()),
        ]),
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
    // F15: T32_PROTOCOL 也必须注入（改前只注入 host/port/t32sys，broker 永远拿
    // 不到协议设置，非 TCP 链路静默回退 TCP）。显式值不被覆盖。
    assert_eq!(
        servers[0].env.get("T32_PROTOCOL").map(String::as_str),
        Some("explicit-proto")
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

/// F15 另一半：server 未显式给 `T32_PROTOCOL` 时，缺省值（config 默认 `TCP`、
/// 或如上测试被改写的值）必须被注入——否则非 TCP 用户设了 `T32_PROTOCOL`
/// 环境变量后端解析了、存了，spawn broker 时却不带它。
#[test]
fn connection_env_injects_protocol_when_absent() {
    let tmp = std::env::temp_dir().join(format!("mcp5_{}", std::process::id()));
    fs::create_dir_all(&tmp).unwrap();
    let mut settings = crate::config::load(&|_| None, &tmp, &tmp).unwrap();
    settings.protocol = "USB".into();
    let mut servers = vec![ServerConfig {
        name: "s".into(),
        transport: Transport::Stdio,
        command: vec!["x".into()],
        url: None,
        env: BTreeMap::new(),
        headers: BTreeMap::new(),
    }];
    apply_connection_env_defaults(&mut servers, &settings);
    assert_eq!(
        servers[0].env.get("T32_PROTOCOL").map(String::as_str),
        Some("USB")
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
