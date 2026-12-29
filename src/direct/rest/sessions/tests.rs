//! `sessions` 端点的测试（Backend Modularization Task 4：从 `rest/mod.rs` 的
//! `mod tests` 搬入，断言逐字不变）。
//!
//! 四组断言对象：
//! - `turn_and_prompt` —— 「未配置模型不是错误」与 busy 防重入：未配置时弹
//!   `/connect` 引导后立即 idle、不落消息、不 spawn 回合；同一会话已有在飞回合时
//!   不 spawn 第二个；abort 无在飞回合回 `aborted=false`。
//! - `busy_guard` —— busy 守卫的**顺序**（F9）：被丢弃的 prompt 不得污染在飞回合
//!   的消息写回，且必须让 TUI 有东西可反应。
//! - `session_model` —— 会话模型切换 / prompt 携带模型 / 建会话默认模型对：
//!   落盘 `config.json`、更新会话、发布 `session.updated`。
//! - `session_model_f13` —— 类型错误的 `model` 字段必须被拒绝而不是 coerced
//!   （F13）。单独一个文件：`tests/source_size.rs` 的 500 行门禁。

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

    /// 同一会话已有在飞回合：不 spawn 第二个回合，且这条 prompt **不落消息表**
    /// （F9 纠正）。
    ///
    /// **纠正（2026-12-29 评审波 group 2 / F9）**：改前这条断言是
    /// `assert_eq!(st, 200)` + `assert_eq!(arr.len(), 2, "每次 prompt 都回显一条")`
    /// —— 它钉的正是 bug 本身。busy 守卫当时在记录**之后**，于是被丢弃的 prompt
    /// 仍然把 user 消息 append 到表尾，把在飞回合的 assistant 消息挤出
    /// `message_replace_last` 的匹配位：写回静默 no-op，assistant 消息永远拿不到
    /// `time.completed`。回显一条用户指令却什么都不做，本身就是「静默 200」这个
    /// 最坏结果。
    ///
    /// 现在：守卫在记录之前，busy 时回 409 + 一条 `session.error`，消息表不动。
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
            assert_eq!(st, 409, "busy 时这条 prompt 未被受理，必须回可区分状态码");
            assert!(
                b["error"].as_str().unwrap_or("").contains("busy"),
                "409 的 body 要说明原因：{b}"
            );
        }
        assert_eq!(c.running_len(), 1, "busy 时不得 spawn 第二个回合");
        let (_, msgs) =
            handle_rest(&c, "GET", "/session/ses_b/message", &json!({}), &json!({})).await;
        let arr = msgs.as_array().unwrap();
        assert_eq!(
            arr.len(),
            0,
            "busy 丢弃不得写消息表 —— 写了就会挤掉在飞回合的写回目标"
        );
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

/// busy 守卫的**顺序**（F9）。
///
/// 改前 `session_prompt` 先记录并发布 user 消息，**再**查 busy 守卫；守卫命中就
/// 直接 `return (200, user_info)`，既不 spawn 回合也不发任何终帧。两个后果：
///
/// (a) 在飞回合期间到达的 prompt 被丢掉，只留一行 stderr，用户的指令永远没被回答；
/// (b) 更糟的是消息表被污染：busy prompt 把 user 消息 append 到 assistant 消息
///     **之后**，于是在飞回合结束时 `writeback_message` → `message_replace_last`
///     看到 `list.last_mut()` 是那条 **user** 消息，id 比对失败、写回静默 no-op ——
///     assistant 消息永远拿不到 `time.completed`。`GET /session/S/message` 于是
///     要重建一条卡在「未完成渲染态」的消息，正是 `writeback_message` 自己的注释
///     说它存在的理由。
#[cfg(test)]
mod busy_guard {
    use super::*;
    use crate::direct::rest::SessionStore;

    /// 在飞回合期间到达的 prompt 不得污染在飞回合的消息写回：assistant 消息
    /// 必须仍然拿到 `time.completed`。
    #[tokio::test]
    async fn busy_prompt_does_not_corrupt_running_turn_writeback() {
        let (c, _rx) = core_with_rx(cfg(Some("probe-model"), "openai"));
        let sid = "ses_busy";
        c.session_ensure(sid, || shape::make_session(Some(sid), None));

        // 在飞回合：先落一条 assistant 消息（`run_turn_inner` 第 1 步做的事），
        // 再插入 token 表示回合在飞。
        let asst_id = "msg_asst";
        let asst = json!({
            "id": asst_id,
            "sessionID": sid,
            "role": "assistant",
            "time": { "created": 1_000u64 },
        });
        c.message_append(sid, asst.clone());
        c.running_insert(sid, CancellationToken::new());

        // 在飞回合期间来一条 prompt。
        let (st, _) = handle_rest(
            &c,
            "POST",
            &format!("/session/{sid}/message"),
            &json!({}),
            &json!({"text": "插队的话"}),
        )
        .await;
        // 409 而不是 200：这条 prompt 没被受理，静默 200 会让用户以为执行了。
        assert_eq!(st, 409, "busy 丢弃必须回可区分的状态码");

        // 在飞回合收尾：写回带 `time.completed` 的 assistant 消息。
        let mut finished = asst.clone();
        finished["time"]["completed"] = json!(2_000u64);
        c.message_replace_last(sid, asst_id, &finished);

        // 写回必须生效：消息表最后一条是**带 completed 的 assistant**，不是插队的
        // user 消息。
        let (_, msgs) = handle_rest(
            &c,
            "GET",
            &format!("/session/{sid}/message"),
            &json!({}),
            &json!({}),
        )
        .await;
        let arr = msgs.as_array().unwrap();
        let last = arr.last().expect("消息表非空");
        assert_eq!(
            last["info"]["id"], asst_id,
            "busy prompt 不得把 user 消息挤到表尾，否则在飞回合的写回 no-op"
        );
        assert!(
            last["info"]["time"]["completed"].is_number(),
            "assistant 消息必须拿到 time.completed，否则 TUI 重建时卡在未完成态：{}",
            last["info"]
        );
    }

    /// 被丢弃的 prompt 必须让 TUI 有东西可反应 —— 静默 200 是最坏结果。
    #[tokio::test]
    async fn busy_prompt_emits_a_frame_the_tui_can_react_to() {
        let (c, mut rx) = core_with_rx(cfg(Some("probe-model"), "openai"));
        let sid = "ses_busy2";
        c.running_insert(sid, CancellationToken::new());
        let (st, _) = handle_rest(
            &c,
            "POST",
            &format!("/session/{sid}/message"),
            &json!({}),
            &json!({"text": "插队的话"}),
        )
        .await;
        assert_eq!(st, 409);

        let mut error_name = String::new();
        let mut saw_reactable = false;
        while let Ok(f) = rx.try_recv() {
            if f["frame"]["payload"]["type"].as_str() == Some("session.error") {
                saw_reactable = true;
                error_name = f["frame"]["payload"]["properties"]["error"]["name"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
            }
        }
        assert!(
            saw_reactable,
            "busy 丢弃必须发出 TUI 可反应的帧（session.error），静默 200 会让用户以为指令被执行了"
        );
        // **name 必须是 TUI 会显示的那个**：`app.tsx:1042` 对
        // `MessageAbortedError` 直接 return（toast 不弹）—— 那个名字留给「用户
        // 自己按了 Esc」。这条是「你的指令没被受理」，用户必须看得见。
        assert_ne!(
            error_name, "MessageAbortedError",
            "TUI 对 MessageAbortedError 静默（app.tsx:1042），用它等于发了一个没人看的帧"
        );
        assert!(
            !error_name.is_empty(),
            "session.error 必须带 error.name（TUI 的 errorMessage 靠它取文案）"
        );
    }

    /// `message_replace_last` 的 id 不匹配分支必须无副作用（表不变）。
    ///
    /// 这条钉的是「写回失败是静默的」这件事的边界：不匹配时不改表是对的（乱改会
    /// 更糟），但**必须能从外部观察到它没改** —— 否则「写回没生效」在日志与消息
    /// 表里都看不出来。
    #[test]
    fn message_replace_last_mismatch_is_observable() {
        let (c, _rx) = core_with_rx(cfg(None, "openai"));
        let sid = "ses_mismatch";
        c.message_append(sid, json!({"id": "msg_a", "role": "user"}));
        c.message_append(sid, json!({"id": "msg_b", "role": "assistant"}));
        // 拿一个**不**在表尾的 id 去替换：必须无副作用。
        c.message_replace_last(sid, "msg_a", &json!({"id": "msg_a", "role": "assistant"}));
        let msgs = c.messages_of(sid);
        assert_eq!(msgs.len(), 2, "id 不匹配不得改动表");
        assert_eq!(msgs[1]["id"], "msg_b", "表尾必须原样");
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

    /// prompt 携带模型：更新会话 + 落盘全局默认 + 发布 `session.updated`。
    ///
    /// **纠正（2026-12-29 评审波 group 2 / F9）**：改前这条测试靠
    /// `c.running_insert("ses_p", tok)` 制造 busy 来「阻止真正 spawn 回合」，因为
    /// busy 路径当时**也会**回显 user 消息、也做模型落盘 —— 于是它可以借 busy
    /// 短路掉回合。F9 把守卫移到记录之前后，busy 路径不再落消息，这条借道就断了
    /// （实测红：409 != 200）。
    ///
    /// 现在改成不借道：不插 token，让回合真的 spawn。这条测试的断言对象是
    /// **模型落盘/更新/事件**，与回合是否跑起来无关；而 spawn 出来的回合在
    /// `ensure_runtime` 就会因为连不上 MCP 而失败（`mcpServers.json` 不存在），
    /// 不会碰模型端点，所以断言依然稳定。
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

// F13 的测试住在独立文件（`tests/session_model_f13.rs`，由 `sessions.rs` 的
// `#[cfg(test)] mod tests` 挂进来）：500 行门禁（`tests/source_size.rs`）把
// 本文件顶到了 550 行，拆分办法与 `state/events_tests.rs`、
// `agent/events/runtime/tests.rs` 一致 —— 测试模块随被测代码走。
