//! `sessions` 端点 `session_model` 组的 F13 测试（从 `tests.rs` 拆出：
//! `tests/source_size.rs` 的 500 行门禁把 `tests.rs` 顶到了 550 行）。
//!
//! 钉的是「`model` 字段类型错误 → 400，不得 coerced 成『看着合法』的默认对」。

use serde_json::json;

use crate::direct::rest::handle_rest;
use crate::direct::rest::testkit::{core_with_rx, loaded_cfg, read_cfg, tmp_home, write_cfg};

/// F13：`model` 字段类型错误 → 400，不得 coerced 成「看着合法」的默认对。
///
/// 改前 `normalize_model` 用 `.unwrap_or(...)` 顶替类型错误的字段：
/// `{"providerID":"p","modelID":123}` 变成 `p/trace32` —— 真实 provider
/// 配上**虚拟** model id，`persist_default_if_unconfigured` 把它写成全局
/// 默认，`default_real_model` 在 provider `p` 里找不到 `trace32`，于是
/// 解析出一个不存在的模型名。类型错误必须作为错误响应浮出，而不是变成
/// 另一个合法外形的模型。
#[tokio::test]
async fn wrong_typed_model_fields_are_rejected_not_coerced() {
    let home = tmp_home("f13-wrongtype");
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
    let (c, _rx) = core_with_rx(loaded_cfg(&home));
    let q = json!({});

    // prompt 携带类型错误的 modelID → 400，且不落盘、不更新会话。
    let (st, b) = handle_rest(
        &c,
        "POST",
        "/session/ses_f13/message",
        &q,
        &json!({"text": "hi", "model": {"providerID": "p", "modelID": 123}}),
    )
    .await;
    assert_eq!(st, 400, "类型错误的 model 必须回 400：{b}");
    assert!(b["error"].as_str().unwrap_or("").contains("model"));
    assert!(
        read_cfg(&home).get("model").is_none(),
        "类型错误的模型不得落盘为全局默认：{:?}",
        read_cfg(&home)
    );

    // 切换模型路由同样拒绝。
    let (st, b) = handle_rest(
        &c,
        "POST",
        "/session/ses_f13/model",
        &q,
        &json!({"model": {"providerID": "p", "modelID": 123}}),
    )
    .await;
    assert_eq!(st, 400, "切换路由的类型错误模型必须回 400：{b}");
    assert!(
        read_cfg(&home).get("model").is_none(),
        "切换路由的类型错误模型不得落盘：{:?}",
        read_cfg(&home)
    );

    // providerID 类型错误同样拒绝。
    let (st, b) = handle_rest(
        &c,
        "POST",
        "/session/ses_f13/model",
        &q,
        &json!({"model": {"providerID": 5, "modelID": "m"}}),
    )
    .await;
    assert_eq!(st, 400, "providerID 类型错误必须回 400：{b}");

    // 建会话路由同样拒绝（它只更新会话、不落盘，但同样不得 coerced）。
    let (st, b) = handle_rest(
        &c,
        "POST",
        "/session",
        &q,
        &json!({"id": "ses_f13c", "model": {"providerID": "p", "modelID": 123}}),
    )
    .await;
    assert_eq!(st, 400, "建会话的类型错误模型必须回 400：{b}");

    // 合法形状不受影响：缺 model / 非 dict / 空对象仍走默认对。
    let (st, s) = handle_rest(&c, "POST", "/session", &q, &json!({"id": "ses_f13ok"})).await;
    assert_eq!(st, 200);
    assert!(s["model"].is_object(), "缺 model 必须仍有默认模型对");
    let (st, s) = handle_rest(
        &c,
        "POST",
        "/session",
        &q,
        &json!({"id": "ses_f13ok2", "model": "bad"}),
    )
    .await;
    assert_eq!(
        st, 200,
        "非 dict 的 model 仍按缺省处理（既非类型错误也非 dict）"
    );
    assert!(s["model"].is_object());
}
