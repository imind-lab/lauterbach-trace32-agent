//! M3 Task 9 Step 1: probe tests pinning adk semantics by running the real
//! `LlmAgent` + `Runner` against the SSE stub.
//!
//! Facts being pinned (source-read first, then empirically confirmed here):
//! 1. `InMemorySessionService` must have the session pre-created via
//!    `create(CreateRequest { .. })`; otherwise `runner.run(..)` returns
//!    `Err` (`identity_not_found`, inmemory.rs:299).
//! 2. In the default `StreamingMode::SSE`, partial events carry the *delta*
//!    chunk content (openai_compatible.rs yields each SSE delta as one
//!    `partial: true` LlmResponse), while the terminal event
//!    (`partial: false`) carries the accumulated snapshot
//!    (llm_agent.rs:4998 `accumulated_content` + `content_complete`).
//!
//! Both are the contract `agent::events` (Task 9 Step 3) is built against.

mod stub_llm;

use std::sync::Arc;

use adk::futures::StreamExt;
use adk::model::{OpenAICompatible, OpenAICompatibleConfig};
use adk::session::{CreateRequest, InMemorySessionService, SessionService};
use adk::{Content, Event, Part};
use adk_rust as adk;

use stub_llm::StubLlm;

fn user_id() -> adk::UserId {
    adk::UserId::try_from("probe-user").expect("valid user id")
}

fn session_id() -> adk::SessionId {
    adk::SessionId::try_from("probe-session").expect("valid session id")
}

fn text_of(event: &Event) -> String {
    let Some(content) = &event.llm_response.content else {
        return String::new();
    };
    content
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// Runs the stub + LlmAgent + Runner, returning the collected events for a
/// single user turn.
async fn run_probe(stub: &StubLlm) -> (Arc<InMemorySessionService>, Vec<Event>) {
    let llm = OpenAICompatible::new(
        OpenAICompatibleConfig::new("local", "probe-model").with_base_url(stub.base_url.clone()),
    )
    .expect("build compatible llm");
    let agent = Arc::new(llm);
    let llm_agent = Arc::new(
        adk::agent::LlmAgentBuilder::new("probe")
            .model(agent)
            .instruction("You answer tersely.")
            .build()
            .expect("build llm agent"),
    );
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "adk-probe".to_string(),
            user_id: "probe-user".to_string(),
            session_id: Some("probe-session".to_string()),
            state: Default::default(),
        })
        .await
        .expect("pre-create session");
    let runner = adk::runner::Runner::builder()
        .app_name("adk-probe")
        .agent(llm_agent)
        .session_service(sessions.clone())
        .build()
        .expect("build runner");
    let stream = runner
        .run(
            user_id(),
            session_id(),
            Content::new("user").with_text("hi"),
        )
        .await
        .expect("run turn");
    let events = stream
        .map(|result| result.expect("event ok"))
        .collect::<Vec<Event>>()
        .await;
    (sessions, events)
}

#[tokio::test]
async fn inmemory_session_service_needs_precreated_session() {
    let stub = StubLlm::start().await;
    let llm = OpenAICompatible::new(
        OpenAICompatibleConfig::new("local", "probe-model").with_base_url(stub.base_url.clone()),
    )
    .expect("build compatible llm");
    let llm_agent = Arc::new(
        adk::agent::LlmAgentBuilder::new("probe")
            .model(Arc::new(llm))
            .build()
            .expect("build llm agent"),
    );
    let sessions = Arc::new(InMemorySessionService::new());
    let runner = adk::runner::Runner::builder()
        .app_name("adk-probe")
        .agent(llm_agent)
        .session_service(sessions.clone())
        .build()
        .expect("build runner");

    // Without a pre-created session the run must not silently start empty:
    // the missing session surfaces as an `Err` item inside the stream
    // (runner.rs:1205 `yield Err(e)`), not as a failed `run()` call.
    let mut before = runner
        .run(
            user_id(),
            session_id(),
            Content::new("user").with_text("hi"),
        )
        .await
        .expect("run() itself succeeds and yields an error stream");
    let first = before.next().await;
    assert!(
        matches!(first, Some(Err(_))),
        "first stream item must be the missing-session error, got {first:?}"
    );

    sessions
        .create(CreateRequest {
            app_name: "adk-probe".to_string(),
            user_id: "probe-user".to_string(),
            session_id: Some("probe-session".to_string()),
            state: Default::default(),
        })
        .await
        .expect("pre-create session");
    let mut after = runner
        .run(
            user_id(),
            session_id(),
            Content::new("user").with_text("hi"),
        )
        .await
        .expect("run after create");
    let first_event = after
        .next()
        .await
        .expect("stream not empty")
        .expect("first item ok");
    assert!(
        first_event.llm_response.partial,
        "a streamed turn starts with a partial delta event (partial={})",
        first_event.llm_response.partial
    );
    assert_eq!(
        text_of(&first_event),
        "你好，",
        "the run reached the stub LLM and streamed the first text delta"
    );
}

#[tokio::test]
async fn event_content_is_cumulative_snapshot() {
    let stub = StubLlm::start().await;
    let (_sessions, events) = run_probe(&stub).await;
    assert!(
        !events.is_empty(),
        "expected streamed events, got none — did the SSE stub connect?"
    );

    let partials: Vec<&Event> = events
        .iter()
        .filter(|event| event.llm_response.partial)
        .collect();
    // Two text deltas → two partial events, each carrying only its own delta.
    let deltas: Vec<String> = partials.iter().map(|event| text_of(event)).collect();
    assert_eq!(
        deltas,
        ["你好，", "世界"],
        "partial events carry per-chunk delta content (not snapshots): {deltas:?}"
    );

    let terminal = events
        .iter()
        .find(|event| !event.llm_response.partial)
        .expect("terminal event");
    assert!(
        terminal.llm_response.turn_complete,
        "terminal event must be turn_complete"
    );
    assert_eq!(
        text_of(terminal),
        "你好，世界",
        "terminal event carries the accumulated snapshot"
    );
}
