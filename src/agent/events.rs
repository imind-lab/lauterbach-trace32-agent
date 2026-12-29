//! Event translator (M3 Task 9) + full turn loop (M3 Task 10): turns the
//! parts of each adk `Event` into v1 `PartStream` material and drives one
//! `runner.run` stream end to end.
//!
//! Probe-pinned contract (`tests/adk_probe.rs`, defaults `StreamingMode::SSE`):
//! - partial events carry **per-chunk delta** content (one part per SSE
//!   chunk, so each is already incremental; tool calls are only emitted in
//!   the terminal event — openai_compatible.rs emits the accumulated
//!   `FunctionCall` parts on `partial: false`);
//! - the terminal event (`partial: false`, `turn_complete`) carries the
//!   **accumulated snapshot**; tool results arrive as `FunctionResponse`
//!   parts on later events (llm_agent.rs:2950 sets
//!   `event.llm_response.content = Some(result.content)`).
//!
//! Division of labor that follows from the probe:
//! - partial (delta) parts feed straight into the `PartStream` while
//!   **advancing the diff state's seen-prefixes** (a delta is a fragment, not
//!   a prefix of the previous one, so diffing partials would corrupt the
//!   state — and without recording them, the terminal snapshot would be
//!   re-emitted in full);
//! - terminal (snapshot) parts go through `diff_parts`, which emits only what
//!   the diff state has not reported yet: tails of text/reasoning parts that
//!   extend the already-reported prefix, and call ids not seen before. A
//!   replayed snapshot yields nothing.
//!
//! `run_turn` (Task 10) drives the turn order: assistant message →
//! placeholder → lazy runtime → runner stream → diff consumption → one
//! shared finish contract (close → completed → updated → touch → idle) on
//! normal, error, cancelled and startup-failure paths alike (a missing close
//! leaves the TUI message stuck in the unfinished render state).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use serde_json::json;

use crate::adk::futures::StreamExt;
use crate::adk::session::CreateRequest;
use crate::adk::{Content, Event};
use crate::direct::rest::Core;
use crate::direct::shape;
use crate::direct::translate::{
    PartStream, Publish, ToolPairing, clean_output, finished_state, tool_state_running,
};
use crate::safety::hitl::HitlHandler;
use crate::safety::policy::TierPolicy;

use tokio_util::sync::CancellationToken;

const PLACEHOLDER_START: &str = "⏳ 正在启动 TRACE32 调试智能体（连接 MCP + 目标板）…";
const PLACEHOLDER_READY: &str = "🤔 智能体正在分析（连接已就绪）…";

/// Material extracted from one event's parts, consumed by the turn loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Diff {
    /// Text (or reasoning) delta; `kind` is the v1 part type
    /// ("text" | "reasoning"), so the loop can pick the part type.
    Text { kind: &'static str, text: String },
    /// A whole new part snapshot (function_call and similar).
    Part(Value),
    /// A tool result surfaced as a FunctionResponse part.
    FunctionResponse {
        call_id: String,
        name: String,
        output: String,
    },
}

/// Seen-state for one assistant message's terminal-snapshot diffs.
#[derive(Debug, Default)]
pub struct DiffState {
    /// Last `text` snapshot content already reported (prefix for tails).
    text_prefix: String,
    /// Last `reasoning` snapshot content already reported.
    reasoning_prefix: String,
    /// Function call ids already reported (terminal replay guard).
    reported_calls: BTreeSet<String>,
    /// Function response ids already reported.
    reported_responses: BTreeSet<String>,
}

/// Convert an adk `Part` into a v1-shaped part map for the TUI.
pub fn part_to_v1(part: &crate::adk::Part) -> Value {
    match part {
        crate::adk::Part::Text { text } => json!({ "type": "text", "text": text }),
        crate::adk::Part::Thinking { thinking, .. } => {
            json!({ "type": "reasoning", "text": thinking })
        }
        crate::adk::Part::FunctionCall { name, args, id, .. } => json!({
            "type": "function_call",
            "id": id.clone().unwrap_or_default(),
            "name": name,
            "args": args,
        }),
        crate::adk::Part::FunctionResponse {
            function_response,
            id,
            ..
        } => json!({
            "type": "function_response",
            "id": id.clone().unwrap_or_default(),
            "name": function_response.name,
            "output": function_response.response.to_string(),
        }),
        _ => json!({ "type": "unknown" }),
    }
}

/// Emit the un-seen tail of a text/reasoning part: parts that start with the
/// already-reported prefix are merges of things we streamed (or a replay) and
/// only their tail is new; anything else is a new segment, emitted in full.
fn emit_text(seen: &mut String, kind: &'static str, text: &str, out: &mut Vec<Diff>) {
    if text.starts_with(seen.as_str()) {
        let known = seen.chars().count();
        let delta: String = text.chars().skip(known).collect();
        if !delta.is_empty() {
            out.push(Diff::Text { kind, text: delta });
        }
    } else {
        out.push(Diff::Text {
            kind,
            text: text.to_string(),
        });
    }
    *seen = text.to_string();
}

/// Diff parts of a **terminal** (snapshot) event against `seen`, returning
/// only material not reported yet.
///
/// Partial events must not be routed here (see module docs): their parts are
/// already incremental and are fed straight into the `PartStream` via
/// [`route_parts`].
pub fn diff_parts(seen: &mut DiffState, parts: &[Value]) -> Vec<Diff> {
    let mut out = Vec::new();
    for part in parts {
        match part.get("type").and_then(Value::as_str) {
            Some("text") => emit_text(&mut seen.text_prefix, "text", text_of(part), &mut out),
            Some("reasoning") => emit_text(
                &mut seen.reasoning_prefix,
                "reasoning",
                text_of(part),
                &mut out,
            ),
            Some("function_call") => {
                let cid = part.get("id").and_then(Value::as_str).unwrap_or("");
                if cid.is_empty() || seen.reported_calls.insert(cid.to_string()) {
                    out.push(Diff::Part(part.clone()));
                }
            }
            Some("function_response") => {
                let cid = part.get("id").and_then(Value::as_str).unwrap_or("");
                if cid.is_empty() || seen.reported_responses.insert(cid.to_string()) {
                    out.push(Diff::FunctionResponse {
                        call_id: cid.to_string(),
                        name: part
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        output: part
                            .get("output")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// Route one event's parts through the diff state, returning the material
/// for the PartStream.
///
/// Partial (delta) events: each part is emitted in full **and** the seen
/// prefixes advance — otherwise the terminal snapshot of the same stream
/// re-emits everything (an empty prefix matches any text). Function call ids
/// are recorded too, so a terminal replay of a partial-emitted call is
/// deduplicated.
///
/// Terminal (snapshot) events: delegate to [`diff_parts`].
pub fn route_parts(seen: &mut DiffState, partial: bool, parts: &[Value]) -> Vec<Diff> {
    if !partial {
        return diff_parts(seen, parts);
    }
    let mut out = Vec::new();
    for part in parts {
        match part.get("type").and_then(Value::as_str) {
            Some("text") => {
                let t = text_of(part);
                seen.text_prefix.push_str(t);
                out.push(Diff::Text {
                    kind: "text",
                    text: t.to_string(),
                });
            }
            Some("reasoning") => {
                let t = text_of(part);
                seen.reasoning_prefix.push_str(t);
                out.push(Diff::Text {
                    kind: "reasoning",
                    text: t.to_string(),
                });
            }
            Some("function_call") => {
                let cid = part.get("id").and_then(Value::as_str).unwrap_or("");
                if cid.is_empty() || seen.reported_calls.insert(cid.to_string()) {
                    out.push(Diff::Part(part.clone()));
                }
            }
            Some("function_response") => {
                let cid = part.get("id").and_then(Value::as_str).unwrap_or("");
                if cid.is_empty() || seen.reported_responses.insert(cid.to_string()) {
                    out.push(Diff::FunctionResponse {
                        call_id: cid.to_string(),
                        name: part
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        output: part
                            .get("output")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    });
                }
            }
            _ => {}
        }
    }
    out
}

fn text_of(part: &Value) -> &str {
    part.get("text").and_then(Value::as_str).unwrap_or("")
}

// ------------------------------------------------------------- run_turn

/// The session's model selection (`{providerID, modelID}`), if any.
fn session_model(core: &Core, sid: &str) -> Option<Value> {
    let sessions = core.sessions.lock().unwrap();
    sessions.get(sid).and_then(|s| s.get("model")).cloned()
}

/// Advance `session.time.updated` and publish `session.updated` (the TUI
/// treats a stale session timestamp as "QUEUED" residue).
fn touch_session(core: &Core, sid: &str) {
    let info = {
        let mut sessions = core.sessions.lock().unwrap();
        let Some(sess) = sessions.get_mut(sid) else {
            return;
        };
        sess["time"]["updated"] = json!(shape::now_ms());
        sess.clone()
    };
    core.publish("session.updated", json!({ "sessionID": sid, "info": info }));
}

/// Replace the stored copy of the assistant message (matched by id) with the
/// finished `asst`. Rust clones break the Python list-element aliasing, so
/// `time.completed`/`error` must be written back or `GET /message` hydrates
/// a message stuck in the unfinished render state.
fn writeback_message(core: &Core, sid: &str, asst: &Value) {
    let id = asst.get("id").and_then(Value::as_str).unwrap_or("");
    let mut msgs = core.messages.lock().unwrap();
    if let Some(list) = msgs.get_mut(sid)
        && let Some(last) = list.last_mut()
        && last.get("id").and_then(Value::as_str) == Some(id)
    {
        *last = asst.clone();
    }
}

/// Mutate the placeholder part in the parts table and publish the update
/// (the reference mutates the single aliased dict; here the cell copy is the
/// source of truth for later hydrations).
fn placeholder_become(
    core: &Core,
    cell: &Arc<Mutex<Vec<Value>>>,
    ph: &Value,
    text: &str,
    error: bool,
) {
    let id = ph.get("id").and_then(Value::as_str).unwrap_or("");
    let mut updated = ph.clone();
    updated["text"] = json!(text);
    if error {
        updated["error"] = json!(true);
    }
    if let Some(p) = cell
        .lock()
        .unwrap()
        .iter_mut()
        .find(|p| p.get("id").and_then(Value::as_str) == Some(id))
    {
        *p = updated.clone();
    }
    core.publish("message.part.updated", json!({ "part": updated }));
}

/// The shared finish contract (normal / error / cancelled / startup-failure):
/// close the stream, stamp `time.completed`, publish, touch the session,
/// then idle. Missing any step leaves the TUI message unfinished.
async fn finish_contract(core: &Arc<Core>, sid: &str, asst: &mut Value, stream: &mut PartStream) {
    stream.close();
    asst["time"]["completed"] = json!(shape::now_ms());
    writeback_message(core, sid, asst);
    core.publish("message.updated", json!({ "info": asst.clone() }));
    touch_session(core, sid);
    core.publish(
        "session.status",
        json!({ "sessionID": sid, "status": { "type": "idle" } }),
    );
    core.publish("session.idle", json!({ "sessionID": sid }));
}

/// User abort: keep the generated parts, mark the message aborted and idle
/// (opencode aborted-message shape: `error.state = "aborted"`).
async fn finish_cancelled(core: &Arc<Core>, sid: &str, asst: &mut Value, stream: &mut PartStream) {
    let mut p = stream.new_part("text");
    p["text"] = json!("\n⏹ 已取消（用户中止执行）\n");
    stream.add(p);
    stream.close();
    asst["time"]["completed"] = json!(shape::now_ms());
    asst["error"] = json!({
        "type": "error",
        "isRetryable": false,
        "state": "aborted",
        "message": "用户中止执行",
    });
    writeback_message(core, sid, asst);
    core.publish("message.updated", json!({ "info": asst.clone() }));
    touch_session(core, sid);
    core.publish(
        "session.status",
        json!({ "sessionID": sid, "status": { "type": "idle" } }),
    );
    core.publish("session.idle", json!({ "sessionID": sid }));
}

/// Runtime bring-up failure: the placeholder becomes an error marker, then
/// the regular finish contract runs (the reference locks this shape too).
async fn startup_failed(
    core: &Arc<Core>,
    sid: &str,
    asst: &mut Value,
    stream: &mut PartStream,
    cell: &Arc<Mutex<Vec<Value>>>,
    ph: &Value,
    err: &str,
) {
    eprintln!("[direct] turn {sid}: agent 启动失败: {err}");
    placeholder_become(core, cell, ph, &format!("❌ agent 启动失败：{err}"), true);
    finish_contract(core, sid, asst, stream).await;
}

/// 有效模型配置：会话选真实 provider 时按 config.json 的 baseURL/apiKey
/// 构建；否则回落全局设置（env/config.json 默认模型）。
struct EffectiveModel {
    model: String,
    base_url: String,
    api_key: String,
    label: String,
}

fn resolve_effective_model(
    core: &Core,
    sid: &str,
    settings: &crate::config::Config,
) -> EffectiveModel {
    if let Some(m) = session_model(core, sid) {
        let pid = m
            .get("providerID")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let mid = m
            .get("modelID")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !pid.is_empty() && pid != shape::PROVIDER_ID {
            let cfg = crate::config_json::load_config_json(&settings.home);
            let opts = cfg
                .get("provider")
                .and_then(Value::as_object)
                .and_then(|p| p.get(pid))
                .and_then(Value::as_object)
                .and_then(|e| e.get("options"))
                .and_then(Value::as_object);
            let base = opts
                .and_then(|o| o.get("baseURL"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if let (Some(base), Some(mid)) = (base, (!mid.is_empty()).then(|| mid.to_string())) {
                let key = opts
                    .and_then(|o| o.get("apiKey"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("none")
                    .to_string();
                return EffectiveModel {
                    label: format!("{pid}/{mid}"),
                    model: mid,
                    base_url: base,
                    api_key: key,
                };
            }
            eprintln!(
                "[direct] config.json 无 provider.{pid} 可用段（缺 baseURL 或段不存在），保持当前默认"
            );
        }
    }
    EffectiveModel {
        model: settings.model.clone().unwrap_or_default(),
        base_url: settings.openai_base_url.clone(),
        api_key: settings.openai_api_key.clone(),
        label: settings
            .model
            .clone()
            .unwrap_or_else(|| "未配置模型".to_string()),
    }
}

/// Lazily build (and cache per sid) the agent runtime: MCP toolsets +
/// policy + HITL handler + runner. Failures are not cached so the next
/// prompt can retry. 缓存按会话 + 有效模型键校验，模型切换时关闭旧 toolset
/// 并重建。
async fn ensure_runtime(
    core: &Arc<Core>,
    sid: &str,
) -> Result<Arc<crate::agent::AgentRuntime>, String> {
    let settings = core.settings();
    let effective = resolve_effective_model(core, sid, &settings);
    let desired_key =
        crate::agent::model_key(&effective.model, &effective.base_url, &effective.api_key);
    {
        let agents = core.agents.lock().unwrap();
        if let Some(rt) = agents.get(sid)
            && rt.model_key == desired_key
        {
            return Ok(rt.clone());
        }
    }
    let old = { core.agents.lock().unwrap().remove(sid) };
    if let Some(old) = old {
        old.close_all().await;
    }
    let mut servers =
        crate::mcp::config::parse_servers_with_home(&settings.servers, &settings.home)
            .map_err(|e| format!("MCP 配置加载失败：{e}"))?;
    crate::mcp::config::apply_connection_env_defaults(&mut servers, &settings);
    let toolsets = crate::mcp::registry::connect_servers(&servers).await?;
    let policy = Arc::new(TierPolicy::new(settings.profile, settings.regions.clone()));
    let hitl = Arc::new(HitlHandler::new(core.clone()));
    let mut effective_settings = settings;
    effective_settings.model = Some(effective.model.clone());
    effective_settings.openai_base_url = effective.base_url.clone();
    effective_settings.openai_api_key = effective.api_key.clone();
    let rt = crate::agent::assemble(
        &effective_settings,
        toolsets,
        policy,
        hitl,
        // The turn's own token: adk snapshots it at build time, so without this
        // a cancel would only drop our future while the tool call ran on.
        core.running
            .lock()
            .unwrap()
            .get(sid)
            .cloned()
            .unwrap_or_default(),
    )
    .map_err(|e| format!("agent 装配失败：{e}"))?;
    eprintln!("[direct] 会话模型 → {}", effective.label);
    let rt = Arc::new(rt);
    core.agents
        .lock()
        .unwrap()
        .insert(sid.to_string(), rt.clone());
    Ok(rt)
}

/// adk requires the session to exist before `runner.run` (probe: a missing
/// session surfaces as a stream error). Get-or-create; a conflicting create
/// changes nothing and is the expected second-turn outcome.
async fn ensure_adk_session(runtime: &crate::agent::AgentRuntime, sid: &str) -> Result<(), String> {
    let svc = runtime.runner.session_service().clone();
    let req = CreateRequest {
        app_name: runtime.runner.app_name().to_string(),
        user_id: "user".to_string(),
        session_id: Some(sid.to_string()),
        state: Default::default(),
    };
    match svc.create(req).await {
        Ok(_) => Ok(()),
        Err(e) if e.code == "session.already_exists" => Ok(()),
        Err(e) => Err(format!("会话创建失败：{e}")),
    }
}

/// Consume one material item: text/reasoning → stream; function call → a
/// running tool part (paired by call id, FIFO by name); function response →
/// finish the paired part (or build a standalone completed part) + tool
/// output block.
fn consume_material(stream: &mut PartStream, pairing: &mut ToolPairing, m: Diff) {
    match m {
        Diff::Text { kind, text } => {
            let mut p = stream.new_part(kind);
            p["text"] = json!(text);
            stream.add(p);
        }
        Diff::Part(part) => {
            let name = part
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let call_id = part
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let args = part.get("args").map(|v| v.to_string()).unwrap_or_default();
            let mut tp = stream.new_part("tool");
            tp["callID"] = json!(shape::new_id("call"));
            // 图标与工具名之间保留一个空格（`⚙ get_state`）。
            tp["tool"] = json!(format!(" {name}"));
            tp["state"] = tool_state_running(&name, Some(&args));
            pairing.register(&call_id, &name, tp.clone());
            stream.add(tp);
        }
        Diff::FunctionResponse {
            call_id,
            name,
            output,
        } => {
            let out = clean_output(&output);
            let prev = match pairing.take(&call_id, &name) {
                Some(mut prev) => {
                    let st = prev.get("state").cloned().unwrap_or_else(|| json!({}));
                    prev["state"] = finished_state(&st, &name, None, &out);
                    stream.update_part(&prev);
                    prev
                }
                None => {
                    // 配不到 → 就地建一个已完成 tool part。
                    let mut tp = stream.new_part("tool");
                    tp["callID"] = json!(shape::new_id("call"));
                    tp["tool"] = json!(format!(" {name}"));
                    tp["state"] =
                        finished_state(&tool_state_running(&name, None), &name, None, &out);
                    stream.add(tp.clone());
                    tp
                }
            };
            stream.emit_tool_output(&prev, &out);
        }
    }
}

/// Translate one adk event into PartStream material and consume it.
fn consume_event(
    stream: &mut PartStream,
    pairing: &mut ToolPairing,
    seen: &mut DiffState,
    event: &Event,
) {
    let parts: Vec<Value> = event
        .llm_response
        .content
        .as_ref()
        .map(|c| c.parts.iter().map(part_to_v1).collect())
        .unwrap_or_default();
    let material = route_parts(seen, event.llm_response.partial, &parts);
    for m in material {
        consume_material(stream, pairing, m);
    }
}

/// Full turn loop: build the assistant message and placeholder, lazily
/// assemble the agent runtime, then drive one `runner.run` stream, finishing
/// every path (normal / error / cancelled / startup failure) with the shared
/// contract. Cleans up the `running` entry for `sid` on exit.
pub async fn run_turn(core: Arc<Core>, sid: String, text: String) {
    let token = core.running.lock().unwrap().get(&sid).cloned();
    run_turn_inner(&core, &sid, &text, token).await;
    core.running.lock().unwrap().remove(&sid);
}

async fn run_turn_inner(core: &Arc<Core>, sid: &str, text: &str, token: Option<CancellationToken>) {
    // 1. assistant message: the model tag follows the session's selection so
    //    the TUI's message-level model label matches what was actually used.
    let mut asst_raw = json!({
        "id": shape::new_id("msg"),
        "sessionID": sid,
        "role": "assistant",
        "time": { "created": shape::now_ms() },
    });
    if let Some(m) = session_model(core, sid) {
        asst_raw["providerID"] = m
            .get("providerID")
            .cloned()
            .unwrap_or_else(|| json!(shape::PROVIDER_ID));
        asst_raw["modelID"] = m
            .get("modelID")
            .cloned()
            .unwrap_or_else(|| json!(shape::MODEL_ID));
    }
    let mut asst = shape::v1_message_info(&asst_raw);
    let msg_id = asst
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    core.messages
        .lock()
        .unwrap()
        .entry(sid.to_string())
        .or_default()
        .push(asst.clone());
    core.publish("message.updated", json!({ "info": asst.clone() }));
    core.publish(
        "session.status",
        json!({ "sessionID": sid, "status": { "type": "working" } }),
    );

    // 2. placeholder: appended to the part table directly, then registered
    //    with the stream so first real content retires it.
    let cell: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    core.parts
        .lock()
        .unwrap()
        .insert(msg_id.clone(), cell.clone());
    let publish = {
        let core = core.clone();
        Arc::new(move |t: &str, d: Value| core.publish(t, d)) as Publish
    };
    let mut stream = PartStream::new(msg_id.clone(), sid.to_string(), cell.clone(), publish);
    let mut ph = stream.new_part("text");
    ph["text"] = json!(PLACEHOLDER_START);
    cell.lock().unwrap().push(ph.clone());
    core.publish("message.part.updated", json!({ "part": ph.clone() }));
    stream.set_placeholder(ph.clone());

    // 3. runtime bring-up (MCP connect + agent assembly), cached per sid.
    let runtime = match ensure_runtime(core, sid).await {
        Ok(r) => r,
        Err(err) => {
            startup_failed(core, sid, &mut asst, &mut stream, &cell, &ph, &err).await;
            return;
        }
    };
    placeholder_become(core, &cell, &ph, PLACEHOLDER_READY, false);

    // If the turn was aborted while the runtime was starting, finish as
    // cancelled without touching the model.
    if token.as_ref().is_some_and(|t| t.is_cancelled()) {
        finish_cancelled(core, sid, &mut asst, &mut stream).await;
        return;
    }

    // 4. HITL approvals for this turn carry the session id (Task 8 ruling).
    runtime.set_session(sid);
    if let Err(err) = ensure_adk_session(&runtime, sid).await {
        startup_failed(core, sid, &mut asst, &mut stream, &cell, &ph, &err).await;
        return;
    }
    let user_id = match crate::adk::UserId::try_from("user") {
        Ok(u) => u,
        Err(e) => {
            startup_failed(
                core,
                sid,
                &mut asst,
                &mut stream,
                &cell,
                &ph,
                &e.to_string(),
            )
            .await;
            return;
        }
    };
    let session_id = match crate::adk::SessionId::try_from(sid) {
        Ok(s) => s,
        Err(e) => {
            startup_failed(
                core,
                sid,
                &mut asst,
                &mut stream,
                &cell,
                &ph,
                &e.to_string(),
            )
            .await;
            return;
        }
    };
    // `run()` itself may take a while (first model round trip); wrap it in
    // the same select as the stream loop so an abort during the model wait
    // finishes immediately instead of waiting for the first event.
    let run_fut = runtime
        .runner
        .run(user_id, session_id, Content::new("user").with_text(text));
    let es = match &token {
        Some(tok) => {
            tokio::select! {
                _ = tok.cancelled() => {
                    finish_cancelled(core, sid, &mut asst, &mut stream).await;
                    return;
                }
                res = run_fut => res,
            }
        }
        None => run_fut.await,
    };
    let mut es = match es {
        Ok(s) => s,
        Err(err) => {
            startup_failed(
                core,
                sid,
                &mut asst,
                &mut stream,
                &cell,
                &ph,
                &err.to_string(),
            )
            .await;
            return;
        }
    };

    // 5. consume the event stream; cooperative cancellation via the token.
    let mut seen = DiffState::default();
    let mut pairing = ToolPairing::new();
    loop {
        let item = match &token {
            Some(tok) => {
                tokio::select! {
                    _ = tok.cancelled() => {
                        finish_cancelled(core, sid, &mut asst, &mut stream).await;
                        return;
                    }
                    item = es.next() => item,
                }
            }
            None => es.next().await,
        };
        match item {
            None => break,
            Some(Err(err)) => {
                eprintln!("[direct] turn {sid} error: {err:?}");
                let mut p = stream.new_part("text");
                p["text"] = json!(format!("\n[agent 错误] {err}"));
                p["error"] = json!(true);
                stream.add(p);
                finish_contract(core, sid, &mut asst, &mut stream).await;
                return;
            }
            Some(Ok(event)) => consume_event(&mut stream, &mut pairing, &mut seen, &event),
        }
    }

    // 6. normal finish (the reference's last event is the terminal snapshot,
    //    whose diff yields nothing new — the stream simply ends).
    finish_contract(core, sid, &mut asst, &mut stream).await;
}

#[cfg(test)]
mod tests {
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

    // ---- 有效模型解析与 runtime 重建 ----

    fn core_with_config(tag: &str, config: &Value) -> (Arc<Core>, std::path::PathBuf) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let home =
            std::env::temp_dir().join(format!("t32-events-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(home.join(".trace32-agent")).unwrap();
        std::fs::write(
            home.join(".trace32-agent").join("config.json"),
            serde_json::to_string_pretty(config).unwrap(),
        )
        .unwrap();
        let cfg = crate::config::load(&|_| None, &home, &home).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        (Arc::new(Core::new(cfg, tx)), home)
    }

    fn set_session_model(core: &Core, sid: &str, model: Value) {
        core.sessions
            .lock()
            .unwrap()
            .insert(sid.to_string(), json!({"id": sid, "model": model}));
    }

    fn config_with_providers() -> Value {
        json!({
            "model": "g/x",
            "mcp": {},
            "provider": {
                "g": {"options": {"baseURL": "http://g/v1", "apiKey": "gk"}},
                "p": {
                    "options": {"baseURL": " http://p/v1 ", "apiKey": " pk "},
                    "models": {"m": {}}
                },
                "nokey": {"options": {"baseURL": "http://nk/v1"}},
                "nobase": {"options": {"apiKey": "nb"}}
            }
        })
    }

    #[test]
    fn resolve_effective_model_prefers_session_provider_and_falls_back() {
        let (core, _home) = core_with_config("effective", &config_with_providers());
        let settings = core.settings();

        let eff = resolve_effective_model(&core, "missing", &settings);
        assert_eq!(eff.label, "x");
        assert_eq!(eff.model, "x");
        assert_eq!(eff.base_url, "http://g/v1");
        assert_eq!(eff.api_key, "gk");

        set_session_model(
            &core,
            "sess-p",
            json!({"providerID": " p ", "modelID": " m "}),
        );
        let eff = resolve_effective_model(&core, "sess-p", &settings);
        assert_eq!(eff.label, "p/m");
        assert_eq!(eff.model, "m");
        assert_eq!(eff.base_url, "http://p/v1");
        assert_eq!(eff.api_key, "pk");

        set_session_model(
            &core,
            "sess-nokey",
            json!({"providerID": "nokey", "modelID": "m"}),
        );
        let eff = resolve_effective_model(&core, "sess-nokey", &settings);
        assert_eq!(eff.api_key, "none");
        assert_eq!(eff.base_url, "http://nk/v1");

        for (sid, model) in [
            ("s-nobase", json!({"providerID": "nobase", "modelID": "m"})),
            ("s-missing", json!({"providerID": "absent", "modelID": "m"})),
            ("s-t32", json!({"providerID": "t32", "modelID": "trace32"})),
            ("s-nomid", json!({"providerID": "p", "modelID": ""})),
            ("s-badtypes", json!({"providerID": 5, "modelID": "m"})),
        ] {
            set_session_model(&core, sid, model);
            let eff = resolve_effective_model(&core, sid, &settings);
            assert_eq!(eff.model, "x", "{sid}");
            assert_eq!(eff.base_url, "http://g/v1", "{sid}");
            assert_eq!(eff.api_key, "gk", "{sid}");
        }
    }

    #[tokio::test]
    async fn ensure_runtime_rebuilds_on_model_switch_and_key_change() {
        let (core, home) = core_with_config("runtime-rebuild", &config_with_providers());
        set_session_model(&core, "s1", json!({"providerID": "g", "modelID": "x"}));
        let r1 = ensure_runtime(&core, "s1").await.unwrap();
        assert_eq!(
            r1.model_key,
            crate::agent::model_key("x", "http://g/v1", "gk")
        );
        let r1_again = ensure_runtime(&core, "s1").await.unwrap();
        assert!(Arc::ptr_eq(&r1, &r1_again), "模型未变应复用缓存 runtime");

        set_session_model(&core, "s1", json!({"providerID": "p", "modelID": "m"}));
        let r2 = ensure_runtime(&core, "s1").await.unwrap();
        assert_ne!(r2.model_key, r1.model_key);
        assert_eq!(
            r2.model_key,
            crate::agent::model_key("m", "http://p/v1", "pk")
        );
        assert!(!Arc::ptr_eq(&r2, &r1));

        let mut cfg = crate::config_json::load_config_json(&home);
        cfg.get_mut("provider").unwrap()["p"]["options"]["apiKey"] = json!("pk2");
        crate::config_json::write_config_json(&home, &cfg).unwrap();
        let r3 = ensure_runtime(&core, "s1").await.unwrap();
        assert_eq!(
            r3.model_key,
            crate::agent::model_key("m", "http://p/v1", "pk2")
        );
        assert!(!Arc::ptr_eq(&r3, &r2));

        set_session_model(
            &core,
            "s1",
            json!({"providerID": "t32", "modelID": "trace32"}),
        );
        let r4 = ensure_runtime(&core, "s1").await.unwrap();
        assert_eq!(
            r4.model_key,
            crate::agent::model_key("x", "http://g/v1", "gk")
        );
    }
}
