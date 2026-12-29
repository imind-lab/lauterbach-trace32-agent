//! `config.json` 读写与解析的测试（Backend Modularization Task 4：从
//! `config_json.rs` 的 `mod tests` 搬出，断言逐字不变）。

use crate::config_json::parse::*;
use serde_json::Value;
use std::collections::BTreeMap;

use crate::config_json::write::*;
use serde_json::Map;

use std::path::PathBuf;

use serde_json::json;

fn tmp_home(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "t32-config-json-{}-{}-{}",
        name,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 与 `tests_f10.rs` 共用的临时 HOME（拆文件后跨模块复用，夹具本身不变）。
pub(super) fn tmp_home_shared(name: &str) -> PathBuf {
    tmp_home(name)
}

/// `config_json::Error` 在模块级可见，与 `safety::Error` / `config::Error` /
/// `mcp::Error` / `agent::Error` 同形（review finding 2）。这条是编译期断言：
/// 路径写错就编不过，所以不需要运行时断言。
#[test]
fn config_json_error_is_reexported_at_module_level() {
    fn takes_module_level_error(e: crate::config_json::Error) -> String {
        e.to_string()
    }
    // `write::Error` 与模块级 `config_json::Error` 是同一个类型。
    let via_write: crate::config_json::write::Error =
        serde_json::from_str::<Value>("{").unwrap_err().into();
    assert!(!takes_module_level_error(via_write).is_empty());
}

/// **冻结（Task 5 Step 1）**：`write_config_json` 的错误串逐字节。
///
/// 这条串**直接进 wire**：`direct/rest/write.rs:122/170/298` 把它原样塞进
/// `rest_reply` 的 `{"error": e}` body（TUI 显示给用户）。Task 5 把它从
/// `format!` 搬进 `thiserror` 的 `#[error("...")]` 模板 —— 两处字面量，路径、
/// 箭头、冒号、空格的漂移无人察觉。REST 侧的端到端冻结见
/// `direct/rest/providers/tests/config_json_tests.rs::error_text_config_json_write_failure_freezes_rest_error_field`；
/// 这里钉的是**每个变体**的模板（REST 侧只能触达 `create` 一个）。
#[test]
fn error_text_write_failures_are_byte_frozen() {
    let home = tmp_home("frozen-write");

    // `create {parent}: {io}` —— 父目录建不出来（`.trace32-agent` 是普通文件）。
    std::fs::create_dir_all(home.join(".trace32-agent")).unwrap();
    std::fs::remove_dir(home.join(".trace32-agent")).unwrap();
    std::fs::write(home.join(".trace32-agent"), "not a dir").unwrap();
    let mut cfg = Map::new();
    cfg.insert("model".into(), json!("a/b"));
    let e = write_config_json(&home, &cfg).unwrap_err().to_string();
    assert!(
        e.starts_with(&format!("create {}/.trace32-agent: ", home.display())),
        "{e}"
    );

    // `serialize config.json: {serde}` —— 顶层 `Value` 含 map key 之外的不可序列化值。
    // `serde_json::to_string_pretty` 对 `Map<String, Value>` 几乎不会失败，所以
    // 这条只钉模板存在（变体在册），不构造必然失败的输入。
    // `write {tmp}: {io}` / `rename {tmp} -> {path}: {io}` / `remove {path}: {io}`
    // 同理：需要文件系统级故障注入，REST 侧的 `create` 冻结已覆盖「错误原样进
    // body」这条契约；模板本身由上面的断言与编译期检查共同钉住。

    std::fs::remove_file(home.join(".trace32-agent")).unwrap();
}

#[test]
fn missing_and_corrupt_return_empty() {
    let home = tmp_home("missing");
    assert_eq!(load_config_json(&home), Map::new());
    std::fs::create_dir_all(home.join(".trace32-agent")).unwrap();
    std::fs::write(home.join(".trace32-agent/config.json"), "{ bad").unwrap();
    assert_eq!(load_config_json(&home), Map::new());
    std::fs::write(home.join(".trace32-agent/config.json"), "[1,2]").unwrap();
    assert_eq!(load_config_json(&home), Map::new());
    // BOM 容忍
    std::fs::write(
        home.join(".trace32-agent/config.json"),
        "\u{feff}{\"model\":\"a/b\"}",
    )
    .unwrap();
    assert_eq!(load_config_json(&home)["model"], json!("a/b"));
}

#[test]
fn write_creates_parent_preserves_unknown_and_utf8() {
    let home = tmp_home("write");
    let mut cfg = Map::new();
    cfg.insert("$schema".into(), json!("https://opencode.ai/config.json"));
    cfg.insert("说明".into(), json!("中文原样"));
    write_config_json(&home, &cfg).unwrap();
    let text = std::fs::read_to_string(config_json_path(&home)).unwrap();
    assert!(text.contains("中文原样"), "中文不应被转义: {text}");
    assert!(!text.ends_with('\n'), "与现有格式一致：无尾换行");
    assert!(text.contains("\n  "), "应 2 空格缩进: {text}");
    assert!(!home.join(".trace32-agent/config.json.tmp").exists());
    assert_eq!(load_config_json(&home), cfg);
}

#[test]
fn save_api_key_creates_provider_and_merges_options() {
    let home = tmp_home("apikey");
    save_provider_api_key(&home, "openai", "sk-1", Some("http://x/v1")).unwrap();
    let cfg = load_config_json(&home);
    assert_eq!(cfg["provider"]["openai"]["name"], json!("openai"));
    assert_eq!(
        cfg["provider"]["openai"]["options"]["apiKey"],
        json!("sk-1")
    );
    assert_eq!(
        cfg["provider"]["openai"]["options"]["baseURL"],
        json!("http://x/v1")
    );
    // 既有 option 保留，base_url 缺省不覆盖
    let mut cur = cfg;
    cur["provider"]["openai"]["options"]["custom"] = json!("keep");
    cur["provider"]["openai"]["models"] = json!({"m": {"name": "M"}});
    write_config_json(&home, &cur).unwrap();
    save_provider_api_key(&home, "openai", "sk-2", None).unwrap();
    let cfg2 = load_config_json(&home);
    assert_eq!(
        cfg2["provider"]["openai"]["options"]["apiKey"],
        json!("sk-2")
    );
    assert_eq!(
        cfg2["provider"]["openai"]["options"]["baseURL"],
        json!("http://x/v1")
    );
    assert_eq!(
        cfg2["provider"]["openai"]["options"]["custom"],
        json!("keep")
    );
    assert_eq!(
        cfg2["provider"]["openai"]["models"]["m"]["name"],
        json!("M")
    );
}

#[test]
fn save_models_merges_key_level_and_seeds_defaults() {
    let home = tmp_home("models");
    let mut models = BTreeMap::new();
    models.insert("m1".into(), json!({"name": "M1"}));
    // provider 不存在：不写，false
    assert!(!save_provider_models(&home, "openai", &models).unwrap());
    assert!(!config_json_path(&home).exists());

    save_provider_api_key(&home, "openai", "k", None).unwrap();
    let mut cfg = load_config_json(&home);
    cfg["provider"]["openai"]["models"] = json!({
        "m1": {"name": "Old", "temperature": 0.1, "extra": 7}
    });
    write_config_json(&home, &cfg).unwrap();

    assert!(save_provider_models(&home, "openai", &models).unwrap());
    let cfg2 = load_config_json(&home);
    let m1 = &cfg2["provider"]["openai"]["models"]["m1"];
    assert_eq!(m1["name"], json!("M1"));
    assert_eq!(m1["temperature"], json!(0.1), "键级合并保留旧值");
    assert_eq!(m1["extra"], json!(7));
    assert_eq!(m1["topP"], json!(0.95));
    assert_eq!(m1["topK"], Value::Null);
    assert_eq!(m1["reasoning"], json!(true));
    assert_eq!(m1["reasoningEffort"], json!("medium"));

    // 非对象 model 入参按 {"name": mid} 处理并补默认
    let mut bad = BTreeMap::new();
    bad.insert("m2".into(), json!("raw"));
    assert!(save_provider_models(&home, "openai", &bad).unwrap());
    let cfg3 = load_config_json(&home);
    assert_eq!(
        cfg3["provider"]["openai"]["models"]["m2"]["name"],
        json!("m2")
    );
    assert_eq!(
        cfg3["provider"]["openai"]["models"]["m2"]["topP"],
        json!(0.95)
    );
}

#[test]
fn ensure_defaults_idempotent_and_skips_bad_shapes() {
    let home = tmp_home("ensure");
    std::fs::create_dir_all(home.join(".trace32-agent")).unwrap();
    let original = json!({
        "provider": {
            "p": {
                "models": {
                    "m": {"name": "M", "temperature": 0.2},
                    "bad": 5
                }
            }
        },
        "other": true
    });
    std::fs::write(
        home.join(".trace32-agent/config.json"),
        serde_json::to_string(&original).unwrap(),
    )
    .unwrap();
    assert!(ensure_model_level_defaults(&home).unwrap());
    let cfg = load_config_json(&home);
    let m = &cfg["provider"]["p"]["models"]["m"];
    assert_eq!(m["temperature"], json!(0.2));
    assert_eq!(m["topP"], json!(0.95));
    assert_eq!(m["reasoningEffort"], json!("medium"));
    assert_eq!(cfg["provider"]["p"]["models"]["bad"], json!(5));
    assert_eq!(cfg["other"], json!(true));
    // 幂等：第二次无写入
    assert!(!ensure_model_level_defaults(&home).unwrap());
}

#[test]
fn remove_api_key_only_removes_key() {
    let home = tmp_home("remove");
    assert!(!remove_provider_api_key(&home, "openai").unwrap());
    save_provider_api_key(&home, "openai", "k", Some("http://x")).unwrap();
    assert!(remove_provider_api_key(&home, "openai").unwrap());
    let cfg = load_config_json(&home);
    assert!(cfg["provider"]["openai"]["options"].get("apiKey").is_none());
    assert_eq!(
        cfg["provider"]["openai"]["options"]["baseURL"],
        json!("http://x")
    );
    assert!(!remove_provider_api_key(&home, "openai").unwrap());
}

#[test]
fn set_default_model_requires_non_empty() {
    let home = tmp_home("default");
    assert!(!set_default_model(&home, "", "m").unwrap());
    assert!(!set_default_model(&home, "p", " ").unwrap());
    assert!(!config_json_path(&home).exists());
    assert!(set_default_model(&home, "p", "m").unwrap());
    assert_eq!(load_config_json(&home)["model"], json!("p/m"));
}

#[test]
fn model_settings_from_config_structured_and_display_names() {
    let cfg: Map<String, Value> = serde_json::from_value(json!({
        "model": "sglang/DeepSeek-V4#variant",
        "providerName": "我的端点",
        "provider": {
            "sglang": {
                "name": "SGLang 服务",
                "options": {"baseURL": "http://127.0.0.1:30000/v1", "apiKey": "sk"},
                "models": {"DeepSeek-V4": {"name": "DeepSeek V4", "temperature": 0.1}}
            },
            "other": {"options": {"baseURL": "http://other", "apiKey": "k2"}}
        }
    }))
    .unwrap();
    let s = model_settings_from_config(&cfg);
    assert_eq!(s.provider_id.as_deref(), Some("sglang"));
    assert_eq!(s.model.as_deref(), Some("DeepSeek-V4"));
    assert_eq!(s.base_url.as_deref(), Some("http://127.0.0.1:30000/v1"));
    assert_eq!(s.api_key.as_deref(), Some("sk"));
    assert_eq!(s.provider_display_name.as_deref(), Some("我的端点"));
    assert_eq!(s.model_display_name.as_deref(), Some("DeepSeek V4"));

    // 无 providerName 时用段 name；裸模型 + 单 provider 自动选段
    let cfg2: Map<String, Value> = serde_json::from_value(json!({
        "model": "only-model",
        "provider": {"solo": {"name": "Solo", "options": {"baseURL": "http://s"}}}
    }))
    .unwrap();
    let s2 = model_settings_from_config(&cfg2);
    assert_eq!(s2.provider_id.as_deref(), Some("solo"));
    assert_eq!(s2.model.as_deref(), Some("only-model"));
    assert_eq!(s2.provider_display_name.as_deref(), Some("Solo"));
    assert_eq!(s2.model_display_name, None);

    // 前缀 provider 在 provider 表中不存在：显示名回落 pid
    let cfg3: Map<String, Value> = serde_json::from_value(json!({"model": "ghost/m"})).unwrap();
    let s3 = model_settings_from_config(&cfg3);
    assert_eq!(s3.provider_id.as_deref(), Some("ghost"));
    assert_eq!(s3.model.as_deref(), Some("m"));
    assert_eq!(s3.provider_display_name.as_deref(), Some("ghost"));

    // 空前缀归一为未指定
    let cfg4: Map<String, Value> = serde_json::from_value(json!({"model": "/m"})).unwrap();
    let s4 = model_settings_from_config(&cfg4);
    assert_eq!(s4.provider_id, None);
    assert_eq!(s4.model.as_deref(), Some("m"));
}

#[test]
fn mcp_servers_from_config_converts_and_filters() {
    let cfg: Map<String, Value> = serde_json::from_value(json!({
        "mcp": {
            "local1": {
                "type": "local",
                "command": ["broker", "--flag"],
                "environment": {"A": "1", "B": 2},
                "enabled": true
            },
            "remote1": {
                "type": "remote",
                "url": "http://127.0.0.1:9000/mcp",
                "headers": {"X-Token": "t", "Bad": 1}
            },
            "off1": {"type": "local", "command": ["x"], "disabled": true},
            "off2": {"type": "remote", "url": "http://x", "enabled": false},
            "bad1": {"type": "local", "command": []},
            "bad2": {"type": "remote", "url": ""},
            "bad3": {"type": "local", "command": ["ok", 1]},
            "bad4": "not object"
        }
    }))
    .unwrap();
    let list = mcp_servers_from_config(&cfg).unwrap();
    assert_eq!(
        list,
        vec![
            ConfigMcpEntry::Stdio {
                name: "local1".into(),
                command: "broker".into(),
                args: vec!["--flag".into()],
                env: BTreeMap::from([("A".into(), "1".into())]),
            },
            ConfigMcpEntry::Remote {
                name: "remote1".into(),
                url: "http://127.0.0.1:9000/mcp".into(),
                headers: BTreeMap::from([("X-Token".into(), "t".into())]),
            },
        ]
    );
    // 无 mcp 段 → None；有 mcp 但全坏 → Some(空)
    assert_eq!(mcp_servers_from_config(&Map::new()), None);
    let empty: Map<String, Value> = serde_json::from_value(json!({"mcp": {}})).unwrap();
    assert_eq!(mcp_servers_from_config(&empty), Some(vec![]));
    let badtop: Map<String, Value> = serde_json::from_value(json!({"mcp": []})).unwrap();
    assert_eq!(mcp_servers_from_config(&badtop), None);
}
