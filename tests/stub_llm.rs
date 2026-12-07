//! Minimal SSE stub for probing adk `OpenAICompatible` end to end
//! (M3 Task 9 Step 1).
//!
//! Serves a fixed two-chunk text response at `POST /chat/completions`:
//! chunk "你好，" then "世界", then a `finish_reason: stop` terminal chunk
//! followed by `[DONE]`. Task 11 extends this with scriptable multi-branch
//! responses (tool calls, errors, empty turns).
//!
//! Wire format verified against `adk-model-3.0.0` `openai_compatible.rs`:
//! the stream is parsed per `data:` line; each `choices[0].delta.content`
//! becomes one partial `LlmResponse`; the chunk carrying `finish_reason`
//! becomes `partial: false, turn_complete: true`.

use axum::Router;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, HeaderValue};
use axum::routing::post;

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
