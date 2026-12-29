//! Minimal SSE stub for probing adk `OpenAICompatible` end to end
//! (M3 Task 9 Step 1).
//!
//! Serves a fixed two-chunk text response at `POST /chat/completions`:
//! chunk "你好，" then "世界", then a `finish_reason: stop` terminal chunk
//! followed by `[DONE]`.
//!
//! Task 11 adds the scripted endpoint (`spawn_scripted_llm`): per-request
//! scripted turns (text / tool calls / finish / slow / error) served at
//! `POST /v1/chat/completions`, for the full-chain e2e tests.
//!
//! Wire format verified against `adk-model-3.0.0` `openai_compatible.rs`:
//! the stream is parsed per `data:` line; each `choices[0].delta.content`
//! becomes one partial `LlmResponse`; the chunk carrying `finish_reason`
//! becomes `partial: false, turn_complete: true`.
//!
//! Shared test stub: the fixed probe endpoint is exercised by `adk_probe`,
//! the scripted part by `e2e_m3` — each consumer sees only its half, so the
//! file outright permits dead code instead of sprinkling `allow` at include
//! sites.

#![allow(dead_code)]

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const SSE_FIXED: &str = concat!(
    "data: ",
    r#"{"choices":[{"delta":{"content":"你好，"}}]}"#,
    "\n\n",
    "data: ",
    r#"{"choices":[{"delta":{"content":"世界"}}]}"#,
    "\n\n",
    "data: ",
    r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
    "\n\n",
    "data: [DONE]\n\n",
);

/// A running fake OpenAI-compatible endpoint for integration tests.
pub struct StubLlm {
    pub base_url: String,
    pub handle: tokio::task::JoinHandle<()>,
}

impl StubLlm {
    /// Bind an axum server on an ephemeral port and serve the fixed chunks.
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        let app = Router::new().route("/chat/completions", post(handle_chat));
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve stub llm");
        });
        Self {
            base_url: format!("http://{addr}"),
            handle,
        }
    }
}

impl Drop for StubLlm {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn handle_chat() -> (HeaderMap, &'static str) {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    (headers, SSE_FIXED)
}

// ------------------------------------------------------------- 脚本化桩

/// One SSE chunk of a scripted turn (OpenAI `chat.completion.chunk` delta).
#[derive(Debug, Clone)]
pub enum Chunk {
    /// Text delta: `choices[0].delta.content`.
    Text(&'static str),
    /// One complete tool call: `choices[0].delta.tool_calls[0]` with the
    /// full `arguments` JSON text (adk accumulates by index; a single chunk
    /// with complete JSON is the normal case).
    ToolCall {
        id: String,
        name: String,
        arguments: String,
    },
    /// Terminal chunk with this `finish_reason` ("stop" | "tool_calls").
    Finish(&'static str),
    /// Sleep this many milliseconds before streaming (position-independent;
    /// used for the abort-during-slow-turn scenario).
    Slow(u64),
    /// Respond with HTTP 500 + a JSON error body instead of SSE.
    Error,
}

/// One scripted model response (one request → one turn).
#[derive(Debug, Clone)]
pub struct ScriptedTurn {
    pub chunks: Vec<Chunk>,
}

/// A scripted LLM: request N gets `turns[N]`; out-of-range requests replay
/// the last turn, so a retried provider error keeps failing identically.
#[derive(Debug, Clone)]
pub struct SseScript {
    pub turns: Vec<ScriptedTurn>,
}

impl SseScript {
    /// The turn for request `idx` (out of range → last, clamp).
    pub fn turn_for(&self, idx: usize) -> &ScriptedTurn {
        let h = self.turns.len().saturating_sub(1);
        &self.turns[idx.min(h)]
    }
}

/// A running scripted-stub server (aborts on drop).
pub struct ScriptedLlm {
    pub addr: std::net::SocketAddr,
    pub handle: tokio::task::JoinHandle<()>,
    /// Requests served so far (atomic; read by tests to pin "the run was
    /// stopped before the next model request went out").
    pub requests: Arc<AtomicUsize>,
    /// Tool names the model requested, in request order (mutex; read by
    /// tests to pin "the tool call never ran / ran exactly N times").
    pub tool_calls: Arc<Mutex<Vec<String>>>,
    /// How many times a state tool (`get_state` / `get_slow_state`) was
    /// asked for. Call ids must be unique per request: adk pairs tool
    /// results by id, and a repeated id is taken as the same call still
    /// awaiting its result (which loops the agent until the iteration cap).
    pub state_calls: Arc<AtomicUsize>,
}

impl Drop for ScriptedLlm {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// State shared with the axum handler.
#[derive(Clone)]
struct Stub {
    script: SseScript,
    next: Arc<AtomicUsize>,
    /// Tool names the model requested, in request order — e2e tests use it
    /// to pin "the tool call ran / never ran" independent of frame timing.
    tool_calls: Arc<Mutex<Vec<String>>>,
    /// Per-request state-tool call counter (unique ids; see `ScriptedLlm`).
    state_calls: Arc<AtomicUsize>,
}

/// Start a scripted OpenAI-compatible SSE stub on an ephemeral port. Point
/// `TRACE32_OPENAI_BASE_URL` at `http://{addr}/v1` (the adk client requests
/// `{base_url}/chat/completions`).
pub async fn spawn_scripted_llm(script: SseScript) -> ScriptedLlm {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    let next = Arc::new(AtomicUsize::new(0));
    let tool_calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let state_calls = Arc::new(AtomicUsize::new(0));
    let stub = Stub {
        script,
        next: next.clone(),
        tool_calls: tool_calls.clone(),
        state_calls: state_calls.clone(),
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(handle_scripted))
        .fallback(|uri: axum::http::Uri| async move {
            eprintln!("[stub] FALLBACK (unmatched) {uri}");
            axum::http::StatusCode::NOT_FOUND.into_response()
        })
        .with_state(stub);
    let addr2 = addr;
    let handle = tokio::spawn(async move {
        eprintln!("[stub] serving on {addr2}");
        axum::serve(listener, app)
            .await
            .unwrap_or_else(|e| panic!("serve scripted llm: {e}"));
    });
    ScriptedLlm {
        addr,
        handle,
        requests: next,
        tool_calls,
        state_calls,
    }
}

async fn handle_scripted(State(stub): State<Stub>) -> Response {
    let idx = stub.next.fetch_add(1, Ordering::SeqCst);
    eprintln!("[stub] request {idx}");
    let turn = stub.script.turn_for(idx);

    // Pre-pass: Slow chunks delay the response; Error turns answer 500.
    for chunk in &turn.chunks {
        match chunk {
            Chunk::Slow(ms) => tokio::time::sleep(std::time::Duration::from_millis(*ms)).await,
            Chunk::Error => {
                return Response::builder()
                    .status(500)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"error":{"message":"stub boom","type":"server_error"}}"#,
                    ))
                    .expect("static response");
            }
            _ => {}
        }
    }

    // First chunk carries the role (defensive; the adk parser does not
    // require it — the fixed probe stub has none and works).
    let mut sse = String::from("data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n");
    for chunk in &turn.chunks {
        let payload = match chunk {
            Chunk::Text(t) => json!({ "choices": [{ "delta": { "content": t } }] }),
            Chunk::ToolCall {
                id,
                name,
                arguments,
            } => {
                stub.tool_calls.lock().unwrap().push(name.clone());
                // The state tools (`get_state` / `get_slow_state`) get a
                // unique id per request: adk pairs tool results by id, so a
                // constant id replayed across requests (the clamped "last
                // turn" behaviour) is taken as the same call still awaiting
                // its result, and the agent loops until the iteration cap.
                // Other tools keep their scripted id — scenario scripts give
                // them unique ids themselves.
                let id = if name == "get_state" || name == "get_slow_state" {
                    format!("{}_{}", id, stub.state_calls.fetch_add(1, Ordering::SeqCst))
                } else {
                    id.clone()
                };
                json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": id,
                                "type": "function",
                                "function": { "name": name, "arguments": arguments },
                            }]
                        }
                    }]
                })
            }
            Chunk::Finish(reason) => {
                json!({ "choices": [{ "delta": {}, "finish_reason": reason }] })
            }
            _ => continue, // Slow/Error already applied in the pre-pass
        };
        sse.push_str(&format!("data: {payload}\n\n"));
    }
    sse.push_str("data: [DONE]\n\n");

    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    (headers, sse).into_response()
}
