//! `providers` 端点的测试（Backend Modularization Task 4：从 `rest/mod.rs` 的
//! `mod tests` 搬入，断言逐字不变）。
//!
//! 两组断言对象：
//! - `bootstrap_shape` —— CLAUDE.md「REST 形状红线」里 provider 侧的四条：
//!   `/config/providers`、`/provider`、`/agent`、`/config` 必须回 200 且 body 是
//!   合法 v1 形状（TUI bootstrap 用 `throwOnError` 调它们，任一非 2xx 致命退出）。
//! - `config_json` —— `~/.trace32-agent/config.json` 的读写语义：键级合并、模型级
//!   默认五键（`temperature` / `topP` / `topK` / `reasoning` / `reasoningEffort`）、
//!   自动发现 `{baseURL}/models`、已配置默认不被后续调用覆盖。

use serde_json::json;

use super::*;
use crate::direct::rest::handle_rest;
use crate::direct::rest::testkit::{cfg, core, loaded_cfg, tmp_home, write_cfg};

#[cfg(test)]
mod bootstrap_shape {
    use super::*;

    #[tokio::test]
    async fn providers_route_config_driven() {
        let home = tmp_home("providers");
        write_cfg(
            &home,
            &json!({
                "model": "sglang/DeepSeek-V4",
                "provider": {
                    "sglang": {
                        "name": "SGLang",
                        "options": {"baseURL": "http://127.0.0.1:30000/v1", "apiKey": "sk-x"},
                        "models": {"DeepSeek-V4": {"name": "DeepSeek V4"}}
                    }
                }
            }),
        );
        let c = core(loaded_cfg(&home));
        let q = json!({});
        let (st, b) = handle_rest(&c, "GET", "/config/providers", &q, &json!({})).await;
        assert_eq!(st, 200);
        let providers = b["providers"].as_array().unwrap();
        assert_eq!(providers.len(), 2);
        // 虚拟 t32 永远第一；显示名与真实 provider 同名时改为 TRACE32
        let virt = &providers[0];
        assert_eq!(virt["id"], "t32");
        assert_eq!(virt["name"], "TRACE32");
        assert_eq!(virt["models"]["trace32"]["id"], "trace32");
        assert_eq!(virt["models"]["trace32"]["name"], "DeepSeek V4");
        assert_eq!(
            virt["models"]["trace32"]["realModel"],
            json!({"providerID": "sglang", "modelID": "DeepSeek-V4"})
        );
        let real = &providers[1];
        assert_eq!(real["id"], "sglang");
        assert_eq!(real["name"], "SGLang");
        assert_eq!(real["source"], "config");
        assert_eq!(real["models"]["DeepSeek-V4"]["providerID"], "sglang");
        assert_eq!(real["models"]["DeepSeek-V4"]["name"], "DeepSeek V4");
        assert_eq!(real["models"]["DeepSeek-V4"]["family"], "sglang");
        assert_eq!(real["models"]["DeepSeek-V4"]["api"]["url"], "");
        assert_eq!(
            real["models"]["DeepSeek-V4"]["api"]["npm"],
            "@ai-sdk/openai-compatible"
        );
        assert_eq!(b["default"], json!({"sglang": "DeepSeek-V4"}));

        let (st, b2) = handle_rest(&c, "GET", "/provider", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b2["default"], json!({"sglang": "DeepSeek-V4"}));
        assert_eq!(b2["all"], json!([{"id": "sglang", "name": "SGLang"}]));
        assert_eq!(b2["connected"], json!(["sglang"]));

        let (st, b3) = handle_rest(&c, "GET", "/model", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b3["data"][0]["id"], "trace32");
        assert_eq!(b3["data"][0]["providerID"], "t32");
        assert_eq!(b3["data"][0]["name"], "DeepSeek V4");
        let (st, b4) = handle_rest(&c, "GET", "/model/default", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b4["data"]["id"], "trace32");

        let (st, b5) = handle_rest(&c, "GET", "/agent", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(
            b5[0]["model"],
            json!({"providerID": "sglang", "modelID": "DeepSeek-V4"})
        );
        let (st, b6) = handle_rest(&c, "GET", "/config", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b6["model"], "sglang/DeepSeek-V4");
    }

    #[tokio::test]
    async fn providers_route_virtual_default_when_no_model() {
        let c = core(cfg(None, ""));
        let q = json!({});
        let (st, b) = handle_rest(&c, "GET", "/config/providers", &q, &json!({})).await;
        assert_eq!(st, 200);
        let providers = b["providers"].as_array().unwrap();
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0]["id"], "t32");
        assert_eq!(providers[0]["name"], "");
        assert_eq!(providers[0]["models"]["trace32"]["name"], "未配置模型");
        assert!(providers[0]["models"]["trace32"].get("realModel").is_none());
        assert_eq!(b["default"], json!({"t32": "trace32"}));

        let (st, b2) = handle_rest(&c, "GET", "/config", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b2["model"], "t32/trace32");
        let (st, b3) = handle_rest(&c, "GET", "/agent", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(
            b3[0]["model"],
            json!({"providerID": "t32", "modelID": "trace32"})
        );
    }

    #[tokio::test]
    async fn bootstrap_routes_200_correct_types() {
        let c = core(cfg(None, "openai"));
        let q = json!({});
        let (st, b) = handle_rest(&c, "GET", "/config/providers", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert!(b["providers"].is_array(), "providers must be array");
        assert!(b["default"].is_object());

        let (st, b) = handle_rest(&c, "GET", "/agent", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert!(b.is_array(), "agent must be array");

        let (st, b) = handle_rest(&c, "GET", "/config", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert!(b["agent"].is_object());

        let (st, b) = handle_rest(&c, "GET", "/provider", &q, &json!({})).await;
        assert_eq!(st, 200);
        assert!(b["all"].is_array());
        assert!(b["default"].is_object());
        assert!(b["connected"].is_array());
    }

    #[tokio::test]
    async fn unknown_route_is_404_not_200() {
        let c = core(cfg(None, "openai"));
        let (st, b) = handle_rest(&c, "GET", "/nope/xyz", &json!({}), &json!({})).await;
        assert_eq!(st, 404);
        assert!(b["error"].is_string());
    }

    #[tokio::test]
    async fn session_lifecycle() {
        let c = core(cfg(None, "openai"));
        let (st, s) = handle_rest(
            &c,
            "POST",
            "/session",
            &json!({}),
            &json!({"id":"ses_a","title":"T"}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(s["id"], "ses_a");

        let (st, _) = handle_rest(&c, "POST", "/session", &json!({}), &json!({"id":"ses_a"})).await;
        assert_eq!(st, 400); // duplicate

        let (st, list) = handle_rest(&c, "GET", "/session", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(list.as_array().unwrap().len(), 1);

        let (st, _) = handle_rest(
            &c,
            "PATCH",
            "/session/ses_a",
            &json!({}),
            &json!({"title":"新名"}),
        )
        .await;
        assert_eq!(st, 200);

        let (st, _) = handle_rest(
            &c,
            "PATCH",
            "/session/missing",
            &json!({}),
            &json!({"title":"x"}),
        )
        .await;
        assert_eq!(st, 404);

        let (st, _) = handle_rest(
            &c,
            "POST",
            "/session/ses_a/prompt",
            &json!({}),
            &json!({"text":"hi"}),
        )
        .await;
        assert_eq!(st, 200);

        let (st, _) = handle_rest(
            &c,
            "POST",
            "/session/ses_a/prompt",
            &json!({}),
            &json!({"text":"  "}),
        )
        .await;
        assert_eq!(st, 400);
    }

    #[tokio::test]
    async fn session_message_and_permission_shapes() {
        let c = core(cfg(None, "openai"));
        handle_rest(&c, "POST", "/session", &json!({}), &json!({"id":"ses_b"})).await;
        // 无模型：post message 走未配置引导（{ok:true}），不落消息。
        let (st, reply) = handle_rest(
            &c,
            "POST",
            "/session/ses_b/message",
            &json!({}),
            &json!({"parts":[{"type":"text","text":"hello"}]}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(reply["ok"], true);

        let (st, msgs) =
            handle_rest(&c, "GET", "/session/ses_b/message", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        let arr = msgs.as_array().unwrap();
        assert_eq!(arr.len(), 0, "未配置模型不得落任何消息");

        let (st, status) = handle_rest(&c, "GET", "/session/status", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(status["ses_b"]["type"], "idle");

        let (st, list) =
            handle_rest(&c, "GET", "/session/ses_b/todo", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        assert!(list.is_array());

        let (st, perm) = handle_rest(&c, "GET", "/permission", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        assert!(perm["data"].is_array());

        let (st, rep) = handle_rest(
            &c,
            "POST",
            "/permission/per_1/reply",
            &json!({}),
            &json!({"reply":"always"}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(rep["reply"], "always");
    }
}

#[cfg(test)]
mod config_json_tests;
