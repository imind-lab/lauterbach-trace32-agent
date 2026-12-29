//! F14：未知 `providerID` 不得成为全局默认。
//!
//! 改前 `persist_default_if_unconfigured` 不查 provider 存在性：
//! `{"providerID":"../evil","modelID":"x"}` 会把 `"model": "../evil/x"` 写进
//! `config.json` 当全局默认。这是 **config 损坏 + 静默错模型**，不是路径穿越
//! —— `provider_id` 只进 config-map key 与 LLM 请求字段，从不进 `Path::join`。
//! 兄弟写路径（`provider_model_add` / `auth_set` / `auth_remove`）都有
//! `valid_provider_id` 门，这条路径没有。
//!
//! 两个入口都要测：直接调 `persist_default_if_unconfigured`，以及经 REST 路由
//! （`POST /session/<sid>/model`）。

use serde_json::json;

use crate::direct::rest::SettingsView;
use crate::direct::rest::handle_rest;
use crate::direct::rest::testkit::{core, core_with_rx, loaded_cfg, read_cfg, tmp_home, write_cfg};
use crate::direct::rest::write::persist_default_if_unconfigured;

/// 未知 provider 的模型对不得落盘为全局默认（直接调用路径）。
#[test]
fn unknown_provider_is_not_persisted_as_default() {
    let home = tmp_home("f14-direct");
    write_cfg(&home, &json!({}));
    let c = core(loaded_cfg(&home));

    // 未知 provider（含 `../evil` 这种畸形 id）→ 不落盘。
    persist_default_if_unconfigured(&c, &json!({"providerID": "../evil", "modelID": "x"}));
    persist_default_if_unconfigured(&c, &json!({"providerID": "ghost", "modelID": "m"}));
    assert!(
        read_cfg(&home).get("model").is_none(),
        "未知 provider 不得落盘为全局默认：{:?}",
        read_cfg(&home)
    );
    assert!(
        c.settings().model.is_none(),
        "未落盘也不得刷新出已配置模型：{:?}",
        c.settings().model
    );

    // 已知 provider → 正常落盘（门不得把合法路径也挡住）。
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
    let c2 = core(loaded_cfg(&home));
    persist_default_if_unconfigured(&c2, &json!({"providerID": "p", "modelID": "m"}));
    assert_eq!(
        read_cfg(&home)["model"],
        "p/m",
        "已知 provider 必须照常落盘"
    );
}

/// 未知 provider 经 `POST /session/<sid>/model` 也不得落盘（REST 路由路径）。
#[tokio::test]
async fn unknown_provider_via_rest_route_is_not_persisted() {
    let home = tmp_home("f14-rest");
    write_cfg(&home, &json!({}));
    let (c, _rx) = core_with_rx(loaded_cfg(&home));
    let q = json!({});

    // 切换模型路由带未知 provider：会话可以更新（内存态），但 config.json
    // 不得被写成 `../evil/x` 这样的损坏默认。
    let (st, b) = handle_rest(
        &c,
        "POST",
        "/session/ses_f14/model",
        &q,
        &json!({"model": {"providerID": "../evil", "modelID": "x"}}),
    )
    .await;
    assert_eq!(
        st, 200,
        "路由本身不因未知 provider 报错（会话内存态可更新）"
    );
    assert_eq!(b["model"], json!({"providerID": "../evil", "modelID": "x"}));
    assert!(
        read_cfg(&home).get("model").is_none(),
        "未知 provider 不得经路由落盘为全局默认：{:?}",
        read_cfg(&home)
    );

    // prompt 携带未知 provider 同样不落盘。
    let (st, _) = handle_rest(
        &c,
        "POST",
        "/session/ses_f14/message",
        &q,
        &json!({"text": "hi", "model": {"providerID": "ghost", "modelID": "m"}}),
    )
    .await;
    assert_eq!(st, 200);
    assert!(
        read_cfg(&home).get("model").is_none(),
        "prompt 路径的未知 provider 不得落盘：{:?}",
        read_cfg(&home)
    );
}
