//! `Core` 的五个能力视图（Backend Modularization Task 2 的 trait 声明部分，
//! 源码行数门禁拆分时从 `state.rs` 搬出）。
//!
//! **为什么要有这五个 trait**：`Core` 原先有 14 个 `pub` 裸锁字段，任何模块
//! 拿到 `&Arc<Core>` 就能 `.lock().unwrap()` 摸到任何状态 —— 模块边界只存在于
//! 注释里。现在字段全部私有，跨模块访问必须走视图 trait，编译器成为边界的
//! 执行者：`HitlHandler` 拿到 `Arc<dyn Approvals>` 时，它**无法**改会话或读
//! 设置（不是「约定不要改」，是写不出来）。
//!
//! **视图的粒度判据**：只按「哪个消费者需要哪项能力」切分，不按字段分组。
//! 方法名一律是动词短语（`always_allowed_contains` 而非 `always_allowed`），
//! 避免视图退化成「字段访问器的别名」—— 别名视图和 `pub` 字段没有本质区别，
//! 只是多了个前缀。
//!
//! **方法集按职责表切，刻意不多给**。多一个方法就多一条越权路径（Review
//! Focus「能力视图暴露面过宽」）。只被一个模块碰的字段不抽接口 —— 抽了是白付
//! 一层间接：`translate::PartStream` 持有的 part cell 是它自己 `Arc<Mutex<..>>`
//! 里的内容，不经任何视图；`Core` 的字段则全部私有，无例外。
//!
//! **声明在这里，`impl` 在 [`super::impls`]**。拆开是因为「接口有几个方法」与
//! 「每个方法怎么加锁」是两个需要分别评审的问题：越权路径的评审只看本文件，
//! 锁语义的评审只看 `impls`。trait 方法体是空的，所以这个切分不产生任何间接层
//! —— 编译后与拆前同一份代码。

use std::sync::{Arc, Mutex};

use serde_json::Value;

use tokio_util::sync::CancellationToken;

use crate::adk::async_trait;
use crate::config::Config;

/// 发事件：把一条 opencode v1 事件翻成整条 wire 帧入队。
///
/// 只做这一件事 —— 事件通道的 `Sender` 不经此 trait 暴露，拿到它的模块就能
/// 绕过 `legacy_frame` 直接写协议帧（fd1 已重定向到 NUL，帧流是唯一的对外
/// 通道，绕过它等于绕过线协议契约）。
#[async_trait]
pub trait Events: Send + Sync {
    /// Queue a v1 event as a full wire frame (`{"kind":"event","frame":…}`).
    ///
    /// 背压时**不丢**：队列满就 await 等空位。丢弃曾经只在「pump 已退出、进程
    /// 反正要停」时才成立，但同一条通道也被 `rest_reply` 以**阻塞** `send` 喂，
    /// 于是慢渲染端把队列填满时，被丢掉的正是尾部那些终帧 ——
    /// `session.status idle` / `session.idle`（TUI 的 spinner 靠它收口）、
    /// `permission.asked`（HITL 卡片），以及 pump 文档赖以成立的 FIFO 顺序。
    /// 为什么是 await 等空位而不是加容量/合帧/同步阻塞，见 [`super::events`]。
    ///
    /// 通道关闭（post-exit）时立即返回、不等待 —— 那条路径仍然丢弃，且那是对的。
    async fn publish(&self, etype: &str, data: Value);
}

/// 会话 / 消息 / part 的读写。
///
/// 返回值一律是**克隆出的值**或 `Option`，不把 `MutexGuard` 或迭代器交出去：
/// 那样「锁不跨 await」（`sessions.rs` 模块头写着的约束）就没人守得住。方法名
/// 是动词短语，不是字段访问器的别名。
///
/// 收 `default` / `f` 闭包的方法（`session_ensure`、`session_update`、
/// `session_ensure_and_update`）是**为了保持加锁语义**，不是为了好看：默认壳的
/// `model` 要调 `providers::default_model_pair_for`（读 config.json + 设置），
/// 在加锁前算好会改变读配置的时机；「读旧值 → 判断改没改 → 改 → 决定发不发
/// 事件」拆成两次调用会把判断放到锁外。
pub trait SessionStore: Send + Sync {
    /// 所有会话，`(sid, 会话)` 对，按 sid 序（`BTreeMap` 的 key 序）。
    ///
    /// 带回 sid 而不是光给 `Vec<Value>`：握手回放 `session.updated` 与
    /// `GET /session/status` 都要按 **表 key** 组织，而 key 与 `info.id` 不保证
    /// 同源（`session_ensure` 建的壳就是拿 sid 当 key），只给值会让回放顺序
    /// 与 key 序分家。
    fn session_list(&self) -> Vec<(String, Value)>;
    /// 会话不存在 → None（未知 sid 的会话壳由调用方补）。
    fn session_get(&self, sid: &str) -> Option<Value>;
    /// 会话不存在时用 `default` 建壳；存在则什么都不做。
    fn session_ensure(&self, sid: &str, default: impl FnOnce() -> Value);
    /// 写入或覆盖一条会话（整值替换，不建消息表 —— 建会话走
    /// [`SessionStore::session_create`]，它连消息表一起建）。
    fn session_insert(&self, sid: &str, sess: &Value);
    /// 在**一次加锁**里就地改 `sid` 的会话并返回改后的克隆；会话不存在 →
    /// `None`（`f` 不被调用）。切模型与首次 prompt 命名会话用这个 —— 它们
    /// 对未知 sid 的语义是「什么都不做」，不是「建一个」。
    fn session_update(&self, sid: &str, f: impl FnOnce(&mut Value)) -> Option<Value>;
    /// 查重后建会话（重名 → `None`，调用方回 400），并在**同一次加锁**里为它
    /// 建空消息表。查重与插入必须在同一把锁内，否则两个并发 `POST /session`
    /// 带着同一个 id 会双双通过检查。
    fn session_create(&self, sid: &str, sess: &Value) -> Option<()>;
    /// 在**一次加锁**里「确保存在 → 就地改 → 返回改后的克隆」。会话不存在时
    /// 先用 `default` 建壳，再交给 `f`；返回 `f` 的产出。
    ///
    /// 唯一调用点是 `sessions.rs` 的 `session_prompt`（带 `body.model` 覆盖会话
    /// 模型那条路径，改前是 `core.sessions.lock()` 上的一段内联块）。它需要这个
    /// 方法而不是 `session_ensure` + `session_update` 的组合，两个理由：
    ///
    /// 1. `default` 必须在锁内求值 —— 默认壳的 `model` 要调
    ///    `providers::default_model_pair_for`（读 config.json + 设置），改前就是
    ///    持锁时读的，挪到锁前会改变读配置的时机与并发行为。
    /// 2. 「确保存在 → 读旧 model → 判断改没改 → 改 → 决定是否发 `session.updated`」
    ///    必须对同一个会话原子完成；拆成两次调用会把判断放到锁外，并发改同一
    ///    会话时会与改前分叉（双双发事件）。
    ///
    /// 锁不出这个调用。
    fn session_ensure_and_update<T>(
        &self,
        sid: &str,
        default: impl FnOnce() -> Value,
        f: impl FnOnce(&mut Value) -> T,
    ) -> T;
    /// 会话当前选中的模型对（`{providerID, modelID}`），无则 None。
    fn session_model(&self, sid: &str) -> Option<Value>;
    /// 某会话的消息列表（拷贝）。
    fn messages_of(&self, sid: &str) -> Vec<Value>;
    /// 追加一条消息（该会话的消息表按需建）。
    fn message_append(&self, sid: &str, msg: Value);
    /// 用 `new` 替换 `sid` 的**末条**消息，仅当末条 id 与 `old_id` 相符。
    ///
    /// 「id 相符才替换」是故意的：回合写回的是同一 id 的完成态，末条对不上
    /// 说明这张表在中间被别的回合动过，宁可不动也不写错位置。
    fn message_replace_last(&self, sid: &str, old_id: &str, new: &Value);
    /// 消息 `msg_id` 的 part 列表（没有这条消息或 cell 为空 → 空）。
    fn parts_of(&self, msg_id: &str) -> Vec<Value>;
    /// 登记一个 part cell。
    fn part_insert(&self, msg_id: &str, cell: Arc<Mutex<Vec<Value>>>);
}

/// 待批请求与 standing "always" 名单。
///
/// 这是审批模块的唯一入口：它拿不到会话、设置或 runtime，只能登记待批、
/// 落回执、记住用户点过「总是允许」的 (工具, 参数) 对。
pub trait Approvals: Send + Sync {
    /// 该会话内是否已就这个 (工具, 参数) 对用户点过「总是允许」（standing rule）。
    ///
    /// 按 sid 分表，所以一个会话的「总是允许」不会放行另一个会话 —— CLAUDE.md
    /// 的审批语义是会话内的，且跨会话放行等于把 A 的授权搬到 B 身上。
    fn always_allowed_contains(&self, sid: &str, key: &str) -> bool;
    /// 记住该会话内一对「总是允许」的 (工具, 参数)。
    fn always_allowed_insert(&self, sid: &str, key: &str);
    /// 该会话内是否已就这个 (工具, 参数) 问过用户（同回合去重）。
    fn turn_perm_contains(&self, sid: &str, key: &str) -> bool;
    /// 记下同回合已问过的一对。
    fn turn_perm_insert(&self, sid: &str, key: &str);
    /// 清掉某会话的同回合去重表（`begin_turn` 调；不清则「同回合」会
    /// 悄悄扩大成「同 handler 生命周期」）。
    fn turn_perm_clear(&self, sid: &str);
    /// 待批 rid 数（测试断言「超时后两张表都清空」用）。
    ///
    /// 只读长度，不给任何新能力类：`Approvals` 本来就允许往这张表插入与取走，
    /// 读长度不扩大暴露面。与 [`RuntimeCache::running_len`] 同理 —— 那个方法
    /// 也是为了让测试保住改前的断言（`running.lock().unwrap().len()`）才加的。
    fn pending_perm_len(&self) -> usize;
    /// 登记 rid 的回执通道（TUI 的回执落在这上面）。
    fn pending_perm_insert(&self, rid: &str, tx: tokio::sync::oneshot::Sender<String>);
    /// 登记 rid 的 `permission.asked` 载荷（`GET /permission` 读它）。
    fn pending_perm_meta_insert(&self, rid: &str, asked: Value);
    /// 取走 rid 的回执通道（land 一次；重复/过期回执 → None）。
    fn pending_perm_take(&self, rid: &str) -> Option<tokio::sync::oneshot::Sender<String>>;
    /// 取走 rid 的 `permission.asked` 载荷。
    fn pending_perm_meta_take(&self, rid: &str) -> Option<Value>;
    /// 全部待批载荷（TUI 重连后重新铺卡片用）。
    fn pending_perm_meta_list(&self) -> Vec<Value>;
}

/// `RuntimeCache::agent_take` 的结果：命中就复用，没命中就把旧的交回来。
pub enum AgentSlot {
    /// 指纹相符，runtime 仍在表里，直接用。
    Hit(Arc<crate::agent::AgentRuntime>),
    /// 指纹不符或没有缓存：旧 runtime 已摘除并交回，调用方 `close_all` 后
    /// 重建再 [`RuntimeCache::agent_insert`] 存回。
    Miss(Option<Arc<crate::agent::AgentRuntime>>),
}

/// 会话级 runtime 缓存与在飞回合（含取消令牌）。
pub trait RuntimeCache: Send + Sync {
    /// 按指纹取 sid 的 runtime。
    ///
    /// 命中 → [`AgentSlot::Hit`]，条目留在表里。未命中 → 摘除旧条目并以
    /// [`AgentSlot::Miss`] 交回旧 runtime（没有旧的就是 `None`）：模型切换必须
    /// 关掉旧 toolset，就地丢弃会每次切换泄漏一组 MCP 子进程。
    ///
    /// 「取」与「存」分成两个方法是**必须**的：重建要 `await` MCP 连接，不能
    /// 在持锁期间做。
    fn agent_take(&self, sid: &str, desired_key: &str) -> AgentSlot;
    /// 存回一个新建的 runtime。
    fn agent_insert(&self, sid: &str, rt: Arc<crate::agent::AgentRuntime>);
    /// 该会话 runtime 的**根**取消令牌：第一次要就建，之后每次返回同一个。
    ///
    /// adk 在 `Runner::build` 时把 `RunnerConfig::cancellation_token` 快照下来，
    /// 而 runtime 缓存的命中分支在 `assemble` 之前就返回 —— 所以缓存命中的回合
    /// 拿到的是**建 runtime 那一轮**的令牌。把在飞回合的令牌直接交给 adk，第二
    /// 轮起取消的就是一个没人能触发的陈旧令牌（Esc 之后 adk 继续跑 MCP 调用）。
    /// 根令牌按会话存活、从不被取消，adk 每次 run 派生它的 child，
    /// `Runner::interrupt` 取消那个 child —— 取消因此对每一轮都有效，而 runtime
    /// 不必重建（重建 = 每轮重开 MCP 连接，正是缓存要避开的）。
    fn agent_root_token(&self, sid: &str) -> CancellationToken;
    /// 登记在飞回合的取消令牌。
    fn running_insert(&self, sid: &str, token: CancellationToken);
    /// 该 sid 在飞回合的令牌副本（**不摘除**条目：摘除是回合收尾自己做的）。
    /// `ensure_runtime` 把它交给 adk 快照，所以必须拿到与 `running_contains`
    /// 同一个令牌。
    fn running_token(&self, sid: &str) -> Option<CancellationToken>;
    /// 取消该 sid 的在飞回合令牌；有在飞回合 → `Some(true)`，没有 → `None`
    /// （`POST /session/<sid>/abort` 的 `aborted` 字段就是它的 `is_some()`）。
    /// 取消在锁内完成，与原实现一致。
    fn running_cancel(&self, sid: &str) -> Option<bool>;
    /// 摘除该 sid 的在飞回合（回合收尾时清理自己的条目）。
    fn running_remove(&self, sid: &str);
    /// 该 sid 是否有在飞回合（busy 防重入）。
    fn running_contains(&self, sid: &str) -> bool;
    /// 在飞回合数（测试断言「不得 spawn 第二个回合」）。
    fn running_len(&self) -> usize;
    /// 取消全部在飞回合（shutdown 路径）。每条 `[direct] shutdown: cancel
    /// turn {sid}` 审计行在锁内逐个打，与改前的逐条 eprintln 顺序一致。
    fn running_cancel_all(&self);
    /// 全部缓存的 runtime（shutdown 时逐个 `close_all`）。
    fn agent_all(&self) -> Vec<Arc<crate::agent::AgentRuntime>>;
}

/// 设置快照与重载。
pub trait SettingsView: Send + Sync {
    /// 当前设置快照（`/connect` 等写盘后由 `reload_settings` 更新）。
    fn settings(&self) -> Config;
    /// 重新按当前环境变量/文件链加载配置（写 config.json 后调用）。
    fn reload_settings(&self);
}
