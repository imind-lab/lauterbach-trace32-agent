//! Direct-backend frame loop (FR-8).
//!
//! Owns the protocol output: fd1 is redirected to /dev/null on startup so no
//! library print can pollute the frame stream; all frames go through one
//! private fd under one lock. Handshake: `hello`, then `server.connected`,
//! then a `session.updated` replay for every existing session. stdin is read
//! raw and decoded lossily as UTF-8; `rest` frames dispatch through
//! `handle_rest`, `quit` exits, unknown frames are ignored, and a single bad
//! frame never kills the process (a rest frame with an `id` still gets a 500).

use serde_json::{Value, json};

use crate::direct::protocol;
use crate::direct::rest::{Core, handle_rest};
use crate::direct::shape;

#[cfg(unix)]
use std::sync::Mutex;

/// Serializes all protocol writes (FR-8.1: one lock for every frame write).
#[cfg(unix)]
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// A writer bound to a single raw fd. On unix this is a duplicated stdout
/// pipe end; every frame is written with a full-write loop under `WRITE_LOCK`.
#[cfg(unix)]
pub struct FrameWriter {
    pub fd: std::os::unix::io::RawFd,
}

#[cfg(unix)]
impl FrameWriter {
    pub fn write(&self, frame: &Value) {
        let bytes = protocol::encode(frame);
        let _guard = match WRITE_LOCK.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut off = 0usize;
        while off < bytes.len() {
            let n = unsafe {
                libc::write(
                    self.fd,
                    bytes[off..].as_ptr() as *const libc::c_void,
                    bytes.len() - off,
                )
            };
            if n <= 0 {
                break;
            }
            off += n as usize;
        }
    }
}

#[cfg(not(unix))]
pub struct FrameWriter {
    pub fd: i32,
}

#[cfg(not(unix))]
impl FrameWriter {
    /// Fallback: write to stdout (no fd juggling possible off-unix).
    pub fn write(&self, frame: &Value) {
        use std::io::Write as _;
        let bytes = protocol::encode(frame);
        let mut out = std::io::stdout();
        let _ = out.write_all(&bytes);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    Quit,
}

/// Emit all events queued by a REST handler as `event` frames.
fn drain_events(core: &mut Core, writer: &FrameWriter) {
    for evt in core.take_events() {
        writer.write(&json!({ "kind": "event", "frame": evt }));
    }
}

/// Handle one decoded stdin line. `rest` → `handle_rest` (panics contained,
/// 500 with the echoed id); `quit` → stop; anything else → ignore.
fn process_line(core: &mut Core, writer: &FrameWriter, line: &str) -> Flow {
    let Some(frame) = protocol::decode_line(line) else {
        return Flow::Continue;
    };
    let kind = frame.get("kind").and_then(|v| v.as_str()).unwrap_or("");
    match kind {
        "quit" => Flow::Quit,
        "rest" => {
            let method = frame
                .get("method")
                .and_then(|v| v.as_str())
                .unwrap_or("GET");
            let path = frame.get("path").and_then(|v| v.as_str()).unwrap_or("/");
            let query = frame.get("query").cloned().unwrap_or(json!({}));
            let body = frame
                .get("body")
                .cloned()
                .filter(Value::is_object)
                .unwrap_or(json!({}));
            let id = frame.get("id").cloned().unwrap_or(Value::Null);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                handle_rest(core, method, path, &query, &body)
            }));
            // stderr is the audit channel (fd1 is NUL; all protocol frames go
            // through the private fd). One line per request, with the outcome.
            match &result {
                Ok((status, _)) => eprintln!("[direct] rest {method} {path} -> {status}"),
                Err(_) => eprintln!("[direct] rest {method} {path} -> 500 (panic)"),
            }
            match result {
                Ok((status, reply_body)) => {
                    drain_events(core, writer);
                    writer.write(&json!({
                        "kind": "rest_reply",
                        "id": id,
                        "status": status,
                        "body": reply_body,
                    }));
                }
                Err(_) => {
                    drain_events(core, writer);
                    if !id.is_null() {
                        writer.write(&json!({
                            "kind": "rest_reply",
                            "id": id,
                            "status": 500,
                            "body": { "error": "backend error" },
                        }));
                    }
                }
            }
            Flow::Continue
        }
        _ => Flow::Continue,
    }
}

/// Run the direct-backend frame loop; returns the process exit code.
#[cfg(unix)]
pub async fn run_server() -> i32 {
    use std::io::Read;

    // FR-8.1: keep one private fd for protocol frames, then send fd1 to NUL.
    let proto_fd = unsafe { libc::dup(1) };
    unsafe {
        let devnull = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY);
        if devnull >= 0 {
            libc::dup2(devnull, 1);
            libc::close(devnull);
        }
    }
    let writer = FrameWriter { fd: proto_fd };
    let cwd = std::env::current_dir().unwrap_or_default();
    // `std::env::home_dir` is deprecated; HOME is the unix equivalent used by
    // the config precedence chain (`~/.trace32-agent/config.json`).
    let home = std::env::var("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| cwd.clone());
    let settings = match crate::config::load(&|k| std::env::var(k).ok(), &cwd, &home) {
        Ok(s) => s,
        Err(msg) => {
            eprintln!("[direct] config load failed: {msg}");
            return 2;
        }
    };
    let mut core = Core::new(settings);

    // Handshake (FR-8.2): hello → server.connected → session replay.
    writer.write(&json!({ "kind": "hello", "version": "2" }));
    writer.write(&json!({
        "kind": "event",
        "frame": shape::legacy_frame("server.connected", json!({})),
    }));
    for sess in core.sessions.values() {
        writer.write(&json!({
            "kind": "event",
            "frame": shape::legacy_frame("session.updated", json!({ "info": sess })),
        }));
    }

    // stdin pump (FR-8.3): raw read, lossy UTF-8, line-by-line.
    let mut reader = std::io::stdin().lock();
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 65536];
    'outer: loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) => {
                if !pending.is_empty() {
                    for line in protocol::split_lines(&pending) {
                        if process_line(&mut core, &writer, &line) == Flow::Quit {
                            break 'outer;
                        }
                    }
                }
                break;
            }
            Ok(n) => n,
            Err(_) => break,
        };
        pending.extend_from_slice(&chunk[..n]);
        while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = pending.drain(..=pos).collect();
            for line in protocol::split_lines(&line_bytes) {
                if process_line(&mut core, &writer, &line) == Flow::Quit {
                    break 'outer;
                }
            }
        }
    }
    0
}

#[cfg(not(unix))]
pub async fn run_server() -> i32 {
    0
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn frame_writer_writes_only_to_fd() {
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let w = FrameWriter { fd: fds[1] };
        w.write(&serde_json::json!({"kind":"hello","version":"2"}));
        let mut buf = [0u8; 64];
        let n = unsafe { libc::read(fds[0], buf.as_mut_ptr() as *mut _, buf.len()) };
        let s = String::from_utf8_lossy(&buf[..n as usize]).to_string();
        assert!(s.contains("\"kind\":\"hello\"") && s.ends_with('\n'));
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }
}
