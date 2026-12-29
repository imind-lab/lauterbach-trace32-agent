//! Direct-backend frame loop (FR-8).
//!
//! Owns the protocol output: fd1 is redirected to /dev/null on startup so no
//! library print can pollute the frame stream; all frames go through one
//! private fd under one lock. Handshake: `hello`, then `server.connected`,
//! then a `session.updated` replay for every existing session. stdin is read
//! raw and decoded lossily as UTF-8; `rest` frames dispatch through
//! `handle_rest`, `quit` exits, unknown frames are ignored, and a single bad
//! frame never kills the process (a rest frame with an `id` still gets a 500).
//!
//! M3 Task 6: single-writer event pump. Every frame after the handshake goes
//! through one `mpsc` channel — events (via `Core::publish`) *and* `rest_reply`
//! frames — so the FIFO guarantees events land before the reply that caused
//! them. The pump is the only task that touches the protocol fd after startup;
//! a failed write makes it signal `exit` and the whole process stops. Each
//! `rest` frame runs in its own task whose `JoinHandle` isolates panics (the
//! async equivalent of `catch_unwind`).

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::direct::protocol;
use crate::direct::rest::{Core, Events, RuntimeCache, SessionStore, handle_rest};
use crate::direct::shape;

#[cfg(unix)]
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, watch};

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
    /// Write one frame in full. Returns `false` when the fd failed (broken
    /// pipe / closed read end): the caller must stop — the TUI is gone.
    pub fn write(&self, frame: &Value) -> bool {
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
                return false;
            }
            off += n as usize;
        }
        true
    }
}

#[cfg(not(unix))]
pub struct FrameWriter {
    pub fd: i32,
}

#[cfg(not(unix))]
impl FrameWriter {
    /// Fallback: write to stdout (no fd juggling possible off-unix).
    pub fn write(&self, frame: &Value) -> bool {
        use std::io::Write as _;
        let bytes = protocol::encode(frame);
        std::io::stdout().write_all(&bytes).is_ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    Quit,
}

/// Pump all frames to the protocol fd. This is the single writer after the
/// handshake; `rx` is the FIFO that keeps events ahead of their replies.
/// Returns on: exit signal (after draining whatever is still queued), the
/// channel closing, or a failed write (which signals `exit` so the stdin pump
/// stops too).
#[cfg(unix)]
async fn event_pump(
    mut rx: mpsc::Receiver<Value>,
    writer: FrameWriter,
    mut exit_rx: watch::Receiver<bool>,
    exit_tx: watch::Sender<bool>,
) {
    loop {
        tokio::select! {
            changed = exit_rx.changed() => {
                let _ = changed; // quit/EOF or sibling failure: flush, then stop
                while let Ok(frame) = rx.try_recv() {
                    if !writer.write(&frame) {
                        break;
                    }
                }
                return;
            }
            frame = rx.recv() => {
                let Some(frame) = frame else {
                    return; // all senders dropped
                };
                if !writer.write(&frame) {
                    let _ = exit_tx.send(true);
                    return;
                }
            }
        }
    }
}

/// Handle one decoded stdin line. `rest` → `handle_rest` (panics contained,
/// 500 with the echoed id); `quit` → stop; anything else → ignore.
#[cfg(unix)]
async fn process_line(core: &Arc<Core>, tx: &mpsc::Sender<Value>, line: &str) -> Flow {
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
                .unwrap_or("GET")
                .to_string();
            let path = frame
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("/")
                .to_string();
            let query = frame.get("query").cloned().unwrap_or(json!({}));
            let body = frame
                .get("body")
                .cloned()
                .filter(Value::is_object)
                .unwrap_or(json!({}));
            let id = frame.get("id").cloned().unwrap_or(Value::Null);
            // Audit label captured up front (the `method`/`path` strings move
            // into the task below).
            let audit = format!("[direct] rest {method} {path}");
            // Panic isolation: run the handler in its own task. `JoinHandle`
            // turns a panicking handler into `Err`, keeping the frame loop
            // alive (single-frame exception isolation). Events published inside
            // the handler plus the reply below share one channel → FIFO.
            let task_core = core.clone();
            let task = tokio::spawn(async move {
                handle_rest(&task_core, &method, &path, &query, &body).await
            });
            match task.await {
                Ok((status, reply_body)) => {
                    // stderr is the audit channel (fd1 is NUL; all protocol
                    // frames go through the private fd).
                    eprintln!("{audit} -> {status}");
                    let frametx = json!({
                        "kind": "rest_reply",
                        "id": id,
                        "status": status,
                        "body": reply_body,
                    });
                    let _ = tx.send(frametx).await;
                }
                Err(_) => {
                    eprintln!("{audit} -> 500 (panic)");
                    if !id.is_null() {
                        let frametx = json!({
                            "kind": "rest_reply",
                            "id": id,
                            "status": 500,
                            "body": { "error": "backend error" },
                        });
                        let _ = tx.send(frametx).await;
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
    // FR-8.1: keep one private fd for protocol frames, then send fd1 to NUL.
    //
    // F8: every result is checked. A failed `dup(1)` means the frame stream
    // has no writable end — every later write is EBADF — so exit non-zero
    // instead of running a backend the TUI can never hear. A failed `dup2`
    // is worse: fd1 stays on the TUI's stdout pipe, so any library print
    // corrupts the frame stream (CLAUDE.md's 「stdout 只能写协议帧」 redline) —
    // fatal. The messages go to stderr, the project's audit channel.
    let proto_fd = unsafe { libc::dup(1) };
    if proto_fd < 0 {
        eprintln!(
            "[direct] 无法复制 stdout 作为协议 fd（errno {}）：帧流没有可写端，退出",
            std::io::Error::last_os_error()
        );
        return 3;
    }
    let devnull = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY) };
    if devnull < 0 {
        unsafe {
            libc::close(proto_fd);
        }
        eprintln!(
            "[direct] 无法打开 /dev/null（errno {}）：fd1 无法重定向，库的 print 会污染帧流，退出",
            std::io::Error::last_os_error()
        );
        return 3;
    }
    if unsafe { libc::dup2(devnull, 1) } < 0 {
        unsafe {
            libc::close(devnull);
            libc::close(proto_fd);
        }
        eprintln!(
            "[direct] 无法把 fd1 重定向到 /dev/null（errno {}）：stdout 仍是 TUI 的管道，任何库 print 都会打乱帧流，退出",
            std::io::Error::last_os_error()
        );
        return 3;
    }
    unsafe {
        libc::close(devnull);
    }
    let writer = FrameWriter { fd: proto_fd };

    let cwd = std::env::current_dir().unwrap_or_default();
    // `std::env::home_dir` is deprecated; HOME is the unix equivalent used by
    // the config precedence chain (`~/.trace32-agent/config.json`).
    let home = std::env::var("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| cwd.clone());
    // 存量迁移：给既有模型条目补齐模型级配置键（幂等，失败不挡启动）。
    match crate::config_json::ensure_model_level_defaults(&home) {
        Ok(true) => eprintln!("[direct] config.json: 已给既有模型条目补齐模型级配置键"),
        Ok(false) => {}
        Err(e) => eprintln!("[direct] config.json 模型级配置迁移失败: {e}"),
    }
    let settings = match crate::config::load(&|k| std::env::var(k).ok(), &cwd, &home) {
        Ok(s) => s,
        Err(msg) => {
            eprintln!("[direct] config load failed: {msg}");
            return 2;
        }
    };

    let (tx, rx) = mpsc::channel::<Value>(1024);
    let core = Arc::new(Core::new(settings, tx.clone()));
    let (exit_tx, mut exit_rx) = watch::channel(false);

    // Handshake (FR-8.2): hello → server.connected → session replay. These go
    // straight to the fd before the pump starts, so the TUI sees them first
    // and out of the FIFO (which only carries frames from here on).
    //
    // F8: the hello write's result is checked. The TUI's readiness gate is
    // this frame (15 s timeout, then it kills the child), so a failed write
    // here means the handshake can never complete — say so on stderr instead
    // of letting the TUI report a generic startup timeout. The failure is
    // not fatal to the loop (the pump path reports its own write failures),
    // but it is the one frame whose loss is unconditionally unrecoverable.
    if !writer.write(&json!({ "kind": "hello", "version": "2" })) {
        eprintln!("[direct] hello 帧写入失败：TUI 将等满 15s 握手超时后杀掉本进程");
    }
    writer.write(&json!({
        "kind": "event",
        "frame": shape::legacy_frame("server.connected", json!({})),
    }));
    for (_sid, sess) in core.session_list() {
        writer.write(&json!({
            "kind": "event",
            "frame": shape::legacy_frame("session.updated", json!({ "info": sess })),
        }));
    }

    // Event pump: the single writer for everything after the handshake. A
    // failed write signals the stdin pump via `exit` so the process stops.
    let pump = tokio::spawn(event_pump(rx, writer, exit_rx.clone(), exit_tx.clone()));

    // stdin pump (FR-8.3): read RAW BYTES and decode lossily per line.
    //
    // `BufReader::read_line` returns `Err(InvalidData)` on malformed UTF-8,
    // which used to break this loop and strand the TUI (no `quit`, no
    // `rest_reply`, 30 s timeout). CLAUDE.md requires bad bytes become U+FFFD
    // and never end the frame stream, so accumulate bytes and hand them to
    // `LossyLineReader`. Stops on quit/EOF or when the pump reports failure.
    let mut stdin = tokio::io::stdin();
    let mut reader = protocol::LossyLineReader::new();
    let mut chunk = [0u8; 8192];
    'read: loop {
        tokio::select! {
            changed = exit_rx.changed() => {
                let _ = changed; // pump failed or sibling exit: stop
                break;
            }
            res = stdin.read(&mut chunk) => {
                let n = match res {
                    Ok(0) => break 'read, // EOF: graceful exit, same as quit
                    Ok(n) => n,
                    Err(_) => break 'read,
                };
                reader.push(&chunk[..n]);
                while let Some(line) = reader.next_line() {
                    if process_line(&core, &tx, &line).await == Flow::Quit {
                        break 'read;
                    }
                }
            }
        }
    }
    // Flush a trailing frame that arrived without a final newline.
    if let Some(line) = reader.finish() {
        let _ = process_line(&core, &tx, &line).await;
    }
    // M3 Task 10: graceful shutdown — cancel in-flight turns (each turn
    // finishes its own aborted-message contract via the token's `select!`
    // branch), then close every tool connection. The pump drains whatever the
    // turns still publish; the process exits right after.
    // 取消在飞回合（每条 `[direct] shutdown: cancel turn {sid}` 审计行由视图
    // 在锁内逐个打，与原来逐条 eprintln 的顺序一致），然后关掉每个 toolset。
    core.running_cancel_all();
    let runtimes: Vec<Arc<crate::agent::AgentRuntime>> = core.agent_all();
    for rt in &runtimes {
        rt.close_all().await;
    }

    // Death signal for the TUI: its event path has no reconnect or timeout, so
    // a silently exiting backend would leave the UI frozen with no error. The
    // TUI's `server.instance.disposed` handler (sync.tsx) re-bootstraps, which
    // fails against a dead backend and exits with a visible error — that is the
    // designed recovery. Publish it through the pump so it lands before EOF.
    core.publish(
        "server.instance.disposed",
        json!({ "directory": shape::directory() }),
    )
    .await;

    // Signal the pump (it drains what is still queued), then wait for it.
    let _ = exit_tx.send(true);
    let _ = pump.await;
    0
}

#[cfg(not(unix))]
pub async fn run_server() -> i32 {
    0
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    // **fd 必须串行使用**：测试线程共享进程 fd 表，`dup2` 会动 fd 1，并发的
    // `dup`/`pipe` 可能撞上它（2026-12-29 实测：不加锁时并发的全量跑会
    // 让多个管道测试一起撞上被搬走的 fd）。锁声明在模块顶部，整组测试共用。
    static FD_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn frame_writer_writes_only_to_fd() {
        let _g = FD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let w = FrameWriter { fd: fds[1] };
        assert!(w.write(&serde_json::json!({"kind":"hello","version":"2"})));
        let mut buf = [0u8; 64];
        let n = unsafe { libc::read(fds[0], buf.as_mut_ptr() as *mut _, buf.len()) };
        let s = String::from_utf8_lossy(&buf[..n as usize]).to_string();
        assert!(s.contains("\"kind\":\"hello\"") && s.ends_with('\n'));
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }

    #[test]
    fn frame_writer_reports_failure_on_closed_pipe() {
        let _g = FD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // The read end is closed: the write must fail (EPIPE — SIGPIPE is
        // ignored by the Rust runtime), and the pump uses that as "TUI gone".
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let w = FrameWriter { fd: fds[1] };
        unsafe {
            libc::close(fds[0]);
        }
        assert!(!w.write(&serde_json::json!({"kind":"hello","version":"2"})));
        unsafe {
            libc::close(fds[1]);
        }
    }

    // F8 的三条守卫（`run_server` 里的 `proto_fd < 0` / `devnull < 0` /
    // `dup2 < 0` 三个 `return 3` 分支）没法在进程内整条跑 —— `run_server`
    // 会重定向 fd1 并循环读 stdin。所以这里钉的是**机制**：坏 fd 让 `dup`
    // 返回 < 0、让 `FrameWriter::write` 返回 false（守卫依赖的正是这两条，
    // 缺了它们守卫就是「怎么都过」的死代码）；以及 `dup2` 成功半边真的把
    // fd1 指到新目标、私有 fd 上的写不受影响。完整启动路径的失败分支靠
    // 目检：每个分支都关 fd、打 stderr、在任何 writer 存在之前返回 3。

    #[test]
    fn dup_of_a_closed_fd_fails_and_a_writer_on_it_fails() {
        let _g = FD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let target = fds[1];
        unsafe {
            libc::close(target);
        }
        // dup of a closed fd fails with EBADF (< 0).
        assert!(unsafe { libc::dup(target) } < 0);
        // A writer bound to the closed fd reports failure, so the pump's
        // stop-on-failed-write path is the same path a dead proto fd takes.
        let w = FrameWriter { fd: target };
        assert!(!w.write(&serde_json::json!({"kind":"hello","version":"2"})));
        unsafe {
            libc::close(fds[0]);
        }
    }

    /// F8: `dup2` 的成功半边 —— fd1 被指到新目标后，写 fd1 落到新目标；
    /// 恢复现场后一切照旧。私有 fd（`dup` 出来的那份）不受 `dup2` 影响。
    #[test]
    fn dup2_redirects_fd1_and_private_fd_still_writes() {
        let _g = FD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let saved = unsafe { libc::dup(1) };
        assert!(saved >= 0);
        assert_eq!(unsafe { libc::dup2(fds[1], 1) }, 1);
        // 写「fd 1」现在落到管道读端。
        let msg = b"probe\n";
        assert_eq!(
            unsafe { libc::write(1, msg.as_ptr() as *const _, msg.len()) },
            msg.len() as isize
        );
        let mut buf = [0u8; 64];
        let n = unsafe { libc::read(fds[0], buf.as_mut_ptr() as *mut _, buf.len()) };
        assert_eq!(&buf[..n as usize], msg, "fd1 重定向后写入必须落到新目标");
        // 恢复现场，别把后续测试的 stdout 弄丢。
        assert_eq!(unsafe { libc::dup2(saved, 1) }, 1);
        unsafe {
            libc::close(saved);
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }
}
