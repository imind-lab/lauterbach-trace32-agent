//! `Events::publish` 的背压语义（F6）。
//!
//! **为什么单独一个测试文件**：这条性质只在「队列被填满」时才可见。其余测试用
//! 的通道容量是 1024（`testkit::core_with_rx`），发几条帧永远碰不到背压，所以
//! 这里的通道容量由测试自己给，并且**必须真的溢出**。
//!
//! **为什么消费者必须是独立任务**：背压的定义就是「生产者在等消费者」。如果生产
//! 与消费在同一个 `current_thread` runtime 上顺序执行，生产者 await 等空位时消费
//! 者根本没被 poll —— 队列永远不满、也永远不空，测试会挂死（实测挂过）。所以这里
//! 用多线程 runtime + 一个并发 drain 任务，模拟「慢但活着的渲染端」。
//!
//! 钉住的是三条：
//! 1. 背压时终帧不丢（`session.status idle` / `session.idle` 仍在最后到达）；
//! 2. 全部帧都到达，且顺序就是 publish 的顺序（pump 的 FIFO 前提）；
//! 3. 通道关闭后 publish 不 panic、不挂住（pump 已退出、进程要停的那条路径）。

use serde_json::{Value, json};

use crate::direct::rest::Events;
use crate::direct::rest::testkit::{cfg, core_with_rx_capacity};

/// 事件类型（`{"kind":"event","frame":{payload:{type}}}`）。
fn etype(f: &Value) -> &str {
    f["frame"]["payload"]["type"].as_str().unwrap_or("")
}

/// 队列满 + 消费者慢但活着 → 终帧必须仍然到达，且一帧不少、顺序不乱。
///
/// 改前：`try_send` 在队列满时静默丢弃，尾部（也就是终帧）消失，TUI 的 spinner
/// 永不收口。
#[tokio::test(flavor = "multi_thread")]
async fn publish_under_backpressure_does_not_drop_terminal_frames() {
    // 容量 4，发 40 条：前 4 条入队，其余 36 条在改前全被丢掉。
    const CAP: usize = 4;
    const N: usize = 40;
    let (c, mut rx) = core_with_rx_capacity(cfg(None, "openai"), CAP);

    // 并发消费者：每帧睡一点再收（慢渲染端），这样队列真的会满。收满 N 帧就收工
    // —— 不等通道关闭，因为 `Core` 手里那个 sender 要到测试结束才 drop。
    let consumer = tokio::spawn(async move {
        let mut got: Vec<String> = Vec::new();
        while got.len() < N {
            match rx.recv().await {
                Some(f) => {
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                    got.push(etype(&f).to_string());
                }
                None => break,
            }
        }
        got
    });

    for i in 0..N {
        // 最后两条是终帧：TUI 靠它们收口 spinner。
        let (t, d) = if i == N - 2 {
            (
                "session.status",
                json!({ "sessionID": "s", "status": { "type": "idle" } }),
            )
        } else if i == N - 1 {
            ("session.idle", json!({ "sessionID": "s" }))
        } else {
            (
                "message.part.updated",
                json!({ "part": { "text": format!("chunk {i}") } }),
            )
        };
        c.publish(t, d).await;
    }

    let got = tokio::time::timeout(std::time::Duration::from_secs(20), consumer)
        .await
        .expect("消费者必须在超时前收完（publish 等空位，不丢帧）")
        .unwrap();

    assert_eq!(
        got.len(),
        N,
        "publish 的 {N} 帧必须全部到达，实际 {}",
        got.len()
    );
    assert_eq!(
        got[N - 2],
        "session.status",
        "倒数第二条必须是 session.status idle（终帧不得被背压丢掉）"
    );
    assert_eq!(got[N - 1], "session.idle", "最后一帧必须是 session.idle");

    // 顺序 = publish 顺序（pump 的 FIFO 前提）。中间那些 part 帧按序。
    assert!(
        got[..N - 2].iter().all(|t| t == "message.part.updated"),
        "中间的流式帧必须按序在前：{got:?}"
    );
}

/// 通道关闭（pump 已退出 / 进程要停）后 publish 必须立刻返回，不 panic、不挂住。
///
/// 这条是「post-exit 仍然静默丢弃」的正确性保证：那条路径本来就该丢，但**不能**
/// 因此变成阻塞或 panic。
#[tokio::test(flavor = "current_thread")]
async fn publish_after_channel_closed_returns_without_panicking() {
    let (c, rx) = core_with_rx_capacity(cfg(None, "openai"), 2);
    drop(rx); // pump 退出：没有消费者了
    c.publish("session.idle", json!({ "sessionID": "s" })).await;
    c.publish(
        "session.status",
        json!({ "sessionID": "s", "status": { "type": "idle" } }),
    )
    .await;
    // 没 panic、没挂住就是全部断言：帧被丢掉是对的，卡住或炸掉不是。
}
