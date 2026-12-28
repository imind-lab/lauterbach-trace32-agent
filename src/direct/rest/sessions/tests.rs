//! `sessions` 端点的测试（Backend Modularization Task 4：从 `rest/mod.rs` 的
//! `mod tests` 搬入，断言逐字不变）。
//!
//! 两组断言对象：
//! - `turn_and_prompt` —— 「未配置模型不是错误」与 busy 防重入：未配置时弹
//!   `/connect` 引导后立即 idle、不落消息、不 spawn 回合；同一会话已有在飞回合时
//!   不 spawn 第二个；abort 无在飞回合回 `aborted=false`。
//! - `session_model` —— 会话模型切换 / prompt 携带模型 / 建会话默认模型对：
//!   落盘 `config.json`、更新会话、发布 `session.updated`。

use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::direct::rest::handle_rest;
use crate::direct::rest::testkit::{
    cfg, core, core_with_rx, loaded_cfg, read_cfg, tmp_home, write_cfg,
};

#[cfg(test)]
mod turn_and_prompt {
    use super::*;

    // ---- Task 10: 模型未配置引导 / busy 防重入 / abort ----

    /// 未配置模型：不落任何消息，弹 /connect 引导后立即 idle
    /// —— 未配置只是还没配置，不是错误。
    #[tokio::test]
    async fn prompt_without_model_emits_connect_guide_idle() {
        let (c, mut rx) = core_with_rx(cfg(None, "openai"));
        let (st, b) = handle_rest(
            &c,
            "POST",
            "/session/ses_m/message",
            &json!({}),
            &json!({"text":"hi"}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(b["ok"], true);

        let mut saw_connect = false;
        let mut saw_status_idle = false;
        let mut saw_idle = false;
        while let Ok(f) = rx.try_recv() {
            match f["frame"]["payload"]["type"].as_str() {
                Some("tui.command.execute") => {
                    assert_eq!(
                        f["frame"]["payload"]["properties"]["command"],
                        "provider.connect"
                    );
                    saw_connect = true;
                }
                Some("session.status") => {
                    assert_eq!(
                        f["frame"]["payload"]["properties"]["status"]["type"],
                        "idle"
                    );
                    saw_status_idle = true;
                }
                Some("session.idle") => {
                    assert_eq!(f["frame"]["payload"]["properties"]["sessionID"], "ses_m");
                    saw_idle = true;
                }
                _ => {}
            }
        }
        assert!(saw_connect, "必须发布 tui.command.execute provider.connect");
        assert!(saw_status_idle && saw_idle, "必须立即回到 idle");

        // 不落 user/assistant 消息、不建 agent。
        let (_, msgs) =
            handle_rest(&c, "GET", "/session/ses_m/message", &json!({}), &json!({})).await;
        assert_eq!(msgs.as_array().unwrap().len(), 0);
        assert!(c.agent_all().is_empty(), "不得建 agent");
        assert_eq!(c.running_len(), 0, "不得 spawn 回合");
    }

    /// 同一会话已有在飞回合：仍回显 user 消息，但不再 spawn 第二个回合
    /// （stderr 审计行 `[direct] turn busy {sid}`，TUI 侧可见于 direct.log）。
    #[tokio::test]
    async fn prompt_twice_busy_does_not_spawn_second_turn() {
        let (c, _rx) = core_with_rx(cfg(Some("probe-model"), "openai"));
        c.running_insert("ses_b", CancellationToken::new());
        for _ in 0..2 {
            let (st, b) = handle_rest(
                &c,
                "POST",
                "/session/ses_b/message",
                &json!({}),
                &json!({"text":"hi"}),
            )
            .await;
            assert_eq!(st, 200);
            assert_eq!(b["role"], "user", "busy 时仍回显 user 消息");
        }
        assert_eq!(c.running_len(), 1, "busy 时不得 spawn 第二个回合");
        let (_, msgs) =
            handle_rest(&c, "GET", "/session/ses_b/message", &json!({}), &json!({})).await;
        let arr = msgs.as_array().unwrap();
        assert_eq!(arr.len(), 2, "每次 prompt 都回显一条");
        // 回显 wire 形状：info 是 v1 消息、parts 走 part 表。
        assert_eq!(arr[0]["info"]["role"], "user");
        assert_eq!(arr[0]["parts"][0]["text"], "hi");
    }

    /// abort：无在飞回合 → aborted=false；有 → cancel 并回 true。
    #[tokio::test]
    async fn abort_without_turn_reports_false() {
        let c = core(cfg(None, "openai"));
        let (st, b) = handle_rest(&c, "POST", "/session/ses_x/abort", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b["ok"], true);
        assert_eq!(b["aborted"], false);

        let tok = CancellationToken::new();
        c.running_insert("ses_y", tok.clone());
        let (st, b) = handle_rest(&c, "POST", "/session/ses_y/abort", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(b["aborted"], true);
        assert!(tok.is_cancelled(), "abort 必须取消在飞回合的 token");
    }
}

#[cfg(test)]
mod session_model {
    use super::*;

    #[tokio::test]
    async fn session_switch_model_persists_and_publishes() {
        let home = tmp_home("switch");
        write_cfg(
            &home,
            &json!({
                "provider": {
                    "p": {
                        "options": {"baseURL": "http://127.0.0.1:30000/v1"},
                        "models": {"m": {"name": "M"}}
                    }
                }
            }),
        );
        let (c, mut rx) = core_with_rx(loaded_cfg(&home));
        let q = json!({});
        let (st, _) = handle_rest(&c, "POST", "/session", &q, &json!({"id": "ses_z"})).await;
        assert_eq!(st, 200);
        while rx.try_recv().is_ok() {}

        let (st, b) = handle_rest(
            &c,
            "POST",
            "/session/ses_z/model",
            &q,
            &json!({"model": {"providerID": "p", "id": "m"}}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(b["model"], json!({"providerID": "p", "modelID": "m"}));
        assert_eq!(read_cfg(&home)["model"], "p/m");
        assert_eq!(c.settings().model.as_deref(), Some("m"));
        assert_eq!(c.settings().model_provider, "p");
        let mut saw_updated = false;
        while let Ok(frame) = rx.try_recv() {
            if frame["frame"]["payload"]["type"] == "session.updated" {
                let info = &frame["frame"]["payload"]["properties"]["info"];
                if info["id"] == "ses_z" && info["model"]["modelID"] == "m" {
                    saw_updated = true;
                }
            }
        }
        assert!(saw_updated, "切换已有会话模型必须发布 session.updated");

        // 未知会话：返回壳 {id, model}；已配置默认不被覆盖
        let (st, b) = handle_rest(
            &c,
            "POST",
            "/session/ghost/model",
            &q,
            &json!({"model": {"providerID": "other", "modelID": "x"}}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(
            b,
            json!({"id": "ghost", "model": {"providerID": "other", "modelID": "x"}})
        );
        assert_eq!(read_cfg(&home)["model"], "p/m");

        // 非 dict / 缺 model → 虚拟默认
        let (st, b) = handle_rest(
            &c,
            "POST",
            "/session/ses_z/model",
            &q,
            &json!({"model": "bad"}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(
            b["model"],
            json!({"providerID": "t32", "modelID": "trace32"})
        );
        assert_eq!(read_cfg(&home)["model"], "p/m");
    }

    #[tokio::test]
    async fn session_prompt_model_updates_session_and_persists_default() {
        let home = tmp_home("prompt-model");
        write_cfg(
            &home,
            &json!({
                "provider": {
                    "p": {
                        "options": {"baseURL": "http://127.0.0.1:30000/v1"},
                        "models": {"m": {"name": "M"}}
                    }
                }
            }),
        );
        let (c, mut rx) = core_with_rx(loaded_cfg(&home));
        let q = json!({});
        let (st, _) = handle_rest(&c, "POST", "/session", &q, &json!({"id": "ses_p"})).await;
        assert_eq!(st, 200);
        while rx.try_recv().is_ok() {}

        // 阻止真正 spawn 回合（busy guard）：只验证模型落盘/更新/事件与回显。
        let tok = CancellationToken::new();
        c.running_insert("ses_p", tok);
        let (st, b) = handle_rest(
            &c,
            "POST",
            "/session/ses_p/message",
            &q,
            &json!({"text": "hi", "model": {"providerID": "p", "modelID": "m"}}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(b["role"], "user");
        assert_eq!(b["model"], json!({"providerID": "p", "modelID": "m"}));
        assert_eq!(read_cfg(&home)["model"], "p/m");
        let sess = c.session_get("ses_p").unwrap();
        assert_eq!(sess["model"], json!({"providerID": "p", "modelID": "m"}));
        let mut saw_updated = false;
        while let Ok(frame) = rx.try_recv() {
            if frame["frame"]["payload"]["type"] == "session.updated" {
                let info = &frame["frame"]["payload"]["properties"]["info"];
                if info["id"] == "ses_p" && info["model"]["modelID"] == "m" {
                    saw_updated = true;
                }
            }
        }
        assert!(saw_updated, "prompt 携带模型变更必须发布 session.updated");
    }

    #[tokio::test]
    async fn session_create_defaults_to_configured_real_model_pair() {
        let home = tmp_home("create-pair");
        write_cfg(
            &home,
            &json!({
                "model": "p/m",
                "provider": {
                    "p": {
                        "options": {"baseURL": "http://127.0.0.1:30000/v1"},
                        "models": {"m": {"name": "M"}}
                    }
                }
            }),
        );
        let c = core(loaded_cfg(&home));
        let (st, s) =
            handle_rest(&c, "POST", "/session", &json!({}), &json!({"id": "ses_c"})).await;
        assert_eq!(st, 200);
        assert_eq!(s["model"], json!({"providerID": "p", "modelID": "m"}));
        let (st, s2) = handle_rest(
            &c,
            "POST",
            "/session",
            &json!({}),
            &json!({"id": "ses_c2", "model": {"providerID": "p", "id": "m"}}),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(s2["model"], json!({"providerID": "p", "modelID": "m"}));
    }
}
