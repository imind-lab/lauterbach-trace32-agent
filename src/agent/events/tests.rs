//! `shape` 的测试（Backend Modularization Task 4：从 `agent/events.rs` 的
//! `mod tests` 搬出，断言逐字不变）。

use serde_json::{Value, json};

use super::*;

fn text_part(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn call_part(id: &str, name: &str) -> Value {
    json!({ "type": "function_call", "id": id, "name": name, "args": {} })
}

fn response_part(id: &str, name: &str, output: &str) -> Value {
    json!({ "type": "function_response", "id": id, "name": name, "output": output })
}

#[test]
fn diff_parts_only_reports_new_content() {
    let mut seen = DiffState::default();
    let parts = json!([{ "type": "text", "text": "ab" }]);
    let parts: Vec<Value> = parts.as_array().unwrap().clone();
    let d1 = diff_parts(&mut seen, &parts);
    assert_eq!(
        d1,
        vec![Diff::Text {
            kind: "text",
            text: "ab".into()
        }]
    );

    // 累积快照 2：文本增量 "cd" + 新 function_call。
    let parts2 = json!([
        { "type": "text", "text": "abcd" },
        { "type": "function_call", "id": "call_1", "name": "get_state", "args": {} }
    ]);
    let parts2: Vec<Value> = parts2.as_array().unwrap().clone();
    let d2 = diff_parts(&mut seen, &parts2);
    assert_eq!(
        d2,
        vec![
            Diff::Text {
                kind: "text",
                text: "cd".into()
            },
            Diff::Part(parts2[1].clone())
        ]
    );
    // 只报变更：文本增量 + 新 function_call。
}

#[test]
fn diff_parts_new_segment_after_reported_text_emits_whole() {
    // 工具轮之后的新文本段：不与旧前缀衔接 → 全量报，prefix 切换。
    let mut seen = DiffState::default();
    let _ = diff_parts(&mut seen, &[text_part("第一段")]);
    let d = diff_parts(&mut seen, &[text_part("第二段开头")]);
    assert_eq!(
        d,
        vec![Diff::Text {
            kind: "text",
            text: "第二段开头".into()
        }]
    );
    // 第二段的后续快照按新前缀截尾。
    let d3 = diff_parts(&mut seen, &[text_part("第二段开头详细")]);
    assert_eq!(
        d3,
        vec![Diff::Text {
            kind: "text",
            text: "详细".into()
        }]
    );
}

#[test]
fn diff_parts_snapshot_replay_is_idempotent_after_deltas() {
    // 终端快照重放（或与增量已报内容一致）→ 不重报。
    let mut seen = DiffState::default();
    let _ = diff_parts(&mut seen, &[text_part("ab")]);
    let d = diff_parts(&mut seen, &[text_part("ab")]);
    assert_eq!(d, Vec::<Diff>::new(), "相同快照重放不重报");
}

#[test]
fn diff_parts_snapshot_tail_after_longer_text() {
    // 快照文本比已报前缀更长 → 只报尾增量。
    let mut seen = DiffState::default();
    let _ = diff_parts(&mut seen, &[text_part("ab")]);
    let d = diff_parts(&mut seen, &[text_part("abcd")]);
    assert_eq!(
        d,
        vec![Diff::Text {
            kind: "text",
            text: "cd".into()
        }]
    );
}

#[test]
fn diff_parts_function_call_id_dedupes_in_snapshot() {
    // 同一 function_call 在快照里重放 → 只报一次。
    let mut seen = DiffState::default();
    let parts = vec![call_part("call_1", "get_state")];
    let d1 = diff_parts(&mut seen, &parts);
    assert_eq!(d1, vec![Diff::Part(parts[0].clone())]);
    let d2 = diff_parts(&mut seen, &parts);
    assert_eq!(d2, Vec::<Diff>::new(), "同一 call id 不重复报");
}

#[test]
fn diff_parts_function_response_maps_to_material() {
    let mut seen = DiffState::default();
    let parts = vec![response_part("call_1", "get_state", "1")];
    let d = diff_parts(&mut seen, &parts);
    assert_eq!(
        d,
        vec![Diff::FunctionResponse {
            call_id: "call_1".into(),
            name: "get_state".into(),
            output: "1".into(),
        }]
    );
    // 重放 → 空。
    let d2 = diff_parts(&mut seen, &parts);
    assert_eq!(d2, Vec::<Diff>::new());
}

#[test]
fn diff_parts_mixed_snapshot_first_visit_reports_all() {
    let mut seen = DiffState::default();
    let parts = vec![
        call_part("call_1", "go"),
        text_part("正在执行…"),
        response_part("call_1", "go", "ok"),
    ];
    let d = diff_parts(&mut seen, &parts);
    assert_eq!(
        d,
        vec![
            Diff::Part(parts[0].clone()),
            Diff::Text {
                kind: "text",
                text: "正在执行…".into()
            },
            Diff::FunctionResponse {
                call_id: "call_1".into(),
                name: "go".into(),
                output: "ok".into(),
            },
        ]
    );
}

#[test]
fn diff_parts_reasoning_and_text_keep_separate_prefixes() {
    let mut seen = DiffState::default();
    let part = |t: &str| json!({ "type": "reasoning", "text": t });
    let _ = diff_parts(&mut seen, &[part("想"), text_part("话")]);
    let d = diff_parts(&mut seen, &[part("想到"), text_part("话多")]);
    assert_eq!(
        d,
        vec![
            Diff::Text {
                kind: "reasoning",
                text: "到".into()
            },
            Diff::Text {
                kind: "text",
                text: "多".into()
            }
        ],
        "reasoning 与 text 各自截尾"
    );
}

#[test]
fn part_to_v1_converts_adk_parts() {
    use crate::adk::Part;
    let p = part_to_v1(&Part::Text { text: "hi".into() });
    assert_eq!(p["type"], "text");
    assert_eq!(p["text"], "hi");

    let p = part_to_v1(&Part::Thinking {
        thinking: "想".into(),
        signature: None,
    });
    assert_eq!(p["type"], "reasoning");
    assert_eq!(p["text"], "想");

    let p = part_to_v1(&Part::FunctionCall {
        name: "get_state".into(),
        args: json!({}),
        id: Some("call_1".into()),
        thought_signature: None,
    });
    assert_eq!(p["type"], "function_call");
    assert_eq!(p["id"], "call_1");
    assert_eq!(p["name"], "get_state");

    let p = part_to_v1(&Part::FunctionResponse {
        function_response: crate::adk::FunctionResponseData::new("get_state", json!(1)),
        id: Some("call_1".into()),
        annotations: None,
    });
    assert_eq!(p["type"], "function_response");
    assert_eq!(p["name"], "get_state");
    assert_eq!(p["output"], "1");
}

// ---- route_parts（Task 10）：partial 直喂 + 前缀推进；terminal 差分 ----

#[test]
fn route_parts_partial_feed_then_terminal_dedup() {
    // 两次 partial delta + 同一流的终帧快照：文本只报增量，快照不重报。
    let mut seen = DiffState::default();
    let d1 = route_parts(&mut seen, true, &[text_part("你好，")]);
    assert_eq!(
        d1,
        vec![Diff::Text {
            kind: "text",
            text: "你好，".into()
        }]
    );
    let d2 = route_parts(&mut seen, true, &[text_part("世界")]);
    assert_eq!(
        d2,
        vec![Diff::Text {
            kind: "text",
            text: "世界".into()
        }]
    );
    let d3 = route_parts(&mut seen, false, &[text_part("你好，世界")]);
    assert_eq!(d3, Vec::<Diff>::new(), "快照已被 partial 前缀覆盖，不重报");
}

#[test]
fn route_parts_partial_reasoning_keeps_own_prefix() {
    let mut seen = DiffState::default();
    let part = |t: &str| json!({ "type": "reasoning", "text": t });
    let _ = route_parts(&mut seen, true, &[part("想")]);
    let _ = route_parts(&mut seen, true, &[text_part("话")]);
    let d = route_parts(&mut seen, false, &[part("想到"), text_part("话多")]);
    assert_eq!(
        d,
        vec![
            Diff::Text {
                kind: "reasoning",
                text: "到".into()
            },
            Diff::Text {
                kind: "text",
                text: "多".into()
            }
        ],
        "reasoning/text 前缀各自推进，快照只报尾部增量"
    );
}

#[test]
fn route_parts_terminal_emits_call_and_response_tails() {
    // 终帧快照：新 function_call + 新文本段 + 工具结果。
    let mut seen = DiffState::default();
    let d = route_parts(
        &mut seen,
        false,
        &[
            call_part("call_1", "get_state"),
            text_part("分析中…"),
            response_part("call_1", "get_state", "1"),
        ],
    );
    assert_eq!(
        d,
        vec![
            Diff::Part(call_part("call_1", "get_state")),
            Diff::Text {
                kind: "text",
                text: "分析中…".into()
            },
            Diff::FunctionResponse {
                call_id: "call_1".into(),
                name: "get_state".into(),
                output: "1".into(),
            },
        ]
    );
    // 重放 → 空。
    let d2 = route_parts(
        &mut seen,
        false,
        &[
            call_part("call_1", "get_state"),
            text_part("分析中…"),
            response_part("call_1", "get_state", "1"),
        ],
    );
    assert_eq!(d2, Vec::<Diff>::new());
}

#[test]
fn route_parts_partial_function_call_dedupes_terminal_replay() {
    // 防御性：partial 里出现 function_call（理论上 tool call 只在终帧），
    // 终帧重放同 id 不重复报。
    let mut seen = DiffState::default();
    let d1 = route_parts(&mut seen, true, &[call_part("call_1", "get_state")]);
    assert_eq!(d1, vec![Diff::Part(call_part("call_1", "get_state"))]);
    let d2 = route_parts(&mut seen, false, &[call_part("call_1", "get_state")]);
    assert_eq!(d2, Vec::<Diff>::new(), "同 call id 终帧重放不重复报");
}
