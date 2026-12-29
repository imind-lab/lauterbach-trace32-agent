//! `translate` 的测试（Backend Modularization Task 4：从 `translate/mod.rs` 的
//! `mod tests` 搬出，断言逐字不变）。断言对象分散在 `text` / `state` /
//! `part_stream` / `tool_pairing` 四个模块，所以这里仍是一个测试模块。

use super::*;
use crate::adk::async_trait;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

type PubLog = Arc<Mutex<Vec<(String, Value)>>>;

/// 记录型 [`Publish`]：把发布出去的 (type, data) 收进一个 `Vec` 供断言。
struct Recorder(PubLog);

#[async_trait]
impl Publish for Recorder {
    async fn publish(&self, t: &str, d: Value) {
        self.0.lock().unwrap().push((t.to_string(), d));
    }
}

fn recorder() -> (PubLog, Arc<dyn Publish>) {
    let log: PubLog = Arc::new(Mutex::new(Vec::new()));
    (log.clone(), Arc::new(Recorder(log)) as Arc<dyn Publish>)
}

fn stream(
    message_id: &str,
    parts: Arc<Mutex<Vec<Value>>>,
    publish: Arc<dyn Publish>,
) -> PartStream {
    PartStream::new(message_id.into(), "ses1".into(), parts, publish)
}

// 1) 相邻同类 text 合并成一个 part 且只发一次更新；跨类型（text→reasoning）
//    先收口前块补 time.end；``` 开头块不参与合并；工具 part 打断文本块。
#[tokio::test]
async fn partstream_merge_rules() {
    let parts = Arc::new(Mutex::new(Vec::new()));
    let (log, publish) = recorder();
    let mut s = stream("m1", parts.clone(), publish);
    s.add(json!({"id":"p1","type":"text","text":"hel","time":{"start":1}}))
        .await;
    s.add(json!({"id":"p2","type":"text","text":"lo"})).await;
    {
        let parts = parts.lock().unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[0]["text"], "hello");
        assert_eq!(parts[0]["id"], "p1"); // 保留首 part 的 id
    }
    // 锁不跨 await（clippy `await_holding_lock` 抓的就是这条）：先在锁里把要断言
    // 的值拷出来，再放锁。
    let updates: Vec<(String, Value)> = {
        let guard = log.lock().unwrap();
        // p1 相关更新恰好两次：add 初始 publish + 合并后 publish（都保留首 id）
        guard
            .iter()
            .filter(|(t, d)| t == "message.part.updated" && d["part"]["id"] == "p1")
            .cloned()
            .collect()
    };
    assert_eq!(updates.len(), 2);
    assert_eq!(
        updates[1].1["part"]["text"], "hello",
        "第二次更新必须携带合并后的文本"
    );

    // text → reasoning 跨类型：前块收口补 time.end
    s.add(json!({"id":"p3","type":"reasoning","text":"think"}))
        .await;
    {
        let parts = parts.lock().unwrap();
        assert_eq!(parts.len(), 2);
    }
    // 同上：锁不跨 await。
    let saw_end: bool = {
        let guard = log.lock().unwrap();
        guard.iter().any(|(t, d)| {
            t == "message.part.updated"
                && d["part"]["id"] == "p1"
                && d["part"]["time"]["end"].is_number()
        })
    };
    assert!(saw_end, "跨类型必须先给前块补 time.end");

    // ``` 开头块不参与合并（输出块独立成 part）；独立 parts 隔离消息
    let parts2 = Arc::new(Mutex::new(Vec::new()));
    let mut s2 = stream("m2", parts2.clone(), recorder().1);
    s2.add(json!({"id":"a","messageID":"m2","sessionID":"ses1","type":"text","text":"head"}))
        .await;
    s2.add(
        json!({"id":"b","messageID":"m2","sessionID":"ses1","type":"text","text":"```\ncode\n```"}),
    )
    .await;
    s2.add(json!({"id":"c","messageID":"m2","sessionID":"ses1","type":"text","text":"tail"}))
        .await;
    let ids: Vec<String> = parts2
        .lock()
        .unwrap()
        .iter()
        .map(|p| p["text"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        ids,
        vec!["head", "```\ncode\n```", "tail"],
        "输出块不得吸收相邻文本"
    );

    // 工具 part 打断文本块：后续 text 不再合并进之前的块
    let parts3 = Arc::new(Mutex::new(Vec::new()));
    let mut s3 = stream("m3", parts3.clone(), recorder().1);
    s3.add(json!({"id":"x","messageID":"m3","sessionID":"ses1","type":"text","text":"one"}))
        .await;
    s3.add(json!({"id":"y","messageID":"m3","sessionID":"ses1","type":"tool","state":{"status":"running"}})).await;
    s3.add(json!({"id":"z","messageID":"m3","sessionID":"ses1","type":"text","text":"two"}))
        .await;
    let blocks: Vec<String> = parts3
        .lock()
        .unwrap()
        .iter()
        .map(|p| p["text"].as_str().unwrap_or("(tool)").to_string())
        .collect();
    assert_eq!(
        blocks,
        vec!["one", "(tool)", "two"],
        "工具 part 必须打断文本块"
    );
}

// 1b) F11：合并路径不得丢 `error` 标记。模型流中途 500 时，`turn.rs` 的错误
//     part 带 `error: true`；若它前面已有普通 text part，相邻合并会把错误文本
//     并进前块 —— 改前合并分支只写 `text`，`error` 标记随之消失，TUI 把错误
//     渲染成普通助手文本（无重试按钮、无错误着色）。两种形态都必须保住：
//     (a) 文本 part 之后跟错误 part（无前驱可合并 → 独立 part，error 保留）；
//     (b) 两个 text part 先合并、错误随后到达并进同一块 —— error 不得消失。
#[tokio::test]
async fn partstream_merge_keeps_error_flag() {
    // (a) 错误 part 前没有可合并的 text（占位已退役）→ 独立 part 带 error。
    let parts_a = Arc::new(Mutex::new(Vec::new()));
    let (log_a, publish_a) = recorder();
    let mut s = stream("ma", parts_a.clone(), publish_a);
    let mut err = s.new_part("text");
    err["text"] = json!("\n[agent 错误] boom");
    err["error"] = json!(true);
    s.add(err).await;
    {
        let parts = parts_a.lock().unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["error"], true, "错误 part 必须保留 error 标记");
    }
    let saw_err = {
        let log = log_a.lock().unwrap();
        log.iter()
            .any(|(t, d)| t == "message.part.updated" && d["part"]["error"] == true)
    };
    assert!(saw_err, "error 标记必须随 message.part.updated 发布");

    // (b) 两段 text 先合并，错误随后并进同一块 → error 标记不得在合并中丢失。
    //     锁不跨 await（与 `partstream_merge_rules` 同款写法）：断言用的值先
    //     拷出锁作用域，再 `.await`。
    let parts = Arc::new(Mutex::new(Vec::new()));
    let (log, publish) = recorder();
    let mut s = stream("mb", parts.clone(), publish);
    s.add(json!({"id":"p1","type":"text","text":"前半段"}))
        .await;
    s.add(json!({"id":"p2","type":"text","text":"后半段"}))
        .await;
    let merged = { parts.lock().unwrap().clone() };
    assert_eq!(merged.len(), 1, "相邻 text 必须已合并");
    assert_eq!(merged[0]["text"], "前半段后半段");
    let mut err = s.new_part("text");
    err["text"] = json!("\n[agent 错误] model 500");
    err["error"] = json!(true);
    s.add(err).await;
    let merged = { parts.lock().unwrap().clone() };
    assert_eq!(merged.len(), 1, "错误文本必须并进同一块（合并语义不变）");
    let p = &merged[0];
    assert_eq!(p["text"], "前半段后半段\n[agent 错误] model 500");
    assert_eq!(
        p["error"], true,
        "F11：合并路径丢掉 error 标记 = 错误渲染成普通文本（改前红）"
    );
    let log = log.lock().unwrap();
    assert!(
        log.iter().any(|(t, d)| {
            t == "message.part.updated"
                && d["part"]["id"] == "p1"
                && d["part"]["error"] == true
                && d["part"]["text"].as_str().unwrap().contains("[agent 错误]")
        }),
        "合并后的错误块必须以 error: true 发布"
    );
}

// 2) 占位：首个真实内容到达 → parts 里移除占位 + 发布 text="" ignored=true 副本
#[tokio::test]
async fn placeholder_cleared_on_first_content() {
    let parts = Arc::new(Mutex::new(vec![json!({
        "id": "ph", "messageID": "m1", "sessionID": "ses1",
        "type": "text", "text": "思考中…", "time": {"start": 99},
    })]));
    let (log, publish) = recorder();
    let mut s = stream("m1", parts.clone(), publish);
    s.set_placeholder(parts.lock().unwrap()[0].clone());
    s.add(json!({"id":"r1","type":"text","text":"real"})).await;
    {
        let parts = parts.lock().unwrap();
        assert_eq!(parts.len(), 1, "占位必须被移除");
        assert_eq!(parts[0]["id"], "r1");
    }
    let log = log.lock().unwrap();
    assert!(log.iter().any(|(t, d)| {
        t == "message.part.updated"
            && d["part"]["id"] == "ph"
            && d["part"]["text"] == ""
            && d["part"]["ignored"] == true
    }));
}

// 4) 占位被宿主改写后（events.rs `placeholder_become` 语义：改同 id part
//    的 text，不经过 add）再 add 首个真实内容，仍必须按 **id** 退役它——
//    按值匹配会因文本被改写而失联，新 part 会与占位相邻合并、`error` 等
//    字段被丢弃（M3 场景 5 实锤：错误 part 并进 🤔 且丢 error 键）。
#[tokio::test]
async fn placeholder_retired_by_id_after_host_rewrite() {
    let parts = Arc::new(Mutex::new(vec![json!({
        "id": "ph", "messageID": "m1", "sessionID": "ses1",
        "type": "text", "text": "⏳ 启动中…",
    })]));
    let (log, publish) = recorder();
    let mut s = stream("m1", parts.clone(), publish);
    s.set_placeholder(parts.lock().unwrap()[0].clone());
    // 宿主导表：文本改掉，id 不变（等价 placeholder_become）。
    {
        let mut parts = parts.lock().unwrap();
        parts[0]["text"] = json!("🤔 分析中…");
    }
    let mut err = s.new_part("text");
    err["text"] = json!("\n[agent 错误] boom");
    err["error"] = json!(true);
    s.add(err).await;
    {
        let parts = parts.lock().unwrap();
        assert_eq!(parts.len(), 1, "改写后的占位同样必须被移除");
        let p = &parts[0];
        assert!(
            p["id"].as_str().unwrap().starts_with("prt_"),
            "残留的必须是新 part"
        );
        assert_eq!(
            p["text"], "\n[agent 错误] boom",
            "错误 part 独立，不得并入占位"
        );
        assert_eq!(p["error"], true, "error 字段不得在合并中丢失");
    }
    // hidden 帧用**当前（改写后）**的占位版本置空，而非登记的旧克隆。
    let log = log.lock().unwrap();
    let hidden = log
        .iter()
        .find(|(t, d)| t == "message.part.updated" && d["part"]["id"] == "ph")
        .expect("占位隐退帧");
    assert_eq!(hidden.1["part"]["ignored"], true);
    assert_eq!(hidden.1["part"]["text"], "");
}

// 3) 输出块：emit_tool_output 插到本工具 part 之后（id 排序位）、``` 围栏、正文 strip
#[tokio::test]
async fn tool_output_block_insertion() {
    let parts = Arc::new(Mutex::new(vec![
        json!({"id":"prt_00000000000000001","messageID":"m1","sessionID":"ses1","type":"tool"}),
        json!({"id":"prt_09999999999999999","messageID":"m1","sessionID":"ses1","type":"text","text":"later"}),
    ]));
    let (log, publish) = recorder();
    let mut s = stream("m1", parts.clone(), publish);
    let prev = json!({"id":"prt_00000000000000001","type":"tool"});
    s.emit_tool_output(&prev, "D:0x20000000 data").await;
    {
        let parts = parts.lock().unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0]["id"], "prt_00000000000000001");
        assert_eq!(parts[1]["type"], "text");
        assert_eq!(parts[1]["text"], "```\nD:0x20000000 data\n```");
        assert_eq!(parts[2]["id"], "prt_09999999999999999");
        // 真实 id 是 prt_<17 位数字>（字典序 == 数值序）：新 id 必须落在 prev 与 next 之间
        let mid = parts[1]["id"].as_str().unwrap();
        assert!(
            mid > "prt_00000000000000001" && mid < "prt_09999999999999999",
            "插入位 id 必须在 prev 与 next 之间（got {mid}）"
        );
    }
    let log = log.lock().unwrap();
    assert_eq!(
        log.iter()
            .filter(|(t, _)| t == "message.part.updated")
            .count(),
        1
    );
}

#[tokio::test]
async fn emit_tool_output_skips_empty_none_null_and_tail_append() {
    let parts = Arc::new(Mutex::new(vec![json!({"id":"p_tool","type":"tool"})]));
    let (log, publish) = recorder();
    let mut s = stream("m1", parts.clone(), publish);
    let prev = json!({"id":"p_tool","type":"tool"});
    s.emit_tool_output(&prev, "").await;
    s.emit_tool_output(&prev, "  \n ").await;
    s.emit_tool_output(&prev, "None").await;
    s.emit_tool_output(&prev, "  null  ").await;
    {
        let parts = parts.lock().unwrap();
        assert_eq!(parts.len(), 1, "空/None/null 输出不得插入");
    }
    assert_eq!(log.lock().unwrap().len(), 0);
    // 无 next → 追加到末尾
    s.emit_tool_output(&prev, "tail-out").await;
    {
        let parts = parts.lock().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1]["text"], "```\ntail-out\n```");
    }
}

// 4) clean_output: "content='abc'" 剥壳、带 name= 尾巴剥、无前缀原样
#[test]
fn clean_output_strips_repr() {
    assert_eq!(
        clean_output("content='D:0x20000000 data'"),
        "D:0x20000000 data"
    );
    assert_eq!(clean_output("content='abc' name='read_memory'"), "abc");
    assert_eq!(clean_output("content=\"double quoted\""), "double quoted");
    assert_eq!(clean_output("plain"), "plain");
    assert_eq!(clean_output(""), "");
    // 引号内包含转义引号
    assert_eq!(clean_output(r#"content='it\'s fine'"#), "it's fine");
    // 无边界候选 → 原样
    assert_eq!(clean_output("content=broken"), "content=broken");
}

// 5) finished_state: [TOOL FAILED] 前缀 → error 态；否则 completed
#[test]
fn finished_state_error_on_tool_failed() {
    let prev = json!({"status":"running","input":{"address":"D:0x20000000"},"time":{"start":10}});
    let st = finished_state(&prev, "read_memory", None, "[TOOL FAILED] no response");
    assert_eq!(st["status"], "error");
    assert_eq!(st["error"], "[TOOL FAILED] no response");
    assert_eq!(st["input"]["address"], "D:0x20000000");
    assert_eq!(st["time"]["start"], 10);
    assert!(st["time"]["end"].is_number());

    let st2 = finished_state(&prev, "read_memory", None, "ok data");
    assert_eq!(st2["status"], "completed");
    assert_eq!(st2["output"], "ok data");
    assert_eq!(st2["title"], "read_memory");
    assert_eq!(st2["time"]["start"], 10);
}

// 6) ToolPairing: call_id 命中优先；无 call_id 按名字队列 FIFO
#[test]
fn toolpairing_callid_then_name_queue() {
    let mut tp = ToolPairing::new();
    tp.register("call1", "break_", json!({"id":"p1"}));
    tp.register("", "go", json!({"id":"p2"}));
    tp.register("", "go", json!({"id":"p3"}));
    assert_eq!(tp.take("call1", "break_").unwrap()["id"], "p1");
    // call_id 无命中 → 名字队列 FIFO
    assert_eq!(tp.take("call2", "go").unwrap()["id"], "p2");
    assert_eq!(tp.take("", "go").unwrap()["id"], "p3");
    assert!(tp.take("", "go").is_none());
}

// 7) update_part：按 id 写回 parts 表 + publish（Python 列表元素别名在
//    Rust 克隆语义下必须显式写回，否则 GET /message 读到过期的 running 态）
#[tokio::test]
async fn update_part_writes_back_and_publishes() {
    let parts = Arc::new(Mutex::new(vec![json!({
        "id": "prt_00000000000000001", "messageID": "m1", "sessionID": "ses1",
        "type": "tool", "state": {"status": "running"},
    })]));
    let (log, publish) = recorder();
    let mut s = stream("m1", parts.clone(), publish);
    let done = json!({
        "id": "prt_00000000000000001", "messageID": "m1", "sessionID": "ses1",
        "type": "tool", "state": {"status": "completed", "output": "ok"},
    });
    s.update_part(&done).await;
    {
        let parts = parts.lock().unwrap();
        assert_eq!(parts[0]["state"]["status"], "completed");
        assert_eq!(parts[0]["state"]["output"], "ok");
        assert_eq!(parts.len(), 1, "写回不得增删条目");
    }
    let log = log.lock().unwrap();
    assert_eq!(
        log.iter()
            .filter(|(t, _)| t == "message.part.updated")
            .count(),
        1
    );
}

// 纯函数其余：tool_input / fence_for / tool_state_running / close 幂等
#[test]
fn tool_input_parses_json_object_only() {
    assert_eq!(tool_input(""), json!({}));
    assert_eq!(
        tool_input(r#"{"address":"D:0x20000000","size":16}"#),
        json!({"address":"D:0x20000000","size":16})
    );
    assert_eq!(tool_input("size=16"), json!({"raw":"size=16"}));
    assert_eq!(tool_input("[1,2]"), json!({"raw":"[1,2]"}));
    assert_eq!(tool_input("not 'json'"), json!({"raw":"not 'json'"}));
}

#[test]
fn fence_for_longest_runs_plus_one_min_three() {
    assert_eq!(fence_for("plain"), "```");
    assert_eq!(fence_for("a`b"), "```"); // 最长 1 → max(3, 2) = 3
    assert_eq!(fence_for("a````b"), "`````");
    assert_eq!(fence_for("````` + `"), "``````");
}

#[test]
fn tool_state_running_shape() {
    let st = tool_state_running("read_memory", Some(r#"{"address":"D:0x20000000"}"#));
    assert_eq!(st["status"], "running");
    assert_eq!(st["title"], "read_memory");
    assert_eq!(st["input"]["address"], "D:0x20000000");
    assert!(st["metadata"].is_object());
    assert!(st["time"]["start"].is_number());
    let st2 = tool_state_running("go", None);
    assert_eq!(st2["input"], json!({}));
}

// 跨类型收口走 close：幂等、补一次 end、publish 一次
#[tokio::test]
async fn close_idempotent_publishes_end_once() {
    let parts = Arc::new(Mutex::new(Vec::new()));
    let (log, publish) = recorder();
    let mut s = stream("m1", parts.clone(), publish);
    s.add(json!({"id":"p1","type":"text","text":"abc","time":{"start":5}}))
        .await;
    s.close().await;
    s.close().await;
    let log = log.lock().unwrap();
    let end_events: Vec<_> = log
        .iter()
        .filter(|(t, d)| {
            t == "message.part.updated"
                && d["part"]["id"] == "p1"
                && d["part"]["time"]["end"].is_number()
        })
        .collect();
    assert_eq!(end_events.len(), 1, "close 补 time.end 只 publish 一次");
    let p1 = parts.lock().unwrap();
    assert!(p1[0]["time"]["end"].is_number());
}
