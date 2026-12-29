//! `config` 模块的测试（Backend Modularization Task 5：从 `config.rs` 的
//! `mod tests` 搬出，断言逐字不变）。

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

/// **冻结（Task 5 Step 1）**：`config::load` 的三条错误串逐字节。
///
/// 这些串经 `direct/server.rs:226`（`[direct] config load failed: {msg}`）
/// 与 `direct/rest/state.rs:479`（`[direct] 重新加载配置失败: {e}`）进
/// stderr 审计通道，是用户排障时唯一能看到的原因。Task 5 把它们从
/// `format!` 搬进 `thiserror` 的 `#[error("...")]` 模板 —— 两处字面量，
/// 漂移无人察觉，所以这里钉住完整串。
#[test]
fn error_text_load_failures_are_byte_frozen() {
    let tmp = std::env::temp_dir().join(format!(
        "cfg_frozen_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp).unwrap();

    // profile：旧串 `invalid profile: bogus`（来自 `safety::Error`，transparent 上抬）
    let e = load(
        &|k| (k == "TRACE32_PROFILE").then(|| "bogus".into()),
        &tmp,
        &tmp,
    )
    .unwrap_err();
    assert_eq!(e.to_string(), "invalid profile: bogus");

    // port：旧串 `invalid T32_PORT 'notaport': invalid digit found in string`
    let e = load(
        &|k| (k == "T32_PORT").then(|| "notaport".into()),
        &tmp,
        &tmp,
    )
    .unwrap_err();
    assert_eq!(
        e.to_string(),
        "invalid T32_PORT 'notaport': invalid digit found in string"
    );

    // regions 非数组：旧串 `TRACE32_REGIONS must be a JSON array`
    let e = load(
        &|k| (k == "TRACE32_REGIONS").then(|| "5".into()),
        &tmp,
        &tmp,
    )
    .unwrap_err();
    assert_eq!(e.to_string(), "TRACE32_REGIONS must be a JSON array");

    // regions 坏 JSON：旧串 `invalid TRACE32_REGIONS: <serde 文本>`
    // serde 文本含平台相关的字节偏移，只钉前缀。
    let e = load(
        &|k| (k == "TRACE32_REGIONS").then(|| "{ not json".into()),
        &tmp,
        &tmp,
    )
    .unwrap_err();
    assert!(
        e.to_string().starts_with("invalid TRACE32_REGIONS: "),
        "前缀逐字节：{}",
        e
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
    assert_eq!(c2.model_provider, ""); // 缺省（不再硬编码 openai）
    assert_eq!(c2.openai_base_url, "http://localhost:8000/v1"); // 缺省
    assert_eq!(c2.openai_api_key, "local"); // 缺省
    assert_eq!(c2.servers, tmp.join("mcpServers.json")); // T32_SERVERS 缺省
    std::fs::remove_dir_all(&tmp).ok();
}

fn fresh_tmp(name: &str) -> PathBuf {
    let tmp = std::env::temp_dir().join(format!(
        "cfg_{}_{}_{}",
        name,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    tmp
}

#[test]
fn config_json_model_provider_section_loads() {
    let tmp = fresh_tmp("structured");
    std::fs::create_dir_all(tmp.join(".trace32-agent")).unwrap();
    std::fs::write(
        tmp.join(".trace32-agent/config.json"),
        r#"{
          "model": "sglang/DeepSeek-V4#variant",
          "providerName": "我的端点",
          "provider": {
            "sglang": {
              "name": "SGLang",
              "options": {"baseURL": "http://127.0.0.1:30000/v1", "apiKey": "sk-cfg"},
              "models": {"DeepSeek-V4": {"name": "DeepSeek V4"}}
            }
          }
        }"#,
    )
    .unwrap();
    let c = load(&|_| None, &tmp, &tmp).unwrap();
    assert_eq!(c.model.as_deref(), Some("DeepSeek-V4"));
    assert_eq!(c.model_provider, "sglang");
    assert_eq!(c.openai_base_url, "http://127.0.0.1:30000/v1");
    assert_eq!(c.openai_api_key, "sk-cfg");
    assert_eq!(c.provider_display_name.as_deref(), Some("我的端点"));
    assert_eq!(c.model_display_name.as_deref(), Some("DeepSeek V4"));
    assert!(c.model_configured());

    // 真实环境变量优先于 config.json
    let env = |k: &str| match k {
        "TRACE32_MODEL" => Some("env-model".into()),
        "TRACE32_OPENAI_BASE_URL" => Some("http://env/v1".into()),
        "TRACE32_OPENAI_API_KEY" => Some("env-key".into()),
        _ => None,
    };
    let c_env = load(&env, &tmp, &tmp).unwrap();
    assert_eq!(c_env.model.as_deref(), Some("env-model"));
    assert_eq!(
        c_env.model_provider, "sglang",
        "未设 env provider 时沿用 config"
    );
    assert_eq!(c_env.openai_base_url, "http://env/v1");
    assert_eq!(c_env.openai_api_key, "env-key");
    std::fs::remove_dir_all(&tmp).ok();
}

#[test]
fn config_json_bare_model_selects_sole_provider_and_legacy_flat_fallback() {
    let tmp = fresh_tmp("bare");
    std::fs::create_dir_all(tmp.join(".trace32-agent")).unwrap();
    std::fs::write(
        tmp.join(".trace32-agent/config.json"),
        r#"{"model":"only-model","provider":{"solo":{"options":{"baseURL":"http://solo/v1"}}}}"#,
    )
    .unwrap();
    let c = load(&|_| None, &tmp, &tmp).unwrap();
    assert_eq!(c.model.as_deref(), Some("only-model"));
    assert_eq!(c.model_provider, "solo");
    assert_eq!(c.openai_base_url, "http://solo/v1");
    assert_eq!(c.openai_api_key, "local");

    // 旧扁平键回落
    std::fs::write(
        tmp.join(".trace32-agent/config.json"),
        r#"{"model":"Qwen","model_provider":"openai","openai_base_url":"http://flat/v1","openai_api_key":"flat-key"}"#,
    )
    .unwrap();
    let c2 = load(&|_| None, &tmp, &tmp).unwrap();
    assert_eq!(c2.model.as_deref(), Some("Qwen"));
    assert_eq!(c2.model_provider, "openai");
    assert_eq!(c2.openai_base_url, "http://flat/v1");
    assert_eq!(c2.openai_api_key, "flat-key");
    std::fs::remove_dir_all(&tmp).ok();
}

#[test]
fn home_dotenv_lower_priority_than_config_json() {
    let tmp = fresh_tmp("homeenv");
    std::fs::create_dir_all(tmp.join(".trace32-agent")).unwrap();
    std::fs::write(
        tmp.join(".trace32-agent/config.json"),
        r#"{"model":"cfg-model","openai_api_key":"cfg-key"}"#,
    )
    .unwrap();
    std::fs::write(
        tmp.join(".trace32-agent/.env"),
        "TRACE32_MODEL=homeenv-model\nTRACE32_OPENAI_API_KEY=homeenv-key\nT32_HOST=9.9.9.9\n",
    )
    .unwrap();
    let c = load(&|_| None, &tmp, &tmp).unwrap();
    assert_eq!(c.model.as_deref(), Some("cfg-model"));
    assert_eq!(c.openai_api_key, "cfg-key");
    assert_eq!(c.host, "9.9.9.9", "非模型键仍可来自 home .env");
    std::fs::remove_dir_all(&tmp).ok();
}
