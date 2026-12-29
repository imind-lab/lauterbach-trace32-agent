//! 事件入队的背压策略（F6）。
//!
//! **改前**：`publish` 用 `tx.try_send(frame)`，队列满就**静默丢弃**。trait 文档
//! 把丢弃只正当化为「pump 已退出、没有消费者、进程反正要停」—— 那不是队列满，
//! 那是通道关闭。两者被同一行 `let _ =` 混为一谈。
//!
//! **为什么队列满不是「反正要停」**：同一条通道也被 `rest_reply` 以**阻塞**
//! `tx.send(..).await` 喂（`direct/server.rs` 的 `process_line`）。于是慢渲染端
//! 把队列填满时两边行为分叉：回复帧阻塞等待，事件帧被丢掉 —— 而丢掉的正是尾部
//! 那些**终帧**：
//!
//! - `session.status {type:"idle"}` / `session.idle`：TUI 的 spinner 以
//!   `status().type !== "idle"` 为闸，终帧丢了就永不收口；
//! - `permission.asked`：HITL 卡片不出现，处理器在 300 s 超时里干等，然后**拒绝**
//!   （`deny_on_confirmation_timeout`）—— 用户看到的是一个无声的拒绝；
//! - pump 文档赖以成立的 FIFO：「`rx` 是 keeps events ahead of their replies 的
//!   那条 FIFO」。丢帧就是丢顺序，回复可能跑到它-causing 的事件前面。
//!
//! **策略：队列满就阻塞等空位**（`send().await`），不是加容量、不是合帧：
//! - 加容量只是把阈值推高：一条长流式回复的 part 帧数量没有上界，1024 → 8192
//!   只是让它更晚发生，症状一模一样（丢终帧）。
//! - 合帧（coalesce）要定义「哪些帧可被后续帧取代」。`session.status idle` 确实
//!   能被取代，但 `permission.asked` **不能** —— 它对应一个真的在等的回执通道。
//!   一套规则同时服务两者就等于给终帧开一条可丢的口子。
//! - 背压本来就该传给生产者：渲染端慢是**它的**问题，代价是生产者等一等，而不是
//!   把它的状态搞坏。
//!
//! **post-exit 仍然丢弃，且这条路径保持原样**：接收端已 drop 时 `send` 立即返回
//! `Err`（没有接收端，不可能阻塞），所以「pump 退出后进程收尾」那段时间里的帧
//! 照旧被丢掉 —— 那是对的，那里没有消费者。阻塞语义只改变「pump 还活着但慢」
//! 这一种情况，而那正是唯一会伤到用户的情况。
//!
//! **为什么这条路径是 `async` 的**：`publish` 原来是同步的，同步上下文里没法
//! await；而两个「看起来能用」的同步替代都不成立 —— `Sender::blocking_send` 在
//! tokio runtime 内**直接 panic**（"Cannot block the current thread from within
//! a runtime"），`thread::sleep` 轮询则会挡住驱动 pump 的那个 worker 线程（pump
//! 与生产者同在一个多线程 runtime 上，挡住 worker 等于自己制造背压）。所以
//! `Events::publish` 改成 `async fn`，背压用真正的 `.await` 表达。
//!
//! **死锁核查**（这是 async 化的主要风险，逐条查过）：`process_line` 的顺序是
//! 「先 `handle_rest(..).await`（期间 publish 的事件入队）→ 再 `tx.send(reply)`」，
//! 所以回复帧永远排在它-causing 的事件**之后**，FIFO 成立；pump 是唯一消费者且
//! 独占 fd 写；turn 任务是 `tokio::spawn` 的独立任务，不持有 `process_line` 需要
//! 的任何资源。`HitlHandler::decide` 在 publish 之后才等回执，而回执走的是**另一**
//! 条 REST 请求（另一个 `process_line`），不与在飞的那条互等。
use serde_json::Value;

use tokio::sync::mpsc;

/// 把一帧塞进事件通道：队列满就 await 等空位；通道已关闭则立即返回 `false`。
///
/// 返回是否真的入队了。返回值目前无人消费 —— 「丢了」在调用点
/// （[`super::Events::publish`]）不需要任何处理：pump 退出后没有补救手段，
/// 帧本来就该丢。
pub(crate) async fn publish_frame(tx: &mpsc::Sender<Value>, frame: &Value) -> bool {
    // post-exit 的快路径：接收端已 drop，`send` 也会立即返回 Err，这里显式短路
    // 是为了让「这条路径不等待」在代码上可见（与 post-exit 静默丢弃的语义对齐）。
    if tx.is_closed() {
        return false;
    }
    tx.send(frame.clone()).await.is_ok()
}
