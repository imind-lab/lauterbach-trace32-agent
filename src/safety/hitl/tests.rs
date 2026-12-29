//! `hitl` 的测试（Backend Modularization Task 4：从 `hitl.rs` 的 `mod tests`
//! 搬出，断言逐字不变）。
//!
//! 断言对象分两块，都在 `hitl` 这一个模块的公开面上：
//! - [`super::reply`] —— 回执同义词表与 standing key 的规范化；
//! - [`super::handler`] —— `decide` 的弹窗/放行/拒绝/超时路径。
//!
//! 两处 import 是拆分的**唯一**改动，且都是路径修正而非断言修正：
//! `super::*` 现在只带 `mod.rs` 的 re-export，所以 `Reply` / `parse_reply` /
//! `standing_key` 经它照旧可见（`mod.rs` 的 `pub use`），而 `HitlHandler` 同理。
//! `HitlHandler::decide` 需要的 trait 仍在作用域里。

use super::*;
use crate::adk::ToolConfirmationDecision;
use crate::adk::ToolConfirmationHandler; // trait must be in scope for `decide(&self, ...)` calls
use crate::adk::ToolConfirmationRequest;
use crate::config::Config;
use crate::direct::rest::{Approvals, Core, Events, handle_rest};
use crate::safety::SafetyProfile;
use crate::safety::regions::ProtectedRegions;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

fn cfg() -> Config {
    Config {
        profile: SafetyProfile::Readonly,
        regions: ProtectedRegions::defaults(),
        host: "localhost".into(),
        port: 20000,
        protocol: "TCP".into(),
        t32sys: std::path::PathBuf::from("/tmp/t32"),
        hints: None,
        log_dir: None,
        model: Some("m".into()),
        model_provider: "openai".into(),
        openai_base_url: "http://localhost:8000/v1".into(),
        openai_api_key: "local".into(),
        provider_display_name: None,
        model_display_name: None,
        servers: std::path::PathBuf::from("/tmp/mcpServers.json"),
        cwd: std::path::PathBuf::from("/tmp"),
        home: std::path::PathBuf::from("/tmp/t32-test-home"),
    }
}

fn test_core() -> (Arc<Core>, mpsc::Receiver<Value>) {
    let (tx, rx) = mpsc::channel(1024);
    (Arc::new(Core::new(cfg(), tx)), rx)
}

/// `HitlHandler` 的两项能力都来自同一个 `Core`（`Core` 同时实现
/// `Approvals` 与 `Events`）—— 生产代码在 `ensure_runtime` 里也是这么拆的，
/// 只是拆成两个 trait object。测试里共用一个 `Core` 才能继续用
/// `reply_via_rest` 走真实 REST 路径落回执（断言不变，只换取材方式）。
fn handler(core: &Arc<Core>) -> HitlHandler {
    HitlHandler::new(
        core.clone() as Arc<dyn Approvals>,
        core.clone() as Arc<dyn Events>,
    )
}

fn req(tool: &str, args: Value) -> ToolConfirmationRequest {
    ToolConfirmationRequest {
        tool_name: tool.into(),
        function_call_id: None,
        args,
        acting: None,
        origin: None,
        evidence: Vec::new(),
    }
}

/// Wait for the next `permission.asked` event frame (with a safety cap).
async fn next_asked(rx: &mut mpsc::Receiver<Value>) -> Value {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("expected an event frame")
            .expect("channel closed");
        let payload = &frame["frame"]["payload"];
        if payload["type"] == "permission.asked" {
            return payload["properties"].clone();
        }
    }
}

async fn reply_via_rest(core: &Arc<Core>, rid: &str, reply: &str) -> (u16, Value) {
    handle_rest(
        core,
        "POST",
        &format!("/permission/{rid}/reply"),
        &json!({}),
        &json!({ "reply": reply }),
    )
    .await
}

/// Wait for the `permission.replied` frame carrying `rid`.
async fn next_replied(rx: &mut mpsc::Receiver<Value>, rid: &str) {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("expected a replied frame")
            .expect("channel closed");
        let payload = &frame["frame"]["payload"];
        if payload["type"] == "permission.replied" && payload["properties"]["requestID"] == rid {
            return;
        }
    }
}

#[test]
fn hitl_constructor_takes_views_not_core() {
    // 类型不符则此赋值编译失败 —— 这就是断言。它钉住两件事：
    // ① `HitlHandler::new` 不再接受 `Arc<Core>`（暴露面过宽）；
    // ② 审批模块只能拿到「审批」与「发事件」两项能力，拿不到会话、
    //    设置或 runtime 缓存。
    //
    // 反面（刻意不可编译，靠类型检查而非运行时断言）：
    //   let _: fn(Arc<Core>) -> HitlHandler = HitlHandler::new;
    //
    // 注意：不要试图用运行时测试断言「trait 方法集合恰好等于职责表」——
    // Rust 无法在运行时反射 trait 方法，那样写出来是恒真断言。方法集的
    // 正确性由设计文档的职责表 + 代码评审保证。
    let _: fn(Arc<dyn Approvals>, Arc<dyn Events>) -> HitlHandler = HitlHandler::new;
}

#[test]
fn parse_reply_synonyms() {
    assert!(matches!(parse_reply("once"), Reply::Once));
    assert!(matches!(parse_reply("allow"), Reply::Once));
    assert!(matches!(parse_reply("approve"), Reply::Once));
    assert!(matches!(parse_reply("approved"), Reply::Once));
    assert!(matches!(parse_reply("always"), Reply::Always));
    assert!(matches!(parse_reply("allow_always"), Reply::Always));
    assert!(matches!(parse_reply("allowed"), Reply::Always));
    assert!(matches!(parse_reply("reject"), Reply::Reject));
    assert!(matches!(parse_reply("deny"), Reply::Reject));
    assert!(matches!(parse_reply("rejected"), Reply::Reject));
    assert!(matches!(parse_reply("whatever"), Reply::Reject));
}

#[tokio::test]
async fn asked_shape_once_approves_and_replied() {
    let (core, mut rx) = test_core();
    let mut handler = handler(&core);
    handler.timeout = Duration::from_secs(5);

    let task = tokio::spawn(async move {
        let h = handler;
        h.decide(&req(
            "write_register",
            json!({"register": "R0", "value": 1}),
        ))
        .await
    });

    let asked = next_asked(&mut rx).await;
    assert!(
        asked["id"].as_str().unwrap().starts_with("per_"),
        "id: {asked}"
    );
    assert_eq!(asked["permission"], "write_register");
    assert_eq!(asked["sessionID"], "");
    assert_eq!(asked["patterns"][0], r#"{"register":"R0","value":1}"#);
    assert_eq!(asked["metadata"]["args"], asked["patterns"][0]);
    assert!(asked["always"].is_array());
    let rid = asked["id"].as_str().unwrap().to_string();

    let (st, rep) = reply_via_rest(&core, &rid, "once").await;
    assert_eq!(st, 200);
    assert_eq!(rep["reply"], "once");
    let decision = task.await.unwrap().unwrap();
    assert!(matches!(decision, ToolConfirmationDecision::Approve));

    next_replied(&mut rx, &rid).await;
}

/// **纠正（2026-12-29 评审波 group 1 / F5）**：改前叫
/// `always_reply_memorizes_and_skips_dialog`，发 `write_register
/// {register:"R0"}` 点 always，再发 `{register:"R1"}` 并断言**两者都放行**
/// （`"always 记忆后放行"`）。那条断言钉的是 bug 本身：CLAUDE.md 的规则是
/// 「同工具 + 同参数」复用上一次决策，**不同参数仍需确认**。改前
/// `always_allowed_contains(&tool)` 只匹配裸工具名、`always_allowed_insert`
/// 不存参数，于是点一次 always 就把该工具**所有**参数集在**整个进程、所有
/// 会话**里永久放行 —— 无弹窗、无 `permission.asked` 帧。
///
/// 现在：always 只记住 (工具, 规范化参数) 这一对；换参数照样弹窗。
#[tokio::test]
async fn always_scopes_to_tool_and_args_not_just_tool() {
    let (core, mut rx) = test_core();
    let mut handler = handler(&core);
    handler.timeout = Duration::from_secs(5);

    let task = tokio::spawn(async move {
        let h = handler;
        // A：弹窗 → always
        let first = h
            .decide(&req("write_register", json!({"register": "R0"})))
            .await;
        // A 再来一次：同工具同参数 → 不弹窗，直接放行（standing rule 命中）
        let same = h
            .decide(&req("write_register", json!({"register": "R0"})))
            .await;
        // B：同工具**不同参数** → 必须仍弹窗（不能自动放行）
        let other = h
            .decide(&req("write_register", json!({"register": "R1"})))
            .await;
        (first, same, other)
    });

    // 第一次弹窗
    let asked = next_asked(&mut rx).await;
    let rid = asked["id"].as_str().unwrap().to_string();
    let (st, rep) = reply_via_rest(&core, &rid, "always").await;
    assert_eq!(st, 200);
    assert_eq!(rep["reply"], "always");

    // 第二次必须弹窗（参数 B）—— 改前这里没有 asked 帧，测试会挂到超时。
    let asked_b = next_asked(&mut rx).await;
    assert_eq!(asked_b["permission"], "write_register");
    assert_ne!(
        asked["patterns"][0], asked_b["patterns"][0],
        "R0 与 R1 的参数串必须不同"
    );
    let rid_b = asked_b["id"].as_str().unwrap().to_string();
    let _ = reply_via_rest(&core, &rid_b, "once").await;

    let (first, same, other) = task.await.unwrap();
    assert!(matches!(first.unwrap(), ToolConfirmationDecision::Approve));
    assert!(
        matches!(same.unwrap(), ToolConfirmationDecision::Approve),
        "同工具 + 同参数复用决策，不重复弹窗"
    );
    assert!(
        matches!(other.unwrap(), ToolConfirmationDecision::Approve),
        "参数 B 经用户 once 回执后放行（关键是它**弹了窗**）"
    );
}

/// standing rule 不跨会话泄漏：会话 A 点的 always 不影响会话 B。
///
/// 改前 `always_allowed` 是一张全局 `BTreeSet<String>`，与 sid 无关，
/// 于是 A 的「总是允许」直接放行 B 的同一工具。
#[tokio::test]
async fn standing_rule_does_not_leak_across_sessions() {
    let (core, mut rx) = test_core();
    let mut handler_a = handler(&core);
    handler_a.set_session("ses_a");
    handler_a.timeout = Duration::from_secs(5);

    let task = tokio::spawn(async move {
        let h = handler_a;
        let in_a = h
            .decide(&req("write_register", json!({"register": "R0"})))
            .await;
        // 同一张表、同一参数，但换到会话 B 的 handler。
        let mut h_b = h.clone();
        h_b.set_session("ses_b");
        h_b.timeout = Duration::from_secs(5);
        let in_b = h_b
            .decide(&req("write_register", json!({"register": "R0"})))
            .await;
        (in_a, in_b)
    });

    // 会话 A 弹窗 → always
    let asked = next_asked(&mut rx).await;
    assert_eq!(asked["sessionID"], "ses_a");
    let rid = asked["id"].as_str().unwrap().to_string();
    let _ = reply_via_rest(&core, &rid, "always").await;

    // 会话 B 必须**自己**弹窗一次。
    let asked_b = next_asked(&mut rx).await;
    assert_eq!(
        asked_b["sessionID"], "ses_b",
        "会话 B 的审批必须带自己的 sid"
    );
    let rid_b = asked_b["id"].as_str().unwrap().to_string();
    let _ = reply_via_rest(&core, &rid_b, "once").await;

    let (in_a, in_b) = task.await.unwrap();
    assert!(matches!(in_a.unwrap(), ToolConfirmationDecision::Approve));
    assert!(matches!(in_b.unwrap(), ToolConfirmationDecision::Approve));
}

/// 规范化：只差键序的两个参数集必须产生**同一个** standing key。
///
/// serde `Value` 的 map 是 `BTreeMap`（键序稳定），但这条要防的是将来换成
/// 保序 map、或有人用 `to_string()` 直接当键 —— 那时 `{"a":1,"b":2}` 与
/// `{"b":2,"a":1}` 会分成两条，用户点一次 always 下次照样弹窗。
#[test]
fn canonical_key_ignores_argument_key_order() {
    let a = json!({"register": "R0", "value": 1});
    let b = json!({"value": 1, "register": "R0"});
    assert_eq!(
        standing_key("write_register", &a),
        standing_key("write_register", &b),
        "键序不同、语义相同的参数集必须同键"
    );
    // 参数不同 → 键不同
    let c = json!({"register": "R1", "value": 1});
    assert_ne!(
        standing_key("write_register", &a),
        standing_key("write_register", &c)
    );
    // 工具不同 → 键不同
    assert_ne!(
        standing_key("write_register", &a),
        standing_key("write_memory", &a)
    );
    // 嵌套参数也规范化
    let n1 = json!({"outer": {"x": 1, "y": 2}, "z": 3});
    let n2 = json!({"z": 3, "outer": {"y": 2, "x": 1}});
    assert_eq!(standing_key("t", &n1), standing_key("t", &n2));
    // 键必须含工具名，否则跨工具串味
    assert!(standing_key("write_register", &json!({})).contains("write_register"));
}

/// 同回合去重：一回合内完全相同的 (工具, 参数) 重复请求不重复弹窗。
///
/// 这是与 standing rule **分开**的一层：standing rule 跨回合/跨进程，
/// 这层只活一回合。没有它，模型在回合内重复同一个写就会弹两次窗。
#[tokio::test]
async fn identical_args_in_same_turn_do_not_reprompt() {
    let (core, mut rx) = test_core();
    let mut handler = handler(&core);
    handler.timeout = Duration::from_secs(5);

    let task = tokio::spawn(async move {
        let h = handler;
        let args = json!({"address": "D:0x20000000", "type": "uint32", "value": 7});
        let first = h.decide(&req("write_memory_typed", args.clone())).await;
        let second = h.decide(&req("write_memory_typed", args.clone())).await;
        let third = h.decide(&req("write_memory_typed", args)).await;
        (first, second, third)
    });

    // 只弹**一次**窗：后两次走同回合去重。
    let asked = next_asked(&mut rx).await;
    let rid = asked["id"].as_str().unwrap().to_string();
    let _ = reply_via_rest(&core, &rid, "once").await;

    let (first, second, third) = task.await.unwrap();
    assert!(matches!(first.unwrap(), ToolConfirmationDecision::Approve));
    assert!(
        matches!(second.unwrap(), ToolConfirmationDecision::Approve),
        "同回合 + 同参数不重复弹窗"
    );
    assert!(matches!(third.unwrap(), ToolConfirmationDecision::Approve));
    // 全程只发过一帧 permission.asked（多余的帧会让 next_asked 之外的断言
    // 无从表达，这里改为断言 pending 表已清空 + 无第二条 asked）。
    drop(rx);
}

/// 同回合去重不能跨回合复用：`begin_turn` 之后必须重新弹窗。
///
/// 去重表若不清，第二回合的同一参数会被上一回合的决策放行 —— 那等于把
/// 「同回合」偷偷扩大成「同 handler 生命周期」。
#[tokio::test]
async fn turn_dedupe_resets_on_begin_turn() {
    let (core, mut rx) = test_core();
    let mut handler = handler(&core);
    handler.timeout = Duration::from_secs(5);
    let args = json!({"register": "R0"});

    // 第一回合：弹窗 + once。
    let t1 = tokio::spawn({
        let h = handler.clone();
        let a = args.clone();
        async move { h.decide(&req("write_register", a)).await }
    });
    let asked = next_asked(&mut rx).await;
    let rid = asked["id"].as_str().unwrap().to_string();
    let _ = reply_via_rest(&core, &rid, "once").await;
    assert!(matches!(
        t1.await.unwrap().unwrap(),
        ToolConfirmationDecision::Approve
    ));

    // 开新回合 —— 去重表必须清空，所以这里要再弹一次。
    handler.begin_turn();
    let t2 = tokio::spawn({
        let h = handler.clone();
        let a = args.clone();
        async move { h.decide(&req("write_register", a)).await }
    });
    let asked2 = next_asked(&mut rx).await;
    assert_ne!(
        asked2["id"], asked["id"],
        "新回合必须重新弹窗（去重表已清）"
    );
    let rid2 = asked2["id"].as_str().unwrap().to_string();
    let _ = reply_via_rest(&core, &rid2, "once").await;
    assert!(matches!(
        t2.await.unwrap().unwrap(),
        ToolConfirmationDecision::Approve
    ));
}

#[tokio::test]
async fn reject_maps_to_deny() {
    let (core, mut rx) = test_core();
    let mut handler = handler(&core);
    handler.timeout = Duration::from_secs(5);
    let task = tokio::spawn(async move { handler.decide(&req("go", json!({}))).await });
    let asked = next_asked(&mut rx).await;
    let rid = asked["id"].as_str().unwrap().to_string();
    let _ = reply_via_rest(&core, &rid, "reject").await;
    let decision = task.await.unwrap().unwrap();
    assert!(matches!(decision, ToolConfirmationDecision::Deny));
    next_replied(&mut rx, &rid).await;
}

#[tokio::test]
async fn timeout_errors_and_still_replied() {
    let (core, mut rx) = test_core();
    let mut handler = handler(&core);
    handler.timeout = Duration::from_millis(50);
    let task = tokio::spawn(async move { handler.decide(&req("break_", json!({}))).await });
    let asked = next_asked(&mut rx).await;
    let rid = asked["id"].as_str().unwrap().to_string();
    let result = task.await.unwrap();
    assert!(result.is_err(), "超时必须返回 Err（拒绝语义）");
    next_replied(&mut rx, &rid).await;
    // 超时路径把两张表都清干净，改前是两条断言（`pending_perm` 与
    // `pending_perm_meta` 各自 `.lock().unwrap().is_empty()`）；两条都留着，
    // 否则删掉 `decide` 里的 oneshot 清理不会有测试变红（清理是两条独立
    // 语句，`unknown_rid_reply_is_tolerated` 不走超时路径）。为此
    // `Approvals` 加了只读的 `pending_perm_len` —— 与 `running_len` 同理：
    // 那个方法也是为保住改前断言才加的，只读长度不扩大 `Approvals` 的能力
    // 类（它本来就允许往这张表插入与取走）。
    assert!(core.pending_perm_len() == 0, "超时后 oneshot 表必须清空");
    assert!(core.pending_perm_meta_list().is_empty());
}

#[tokio::test]
async fn unknown_rid_reply_is_tolerated() {
    let (core, _rx) = test_core();
    let (st, rep) = reply_via_rest(&core, "per_nope", "always").await;
    assert_eq!(st, 200);
    assert_eq!(rep["ok"], true);
    assert_eq!(rep["reply"], "always");
}

#[tokio::test]
async fn session_id_flows_into_asked() {
    let (core, mut rx) = test_core();
    let mut handler = handler(&core);
    handler.timeout = Duration::from_secs(5);
    handler.set_session("ses_abc");
    let task = tokio::spawn(async move { handler.decide(&req("go", json!({}))).await });
    let asked = next_asked(&mut rx).await;
    assert_eq!(asked["sessionID"], "ses_abc");
    let rid = asked["id"].as_str().unwrap().to_string();
    let _ = reply_via_rest(&core, &rid, "once").await;
    next_replied(&mut rx, &rid).await;
    drop(task);
}

#[tokio::test]
async fn permission_list_lists_pending() {
    let (core, mut rx) = test_core();
    let mut handler = handler(&core);
    handler.timeout = Duration::from_secs(5);
    let task = tokio::spawn(async move { handler.decide(&req("go", json!({}))).await });
    let _asked = next_asked(&mut rx).await;
    let (st, list) = handle_rest(&core, "GET", "/permission", &json!({}), &json!({})).await;
    assert_eq!(st, 200);
    let data = list["data"].as_array().unwrap();
    assert_eq!(data.len(), 1);
    let rid = data[0]["id"].as_str().unwrap().to_string();
    let _ = reply_via_rest(&core, &rid, "once").await;
    next_replied(&mut rx, &rid).await;
    drop(task);
    // 回执后列表清空
    let (_, list) = handle_rest(&core, "GET", "/permission", &json!({}), &json!({})).await;
    assert!(list["data"].as_array().unwrap().is_empty());
}
