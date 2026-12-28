//! `router` 的测试（Backend Modularization Task 4：从 `rest/mod.rs` 的
//! `mod tests` 搬入，断言逐字不变）。
//!
//! 断言对象是本文件的 `ROUTES` / `Contract` / `match_route`，以及 `handle_rest`
//! 对它们的遵守 —— 包括那条把元数据表钉成分派事实来源的
//! `match_route_agrees_with_handle_rest`（37 条探针，表说命中 `handle_rest` 就
//! 不能回 no-route 404，反之亦然）。

use serde_json::{Value, json};

use super::*;
use crate::direct::rest::handle_rest;
use crate::direct::rest::testkit::{cfg, cfg_with_home, core, tmp_home};

// ---- 路由表元数据（Backend Modularization Task 1）----

/// 把一条路由转成人类可读串，断言失败时直接指出是哪条。
/// `multi: true` 表示 pattern 最后一段是多值尾段（`todo|diff|children`）。
fn describe_route(r: &Route) -> String {
    let last = r.pattern.len() - 1;
    let segs: Vec<String> = r
        .pattern
        .iter()
        .enumerate()
        .map(|(i, s)| {
            if i == last && r.multi {
                "todo|diff|children".to_string()
            } else {
                (*s).to_string()
            }
        })
        .collect();
    format!("{} /{}", r.method, segs.join("/"))
}

/// 路由表是 `handle_rest` 分派表的完整转录：逐条 `(method, pattern)` 一致，
/// 顺序一致。`_` 表示通配段（对应原 match 里的 sid/pid/rid 绑定），
/// `todo|diff|children` 表示多值尾段（一条 arm，`multi: true`）。
#[test]
fn route_table_is_complete() {
    // 转录自 handle_rest 的分派表（原 match 的 29 个 arm）。
    let want: Vec<(&str, &[&str], bool)> = vec![
        ("GET", &["path"], false),
        ("GET", &["project", "current"], false),
        ("GET", &["config", "providers"], false),
        ("GET", &["provider"], false),
        ("GET", &["provider", "auth"], false),
        ("GET", &["model", "default"], false),
        ("GET", &["model"], false),
        ("GET", &["experimental", "capabilities"], false),
        ("GET", &["experimental", "console"], false),
        ("GET", &["agent"], false),
        ("GET", &["config"], false),
        ("GET", &["mcp"], false),
        ("PUT", &["auth", "_"], false),
        ("DELETE", &["auth", "_"], false),
        ("PUT", &["provider", "_", "models", "_"], false),
        ("GET", &["session"], false),
        ("POST", &["session"], false),
        ("GET", &["session", "status"], false),
        ("GET", &["session", "_"], false),
        ("PATCH", &["session", "_"], false),
        ("GET", &["session", "_", "message"], false),
        ("POST", &["session", "_", "model"], false),
        ("POST", &["session", "_", "message"], false),
        ("POST", &["session", "_", "prompt"], false),
        ("POST", &["session", "_", "abort"], false),
        ("GET", &["session", "_", "_"], true),
        ("GET", &["permission"], false),
        ("POST", &["permission", "_"], false),
        ("POST", &["permission", "_", "reply"], false),
    ];

    let got: Vec<String> = ROUTES.iter().map(describe_route).collect();
    let want_str: Vec<String> = want
        .iter()
        .map(|(m, p, multi)| {
            format!(
                "{m} /{}",
                p.iter()
                    .enumerate()
                    .map(|(i, s)| {
                        if i == p.len() - 1 && *multi {
                            "todo|diff|children"
                        } else {
                            s
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("/")
            )
        })
        .collect();

    assert_eq!(
        got.len(),
        want_str.len(),
        "ROUTES 条数与转录表不符（条数变化即行为变更）: {got:?}"
    );
    for (i, (g, w)) in got.iter().zip(&want_str).enumerate() {
        assert_eq!(g, w, "第 {i} 条路由不符");
    }
    for (r, (_, _, multi)) in ROUTES.iter().zip(&want) {
        assert_eq!(r.multi, *multi, "{} 的 multi 标记不符", describe_route(r));
    }
}

/// 字面量段优先于通配段：`GET /session/status` 必须命中
/// `["session","status"]`（会话计数），不能命中 `["session","_"]`
/// （那会回单个会话壳，`sid` 变成字符串 `"status"`）。
#[test]
fn literal_segment_wins_over_wildcard() {
    let hit = match_route("GET", &["session", "status"]);
    assert!(hit.is_some(), "/session/status 必须命中一条路由");
    assert_eq!(
        ROUTES[hit.unwrap()].pattern,
        ["session", "status"],
        "必须命中字面量条目，而不是通配条目"
    );

    // 通配条目仍然存在，且只在没有字面量条目竞争时命中。
    let wild = match_route("GET", &["session", "ses_1"]);
    assert!(wild.is_some());
    assert_eq!(ROUTES[wild.unwrap()].pattern, ["session", "_"]);
}

/// 同上，从 `handle_rest` 端到端看：`/session/status` 回会话计数映射
/// `{sid: {"type":"idle"}}`，不是某个不存在会话的壳。
#[tokio::test]
async fn session_status_route_returns_counts_not_session_shell() {
    let c = core(cfg(None, "openai"));
    handle_rest(
        &c,
        "POST",
        "/session",
        &json!({}),
        &json!({"id": "ses_lit"}),
    )
    .await;

    let (st, b) = handle_rest(&c, "GET", "/session/status", &json!({}), &json!({})).await;
    assert_eq!(st, 200);
    // 会话计数形状：key 是 sid，值是 {"type": "idle"}。
    assert_eq!(b["ses_lit"]["type"], "idle");
    assert!(b.get("id").is_none(), "不得是单个会话壳");
    assert!(b.get("model").is_none(), "不得是单个会话壳");

    // 通配条目仍服务真实 sid。
    let (st, b2) = handle_rest(&c, "GET", "/session/ses_lit", &json!({}), &json!({})).await;
    assert_eq!(st, 200);
    assert_eq!(b2["id"], "ses_lit");
}

/// REST 形状红线（CLAUDE.md 钉死）：`Contract::MustBeValidV1` 的条目集合
/// **恰好**是这四条 —— TUI bootstrap 用 `throwOnError` 调它们，任一非 2xx
/// 直接致命退出。其余全部条目必须是 `Contract::Free`。
///
/// 注意 `/experimental/*` 不在此列（TUI 侧有 catch，404/缺省均可）。
#[test]
fn contract_redline_set_is_exactly_four() {
    let expected: Vec<(&str, &[&str])> = vec![
        ("GET", &["config", "providers"]),
        ("GET", &["provider"]),
        ("GET", &["agent"]),
        ("GET", &["config"]),
    ];

    let marked: Vec<(&str, &[&str])> = ROUTES
        .iter()
        .filter(|r| r.contract == Contract::MustBeValidV1)
        .map(|r| (r.method, r.pattern))
        .collect();

    assert_eq!(
        marked, expected,
        "红线名单必须是且仅是这四条，多一条少一条都要改 CLAUDE.md"
    );
    // 其余条目一律 Free（上面已钉死 MustBeValidV1 的集合，这条确保没有
    // 第三种契约值悄悄混进来）。
    assert_eq!(
        ROUTES
            .iter()
            .filter(|r| r.contract == Contract::Free)
            .count(),
        ROUTES.len() - expected.len(),
        "除四条红线外必须全部是 Contract::Free"
    );
}

/// 红线不只是表上的标记：**未配置模型**（`model: None`）时四条红线仍必须
/// 回 200 且 body 是合法 v1 形状。缺配置只是还没配置，不是错误 —— 回 404
/// 会让 TUI bootstrap 致命退出。
///
/// 回归保护：现有 handler 恰好已经正确，本条把它变成显式断言，未来有人
/// 改成 404 时会红。
#[tokio::test]
async fn redline_routes_are_200_when_model_unconfigured() {
    let c = core(cfg_with_home(tmp_home("redline"), None, "t32"));
    let q = json!({});

    // GET /config/providers —— {providers: [...], default: {...}}
    let (st, b) = handle_rest(&c, "GET", "/config/providers", &q, &json!({})).await;
    assert_eq!(st, 200, "/config/providers 缺模型时必须 200");
    assert!(
        b["providers"].is_array(),
        "providers 必须是数组，不能是 null"
    );
    assert!(
        !b["providers"].as_array().unwrap().is_empty(),
        "虚拟 t32 至少一条"
    );
    assert!(b["default"].is_object(), "default 必须是对象");

    // GET /provider —— {all: [...], default: {...}, connected: [...]}
    let (st, b) = handle_rest(&c, "GET", "/provider", &q, &json!({})).await;
    assert_eq!(st, 200, "/provider 缺模型时必须 200");
    assert!(b["all"].is_array(), "all 必须是数组，不能是 null");
    assert!(b["default"].is_object(), "default 必须是对象");
    assert!(b["connected"].is_array(), "connected 必须是数组");

    // GET /agent —— v1 agent 数组
    let (st, b) = handle_rest(&c, "GET", "/agent", &q, &json!({})).await;
    assert_eq!(st, 200, "/agent 缺模型时必须 200");
    assert!(b.is_array(), "agent 必须是数组，不能是对象");
    assert!(!b.as_array().unwrap().is_empty());
    for a in b.as_array().unwrap() {
        assert!(a["name"].is_string(), "agent 必须有 name");
        assert!(a["model"]["providerID"].is_string(), "agent 必须有 model");
    }

    // GET /config —— 配置壳
    let (st, b) = handle_rest(&c, "GET", "/config", &q, &json!({})).await;
    assert_eq!(st, 200, "/config 缺模型时必须 200");
    assert!(b["theme"].is_string(), "config 必须有 theme");
    assert!(b["model"].is_string(), "config 必须有 model");
    assert!(b["agent"].is_object(), "config 必须有 agent 对象");

    // 反向对照：非红线路由缺配置时同样 200，但它们不受红线约束，
    // 这里只断言红线四条不因缺配置退化成 404。
    let (st, _) = handle_rest(&c, "GET", "/nope/xyz", &q, &json!({})).await;
    assert_eq!(st, 404, "未实现路由仍是 404");
}

/// 未命中路由的 404 文本逐字节冻结，且**方法大小写混合**输入也回大写
/// `GET`（`method.to_ascii_uppercase()` 预处理保持不变）。
#[tokio::test]
async fn unknown_route_404_text_is_frozen_and_method_is_uppercased() {
    let c = core(cfg(None, "openai"));
    let q = json!({});

    let (st, b) = handle_rest(&c, "GET", "/nope/xyz", &q, &json!({})).await;
    assert_eq!(st, 404);
    assert_eq!(b, json!({"error": "no route: GET /nope/xyz"}));

    // 小写方法输入 → 404 文本里是大写 GET。
    let (st, b) = handle_rest(&c, "get", "/nope/xyz", &q, &json!({})).await;
    assert_eq!(st, 404);
    assert_eq!(b, json!({"error": "no route: GET /nope/xyz"}));

    // 混合大小写同样归一。
    let (st, b) = handle_rest(&c, "PoSt", "/nope", &q, &json!({})).await;
    assert_eq!(st, 404);
    assert_eq!(b, json!({"error": "no route: POST /nope"}));

    // 方法对了但路径不存在：仍 404，不是 200 空对象（FR-7.3 红线）。
    let (st, b) = handle_rest(&c, "GET", "/session/nope/deeply/unknown", &q, &json!({})).await;
    assert_eq!(st, 404);
    assert_eq!(
        b,
        json!({"error": "no route: GET /session/nope/deeply/unknown"})
    );
}

/// `match_route` 必须与 `handle_rest` 的实际分派一致：表说命中，`handle_rest`
/// 就不能回 404；表说未命中，`handle_rest` 就必须回 404。这条把元数据表
/// 钉成分派的事实来源 —— 否则表会悄悄漂移，Task 2 拆文件时就分家了。
#[tokio::test]
async fn match_route_agrees_with_handle_rest() {
    let c = core(cfg(None, "openai"));
    let q = json!({});

    // 每条路由各取一个代表性路径（字面量段用字面量，通配段用具体值）。
    let probes: &[(&str, &str)] = &[
        ("GET", "/path"),
        ("GET", "/project/current"),
        ("GET", "/config/providers"),
        ("GET", "/provider"),
        ("GET", "/provider/auth"),
        ("GET", "/model/default"),
        ("GET", "/model"),
        ("GET", "/experimental/capabilities"),
        ("GET", "/experimental/console"),
        ("GET", "/agent"),
        ("GET", "/config"),
        ("GET", "/mcp"),
        ("PUT", "/auth/prov"),
        ("DELETE", "/auth/prov"),
        ("PUT", "/provider/prov/models/m"),
        ("GET", "/session"),
        ("POST", "/session"),
        ("GET", "/session/status"),
        ("GET", "/session/ses_1"),
        ("PATCH", "/session/ses_1"),
        ("GET", "/session/ses_1/message"),
        ("POST", "/session/ses_1/model"),
        ("POST", "/session/ses_1/message"),
        ("POST", "/session/ses_1/prompt"),
        ("POST", "/session/ses_1/abort"),
        ("GET", "/session/ses_1/todo"),
        ("GET", "/session/ses_1/diff"),
        ("GET", "/session/ses_1/children"),
        ("GET", "/permission"),
        ("POST", "/permission/per_1"),
        ("POST", "/permission/per_1/reply"),
        // 未命中探针
        ("GET", "/nope"),
        ("PUT", "/session"),
        ("GET", "/session/ses_1/nope"),
        ("GET", "/config/providers/extra"),
        ("GET", ""),
        ("GET", "/session/status/extra"),
    ];

    for (method, path) in probes {
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let hit = match_route(method, &segs);
        let (st, b) = handle_rest(&c, method, path, &q, &json!({})).await;
        // 只看「未命中路由」这一种 404：handler 自己的领域 404（如
        // `PUT /provider/<未知>/models/<m>` 回 provider not found）不算。
        let no_route = b
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|e| e.starts_with("no route: "));
        if hit.is_some() {
            assert!(
                !no_route,
                "{method} {path} 在路由表里命中第 {} 条，handle_rest 却回 no-route 404",
                hit.unwrap()
            );
        } else {
            assert!(
                no_route && st == 404,
                "{method} {path} 在路由表里未命中，handle_rest 必须回 no-route 404，实得 ({st}, {b})"
            );
        }
    }
}
